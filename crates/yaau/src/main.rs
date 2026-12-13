#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]
use core::{ffi::CStr, fmt::Write, panic::PanicInfo};
use yaid_common::{admin, fixed::TextBuffer, protocol as p, runtime, syscall};
yaid_common::freestanding_memory!();
yaid_common::linux_entry_args!(main);
const HELP: &[u8] = concat!("Yet Another Administration Utility\nVersion ", env!("CARGO_PKG_VERSION"), "\n\nUsage: yaau COMMAND [ARGUMENTS]\n\nServices:        list [--json], status SERVICE [--json]\n                 start SERVICE [--wait MS], stop SERVICE [--wait MS]\n                 restart SERVICE\nAdministration:  reload, logs, check [--directory PATH]\nPower:           reboot, poweroff, halt [--force]\n\nRead-only: list, status, logs. Mutations require root.\nRequests are accepted asynchronously; check status or logs for completion.\nExit status: 0 success, 1 failure, 2 usage error.\n").as_bytes();
static CHECK_CONFIG: yaid_common::storage::StaticStorage<yaid::config::Config> =
    yaid_common::storage::StaticStorage::new(yaid::config::Config::new());
fn check(directory: &CStr) -> bool {
    let log = yaid::logging::Logger::validation();
    // One CLI invocation, exclusive storage, no large stack temporary.
    let Some(config) = CHECK_CONFIG.try_claim() else {
        return false;
    };
    let result = syscall::memory_file().and_then(|fd| {
        yaid::config::snapshot_from(&fd, directory)?;
        yaid::config::load_snapshot(config, &log, &fd)
    });
    if let Err(e) = result {
        log.error(format_args!("Configuration rejected: {e}"));
        return false;
    }
    let valid = yaid::config::validate(config, &log).is_some();
    let _ = syscall::write_all(
        1,
        if valid {
            b"Configuration valid.\n"
        } else {
            b"Configuration rejected.\n"
        },
    );
    valid
}
extern "C" fn main(stack: *const usize) -> ! {
    let Some(args) = (unsafe { runtime::arguments(stack) }) else {
        syscall::exit(2)
    };
    let cmd = unsafe { runtime::argument(args, 1) }.map(|v| v.to_bytes());
    if matches!(cmd, None | Some(b"--help" | b"help")) {
        let _ = syscall::write_all(1, HELP);
        syscall::exit(if cmd.is_none() { 2 } else { 0 });
    }
    if cmd == Some(b"--version") && args.len() == 2 {
        let _ = syscall::write_all(
            1,
            concat!("yaau ", env!("CARGO_PKG_VERSION"), "\n").as_bytes(),
        );
        syscall::exit(0);
    }
    if cmd == Some(b"check") {
        let directory = match args.len() {
            2 => c"/etc/yaid",
            4 if unsafe { runtime::argument(args, 2) }.map(CStr::to_bytes)
                == Some(b"--directory") =>
            {
                let Some(path) = (unsafe { runtime::argument(args, 3) }) else {
                    syscall::exit(2)
                };
                if path.to_bytes().is_empty() {
                    syscall::exit(2);
                }
                path
            }
            _ => {
                let _ = syscall::write_all(2, HELP);
                syscall::exit(2);
            }
        };
        syscall::exit(if check(directory) { 0 } else { 1 });
    }
    let Some((mut op, named)) = cmd.and_then(admin::operation) else {
        let _ = syscall::write_all(2, HELP);
        syscall::exit(2)
    };
    let force = matches!(op, p::REBOOT | p::POWEROFF | p::HALT)
        && args.len() == 3
        && unsafe { runtime::argument(args, 2) }.is_some_and(|v| v.to_bytes() == b"--force");
    let mut wait = None;
    if op == p::LIST
        && args.len() == 3
        && unsafe { runtime::argument(args, 2) }.map(CStr::to_bytes) == Some(b"--json")
    {
        op = p::LIST_JSON;
    } else if op == p::STATUS
        && args.len() == 4
        && unsafe { runtime::argument(args, 3) }.map(CStr::to_bytes) == Some(b"--json")
    {
        op = p::STATUS_JSON;
    } else if matches!(op, p::START | p::STOP)
        && args.len() == 5
        && unsafe { runtime::argument(args, 3) }.map(CStr::to_bytes) == Some(b"--wait")
    {
        wait = unsafe { runtime::argument(args, 4) }
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|ms| (1..=300_000).contains(ms));
        if wait.is_none() {
            let _ = syscall::write_all(2, b"wait timeout must be 1..300000 ms\n");
            syscall::exit(2);
        }
    } else if args.len() != if named || force { 3 } else { 2 } {
        let _ = syscall::write_all(2, HELP);
        syscall::exit(2);
    }
    let name = if force {
        b"force"
    } else {
        unsafe { runtime::argument(args, 2) }.map_or(&[][..], |v| v.to_bytes())
    };
    let result = if let Some(ms) = wait {
        admin::request_wait(op, name, ms)
    } else {
        admin::request(op, name)
    };
    match result {
        Ok(success) => syscall::exit(if success { 0 } else { 1 }),
        Err(e) => {
            let mut b = TextBuffer::<160>::new();
            let _ = writeln!(b, "yaau: {e}");
            if !p::read_only(op) {
                let _ =
                    b.write_str("Operation outcome may be unknown; check state before retrying.\n");
            }
            let _ = syscall::write_all(2, b.as_bytes());
            syscall::exit(1);
        }
    }
}
#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    let _ = syscall::write(2, b"yaau: internal error\n");
    syscall::exit(101);
}
