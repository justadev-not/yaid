# Testing

Use a disposable guest. All test scripts run as an ordinary host user.

## One-command resource preparation and testing

From a source checkout, stage the test and production executables first.
For example, with the x86-64 GNU target installed:

```sh
scripts/build-release.sh x86_64-unknown-linux-gnu ../yaid-builds
```

Alternatively, extract the test bundle into a working directory. It contains
the source tree and adjacent `yaid-builds` for the packaged targets; no Rust
rebuild is needed. The ordinary Cargo build alone does not produce the test
variants. For a different staging location, pass `--binaries` with the
architecture-specific directory.

Run the following as a normal user on Linux, from the extracted source tree:

```sh
python3 scripts/test-release.py
```

The script selects the architecture-matching release binaries, fetches the
pinned Linux 5.15.223 source archive from `cdn.kernel.org`, validates its
SHA-256 against a built-in pin from kernel.org's published checksum manifest,
extracts it to the private user cache, configures a guest kernel with ext4,
virtio block and the correct serial transport built in, disables modules, and
builds the kernel locally. It verifies the resolved `.config` before compiling.
It caches the image and its configuration digests in
`${XDG_CACHE_HOME:-$HOME/.cache}/yaid/test-kernels`. Subsequent runs reuse a
matching cache; the cache is user-owned and should not be manually modified.
The source archive is roughly 120-140 MiB, and kernel compilation requires
additional disk space and build time. The script does not invoke sudo,
install host packages, alter the host kernel, attach existing VM disks or
use network-connected guests. Pinned checksums are not runtime GPG signature
verification. Pinned versions are reproducible test inputs, not production
kernel recommendations.

### Host prerequisites

Python 3, QEMU system emulator for the guest architecture, e2fsprogs, GNU
make, GCC/binutils (or the selected cross compiler), flex, bison, bc, perl,
OpenSSL development headers, libelf development headers, tar, xz and normal
kernel-build tools. Examples for an x86-64 host (install only what is missing):

```sh
# Arch-based host
sudo pacman -S --needed base-devel bc flex bison libelf openssl xz cpio e2fsprogs qemu-system-x86
# Debian-based host
sudo apt install build-essential bc flex bison libelf-dev libssl-dev xz-utils cpio e2fsprogs qemu-system-x86
```

For AArch64 and RV64, also install their QEMU emulators, firmware where
required (e.g. OpenSBI), and compatible cross-GCC/binutils. On Debian the
cross compiler packages are `gcc-aarch64-linux-gnu` and `gcc-riscv64-linux-gnu`.
The default prefixes are `aarch64-linux-gnu-` and `riscv64-linux-gnu-`;
`--cross-compile` overrides a prefix for one architecture. For the original
5.15 release, a compatible older compiler may be needed on modern hosts;
`--cc` selects the target compiler. Missing host tools are reported up front;
package installation is deliberately left to the user.

### Fast path using a local kernel

```sh
python3 scripts/test-release.py --kernel ~/Downloads/vmlinuz
```

This skips all download and kernel-build work. Persistence will report SKIP
if ext4 is not registered, the virtio disk is absent, or host mkfs.ext4 is
missing. Other mount errors remain FAIL. Prepared-kernel runs fail on any
skip by default. Use `--require-all` for strict local-kernel validation or
`--allow-skip` to explicitly permit skips on a prepared kernel.

### Other test configurations

```sh
# Original minimum baseline, rather than a patched 5.15 LTS kernel
python3 scripts/test-release.py --kernel-version 5.15
# Newer pinned LTS family
python3 scripts/test-release.py --kernel-version 6.12.85
# Prepare and print the kernel path without launching a guest
python3 scripts/test-release.py --prepare-only
# Offline reuse of a previously prepared kernel
python3 scripts/test-release.py --offline
# One scenario, using the prepared kernel
python3 scripts/test-release.py --case persistent
# Cross-architecture validation, TCG where necessary
python3 scripts/test-release.py --arch aarch64
python3 scripts/test-release.py --arch riscv64
# Six combinations of the two LTS pins and three architectures
python3 scripts/test-release.py --arch all --kernel-version all
```

KVM is selected automatically when the host and guest architecture match
and `/dev/kvm` is accessible; otherwise TCG is used. Override with `--accel`
if needed. Use `--jobs`, `--timeout`, `--cpus`, `--memory`, `--cache` and
`--output` to adjust resources or locations. Existing result directories are
not overwritten by the wrapper. `--prepare-only` needs no release binary or
emulator. `--offline` is not an implicit download or installation request.

## Direct runner

```sh
./scripts/host-test.sh
python3 scripts/test-tools.py
B=../yaid-builds/x86_64-unknown-linux-gnu
KERNEL=/path/to/bzImage
python3 scripts/vm-test.py --kernel "$KERNEL" --binaries "$B" \
  --arch x86_64 --accel kvm --output results-x86
```

