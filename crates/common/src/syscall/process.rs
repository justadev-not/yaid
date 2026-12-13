//! Process creation, credentials, reaping and child descriptor setup.
use super::*;

#[derive(Clone, Copy, Debug)]
pub struct ChildExit {
    pub pid: i32,
    pub code: i32,
    pub status: i32,
}
/// Reap any exited child, including an adopted orphan. ECHILD and a zero PID
/// both mean there is no more work now. No process record is needed to reap.
pub fn reap_one() -> Result<Option<ChildExit>> {
    wait_child(P_ALL, 0, WEXITED | WNOHANG)
}
pub fn peek_child() -> Result<Option<ChildExit>> {
    wait_child(P_ALL, 0, WEXITED | WNOHANG | WNOWAIT)
}
pub fn reap_pid(pid: i32) -> Result<Option<ChildExit>> {
    if pid <= 0 {
        return Err(Errno::EINVAL);
    }
    wait_child(P_PID, pid as usize, WEXITED | WNOHANG)
}
fn wait_child(kind: usize, id: usize, flags: usize) -> Result<Option<ChildExit>> {
    let mut info = ChildInfo([0; 128]);
    // SAFETY: info is a correctly sized/aligned kernel siginfo; no rusage requested.
    let result = decode(unsafe {
        call(
            nr::WAITID,
            [kind, id, &mut info as *mut ChildInfo as usize, flags, 0, 0],
        )
    });
    match result {
        Err(Errno::ECHILD) => Ok(None),
        Err(error) => Err(error),
        Ok(_) if info.pid() == 0 => Ok(None),
        Ok(_) if info.pid() > 0 => Ok(Some(ChildExit {
            pid: info.pid(),
            code: info.code(),
            status: info.status(),
        })),
        Ok(_) => Err(Errno::EIO),
    }
}

/// Test instrumentation only: fork a copy of the current single-threaded
/// process with separate address space. Not the production service API.
/// # Safety
/// Caller must be single-threaded, must not resume daemon logic in the child,
/// and must not rely on Rust destructors to run after the child exits.
#[cfg(feature = "boot-probe")]
pub unsafe fn fork_probe() -> Result<i32> {
    let args = CloneArgs {
        flags: 0,
        pidfd: 0,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: SIGCHLD as u64,
        stack: 0,
        stack_size: 0,
        tls: 0,
        set_tid: 0,
        set_tid_size: 0,
        cgroup: 0,
    };
    // SAFETY: separate process memory, kernel ABI args, no shared stack.
    decode(unsafe {
        call(
            nr::CLONE3,
            [
                &args as *const CloneArgs as usize,
                size_of::<CloneArgs>(),
                0,
                0,
                0,
                0,
            ],
        )
    })
    .map(|pid| pid as i32)
}
pub fn signal_pid(pid: i32, signal: i32) -> Result<()> {
    // Restrict this helper to positive process IDs; never broadcast.
    if pid <= 0 {
        return Err(Errno::EINVAL);
    }
    // SAFETY: scalar arguments only. Used by the test probe, not supervision.
    decode(unsafe { call(nr::KILL, [pid as usize, signal as usize, 0, 0, 0, 0]) }).map(|_| ())
}

