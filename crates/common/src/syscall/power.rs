use super::*;
pub fn sync() {
    unsafe {
        call(nr::SYNC, [0; 6]);
    }
}
pub fn unmount(path: &CStr) -> Result<()> {
    decode(unsafe { call(nr::UMOUNT2, [path.as_ptr() as usize, 0, 0, 0, 0, 0]) }).map(|_| ())
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    Reboot,
    Poweroff,
    Halt,
}
pub fn power(action: Power) -> Result<()> {
    let command = match action {
        Power::Reboot => 0x01234567,
        Power::Poweroff => 0x4321fedc,
        Power::Halt => 0xcdef0123,
    };
    decode(unsafe { call(nr::REBOOT, [0xfee1dead, 672274793, command, 0, 0, 0]) }).map(|_| ())
}
/// Linux excludes the caller and PID 1 from kill(-1). PID 1 is the only
/// permitted caller here; used solely for final shutdown of unmanaged tasks.
pub fn shutdown_broadcast(signal: i32) -> Result<()> {
    if getpid() != 1 || !matches!(signal, SIGTERM | SIGKILL) {
        return Err(Errno::EINVAL);
    }
    decode(unsafe { call(nr::KILL, [usize::MAX, signal as usize, 0, 0, 0, 0]) }).map(|_| ())
}
/// Child-only, immediately before running an internal shutdown worker. The
/// # Safety
/// The caller must not subsequently use or drop any inherited owned descriptors.
pub unsafe fn close_worker_descriptors() -> Result<()> {
    decode(unsafe { call(nr::CLOSE_RANGE, [3, u32::MAX as usize, 0, 0, 0, 0]) }).map(|_| ())
}

#[cfg(feature = "boot-probe")]
pub fn fixture_setsid() -> Result<()> {
    decode(unsafe { call(nr::SETSID, [0; 6]) }).map(|_| ())
}

/// Deliver Ctrl-Alt-Del to PID 1 instead of rebooting immediately.
pub fn disable_immediate_cad() -> Result<()> {
    decode(unsafe { call(nr::REBOOT, [0xfee1dead, 672274793, 0, 0, 0, 0]) }).map(|_| ())
}
pub fn swapoff(path: &CStr) -> Result<()> {
    decode(unsafe { call(nr::SWAPOFF, [path.as_ptr() as usize, 0, 0, 0, 0, 0]) }).map(|_| ())
}

/// Linux kill(-1, 0) also encounters kernel threads. Inspect the procfs
/// process table instead, ignoring only PID 1 and tasks with PF_KTHREAD.
/// Any unknown result (including a scan budget failure) preserves the full
/// grace period. This is a snapshot, not an atomic barrier against new tasks.
pub fn shutdown_no_processes() -> bool {
    if getpid() != 1 || filesystem_type(c"/proc") != Ok(PROC_SUPER_MAGIC) {
        return false;
    }
    // If any direct child (including a zombie awaiting reaping) exists,
    // do not infer global quiescence from a potentially incomplete scan.
    let mut info = ChildInfo([0; 128]);
    let children = decode(unsafe {
        call(
            nr::WAITID,
            [
                P_ALL,
                0,
                &mut info as *mut ChildInfo as usize,
                WEXITED | WNOHANG | WNOWAIT | 0x4000_0000,
                0,
                0,
            ],
        )
    });
    children == Err(Errno::ECHILD) && no_userspace_processes().unwrap_or(false)
}

// /proc/PID/stat field 9 is the kernel task flags. The comm field can
// contain spaces, ')' and newlines, so split only after its final ')'.
fn is_kernel_task(stat: &[u8]) -> Result<bool> {
    let flags = crate::kernel_records::proc_stat_fields(stat)?
        .nth(6)
        .ok_or(Errno::EIO)?;
    let flags = core::str::from_utf8(flags)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or(Errno::EIO)?;
    // PF_KTHREAD has this value on the supported Linux baseline and current kernels.
    Ok(flags & 0x0020_0000 != 0)
}
fn no_userspace_processes() -> Result<bool> {
    let proc = open(c"/proc", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)?;
    let mut bytes = [0u8; 4096];
    let mut budget = 8192usize;
    loop {
        let n = getdents(&proc, &mut bytes)?;
        if n == 0 {
            return Ok(true);
        }
        for entry in crate::kernel_records::directory_entries(&bytes[..n]) {
            budget = budget.checked_sub(1).ok_or(Errno::E2BIG)?;
            let name = entry?.name;
            let raw = name.to_bytes();
            if raw == b"1" || raw.is_empty() || !raw.iter().all(u8::is_ascii_digit) {
                continue;
            }
            let dir = match open_at(&proc, name, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW) {
                Ok(fd) => fd,
                Err(Errno::ENOENT | Errno::ESRCH) => continue,
                Err(e) => return Err(e),
            };
            let stat = match open_at(&dir, c"stat", O_RDONLY | O_CLOEXEC | O_NOFOLLOW) {
                Ok(fd) => fd,
                Err(Errno::ENOENT | Errno::ESRCH) => continue,
                Err(e) => return Err(e),
            };
            let mut line = [0u8; 1024];
            let used = match read(&stat, &mut line) {
                Ok(n) if n != 0 => n,
                Err(Errno::ENOENT | Errno::ESRCH) => continue,
                Ok(_) => return Err(Errno::EIO),
                Err(e) => return Err(e),
            };
            if !is_kernel_task(&line[..used])? {
                return Ok(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_proc_flags() {
        assert_eq!(
            is_kernel_task(b"2 (kthreadd) S 0 0 0 0 -1 2097152 0 0"),
            Ok(true)
        );
        assert_eq!(
            is_kernel_task(b"42 (name ) with spaces) S 1 1 1 0 -1 4194304 0 0"),
            Ok(false)
        );
        assert!(is_kernel_task(b"42 (broken) S 1").is_err());
        assert!(is_kernel_task(b"42 (broken) S 1 1 1 0 -1 wrong").is_err());
    }
}
