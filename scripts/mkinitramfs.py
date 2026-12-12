#!/usr/bin/env python3
"""Build a disposable, unprivileged 64-bit QEMU initramfs for yaid VM tests.

Only host Python's standard library is used. Device nodes and ownership are
encoded in the archive; no host mounts, chroot or root permissions are needed.
"""

import argparse
import gzip
from pathlib import Path
import stat


def append_entry(archive, name, inode, mode, data=b"", major=0, minor=0):
    name_bytes = name.encode("ascii") + b"\0"
    fields = (
        inode, mode, 0, 0, 2 if stat.S_ISDIR(mode) else 1, 0, len(data),
        0, 0, major, minor, len(name_bytes), 0,
    )
    archive.extend(b"070701")
    archive.extend("".join(f"{field:08x}" for field in fields).encode("ascii"))
    archive.extend(name_bytes)
    archive.extend(b"\0" * (-len(archive) % 4))
    archive.extend(data)
    archive.extend(b"\0" * (-len(archive) % 4))


def service(kind, command, extra="", deps="", rest=""):
    return (f"[service]\ntype = {kind}\nexec = /bin/yaid-fixture\n"
            f"arg = {command}\noutput = null\n{extra}"
            + (f"\n[dependencies]\n{deps}" if deps else "") + rest)


def target(requires=(), wants=(), after=()):
    return "[service]\ntype = target\n\n[dependencies]\n" + "".join(
        f"{key} = {name}\n"
        for key, names in (("requires", requires), ("wants", wants), ("after", after))
        for name in names
    )


