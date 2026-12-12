//! Explicitly opt-in QEMU test instrumentation, never normal service spawning.
//! The grandchild must be adopted by PID 1 before it signals and exits.
use crate::logging::Logger;
use yaid_common::{abi::SIGUSR1, syscall};

pub fn launch(log: &Logger) {
    log.info(format_args!("boot probe enabled"));
    // SAFETY: yaid is single-threaded; each child exits without resuming the loop.
    match unsafe { syscall::fork_probe() } {
        Ok(0) => child(),
        Ok(pid) => log.info(format_args!("probe parent created: {pid}")),
        Err(error) => log.error(format_args!("probe clone3 failed: {error}")),
    }
}
fn child() -> ! {
    // SAFETY: single-threaded private copy, neither branch returns to daemon code.
    match unsafe { syscall::fork_probe() } {
        Ok(0) => {
            for _ in 0..50 {
                if syscall::getppid() == 1 {
                    // The child has been adopted by PID 1. This is intentionally
                    // a test-only signal to a known namespace init, not pidfd supervision.
                    if syscall::signal_pid(1, SIGUSR1).is_ok() {
                        syscall::exit(42);
                    }
                    syscall::exit(44);
                }
                syscall::sleep_briefly();
            }
            syscall::exit(45);
        }
        Ok(_) => syscall::exit(41),
        Err(_) => syscall::exit(43),
    }
}
