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
    pub fn detail(&self, id: usize, out: &mut impl core::fmt::Write) {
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
                if let Some(dep) = d.id {
                    if matches!(
                        self.slots[dep].state,
                        State::Queued | State::Starting | State::Backoff
                    ) {
                        let _ = writeln!(out, "  Waiting: {}", self.config.name(dep));
                        break;
                    }
                }
            }
        }
        if slot.process.is_some() {
            let now = syscall::monotonic_ms().unwrap_or(slot.began);
            let _ = writeln!(out, "  Runtime: {}ms", now.saturating_sub(slot.began));
        }
        #[cfg(feature = "cgroups")]
        {
            let _ = writeln!(
                out,
                "  Cgroup: {}",
                if slot.group.is_some() {
                    "managed"
                } else {
                    "none"
                }
            );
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
