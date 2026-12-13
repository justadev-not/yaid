/* Host-only check against installed Linux UAPI headers, not linked to yaid. */
#include <stddef.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <poll.h>
#include <linux/eventpoll.h>
#include <linux/stat.h>
#include <linux/sched.h>
#include <linux/signalfd.h>
#include <linux/time_types.h>
#include <asm/siginfo.h>
#include <asm/statfs.h>
#include <asm/signal.h>
#include <asm/fcntl.h>
#include <asm/socket.h>
#include <linux/openat2.h>
#include <asm/unistd.h>
#define SIZE(T, N) _Static_assert(sizeof(T) == (N), #T " size")
#define OFFSET(T, F, N) _Static_assert(offsetof(T, F) == (N), #T "." #F " offset")
#if defined(__x86_64__)
SIZE(struct epoll_event, 12);
OFFSET(struct epoll_event, data, 4);
#else
SIZE(struct epoll_event, 16);
OFFSET(struct epoll_event, data, 8);
#endif
SIZE(struct statx, 256);
OFFSET(struct statx, stx_mode, 28);
OFFSET(struct statx, stx_ino, 32);
OFFSET(struct statx, stx_nlink, 16);
OFFSET(struct statx, stx_mnt_id, 144);
SIZE(struct clone_args, 88);
OFFSET(struct clone_args, cgroup, 80);
SIZE(struct signalfd_siginfo, 128);
SIZE(siginfo_t, 128);
OFFSET(siginfo_t, si_code, 8);
OFFSET(siginfo_t, si_pid, 16);
OFFSET(siginfo_t, si_status, 24);
SIZE(struct __kernel_timespec, 16);
SIZE(struct __kernel_itimerspec, 32);
SIZE(struct statfs, 120);
SIZE(struct open_how, 24);
#if defined(__riscv)
SIZE(struct sigaction, 24);
#else
SIZE(struct sigaction, 32);
#endif
#if defined(__aarch64__)
_Static_assert(O_DIRECTORY == 0x4000 && O_NOFOLLOW == 0x8000, "open flags");
#else
_Static_assert(O_DIRECTORY == 0x10000 && O_NOFOLLOW == 0x20000, "open flags");
#endif
_Static_assert(__NR_clone3 == 435 && __NR_pidfd_open == 434 && __NR_pidfd_send_signal == 424 && __NR_close_range == 436 && __NR_openat2 == 437, "syscall numbers");

SIZE(struct msghdr, 56);
OFFSET(struct msghdr, msg_iov, 16);
OFFSET(struct msghdr, msg_control, 32);
OFFSET(struct msghdr, msg_flags, 48);
SIZE(struct iovec, 16);
SIZE(struct cmsghdr, 16);
SIZE(struct sockaddr_un, 110);
SIZE(struct pollfd, 8);

_Static_assert(AF_UNIX == 1 && SOCK_DGRAM == 2 && SOCK_SEQPACKET == 5, "Unix socket types");
_Static_assert(SOL_SOCKET == 1 && SO_PASSCRED == 16 && SO_PEERCRED == 17, "Unix socket options");
_Static_assert(MSG_NOSIGNAL == 0x4000 && MSG_CMSG_CLOEXEC == 0x40000000 && MSG_TRUNC == 0x20 && MSG_CTRUNC == 8, "message flags");
_Static_assert(POLLIN == 1 && POLLOUT == 4 && EPOLLPRI == 2 && EPOLLOUT == 4, "event flags");
_Static_assert(O_CREAT == 0x40 && O_EXCL == 0x80, "file creation flags");
_Static_assert(CLONE_PIDFD == 0x1000 && CLONE_INTO_CGROUP == (1ULL << 33), "clone flags");
#if defined(__x86_64__)
_Static_assert(__NR_getsockname == 51, "getsockname syscall");
#else
_Static_assert(__NR_getsockname == 204, "getsockname syscall");
#endif
