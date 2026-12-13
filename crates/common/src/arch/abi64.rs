//! Linux UAPI values for the supported 64-bit ABI. Layouts are checked below.
//! Definitions follow the kernel's wire ABI, not libc's public types.

pub const F_GETFD: usize = 1;
pub const F_SETFD: usize = 2;
pub const F_DUPFD_CLOEXEC: usize = 1030;
pub const TIOCSCTTY: usize = 0x540e;
pub const TIOCGWINSZ: usize = 0x5413;

pub const AT_FDCWD: i32 = -100;
pub const AT_SYMLINK_NOFOLLOW: usize = 0x100;
pub const O_RDONLY: usize = 0;
pub const O_WRONLY: usize = 1;
pub const O_RDWR: usize = 2;
pub const O_NOCTTY: usize = 0x100;
pub const O_NONBLOCK: usize = 0x800;
pub const O_CLOEXEC: usize = 0x80000;
#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: usize = 0x8000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_NOFOLLOW: usize = 0x20000;
pub const EPOLLIN: u32 = 0x001;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLL_CTL_ADD: usize = 1;
pub const SIG_BLOCK: usize = 0;
pub const SIG_SETMASK: usize = 2;
#[cfg(target_arch = "x86_64")]
pub const SA_RESTORER: usize = 0x0400_0000;
pub const SA_NOCLDSTOP: usize = 1;
pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGUSR1: i32 = 10;
pub const SIGUSR2: i32 = 12;
pub const SIGPIPE: i32 = 13;
pub const SIGTERM: i32 = 15;
pub const SIGCHLD: i32 = 17;
pub const SIGPWR: i32 = 30;
pub const CLOCK_MONOTONIC: usize = 1;
pub const P_ALL: usize = 0;
pub const WNOHANG: usize = 1;
pub const WEXITED: usize = 4;
pub const CLD_EXITED: i32 = 1;
pub const CLD_KILLED: i32 = 2;
pub const CLD_DUMPED: i32 = 3;
pub const AF_UNIX: usize = 1;
pub const SOCK_DGRAM: usize = 2;
pub const SOCK_SEQPACKET: usize = 5;
pub const SOL_SOCKET: i32 = 1;
pub const SO_PASSCRED: usize = 16;
pub const SO_PEERCRED: usize = 17;
pub const MSG_NOSIGNAL: usize = 0x4000;
pub const MSG_CMSG_CLOEXEC: usize = 0x4000_0000;
pub const MSG_TRUNC: i32 = 0x20;
pub const MSG_CTRUNC: i32 = 0x08;
pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;
pub const EPOLLPRI: u32 = 2;
pub const EPOLLOUT: u32 = 4;
pub const O_CREAT: usize = 0x40;
pub const O_EXCL: usize = 0x80;
pub const AT_REMOVEDIR: usize = 0x200;
pub const RENAME_NOREPLACE: usize = 1;
pub const CLONE_PIDFD: u64 = 0x1000;
pub const CLONE_INTO_CGROUP: u64 = 1 << 33;
pub const CLOSE_RANGE_CLOEXEC: usize = 4;
pub const SCM_RIGHTS: i32 = 1;
pub const SCM_CREDENTIALS: i32 = 2;
pub const TFD_TIMER_ABSTIME: usize = 1;
pub const MS_NOSUID: usize = 2;
pub const MS_NODEV: usize = 4;
pub const MS_NOEXEC: usize = 8;
pub const STATX_TYPE: u32 = 1;
pub const STATX_MNT_ID: u32 = 0x1000;
pub const S_IFMT: u16 = 0o170000;
pub const S_IFDIR: u16 = 0o040000;
pub const PROC_SUPER_MAGIC: i64 = 0x9fa0;
pub const SYSFS_MAGIC: i64 = 0x6265_6572;
pub const TMPFS_MAGIC: i64 = 0x0102_1994;
pub const RAMFS_MAGIC: i64 = 0x8584_58f6;

// x86-64 epoll_event is packed, unlike most other 64-bit Linux ABIs.
#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
#[derive(Clone, Copy)]
pub struct EpollEvent {
    events: u32,
    data: u64,
}
impl EpollEvent {
    pub const EMPTY: Self = Self::new(0, 0);
    pub const fn new(events: u32, data: u64) -> Self {
        Self { events, data }
    }
    pub fn events(self) -> u32 {
        self.events
    }
    pub fn data(self) -> u64 {
        self.data
    }
}

