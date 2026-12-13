//! Trusted-console recovery shell. No expansion, pipelines, scripts or heap.
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]
use core::{ffi::CStr, fmt::Write, panic::PanicInfo};
use yaid_common::{
    fixed::TextBuffer,
    runtime,
    syscall::{self, Errno, Result},
};
mod commands;
mod input;
use commands::{Outcome, command, safe_print};
use input::{read_line, tokenize};
yaid_common::freestanding_memory!();
yaid_common::linux_entry_args!(main);
const LINE: usize = 4096;
const ARGS: usize = 32;
const HELP: &[u8] = b"Files:     ls cd pwd cat write cp mv rm mkdir rmdir chmod chown\nSystem:    mount umount remount-ro remount-rw sync ps kill exec\nServices:  list status start stop restart reload logs\nPower:     reboot poweroff halt\nShell:     help exit\n";
fn say(bytes: &[u8]) {
    let _ = syscall::write_all(1, bytes);
}
fn report(e: Errno) {
    let mut b = TextBuffer::<160>::new();
    let description = match e {
        Errno::EPERM => "Operation not permitted",
        Errno::ENOENT => "No such file or directory",
        Errno::ESRCH => "No such process",
        Errno::EACCES => "Permission denied",
        Errno::EBUSY => "Resource busy",
        Errno::EEXIST => "File exists",
        Errno::ENODEV => "Device or filesystem unavailable",
        Errno::ENOTDIR => "Not a directory",
        Errno::EISDIR => "Is a directory",
        Errno::EINVAL => "Invalid argument",
        Errno::ENOSPC => "No space left",
        Errno::EROFS => "Read-only filesystem",
        _ => "Operation failed",
    };
    let _ = writeln!(b, "yaesh: {description} ({e})");
    let _ = syscall::write_all(2, b.as_bytes());
}
fn text<'a>(args: &[&'a CStr], i: usize) -> Result<&'a str> {
    args.get(i)
        .ok_or(Errno::EINVAL)?
        .to_str()
        .map_err(|_| Errno::EINVAL)
}
fn number(args: &[&CStr], i: usize) -> Result<u32> {
    text(args, i)?.parse().map_err(|_| Errno::EINVAL)
}
fn exact(args: &[&CStr], n: usize) -> Result<()> {
    if args.len() == n {
        Ok(())
    } else {
        Err(Errno::EINVAL)
    }
}
extern "C" fn main(stack: *const usize) -> ! {
    let Some(argv) = (unsafe { runtime::arguments(stack) }) else {
        syscall::exit(2)
    };
    let mode = unsafe { runtime::argument(argv, 1) }.map(|s| s.to_bytes());
    if argv.len() > 2
        || !matches!(
            mode,
            None | Some(b"--fatal" | b"--panic" | b"--help" | b"--version")
        )
    {
        say(b"Usage: yaesh [--help|--version]\n");
        syscall::exit(2);
    }
    if mode == Some(b"--help") {
        say(HELP);
        syscall::exit(0);
    }
    if mode == Some(b"--version") {
        say(concat!("yaesh ", env!("CARGO_PKG_VERSION"), "\n").as_bytes());
        syscall::exit(0);
    }
    say(concat!(
        "\nYet Another Emergency Shell\nVersion ",
        env!("CARGO_PKG_VERSION"),
        " ("
    )
    .as_bytes());
    say(yaid_common::ARCH_NAME.as_bytes());
    say(b")\n\n");
    if matches!(mode, Some(b"--fatal" | b"--panic")) {
        if syscall::terminal_width(1).is_some() {
            say(b"\x1b[31mHow Did We Get Here?\x1b[0m\n\n");
        } else {
            say(b"How Did We Get Here?\n\n");
        }
    }
    say(b"Type 'help' for available commands.\n");
    let mut last_status = 0;
    loop {
        say(b"yaesh:");
        let mut cwd = [0; LINE];
        if let Ok(n) = syscall::cwd(&mut cwd) {
            safe_print(&cwd[..n.saturating_sub(1)]);
        } else {
            say(b"?");
        }
        say(b"# ");
        let mut line = [0; LINE];
        let n = match read_line(&mut line) {
            Ok(Some(n)) => n,
            Ok(None) => syscall::exit(last_status),
            Err(e) => {
                report(e);
                if e != Errno::E2BIG {
                    syscall::exit(1);
                }
                last_status = 2;
                continue;
            }
        };
        let mut storage = [0; LINE + 1];
        let mut ranges = [(0, 0); ARGS];
        let argc = match tokenize(&line[..n], &mut storage, &mut ranges) {
            Ok(n) => n,
            Err(e) => {
                report(e);
                last_status = 2;
                continue;
            }
        };
        let mut args = [c""; ARGS];
        let mut valid = true;
        for i in 0..argc {
            match CStr::from_bytes_with_nul(&storage[ranges[i].0..ranges[i].1]) {
                Ok(s) => args[i] = s,
                Err(_) => {
                    valid = false;
                    break;
                }
            }
        }
        if !valid {
            report(Errno::EINVAL);
            last_status = 2;
            continue;
        }
        if argc == 0 {
            continue;
        }
        match command(&args[..argc], mode == Some(b"--panic")) {
            Ok(Outcome::Continue(code)) => last_status = code,
            Ok(Outcome::Exit) => syscall::exit(last_status),
            Err(e) => {
                report(e);
                last_status = 1;
            }
        }
    }
}
#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    let _ = syscall::write(2, b"yaesh: internal error\n");
    syscall::exit(101);
}
