//! Level-triggered, single-owner event loop with typed service registrations.
use crate::{
    control, emergency, limits,
    logging::Logger,
    service::Manager,
    shutdown::{Request, Shutdown},
};
use yaid_common::{
    abi::*,
    syscall::{self, Errno, Fd, Power, Result},
};

const SIGNAL_TOKEN: u64 = 1;
const TIMER_TOKEN: u64 = 2;
pub const SIGNALS: [i32; 9] = [
    SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2, SIGPWR, SIGPIPE,
];
pub fn prepare() -> Result<u64> {
    let mask = syscall::prepare_signals(&SIGNALS)?;
    syscall::disable_immediate_cad()?;
    Ok(mask)
}

pub struct EventLoop {
    epoll: Fd,
    signals: Fd,
    timer: Fd,
    reap_pending: bool,
    armed: Option<u64>,
}
impl EventLoop {
    pub fn new(mask: u64) -> Result<Self> {
        let epoll = syscall::epoll_create()?;
        let signals = syscall::signal_fd(mask)?;
        let timer = syscall::timer_fd()?;
        syscall::epoll_add(&epoll, &signals, SIGNAL_TOKEN)?;
        syscall::epoll_add(&epoll, &timer, TIMER_TOKEN)?;
        Ok(Self {
            epoll,
            signals,
            timer,
            reap_pending: true,
            armed: None,
        })
    }
    pub fn run(mut self, log: &Logger, mut manager: Manager<'_>) -> Result<()> {
        let mut events = [EpollEvent::EMPTY; limits::EVENT_BATCH];
        log.info(format_args!("Initialized event loop"));
        #[cfg(feature = "boot-probe")]
        crate::probe::launch(log);
        let mut control = match control::Control::new(&self.epoll) {
            Ok(c) => {
                log.info(format_args!("Initialized administration socket"));
                Some(c)
            }
            Err(e) => {
                log.warn(format_args!("Administration socket unavailable: {e}"));
                None
            }
        };
        let mut power = None;
        let mut reload_requested = false;
        let mut control_retry = syscall::monotonic_ms()?.saturating_add(5000);
        let mut shutdown: Option<Shutdown> = None;
        let mut shell = emergency::Recovery::new();
        loop {
            // Reap before scheduling/accepting exec EOF. WNOWAIT pins the
            // launcher PID during forking-service handoff. No other code reaps.
            emergency::set_console_in_use(manager.console_in_use());
            if self.reap_pending {
                self.reap_pending =
                    self.reap_batch(&mut manager, &mut shutdown, &mut shell, log)?;
            }
            let now = syscall::monotonic_ms()?;
            // A power signal from the preceding event batch takes precedence
            // over queued ordinary starts and reloads.
            if shutdown.is_none()
                && let Some(action) = power.take()
            {
                shell.stop();
                shutdown = Some(Shutdown::begin(action, now, &mut manager, log));
            }
            if let Some(s) = &shutdown {
                s.freeze_if_due(now, &mut manager);
            }
            let mut deadline = manager.tick(now, &self.epoll, log, shell.running());
            emergency::set_console_in_use(manager.console_in_use());
            let mut merge = |next: Option<u64>| {
                if let Some(t) = next {
                    deadline = Some(deadline.map_or(t, |d| d.min(t)));
                }
            };
            if control.is_none() && shutdown.is_none() {
                if now >= control_retry {
                    control_retry = now.saturating_add(5000);
                    if let Ok(c) = control::Control::new(&self.epoll) {
                        control = Some(c);
                        log.info(format_args!("Restored administration socket"));
                    }
                }
                if control.is_none() {
                    merge(Some(control_retry));
                }
            }
            if let Some(c) = &mut control {
                merge(c.tick(now, &self.epoll, &mut manager, log, &mut power));
            }
            if shutdown.is_none()
                && let Some(action) = power.take()
            {
                shell.stop();
                shutdown = Some(Shutdown::begin(action, now, &mut manager, log));
            }
            // Resolve all power requests before initiating a signal-driven reload.
            if take_reload(&mut reload_requested, shutdown.is_some())
                && let Err(e) = manager.reload(log)
            {
                log.warn(format_args!("Reload: {e}"));
            }
            if let Some(s) = &mut shutdown {
                if let Some(c) = &mut control {
                    c.begin_close(now, &self.epoll);
                }
                // Do not broadcast TERM to the requesting client before its
                // reply has had a bounded chance to leave the socket.
                if control.as_ref().is_some_and(|c| c.has_pending(now)) {
                    merge(control.as_ref().and_then(|c| c.close_deadline()));
                } else {
                    if let Some(c) = control.take() {
                        c.close(&self.epoll);
                    }
                    merge(s.tick(now, &self.epoll, &mut manager, log)?);
                }
            } else {
                if manager.emergency() {
                    log.quiet_console(false);
                }
                shell.update(manager.emergency(), manager.console_in_use(), log);
            }
            // Requests may queue jobs or modify config after manager.tick.
            let immediate =
                self.reap_pending || manager.work_pending() || deadline.is_some_and(|t| t <= now);
            let target = deadline.filter(|t| *t > now);
            if self.armed != target {
                syscall::arm_timer_absolute(&self.timer, target.unwrap_or(0))?;
                self.armed = target;
            }
            let count =
                match syscall::epoll_wait(&self.epoll, &mut events, if immediate { 0 } else { -1 })
                {
                    Ok(n) => n,
                    Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                };
            for event in events.iter().take(count).copied() {
                match event.data() {
                    control::TOKEN => {
                        if let Some(c) = &mut control {
                            c.mark_ready();
                        }
                    }

                    SIGNAL_TOKEN | TIMER_TOKEN => {
                        if event.events() & (EPOLLERR | EPOLLHUP) != 0 {
                            return Err(Errno::EIO);
                        }
                        if event.events() & EPOLLIN == 0 {
                            continue;
                        }
                        if event.data() == SIGNAL_TOKEN {
                            self.handle_signals(
                                log,
                                &mut reload_requested,
                                &mut power,
                                shutdown.is_some(),
                            )?;
                        } else {
                            self.armed = None;
                            match syscall::read_timer(&self.timer) {
                                Ok(_) | Err(Errno::EAGAIN | Errno::EINTR) => {}
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    token => {
                        if manager.on_event(token, event.events(), &self.epoll) {
                            self.reap_pending = true;
                        }
                    }
                }
            }
        }
    }
    fn handle_signals(
        &mut self,
        log: &Logger,
        reload_requested: &mut bool,
        power: &mut Option<Request>,
        shutting_down: bool,
    ) -> Result<()> {
        let mut remaining = limits::SIGNAL_BUDGET;
        let mut signals = [0u32; 16];
        while remaining > 0 {
            let capacity = remaining.min(signals.len());
            let count = match syscall::read_signals(&self.signals, &mut signals[..capacity]) {
                Ok(n) => n,
                Err(Errno::EAGAIN) => break,
                Err(Errno::EINTR) => {
                    remaining -= 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            remaining -= count;
            for &signal in &signals[..count] {
                let signal = signal as i32;
                match signal {
                    SIGCHLD => self.reap_pending = true,
                    SIGPIPE => {}
                    SIGQUIT => log.debug(format_args!("Received SIGQUIT")),
                    SIGHUP if !shutting_down => *reload_requested = true,
                    SIGINT | SIGTERM | SIGUSR1 | SIGUSR2 | SIGPWR
                        if !shutting_down && power.is_none() =>
                    {
                        *power = Some(Request {
                            action: match signal {
                                SIGINT | SIGTERM => Power::Reboot,
                                SIGUSR1 => Power::Halt,
                                _ => Power::Poweroff,
                            },
                            force: false,
                        });
                    }
                    SIGHUP | SIGINT | SIGTERM | SIGUSR1 | SIGUSR2 | SIGPWR => {}
                    _ => log.warn(format_args!("Unexpected signal {signal}")),
                }
            }
        }
        Ok(())
    }
    fn reap_batch(
        &self,
        manager: &mut Manager<'_>,
        shutdown: &mut Option<Shutdown>,
        shell: &mut emergency::Recovery,
        log: &Logger,
    ) -> Result<bool> {
        for _ in 0..limits::REAP_BUDGET {
            let child = match syscall::peek_child() {
                Ok(Some(c)) => c,
                Ok(None) => return Ok(false),
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            };
            if let Some(s) = shutdown {
                s.child_exit(
                    child.pid,
                    child.code == CLD_EXITED && child.status == 0,
                    log,
                );
            }
            shell.child_exit(child.pid, child.status, log);
            manager.child_exit(child, syscall::monotonic_ms()?, &self.epoll, log);
            // Retry EINTR without notifying the manager twice for this exit.
            loop {
                match syscall::reap_pid(child.pid) {
                    Ok(Some(_)) => break,
                    Err(Errno::EINTR) => continue,
                    Ok(None) => return Err(Errno::EIO),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(true)
    }
}

// Always consume the intent, including when a shutdown supersedes it.
fn take_reload(requested: &mut bool, shutting_down: bool) -> bool {
    core::mem::take(requested) && !shutting_down
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_discards_pending_reload() {
        let mut requested = true;
        assert!(!take_reload(&mut requested, true));
        assert!(!requested);
        assert!(!take_reload(&mut requested, false));
        requested = true;
        assert!(take_reload(&mut requested, false));
        assert!(!requested);
    }
}
