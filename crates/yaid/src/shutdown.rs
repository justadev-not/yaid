//! The parent retains its epoll/reaping loop while storage operations run in
//! a short-lived internal child. Kernel/hardware stalls are best effort only.
use crate::{limits, logging::Logger, service::Manager};
use core::{ffi::CStr, fmt::Write};
use yaid_common::fixed::TextBuffer;
use yaid_common::{
    abi::*,
    syscall::{self, Fd, Power, Result},
};

#[derive(Clone, Copy)]
pub struct Request {
    pub action: Power,
    pub force: bool,
}
enum Phase {
    Managed,
    Term,
    Kill,
    Cleanup,
    Final,
}
pub struct Shutdown {
    action: Power,
    phase: Phase,
    deadline: u64,
    worker: Option<(i32, Fd)>,
}
impl Shutdown {
    pub fn begin(request: Request, now: u64, manager: &mut Manager<'_>, log: &Logger) -> Self {
        manager.begin_shutdown(log);
        if request.force {
            manager.freeze_shutdown();
        }
        Self {
            action: request.action,
            phase: Phase::Managed,
            deadline: if request.force {
                now
            } else {
                now.saturating_add(limits::SHUTDOWN_MS)
            },
            worker: None,
        }
    }
    pub fn freeze_if_due(&self, now: u64, manager: &mut Manager<'_>) {
        if matches!(self.phase, Phase::Managed) && now >= self.deadline {
            manager.freeze_shutdown();
        }
    }
    pub fn child_exit(&mut self, pid: i32, success: bool, log: &Logger) {
        if self.worker.as_ref().is_some_and(|(p, _)| *p == pid) {
            self.worker = None;
            if !success {
                log.warn(format_args!("Filesystem cleanup incomplete"));
            } else {
                log.info(format_args!("Filesystem cleanup complete"));
            }
            self.phase = Phase::Final;
        }
    }
    pub fn tick(
        &mut self,
        now: u64,
        epoll: &Fd,
        manager: &mut Manager<'_>,
        log: &Logger,
    ) -> Result<Option<u64>> {
        let mut advance = false;
        match self.phase {
            Phase::Managed if manager.shutdown_done() || now >= self.deadline => {
                if !manager.shutdown_done() {
                    log.warn(format_args!("Service shutdown deadline reached"));
                    manager.force_stop(log);
                }
                manager.freeze_shutdown();
                log.info(format_args!("Terminating remaining processes"));
                let _ = syscall::shutdown_broadcast(SIGTERM);
                self.phase = Phase::Term;
                self.deadline = now.saturating_add(limits::UNMANAGED_GRACE_MS);
                advance = true;
            }
            Phase::Term if now >= self.deadline || syscall::shutdown_no_processes() => {
                if now >= self.deadline {
                    log.info(format_args!(
                        "Remaining process grace deadline reached; escalating"
                    ));
                }
                let _ = syscall::shutdown_broadcast(SIGKILL);
                self.phase = Phase::Kill;
                self.deadline = now.saturating_add(1000);
                advance = true;
            }
            Phase::Kill if now >= self.deadline || syscall::shutdown_no_processes() => {
                if now < self.deadline || syscall::shutdown_no_processes() {
                    log.info(format_args!("No remaining userspace processes"));
                } else {
                    log.warn(format_args!(
                        "Remaining process termination incomplete; continuing cleanup"
                    ));
                }
                manager.release_shutdown_groups(epoll);
                log.info(format_args!("Synchronizing and unmounting filesystems"));
                // SAFETY: single-threaded; child never returns, no inherited
                // descriptor owners are used after close_range.
                match unsafe {
                    syscall::spawn(|| {
                        let _ = syscall::close_worker_descriptors();
                        syscall::exit(if cleanup() { 0 } else { 1 });
                    })
                } {
                    Ok(worker) => {
                        self.worker = Some(worker);
                        self.phase = Phase::Cleanup;
                        self.deadline = now.saturating_add(limits::CLEANUP_MS);
                    }
                    Err(e) => {
                        log.error(format_args!("Cannot launch cleanup worker: {e}"));
                        self.phase = Phase::Final;
                    }
                }
            }
            Phase::Cleanup if now >= self.deadline => {
                log.warn(format_args!("Filesystem cleanup deadline reached"));
                if let Some((_, fd)) = &self.worker {
                    let _ = syscall::pidfd_signal(fd, SIGKILL);
                }
                self.phase = Phase::Final;
            }
            Phase::Final => {
                log.info(format_args!(
                    "{}",
                    match self.action {
                        Power::Reboot => "Rebooting",
                        Power::Poweroff => "Powering off",
                        Power::Halt => "Halting",
                    }
                ));
                // On real PID 1, successful reboot does not return. Preserve
                // the reaper rather than exiting if the kernel refuses it.
                let e = syscall::power(self.action)
                    .err()
                    .unwrap_or(syscall::Errno::EIO);
                log.error(format_args!("Kernel power operation returned: {e}"));
                return Err(e);
            }
            _ => {}
        }
        if advance {
            return Ok(Some(now));
        }
        Ok(Some(now.saturating_add(100).min(
            if matches!(self.phase, Phase::Final) {
                now
            } else {
                self.deadline
            },
        )))
    }
}