/// Replace stderr in a freshly spawned child before exec. The source remains owned.
/// # Safety
/// No live descriptor owner may own fd 2 when it is replaced.
pub unsafe fn redirect_stderr(source: &Fd) -> Result<()> {
    // SAFETY: both descriptor numbers are valid; replacing fd 2 is intentional.
    if source.raw() == 2 {
        return Ok(());
    }
    decode(unsafe { call(nr::DUP3, [source.raw() as usize, 2, 0, 0, 0, 0]) }).map(|_| ())
}
/// Duplicate an owned descriptor above a reserved child descriptor number.
pub fn duplicate_above(fd: &Fd, minimum: i32) -> Result<Fd> {
    Fd::from_result(unsafe {
        call(
            nr::FCNTL,
            [
                fd.raw() as usize,
                F_DUPFD_CLOEXEC,
                minimum as usize,
                0,
                0,
                0,
            ],
        )
    })
}
/// Child-only: retain exactly the requested readiness descriptor across exec.
/// # Safety
/// The caller must be in a child before exec and must not use or drop a previous owner of the destination afterward.
pub unsafe fn inherit_readiness(fd: &Fd, target: i32) -> Result<()> {
    if !(3..=1023).contains(&target) {
        return Err(Errno::EINVAL);
    }
    if fd.raw() == target {
        decode(unsafe { call(nr::FCNTL, [target as usize, F_SETFD, 0, 0, 0, 0]) }).map(|_| ())
    } else {
        decode(unsafe { call(nr::DUP3, [fd.raw() as usize, target as usize, 0, 0, 0, 0]) })
            .map(|_| ())
    }
}
pub fn pipe() -> Result<(Fd, Fd)> {
    let mut fds = [-1i32; 2];
    // SAFETY: pipe2 writes two descriptors into the array.
    decode(unsafe {
        call(
            nr::PIPE2,
            [
                fds.as_mut_ptr() as usize,
                O_CLOEXEC | O_NONBLOCK,
                0,
                0,
                0,
                0,
            ],
        )
    })?;
    Ok((Fd(fds[0]), Fd(fds[1])))
}

pub fn pidfd_open(pid: i32) -> Result<Fd> {
    if pid <= 1 {
        return Err(Errno::EINVAL);
    }
    // SAFETY: scalar arguments only.
    Fd::from_result(unsafe { call(nr::PIDFD_OPEN, [pid as usize, 0, 0, 0, 0, 0]) })
}

pub fn pidfd_signal(fd: &Fd, signal: i32) -> Result<()> {
    // SAFETY: no siginfo; kernel checks descriptor kind and signal.
    decode(unsafe {
        call(
            nr::PIDFD_SEND_SIGNAL,
            [fd.raw() as usize, signal as usize, 0, 0, 0, 0],
        )
    })
    .map(|_| ())
}

/// Create a private, single-threaded child and return its pidfd atomically.
/// The child closure must never return; it runs in the copied address space.
/// # Safety
/// Caller must be single-threaded, and the child must exit or exec without
/// returning to the parent's control flow.
pub unsafe fn spawn(child: impl FnOnce() -> core::convert::Infallible) -> Result<(i32, Fd)> {
    unsafe { spawn_in(None, child) }
}

/// Create the child directly in an optional cgroup v2 directory.
/// # Safety
/// Same as `spawn`: single-threaded caller, and the child must exec or exit.
pub unsafe fn spawn_in(
    group: Option<&Fd>,
    child: impl FnOnce() -> core::convert::Infallible,
) -> Result<(i32, Fd)> {
    let mut pidfd = -1i32;
    let args = CloneArgs {
        flags: CLONE_PIDFD
            | if group.is_some() {
                CLONE_INTO_CGROUP
            } else {
                0
            },
        pidfd: &mut pidfd as *mut i32 as u64,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: SIGCHLD as u64,
        stack: 0,
        stack_size: 0,
        tls: 0,
        set_tid: 0,
        set_tid_size: 0,
        cgroup: group.map_or(0, |fd| fd.raw() as u64),
    };
    // SAFETY: no shared memory/stack/files, pidfd output valid in parent.
    let pid = decode(unsafe {
        call(
            nr::CLONE3,
            [
                &args as *const _ as usize,
                size_of::<CloneArgs>(),
                0,
                0,
                0,
                0,
            ],
        )
    })?;
    if pid == 0 {
        match child() {}
    }
    Ok((pid as i32, Fd(pidfd)))
}

pub struct Credentials<'a> {
    pub uid: u32,
    pub gid: u32,
    pub groups: &'a [u32],
    pub umask: u32,
}

