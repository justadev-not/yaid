//! Service launch, readiness, process exit and restart policy.
use super::*;

impl Manager<'_> {
    pub(super) fn restart(&mut self, id: usize, failed: bool, now: u64, epoll: &Fd, log: &Logger) {
        let s = &self.config.services[id];
        let slot = &mut self.slots[id];
        slot.drop_process(epoll);
        slot.attempt_failed = failed;
        slot.completion = Completion::None;
        slot.dirty = false;
        slot.diagnostic_ready = false;
        slot.readiness_received = false;
        slot.exec_confirmed = false;
        slot.forking_launcher = false;
        slot.stop_phase = StopPhase::None;
        slot.announced = false;
        #[cfg(feature = "cgroups")]
        if let Some(group) = &slot.group {
            match group.retire() {
                Ok(true) => {
                    slot.group = None;
                    process::close_registered(epoll, &mut slot.group_event);
                }
                result => {
                    if let Err(e) = result {
                        log.warn(format_args!(
                            "{}: cgroup retirement: {e}",
                            self.config.name(id)
                        ));
                    }
                    slot.cleanup_after = 0;
                    if let Err(e) = group.kill() {
                        log.error(format_args!(
                            "{}: cgroup cleanup: {e}",
                            self.config.name(id)
                        ));
                    }
                }
            }
        }
        let manual = core::mem::take(&mut slot.manual_restart);
        if manual && !self.shutdown {
            slot.start_count = 0;
        }
        let retry = !self.shutdown
            && slot.desired
            && (manual
                || s.restart == Restart::Always
                || (failed && s.restart == Restart::Failure));
        if retry {
            // Sliding window of actual launch attempts, not merely consecutive
            // failures. Initial start counts against the configured limit.
            let mut keep = 0;
            for i in 0..slot.start_count {
                let t = slot.starts[i];
                if now.saturating_sub(t) < s.interval {
                    slot.starts[keep] = t;
                    keep += 1;
                }
            }
            slot.start_count = keep;
            if keep >= s.limit {
                slot.state = State::Failed;
                slot.reason = Reason::RestartLimit;
                slot.deadline = 0;
                log.error(format_args!(
                    "{}: restart rate limit reached",
                    self.config.name(id)
                ));
                return;
            }
            slot.state = State::Backoff;
            slot.deadline = now.saturating_add(s.delay);
            if manual || !failed {
                log.info(format_args!(
                    "{}: restarting in {}ms",
                    self.config.name(id),
                    s.delay
                ));
            } else {
                log.warn(format_args!(
                    "{}: restarting in {}ms",
                    self.config.name(id),
                    s.delay
                ));
            }
        } else {
            slot.desired = false;
            slot.state = if failed {
                State::Failed
            } else {
                State::Inactive
            };
            slot.deadline = 0;
        }
    }
    pub(super) fn fail(&mut self, id: usize, now: u64, epoll: &Fd, log: &Logger) {
        self.record_boot_outcome(id, Outcome::Failure);
        let s = &self.config.services[id];
        let slot = &mut self.slots[id];
        slot.attempt_failed = true;
        slot.completion = Completion::None;
        if let Some(p) = &slot.process {
            // Startup failure: terminate the known process and wait for its
            // reap before recycling the slot or launching another instance.
            if let Err(e) = syscall::pidfd_signal(&p.pidfd, self.config.services[id].stop_signal) {
                if e != Errno::ESRCH {
                    log.error(format_args!("{}: stop signal: {e}", self.config.name(id)));
                }
            }
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.terminate(
                    slot.process.as_ref().map(|p| p.pid),
                    self.config.services[id].stop_signal,
                ) {
                    log.warn(format_args!(
                        "{}: cgroup stop signal: {e}",
                        self.config.name(id)
                    ));
                }
            }
            slot.state = State::Stopping;
            slot.deadline = now.saturating_add(s.stop_timeout);
            slot.stop_phase = StopPhase::Terminating;
            if let Some(p) = &mut slot.process {
                process::close_registered(epoll, &mut p.exec);
                process::close_registered(epoll, &mut p.notify);
            }
        } else {
            self.restart(id, true, now, epoll, log);
        }
    }
    pub(super) fn start(&mut self, id: usize, now: u64, epoll: &Fd, log: &Logger) {
        let s = &self.config.services[id];
        if s.kind == Kind::Target {
            self.active(id, log);
            return;
        }
        let slot = &mut self.slots[id];
        if slot.start_count >= limits::RESTART_HISTORY {
            slot.state = State::Failed;
            self.record_boot_outcome(id, Outcome::Failure);
            return;
        }
        slot.began = now;
        slot.attempt_failed = false;
        slot.reason = Reason::None;
        slot.starts[slot.start_count] = now;
        slot.start_count += 1;
        self.serial = self.serial.wrapping_add(1);
        slot.generation = self.serial;
        slot.dirty = true;
        #[cfg(feature = "cgroups")]
        if self.cgroups && s.cgroup {
            match crate::cgroup::Group::create(self.config.name(id), self.serial) {
                Ok(g) => {
                    slot.group = Some(g);
                    slot.cleanup_after = 0;
                    slot.cleanup_error = false;
                    slot.watch_failed = false;
                }
                Err(e) => {
                    slot.reason = Reason::CgroupCreation;
                    log.error(format_args!(
                        "{}: cgroup creation: {e}",
                        self.config.name(id)
                    ));
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        #[cfg(feature = "cgroups")]
        let group = slot.group.as_ref().map(|g| &g.dir);
        #[cfg(not(feature = "cgroups"))]
        let group = None;
        // The summary has already been printed for deferred interactive jobs.
        // Quiet manager output before the child can write its first prompt.
        if s.after_boot {
            log.quiet_console(true);
        }
        match process::launch(self.config, s, group) {
            Ok(p) => {
                let registration = Self::register(epoll, &p, slot);
                slot.process = Some(p);
                slot.state = State::Starting;
                slot.deadline = now.saturating_add(s.start_timeout);
                slot.forking_launcher = s.kind == Kind::Forking;
                if let Err(e) = registration {
                    log.error(format_args!(
                        "{}: epoll registration: {e}",
                        self.config.name(id)
                    ));
                    slot.reason = Reason::Registration;
                    self.fail(id, now, epoll, log);
                }
            }
            Err(e) => {
                self.slots[id].reason = Reason::Spawn;
                if s.after_boot && !self.console_in_use() {
                    log.quiet_console(false);
                }
                log.error(format_args!("{}: spawn: {e}", self.config.name(id)));
                self.fail(id, now, epoll, log);
            }
        }
    }
    /// Drain pipe and notify events before interpreting exits. An EOF alone
    /// cannot prove successful exec if the child died before exec; handle that
    /// conservatively in the child-exit path.
    pub(super) fn check_start(
        &mut self,
        id: usize,
        now: u64,
        epoll: &Fd,
        log: &Logger,
        exiting: bool,
    ) {
        if self.slots[id].state != State::Starting {
            return;
        }
        let slot = &mut self.slots[id];
        let Some(p) = &mut slot.process else { return };
        if !slot.exec_confirmed {
            match process::execution(p, epoll) {
                Ok(Exec::Complete) => slot.exec_confirmed = true,
                Ok(Exec::Pending) => {}
                Ok(Exec::Failed(stage, error)) => {
                    log.error(format_args!(
                        "{}: {}: {error}",
                        self.config.name(id),
                        if stage == 1 { "child setup" } else { "execve" }
                    ));
                    slot.reason = Reason::Exec;
                    self.fail(id, now, epoll, log);
                    return;
                }
                Err(error) => {
                    log.error(format_args!("{}: exec pipe: {error}", self.config.name(id)));
                    slot.reason = Reason::ExecReport;
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        if self.config.services[id].kind == Kind::Notify && !slot.readiness_received {
            match process::notification(p) {
                Ok(ready) => slot.readiness_received = ready,
                Err(e) => {
                    if p.pipe_ready && e == syscall::Errno::EPIPE {
                        slot.reason = Reason::ReadinessEof;
                        log.error(format_args!(
                            "{}: readiness pipe closed before newline",
                            self.config.name(id)
                        ));
                    } else {
                        slot.reason = Reason::ReadinessChannel;
                        log.error(format_args!(
                            "{}: readiness channel: {e}",
                            self.config.name(id)
                        ));
                    }
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
            if slot.readiness_received {
                process::close_registered(epoll, &mut p.notify);
            }
        }
        // An EOF from a killed pre-exec child is not a successful launch.
        // If its pidfd is already readable, let the authoritative reaper decide.
        if !exiting
            && slot.exec_confirmed
            && (self.config.services[id].kind == Kind::Simple
                || (self.config.services[id].kind == Kind::Notify && slot.readiness_received))
        {
            match syscall::wait_readable(&p.pidfd, 0) {
                Ok(false) => {}
                Ok(true) => return,
                Err(syscall::Errno::EINTR) => {
                    slot.dirty = true;
                    return;
                }
                Err(e) => {
                    slot.reason = Reason::PidfdReadiness;
                    log.error(format_args!("{}: pidfd: {e}", self.config.name(id)));
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        if !exiting
            && slot.exec_confirmed
            && (self.config.services[id].kind == Kind::Simple
                || (self.config.services[id].kind == Kind::Notify && slot.readiness_received))
        {
            self.active(id, log);
        }
    }
    pub(super) fn drain_diagnostic(&mut self, id: usize, epoll: &Fd, log: &Logger) {
        let Some(p) = &mut self.slots[id].process else {
            return;
        };
        let Some(fd) = &p.diagnostic else {
            return;
        };
        let mut bytes = [0; 256];
        for _ in 0..limits::DIAGNOSTIC_BUDGET {
            match syscall::read(fd, &mut bytes) {
                Ok(0) => {
                    process::close_registered(epoll, &mut p.diagnostic);
                    break;
                }
                Ok(n) => {
                    for line in bytes[..n].split(|&b| b == b'\n').filter(|v| !v.is_empty()) {
                        log.diagnostic(self.config.name(id), line);
                    }
                }
                Err(syscall::Errno::EAGAIN) => break,
                Err(syscall::Errno::EINTR) => continue,
                Err(_) => {
                    process::close_registered(epoll, &mut p.diagnostic);
                    break;
                }
            }
        }
    }
    pub(super) fn check_stop_exec(&mut self, id: usize, epoll: &Fd, log: &Logger) {
        let slot = &mut self.slots[id];
        if !slot.stop_phase.hook() {
            return;
        }
        let Some(p) = &mut slot.process else {
            return;
        };
        if p.exec.is_none() {
            return;
        }
        match process::execution(p, epoll) {
            Ok(Exec::Pending | Exec::Complete) => {}
            Ok(Exec::Failed(stage, e)) => {
                slot.stop_phase = slot.stop_phase.escalate();
                slot.reason = Reason::StopExec;
                log.error(format_args!(
                    "{}: stop command {}: {e}",
                    self.config.name(id),
                    if stage == 1 { "setup" } else { "execve" }
                ));
                let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
            }
            Err(e) => {
                slot.stop_phase = slot.stop_phase.escalate();
                slot.reason = Reason::StopReport;
                process::close_registered(epoll, &mut p.exec);
                log.error(format_args!(
                    "{}: stop command report: {e}",
                    self.config.name(id)
                ));
                let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
            }
        }
    }
    /// Called while the child is still a zombie: the PID is reserved until
    /// the event loop performs the matching waitid(P_PID) reap.
    pub fn child_exit(&mut self, child: ChildExit, now: u64, epoll: &Fd, log: &Logger) {
        if self.reload.as_ref().is_some_and(|r| r.pid == child.pid) {
            if let Some(worker) = self.reload.take() {
                if worker.cancelled {
                    return;
                }
                if child.code == CLD_EXITED && child.status == 0 {
                    if let Err(e) = self.apply_reload(&worker.snapshot, log) {
                        log.error(format_args!("Reload rejected: {e}"));
                    }
                } else {
                    log.error(format_args!("Reload rejected: configuration reader failed"));
                }
            }
            return;
        }
        let Some(id) = self.slots[..self.config.count]
            .iter()
            .position(|s| s.process.as_ref().is_some_and(|p| p.pid == child.pid))
        else {
            log.debug(format_args!(
                "Reaped unmanaged pid {} code {} status {}",
                child.pid, child.code, child.status
            ));
            return;
        };
        self.drain_diagnostic(id, epoll, log);
        self.check_stop_exec(id, epoll, log);
        self.check_start(id, now, epoll, log, true);
        self.slots[id].last_exit = Some((child.code, child.status));
        let s = &self.config.services[id];
        let success = child.code == CLD_EXITED
            && (child.status == 0
                || (!self.slots[id].stop_phase.hook()
                    && child.status == i32::from(s.success_exit)));
        let state = self.slots[id].state;
        if state == State::Stopping && self.slots[id].stop_phase.hook() {
            let slot = &mut self.slots[id];
            let succeeded = success && !slot.stop_phase.killed();
            slot.stop_phase = StopPhase::None;
            slot.drop_process(epoll);
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.kill() {
                    log.warn(format_args!(
                        "{}: stop cgroup cleanup: {e}",
                        self.config.name(id)
                    ));
                }
            }
            if succeeded {
                log.info(format_args!("Stopped {}", self.config.name(id)));
            } else {
                log.error(format_args!(
                    "{}: stop command failed (code {}, status {})",
                    self.config.name(id),
                    child.code,
                    child.status
                ));
                slot.desired = false;
                slot.manual_restart = false;
                slot.reason = Reason::StopFailed;
            }
            self.restart(id, !succeeded, now, epoll, log);
            self.wake = true;
            return;
        }
        if state == State::Stopping {
            #[cfg(feature = "cgroups")]
            if self.slots[id].group.is_some() {
                self.slots[id].drop_process(epoll);
                self.slots[id].cleanup_after = 0;
                return;
            }
            let explicit = !self.slots[id].desired || self.slots[id].manual_restart;
            self.restart(id, !explicit, now, epoll, log);
            return;
        }
        let warning = s.kind == Kind::Oneshot
            && s.warn_exit != 0
            && child.code == CLD_EXITED
            && child.status == i32::from(s.warn_exit);
        if state == State::Starting
            && self.slots[id].exec_confirmed
            && (success || warning)
            && !self.slots[id].stop_phase.killed()
        {
            match s.kind {
                Kind::Oneshot => {
                    self.slots[id].drop_process(epoll);
                    self.slots[id].completion = if warning {
                        Completion::Warning
                    } else {
                        Completion::Success
                    };
                    #[cfg(feature = "cgroups")]
                    if let Some(group) = &self.slots[id].group {
                        self.slots[id].cleanup_after = 0;
                        if let Err(e) = group.kill() {
                            log.warn(format_args!(
                                "{}: cgroup cleanup: {e}",
                                self.config.name(id)
                            ));
                        }
                    }
                    self.wake = true;
                    return;
                }
                Kind::Forking if self.slots[id].forking_launcher => {
                    match process::adopt(
                        self.config,
                        s,
                        child.pid,
                        #[cfg(feature = "cgroups")]
                        self.slots[id].group.as_ref(),
                    ) {
                        Ok(mut p) => {
                            p.diagnostic = self.slots[id]
                                .process
                                .as_mut()
                                .and_then(|old| old.diagnostic.take());
                            // The descriptor was already registered by the launcher.
                            let registration = syscall::epoll_add(
                                epoll,
                                &p.pidfd,
                                self.slots[id].token(EventSource::Pid).0,
                            );
                            self.slots[id].drop_process(epoll);
                            self.slots[id].process = Some(p);
                            self.slots[id].forking_launcher = false;
                            if let Err(e) = registration {
                                log.error(format_args!(
                                    "{}: daemon registration: {e}",
                                    self.config.name(id)
                                ));
                                self.fail(id, now, epoll, log);
                            } else {
                                self.active(id, log);
                            }
                            return;
                        }
                        Err(e) => {
                            log.error(format_args!(
                                "{}: cannot validate daemon PID: {e}",
                                self.config.name(id)
                            ));
                        }
                    }
                }
                Kind::Simple => {
                    self.active(id, log);
                }
                Kind::Notify if self.slots[id].readiness_received => {
                    self.active(id, log);
                }
                _ => {}
            }
        }
        let failed = !success || self.slots[id].state != State::Active;
        // A normally completed, long-lived login/service is not a crash loop.
        if !failed && self.slots[id].start_count > 0 {
            let slot = &mut self.slots[id];
            if now.saturating_sub(slot.starts[slot.start_count - 1])
                >= crate::limits::STABLE_EXIT_MS
            {
                slot.start_count = 0;
            }
        }
        self.record_boot_outcome(
            id,
            if failed {
                Outcome::Failure
            } else {
                Outcome::Success
            },
        );
        if failed {
            log.error(format_args!(
                "{}: pid {} exited (code {}, status {})",
                self.config.name(id),
                child.pid,
                child.code,
                child.status
            ));
        } else {
            log.info(format_args!(
                "{}: exited successfully",
                self.config.name(id)
            ));
        }
        self.restart(id, failed, now, epoll, log);
    }
}
