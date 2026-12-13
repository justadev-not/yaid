```text
                _     __
   __  ______ _(_)___/ /
  / / / / __ `/ / __  /
 / /_/ / /_/ / / /_/ /
 \__, /\__,_/_/\__,_/
/____/
```

yaid is yet another small Linux init system and service manager.

It is written in freestanding Rust and uses Linux syscalls directly, without
libc, a heap allocator or third-party crates. Service supervision runs in a
single-threaded `epoll` loop. Storage limits are set at compile time.

yaid is experimental and under active development. Configuration, commands and
protocols may change without backwards compatibility. Development is
AI-assisted. The implementation has not undergone an independent security
audit. See [security reporting](SECURITY.md).

## Programs

- `yaid` (Yet Another Initialization Daemon): PID 1 and service supervision.
- `yaau` (Yet Another Administration Utility): local administration client.
- `yaesh` (Yet Another Emergency Shell): recovery shell.

Services can be simple, oneshot, forking or notify. Targets define startup
dependencies. The manager uses pidfds for process tracking and supports
restart policies, configuration reload and orderly shutdown.

Cgroups v2, bounded log history and emergency shell support are enabled by
default and can be disabled at build time. Automatic emergency shell access
requires an explicit kernel command-line option.

Networking, device management and desktop sessions are handled by external
programs.

## Build and installation

Requires Rust 1.100 or later, the target libraries and a linker.

```sh
cargo build --offline --locked --release --workspace
```

The default target is `x86_64-unknown-linux-gnu`. Use `--target` to select
another architecture. Binaries are written to `target/<target>/release/`.

Linux 5.15 is the intended minimum. The 0.1.0 x86-64 release passed the acceptance
suite on Linux 5.15.223 and 6.12.85. AArch64 and RV64 are compile-tested only.
The exact 5.15.0 baseline has not been tested.

Test in a VM first. Keep the existing init installed. See the
[installation instructions](docs/install.md) for configuration and temporary
bootloader arguments.

## Configuration

Example `/etc/yaid/services/sshd.service`:

```ini
[service]
type = simple
exec = /usr/sbin/sshd
arg = -D

[restart]
policy = on-failure
```

Add the service to a target's dependencies and configure its prerequisites
to start it at boot. Arguments are literal and are not passed through a shell.

```sh
yaau check
yaau list
yaau status sshd.service
```

See [configuration](docs/configuration.md) for the full syntax and service
semantics.

## Alpine

![Alpine console boot with yaid](docs/screenshots/alpine-boot.png)

Alpine 3.25 in QEMU/KVM. The screenshot shows a 585 ms initialization with
29 loaded service and target definitions. The same setup runs
[XFCE](docs/screenshots/alpine-xfce.png) with D-Bus, udev and elogind.
See the [Alpine guide](docs/alpine.md).

## Testing

The following builds the test binaries and runs the VM suite on x86-64:

```sh
scripts/build-release.sh x86_64-unknown-linux-gnu ../yaid-builds
python3 scripts/test-release.py
```

The runner builds and caches a guest kernel or accepts an existing kernel.
See [testing](docs/testing.md) for host requirements and options.

For the 0.1.0 release, in 20 synthetic benchmark runs on x86-64 KVM with Linux 5.15.223:

- Median initialization: 24 ms (7–38 ms).
- Median PID 1 RSS: 1,056 KiB.
- Median status request roundtrip: 3.4 ms.
- Zero CPU ticks recorded in each approximately one-second idle sample.

Initialization time excludes kernel boot. The workload and full results
are in [testing.md](docs/testing.md#measurements).

## Documentation

- [Installation](docs/install.md)
- [Configuration](docs/configuration.md)
- [Administration and recovery](docs/usage.md)
- [Design](docs/design.md)
- [Protocol](docs/protocol.md)
- [Testing](docs/testing.md)
- [Alpine integration](docs/alpine.md)

Licensed under [Apache-2.0](LICENSE).