/// # Safety
/// Fresh single-threaded child only; standard fds must not have live owners.
pub unsafe fn child_setup(
    cwd: &CStr,
    credentials: Credentials<'_>,
    signals: &[i32],
    null_output: bool,
    null_input: bool,
) -> Result<()> {
    unsafe { child_setup_tty(cwd, credentials, signals, null_output, null_input, None) }
}
/// # Safety
/// Fresh single-threaded child only; standard fds must be open and unowned.
/// This changes process credentials, signals, session and descriptor flags.
pub unsafe fn child_setup_tty(
    cwd: &CStr,
    credentials: Credentials<'_>,
    signals: &[i32],
    null_output: bool,
    null_input: bool,
    tty: Option<&CStr>,
) -> Result<()> {
    // Child-only operations. All inherited descriptors >= 3 are marked CLOEXEC,
    // including the execution error pipe, which stays usable until exec.
    // SAFETY: scalar syscalls and valid C strings / group slice / signal records.
    unsafe {
        decode(call(nr::SETSID, [0; 6]))?;
        decode(call(
            nr::CLOSE_RANGE,
            [3, u32::MAX as usize, CLOSE_RANGE_CLOEXEC, 0, 0, 0],
        ))?;
        if let Some(path) = tty {
            let fd = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC | O_NOFOLLOW)?;
            // Never forcibly steal a controlling terminal from another session.
            decode(call(nr::IOCTL, [fd.raw() as usize, TIOCSCTTY, 0, 0, 0, 0]))?;
            duplicate_standard(fd.raw())?;
        } else if null_output || null_input {
            let fd = open(c"/dev/null", O_RDWR | O_CLOEXEC)?;
            for target in 0..=2 {
                if (target == 0 && !null_input) || (target != 0 && !null_output) {
                    continue;
                }
                if target != fd.raw() {
                    decode(call(
                        nr::DUP3,
                        [fd.raw() as usize, target as usize, 0, 0, 0, 0],
                    ))?;
                }
            }
        }
        for &sig in signals {
            let action = SigAction {
                handler: 0,
                flags: 0,
                #[cfg(not(target_arch = "riscv64"))]
                restorer: 0,
                mask: 0,
            };
            decode(call(
                nr::RT_SIGACTION,
                [sig as usize, &action as *const _ as usize, 0, 8, 0, 0],
            ))?;
        }
        let empty = 0u64;
        decode(call(
            nr::RT_SIGPROCMASK,
            [SIG_SETMASK, &empty as *const _ as usize, 0, 8, 0, 0],
        ))?;
        decode(call(
            nr::SETGROUPS,
            [
                credentials.groups.len(),
                credentials.groups.as_ptr() as usize,
                0,
                0,
                0,
                0,
            ],
        ))?;
        let gid = credentials.gid as usize;
        decode(call(nr::SETRESGID, [gid, gid, gid, 0, 0, 0]))?;
        let uid = credentials.uid as usize;
        decode(call(nr::SETRESUID, [uid, uid, uid, 0, 0, 0]))?;
        decode(call(nr::CHDIR, [cwd.as_ptr() as usize, 0, 0, 0, 0, 0]))?;
        call(nr::UMASK, [credentials.umask as usize, 0, 0, 0, 0, 0]);
    }
    Ok(())
}

pub fn exec<const A: usize, const E: usize>(
    path: &CStr,
    args: &[&CStr],
    env: &[&CStr],
) -> Result<()> {
    if args.is_empty() || args.len() >= A || env.len() >= E {
        return Err(Errno::EINVAL);
    }
    let mut argv = [0usize; A];
    let mut envp = [0usize; E];
    for (out, arg) in argv.iter_mut().zip(args) {
        *out = arg.as_ptr() as usize;
    }
    for (out, value) in envp.iter_mut().zip(env) {
        *out = value.as_ptr() as usize;
    }
    // SAFETY: all strings and null-terminated pointer vectors live through execve.
    decode(unsafe {
        call(
            nr::EXECVE,
            [
                path.as_ptr() as usize,
                argv.as_ptr() as usize,
                envp.as_ptr() as usize,
                0,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}
