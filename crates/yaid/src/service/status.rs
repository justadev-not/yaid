//! Administration status rendering; no state mutation.
use super::*;

impl Manager<'_> {
    pub fn status(&self, id: usize, out: &mut impl core::fmt::Write) {
        let slot = &self.slots[id];
        let _ = write!(out, "{} {:?}", self.config.name(id), slot.state);
        if let Some(p) = &slot.process {
            let _ = write!(out, " pid={}", p.pid);
        }
        let _ = writeln!(out);
    }
    pub fn detail(&self, id: usize, now: u64, out: &mut impl core::fmt::Write) {
        self.status(id, out);
        let slot = &self.slots[id];
        if slot.reason != Reason::None {
            let _ = writeln!(out, "  Reason: {}", slot.reason.text());
        }
        if let Some((code, status)) = slot.last_exit {
            let _ = match code {
                CLD_EXITED => writeln!(out, "  Last exit: status {status}"),
                CLD_KILLED => writeln!(out, "  Last exit: killed by signal {status}"),
                CLD_DUMPED => writeln!(out, "  Last exit: signal {status} (core dumped)"),
                _ => writeln!(out, "  Last exit: code {code}, status {status}"),
            };
        }
        if slot.state == State::Queued {
            for d in &self.config.services[id].deps[..self.config.services[id].depc] {
                if let Some(dep) = d.id()
                    && matches!(
                        self.slots[dep].state,
                        State::Queued | State::Starting | State::Backoff
                    )
                {
                    let _ = writeln!(out, "  Waiting: {}", self.config.name(dep));
                    break;
                }
            }
        }
        if slot.process.is_some() {
            let _ = writeln!(out, "  Runtime: {}ms", now.saturating_sub(slot.began));
        }
        let _ = writeln!(out, "  Starts in rate history: {}", slot.start_count);
        if slot.deadline != 0
            && matches!(
                slot.state,
                State::Queued | State::Starting | State::Stopping | State::Backoff
            )
        {
            let _ = writeln!(
                out,
                "  Deadline remaining: {}ms",
                slot.deadline.saturating_sub(now)
            );
        }
        #[cfg(feature = "cgroups")]
        {
            let _ = writeln!(
                out,
                "  Cgroup: {}",
                if slot.group.is_some() && slot.process.is_none() {
                    "retirement pending"
                } else if slot.group.is_some() {
                    "managed"
                } else {
                    "none"
                }
            );
        }
    }
    /// Names are validated ASCII identifiers, and reasons are fixed literals.
    pub fn json_status(&self, id: usize, out: &mut impl core::fmt::Write) {
        let slot = &self.slots[id];
        let _ = write!(
            out,
            "{{\"name\":\"{}\",\"state\":\"{:?}\",\"pid\":",
            self.config.name(id),
            slot.state
        );
        if let Some(process) = &slot.process {
            let _ = write!(out, "{}", process.pid);
        } else {
            let _ = out.write_str("null");
        }
        let _ = write!(
            out,
            ",\"reason\":\"{}\",\"starts_in_history\":{},\"last_exit\":",
            slot.reason.text(),
            slot.start_count
        );
        if let Some((code, status)) = slot.last_exit {
            let _ = write!(out, "{{\"code\":{code},\"status\":{status}}}");
        } else {
            let _ = out.write_str("null");
        }
        let _ = out.write_str("}");
    }
    /// A stop is complete only after owned processes and cgroups are gone.
    pub fn observed_state(&self, id: usize) -> &'static [u8] {
        let slot = &self.slots[id];
        match slot.state {
            State::Active => b"Active",
            State::Failed => b"Failed",
            State::Inactive if !self.live(id) => b"Inactive",
            _ => b"Pending",
        }
    }
    pub fn find(&self, name: &str) -> Option<usize> {
        self.config.find(name).or_else(|| {
            // A bare name is only a shorthand for .service, never ambiguous.
            (0..self.config.count)
                .find(|&id| self.config.name(id).strip_suffix(".service") == Some(name))
        })
    }
}
