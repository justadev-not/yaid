//! Standalone test executable for a disposable VM. Not installed or included
//! in production builds. Uses only the same internal freestanding runtime.
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]
use core::{ffi::CStr, fmt::Write, panic::PanicInfo};
use yaid_common::{abi::*, fixed::TextBuffer, protocol as p, syscall};

yaid_common::freestanding_memory!();
yaid_common::linux_entry_args!(fixture_main);

fn forever() -> ! {
    loop {
        syscall::sleep_briefly();
    }
}
fn delay() {
    for _ in 0..5 {
        syscall::sleep_briefly();
    }
}
fn report(text: &[u8]) {
    let _ = syscall::write(1, text);
}

extern "C" fn fixture_main(stack: *const usize) -> ! {
    // SAFETY: Linux process-entry ABI, initial argc/argv and envp on the
    // kernel-created stack. Only invoked by the entry assembly above.
    let (args, env) = unsafe {
        let argc = *stack;
        if argc > 128 {
            syscall::exit(100);
        }
        let args = core::slice::from_raw_parts(stack.add(1), argc);
        let env_start = stack.add(argc + 2);
        let mut envc = 0;
        while envc < 256 && *env_start.add(envc) != 0 {
            envc += 1;
        }
        if envc == 256 {
            syscall::exit(100);
        }
        (args, core::slice::from_raw_parts(env_start, envc))
    };
    let arg = |i: usize| -> Option<&CStr> {
        // SAFETY: argv pointers are NUL-terminated kernel-provided strings.
        args.get(i)
            .map(|p| unsafe { CStr::from_ptr(*p as *const _) })
    };
    let get_env = |key: &[u8]| -> Option<&CStr> {
        for p in env {
            // SAFETY: envp strings are valid through process lifetime.
            let item = unsafe { CStr::from_ptr(*p as *const _) };
            if item.to_bytes().starts_with(key) {
                return CStr::from_bytes_with_nul(&item.to_bytes_with_nul()[key.len()..]).ok();
            }
        }
        None
    };
    // Never run the destructive test modes against the host. The generated
    // disposable initramfs contains this marker; the production APK does not.
    if syscall::open(
        c"/etc/yaid/.fixture-guest",
        O_RDONLY | O_CLOEXEC | O_NOFOLLOW,
    )
    .is_err()
    {
        syscall::exit(120);
    }
    let mode = arg(1).map(CStr::to_bytes);
    match mode {
        Some(b"oneshot") => {
            delay();
            syscall::exit(0);
        }
        Some(b"warning") => {
            let _ = syscall::write(2, b"fixture: optional resource unavailable\n");
            syscall::exit(75);
        }
        Some(b"diagnostic") => {
            let _ = syscall::write(2, b"fixture: private stderr marker\n");
            syscall::exit(7);
        }
        Some(b"simple") => forever(),
        Some(b"fail") => {
            delay();
            syscall::exit(7);
        }
        Some(b"notify") => {
            delay();
            let Some(address) = get_env(b"NOTIFY_SOCKET=") else {
                syscall::exit(101)
            };
            if syscall::fixture_send_notify(address, b"READY=1\nSTATUS=fixture ready").is_err() {
                syscall::exit(102);
            }
            forever();
        }
        Some(b"pipe-ready" | b"pipe-ready-17" | b"pipe-ready-1023") => {
            let fd = match mode {
                Some(b"pipe-ready-17") => 17,
                Some(b"pipe-ready-1023") => 1023,
                _ => 3,
            };
            if !syscall::fixture_only_inherited_fd(Some(fd)) || syscall::write(fd, b"\n") != Ok(1) {
                syscall::exit(117);
            }
            forever();
        }
        Some(b"flap") => {
            if syscall::open(c"/run/yaid-flap-first", O_RDONLY | O_CLOEXEC).is_err() {
                if syscall::fixture_write_file(c"/run/yaid-flap-first", b"started").is_err()
                    || syscall::write(3, b"\n") != Ok(1)
                {
                    syscall::exit(139);
                }
                for _ in 0..30 {
                    syscall::sleep_briefly();
                }
                syscall::exit(0);
            }
            for _ in 0..200 {
                if syscall::open(c"/run/yaid-flap-ready", O_RDONLY | O_CLOEXEC).is_ok() {
                    if syscall::write(3, b"\n") != Ok(1) {
                        syscall::exit(140);
                    }
                    forever();
                }
                syscall::sleep_briefly();
            }
            syscall::exit(141);
        }
        Some(b"pipe-no-ready") => syscall::exit(0),
        Some(b"oneshot-tree") => {
            // SAFETY: single-threaded disposable guest process.
            match unsafe { syscall::fork_probe() } {
                Ok(0) => forever(),
                Ok(pid) => {
                    let mut b = TextBuffer::<32>::new();
                    let _ = writeln!(b, "{pid}");
                    if syscall::fixture_write_file(c"/run/yaid-oneshot-tree.pid", b.as_bytes())
                        .is_err()
                    {
                        syscall::exit(118);
                    }
                    syscall::exit(0);
                }
                Err(_) => syscall::exit(119),
            }
        }
        Some(b"ipc-malformed") => {
            let mut data = [0u8; p::MAX + 1];
            for kind in 0..4 {
                let fd = syscall::control_connect(p::SOCKET).unwrap_or_else(|_| syscall::exit(121));
                let n = match kind {
                    0 => {
                        data[..3].copy_from_slice(b"bad");
                        3
                    }
                    1 => {
                        let n = p::encode(&mut data, p::STATUS, b"managed.service").unwrap();
                        data[4] = 9;
                        n
                    }
                    2 => p::encode(&mut data, 999, b"").unwrap(),
                    _ => data.len(),
                };
                if syscall::send_packet(&fd, &data[..n]).is_err()
                    || syscall::wait_readable(&fd, 3000) != Ok(true)
                {
                    syscall::exit(122);
                }
                match syscall::recv_packet(&fd, &mut data) {
                    Ok(0) | Err(syscall::Errno::ECONNRESET) if kind == 3 => {}
                    Ok(n) if kind != 3 => {
                        if !p::decode(&data[..n]).is_some_and(|(op, body)| {
                            op == p::REPLY && body.len() >= 8 && p::cursor(&body[..4]) == Some(1)
                        }) {
                            syscall::exit(123);
                        }
                    }
                    _ => syscall::exit(124),
                }
            }
            syscall::exit(0);
        }
        Some(b"ipc-hold") => {
            let mut clients: [Option<syscall::Fd>; 28] = [const { None }; 28];
            for slot in &mut clients {
                *slot = Some(
                    syscall::control_connect(p::SOCKET).unwrap_or_else(|_| syscall::exit(125)),
                );
            }
            if syscall::write(3, b"\n") != Ok(1) {
                syscall::exit(126);
            }
            // Keep the accepted non-root slots occupied while the root probe runs.
            for _ in 0..15 {
                syscall::sleep_briefly();
            }
            drop(clients);
            forever();
        }
        Some(b"shutdown-orphan") => {
            // Block TERM before fork; the adopted child is intentionally not
            // associated with a managed cgroup and needs global escalation.
            if syscall::prepare_signals(&[SIGTERM]).is_err() {
                syscall::exit(150);
            }
            match unsafe { syscall::fork_probe() } {
                Ok(0) => forever(),
                Ok(pid) => {
                    let mut line = TextBuffer::<32>::new();
                    let _ = writeln!(line, "{pid}");
                    if syscall::fixture_write_file(
                        c"/run/yaid-shutdown-orphan.pid",
                        line.as_bytes(),
                    )
                    .is_err()
                    {
                        syscall::exit(151);
                    }
                    syscall::exit(0);
                }
                Err(_) => syscall::exit(152),
            }
        }
        Some(b"orphan-storm") => {
            let mut pids = TextBuffer::<4096>::new();
            for _ in 0..160 {
                match unsafe { syscall::fork_probe() } {
                    Ok(0) => {
                        delay();
                        syscall::exit(0);
                    }
                    Ok(pid) => {
                        let _ = writeln!(pids, "{pid}");
                    }
                    Err(_) => syscall::exit(127),
                }
            }
            if syscall::fixture_write_file(c"/run/yaid-orphans", pids.as_bytes()).is_err() {
                syscall::exit(128);
            }
            syscall::exit(0);
        }
        Some(b"orphan-check") => {
            let mut bytes = [0; 4096];
            let pids = yaid::config::read_file(c"/run/yaid-orphans", &mut bytes, false)
                .unwrap_or_else(|_| syscall::exit(129));
            if pids.lines().count() != 160 {
                syscall::exit(130);
            }
            for _ in 0..100 {
                if pids.lines().all(|pid| {
                    let mut path = TextBuffer::<64>::new();
                    let _ = write!(path, "/proc/{pid}\0");
                    let path = CStr::from_bytes_with_nul(path.as_bytes()).unwrap();
                    matches!(
                        syscall::open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC),
                        Err(syscall::Errno::ENOENT)
                    )
                }) {
                    syscall::exit(0);
                }
                syscall::sleep_briefly();
            }
            syscall::exit(131);
        }
        Some(b"move-managed") => {
            // Disposable guest only: move the known managed fixture process
            // to a foreign sibling before its old group is removed/replaced.
            let pid = arg(2)
                .and_then(|a| a.to_str().ok())
                .and_then(|a| a.parse::<i32>().ok())
                .filter(|&p| p > 1)
                .unwrap_or_else(|| syscall::exit(150));
            let mut path = TextBuffer::<64>::new();
            let _ = write!(path, "/proc/{pid}/cgroup\0");
            let path = CStr::from_bytes_with_nul(path.as_bytes()).unwrap();
            let mut buf = [0u8; 4096];
            let text = yaid::config::read_file(path, &mut buf, false)
                .unwrap_or_else(|_| syscall::exit(151));
            if !text.lines().any(|l| {
                l.strip_prefix("0::/yaid/managed.service.")
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            }) {
                syscall::exit(152);
            }
            let external = c"/sys/fs/cgroup/yaid/external";
            syscall::mkdir(external, 0o755).unwrap_or_else(|_| syscall::exit(153));
            let dir = syscall::open(external, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)
                .unwrap_or_else(|_| syscall::exit(154));
            let fd = syscall::open_at(&dir, c"cgroup.procs", O_WRONLY | O_CLOEXEC | O_NOFOLLOW)
                .unwrap_or_else(|_| syscall::exit(155));
            let mut digits = TextBuffer::<32>::new();
            let _ = write!(digits, "{pid}");
            syscall::write_all(fd.raw(), digits.as_bytes()).unwrap_or_else(|_| syscall::exit(156));
            report(b"MOVED-MANAGED\n");
            syscall::exit(0);
        }
        Some(b"nested-tree") => {
            // Make a subordinate cgroup; a descendant acknowledges TERM by
            // writing a marker before exit, proving graceful traversal.
            let mut b = [0u8; 4096];
            let text = yaid::config::read_file(c"/proc/self/cgroup", &mut b, false)
                .unwrap_or_else(|_| syscall::exit(132));
            let group = text
                .lines()
                .find_map(|s| s.strip_prefix("0::/"))
                .unwrap_or_else(|| syscall::exit(133));
            let mut path = TextBuffer::<4096>::new();
            let _ = write!(path, "/sys/fs/cgroup/{group}/nested\0");
            let nested = CStr::from_bytes_with_nul(path.as_bytes()).unwrap();
            if syscall::mkdir(nested, 0o755).is_err() {
                syscall::exit(134);
            }
            match unsafe { syscall::fork_probe() } {
                Ok(0) => {
                    let dir = syscall::open(nested, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
                        .unwrap_or_else(|_| syscall::exit(135));
                    let members = syscall::open_at(&dir, c"cgroup.procs", O_WRONLY | O_CLOEXEC)
                        .unwrap_or_else(|_| syscall::exit(136));
                    if syscall::write_all(members.raw(), b"0").is_err() {
                        syscall::exit(137);
                    }
                    let mask =
                        syscall::prepare_signals(&[SIGTERM]).unwrap_or_else(|_| syscall::exit(138));
                    let signals = syscall::signal_fd(mask).unwrap_or_else(|_| syscall::exit(139));
                    if syscall::write(3, b"\n") != Ok(1) {
                        syscall::exit(140);
                    }
                    loop {
                        if syscall::read_signal(&signals) == Ok(SIGTERM as u32) {
                            if syscall::fixture_write_file(c"/run/yaid-nested-term", b"graceful\n")
                                .is_err()
                            {
                                syscall::exit(141);
                            }
                            syscall::exit(0);
                        }
                        syscall::sleep_briefly();
                    }
                }
                Ok(_) => forever(),
                Err(_) => syscall::exit(142),
            }
        }
        Some(b"never-ready") => {
            // Block TERM so the manager must exercise its KILL deadline.
            if syscall::prepare_signals(&[SIGTERM]).is_err() {
                syscall::exit(103);
            }
            forever();
        }
        Some(b"forking" | b"forking-detached") => {
            // SAFETY: single-threaded, private address space; child stays
            // in the inherited session and never returns to the parent.
            match unsafe { syscall::fork_probe() } {
                Ok(0) => {
                    if mode == Some(b"forking-detached") && syscall::fixture_setsid().is_err() {
                        syscall::exit(110);
                    }
                    forever()
                }
                Ok(pid) => {
                    let mut line = TextBuffer::<32>::new();
                    let _ = writeln!(line, "{pid}");
                    if syscall::fixture_write_file(c"/run/yaid-test.pid", line.as_bytes()).is_err()
                    {
                        syscall::exit(104);
                    }
                    syscall::exit(0);
                }
                Err(_) => syscall::exit(105),
            }
        }
        Some(b"tree") => {
            // Deliberately TERM-resistant descendant; stop must escalate its
            // cgroup after the main process exits. Never run on a host.
            match unsafe { syscall::fork_probe() } {
                Ok(0) => {
                    if syscall::prepare_signals(&[SIGTERM]).is_err() {
                        syscall::exit(111);
                    }
                    forever()
                }
                Ok(pid) => {
                    let mut b = TextBuffer::<32>::new();
                    let _ = writeln!(b, "{pid}");
                    if syscall::fixture_write_file(c"/run/yaid-tree.pid", b.as_bytes()).is_err() {
                        syscall::exit(112);
                    }
                    forever()
                }
                Err(_) => syscall::exit(113),
            }
        }
        Some(b"console") => {
            let _ = syscall::exec::<2, 2>(c"/sbin/yaesh", &[c"yaesh"], &[]);
            syscall::exit(114);
        }
        Some(b"admin-read") => {
            match yaid_common::admin::request(yaid_common::protocol::STATUS, b"managed.service") {
                Ok(true) => syscall::exit(0),
                _ => syscall::exit(115),
            }
        }
        Some(b"admin-denied") => {
            match yaid_common::admin::request(yaid_common::protocol::STOP, b"managed.service") {
                Ok(false) => syscall::exit(0),
                _ => syscall::exit(116),
            }
        }
        Some(b"bad-pid") => {
            if syscall::fixture_write_file(c"/run/yaid-bad.pid", b"1\n").is_err() {
                syscall::exit(106);
            }
            syscall::exit(0);
        }
        Some(b"credentials") => {
            let mut groups = [0; 8];
            let ids = syscall::fixture_ids(&mut groups);
            let valid = ids == Ok((65534, 65534, 1))
                && groups[0] == 123
                && arg(2).is_some_and(|s| s.to_bytes() == b"two words")
                && get_env(b"TEST_VALUE=").is_some_and(|s| s.to_bytes() == b"literal $HOME")
                && get_env(b"NOTIFY_SOCKET=").is_none()
                && syscall::fixture_no_inherited_fds();
            if valid {
                report(b"fixture: credentials, arguments, environment and FDs OK\n");
                syscall::exit(0);
            }
            syscall::exit(107);
        }
        _ => syscall::exit(108),
    }
}
#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    syscall::exit(109)
}
