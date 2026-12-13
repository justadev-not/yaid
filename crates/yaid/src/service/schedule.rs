//! Dependency scheduling, deadlines and boot completion.
use super::*;

impl Manager<'_> {
    /// Update readiness, timers and queued jobs; return nearest deadline.
    pub fn tick(
        &mut self,
        now: u64,
        epoll: &Fd,
        log: &Logger,
        recovery_console: bool,
    ) -> Option<u64> {
        // A global budget, rotating fairly over services with diagnostic events.
        for _ in 0..self.config.count {
            let id = self.diagnostic_cursor % self.config.count;
            self.diagnostic_cursor = (id + 1) % self.config.count;
            if self.slots[id].diagnostic_ready {
                self.slots[id].diagnostic_ready = false;
                self.drain_diagnostic(id, epoll, log);
                break;
            }
        }
        #[cfg(feature = "cgroups")]
        let mut cleanup_budget = limits::CGROUP_BUDGET;
        for id in 0..self.config.count {
            if core::mem::take(&mut self.slots[id].dirty) {
                self.check_stop_exec(id, epoll, log);
                self.check_start(id, now, epoll, log, false);
            }
            #[cfg(feature = "cgroups")]
            let slot = &mut self.slots[id];
            #[cfg(feature = "cgroups")]
            if slot.process.is_none()
                && slot.cleanup_after <= now
                && cleanup_budget > 0
                && let Some(group) = &slot.group
            {
                cleanup_budget -= 1;
                // Read the event file to acknowledge kernel change notifications.
                if let Some(fd) = &slot.group_event
                    && crate::cgroup::ack_events(fd).is_err()
                {
                    slot.watch_failed = true;
                    process::close_registered(epoll, &mut slot.group_event);
                }
                match group.retire() {
                    Ok(true) => {
                        slot.group = None;
                        process::close_registered(epoll, &mut slot.group_event);
                        slot.cleanup_error = false;
                        slot.watch_failed = false;
                    }
                    result => {
                        if let Err(e) = result {
                            if !slot.cleanup_error {
                                log.warn(format_args!(
                                    "{}: cgroup retirement: {e}",
                                    self.config.name(id)
                                ));
                            }
                            slot.cleanup_error = true;
                        }
                        if slot.group_event.is_none()
                            && !slot.watch_failed
                            && let Ok(fd) = group.watch(epoll, slot.token(EventSource::Group).0)
                        {
                            slot.group_event = Some(fd);
                        }
                        slot.cleanup_after = now.saturating_add(if slot.group_event.is_some() {
                            limits::CGROUP_WATCH_FALLBACK_MS
                        } else {
                            limits::CGROUP_RETRY_MS
                        });
                    }
                }
            }
            #[cfg(feature = "cgroups")]
            let retired = self.slots[id].group.is_none();
            #[cfg(not(feature = "cgroups"))]
            let retired = true;
            if retired && self.slots[id].process.is_none() {
                if self.slots[id].state == State::Starting
                    && self.slots[id].completion != Completion::None
                {
                    let warning = self.slots[id].completion == Completion::Warning;
                    self.slots[id].completion = Completion::None;
                    if warning {
                        self.slots[id].state = State::Active;
                        self.slots[id].reason = Reason::Warning;
                        self.slots[id].deadline = 0;
                        self.record_boot_outcome(id, Outcome::Success);
                        log.warn(format_args!(
                            "{} completed with warning",
                            self.config.name(id)
                        ));
                    } else {
                        self.active(id, log);
                    }
                } else if self.slots[id].state == State::Stopping {
                    let explicit = !self.slots[id].desired || self.slots[id].manual_restart;
                    self.restart(id, !explicit, now, epoll, log);
                }
            }
            let slot = &mut self.slots[id];
            if slot.deadline > now {
                continue;
            }
            match slot.state {
                State::Starting => {
                    slot.reason = Reason::StartupTimeout;
                    log.error(format_args!("{}: startup timed out", self.config.name(id)));
                    self.fail(id, now, epoll, log);
                }
                State::Stopping if !slot.stop_phase.killed() => {
                    if let Some(p) = &slot.process {
                        match syscall::pidfd_signal(&p.pidfd, SIGKILL) {
                            Ok(()) => log.warn(format_args!(
                                "{}: sent SIGKILL after stop timeout",
                                self.config.name(id)
                            )),
                            Err(e) if e == Errno::ESRCH => {}
                            Err(e) => {
                                log.error(format_args!("{}: SIGKILL: {e}", self.config.name(id)))
                            }
                        }
                    }
                    #[cfg(feature = "cgroups")]
                    if let Some(group) = &slot.group
                        && let Err(e) = group.kill()
                    {
                        log.error(format_args!("{}: cgroup kill: {e}", self.config.name(id)));
                    }
                    slot.stop_phase = slot.stop_phase.escalate();
                    slot.deadline = now.saturating_add(limits::KILL_REPORT_MS);
                }
                State::Stopping if slot.deadline != 0 => {
                    slot.reason = Reason::TerminationIncomplete;
                    slot.deadline = 0;
                    log.warn(format_args!(
                        "{}: termination incomplete after SIGKILL",
                        self.config.name(id)
                    ));
                }
                State::Backoff => {
                    slot.state = State::Queued;
                    slot.deadline = now.saturating_add(self.config.services[id].dependency_timeout);
                }
                _ => {}
            }
        }
        if self.shutdown && !self.shutdown_frozen {
            self.shutdown_step(now, epoll, log);
        }
        if self.boot_reported && !self.shutdown && !self.console_in_use() && !recovery_console {
            log.quiet_console(false);
        }
        let mut processes = self.slots[..self.config.count]
            .iter()
            .filter(|s| s.process.is_some())
            .count();
        // Preserve configuration order, but reconsider only queued jobs on
        // subsequent passes. Starts and failures only change the current slot.
        let mut queued = [0u16; limits::SERVICES];
        let mut count = 0;
        if !self.shutdown {
            for (id, slot) in self.slots[..self.config.count].iter().enumerate() {
                if slot.state == State::Queued {
                    queued[count] = id as u16;
                    count += 1;
                }
            }
        }
        // At most N passes, each pass must transition at least one queued job.
        let mut transitions = 0;
        'schedule: for _ in 0..self.config.count {
            let mut changed = false;
            for &id in &queued[..count] {
                let id = usize::from(id);
                if self.shutdown || self.slots[id].state != State::Queued {
                    continue;
                }
                if self.config.services[id].after_boot && (!self.boot_reported || recovery_console)
                {
                    if self.boot_reported
                        && self.slots[id].deadline != 0
                        && now >= self.slots[id].deadline
                    {
                        self.slots[id].state = State::Failed;
                        self.slots[id].reason = Reason::ConsoleBusy;
                        self.slots[id].deadline = 0;
                        self.slots[id].desired = false;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: recovery console did not release",
                            self.config.name(id)
                        ));
                    }
                    continue;
                }
                if transitions >= limits::START_BUDGET {
                    self.wake = true;
                    break 'schedule;
                }
                #[cfg(feature = "cgroups")]
                if self.slots[id].group.is_some() {
                    if self.slots[id].deadline != 0 && self.slots[id].deadline <= now {
                        self.slots[id].state = State::Failed;
                        self.slots[id].reason = Reason::CgroupNotRetired;
                        self.slots[id].deadline = 0;
                        changed = true;
                        transitions += 1;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: previous cgroup not retired",
                            self.config.name(id)
                        ));
                    }
                    continue;
                }
                let was_queued = self.slots[id].state;
                match self.dependencies(id) {
                    Outcome::Failure => {
                        self.slots[id].reason = Reason::DependencyUnavailable;
                        self.slots[id].state = State::Failed;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: required dependency unavailable",
                            self.config.name(id)
                        ));
                        changed = true;
                    }
                    Outcome::Pending => {
                        if self.slots[id].deadline != 0 && self.slots[id].deadline <= now {
                            self.slots[id].reason = Reason::DependencyTimeout;
                            self.slots[id].state = State::Failed;
                            self.record_boot_outcome(id, Outcome::Failure);
                            log.error(format_args!(
                                "{}: dependency wait timed out",
                                self.config.name(id)
                            ));
                            changed = true;
                        }
                    }
                    Outcome::Success => {
                        if processes >= limits::START_PROCESS_LIMIT
                            && self.config.services[id].kind != Kind::Target
                        {
                            self.slots[id].reason = Reason::ProcessCapacity;
                            self.slots[id].state = State::Failed;
                            self.record_boot_outcome(id, Outcome::Failure);
                            log.error(format_args!(
                                "{}: managed process capacity exhausted",
                                self.config.name(id)
                            ));
                        } else {
                            self.start(id, now, epoll, log);
                            if self.slots[id].process.is_some() {
                                processes += 1;
                            }
                        }
                        changed = true;
                    }
                }
                if self.slots[id].state != was_queued {
                    transitions += 1;
                }
            }
            if !changed {
                break;
            }
            let mut remaining = 0;
            for i in 0..count {
                let id = queued[i];
                if self.slots[usize::from(id)].state == State::Queued {
                    queued[remaining] = id;
                    remaining += 1;
                }
            }
            count = remaining;
            if count == 0 {
                break;
            }
        }
        if !self.shutdown
            && !self.boot_reported
            && self
                .root
                .is_some_and(|root| self.slots[root].boot_outcome != Outcome::Pending)
            && (0..self.config.count).all(|id| {
                !self.graph.selected[id]
                    || self.config.services[id].after_boot
                    || self.slots[id].boot_outcome != Outcome::Pending
            })
        {
            self.boot_reported = true;
            let success = self
                .root
                .is_some_and(|root| self.slots[root].boot_outcome == Outcome::Success);
            self.emergency = !success;
            log.finish(success);
            for id in 0..self.config.count {
                if self.config.services[id].after_boot && self.slots[id].state == State::Queued {
                    if success {
                        self.slots[id].deadline =
                            now.saturating_add(self.config.services[id].dependency_timeout);
                        self.wake = true;
                    } else {
                        self.slots[id].state = State::Inactive;
                        self.slots[id].desired = false;
                        self.slots[id].deadline = 0;
                        self.slots[id].boot_outcome = Outcome::Failure;
                    }
                }
            }
            if success && self.console_in_use() {
                log.quiet_console(true);
            }
        }
        if self
            .reload
            .as_ref()
            .is_some_and(|r| !r.cancelled && now >= r.deadline)
            && let Some(worker) = &mut self.reload
        {
            worker.cancelled = true;
            let _ = syscall::pidfd_signal(&worker.pidfd, SIGKILL);
            log.error(format_args!("Configuration reload timed out"));
        }
        let mut nearest = self
            .reload
            .as_ref()
            .filter(|r| !r.cancelled)
            .map(|r| r.deadline);
        #[cfg(feature = "cgroups")]
        for slot in &self.slots[..self.config.count] {
            if slot.process.is_none() && slot.group.is_some() {
                nearest = Some(nearest.map_or(slot.cleanup_after, |d| d.min(slot.cleanup_after)));
            }
        }
        for (id, slot) in self.slots[..self.config.count].iter().enumerate() {
            if self.config.services[id].after_boot
                && slot.state == State::Queued
                && !self.boot_reported
            {
                continue;
            }
            if slot.deadline != 0
                && matches!(
                    slot.state,
                    State::Starting | State::Stopping | State::Backoff | State::Queued
                )
            {
                nearest = Some(nearest.map_or(slot.deadline, |v: u64| v.min(slot.deadline)));
            }
        }
        if !self.shutdown && !self.boot_reported {
            // Animate only a single pending operation, and only if every
            // selected service redirects output away from the boot console.
            // Otherwise a long operation receives one ordinary pending line.
            let mut spinner = None;
            for id in 0..self.config.count {
                let slot = &mut self.slots[id];
                if slot.state != State::Starting {
                    continue;
                }
                let began = slot
                    .deadline
                    .saturating_sub(self.config.services[id].start_timeout);
                let show_at = began.saturating_add(200);
                if now < show_at {
                    nearest = Some(nearest.map_or(show_at, |v| v.min(show_at)));
                    continue;
                }
                if self.animate && log.can_animate() {
                    if spinner.is_none() {
                        spinner = Some(id);
                    }
                } else if !slot.announced {
                    log.starting(format_args!("Starting {}", self.config.name(id)));
                    slot.announced = true;
                }
            }
            if let Some(id) = spinner {
                if now >= self.next_frame {
                    log.progress(
                        format_args!("Starting {}", self.config.name(id)),
                        (now / 200) as usize,
                    );
                    self.next_frame = now.saturating_add(200);
                }
                nearest = Some(nearest.map_or(self.next_frame, |v| v.min(self.next_frame)));
            }
        }
        nearest
    }
}
