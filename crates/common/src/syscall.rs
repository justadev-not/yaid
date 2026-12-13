//! Narrow, typed Linux syscall wrappers. Pointer conversion and kernel ABI
//! details are kept here, out of the daemon's state-management code.
use crate::abi::*;
use crate::arch::{call, nr};
use core::{ffi::CStr, fmt, mem::size_of};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub i32);
impl Errno {
    pub const ENOENT: Self = Self(2);
    pub const EINTR: Self = Self(4);
    pub const EIO: Self = Self(5);
    pub const ECHILD: Self = Self(10);
    pub const EAGAIN: Self = Self(11);
    pub const EEXIST: Self = Self(17);
    pub const ENOTDIR: Self = Self(20);
    pub const EINVAL: Self = Self(22);
    pub const EPIPE: Self = Self(32);
    pub const EOPNOTSUPP: Self = Self(95);
}
impl fmt::Display for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            1 => "EPERM",
            2 => "ENOENT",
            3 => "ESRCH",
            4 => "EINTR",
            5 => "EIO",
            7 => "E2BIG",
            8 => "ENOEXEC",
            9 => "EBADF",
            10 => "ECHILD",
            11 => "EAGAIN",
            12 => "ENOMEM",
            13 => "EACCES",
            16 => "EBUSY",
            17 => "EEXIST",
            19 => "ENODEV",
            21 => "EISDIR",
            20 => "ENOTDIR",
            22 => "EINVAL",
            23 => "ENFILE",
            24 => "EMFILE",
            27 => "EFBIG",
            28 => "ENOSPC",
            30 => "EROFS",
            32 => "EPIPE",
            36 => "ENAMETOOLONG",
            38 => "ENOSYS",
            40 => "ELOOP",
            90 => "EMSGSIZE",
            95 => "EOPNOTSUPP",
            98 => "EADDRINUSE",
            110 => "ETIMEDOUT",
            111 => "ECONNREFUSED",
            116 => "ESTALE",
            _ => return write!(f, "errno {}", self.0),
        };
        write!(f, "{name} (errno {})", self.0)
    }
}
pub type Result<T> = core::result::Result<T, Errno>;

fn decode(raw: isize) -> Result<usize> {
    if (-4095..0).contains(&raw) {
        Err(Errno(-raw as i32))
    } else {
        Ok(raw as usize)
    }
}

/// Unique ownership of a kernel descriptor. close is never retried on Linux:
/// even after EINTR the descriptor number may already have been released.
#[derive(Debug)]
pub struct Fd(i32);
impl Fd {
    fn from_result(raw: isize) -> Result<Self> {
        decode(raw).map(|fd| Self(fd as i32))
    }
    pub fn raw(&self) -> i32 {
        self.0
    }
}
impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: this object owns this descriptor; close takes no pointer.
        let _ = unsafe { call(nr::CLOSE, [self.0 as usize, 0, 0, 0, 0, 0]) };
    }
}

pub fn getpid() -> i32 {
    // SAFETY: getpid has no arguments or failure modes on Linux.
    unsafe { call(nr::GETPID, [0; 6]) as i32 }
}
#[cfg(feature = "boot-probe")]
pub fn getppid() -> i32 {
    // SAFETY: getppid has no arguments.
    unsafe { call(nr::GETPPID, [0; 6]) as i32 }
}
pub fn exit(status: i32) -> ! {
    // SAFETY: exit_group has no pointer arguments and does not return on success.
    unsafe {
        call(nr::EXIT_GROUP, [status as usize, 0, 0, 0, 0, 0]);
    }
    loop {
        sleep_briefly();
    }
}
pub fn write(fd: i32, data: &[u8]) -> Result<usize> {
    // SAFETY: the slice is readable for the supplied length during this call.
    decode(unsafe {
        call(
            nr::WRITE,
            [fd as usize, data.as_ptr() as usize, data.len(), 0, 0, 0],
        )
    })
}
pub fn read(fd: &Fd, data: &mut [u8]) -> Result<usize> {
    // SAFETY: the slice is writable for the supplied length during this call.
    decode(unsafe {
        call(
            nr::READ,
            [
                fd.raw() as usize,
                data.as_mut_ptr() as usize,
                data.len(),
                0,
                0,
                0,
            ],
        )
    })
}
pub fn open(path: &CStr, flags: usize) -> Result<Fd> {
    open_at_raw(AT_FDCWD, path, flags)
}
pub fn open_at(dir: &Fd, path: &CStr, flags: usize) -> Result<Fd> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    open_at_raw(dir.raw(), path, flags)
}
fn single_component(path: &CStr) -> bool {
    let b = path.to_bytes();
    !b.is_empty() && !b.contains(&b'/') && !matches!(b, b"." | b"..")
}
fn open_at_raw(dir: i32, path: &CStr, flags: usize) -> Result<Fd> {
    // No creating opens are supported by this wrapper.
    if flags & !(O_RDWR | O_WRONLY | O_NOCTTY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW | O_DIRECTORY)
        != 0
        || flags & 3 == 3
    {
        return Err(Errno::EINVAL);
    }
    // SAFETY: CStr guarantees NUL termination; mode is zero.
    Fd::from_result(unsafe {
        call(
            nr::OPENAT,
            [dir as usize, path.as_ptr() as usize, flags, 0, 0, 0],
        )
    })
}