Default tests: empty, happy, warning, failures, startup-only, admin, containment,
readiness, core, reload, cgroups, recovery, fatal, persistent, shutdown, and panic
and minimal when the supplied variants are available (17 scenarios with the
release bundle). `--case` can be repeated to choose scenarios. The `bench`
case is opt-in. The recovery repair scenario stops after boot because its
repaired fixture has no normal console; other normal cases assert actual
QMP guest poweroff. Persistent also checks guest reset, disk mount identity,
cleanup messages and retained data after reboot. The shutdown fixture
requires TERM grace and escalation for an unmanaged TERM-blocking orphan;
empty boot requires the early quiescence path. Normal boot cases check that
the boot summary is emitted before the interactive shell's banner, without
an artificial fixture sleep. Unexpected warnings or errors in a boot
summary fail the case; deliberately failing profiles have explicit allowed
outcomes. Cgroup retirement includes a 48-level empty subtree regression.
The deliberately failed readiness pipe must
have a specific EOF explanation. Test runner failures are not automatically
proof of production defects.

The runner retains serial and QMP JSON-lines logs, `results.json` and
`summary.json`; the wrapper additionally records kernel and executable
SHA-256 fingerprints, VM settings and architecture in `environment.json`.
Exit status is nonzero on any failure, or skip with `--require-all`. Host
preflight failures occur before the suite instead of producing many bogus
failed cases. A skipped case is not a pass. Full socket-send backpressure,
ancillary FD floods and desktop seat/ACL behavior need further validation.

## Host tests and builds

Run `scripts/host-test.sh` for native ABI checks, common unit tests and all eight
production feature combinations. `scripts/test-tools.py` checks the VM tooling
without a VM or network. `cargo fmt --all -- --check` checks formatting.
Use `scripts/build-release.sh` to build and audit the release and test binaries.
It expects installed target sysroots unless the supported build-std options
are supplied. A successful build writes a `build-info.json` manifest with
source revision, compiler, build settings and executable digests. The ELF
audit requires unstripped symbols; missing symbol data is not a pass.
GitHub Actions runs host checks, cross-builds and a native QEMU smoke suite.
The host tests use Rust's standard harness and a 16 MiB test-thread stack;
this is not a production stack requirement. Only the freestanding binaries
are installed on the guest. The fixture, minimal build and panic probe belong
in the test bundle, not in an installation package.

## Measurements

```sh
python3 scripts/test-release.py --case bench --repeat 20
```

Keep the guest kernel, CPU count, memory, QEMU version and acceleration mode
fixed for comparisons. `boot_ms` measures PID 1 startup to its boot summary;
`prompt_after_launch_ms` includes QEMU and the kernel. RSS is a snapshot from
`/proc/1/status`. The status roundtrip includes serial and shell overhead.
The idle tick sample lasts about one second; zero ticks does not prove zero
CPU usage. `poweroff_ms` and `reboot_ms` are measured to the corresponding
QMP event. A benchmark workload with a service that needs a stop deadline
will take longer to shut down than an empty guest.

To compare two completed benchmark runs, pass the directories containing their
`environment.json`, `results.json` and final `summary.json` files:

```sh
python3 scripts/compare-bench.py before/x86_64/5.15.223 after/x86_64/5.15.223
```

The comparison rejects mismatched environments, incomplete runs, inconsistent
summaries, missing metrics and failed or skipped benchmark samples. It reports both binary identities, sample statistics
and median deltas as JSON. Zero baselines have no percentage delta. Matching
metadata does not establish identical host load or statistical significance.

Report the median, range, p95, sample count and host/guest configuration.
Use the recorded binary and kernel digests to identify what was measured.
Do not treat results for other executables or kernels as proof about this one.
A passed suite is evidence, not a proof of correctness. A skipped case is not
part of a pass count. Runtime validation on real hardware and desktop systems
is separate from static builds and synthetic fixtures.

### Recorded results

The 0.1.0 x86-64 GNU binaries passed all 17 acceptance scenarios on each of
Linux 5.15.223 and 6.12.85 (KVM). The benchmark on 5.15.223 passed 20 runs:

| Metric | Min | Median | p95 | Max |
| --- | ---: | ---: | ---: | ---: |
| Initialization (ms) | 7 | 24 | 26 | 38 |
| VM launch to prompt (ms) | 968.4 | 998.9 | 1027.1 | 1035.4 |
| PID 1 RSS (KiB) | 1048 | 1056 | 1056 | 1060 |
| Status roundtrip (ms) | 2.4 | 3.4 | 3.9 | 4.1 |
| Poweroff (ms) | 1109.3 | 1110.4 | 1112.4 | 1115.5 |

All 20 idle samples recorded zero CPU ticks. Host environment metadata was
not supplied with these measurements, so they are not a controlled comparison
with other systems. Native Alpine 3.25 x86-64 packaging and an XFCE session
were also exercised on Linux 7.3.8-0-lts: 29 loaded definitions, a clean 585 ms
initialization, networking and persistent data across reboot. The PAM path
selection in the profile installer was corrected after this test; the Rust
executables are unchanged. Fresh-user device ACLs and desktop shutdown
requests were not independently verified.

These results are for the published 0.1.0 release, not subsequent development
commits. AArch64 and RV64 are compile-tested, not runtime-validated. The exact Linux
5.15.0 baseline and an independent comprehensive safety audit remain pending.

## Release archives

From a clean Git checkout, with all desired target builds staged in
`yaid-builds` from that same revision, run (Python 3.11 or later):

```sh
python3 scripts/package-release.py --builds ../yaid-builds --output ../release
```

Source files are read from the tracked Git tree, not the worktree. Staged
binary hashes and source metadata must match. The source and production
binary archives are separate from the test bundle.
The archive timestamps and ownership are normalized; identical input files
produce identical archives.
