# Installation

Build and test in a disposable VM first. Failure of PID 1 can cause a kernel
panic. Keep the existing init installed and a bootloader entry that can use it.

## Build

Use Rust 1.100 or later. No Rust package downloads are needed for the project.
Install the appropriate Rust target libraries and linker before building.

```sh
cargo build --offline --locked --release --workspace --target x86_64-unknown-linux-gnu
```

Other supported source targets are `aarch64-unknown-linux-gnu` and
`riscv64gc-unknown-linux-gnu`; musl equivalents are configured as well. The
musl target build disables the bundled CRT, as the programs provide their
own entry point. Alpine's native target is handled by the reference APKBUILD.
Use `scripts/audit-elf.sh` on each resulting executable to check that no
interpreter, shared dependencies, undefined symbols, executable stack or
allocator symbols remain. This is not a runtime test.

Production features: `cgroups`, `log-history`, `emergency-shell` (all default).
For selected features use `-p yaid --no-default-features --features cgroups`,
for example. The probe and fixture features are for tests only. Do not install
an instrumented binary as your init.

The kernel must provide procfs, sysfs, tmpfs, devtmpfs, Unix sockets, epoll,
signalfd, timerfd, pidfds, clone3, openat2 and the other standard Linux 5.15
interfaces. Cgroups v2 requires the corresponding kernel support. Filesystem,
network and device drivers depend on the machine and userspace. A usable
console and a `/dev/null` device are needed. Do not confuse a container that
blocks these syscalls with a supported PID 1 environment.

## Install in the guest

Use root only in the guest. Install the three production binaries from one
build into `/usr/bin`, or an equivalent system path:

```sh
B=target/x86_64-unknown-linux-gnu/release
install -m 755 "$B/yaid" "$B/yaau" "$B/yaesh" /usr/bin/
```

Create `/etc/yaid/services` with root ownership and no group/world write
permission. Review `config/example`; it is a syntax example, not a bootable
configuration for every distribution. Configure the root mount, devices,
network, local filesystems and login as appropriate. For a worked example
see [Alpine](alpine.md).

```sh
yaau check
```

A successful check validates definitions and dependencies, not executable
availability, credentials, actual hardware or service readiness.

Add `init=/usr/bin/yaid` to a *temporary* bootloader command line, leaving the
existing arguments intact. Do not replace `/sbin/init`. For a trusted local
console only, `yaid.emergency_shell=1` permits automatic root recovery.

To return to the original init, reboot without the `init=` override. If
ordinary shutdown fails, use the VM's recovery console or boot the original
init to repair the configuration. Back up persistent data before testing.

Do not assume configuration or protocol compatibility between builds. Keep
matching versions of the daemon and utilities, and validate configurations
before changing them. Do not replace an active PID 1 executable.