/// Attach standard descriptors to the system console. Run once before
/// creating other owned descriptors; replacing 0..2 is intentional.
pub fn install_console() -> Result<()> {
    let fd = open(c"/dev/console", O_RDWR | O_NOCTTY | O_NOFOLLOW)?;
    let original = fd.raw();
    // If open filled a vacant standard descriptor, it must remain open.
    // No O_CLOEXEC was requested, so all three are suitable for child exec.
    if original <= 2 {
        core::mem::forget(fd);
    } else {
        let result = duplicate_standard(original);
        drop(fd);
        return result;
    }
    duplicate_standard(original)
}
fn duplicate_standard(original: i32) -> Result<()> {
    for target in 0..=2 {
        if target == original {
            continue;
        }
        // SAFETY: the original is open and replacing a standard fd is intentional.
        decode(unsafe { call(nr::DUP3, [original as usize, target as usize, 0, 0, 0, 0]) })?;
    }
    Ok(())
}

pub fn mkdir(path: &CStr, mode: u32) -> Result<()> {
    mkdir_at_raw(AT_FDCWD, path, mode)
}
pub fn mkdir_at(dir: &Fd, path: &CStr, mode: u32) -> Result<()> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    mkdir_at_raw(dir.raw(), path, mode)
}
fn mkdir_at_raw(dir: i32, path: &CStr, mode: u32) -> Result<()> {
    // SAFETY: path is a NUL-terminated string valid for the duration of the call.
    decode(unsafe {
        call(
            nr::MKDIRAT,
            [dir as usize, path.as_ptr() as usize, mode as usize, 0, 0, 0],
        )
    })
    .map(|_| ())
}

pub struct Directory {
    pub mount_id: u64,
}
pub fn directory(path: &CStr) -> Result<Directory> {
    path_mount(path, true)
}
pub fn mount_id(path: &CStr) -> Result<u64> {
    path_mount(path, false).map(|d| d.mount_id)
}
fn path_mount(path: &CStr, directory_only: bool) -> Result<Directory> {
    let mut result = Statx([0; 256]);
    // SAFETY: path is NUL terminated; result is correctly sized and aligned.
    decode(unsafe {
        call(
            nr::STATX,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                AT_SYMLINK_NOFOLLOW,
                (STATX_TYPE | STATX_MNT_ID) as usize,
                &mut result as *mut Statx as usize,
                0,
            ],
        )
    })?;
    if result.mask() & (STATX_TYPE | STATX_MNT_ID) != STATX_TYPE | STATX_MNT_ID {
        return Err(Errno::EOPNOTSUPP);
    }
    if directory_only && result.mode() & S_IFMT != S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    Ok(Directory {
        mount_id: result.mount_id(),
    })
}
pub fn filesystem_type(path: &CStr) -> Result<i64> {
    let mut result = StatFs([0; 15]);
    // SAFETY: path is NUL terminated; result matches x86-64 kernel statfs.
    decode(unsafe {
        call(
            nr::STATFS,
            [
                path.as_ptr() as usize,
                &mut result as *mut StatFs as usize,
                0,
                0,
                0,
                0,
            ],
        )
    })?;
    Ok(result.0[0])
}
pub fn mount(
    source: &CStr,
    target: &CStr,
    kind: &CStr,
    flags: usize,
    data: Option<&CStr>,
) -> Result<()> {
    // SAFETY: all string arguments are NUL terminated; optional data is either
    // a valid filesystem option string or NULL. This wrapper handles only
    // the string-valued mount interfaces used by essential pseudo-filesystems.
    decode(unsafe {
        call(
            nr::MOUNT,
            [
                source.as_ptr() as usize,
                target.as_ptr() as usize,
                kind.as_ptr() as usize,
                flags,
                data.map_or(0, |s| s.as_ptr() as usize),
                0,
            ],
        )
    })
    .map(|_| ())
}

