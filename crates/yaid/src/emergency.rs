//! Normal recovery uses the ordinary manager and IPC. Panic recovery does
//! not touch either; it can only reap and, if explicitly trusted, run yaesh.
use crate::logging::Logger;
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "emergency-shell")]
use yaid_common::syscall::Credentials;
use yaid_common::{
    abi::*,
    syscall::{self, Fd, Result},
};
static TRUSTED_CONSOLE: AtomicBool = AtomicBool::new(false);
static CONSOLE_IN_USE: AtomicBool = AtomicBool::new(false);
pub(crate) fn set_console_in_use(in_use: bool) {
    CONSOLE_IN_USE.store(in_use, Ordering::Relaxed);
}
static SHELL_LAUNCHED: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "emergency-shell")]
pub fn configure() {
    let mut buf = [0; 4096];
    if let Ok(fd) = syscall::open(c"/proc/cmdline", O_RDONLY | O_CLOEXEC) {
        if let Ok(n) = syscall::read(&fd, &mut buf) {
            if n < buf.len()
                && buf[..n]
                    .split(|b| b.is_ascii_whitespace())
                    .any(|x| x == b"yaid.emergency_shell=1")
            {
                TRUSTED_CONSOLE.store(true, Ordering::Relaxed);
            }
        }
    }
}
#[cfg(feature = "emergency-shell")]
fn launch(panic: bool) -> Result<(i32, Fd)> {
    let option = if panic { c"--panic" } else { c"--fatal" };
    // SAFETY: single-threaded; the child always execs or exits. It uses no
    // scheduler state, even in the panic path. Standard fds must be a trusted console.
    unsafe {
        syscall::spawn(|| {
            if syscall::install_console().is_ok()
                && syscall::child_setup(
                    c"/",
                    Credentials {
                        uid: 0,
                        gid: 0,
                        groups: &[],
                        umask: 0o077,
                    },
                    &crate::event::SIGNALS,
                    false,
                    false,
                )
                .is_ok()
            {
                for path in [c"/usr/bin/yaesh", c"/sbin/yaesh"] {
                    let _ = syscall::exec::<4, 2>(
                        path,
                        &[c"yaesh", option],
                        &[c"PATH=/sbin:/bin:/usr/sbin:/usr/bin"],
                    );
                }
            }
            let _ = syscall::write(2, b"yaid: could not execute yaesh\n");
            syscall::exit(127);
        })
    }
}
#[cfg(not(feature = "emergency-shell"))]
pub fn configure() {}
#[cfg(not(feature = "emergency-shell"))]
fn launch(_: bool) -> Result<(i32, Fd)> {
    Err(syscall::Errno::EOPNOTSUPP)
}
pub(crate) struct Recovery {
    shell: Option<(i32, Fd)>,
    attempted: bool,
    console_warned: bool,
}
impl Recovery {
    pub fn new() -> Self {
        Self {
            shell: None,
            attempted: false,
            console_warned: false,
        }
    }
    pub fn update(&mut self, emergency: bool, console_in_use: bool, log: &Logger) {
        if !emergency {
            if self.attempted {
                self.stop();
            }
            self.attempted = false;
            self.console_warned = false;
            return;
        }
        if self.attempted || self.shell.is_some() {
            return;
        }
        if console_in_use && TRUSTED_CONSOLE.load(Ordering::Relaxed) {
            if !self.console_warned {
                log.warn(format_args!(
                    "Recovery console already in use; stop its service before launching yaesh"
                ));
                self.console_warned = true;
            }
            return;
        }
        self.attempted = true;
        if !TRUSTED_CONSOLE.load(Ordering::Relaxed) {
            log.warn(format_args!(
                "Emergency console shell disabled; use yaau or a trusted recovery boot"
            ));
            return;
        }
        if SHELL_LAUNCHED.swap(true, Ordering::Relaxed) {
            return;
        }
        match launch(false) {
            Ok(s) => {
                self.shell = Some(s);
                log.info(format_args!("Launched recovery child (yaesh)"));
            }
            Err(e) => {
                SHELL_LAUNCHED.store(false, Ordering::Relaxed);
                log.error(format_args!("Cannot start yaesh: {e}"));
            }
        }
    }
    pub fn child_exit(&mut self, pid: i32, status: i32, log: &Logger) {
        if self.shell.as_ref().is_some_and(|(p, _)| *p == pid) {
            self.shell = None;
            SHELL_LAUNCHED.store(false, Ordering::Relaxed);
            if status == 127 {
                log.error(format_args!("yaesh could not start"));
            }
        }
    }
    pub fn running(&self) -> bool {
        self.shell.is_some()
    }
    pub fn stop(&self) {
        if let Some((_, fd)) = &self.shell {
            let _ = syscall::pidfd_signal(fd, SIGTERM);
        }
    }
}
pub fn enter(message: &[u8]) -> ! {
    last_resort(message)
}
pub fn panic_enter(message: &[u8]) -> ! {
    last_resort(message)
}
fn last_resort(message: &[u8]) -> ! {
    let _ = syscall::write(2, message);
    // No normal descriptor owners will be accessed or dropped again. Reclaim
    // their fd numbers before rebuilding the emergency signal intake, even if
    // the original failure was EMFILE. The standard console remains intact.
    // SAFETY: this function never returns to the abandoned manager or owners.
    let _ = unsafe { syscall::close_worker_descriptors() };
    let signals = syscall::prepare_signals(&crate::event::SIGNALS)
        .and_then(syscall::signal_fd)
        .ok();
    if TRUSTED_CONSOLE.load(Ordering::Relaxed)
        && !CONSOLE_IN_USE.load(Ordering::Relaxed)
        && !SHELL_LAUNCHED.swap(true, Ordering::Relaxed)
    {
        let _ = launch(true);
    }
    loop {
        if let Some(fd) = &signals {
            for _ in 0..crate::limits::SIGNAL_BUDGET {
                let Ok(sig) = syscall::read_signal(fd) else {
                    break;
                };
                let action = match sig as i32 {
                    SIGTERM | SIGINT => syscall::Power::Reboot,
                    SIGUSR1 => syscall::Power::Halt,
                    SIGUSR2 | SIGPWR => syscall::Power::Poweroff,
                    _ => continue,
                };
                let _ = syscall::write(2, b"yaid: emergency power operation (best effort)\n");
                emergency_power(action);
            }
        }
        for _ in 0..32 {
            match syscall::reap_one() {
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        syscall::sleep_briefly();
    }
}

// No trusted scheduler survives a panic. Bound the wait even if storage stalls.
// This is best-effort power handling, not the normal ordered shutdown path.
fn emergency_power(action: syscall::Power) {
    let _ = syscall::shutdown_broadcast(SIGTERM);
    for _ in 0..15 {
        for _ in 0..32 {
            if !matches!(syscall::reap_one(), Ok(Some(_))) {
                break;
            }
        }
        syscall::sleep_briefly();
    }
    let _ = syscall::shutdown_broadcast(SIGKILL);
    // SAFETY: single thread; the child uses only raw sync and exits.
    let worker = unsafe {
        syscall::spawn(|| {
            let _ = syscall::close_worker_descriptors();
            syscall::sync();
            syscall::exit(0);
        })
    };
    if let Ok((pid, fd)) = worker {
        for _ in 0..100 {
            match syscall::reap_pid(pid) {
                Ok(Some(_)) => break,
                Ok(None) => syscall::sleep_briefly(),
                Err(_) => break,
            }
        }
        let _ = syscall::pidfd_signal(&fd, SIGKILL);
    }
    if syscall::power(action).is_err() {
        let _ = syscall::write(2, b"yaid: emergency power operation failed\n");
    }
}
