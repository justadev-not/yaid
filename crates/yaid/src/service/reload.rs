//! Validate a replacement configuration before touching the live table.
use super::*;

impl Manager<'_> {
    /// A failed reload never modifies the running configuration. Active
    /// definitions (including completed oneshots) must remain equivalent.
    pub fn reload(&mut self, log: &Logger) -> core::result::Result<(), &'static str> {
        if self.shutdown {
            return Err("shutdown in progress");
        }
        if self.transaction_busy() {
            return Err("startup or stop transaction in progress; retry");
        }
        if self.reload.is_some() {
            return Err("previous reload worker has not exited");
        }
        let snapshot = syscall::memory_file().map_err(|_| "cannot reserve reload snapshot")?;
        let now = syscall::monotonic_ms().map_err(|_| "clock unavailable")?;
        // SAFETY: single thread, the worker only uses its snapshot descriptor
        // and new descriptors, never returns or accesses live manager state.
        let (pid, pidfd) = unsafe {
            syscall::spawn(|| {
                let result = syscall::close_worker_except(&snapshot)
                    .and_then(|_| crate::config::snapshot(&snapshot));
                syscall::exit(if result.is_ok() { 0 } else { 1 });
            })
        }
        .map_err(|_| "cannot launch configuration reader")?;
        self.reload = Some(Reload {
            pid,
            pidfd,
            snapshot,
            deadline: now.saturating_add(limits::RELOAD_MS),
            cancelled: false,
        });
        self.wake = true;
        log.info(format_args!("Reading replacement configuration"));
        Ok(())
    }
    pub(super) fn apply_reload(
        &mut self,
        snapshot: &Fd,
        log: &Logger,
    ) -> core::result::Result<(), &'static str> {
        if self.shutdown || self.transaction_busy() {
            return Err("service state changed during reload; retry");
        }
        crate::config::load_snapshot(self.staging, log, snapshot)
            .map_err(|_| "configuration rejected")?;
        let root =
            crate::config::validate(self.staging, log).ok_or("configuration validation failed")?;
        if !self.emergency
            && (self.config.cgroups != self.staging.cgroups
                || self.config.root_remount != self.staging.root_remount
                || self.config.text(self.config.hostname)
                    != self.staging.text(self.staging.hostname)
                || self.config.text(self.config.target) != self.staging.text(self.staging.target))
        {
            return Err("global boot settings require reboot");
        }
        // In emergency recovery, do not switch containment underneath live services.
        if self.config.cgroups != self.staging.cgroups
            && (0..self.config.count).any(|i| self.live(i))
        {
            return Err("stop live services before changing cgroups");
        }
        for i in 0..self.config.count {
            if !self.live(i) && self.slots[i].state != State::Backoff {
                continue;
            }
            let j = self
                .staging
                .find(self.config.name(i))
                .ok_or("stop removed service before reload")?;
            if !crate::config::equivalent(self.config, i, self.staging, j)
                && !(self.config.services[i].kind == Kind::Target
                    && self.staging.services[j].kind == Kind::Target)
            {
                return Err("stop changed service before reload");
            }
        }
        // Every fallible validation above precedes the commit. Move owned
        // descriptors once, matching by name rather than configuration index.
        for i in 0..self.config.count {
            let slot = core::mem::replace(&mut self.slots[i], Slot::EMPTY);
            if let Some(j) = self.staging.find(self.config.name(i)) {
                if crate::config::equivalent(self.config, i, self.staging, j)
                    || (self.config.services[i].kind == Kind::Target
                        && self.staging.services[j].kind == Kind::Target)
                {
                    self.staging_slots[j] = slot;
                }
            }
        }
        core::mem::swap(&mut self.config, &mut self.staging);
        core::mem::swap(&mut self.slots, &mut self.staging_slots);
        self.rebuild_handles();
        self.root = Some(root);
        self.graph = Graph::build(self.config, root);
        if self.emergency {
            log.reset_outcome();
            #[cfg(feature = "cgroups")]
            if !self.cgroups && self.config.cgroups {
                self.cgroups = crate::cgroup::initialize(log, true);
            }
            #[cfg(feature = "cgroups")]
            if !self.config.cgroups {
                self.cgroups = false;
            }
            if let Some(ro) = self.config.root_remount.readonly() {
                if let Err(e) = syscall::remount_root(ro) {
                    log.warn(format_args!("Remounting root: {e}"));
                }
            }
            if !self.config.text(self.config.hostname).is_empty() {
                if let Err(e) = syscall::set_hostname(self.config.text(self.config.hostname)) {
                    log.warn(format_args!("Setting hostname: {e}"));
                }
            }
            for i in 0..self.config.count {
                if self.graph.selected[i] && self.slots[i].state == State::Active {
                    self.slots[i].boot_outcome = Outcome::Success;
                } else if self.graph.selected[i] {
                    self.slots[i].state = State::Queued;
                    self.slots[i].desired = true;
                    self.slots[i].boot_outcome = Outcome::Pending;
                    self.slots[i].start_count = 0;
                    self.slots[i].deadline = syscall::monotonic_ms()
                        .unwrap_or(0)
                        .saturating_add(self.config.services[i].dependency_timeout);
                }
            }
            self.boot_reported = false;
            // Remain in recovery until the restarted boot transaction succeeds.
        }
        self.animate = false;
        self.wake = true;
        log.info(format_args!("Configuration reloaded"));
        Ok(())
    }
}