#[repr(C)]
pub(crate) struct SigAction {
    pub handler: usize,
    pub flags: usize,
    #[cfg(not(target_arch = "riscv64"))]
    pub restorer: usize,
    pub mask: u64,
}

// We only read ssi_signo. Keep the rest of the 128-byte record opaque.
#[repr(C, align(8))]
pub(crate) struct SignalInfo(pub [u8; 128]);
impl SignalInfo {
    pub fn signal(&self) -> u32 {
        u32::from_ne_bytes([self.0[0], self.0[1], self.0[2], self.0[3]])
    }
}

// Native 64-bit SIGCHLD siginfo: three i32 header fields, 4 bytes of
// padding, then pid/uid/status. All other fields are opaque here.
#[repr(C, align(8))]
pub(crate) struct ChildInfo(pub [u8; 128]);
impl ChildInfo {
    fn word(&self, n: usize) -> i32 {
        i32::from_ne_bytes([self.0[n], self.0[n + 1], self.0[n + 2], self.0[n + 3]])
    }
    pub fn code(&self) -> i32 {
        self.word(8)
    }
    pub fn pid(&self) -> i32 {
        self.word(16)
    }
    pub fn status(&self) -> i32 {
        self.word(24)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: i64,
}
#[repr(C)]
pub(crate) struct ItimerSpec {
    pub interval: Timespec,
    pub value: Timespec,
}

// statx is an extensible 256-byte record. Fields used by yaid are at
// offsets 0, 28 and 144. The rest is reserved kernel output.
#[repr(C, align(8))]
pub(crate) struct Statx(pub [u8; 256]);
impl Statx {
    pub fn mask(&self) -> u32 {
        u32::from_ne_bytes([self.0[0], self.0[1], self.0[2], self.0[3]])
    }
    pub fn mode(&self) -> u16 {
        u16::from_ne_bytes([self.0[28], self.0[29]])
    }
    pub fn mount_id(&self) -> u64 {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&self.0[144..152]);
        u64::from_ne_bytes(bytes)
    }
}

// Native 64-bit Linux kernel statfs: 120 bytes, word alignment.
#[repr(C)]
pub(crate) struct StatFs(pub [i64; 15]);

#[repr(C)]
pub(crate) struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
    pub set_tid: u64,
    pub set_tid_size: u64,
    pub cgroup: u64,
}

const _: () = {
    #[cfg(target_arch = "x86_64")]
    {
        assert!(core::mem::size_of::<EpollEvent>() == 12);
        assert!(core::mem::align_of::<EpollEvent>() == 1);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        assert!(core::mem::size_of::<EpollEvent>() == 16);
        assert!(core::mem::align_of::<EpollEvent>() == 8);
    }
    #[cfg(not(target_arch = "riscv64"))]
    assert!(core::mem::size_of::<SigAction>() == 32);
    #[cfg(target_arch = "riscv64")]
    assert!(core::mem::size_of::<SigAction>() == 24);
    assert!(core::mem::size_of::<SignalInfo>() == 128);
    assert!(core::mem::size_of::<ChildInfo>() == 128);
    assert!(core::mem::size_of::<Timespec>() == 16);
    assert!(core::mem::size_of::<ItimerSpec>() == 32);
    assert!(core::mem::size_of::<Statx>() == 256);
    assert!(core::mem::size_of::<StatFs>() == 120);
    assert!(core::mem::size_of::<CloneArgs>() == 88);
};

#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: usize = 0x4000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_DIRECTORY: usize = 0x10000;
pub const AT_EMPTY_PATH: usize = 0x1000;
pub const SIGKILL: i32 = 9;
pub const P_PID: usize = 1;
pub const WNOWAIT: usize = 0x01000000;
pub const S_IFREG: u16 = 0o100000;

// Native 64-bit Linux recvmsg ABI.
#[repr(C)]
pub(crate) struct IoVec {
    pub base: usize,
    pub len: usize,
}
#[repr(C)]
pub(crate) struct MsgHdr {
    pub name: usize,
    pub namelen: u32,
    pub pad: u32,
    pub iov: usize,
    pub iovlen: usize,
    pub control: usize,
    pub controllen: usize,
    pub flags: i32,
    pub pad2: u32,
}
const _: () = {
    assert!(core::mem::size_of::<MsgHdr>() == 56);
    assert!(core::mem::size_of::<IoVec>() == 16);
    assert!(core::mem::offset_of!(MsgHdr, iov) == 16);
    assert!(core::mem::offset_of!(MsgHdr, control) == 32);
    assert!(core::mem::offset_of!(MsgHdr, flags) == 48);
};
