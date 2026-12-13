//! Narrow, typed Linux syscall wrappers. Pointer conversion and kernel ABI
//! details are kept here, out of the daemon's state-management code.
use crate::abi::*;
use crate::arch::{call, nr};
use core::{ffi::CStr, fmt, mem::size_of};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub i32);
impl Errno {
    pub const EPERM: Self = Self(1);
    pub const ENOENT: Self = Self(2);
    pub const ESRCH: Self = Self(3);
    pub const EINTR: Self = Self(4);
    pub const EIO: Self = Self(5);
    pub const E2BIG: Self = Self(7);
    pub const ENOEXEC: Self = Self(8);
    pub const EBADF: Self = Self(9);
    pub const ECHILD: Self = Self(10);
    pub const EAGAIN: Self = Self(11);
    pub const ENOMEM: Self = Self(12);
    pub const EACCES: Self = Self(13);
    pub const EBUSY: Self = Self(16);
    pub const EEXIST: Self = Self(17);
    pub const ENODEV: Self = Self(19);
    pub const ENOTDIR: Self = Self(20);
    pub const EISDIR: Self = Self(21);
    pub const EINVAL: Self = Self(22);
    pub const ENFILE: Self = Self(23);
    pub const EMFILE: Self = Self(24);
    pub const EFBIG: Self = Self(27);
    pub const ENOSPC: Self = Self(28);
    pub const EROFS: Self = Self(30);
    pub const EPIPE: Self = Self(32);
    pub const ENAMETOOLONG: Self = Self(36);
    pub const ENOSYS: Self = Self(38);
    pub const ENOTEMPTY: Self = Self(39);
    pub const ELOOP: Self = Self(40);
    pub const EMSGSIZE: Self = Self(90);
    pub const EOPNOTSUPP: Self = Self(95);
    pub const EADDRINUSE: Self = Self(98);
    pub const ECONNRESET: Self = Self(104);
    pub const ENOBUFS: Self = Self(105);
    pub const ETIMEDOUT: Self = Self(110);
    pub const ECONNREFUSED: Self = Self(111);
    pub const ESTALE: Self = Self(116);
}
impl fmt::Display for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match *self {
            Self::EPERM => "EPERM",
            Self::ENOENT => "ENOENT",
            Self::ESRCH => "ESRCH",
            Self::EINTR => "EINTR",
            Self::EIO => "EIO",
            Self::E2BIG => "E2BIG",
            Self::ENOEXEC => "ENOEXEC",
            Self::EBADF => "EBADF",
            Self::ECHILD => "ECHILD",
            Self::EAGAIN => "EAGAIN",
            Self::ENOMEM => "ENOMEM",
            Self::EACCES => "EACCES",
            Self::EBUSY => "EBUSY",
            Self::EEXIST => "EEXIST",
            Self::ENODEV => "ENODEV",
            Self::EISDIR => "EISDIR",
            Self::ENOTDIR => "ENOTDIR",
            Self::EINVAL => "EINVAL",
            Self::ENFILE => "ENFILE",
            Self::EMFILE => "EMFILE",
            Self::EFBIG => "EFBIG",
            Self::ENOSPC => "ENOSPC",
            Self::EROFS => "EROFS",
            Self::EPIPE => "EPIPE",
            Self::ENAMETOOLONG => "ENAMETOOLONG",
            Self::ENOSYS => "ENOSYS",
            Self::ENOTEMPTY => "ENOTEMPTY",
            Self::ELOOP => "ELOOP",
            Self::EMSGSIZE => "EMSGSIZE",
            Self::EOPNOTSUPP => "EOPNOTSUPP",
            Self::EADDRINUSE => "EADDRINUSE",
            Self::ECONNRESET => "ECONNRESET",
            Self::ENOBUFS => "ENOBUFS",
            Self::ETIMEDOUT => "ETIMEDOUT",
            Self::ECONNREFUSED => "ECONNREFUSED",
            Self::ESTALE => "ESTALE",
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
/// Attach standard descriptors to the system console. Run once before
/// creating other owned descriptors; replacing 0..2 is intentional.
/// # Safety
/// No live descriptor owner may own fd 0, 1 or 2 when this replaces them.
pub unsafe fn install_console() -> Result<()> {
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

/// Read up to sixteen complete signalfd records in one nonblocking syscall.
pub fn read_signals(fd: &Fd, signals: &mut [u32]) -> Result<usize> {
    const RECORD: usize = size_of::<SignalInfo>();
    const BATCH: usize = 16;
    if signals.is_empty() {
        return Ok(0);
    }
    let mut bytes = [0; RECORD * BATCH];
    let len = signals.len().min(BATCH) * RECORD;
    let n = read(fd, &mut bytes[..len])?;
    if n == 0 || !n.is_multiple_of(RECORD) {
        return Err(Errno::EIO);
    }
    for (signal, record) in signals.iter_mut().zip(bytes[..n].as_chunks::<RECORD>().0) {
        *signal = u32::from_ne_bytes(record[..4].try_into().map_err(|_| Errno::EIO)?);
    }
    Ok(n / RECORD)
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
            [fd as usize, TIOCGWINSZ, size.as_mut_ptr() as usize, 0, 0, 0],
        )
    })
    .ok()?;
    Some(if size[1] == 0 { 80 } else { size[1] as usize })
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

/// Must be called before any persistent owned descriptors are created.
/// Repair missing standard descriptors without replacing usable inherited ones.
pub fn ensure_standard() -> Result<()> {
    for number in 0..=2 {
        // SAFETY: fcntl(F_GETFD) takes no pointer argument.
        match decode(unsafe { call(nr::FCNTL, [number, F_GETFD, 0, 0, 0, 0]) }) {
            Ok(_) => {}
            Err(Errno::EBADF) => {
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
        decode(unsafe { call(nr::FCNTL, [number, F_SETFD, 0, 0, 0, 0]) })?;
    }
    Ok(())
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
        let result = decode(unsafe { call(nr::FCNTL, [fd as usize, F_GETFD, 0, 0, 0, 0]) });
        if allowed == Some(fd) {
            result == Ok(0)
        } else {
            result == Err(Errno::EBADF)
        }
    })
}

mod io;
pub use io::*;

mod unix;
pub use unix::*;

mod fs;
pub use fs::*;

mod process;
pub use process::*;

mod power;
pub use power::*;

#[cfg(test)]
mod host_tests {
    use super::*;
    #[test]
    fn batched_signal_records_are_bounded_and_complete() {
        let (reader, writer) = pipe().unwrap();
        let mut bytes = [0u8; 256];
        bytes[..4].copy_from_slice(&(SIGCHLD as u32).to_ne_bytes());
        bytes[128..132].copy_from_slice(&(SIGHUP as u32).to_ne_bytes());
        write_all(writer.raw(), &bytes).unwrap();
        let mut signals = [0; 16];
        assert_eq!(read_signals(&reader, &mut signals), Ok(2));
        assert_eq!(signals[..2], [SIGCHLD as u32, SIGHUP as u32]);
        assert_eq!(read_signals(&reader, &mut signals), Err(Errno::EAGAIN));
        write_all(writer.raw(), &[0; 127]).unwrap();
        assert_eq!(read_signals(&reader, &mut signals), Err(Errno::EIO));
    }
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
