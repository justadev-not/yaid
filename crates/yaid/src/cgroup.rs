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
            Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) => Ok(false),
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
                Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) => Ok(true),
                Err(e) => Err(e),
            },
            Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) => Ok(true),
            Err(e) => Err(e),
        }
    }
    pub fn kill(&self) -> Result<()> {
        match syscall::open_at(&self.dir, c"cgroup.kill", O_WRONLY | O_CLOEXEC | O_NOFOLLOW) {
            Ok(fd) => match syscall::write_all(fd.raw(), b"1") {
                Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) && self.removed()? => Ok(()),
                other => other,
            },
            Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) && self.removed()? => Ok(()),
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
        syscall::epoll_watch(epoll, &fd, token, EPOLLPRI, false)?;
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
            Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) && self.removed()? => {
                return Ok(true);
            }
            Err(e) => return Err(e),
        };
        let mut b = [0; 512];
        let n = match syscall::read(&fd, &mut b) {
            Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) && self.removed()? => {
                return Ok(true);
            }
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
            return Err(Errno::ESTALE);
        }
        if !prune_empty(&self.dir)? {
            return Ok(false);
        }
        if !self.same_name()? {
            // Renamed or replaced: retain ownership until externally deleted.
            return Err(Errno::ESTALE); // ESTALE
        }
        match syscall::unlink_at(&self.root, self.name()?, true) {
            Ok(()) => Ok(true),
            Err(Errno::ENOENT) => self.removed(),
            Err(e) if matches!(e, Errno::EBUSY | Errno::ENOTEMPTY) => Ok(false),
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
        let mut tasks = crate::limits::CGROUP_TASK_BUDGET;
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
    let bytes = syscall::read_file_bytes(
        CStr::from_bytes_with_nul(p.as_bytes()).map_err(|_| Errno::EINVAL)?,
        &mut b,
    )?;
    let Some(relative) = bytes
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"0::/").filter(|p| !p.is_empty()))
    else {
        return Ok(false);
    };
    let mut name = [0; 4096];
    if relative.len() >= name.len() {
        return Err(Errno::EINVAL);
    }
    name[..relative.len()].copy_from_slice(relative);
    let current = syscall::open_beneath(
        mount,
        CStr::from_bytes_with_nul(&name[..relative.len() + 1]).map_err(|_| Errno::EINVAL)?,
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
                *budget = budget.checked_sub(1).ok_or(Errno::E2BIG)?;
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
        return Err(Errno::E2BIG);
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
            *entries = entries.checked_sub(1).ok_or(Errno::E2BIG)?;
            let entry = entry?;
            let name = entry.name;
            if entry.kind != yaid_common::kernel_records::DT_DIR
                || matches!(name.to_bytes(), b"." | b"..")
            {
                continue;
            }
            match syscall::open_beneath(dir, name, true) {
                Ok(child) => {
                    terminate_tree(mount, &child, skip, signal, depth + 1, entries, tasks)?
                }
                Err(e) if matches!(e, Errno::ENOENT | Errno::ENODEV) => {}
                Err(e) => return Err(e),
            }
        }
    }
}
/// Return the next child directory, ignoring pseudo-files. No pathname escape.
fn next_child(dir: &Fd, budget: &mut usize) -> Result<Option<[u8; 256]>> {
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
            *budget = budget.checked_sub(1).ok_or(Errno::E2BIG)?;
            let entry = entry?;
            let name = entry.name;
            if entry.kind != yaid_common::kernel_records::DT_DIR
                || matches!(name.to_bytes(), b"." | b"..")
            {
                continue;
            }
            let mut out = [0; 256];
            let bytes = name.to_bytes_with_nul();
            if bytes.len() > out.len() {
                return Err(Errno::EINVAL);
            }
            out[..bytes.len()].copy_from_slice(bytes);
            return Ok(Some(out));
        }
    }
}
// Keep only the current directory open. The relative path is rooted at the
// original descriptor, and a leaf is rechecked by identity before unlinking.
// This avoids a descriptor and a stack frame per nesting level. A pass that
// prunes any leaves may yield and resume from the root next time.
fn prune_empty(root: &Fd) -> Result<bool> {
    prune_with_budget(root, crate::limits::CGROUP_SCAN_BUDGET)
}

