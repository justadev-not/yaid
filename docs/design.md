# Design

The workspace contains three programs and `yaid-common`, the
shared internal syscall, runtime, ABI and protocol code. The administration
client also uses the configuration parser for its offline check.

## Storage and event loop

The main loop is the sole owner of live service state and owned descriptors.
It runs on one thread. Configuration strings are stored in a fixed byte pool
with NUL terminators; definitions contain offsets and lengths. A second
configuration and slot table are used to validate and stage reloads. No heap,
external crates or libc are required by the production binaries. Compiler
memory routines are supplied by the common freestanding runtime.

Limits live in `crates/yaid/src/limits.rs`. Defaults include 256 definitions,
32 dependencies per definition, 64 arguments/environment entries, a 512 KiB
string pool per configuration and a 2 MiB maximum reload snapshot. The
service table has one main-process slot per service. Unmanaged child reaping
does not consume a service slot. Increasing limits increases static or stack
storage and traversal costs.

Epoll registrations carry a stable service handle and a generation, not a
bare descriptor or a slot index. Reload preserves live handles by service
name. Old generations are ignored. One absolute monotonic timerfd represents
the nearest deadline; pending reaps and work budgets keep progress possible
when signals coalesce or another descriptor is busy. Kernel operations can
still block. There is no hard real-time guarantee.

## Process supervision

Normal launch uses `clone3(CLONE_PIDFD)` without shared memory or descriptor
tables. A child sets its session, descriptor inheritance, signal disposition
and mask, credentials, working directory and umask before direct `execve`.
The exec-error pipe reports setup/exec failures. EOF alone is not proof of
exec success: a child could die before exec. Known child exits are processed
first. `notify` or `oneshot` provide stronger startup semantics than simple.

PID 1 observes child exits with waitid and reaps adopted orphans whether or
not they correspond to services. A forking launcher stays unreaped during PID
file validation. The candidate must be a live child of PID 1 and associated
with its launch's cgroup (or its original session without cgroups). Pidfds
are used for managed signals; unproven numeric PIDs are not treated as managed.

Dependencies are startup relationships, resolved before starting services.
The graph is bounded and cycles are detected using an iterative traversal.
Initial boot records its first startup outcomes separately from runtime
attempts. A successful later restart does not rewrite a failed boot result.
Start, stop and restart are state transitions with separate dependency,
execution and termination deadlines. Reload validates the replacement
before touching live records and rejects conflicting changes to active jobs.

## Cgroups v2

When enabled, launch creates a service directory under `/sys/fs/cgroup/yaid`
and uses CLONE_INTO_CGROUP. The original directory is pinned by a descriptor;
mount and inode identities are checked before path-based removal. Population
notifications wake cleanup; bounded polling covers missed or unavailable
notifications. Empty descendants are pruned through directory-relative
operations with bounded path length and scan work. Termination signals known
members via pidfds within a bounded graceful traversal and escalates with
`cgroup.kill` for the whole subtree. An owned group that cannot retire
blocks replacement rather than allowing overlapping instances. A deleted
original and a replacement at its old path are distinct objects.

Cgroups are a supervision mechanism, not a security sandbox. Privileged
administrators can move tasks or modify groups concurrently. No CPU/memory
resource controller policy or general delegation is provided. If cgroups
are disabled or unavailable, only main-process termination is guaranteed.
Individual services which manage their own hierarchy may opt out.

## Administration and logs

The root-owned runtime directory contains a local SOCK_SEQPACKET socket.
Peer credentials gate mutations. Connections, messages, processing per
iteration and deadlines are bounded. Four of the 32 client slots are reserved
for root. Pending encoded replies are retried without repeating the request.
The client retries transient connect/send failures within one deadline; it
never resubmits a request after a complete packet has been sent.
Listing and log pages are live views, not snapshots. The protocol is documented
in [protocol.md](protocol.md); no stable compatibility contract is promised.

The single runtime logger claims exclusive static history backing once.
Offline validation loggers never access it. Separate bounded rings hold
128 records of up to 512 bytes each by default, for public manager and private
service diagnostics. Console rendering and kernel log output are separate.
Records can be truncated or evicted. No persistent journal is provided.

## Shutdown and recovery

SIGHUP requests reload; SIGTERM/SIGINT reboot, SIGUSR1 halt, SIGUSR2/SIGPWR
poweroff. The ordinary loop stops accepting starts and restarts, drains
pending administration replies briefly and stops managed services in reverse
dependency order. A global 60-second managed deadline prevents indefinite
waiting in the manager. Remaining processes get SIGTERM and then SIGKILL.
The bounded `/proc` check ignores kernel threads and only shortens grace
periods when no userspace tasks and no unreaped direct children remain.
Unknown results retain the normal deadlines.

A short-lived internal worker attempts swapoff, sync and child-first unmounts
using a bounded mountinfo table. Root and busy mounts get best-effort
read-only remounts; `/dev` remains available for console access. Cleanup has
a 30-second budget. The parent then invokes the kernel power syscall.
Uninterruptible tasks, stalled storage, unusual mount setups and hardware
failure can defeat these measures. An emergency reaper handles fatal early
errors or panic separately from the normal manager; no regular IPC is
promised in that mode. Automatic root recovery is opt-in.

## Boundaries

Trusted service configuration is privileged code in effect. Restrict its
ownership and permissions. Do not rely on cgroups to isolate hostile root,
peer credentials after descriptor transfer, console output as a secure audit
log, or a passing test suite as a security guarantee. Configuration and
internal protocols can change while the project is experimental.

The core mounts essential virtual filesystems. It does not implement fstab
policy, DHCP, hotplug management, session management, network time, a POSIX
shell, a desktop stack or a persistent logging daemon. These belong in
separately supervised userspace services.

## Kernel interfaces

- [clone3](https://man7.org/linux/man-pages/man2/clone.2.html)
- [pidfd_open](https://man7.org/linux/man-pages/man2/pidfd_open.2.html)
- [waitid](https://man7.org/linux/man-pages/man2/wait.2.html)
- [epoll](https://man7.org/linux/man-pages/man7/epoll.7.html)
- [openat2](https://man7.org/linux/man-pages/man2/openat2.2.html)
- [Unix sockets](https://man7.org/linux/man-pages/man7/unix.7.html)
- [Cgroups v2](https://docs.kernel.org/admin-guide/cgroup-v2.html)
