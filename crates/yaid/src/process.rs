//! Process creation and identity validation. No raw syscalls or unsafe code.
use crate::{
    config::{self, Config, Kind, Service},
    event::SIGNALS,
    limits,
};
use core::{ffi::CStr, fmt::Write};
use yaid_common::{
    abi::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_RDONLY},
    fixed::TextBuffer,
    syscall::{self, Credentials, Errno, Fd, Result},
};

pub struct Process {
    pub pid: i32,
    pub pidfd: Fd,
    pub exec: Option<Fd>,
    pub notify: Option<Fd>,
    pub pipe_ready: bool,
    pub diagnostic: Option<Fd>,
}

pub fn launch(
    config: &Config,
    s: &Service,
    serial: u64,
    now: u64,
    group: Option<&Fd>,
) -> Result<Process> {
    let (reader, writer) = syscall::pipe()?;
    // Reserve the exec error channel if the requested inherited descriptor collides.
    let writer = if writer.raw() == i32::from(s.ready_fd) {
        syscall::duplicate_above(&writer, i32::from(s.ready_fd) + 1)?
    } else {
        writer
    };
    let (ready_reader, ready_writer) = if s.kind == Kind::Notify && s.ready_fd != 0 {
        let (r, w) = syscall::pipe()?;
        (Some(r), Some(w))
    } else {
        (None, None)
    };
    let (diagnostic, diagnostic_writer) = if s.stderr_log && cfg!(feature = "log-history") {
        let (r, w) = syscall::pipe()?;
        (Some(r), Some(w))
    } else {
        (None, None)
    };
    let mut address = TextBuffer::<100>::new();
    let _ = write!(address, "@yaid.notify.{now}.{serial}\0");
    let addr = CStr::from_bytes_with_nul(address.as_bytes()).map_err(|_| Errno::EINVAL)?;
    let notify = if s.kind == Kind::Notify && s.ready_fd == 0 {
        Some(syscall::notify_socket(addr)?)
    } else {
        None
    };
    let mut env_address = TextBuffer::<120>::new();
    let _ = write!(
        env_address,
        "NOTIFY_SOCKET={}\0",
        addr.to_str().map_err(|_| Errno::EINVAL)?
    );
    let notify_env =
        CStr::from_bytes_with_nul(env_address.as_bytes()).map_err(|_| Errno::EINVAL)?;
    let path = config.cstr(s.exec);
    let cwd = if config.cstr(s.cwd).is_empty() {
        c"/"
    } else {
        config.cstr(s.cwd)
    };
    let mut args = [c""; limits::ARGUMENTS + 1];
    args[0] = path;
    for (out, arg) in args[1..].iter_mut().zip(&s.args[..s.argc]) {
        *out = config.cstr(*arg);
    }
    let mut env = [c""; limits::ENVIRONMENT + 2];
    let mut envc = s.envc;
    for (out, item) in env.iter_mut().zip(&s.env[..s.envc]) {
        *out = config.cstr(*item);
    }
    if !env[..envc]
        .iter()
        .any(|e| e.to_bytes().starts_with(b"PATH="))
    {
        env[envc] = c"PATH=/usr/sbin:/usr/bin:/sbin:/bin";
        envc += 1;
    }
    if s.kind == Kind::Notify && s.ready_fd == 0 {
        env[envc] = notify_env;
        envc += 1;
    }
    // SAFETY: PID 1 has one thread; the closure always execs or exits.
    let (pid, pidfd) = unsafe {
        syscall::spawn_in(group, || {
            let credentials = Credentials {
                uid: s.uid,
                gid: s.gid,
                groups: &s.groups[..s.groupc],
                umask: s.umask,
            };
            let setup = syscall::child_setup_tty(
                cwd,
                credentials,
                &SIGNALS,
                s.null_output,
                s.null_input,
                (!config.cstr(s.tty).is_empty()).then(|| config.cstr(s.tty)),
            )
            .and_then(|_| {
                if let Some(fd) = &diagnostic_writer {
                    syscall::redirect_stderr(fd)?;
                }
                if let Some(fd) = &ready_writer {
                    syscall::inherit_readiness(fd, i32::from(s.ready_fd))?;
                }
                Ok(())
            });
            let (stage, error) = match setup {
                Err(e) => (1i32, e),
                Ok(()) => (
                    2,
                    syscall::exec::<{ limits::ARGUMENTS + 2 }, { limits::ENVIRONMENT + 3 }>(
                        path,
                        &args[..s.argc + 1],
                        &env[..envc],
                    )
                    .err()
                    .unwrap_or(Errno::EIO),
                ),
            };
            let mut report = [0u8; 8];
            report[..4].copy_from_slice(&stage.to_ne_bytes());
            report[4..].copy_from_slice(&error.0.to_ne_bytes());
            // Eight bytes <= PIPE_BUF; one write cannot interleave or partially
            // succeed on this nonblocking pipe. EINTR is retried once.
            if syscall::write(writer.raw(), &report) == Err(Errno::EINTR) {
                let _ = syscall::write(writer.raw(), &report);
            }
            syscall::exit(127);
        })
    }?;
    drop(writer);
    drop(diagnostic_writer);
    drop(ready_writer);
    Ok(Process {
        pid,
        pidfd,
        exec: Some(reader),
        notify: notify.or(ready_reader),
        pipe_ready: s.ready_fd != 0,
        diagnostic,
    })
}

