//! Stop jobs, teardown hooks and managed shutdown.
use super::*;

impl Manager<'_> {
    pub(super) fn stop_slot(
        &mut self,
        id: usize,
        now: u64,
        restart: bool,
        epoll: &Fd,
        log: &Logger,
    ) {
        let def = &self.config.services[id];
        if self.slots[id].state == State::Active
            && def.kind == Kind::Oneshot
            && !self.config.cstr(def.stop_exec).is_empty()
        {
            let mut command = *def;
            command.exec = def.stop_exec;
            command.args = def.stop_args;
            command.argc = def.stop_argc;
            command.tty = crate::config::Text::EMPTY;
            command.null_input = true;
            let slot = &mut self.slots[id];
            slot.desired = restart;
            slot.manual_restart = restart;
            self.serial = self.serial.wrapping_add(1);
            slot.generation = self.serial;
            slot.dirty = true;
            // Never run teardown alongside a previous instance's descendants.
            #[cfg(feature = "cgroups")]
            if let Some(group) = &slot.group {
                let retired = group.retire();
                if retired != Ok(true) {
                    if let Err(e) = retired {
                        log.warn(format_args!(
                            "{}: stop cgroup retirement: {e}",
                            self.config.name(id)
                        ));
                    }
                    let _ = group.kill();
                    log.error(format_args!(
                        "{}: stop command deferred; previous group not empty",
                        self.config.name(id)
                    ));
                    // Keep the logical task active for an explicit retry; the group is still owned.
                    slot.desired = false;
                    slot.manual_restart = false;
                    return;
                }
                slot.group = None;
                process::close_registered(epoll, &mut slot.group_event);
            }
            #[cfg(feature = "cgroups")]
            if self.cgroups && def.cgroup && slot.group.is_none() {
                match crate::cgroup::Group::create(self.config.name(id), self.serial) {
                    Ok(g) => {
                        slot.group = Some(g);
                        slot.cleanup_after = 0;
                        slot.cleanup_error = false;
                        slot.watch_failed = false;
                    }
                    Err(e) => {
                        log.error(format_args!("{}: stop group: {e}", self.config.name(id)));
                        slot.reason = Reason::CgroupCreation;
                        slot.state = State::Failed;
                        slot.desired = false;
                        slot.manual_restart = false;
                        return;
                    }
                }
            }
            #[cfg(feature = "cgroups")]
            let group = slot.group.as_ref().map(|g| &g.dir);
            #[cfg(not(feature = "cgroups"))]
            let group = None;
            match process::launch(self.config, &command, group) {
                Ok(p) => {
                    let registration = Self::register(epoll, &p, slot);
                    slot.process = Some(p);
                    slot.stop_phase = StopPhase::Hook;
                    slot.state = State::Stopping;
                    slot.deadline = now.saturating_add(def.stop_timeout);
                    log.info(format_args!("Stopping {}", self.config.name(id)));
                    if let Err(e) = registration {
                        log.error(format_args!(
                            "{}: stop registration: {e}",
                            self.config.name(id)
                        ));
                        slot.reason = Reason::StopRegistration;
                        slot.stop_phase = slot.stop_phase.escalate();
                        if let Some(p) = &mut slot.process {
                            let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
                            process::close_registered(epoll, &mut p.exec);
                            process::close_registered(epoll, &mut p.diagnostic);
                        }
                    }
                }
                Err(e) => {
                    log.error(format_args!("{}: stop command: {e}", self.config.name(id)));
                    slot.reason = Reason::StopExec;
                    slot.state = State::Failed;
                    slot.desired = false;
                    slot.manual_restart = false;
                }
            }
            self.wake = true;
            return;
        }
        let slot = &mut self.slots[id];
        slot.desired = restart;
        slot.manual_restart = restart;
        slot.completion = Completion::None;
        if slot.boot_outcome == Outcome::Pending {
            slot.boot_outcome = Outcome::Failure;
        }
        if slot.state == State::Stopping {
            return;
        }
        if let Some(p) = &mut slot.process {
            process::close_registered(epoll, &mut p.exec);
            process::close_registered(epoll, &mut p.notify);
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
            slot.deadline = now.saturating_add(self.config.services[id].stop_timeout);
            slot.stop_phase = StopPhase::Terminating;
            log.info(format_args!("Stopping {}", self.config.name(id)));
        } else {
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.kill() {
                    log.error(format_args!("{}: cgroup kill: {e}", self.config.name(id)));
                }
            }
            slot.completion = Completion::None;
            slot.state = if restart {
                State::Queued
            } else {
                State::Inactive
            };
            slot.deadline = if restart {
                now.saturating_add(def.dependency_timeout)
            } else {
                0
            };
            slot.manual_restart = false;
            self.wake = true;
        }
    }
    pub fn request_stop(
        &mut self,
        id: usize,
        now: u64,
        restart: bool,
        epoll: &Fd,
        log: &Logger,
    ) -> core::result::Result<(), &'static str> {
        if self.shutdown {
            return Err("shutdown in progress");
        }
        if self.reload.as_ref().is_some_and(|r| !r.cancelled) {
            return Err("reload in progress; retry");
        }
        if restart {
            let graph = Graph::build(self.config, id);
            if self.conflicts(&graph) {
                return Err("dependency cycle in pending jobs");
            }
            self.queue_closure(&graph, id, now, true);
            if self.slots[id].process.is_none()
                && self.slots[id].state != State::Stopping
                && !(self.slots[id].state == State::Active
                    && !self
                        .config
                        .cstr(self.config.services[id].stop_exec)
                        .is_empty())
            {
                self.stop_slot(id, now, false, epoll, log);
                return self.request_start(id, now, log);
            }
        }
        self.stop_slot(id, now, restart, epoll, log);
        self.wake = true;
        Ok(())
    }
    pub fn begin_shutdown(&mut self, log: &Logger) {
        self.shutdown = true;
        self.wake = true;
        if let Some(worker) = self.reload.take() {
            let _ = syscall::pidfd_signal(&worker.pidfd, SIGKILL);
        }
        log.quiet_console(false);
        for slot in &mut self.slots[..self.config.count] {
            slot.desired = false;
            slot.manual_restart = false;
            if matches!(slot.state, State::Queued | State::Backoff) {
                slot.state = State::Inactive;
                slot.deadline = 0;
            }
        }
        log.info(format_args!("Shutting down"));
    }
    pub(super) fn live(&self, id: usize) -> bool {
        let s = &self.slots[id];
        let live = s.process.is_some()
            || matches!(s.state, State::Active | State::Starting | State::Stopping);
        #[cfg(feature = "cgroups")]
        let live = live || s.group.is_some();
        live
    }
    pub(super) fn shutdown_step(&mut self, now: u64, epoll: &Fd, log: &Logger) {
        // Dependents are stopped before dependencies; unrelated branches can
        // stop concurrently. Stop cyclic leftovers only when no leaf exists.
        let mut candidates = [false; limits::SERVICES];
        let mut any = false;
        let mut waiting = false;
        for i in 0..self.config.count {
            if !self.live(i) {
                continue;
            }
            if self.slots[i].state == State::Stopping {
                waiting = true;
                continue;
            }
            #[cfg(feature = "cgroups")]
            if self.slots[i].state == State::Inactive && self.slots[i].group.is_some() {
                waiting = true;
                continue;
            }
            let dependent = (0..self.config.count).any(|j| {
                i != j
                    && self.live(j)
                    && self.config.services[j].deps[..self.config.services[j].depc]
                        .iter()
                        .any(|d| d.id == Some(i))
            });
            if !dependent {
                candidates[i] = true;
                any = true;
            }
        }
        if !any && !waiting {
            if let Some(i) = (0..self.config.count).find(|&i| self.live(i)) {
                candidates[i] = true;
            }
        }
        let mut count = 0;
        for (i, stop) in candidates[..self.config.count].iter().enumerate() {
            if *stop {
                if count == limits::START_BUDGET {
                    self.wake = true;
                    break;
                }
                count += 1;
                self.stop_slot(i, now, false, epoll, log);
            }
        }
    }
    pub fn shutdown_done(&self) -> bool {
        (0..self.config.count).all(|id| !self.live(id))
    }
    pub fn release_shutdown_groups(&mut self, epoll: &Fd) {
        for slot in &mut self.slots[..self.config.count] {
            slot.drop_process(epoll);
            slot.state = State::Inactive;
            slot.deadline = 0;
            #[cfg(feature = "cgroups")]
            {
                if let Some(g) = &slot.group {
                    let _ = g.retire();
                }
                slot.group = None;
                process::close_registered(epoll, &mut slot.group_event);
            }
        }
    }
    pub fn freeze_shutdown(&mut self) {
        self.shutdown_frozen = true;
    }
    pub fn force_stop(&mut self, log: &Logger) {
        self.freeze_shutdown();
        for id in 0..self.config.count {
            let slot = &mut self.slots[id];
            if let Some(p) = &slot.process {
                let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
            }
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.kill() {
                    log.warn(format_args!(
                        "{}: final cgroup kill: {e}",
                        self.config.name(id)
                    ));
                }
            }
        }
        let _ = log;
    }
}
