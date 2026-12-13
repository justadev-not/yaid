//! Small recovery commands. All file/process operations are explicit.
use super::{ARGS, HELP, LINE, exact, number, report, say, text};
use core::{ffi::CStr, fmt::Write};
use yaid_common::{
    abi::*,
    admin,
    fixed::TextBuffer,
    protocol as p,
    syscall::{self, Errno, Fd, Result},
};
fn open_parent(path: &CStr) -> Result<(Fd, &CStr)> {
    let bytes = path.to_bytes();
    let slash = bytes.iter().rposition(|&b| b == b'/');
    let leaf = slash.map_or(0, |i| i + 1);
    let name =
        CStr::from_bytes_with_nul(&path.to_bytes_with_nul()[leaf..]).map_err(|_| Errno::EINVAL)?;
    if matches!(name.to_bytes(), b"" | b"." | b"..") {
        return Err(Errno::EINVAL);
    }
    let directory = match slash {
        Some(0) => &b"/"[..],
        Some(i) => &bytes[..i],
        None => &b"."[..],
    };
    let mut parent = [0; LINE + 1];
    if directory.len() >= parent.len() {
        return Err(Errno::EINVAL);
    }
    parent[..directory.len()].copy_from_slice(directory);
    let parent =
        CStr::from_bytes_with_nul(&parent[..directory.len() + 1]).map_err(|_| Errno::EINVAL)?;
    Ok((
        syscall::open(parent, O_RDONLY | O_DIRECTORY | O_CLOEXEC)?,
        name,
    ))
}
fn check_name(parent: &Fd, name: &CStr, expected: &Fd) -> Result<()> {
    let actual = syscall::open_at(parent, name, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW)?;
    if syscall::file_identity(expected)? != syscall::file_identity(&actual)? {
        return Err(Errno::ESTALE);
    }
    Ok(())
}
fn remove_owned(parent: &Fd, name: &CStr, fd: &Fd) {
    if check_name(parent, name, fd).is_ok() {
        let _ = syscall::unlink_at(parent, name, false);
    }
}
fn copy(src: &CStr, dst: &CStr) -> Result<()> {
    let from = syscall::open(src, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)?;
    syscall::regular_file(&from, false)?;
    let (parent, name) = open_parent(dst)?;
    let to = syscall::create_file_at(&parent, name)?;
    let mut b = [0; 4096];
    let result = (|| {
        loop {
            let n = match syscall::read(&from, &mut b) {
                Ok(n) => n,
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            };
            if n == 0 {
                return Ok(());
            }
            syscall::write_all(to.raw(), &b[..n])?;
        }
    })();
    if result.is_err() {
        remove_owned(&parent, name, &to);
    }
    result
}
// Replace a regular file only after the complete replacement was written.
// A same-directory temporary file makes rename atomic on the local filesystem.
fn write_file(path: &CStr, text: &[u8]) -> Result<()> {
    let (parent, name) = open_parent(path)?;
    let old = match syscall::open_at(
        &parent,
        name,
        O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW,
    ) {
        Ok(fd) => Some((syscall::regular_metadata(&fd)?, fd)),
        Err(Errno::ENOENT) => None,
        Err(e) => return Err(e),
    };
    let mut tmp = TextBuffer::<64>::new();
    let _ = write!(tmp, ".yaesh.{}.tmp\0", syscall::getpid());
    let temp = CStr::from_bytes_with_nul(tmp.as_bytes()).map_err(|_| Errno::EINVAL)?;
    let fd = syscall::create_file_at(&parent, temp)?;
    let result = (|| {
        syscall::write_all(fd.raw(), text)?;
        syscall::write_all(fd.raw(), b"\n")?;
        if let Some(((uid, gid, mode), _)) = &old {
            syscall::set_file_metadata(&fd, *uid, *gid, *mode)?;
        }
        syscall::fsync(&fd)?;
        check_name(&parent, temp, &fd)?;
        if let Some((_, original)) = &old {
            check_name(&parent, name, original)?;
        }
        syscall::rename_at(&parent, temp, name, old.is_some())
    })();
    if result.is_err() {
        remove_owned(&parent, temp, &fd);
        return result;
    }
    // Rename is already committed. An error here means durability is uncertain.
    syscall::fsync(&parent)
}
pub fn safe_print(b: &[u8]) {
    let mut out = [0u8; 256];
    for chunk in b.chunks(out.len()) {
        for (i, &c) in chunk.iter().enumerate() {
            out[i] = if c.is_ascii_graphic() || c == b' ' {
                c
            } else {
                b'?'
            };
        }
        say(&out[..chunk.len()]);
    }
}
fn list(path: &CStr, processes: bool) -> Result<()> {
    let fd = syscall::open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)?;
    let mut b = [0; 4096];
    loop {
        let n = match syscall::getdents(&fd, &mut b) {
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Ok(());
        }
        for entry in yaid_common::kernel_records::directory_entries(&b[..n]) {
            let name = entry?.name.to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            if processes {
                let Ok(pid) = core::str::from_utf8(name).unwrap_or("").parse::<i32>() else {
                    continue;
                };
                let mut p = TextBuffer::<64>::new();
                let _ = write!(p, "/proc/{pid}/comm\0");
                let mut data = [0; 256];
                if let Ok(path) = CStr::from_bytes_with_nul(p.as_bytes()) {
                    if let Ok(f) = syscall::open(path, O_RDONLY | O_CLOEXEC) {
                        if let Ok(k) = syscall::read(&f, &mut data) {
                            safe_print(name);
                            say(b" ");
                            safe_print(data[..k].strip_suffix(b"\n").unwrap_or(&data[..k]));
                            say(b"\n");
                        }
                    }
                }
            } else {
                safe_print(name);
                say(b"\n");
            }
        }
    }
}
fn run_external(args: &[&CStr]) -> Result<i32> {
    if args.is_empty() || !args[0].to_bytes().starts_with(b"/") {
        return Err(Errno::EINVAL);
    }
    // SAFETY: single-threaded; child executes or exits. It inherits the
    // recovery console and current directory, but no nonstandard descriptors.
    let (pid, _fd) = unsafe {
        syscall::spawn(|| {
            let _ = syscall::close_worker_descriptors();
            let e = syscall::exec::<{ ARGS + 1 }, 2>(
                args[0],
                args,
                &[c"PATH=/sbin:/bin:/usr/sbin:/usr/bin"],
            )
            .err()
            .unwrap_or(Errno::EIO);
            report(e);
            syscall::exit(127);
        })
    }?;
    loop {
        match syscall::reap_pid(pid) {
            Ok(Some(child)) => {
                let mut b = TextBuffer::<64>::new();
                if child.code == CLD_EXITED {
                    let _ = writeln!(b, "Exit status {}", child.status);
                } else {
                    let _ = writeln!(b, "Terminated by signal {}", child.status);
                }
                say(b.as_bytes());
                return Ok(if child.code == CLD_EXITED {
                    child.status
                } else {
                    128 + child.status
                });
            }
            Ok(None) => syscall::sleep_briefly(),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}
pub enum Outcome {
    Continue(i32),
    Exit,
}
pub fn command(args: &[&CStr], panic_mode: bool) -> Result<Outcome> {
    if args.is_empty() {
        return Ok(Outcome::Continue(0));
    }
    let cmd = args[0].to_bytes();
    match cmd {
        b"help" => {
            exact(args, 1)?;
            say(HELP);
        }
        b"exit" => {
            exact(args, 1)?;
            return Ok(Outcome::Exit);
        }
        b"pwd" => {
            exact(args, 1)?;
            let mut b = [0; LINE];
            let n = syscall::cwd(&mut b)?;
            safe_print(&b[..n.saturating_sub(1)]);
            say(b"\n");
        }
        b"cd" => {
            exact(args, 2)?;
            syscall::chdir(args[1])?;
        }
        b"ls" => {
            if args.len() > 2 {
                return Err(Errno::EINVAL);
            }
            list(args.get(1).copied().unwrap_or(c"."), false)?;
        }
        b"ps" => {
            exact(args, 1)?;
            list(c"/proc", true)?;
        }
        b"cat" => {
            exact(args, 2)?;
            let fd = syscall::open(args[1], O_RDONLY | O_CLOEXEC | O_NONBLOCK)?;
            syscall::regular_file(&fd, false)?;
            let mut b = [0; 4096];
            loop {
                let n = match syscall::read(&fd, &mut b) {
                    Ok(n) => n,
                    Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                };
                if n == 0 {
                    break;
                }
                for c in &mut b[..n] {
                    if !c.is_ascii_graphic() && !matches!(*c, b' ' | b'\n' | b'\t') {
                        *c = b'?';
                    }
                }
                syscall::write_all(1, &b[..n])?;
            }
        }
        b"write" => {
            exact(args, 3)?;
            write_file(args[1], args[2].to_bytes())?;
        }
        b"mkdir" => {
            exact(args, 2)?;
            syscall::mkdir(args[1], 0o755)?;
        }
        b"rm" | b"rmdir" => {
            exact(args, 2)?;
            syscall::unlink(args[1], cmd == b"rmdir")?;
        }
        b"cp" => {
            exact(args, 3)?;
            copy(args[1], args[2])?;
        }
        b"mv" => {
            exact(args, 3)?;
            syscall::rename(args[1], args[2])?;
        }
        b"chmod" => {
            exact(args, 3)?;
            let mode = u32::from_str_radix(text(args, 1)?, 8).map_err(|_| Errno::EINVAL)?;
            if mode > 0o7777 {
                return Err(Errno::EINVAL);
            }
            syscall::chmod(args[2], mode)?;
        }
        b"chown" => {
            exact(args, 4)?;
            syscall::chown(args[3], number(args, 1)?, number(args, 2)?)?;
        }
        b"mount" => {
            if !(4..=5).contains(&args.len()) {
                return Err(Errno::EINVAL);
            }
            syscall::mount(args[1], args[2], args[3], 0, args.get(4).copied())?;
        }
        b"umount" => {
            exact(args, 2)?;
            syscall::unmount(args[1])?;
        }
        b"kill" => {
            if !(2..=3).contains(&args.len()) {
                return Err(Errno::EINVAL);
            }
            let pid = number(args, 1)?;
            let sig = if args.len() == 3 {
                number(args, 2)?
            } else {
                15
            };
            if pid <= 1 || pid > i32::MAX as u32 || sig > 64 {
                return Err(Errno::EINVAL);
            }
            let fd = syscall::pidfd_open(pid as i32)?;
            syscall::pidfd_signal(&fd, sig as i32)?;
        }
        b"exec" => {
            return Ok(Outcome::Continue(run_external(&args[1..])?));
        }
        b"sync" => {
            exact(args, 1)?;
            syscall::sync();
        }
        b"remount-ro" | b"remount-rw" => {
            exact(args, 1)?;
            syscall::remount_root(cmd == b"remount-ro")?;
        }
        _ => {
            if let Some((op, named)) = admin::operation(cmd) {
                exact(args, if named { 2 } else { 1 })?;
                if panic_mode && matches!(op, p::REBOOT | p::POWEROFF | p::HALT) {
                    // The emergency reaper owns bounded termination and sync.
                    // Do not block this console on an unbounded direct sync.
                    syscall::signal_pid(
                        1,
                        match op {
                            p::REBOOT => SIGTERM,
                            p::POWEROFF => SIGUSR2,
                            _ => SIGUSR1,
                        },
                    )?;
                } else {
                    return Ok(Outcome::Continue(
                        if admin::request(op, args.get(1).map_or(&[][..], |a| a.to_bytes()))? {
                            0
                        } else {
                            1
                        },
                    ));
                }
            } else {
                say(b"Yet Another Unknown Command.\n");
                return Ok(Outcome::Continue(127));
            }
        }
    }
    Ok(Outcome::Continue(0))
}
