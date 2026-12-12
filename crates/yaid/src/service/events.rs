//! Stable runtime handles and descriptor event registration.
use super::*;

impl Manager<'_> {
    pub(super) fn rebuild_handles(&mut self) {
        self.handles.fill(NO_HANDLE);
        for id in 0..self.config.count {
            let handle = self.slots[id].handle;
            if handle != NO_HANDLE {
                self.handles[handle] = id;
            }
        }
        for id in 0..self.config.count {
            if self.slots[id].handle == NO_HANDLE {
                // At most SERVICES occupied slots, and each occupies one handle.
                if let Some(h) = self.handles.iter().position(|&i| i == NO_HANDLE) {
                    self.handles[h] = id;
                    self.slots[id].handle = h;
                }
            }
        }
    }
    pub fn on_event(&mut self, token: u64, flags: u32, epoll: &Fd) -> bool {
        #[cfg(not(feature = "cgroups"))]
        let _ = (flags, epoll);
        let handle = ((token >> 8) & 0xffff) as usize;
        let Some(&id) = self.handles.get(handle) else {
            return false;
        };
        if id == NO_HANDLE {
            return false;
        }
        let slot = &mut self.slots[id];
        let source = token & 0xff;
        if token != slot.token(source) {
            return false;
        }
        match source {
            PID_EVENT => return slot.process.is_some(),
            EXEC_EVENT | READY_EVENT => slot.dirty = true,
            STDERR_EVENT => slot.diagnostic_ready = true,
            #[cfg(feature = "cgroups")]
            GROUP_EVENT if slot.group_event.is_some() => {
                // ERR can accompany a normal kernfs change; HUP alone is terminal.
                if flags & yaid_common::abi::EPOLLHUP != 0 {
                    process::close_registered(epoll, &mut slot.group_event);
                    slot.watch_failed = true;
                }
                slot.cleanup_after = 0;
            }
            _ => {}
        }
        false
    }
    pub(super) fn register(epoll: &Fd, p: &Process, slot: &Slot) -> Result<()> {
        syscall::epoll_add(epoll, &p.pidfd, slot.token(PID_EVENT))?;
        if let Some(fd) = &p.exec {
            syscall::epoll_add(epoll, fd, slot.token(EXEC_EVENT))?;
        }
        if let Some(fd) = &p.diagnostic {
            syscall::epoll_add(epoll, fd, slot.token(STDERR_EVENT))?;
        }
        if let Some(fd) = &p.notify {
            syscall::epoll_add(epoll, fd, slot.token(READY_EVENT))?;
        }
        Ok(())
    }
}