fn prune_with_budget(root: &Fd, mut budget: usize) -> Result<bool> {
    let mut path = [0u8; crate::limits::PATH_BYTES];
    let mut len = 0;
    let mut current: Option<Fd> = None;
    let mut progress = false;
    while budget > 0 {
        let dir = current.as_ref().unwrap_or(root);
        let child = match next_child(dir, &mut budget) {
            Err(Errno::E2BIG) if budget == 0 => break,
            other => other?,
        };
        match child {
            Some(name) => {
                let name = CStr::from_bytes_until_nul(&name).map_err(|_| Errno::EINVAL)?;
                let child = match syscall::open_beneath(dir, name, true) {
                    Ok(fd) => fd,
                    Err(Errno::ENOENT) => continue,
                    Err(e) => return Err(e),
                };
                let bytes = name.to_bytes();
                let end = len + usize::from(len != 0) + bytes.len();
                if end >= path.len() {
                    return Err(Errno::ENAMETOOLONG);
                }
                if len != 0 {
                    path[len] = b'/';
                    len += 1;
                }
                path[len..end].copy_from_slice(bytes);
                len = end;
                path[len] = 0;
                current = Some(child);
            }
            None if len == 0 => return Ok(true),
            None => {
                let leaf = current.take().ok_or(Errno::EIO)?;
                let slash = path[..len].iter().rposition(|&b| b == b'/');
                let start = slash.map_or(0, |i| i + 1);
                let mut name = [0u8; 256];
                name[..len - start].copy_from_slice(&path[start..len]);
                let name = CStr::from_bytes_until_nul(&name).map_err(|_| Errno::EINVAL)?;
                len = slash.unwrap_or(0);
                path[len] = 0;
                current = if len == 0 {
                    None
                } else {
                    let relative =
                        CStr::from_bytes_with_nul(&path[..len + 1]).map_err(|_| Errno::EINVAL)?;
                    Some(syscall::open_beneath(root, relative, true)?)
                };
                let parent = current.as_ref().unwrap_or(root);
                match syscall::open_beneath(parent, name, true) {
                    Ok(new) if syscall::file_identity(&leaf)? == syscall::file_identity(&new)? => {
                        match syscall::unlink_at(parent, name, true) {
                            Ok(()) | Err(Errno::ENOENT) => progress = true,
                            Err(Errno::EBUSY | Errno::ENOTEMPTY) => return Ok(false),
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(_) => return Err(Errno::ESTALE),
                    Err(Errno::ENOENT) => progress = true,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    if progress {
        Ok(false)
    } else {
        Err(Errno::E2BIG)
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
    fn prune_deep_tree_with_non_utf8_names() {
        extern crate std;
        use std::{
            ffi::{CString, OsStr},
            fs,
            os::unix::ffi::OsStrExt,
        };
        let base = std::env::temp_dir().join(std::format!("yaid-prune-{}", syscall::getpid()));
        fs::create_dir(&base).unwrap();
        let mut path = base.clone();
        for _ in 0..48 {
            path.push(OsStr::from_bytes(b"x\xff"));
            fs::create_dir(&path).unwrap();
        }
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let root = syscall::open(&name, O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        let result = prune_empty(&root);
        let _ = fs::remove_dir_all(&base);
        assert_eq!(result, Ok(true));
    }
    #[test]
    fn pruning_shares_budget_across_directories() {
        extern crate std;
        use std::{ffi::CString, fs, os::unix::ffi::OsStrExt};
        let base = std::env::temp_dir().join(std::format!("yaid-budget-{}", syscall::getpid()));
        fs::create_dir(&base).unwrap();
        for i in 0..20 {
            fs::create_dir(base.join(std::format!("child-{i}"))).unwrap();
        }
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let root = syscall::open(&name, O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        let first = prune_with_budget(&root, 12);
        let remaining = fs::read_dir(&base).unwrap().count();
        let final_result = prune_empty(&root);
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(first, Ok(false));
        assert!(remaining > 0 && remaining < 20);
        assert_eq!(final_result, Ok(true));
    }
    #[test]
    fn populated_requires_explicit_value() {
        assert_eq!(parse_populated(b"populated 0\nfrozen 0\n"), Ok(true));
        assert_eq!(parse_populated(b"populated 1\n"), Ok(false));
        assert!(parse_populated(b"frozen 0\n").is_err());
    }
}