def definitions(profile):
    global_conf = "[yaid]\ndefault_target = default.target\nhostname = yaid-test\n"
    if profile == "empty":
        return global_conf, {"default.target": target()}
    if profile == "invalid":
        return "[yaid]\nunknown = broken\n", {"default.target": target()}
    if profile == "fatal":
        return global_conf, {"default.target": target(requires=("absent.service",))}
    if profile == "warning":
        return global_conf, {"default.target": target(wants=("absent.service",))}
    if profile == "admin":
        return global_conf, {
            "default.target": target(requires=("managed.service", "tree.service", "detached.service", "admin-read.service", "admin-denied.service"), wants=("console.service",)),
            "managed.service": service("simple", "simple", rest="\n[restart]\npolicy = always\ndelay = 200ms\n"),
            "tree.service": service("simple", "tree", rest="\n[timeouts]\nstop = 1s\n"),
            "detached.service": service("forking", "forking-detached", extra="pid_file = /run/yaid-test.pid\n"),
            "admin-read.service": service("oneshot", "admin-read", extra="uid = 65534\ngid = 65534\n", deps="requires = managed.service\n"),
            "admin-denied.service": service("oneshot", "admin-denied", extra="uid = 65534\ngid = 65534\n", deps="requires = managed.service\n"),
            "console.service": "[service]\ntype = simple\nexec = /bin/yaid-fixture\narg = console\nafter_boot = true\ninput = console\noutput = console\n",
            "unused.service": service("simple", "simple"),
        }
    if profile == "containment":
        conf, defs = definitions("admin")
        defs["default.target"] = target(requires=("managed.service", "uncontained.service", "warning.service", "admin-read.service", "admin-denied.service"), wants=("diagnostic.service", "console.service"))
        defs["uncontained.service"] = service("simple", "simple", extra="cgroup = false\n")
        defs["warning.service"] = service("oneshot", "warning", extra="warn_exit = 75\nstderr = log\n")
        defs["diagnostic.service"] = service("oneshot", "diagnostic", extra="stderr = log\n")
        return conf, defs
    if profile == "readiness":
        conf, defs = definitions("containment")
        defs["default.target"] = target(requires=("managed.service", "pipe.service", "pipe17.service", "accepted.service", "oneshot-tree.service", "admin-read.service", "admin-denied.service"), wants=("broken-pipe.service", "console.service"))
        defs["pipe.service"] = service("notify", "pipe-ready", extra="readiness = pipe\n")
        defs["pipe17.service"] = service("notify", "pipe-ready-17", extra="readiness = pipe\nready_fd = 17\n")
        defs["broken-pipe.service"] = service("notify", "pipe-no-ready", extra="readiness = pipe\n")
        defs["accepted.service"] = service("oneshot", "fail", extra="success_exit = 7\n")
        defs["oneshot-tree.service"] = service("oneshot", "oneshot-tree")
        defs["slow.service"] = service("notify", "never-ready", rest="\n[timeouts]\nstart = 30s\nstop = 1s\n")
        defs["independent.service"] = service("simple", "simple", extra="stop_signal = 15\n")
        return conf, defs
    if profile == "core":
        conf, defs = definitions("readiness")
        defs["default.target"] = target(requires=("managed.service", "pipe.service", "pipe17.service", "pipe1023.service", "accepted.service", "oneshot-tree.service", "admin-read.service", "admin-denied.service", "malformed.service", "ipc-root.service", "orphan-check.service"), wants=("broken-pipe.service", "console.service"))
        defs["pipe1023.service"] = service("notify", "pipe-ready-1023", extra="readiness = pipe\nready_fd = 1023\n")
        defs["malformed.service"] = service("oneshot", "ipc-malformed")
        # Finish the baseline authorization probes before deliberately exhausting
        # all non-root IPC slots. The root probe still runs during exhaustion.
        defs["ipc-hold.service"] = service("notify", "ipc-hold", extra="uid = 65534\ngid = 65534\nreadiness = pipe\n", deps="requires = admin-read.service\nrequires = admin-denied.service\n")
        defs["ipc-root.service"] = service("oneshot", "admin-read", deps="requires = ipc-hold.service\n")
        defs["orphan-storm.service"] = service("oneshot", "orphan-storm", extra="cgroup = false\n")
        defs["orphan-check.service"] = service("oneshot", "orphan-check", deps="requires = orphan-storm.service\n")
        defs["nested.service"] = service("notify", "nested-tree", extra="readiness = pipe\n", rest="\n[timeouts]\nstop = 2s\n")
        defs["wants-slow.service"] = service("oneshot", "oneshot", deps="wants = slow.service\n")
        defs["flap.service"] = service("notify", "flap", extra="readiness = pipe\n", rest="\n[restart]\npolicy = always\ndelay = 100ms\n\n[timeouts]\nstart = 30s\n")
        defs["wants-flap.service"] = service("oneshot", "oneshot", deps="wants = flap.service\n")
        return conf, defs
    if profile == "shutdown":
        return global_conf, {
            "default.target": target(requires=("orphan.service",)),
            "orphan.service": service("oneshot", "shutdown-orphan", extra="cgroup = false\n"),
        }
    if profile == "happy":
        return global_conf, {
            "default.target": target(requires=("setup.service", "notify.service", "fork.service", "foreground.service", "credentials.service"), after=("unused.service",)),
            "setup.service": service("oneshot", "oneshot"),
            "notify.service": service("notify", "notify"),
            "fork.service": service("forking", "forking", extra="pid_file = /run/yaid-test.pid\n"),
            "foreground.service": service("simple", "simple", deps="requires = setup.service\nafter = notify.service\n"),
            "credentials.service": service("oneshot", "credentials", extra='arg = "two words"\nenv = TEST_VALUE=literal $HOME\nuid = 65534\ngid = 65534\ngroup = 123\ncwd = /\numask = 027\n'),
            # This definition exists but must never be pulled in by after alone.
            "unused.service": service("simple", "fail"),
        }
    if profile == "failures":
        return global_conf, {
            "default.target": target(requires=("healthy.service",), wants=("missing-exec.service", "crash.service", "timeout.service", "cycle-a.service", "blocked.service", "bad-fork.service"), after=("unused.service",)),
            "healthy.service": service("oneshot", "oneshot"),
            "missing-exec.service": "[service]\ntype = simple\nexec = /no/such/executable\n",
            "crash.service": service("simple", "fail", rest="\n[restart]\npolicy = on-failure\ndelay = 200ms\nlimit = 3\ninterval = 60s\n"),
            "timeout.service": service("notify", "never-ready", rest="\n[timeouts]\nstart = 1s\nstop = 1s\n"),
            "cycle-a.service": service("simple", "simple", deps="requires = cycle-b.service\n"),
            "cycle-b.service": service("simple", "simple", deps="after = cycle-a.service\n"),
            "blocked.service": service("simple", "simple", deps="requires = absent.service\n"),
            "bad-fork.service": service("forking", "bad-pid", extra="pid_file = /run/yaid-bad.pid\n"),
            "unused.service": service("simple", "fail"),
        }
    if profile == "startup-only":
        return global_conf, {
            "default.target": target(requires=("dependent.service",)),
            "temporary.service": service("simple", "fail"),
            "dependent.service": service("simple", "simple", deps="requires = temporary.service\n"),
        }
    raise ValueError(profile)