pub fn close_registered(epoll: &Fd, fd: &mut Option<Fd>) {
    if let Some(fd) = fd.take() {
        let _ = syscall::epoll_remove(epoll, &fd);
    }
}

pub enum Exec {
    Pending,
    Complete,
    Failed(i32, Errno),
}
pub fn execution(process: &mut Process, epoll: &Fd) -> Result<Exec> {
    let Some(fd) = &process.exec else {
        return Ok(Exec::Complete);
    };
    let mut report = [0u8; 8];
    match syscall::read(fd, &mut report) {
        Err(Errno::EINTR | Errno::EAGAIN) => Ok(Exec::Pending),
        Ok(0) => {
            close_registered(epoll, &mut process.exec);
            Ok(Exec::Complete)
        }
        Ok(8) => {
            close_registered(epoll, &mut process.exec);
            Ok(Exec::Failed(
                i32::from_ne_bytes(report[..4].try_into().map_err(|_| Errno::EIO)?),
                Errno(i32::from_ne_bytes(
                    report[4..].try_into().map_err(|_| Errno::EIO)?,
                )),
            ))
        }
        Ok(_) => Err(Errno::EIO),
        Err(e) => Err(e),
    }
}

// SCM_CREDENTIALS authenticates the main PID, whose identity is pinned until
// the single authoritative reaper handles its exit. Legitimate UID changes
// after exec (privilege dropping) do not invalidate that identity.
pub fn notification(process: &Process) -> Result<bool> {
    let Some(fd) = &process.notify else {
        return Ok(false);
    };
    let mut message = [0u8; 1024];
    if process.pipe_ready {
        return match syscall::read(fd, &mut message) {
            Ok(0) => Err(Errno::EPIPE),
            Ok(n) => Ok(message[..n].contains(&b'\n')),
            Err(Errno::EAGAIN | Errno::EINTR) => Ok(false),
            Err(e) => Err(e),
        };
    }
    for _ in 0..limits::NOTIFY_BUDGET {
        match syscall::recv_notify(fd, &mut message) {
            Ok((n, pid, _sender)) if pid == process.pid => {
                if message[..n]
                    .split(|b| *b == b'\n')
                    .any(|line| line == b"READY=1")
                {
                    return Ok(true);
                }
            }
            Ok(_) | Err(Errno::EINVAL | Errno::EINTR) => {}
            Err(_) => break,
        }
    }
    Ok(false)
}

/// The launcher is still an unreaped zombie (waitid WNOWAIT). Its session
/// ID cannot be reused. Accept only an adopted child in that same session;
/// PID 1 is the only reaper, so its PID cannot be reused during validation.
/// With no owned cgroup, a detached daemon must use foreground or notify mode.
pub fn adopt(
    config: &Config,
    s: &Service,
    launcher: i32,
    #[cfg(feature = "cgroups")] group: Option<&crate::cgroup::Group>,
) -> Result<Process> {
    let mut bytes = [0u8; 64];
    let run = syscall::open(c"/run", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)?;
    let relative = config
        .cstr(s.pid_file)
        .to_bytes_with_nul()
        .get(5..)
        .ok_or(Errno::EINVAL)?;
    let relative = CStr::from_bytes_with_nul(relative).map_err(|_| Errno::EINVAL)?;
    let fd = syscall::open_beneath(&run, relative, true)?;
    let pid = config::read_open_file(&fd, &mut bytes, false)?
        .trim()
        .parse::<i32>()
        .map_err(|_| Errno::EINVAL)?;
    if pid <= 1 || pid == launcher {
        return Err(Errno::EINVAL);
    }
    let mut path = TextBuffer::<64>::new();
    let _ = write!(path, "/proc/{pid}/stat\0");
    let path = CStr::from_bytes_with_nul(path.as_bytes()).map_err(|_| Errno::EINVAL)?;
    let mut data = [0u8; 4096];
    let stat = config::read_file(path, &mut data, false)?;
    let mut fields = yaid_common::kernel_records::proc_stat_fields(stat.as_bytes())?;
    let state = fields.next().ok_or(Errno::EINVAL)?;
    let parent = fields
        .next()
        .and_then(|v| core::str::from_utf8(v).ok())
        .and_then(|v| v.parse::<i32>().ok())
        .ok_or(Errno::EINVAL)?;
    let _group = fields.next().ok_or(Errno::EINVAL)?;
    let session = fields
        .next()
        .and_then(|v| core::str::from_utf8(v).ok())
        .and_then(|v| v.parse::<i32>().ok())
        .ok_or(Errno::EINVAL)?;
    let associated = session == launcher;
    #[cfg(feature = "cgroups")]
    let associated = if let Some(group) = group {
        group.contains(pid)?
    } else {
        associated
    };
    if state == b"Z" || parent != 1 || !associated {
        return Err(Errno::EINVAL);
    }
    let pidfd = syscall::pidfd_open(pid)?;
    Ok(Process {
        pid,
        pidfd,
        exec: None,
        notify: None,
        pipe_ready: false,
        diagnostic: None,
    })
}
