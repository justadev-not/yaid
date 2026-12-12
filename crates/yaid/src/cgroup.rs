//! Optional cgroup v2 containment, deliberately no resource controllers.
use crate::logging::Logger;
use core::{ffi::CStr, fmt::Write};
use yaid_common::{
    abi::*,
    fixed::TextBuffer,
    syscall::{self, Errno, Fd, Result},
};
const ROOT: &CStr = c"/sys/fs/cgroup/yaid";
const MAGIC: i64 = 0x63677270;

pub fn initialize(log: &Logger, requested: bool) -> bool {
    if !requested {
        return false;
    }
    let result = (|| {
        let path = c"/sys/fs/cgroup";
        if syscall::filesystem_type(path).ok() != Some(MAGIC) {
            match syscall::mkdir(path, 0o755) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(e) => return Err(e),
            }
            // Refuse to cover an existing non-v2 mount.
            if syscall::directory(path)?.mount_id != syscall::directory(c"/sys")?.mount_id {
                return Err(Errno::EINVAL);
            }
            syscall::mount(
                c"cgroup2",
                path,
                c"cgroup2",
                MS_NOSUID | MS_NODEV | MS_NOEXEC,
                None,
            )?;
        }
        if syscall::filesystem_type(path)? != MAGIC {
            return Err(Errno::EINVAL);
        }
        match syscall::mkdir(ROOT, 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
        let dir = syscall::open(ROOT, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)?;
        syscall::trusted_directory(&dir)?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            log.info(format_args!("Initializing cgroups v2"));
            true
        }
        Err(e) => {
            log.warn(format_args!(
                "cgroups v2 unavailable: {e}; using main-process supervision"
            ));
            false
        }
    }
}