def elf(path, parser, machine):
    data = path.read_bytes()
    if not data.startswith(b"\x7fELF\x02\x01") or int.from_bytes(data[18:20], "little") != machine:
        parser.error(f"{path}: expected matching little-endian ELF64 (machine {machine})")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="compiled yaid executable")
    parser.add_argument("output", type=Path, help="output .cpio.gz path")
    parser.add_argument("--arch", choices=("x86_64", "aarch64", "riscv64"), default="x86_64")
    parser.add_argument("--fixture", type=Path, help="compiled yaid-fixture test executable")
    parser.add_argument("--yaau", type=Path, help="compiled administration utility")
    parser.add_argument("--yaesh", type=Path, help="compiled recovery shell")
    parser.add_argument("--no-cgroups", action="store_true", help="disable cgroups in generated configuration")
    parser.add_argument("--profile", default="empty", choices=("empty", "happy", "warning", "failures", "fatal", "invalid", "startup-only", "admin", "containment", "readiness", "core", "shutdown"))
    parser.add_argument("--test-console", action="store_true", help="add a fixture console to a bootable profile")
    parser.add_argument("--bad-run", action="store_true", help="make /run a file to test degraded boot")
    parser.add_argument("--no-config", action="store_true", help="omit /etc/yaid to exercise emergency reaping")
    args = parser.parse_args()
    if args.profile in ("happy", "failures", "startup-only", "admin", "containment", "readiness", "core", "shutdown") and not args.fixture:
        parser.error("this profile requires --fixture PATH")
    if args.profile in ("admin", "containment", "readiness", "core") and not (args.yaau and args.yaesh):
        parser.error("admin profile requires --yaau and --yaesh")
    machine = {"x86_64": 62, "aarch64": 183, "riscv64": 243}[args.arch]
    binary = elf(args.binary, parser, machine)
    archive = bytearray()
    entries = [(name, stat.S_IFDIR | 0o755, b"", 0, 0)
               for name in (".", "dev", "proc", "sys", "etc", "bin", "sbin")]
    entries += [
        ("run", (stat.S_IFREG if args.bad_run else stat.S_IFDIR) | 0o755, b"", 0, 0),
        ("dev/console", stat.S_IFCHR | 0o600, b"", 5, 1),
        ("dev/null", stat.S_IFCHR | 0o666, b"", 1, 3),
        ("init", stat.S_IFREG | 0o755, binary, 0, 0),
    ]
    if args.fixture:
        entries.append(("bin/yaid-fixture", stat.S_IFREG | 0o755, elf(args.fixture, parser, machine), 0, 0))
    for name in ("yaau", "yaesh"):
        path = getattr(args, name)
        if path:
            entries.append((f"sbin/{name}", stat.S_IFREG | 0o755, elf(path, parser, machine), 0, 0))
    if not args.no_config:
        global_conf, services = definitions(args.profile)
        if args.test_console:
            if not (args.fixture and args.yaesh): parser.error("--test-console needs fixture and yaesh")
            services.setdefault("console.service", "[service]\ntype = simple\nexec = /bin/yaid-fixture\narg = console\nafter_boot = true\ninput = console\noutput = console\n")
            if "wants = console.service\n" not in services["default.target"]:
                services["default.target"] += "wants = console.service\n"
        if args.no_cgroups:
            global_conf += "cgroups = false\n"
        entries += [(name, stat.S_IFDIR | 0o755, b"", 0, 0) for name in ("etc/yaid", "etc/yaid/services")]
        entries.append(("etc/yaid/.fixture-guest", stat.S_IFREG | 0o444, b"yaid-disposable-fixture\n", 0, 0))
        entries.append(("etc/yaid/yaid.conf", stat.S_IFREG | 0o644, global_conf.encode(), 0, 0))
        for name, config in sorted(services.items()):
            entries.append((f"etc/yaid/services/{name}", stat.S_IFREG | 0o644, config.encode(), 0, 0))
    entries.append(("TRAILER!!!", 0, b"", 0, 0))
    for inode, (name, mode, data, major, minor) in enumerate(entries, 1):
        append_entry(archive, name, inode, mode, data, major, minor)
    archive.extend(b"\0" * (-len(archive) % 512))
    args.output.write_bytes(gzip.compress(archive, compresslevel=9, mtime=0))
    print(f"Created {args.output} (profile: {args.profile})")


if __name__ == "__main__":
    main()
