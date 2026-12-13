//! Stable runtime handles and descriptor event registration.
use super::*;

impl Manager<'_> {
    pub(super) fn rebuild_handles(&mut self) {
        self.handles.fill(None);
        for id in 0..self.config.count {
            if let Some(handle) = self.slots[id].handle {
                self.handles[usize::from(handle.0)] = Some(ServiceId(id as u16));
            }
        }
        for id in 0..self.config.count {
            if self.slots[id].handle.is_none() {
                // At most SERVICES occupied slots, and each occupies one handle.
                if let Some(h) = self.handles.iter().position(Option::is_none) {
                    self.handles[h] = Some(ServiceId(id as u16));
                    self.slots[id].handle = Some(Handle(h as u16));
                }
            }
        }
    }
    pub fn on_event(&mut self, token: u64, flags: u32, epoll: &Fd) -> bool {
        #[cfg(not(feature = "cgroups"))]
        let _ = (flags, epoll);
        let token = EventToken(token);
        let Some(source) = token.source() else {
            return false;
        };
        let Some(Some(id)) = self.handles.get(usize::from(token.handle().0)) else {
            return false;
        };
        let slot = &mut self.slots[usize::from(id.0)];
        if token != slot.token(source) {
            return false;
        }
        match source {
            EventSource::Pid => return slot.process.is_some(),
            EventSource::Exec | EventSource::Ready => slot.dirty = true,
            EventSource::Stderr => slot.diagnostic_ready = true,
            #[cfg(feature = "cgroups")]
            EventSource::Group if slot.group_event.is_some() => {
                // ERR can accompany a normal kernfs change; HUP alone is terminal.
                if flags & yaid_common::abi::EPOLLHUP != 0 {
                    process::close_registered(epoll, &mut slot.group_event);
                    slot.watch_failed = true;
                }
                slot.cleanup_after = 0;
            }
            #[cfg(feature = "cgroups")]
            EventSource::Group => {}
        }
        false
    }
    pub(super) fn register(epoll: &Fd, p: &Process, slot: &Slot) -> Result<()> {
        syscall::epoll_add(epoll, &p.pidfd, slot.token(EventSource::Pid).0)?;
        if let Some(fd) = &p.exec {
            syscall::epoll_add(epoll, fd, slot.token(EventSource::Exec).0)?;
        }
        if let Some(fd) = &p.diagnostic {
            syscall::epoll_add(epoll, fd, slot.token(EventSource::Stderr).0)?;
        }
        if let Some(fd) = &p.notify {
            syscall::epoll_add(epoll, fd, slot.token(EventSource::Ready).0)?;
        }
        Ok(())
    }
}