// The cleanup worker owns a bounded snapshot of mountinfo. A record is
// unmounted only when the path still resolves to that exact mount ID.
#[derive(Clone, Copy)]
struct Mount {
    id: u64,
    parent: u64,
    offset: usize,
    len: usize,
    error: Option<syscall::Errno>,
}
impl Mount {
    const EMPTY: Self = Self {
        id: 0,
        parent: 0,
        offset: 0,
        len: 0,
        error: None,
    };
}
fn deactivate_swap() -> bool {
    let fd = match syscall::open(c"/proc/swaps", O_RDONLY | O_CLOEXEC) {
        Ok(fd) => fd,
        Err(syscall::Errno::ENOENT) => return true,
        Err(_) => return false,
    };
    let mut bytes = [0u8; limits::SWAP_TABLE_BYTES];
    let mut used = 0;
    loop {
        if used == bytes.len() {
            return false;
        }
        match syscall::read(&fd, &mut bytes[used..]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(syscall::Errno::EINTR) => {}
            Err(_) => return false,
        }
    }
    let mut ok = true;
    for line in bytes[..used]
        .split(|b| *b == b'\n')
        .skip(1)
        .filter(|v| !v.is_empty())
    {
        let Some(field) = line.split(|b| b.is_ascii_whitespace()).next() else {
            ok = false;
            continue;
        };
        let mut path = [0u8; limits::PATH_BYTES];
        let Some(n) = decode_path(field, &mut path) else {
            ok = false;
            continue;
        };
        if let Ok(p) = CStr::from_bytes_with_nul(&path[..=n]) {
            if let Err(e) = syscall::swapoff(p) {
                cleanup_warning("swapoff", p, e);
                ok = false;
            }
        } else {
            ok = false;
        }
    }
    ok
}
fn add_mount(
    line: &[u8],
    records: &mut [Mount],
    paths: &mut [u8],
    stored: &mut usize,
    count: &mut usize,
) -> bool {
    let mut fields = line.split(|b| *b == b' ');
    let Some(id) = fields
        .next()
        .and_then(|v| core::str::from_utf8(v).ok()?.parse::<u64>().ok())
    else {
        return false;
    };
    let Some(parent) = fields
        .next()
        .and_then(|v| core::str::from_utf8(v).ok()?.parse::<u64>().ok())
    else {
        return false;
    };
    let Some(field) = fields.nth(2) else {
        return false;
    };
    // Keep /dev (console) and proc (diagnostics) until the final power operation.
    if matches!(field, b"/" | b"/dev" | b"/proc") {
        return true;
    }
    if *count == records.len() {
        return false;
    }
    let end = stored.saturating_add(limits::PATH_BYTES).min(paths.len());
    let Some(len) = decode_path(field, &mut paths[*stored..end]) else {
        return false;
    };
    records[*count] = Mount {
        id,
        parent,
        offset: *stored,
        len,
        error: None,
    };
    *stored += len + 1;
    *count += 1;
    true
}
fn cleanup() -> bool {
    let mut ok = deactivate_swap();
    syscall::sync();
    let mut paths = [0u8; limits::MOUNT_PATH_STORAGE];
    let mut records = [Mount::EMPTY; limits::SHUTDOWN_MOUNTS];
    let mut stored = 0usize;
    let mut count = 0usize;
    if let Ok(fd) = syscall::open(c"/proc/self/mountinfo", O_RDONLY | O_CLOEXEC) {
        let mut buf = [0u8; 4096];
        let mut line = [0u8; limits::MOUNT_LINE_BYTES];
        let mut used = 0;
        let mut overflow = false;
        loop {
            let n = match syscall::read(&fd, &mut buf) {
                Ok(n) => n,
                Err(syscall::Errno::EINTR) => continue,
                Err(_) => {
                    ok = false;
                    break;
                }
            };
            if n == 0 {
                if used != 0 {
                    ok = false;
                }
                break;
            }
            for &b in &buf[..n] {
                if b == b'\n' {
                    if overflow
                        || !add_mount(
                            &line[..used],
                            &mut records,
                            &mut paths,
                            &mut stored,
                            &mut count,
                        )
                    {
                        ok = false;
                    }
                    used = 0;
                    overflow = false;
                } else if used < line.len() {
                    line[used] = b;
                    used += 1;
                } else {
                    overflow = true;
                }
            }
        }
    } else {
        ok = false;
    }
    let records = &mut records[..count];
    // Process only leaves of the mount-parent graph. Stacked mounts can hide
    // earlier mounts at the same path; compare the live mount ID before acting.
    for _ in 0..count {
        let mut progress = false;
        for i in 0..count {
            let m = records[i];
            if m.len == 0
                || records
                    .iter()
                    .any(|r| r.len != 0 && r.parent == m.id && r.id != m.id)
            {
                continue;
            }
            let Ok(path) = CStr::from_bytes_with_nul(&paths[m.offset..=m.offset + m.len]) else {
                ok = false;
                continue;
            };
            if syscall::mount_id(path) != Ok(m.id) {
                continue;
            }
            match syscall::unmount(path) {
                Ok(()) => {
                    records[i].len = 0;
                    progress = true;
                }
                Err(e) => records[i].error = Some(e),
            }
        }
        if !progress {
            break;
        }
    }
    for m in records.iter().filter(|m| m.len != 0) {
        // A read-only remount is a fallback, not proof of complete cleanup.
        ok = false;
        if let Ok(path) = CStr::from_bytes_with_nul(&paths[m.offset..=m.offset + m.len]) {
            if syscall::mount_id(path) == Ok(m.id) {
                cleanup_warning_detail("unmount incomplete", path, m.error);
                if let Err(e) = syscall::remount(path, true) {
                    cleanup_warning("read-only remount", path, e);
                }
            } else {
                cleanup_warning_detail("mount identity changed or hidden", path, None);
            }
        }
    }
    if let Err(e) = syscall::remount_root(true) {
        cleanup_warning("read-only remount", c"/", e);
        ok = false;
    }
    syscall::sync();
    ok
}
fn cleanup_warning(operation: &str, path: &CStr, error: syscall::Errno) {
    cleanup_warning_detail(operation, path, Some(error));
}
fn cleanup_warning_detail(operation: &str, path: &CStr, error: Option<syscall::Errno>) {
    let mut message = TextBuffer::<512>::new();
    let _ = write!(message, "yaid: shutdown: {operation} ");
    for &b in path.to_bytes().iter().take(350) {
        let _ = message.write_char(if b.is_ascii_graphic() || b == b' ' {
            b as char
        } else {
            '?'
        });
    }
    if let Some(error) = error {
        let _ = write!(message, ": {error}");
    }
    let _ = message.write_char('\n');
    // The cleanup worker is isolated from PID 1; it can report to the console.
    let _ = syscall::write(2, message.as_bytes());
}
fn decode_path(input: &[u8], out: &mut [u8]) -> Option<usize> {
    if input.first() != Some(&b'/') {
        return None;
    }
    let mut i = 0;
    let mut n = 0;
    while i < input.len() {
        let b = if input[i] == b'\\' {
            let digits = input.get(i + 1..i + 4)?;
            if !digits.iter().all(|&b| (b'0'..=b'7').contains(&b)) || digits[0] > b'3' {
                return None;
            }
            i += 4;
            (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0')
        } else {
            let b = input[i];
            i += 1;
            b
        };
        if b == 0 || n + 1 >= out.len() {
            return None;
        }
        out[n] = b;
        n += 1;
    }
    out[n] = 0;
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::decode_path;
    #[test]
    fn mountinfo_escapes_and_bounds() {
        let mut b = [0; 32];
        let n = decode_path(b"/mnt/a\\040b\\134c", &mut b).expect("path");
        assert_eq!(&b[..n + 1], b"/mnt/a b\\c\0");
        assert_eq!(decode_path(b"relative", &mut b), None);
        assert_eq!(decode_path(b"/a\\000", &mut b), None);
        assert_eq!(decode_path(b"/a\\777", &mut b), None);
        assert_eq!(decode_path(b"/too-long", &mut [0; 3]), None);
    }
}