pub fn epoll_create() -> Result<Fd> {
    // SAFETY: epoll_create1 takes only flags and returns a new descriptor.
    Fd::from_result(unsafe { call(nr::EPOLL_CREATE1, [O_CLOEXEC, 0, 0, 0, 0, 0]) })
}
pub fn epoll_add(epoll: &Fd, source: &Fd, token: u64) -> Result<()> {
    epoll_watch(epoll, source, token, EPOLLIN, false)
}
pub fn epoll_watch(epoll: &Fd, source: &Fd, token: u64, mask: u32, modify: bool) -> Result<()> {
    let event = EpollEvent::new(mask, token);
    // SAFETY: event is a valid kernel epoll_event and both descriptors are live.
    decode(unsafe {
        call(
            nr::EPOLL_CTL,
            [
                epoll.raw() as usize,
                if modify { 3 } else { EPOLL_CTL_ADD },
                source.raw() as usize,
                &event as *const EpollEvent as usize,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn epoll_remove(epoll: &Fd, source: &Fd) -> Result<()> {
    // SAFETY: EPOLL_CTL_DEL ignores the event pointer; descriptors are live.
    decode(unsafe {
        call(
            nr::EPOLL_CTL,
            [epoll.raw() as usize, 2, source.raw() as usize, 0, 0, 0],
        )
    })
    .map(|_| ())
}

/// Kernel object identity and link count of an open descriptor.
pub fn file_identity(fd: &Fd) -> Result<(u64, u64, u32)> {
    let mut st = Statx([0; 256]);
    let mask = 0x1104; // STATX_MNT_ID | STATX_INO | STATX_NLINK
    // SAFETY: exact statx buffer, empty path and valid descriptor.
    decode(unsafe {
        call(
            nr::STATX,
            [
                fd.raw() as usize,
                c"".as_ptr() as usize,
                AT_EMPTY_PATH,
                mask,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    if st.mask() as usize & mask != mask {
        return Err(Errno::EIO);
    }
    let ino = u64::from_ne_bytes(st.0[32..40].try_into().map_err(|_| Errno::EIO)?);
    let mount = u64::from_ne_bytes(st.0[144..152].try_into().map_err(|_| Errno::EIO)?);
    let links = u32::from_ne_bytes(st.0[16..20].try_into().map_err(|_| Errno::EIO)?);
    Ok((mount, ino, links))
}
pub fn epoll_wait(epoll: &Fd, events: &mut [EpollEvent], timeout_ms: i32) -> Result<usize> {
    if events.is_empty() || events.len() > i32::MAX as usize {
        return Err(Errno::EINVAL);
    }
    // SAFETY: events points to a writable array of the specified number of
    // kernel records. A NULL mask means the current signal mask is retained.
    let n = decode(unsafe {
        call(
            nr::EPOLL_PWAIT,
            [
                epoll.raw() as usize,
                events.as_mut_ptr() as usize,
                events.len(),
                timeout_ms as usize,
                0,
                size_of::<u64>(),
            ],
        )
    })?;
    if n > events.len() {
        return Err(Errno::EIO);
    }
    Ok(n)
}

extern "C" fn signal_handler(_signal: i32) {}

/// Block and install non-default dispositions for signals consumed by signalfd.
/// PID 1 has special signal-delivery rules; a default disposition is not enough
/// for all externally sent signals. Never unblock these during normal operation.
pub fn prepare_signals(signals: &[i32]) -> Result<u64> {
    let mut mask = 0u64;
    for &sig in signals {
        if !(1..=64).contains(&sig) || sig == 9 || sig == 19 {
            return Err(Errno::EINVAL);
        }
        mask |= 1u64 << (sig - 1);
    }
    // SAFETY: the native kernel signal set is exactly 8 bytes on x86-64.
    decode(unsafe {
        call(
            nr::RT_SIGPROCMASK,
            [
                SIG_BLOCK,
                &mask as *const u64 as usize,
                0,
                size_of::<u64>(),
                0,
                0,
            ],
        )
    })?;
    for &sig in signals {
        let action = SigAction {
            handler: signal_handler as *const () as usize,
            #[cfg(target_arch = "x86_64")]
            flags: SA_RESTORER | if sig == SIGCHLD { SA_NOCLDSTOP } else { 0 },
            #[cfg(not(target_arch = "x86_64"))]
            flags: if sig == SIGCHLD { SA_NOCLDSTOP } else { 0 },
            #[cfg(target_arch = "x86_64")]
            restorer: crate::arch::signal_restorer(),
            #[cfg(target_arch = "aarch64")]
            restorer: 0,
            mask: 0,
        };
        // SAFETY: handler/restorer are ABI-correct functions, action has kernel layout.
        decode(unsafe {
            call(
                nr::RT_SIGACTION,
                [
                    sig as usize,
                    &action as *const SigAction as usize,
                    0,
                    size_of::<u64>(),
                    0,
                    0,
                ],
            )
        })?;
    }
    Ok(mask)
}
pub fn signal_fd(mask: u64) -> Result<Fd> {
    // SAFETY: mask is a valid native kernel signal set; -1 requests a new fd.
    Fd::from_result(unsafe {
        call(
            nr::SIGNALFD4,
            [
                usize::MAX,
                &mask as *const u64 as usize,
                size_of::<u64>(),
                O_NONBLOCK | O_CLOEXEC,
                0,
                0,
            ],
        )
    })
}
pub fn read_signal(fd: &Fd) -> Result<u32> {
    let mut info = SignalInfo([0; 128]);
    let n = read(fd, &mut info.0)?;
    if n != size_of::<SignalInfo>() {
        return Err(Errno::EIO);
    }
    Ok(info.signal())
}

pub fn timer_fd() -> Result<Fd> {
    // SAFETY: valid clock and timerfd flags, no pointer arguments.
    Fd::from_result(unsafe {
        call(
            nr::TIMERFD_CREATE,
            [CLOCK_MONOTONIC, O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0],
        )
    })
}
pub fn arm_timer_absolute(fd: &Fd, milliseconds: u64) -> Result<()> {
    let spec = ItimerSpec {
        interval: Timespec { sec: 0, nsec: 0 },
        value: Timespec {
            sec: (milliseconds / 1000) as i64,
            nsec: ((milliseconds % 1000) * 1_000_000) as i64,
        },
    };
    // SAFETY: spec is a valid native itimerspec; NULL old value is permitted.
    decode(unsafe {
        call(
            nr::TIMERFD_SETTIME,
            [
                fd.raw() as usize,
                TFD_TIMER_ABSTIME,
                &spec as *const ItimerSpec as usize,
                0,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn read_timer(fd: &Fd) -> Result<u64> {
    let mut bytes = [0; 8];
    if read(fd, &mut bytes)? != bytes.len() {
        return Err(Errno::EIO);
    }
    Ok(u64::from_ne_bytes(bytes))
}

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

pub fn sleep_briefly() {
    sleep_ms(100);
}

pub fn sleep_ms(milliseconds: u32) {
    let request = Timespec {
        sec: i64::from(milliseconds / 1000),
        nsec: i64::from(milliseconds % 1000) * 1_000_000,
    };
    // SAFETY: request points to a valid timespec; remainder is not requested.
    let _ = unsafe {
        call(
            nr::NANOSLEEP,
            [&request as *const Timespec as usize, 0, 0, 0, 0, 0],
        )
    };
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

pub fn monotonic_ms() -> Result<u64> {
    let mut time = Timespec { sec: 0, nsec: 0 };
    // SAFETY: kernel writes a native timespec to valid storage.
    decode(unsafe {
        call(
            nr::CLOCK_GETTIME,
            [CLOCK_MONOTONIC, &mut time as *mut _ as usize, 0, 0, 0, 0],
        )
    })?;
    Ok((time.sec as u64)
        .saturating_mul(1000)
        .saturating_add(time.nsec as u64 / 1_000_000))
}

pub fn terminal_width(fd: i32) -> Option<usize> {
    let mut size = [0u16; 4];
    // SAFETY: TIOCGWINSZ writes four u16 fields.
    decode(unsafe {
        call(
            nr::IOCTL,
            [fd as usize, 0x5413, size.as_mut_ptr() as usize, 0, 0, 0],
        )
    })
    .ok()?;
    Some(if size[1] == 0 { 80 } else { size[1] as usize })
}

pub fn getdents(fd: &Fd, bytes: &mut [u8]) -> Result<usize> {
    // SAFETY: the slice is writable and the kernel receives its exact length.
    decode(unsafe {
        call(
            nr::GETDENTS64,
            [
                fd.raw() as usize,
                bytes.as_mut_ptr() as usize,
                bytes.len(),
                0,
                0,
                0,
            ],
        )
    })
}

/// Check the opened file, not a separately resolved pathname. Configuration
/// and PID files are regular files; special files must not be read as config.
pub fn regular_file(fd: &Fd, trusted: bool) -> Result<()> {
    check_file_type(fd, S_IFREG, trusted)
}
pub fn trusted_directory(fd: &Fd) -> Result<()> {
    check_file_type(fd, S_IFDIR, true)
}
fn check_file_type(fd: &Fd, kind: u16, trusted: bool) -> Result<()> {
    let mut st = Statx([0; 256]);
    // SAFETY: empty C string and native statx buffer, valid for the call.
    decode(unsafe {
        call(
            nr::STATX,
            [
                fd.raw() as usize,
                c"".as_ptr() as usize,
                AT_EMPTY_PATH,
                0x0b,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    let uid = u32::from_ne_bytes([st.0[20], st.0[21], st.0[22], st.0[23]]);
    if st.mask() & 0x0b != 0x0b
        || st.mode() & S_IFMT != kind
        || (trusted && (uid != 0 || st.mode() & 0o022 != 0))
    {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

pub fn set_hostname(name: &str) -> Result<()> {
    // SAFETY: readable bytes and explicit length.
    decode(unsafe {
        call(
            nr::SETHOSTNAME,
            [name.as_ptr() as usize, name.len(), 0, 0, 0, 0],
        )
    })
    .map(|_| ())
}

/// Replace stderr in a freshly spawned child before exec. The source remains owned.
pub fn redirect_stderr(source: &Fd) -> Result<()> {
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
            [fd.raw() as usize, 1030, minimum as usize, 0, 0, 0],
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
        decode(unsafe { call(nr::FCNTL, [target as usize, 2, 0, 0, 0, 0]) }).map(|_| ())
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
        flags: 0x1000 | if group.is_some() { 1u64 << 33 } else { 0 },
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

pub fn child_setup(
    cwd: &CStr,
    credentials: Credentials<'_>,
    signals: &[i32],
    null_output: bool,
    null_input: bool,
) -> Result<()> {
    child_setup_tty(cwd, credentials, signals, null_output, null_input, None)
}
pub fn child_setup_tty(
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
        decode(call(nr::CLOSE_RANGE, [3, u32::MAX as usize, 4, 0, 0, 0]))?;
        if let Some(path) = tty {
            let fd = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC | O_NOFOLLOW)?;
            // Never forcibly steal a controlling terminal from another session.
            decode(call(nr::IOCTL, [fd.raw() as usize, 0x540e, 0, 0, 0, 0]))?;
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

/// Bind a readiness socket to a kernel-allocated abstract address. Linux
/// autobind (a sockaddr containing only AF_UNIX) returns five hex digits.
/// The returned name uses the conventional '@' spelling for NOTIFY_SOCKET.
pub fn notify_socket() -> Result<(Fd, [u8; 7])> {
    let fd =
        Fd::from_result(unsafe { call(nr::SOCKET, [1, 2 | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0]) })?;
    let family = 1u16;
    let one = 1i32;
    let mut address = [0u8; 110];
    let mut length = address.len() as u32;
    // SAFETY: all socket arguments point to correctly sized live storage.
    unsafe {
        decode(call(
            nr::BIND,
            [fd.raw() as usize, &family as *const _ as usize, 2, 0, 0, 0],
        ))?;
        decode(call(
            nr::SETSOCKOPT,
            [fd.raw() as usize, 1, 16, &one as *const _ as usize, 4, 0],
        ))?;
        decode(call(
            nr::GETSOCKNAME,
            [
                fd.raw() as usize,
                address.as_mut_ptr() as usize,
                &mut length as *mut _ as usize,
                0,
                0,
                0,
            ],
        ))?;
    }
    if length != 8
        || address[..2] != family.to_ne_bytes()
        || address[2] != 0
        || !address[3..8].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(Errno::EIO);
    }
    let mut name = *b"@00000\0";
    name[1..6].copy_from_slice(&address[3..8]);
    Ok((fd, name))
}

/// Datagram credentials are supplied by the kernel for each message. Reject
/// truncation and ancillary data other than the single credentials record.
pub fn recv_notify(fd: &Fd, bytes: &mut [u8]) -> Result<(usize, i32, u32)> {
    let iov = IoVec {
        base: bytes.as_mut_ptr() as usize,
        len: bytes.len(),
    };
    let mut control = [0u64; 4]; // CMSG_SPACE(sizeof(ucred)) = 32
    let mut msg = MsgHdr {
        name: 0,
        namelen: 0,
        pad: 0,
        iov: &iov as *const _ as usize,
        iovlen: 1,
        control: control.as_mut_ptr() as usize,
        controllen: 32,
        flags: 0,
        pad2: 0,
    };
    // SAFETY: kernel receives valid iovec/control storage. MSG_CMSG_CLOEXEC
    // is defense in depth; no SCM_RIGHTS are accepted by this receiver.
    let n = decode(unsafe {
        call(
            nr::RECVMSG,
            [
                fd.raw() as usize,
                &mut msg as *mut _ as usize,
                0x40000000,
                0,
                0,
                0,
            ],
        )
    })?;
    // A malicious sender may attach SCM_RIGHTS: close any installed fds before
    // rejecting. The small buffer bounds the number that can be delivered.
    let mut raw = [0u8; 32];
    for (i, word) in control.iter().enumerate() {
        raw[i * 8..i * 8 + 8].copy_from_slice(&word.to_ne_bytes());
    }
    let mut offset = 0;
    let mut creds = None;
    let mut invalid = msg.flags & (0x20 | 0x08) != 0 || n > bytes.len();
    while offset + 16 <= msg.controllen.min(32) {
        let length = usize::from_ne_bytes(
            raw[offset..offset + 8]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        if length < 16 || offset + length > msg.controllen.min(32) {
            invalid = true;
            break;
        }
        let level = i32::from_ne_bytes(
            raw[offset + 8..offset + 12]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        let kind = i32::from_ne_bytes(
            raw[offset + 12..offset + 16]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        if level == SOL_SOCKET && kind == SCM_RIGHTS {
            for chunk in raw[offset + 16..offset + length].chunks_exact(4) {
                let received = i32::from_ne_bytes(chunk.try_into().map_err(|_| Errno::EINVAL)?);
                if received >= 0 {
                    drop(Fd(received));
                }
            }
            invalid = true;
        } else if level == SOL_SOCKET && kind == SCM_CREDENTIALS && length == 28 && creds.is_none()
        {
            let pid = i32::from_ne_bytes(
                raw[offset + 16..offset + 20]
                    .try_into()
                    .map_err(|_| Errno::EINVAL)?,
            );
            let uid = u32::from_ne_bytes(
                raw[offset + 20..offset + 24]
                    .try_into()
                    .map_err(|_| Errno::EINVAL)?,
            );
            creds = Some((pid, uid));
        } else {
            invalid = true;
        }
        offset += (length + 7) & !7;
    }
    if invalid {
        return Err(Errno::EINVAL);
    }
    let (pid, uid) = creds.ok_or(Errno::EINVAL)?;
    Ok((n, pid, uid))
}

/// Must be called before any persistent owned descriptors are created.
/// Repair missing standard descriptors without replacing usable inherited ones.
pub fn ensure_standard() -> Result<()> {
    for number in 0..=2 {
        // SAFETY: fcntl(F_GETFD) takes no pointer argument.
        match decode(unsafe { call(nr::FCNTL, [number, 1, 0, 0, 0, 0]) }) {
            Ok(_) => {}
            Err(Errno(9)) => {
                let fd = open(c"/dev/null", O_RDWR | O_NOFOLLOW)?;
                if fd.raw() as usize != number {
                    return Err(Errno::EIO);
                }
                core::mem::forget(fd);
            }
            Err(e) => return Err(e),
        }
        // Clear inherited FD_CLOEXEC so execve retains the standard fd.
        // SAFETY: fcntl(F_SETFD) accepts scalar descriptor flags.
        decode(unsafe { call(nr::FCNTL, [number, 2, 0, 0, 0, 0]) })?;
    }
    Ok(())
}

/// Open a file within an already opened directory. No symlink traversal or
/// escape is permitted. For PID files, also prohibit nested mounts (e.g. FUSE).
pub fn open_beneath(dir: &Fd, path: &CStr, same_mount: bool) -> Result<Fd> {
    if path.to_bytes().is_empty() || path.to_bytes().starts_with(b"/") {
        return Err(Errno::EINVAL);
    }
    // struct open_how: flags, mode, resolve, each native u64.
    let how = [
        (O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK) as u64,
        0,
        0x08 | 0x04 | if same_mount { 0x01 } else { 0 },
    ];
    // SAFETY: valid directory descriptor, NUL-terminated relative path,
    // and exact open_how layout. No creation flags.
    Fd::from_result(unsafe {
        call(
            nr::OPENAT2,
            [
                dir.raw() as usize,
                path.as_ptr() as usize,
                how.as_ptr() as usize,
                24,
                0,
                0,
            ],
        )
    })
}

#[cfg(feature = "boot-probe")]
pub fn fixture_write_file(path: &CStr, bytes: &[u8]) -> Result<()> {
    // Test-only, root-controlled fixture path inside the disposable VM.
    // SAFETY: valid path and scalar flags; O_CREAT | O_TRUNC.
    let fd = Fd::from_result(unsafe {
        call(
            nr::OPENAT,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                O_WRONLY | O_CLOEXEC | O_NOFOLLOW | 0x40 | 0x200,
                0o644,
                0,
                0,
            ],
        )
    })?;
    if write(fd.raw(), bytes)? != bytes.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}

#[cfg(feature = "boot-probe")]
pub fn fixture_send_notify(address: &CStr, bytes: &[u8]) -> Result<()> {
    let name = address.to_bytes();
    if name.first() != Some(&b'@') || name.len() > 108 {
        return Err(Errno::EINVAL);
    }
    // SAFETY: Unix datagram socket, valid sockaddr and data buffers.
    let fd = Fd::from_result(unsafe { call(nr::SOCKET, [1, 2 | O_CLOEXEC, 0, 0, 0, 0]) })?;
    let mut sockaddr = [0u8; 110];
    sockaddr[..2].copy_from_slice(&1u16.to_ne_bytes());
    sockaddr[3..2 + name.len()].copy_from_slice(&name[1..]);
    let n = decode(unsafe {
        call(
            nr::SENDTO,
            [
                fd.raw() as usize,
                bytes.as_ptr() as usize,
                bytes.len(),
                0,
                sockaddr.as_ptr() as usize,
                name.len() + 2,
            ],
        )
    })?;
    if n != bytes.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}

#[cfg(feature = "boot-probe")]
pub fn fixture_ids(groups: &mut [u32]) -> Result<(u32, u32, usize)> {
    // SAFETY: scalar getuid/getgid and a writable group array.
    unsafe {
        let uid = call(nr::GETUID, [0; 6]) as u32;
        let gid = call(nr::GETGID, [0; 6]) as u32;
        let n = decode(call(
            nr::GETGROUPS,
            [groups.len(), groups.as_mut_ptr() as usize, 0, 0, 0, 0],
        ))?;
        Ok((uid, gid, n))
    }
}

#[cfg(feature = "boot-probe")]
pub fn fixture_no_inherited_fds() -> bool {
    fixture_only_inherited_fd(None)
}
#[cfg(feature = "boot-probe")]
pub fn fixture_only_inherited_fd(allowed: Option<i32>) -> bool {
    // Covers the maximum configured readiness descriptor and nearby internals.
    (3..2048).all(|fd| {
        let result = decode(unsafe { call(nr::FCNTL, [fd as usize, 1, 0, 0, 0, 0]) });
        if allowed == Some(fd) {
            result == Ok(0)
        } else {
            result == Err(Errno(9))
        }
    })
}

mod io;
pub use io::*;

mod unix;
pub use unix::*;

mod fs;
pub use fs::*;

mod power;
pub use power::*;

#[cfg(test)]
mod host_tests {
    use super::*;
    #[test]
    fn notification_credentials_and_rights() {
        extern crate std;
        use std::os::{
            fd::AsRawFd,
            linux::net::SocketAddrExt,
            unix::net::{SocketAddr, UnixDatagram},
        };
        let (receiver, name) = notify_socket().unwrap();
        let (_other, other_name) = notify_socket().unwrap();
        assert_ne!(name, other_name);
        let sender = UnixDatagram::unbound().unwrap();
        sender
            .connect_addr(&SocketAddr::from_abstract_name(&name[1..6]).unwrap())
            .unwrap();
        let mut bytes = [0; 32];
        sender.send(b"READY=1").unwrap();
        let (n, pid, _) = recv_notify(&receiver, &mut bytes).unwrap();
        assert_eq!(&bytes[..n], b"READY=1");
        assert_eq!(pid, getpid());
        sender.send(&[b'x'; 64]).unwrap();
        assert_eq!(recv_notify(&receiver, &mut bytes), Err(Errno::EINVAL));

        // The extra writer would keep the pipe alive if the receiver leaked it.
        unsafe extern "C" {
            fn sendmsg(fd: i32, msg: *const MsgHdr, flags: i32) -> isize;
        }
        let (reader, writer) = pipe().unwrap();
        let data = b"READY=1";
        let iov = IoVec {
            base: data.as_ptr() as usize,
            len: data.len(),
        };
        let mut cmsg = [0u64; 3];
        cmsg[0] = 20;
        cmsg[1] = (SCM_RIGHTS as u64) << 32 | SOL_SOCKET as u64;
        cmsg[2] = writer.raw() as u64;
        let message = MsgHdr {
            name: 0,
            namelen: 0,
            pad: 0,
            iov: &iov as *const _ as usize,
            iovlen: 1,
            control: cmsg.as_ptr() as usize,
            controllen: 24,
            flags: 0,
            pad2: 0,
        };
        // SAFETY: the iovec and control buffer live through the synchronous sendmsg call.
        assert_eq!(
            unsafe { sendmsg(sender.as_raw_fd(), &message, 0) },
            data.len() as isize
        );
        drop(writer);
        assert_eq!(recv_notify(&receiver, &mut bytes), Err(Errno::EINVAL));
        assert_eq!(read(&reader, &mut bytes), Ok(0));
    }
    #[test]
    fn epoll_pipe_and_explicit_removal() {
        let ep = epoll_create().unwrap();
        let (r, w) = pipe().unwrap();
        epoll_add(&ep, &r, 0x1234_5678_9abc_def0).unwrap();
        write_all(w.raw(), b"x").unwrap();
        let mut events = [EpollEvent::EMPTY; 2];
        assert_eq!(epoll_wait(&ep, &mut events, 1000).unwrap(), 1);
        assert_eq!(events[0].data(), 0x1234_5678_9abc_def0);
        epoll_remove(&ep, &r).unwrap();
        assert_eq!(epoll_wait(&ep, &mut events, 0).unwrap(), 0);
        let mut b = [0];
        assert_eq!(read(&r, &mut b).unwrap(), 1);
        assert_eq!(b, *b"x");
    }
    #[test]
    fn absolute_timer_and_disarm() {
        let ep = epoll_create().unwrap();
        let timer = timer_fd().unwrap();
        epoll_add(&ep, &timer, 91).unwrap();
        arm_timer_absolute(&timer, monotonic_ms().unwrap().saturating_add(10)).unwrap();
        let mut events = [EpollEvent::EMPTY; 2];
        assert_eq!(epoll_wait(&ep, &mut events, 1000).unwrap(), 1);
        assert_eq!(events[0].data(), 91);
        assert_eq!(read_timer(&timer).unwrap(), 1);
        arm_timer_absolute(&timer, 0).unwrap();
        assert_eq!(epoll_wait(&ep, &mut events, 0).unwrap(), 0);
    }
    #[test]
    fn self_pidfd_and_pinned_file_identity() {
        // Signal 0 checks identity/permission; it delivers no signal.
        let pid = pidfd_open(getpid()).unwrap();
        pidfd_signal(&pid, 0).unwrap();
        let proc = open(c"/proc", O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        let one = open_at(&proc, c"self", O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        let two = open(c"/proc/self", O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        assert_eq!(file_identity(&one).unwrap(), file_identity(&two).unwrap());
    }
}