pub struct Group {
    root: Fd,
    name: TextBuffer<256>,
    pub dir: Fd,
}
impl Group {
    pub fn create(name: &str, serial: u64) -> Result<Self> {
        let mut leaf = TextBuffer::new();
        let _ = write!(leaf, "{name}.{serial}\0");
        if leaf.truncated() {
            return Err(Errno::EINVAL);
        }
        if syscall::filesystem_type(c"/sys/fs/cgroup")? != MAGIC {
            return Err(Errno::EINVAL);
        }
        // A separate cgroup manager can remove empty directories. Recreate
        // only our root and verify it is still on the cgroup filesystem.
        match syscall::mkdir(ROOT, 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
        let root = syscall::open(ROOT, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)?;
        syscall::trusted_directory(&root)?;
        if syscall::file_identity(&root)?.0 != syscall::directory(c"/sys/fs/cgroup")?.mount_id {
            return Err(Errno::EINVAL);
        }
        let c = CStr::from_bytes_with_nul(leaf.as_bytes()).map_err(|_| Errno::EINVAL)?;
        syscall::mkdir_at(&root, c, 0o755)?;
        let dir = match syscall::open_at(&root, c, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        {
            Ok(d) => d,
            Err(e) => {
                let _ = syscall::unlink_at(&root, c, true);
                return Err(e);
            }
        };
        Ok(Self {
            root,
            name: leaf,
            dir,
        })
    }
    fn name(&self) -> Result<&CStr> {
        CStr::from_bytes_with_nul(self.name.as_bytes()).map_err(|_| Errno::EINVAL)
    }
    fn same_name(&self) -> Result<bool> {
        match syscall::open_at(
            &self.root,
            self.name()?,
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
        ) {
            Err(e) if matches!(e.0, 2 | 19) => Ok(false),
            Err(e) => Err(e),
            Ok(current) => {
                let a = syscall::file_identity(&self.dir)?;
                let b = syscall::file_identity(&current)?;
                Ok(a.0 == b.0 && a.1 == b.1)
            }
        }
    }
    fn removed(&self) -> Result<bool> {
        // Linux 5.15 kernfs can report nonzero directory nlink even after
        // removal. The mandatory cgroup.events file, looked up relative to
        // the pinned directory, is a better liveness test. Renaming a live
        // cgroup leaves this file available. Never infer death from its name.
        match syscall::open_at(
            &self.dir,
            c"cgroup.events",
            O_RDONLY | O_CLOEXEC | O_NOFOLLOW,
        ) {
            Ok(fd) => match ack_events(&fd) {
                Ok(()) => Ok(false),
                Err(e) if matches!(e.0, 2 | 19) => Ok(true),
                Err(e) => Err(e),
            },
            Err(e) if matches!(e.0, 2 | 19) => Ok(true),
            Err(e) => Err(e),
        }
    }
    pub fn kill(&self) -> Result<()> {
        match syscall::open_at(&self.dir, c"cgroup.kill", O_WRONLY | O_CLOEXEC | O_NOFOLLOW) {
            Ok(fd) => match syscall::write_all(fd.raw(), b"1") {
                Err(e) if matches!(e.0, 2 | 19) && self.removed()? => Ok(()),
                other => other,
            },
            Err(e) if matches!(e.0, 2 | 19) && self.removed()? => Ok(()),
            Err(e) => Err(e),
        }
    }
    /// Kernfs exposes POLLPRI on population changes. A normal read acknowledges
    /// the change; EPOLLIN alone would be permanently readable.
    pub fn watch(&self, epoll: &Fd, token: u64) -> Result<Fd> {
        let fd = syscall::open_at(
            &self.dir,
            c"cgroup.events",
            O_RDONLY | O_CLOEXEC | O_NOFOLLOW,
        )?;
        ack_events(&fd)?;
        syscall::epoll_watch(epoll, &fd, token, 0x002, false)?;
        Ok(fd)
    }
    /// True only when the original group is gone or known empty.
    pub fn empty(&self) -> Result<bool> {
        let fd = match syscall::open_at(
            &self.dir,
            c"cgroup.events",
            O_RDONLY | O_CLOEXEC | O_NOFOLLOW,
        ) {
            Ok(fd) => fd,
            Err(e) if matches!(e.0, 2 | 19) && self.removed()? => return Ok(true),
            Err(e) => return Err(e),
        };
        let mut b = [0; 512];
        let n = match syscall::read(&fd, &mut b) {
            Err(e) if matches!(e.0, 2 | 19) && self.removed()? => return Ok(true),
            other => other?,
        };
        if n == 0 && self.removed()? {
            return Ok(true);
        }
        parse_populated(&b[..n])
    }
    /// Retire the owned group. A replacement path is never removed.
    pub fn retire(&self) -> Result<bool> {
        if !self.empty()? {
            return Ok(false);
        }
        if self.removed()? {
            return Ok(true);
        }
        // cgroup.events is recursive: if empty, nested groups can be pruned.
        // Never remove a pathname which no longer identifies our group.
        if !self.same_name()? {
            return Err(Errno(116));
        }
        if !prune_empty(&self.dir)? {
            return Ok(false);
        }
        if !self.same_name()? {
            // Renamed or replaced: retain ownership until externally deleted.
            return Err(Errno(116)); // ESTALE
        }
        match syscall::unlink_at(&self.root, self.name()?, true) {
            Ok(()) => Ok(true),
            Err(Errno::ENOENT) => self.removed(),
            Err(e) if matches!(e.0, 16 | 39) => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// Bounded best-effort graceful termination of the original subtree.
    /// A final cgroup.kill still covers concurrent forks and incomplete scans.
    pub fn terminate(&self, skip: Option<i32>, signal: i32) -> Result<()> {
        if self.removed()? {
            return Ok(());
        }
        let mount = syscall::open(
            c"/sys/fs/cgroup",
            O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
        )?;
        let mut entries = crate::limits::CGROUP_SCAN_BUDGET;
        let mut tasks = crate::limits::PROCESSES;
        terminate_tree(&mount, &self.dir, skip, signal, 0, &mut entries, &mut tasks)
    }
    pub fn contains(&self, pid: i32) -> Result<bool> {
        let mount = syscall::open(
            c"/sys/fs/cgroup",
            O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
        )?;
        contains_pid(&mount, &self.dir, pid)
    }
}

// Read membership after opening the pidfd. Compare kernel identities, not
// spelling; the process may legitimately be in a renamed cgroup. Only exact
// membership is accepted here (the recursive walker checks each child).
fn contains_pid(mount: &Fd, dir: &Fd, pid: i32) -> Result<bool> {
    let mut p = TextBuffer::<64>::new();
    let _ = write!(p, "/proc/{pid}/cgroup\0");
    let mut b = [0; 4096];
    let text = crate::config::read_file(
        CStr::from_bytes_with_nul(p.as_bytes()).map_err(|_| Errno::EINVAL)?,
        &mut b,
        false,
    )?;
    let Some(relative) = text
        .lines()
        .find_map(|line| line.strip_prefix("0::/").filter(|p| !p.is_empty()))
    else {
        return Ok(false);
    };
    let mut name = TextBuffer::<4096>::new();
    let _ = write!(name, "{relative}\0");
    if name.truncated() {
        return Err(Errno::EINVAL);
    }
    let current = syscall::open_beneath(
        mount,
        CStr::from_bytes_with_nul(name.as_bytes()).map_err(|_| Errno::EINVAL)?,
        true,
    )?;
    let a = syscall::file_identity(dir)?;
    let b = syscall::file_identity(&current)?;
    Ok(a.0 == b.0 && a.1 == b.1)
}
fn terminate_members(
    mount: &Fd,
    dir: &Fd,
    skip: Option<i32>,
    signal: i32,
    budget: &mut usize,
) -> Result<()> {
    let fd = syscall::open_at(dir, c"cgroup.procs", O_RDONLY | O_CLOEXEC | O_NOFOLLOW)?;
    let mut buf = [0u8; 4096];
    let mut number = [0u8; 16];
    let mut used = 0;
    loop {
        let n = match syscall::read(&fd, &mut buf) {
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return if used == 0 { Ok(()) } else { Err(Errno::EIO) };
        }
        for &b in &buf[..n] {
            if b == b'\n' {
                *budget = budget.checked_sub(1).ok_or(Errno(7))?;
                if let Ok(pid) = core::str::from_utf8(&number[..used])
                    .unwrap_or("")
                    .parse::<i32>()
                {
                    if pid > 1 && skip != Some(pid) {
                        if let Ok(pfd) = syscall::pidfd_open(pid) {
                            if contains_pid(mount, dir, pid).unwrap_or(false) {
                                let _ = syscall::pidfd_signal(&pfd, signal);
                            }
                        }
                    }
                }
                used = 0;
            } else if used < number.len() {
                number[used] = b;
                used += 1;
            } else {
                return Err(Errno::EINVAL);
            }
        }
    }
}
fn terminate_tree(
    mount: &Fd,
    dir: &Fd,
    skip: Option<i32>,
    signal: i32,
    depth: usize,
    entries: &mut usize,
    tasks: &mut usize,
) -> Result<()> {
    if depth > crate::limits::CGROUP_DEPTH {
        return Err(Errno(7));
    }
    terminate_members(mount, dir, skip, signal, tasks)?;
    syscall::rewind(dir)?;
    let mut bytes = [0u8; 4096];
    loop {
        let n = match syscall::getdents(dir, &mut bytes) {
            Err(Errno::EINTR) => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(());
        }
        for entry in yaid_common::kernel_records::directory_entries(&bytes[..n]) {
            *entries = entries.checked_sub(1).ok_or(Errno(7))?;
            let entry = entry?;
            let name = entry.name;
            if entry.kind != yaid_common::kernel_records::DT_DIR
                || matches!(name.to_bytes(), b"." | b"..")
            {
                continue;
            }
            match syscall::open_at(dir, name, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW) {
                Ok(child) => {
                    terminate_tree(mount, &child, skip, signal, depth + 1, entries, tasks)?
                }
                Err(e) if matches!(e.0, 2 | 19) => {}
                Err(e) => return Err(e),
            }
        }
    }
}
/// Return the next child directory, ignoring pseudo-files. No pathname escape.
fn next_child(dir: &Fd, budget: &mut usize) -> Result<Option<TextBuffer<256>>> {
    syscall::rewind(dir)?;
    let mut bytes = [0u8; 4096];
    loop {
        let n = match syscall::getdents(dir, &mut bytes) {
            Err(Errno::EINTR) => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(None);
        }
        for entry in yaid_common::kernel_records::directory_entries(&bytes[..n]) {
            *budget = budget.checked_sub(1).ok_or(Errno(7))?;
            let entry = entry?;
            let name = entry.name;
            if entry.kind != yaid_common::kernel_records::DT_DIR
                || matches!(name.to_bytes(), b"." | b"..")
            {
                continue;
            }
            let mut out = TextBuffer::new();
            let name = name.to_str().map_err(|_| Errno::EINVAL)?;
            let _ = write!(out, "{name}\0");
            if out.truncated() {
                return Err(Errno::EINVAL);
            }
            return Ok(Some(out));
        }
    }
}
fn prune_empty(root: &Fd) -> Result<bool> {
    const DEPTH: usize = crate::limits::CGROUP_DEPTH;
    let mut dirs: [Option<Fd>; DEPTH] = [const { None }; DEPTH];
    let mut names: [TextBuffer<256>; DEPTH] = core::array::from_fn(|_| TextBuffer::new());
    let mut depth = 0;
    let mut budget = crate::limits::CGROUP_SCAN_BUDGET;
    loop {
        let parent = if depth == 0 {
            root
        } else {
            dirs[depth - 1].as_ref().ok_or(Errno::EIO)?
        };
        match next_child(parent, &mut budget) {
            Ok(Some(name)) => {
                if depth == DEPTH {
                    return Ok(false);
                }
                let c = CStr::from_bytes_with_nul(name.as_bytes()).map_err(|_| Errno::EINVAL)?;
                match syscall::open_at(parent, c, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW) {
                    Ok(fd) => {
                        dirs[depth] = Some(fd);
                        names[depth] = name;
                        depth += 1;
                    }
                    Err(Errno::ENOENT) => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(None) if depth == 0 => return Ok(true),
            Ok(None) => {
                depth -= 1;
                let old = dirs[depth].take().ok_or(Errno::EIO)?;
                let parent = if depth == 0 {
                    root
                } else {
                    dirs[depth - 1].as_ref().ok_or(Errno::EIO)?
                };
                let c = CStr::from_bytes_with_nul(names[depth].as_bytes())
                    .map_err(|_| Errno::EINVAL)?;
                // Compare identity again before removal. A concurrently populated
                // directory cannot be rmdir'ed by the kernel.
                match syscall::open_at(parent, c, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW) {
                    Ok(new) if syscall::file_identity(&old)? == syscall::file_identity(&new)? => {
                        match syscall::unlink_at(parent, c, true) {
                            Ok(()) | Err(Errno::ENOENT) => {}
                            Err(e) if matches!(e.0, 16 | 39) => return Ok(false),
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(_) | Err(Errno::ENOENT) => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.0 == 7 => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}
pub fn ack_events(fd: &Fd) -> Result<()> {
    syscall::rewind(fd)?;
    let mut bytes = [0; 512];
    let n = syscall::read(fd, &mut bytes)?;
    parse_populated(&bytes[..n]).map(|_| ())
}
fn parse_populated(bytes: &[u8]) -> Result<bool> {
    for line in bytes.split(|&b| b == b'\n') {
        match line {
            b"populated 0" => return Ok(true),
            b"populated 1" => return Ok(false),
            _ => {}
        }
    }
    Err(Errno::EIO)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn populated_requires_explicit_value() {
        assert_eq!(parse_populated(b"populated 0\nfrozen 0\n"), Ok(true));
        assert_eq!(parse_populated(b"populated 1\n"), Ok(false));
        assert!(parse_populated(b"frozen 0\n").is_err());
    }
}
