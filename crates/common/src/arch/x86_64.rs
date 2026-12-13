//! Linux x86-64 syscall ABI. No libc ABI is involved.
use core::arch::asm;

pub(crate) mod nr {
    pub const READ: usize = 0;
    pub const CONNECT: usize = 42;
    pub const LISTEN: usize = 50;
    pub const GETSOCKNAME: usize = 51;
    pub const GETSOCKOPT: usize = 55;
    pub const ACCEPT4: usize = 288;
    pub const UNLINKAT: usize = 263;
    pub const FCHMOD: usize = 91;
    pub const FCHOWN: usize = 93;
    pub const FSYNC: usize = 74;
    pub const FCHMODAT: usize = 268;
    pub const UMOUNT2: usize = 166;
    pub const SYNC: usize = 162;
    pub const REBOOT: usize = 169;
    pub const SWAPOFF: usize = 168;
    pub const MEMFD_CREATE: usize = 319;
    pub const LSEEK: usize = 8;
    pub const SYMLINKAT: usize = 266;
    pub const GETCWD: usize = 79;
    pub const RENAMEAT2: usize = 316;
    pub const FCHOWNAT: usize = 260;
    pub const PPOLL: usize = 271;
    pub const FTRUNCATE: usize = 77;
    pub const IOCTL: usize = 16;
    pub const SOCKET: usize = 41;
    pub const RECVMSG: usize = 47;
    pub const BIND: usize = 49;
    pub const SETSOCKOPT: usize = 54;
    pub const EXECVE: usize = 59;
    pub const CHDIR: usize = 80;
    pub const UMASK: usize = 95;
    pub const SETSID: usize = 112;
    pub const SETGROUPS: usize = 116;
    pub const SETRESUID: usize = 117;
    pub const SETRESGID: usize = 119;
    pub const SETHOSTNAME: usize = 170;
    pub const FCNTL: usize = 72;
    pub const OPENAT2: usize = 437;
    pub const SENDTO: usize = 44;
    #[cfg(feature = "boot-probe")]
    pub const GETUID: usize = 102;
    #[cfg(feature = "boot-probe")]
    pub const GETGID: usize = 104;
    #[cfg(feature = "boot-probe")]
    pub const GETGROUPS: usize = 115;
    pub const GETDENTS64: usize = 217;
    pub const CLOCK_GETTIME: usize = 228;
    pub const PIPE2: usize = 293;
    pub const PIDFD_SEND_SIGNAL: usize = 424;
    pub const PIDFD_OPEN: usize = 434;
    pub const CLOSE_RANGE: usize = 436;
    pub const WRITE: usize = 1;
    pub const CLOSE: usize = 3;
    pub const RT_SIGACTION: usize = 13;
    pub const RT_SIGPROCMASK: usize = 14;
    pub const NANOSLEEP: usize = 35;
    pub const GETPID: usize = 39;
    pub const KILL: usize = 62;
    #[cfg(feature = "boot-probe")]
    pub const GETPPID: usize = 110;
    pub const STATFS: usize = 137;
    pub const MOUNT: usize = 165;
    pub const EXIT_GROUP: usize = 231;
    pub const EPOLL_CTL: usize = 233;
    pub const WAITID: usize = 247;
    pub const OPENAT: usize = 257;
    pub const MKDIRAT: usize = 258;
    pub const EPOLL_PWAIT: usize = 281;
    pub const TIMERFD_CREATE: usize = 283;
    pub const TIMERFD_SETTIME: usize = 286;
    pub const SIGNALFD4: usize = 289;
    pub const EPOLL_CREATE1: usize = 291;
    pub const DUP3: usize = 292;
    pub const STATX: usize = 332;
    pub const CLONE3: usize = 435;
}

/// The caller must uphold the kernel contract of the selected syscall,
/// including pointer validity, lifetimes and descriptor ownership.
#[inline]
pub(crate) unsafe fn call(number: usize, args: [usize; 6]) -> isize {
    let mut result = number as isize;
    // SAFETY: Linux x86-64 uses rax/rdi/rsi/rdx/r10/r8/r9; syscall clobbers
    // rcx and r11. Do not mark memory readonly: kernel calls may write it.
    unsafe {
        asm!("syscall",
            inlateout("rax") result,
            in("rdi") args[0], in("rsi") args[1], in("rdx") args[2],
            in("r10") args[3], in("r8") args[4], in("r9") args[5],
            lateout("rcx") _, lateout("r11") _,
            options(nostack));
    }
    result
}

// rt_sigaction on x86-64 needs a user-provided restorer. This is entered
// only if a signal handler actually returns, not on the signalfd path.
core::arch::global_asm!(
    ".pushsection .text.yaid_sigreturn,\"ax\",@progbits",
    ".global yaid_sigreturn",
    ".hidden yaid_sigreturn",
    ".type yaid_sigreturn,@function",
    "yaid_sigreturn:",
    "mov eax, 15",
    "syscall",
    "ud2",
    ".size yaid_sigreturn, .-yaid_sigreturn",
    ".popsection",
);
unsafe extern "C" {
    fn yaid_sigreturn();
}

pub(crate) fn signal_restorer() -> usize {
    yaid_sigreturn as *const () as usize
}

// Keep the entry ABI in the architecture module, not in PID 1 logic.
#[macro_export]
macro_rules! linux_entry {
    ($entry:path) => {
        core::arch::global_asm!(
            ".pushsection .text._start,\"ax\",@progbits",
            ".global _start",
            ".type _start,@function",
            "_start:",
            "xor ebp, ebp",
            "cld",
            "and rsp, -16",
            "call {entry}",
            "ud2",
            ".size _start, .-_start",
            ".popsection",
            entry = sym $entry,
        );
    };
}

// Only the fixture requires initial argv/envp. Keep the production entry
// point argument-free until kernel command-line parsing is needed.
#[macro_export]
macro_rules! linux_entry_args {
    ($entry:path) => {
        core::arch::global_asm!(
            ".pushsection .text._start,\"ax\",@progbits",
            ".global _start", ".type _start,@function", "_start:",
            "xor ebp, ebp", "cld", "mov rdi, rsp", "and rsp, -16",
            "call {entry}", "ud2", ".size _start, .-_start", ".popsection",
            entry = sym $entry,
        );
    };
}
