//! The same small administration client is used by yaau and yaesh.
use crate::{
    protocol as p,
    syscall::{self, Errno, Result},
};
pub fn operation(command: &[u8]) -> Option<(u16, bool)> {
    Some(match command {
        b"list" => (p::LIST, false),
        b"status" => (p::STATUS, true),
        b"start" => (p::START, true),
        b"stop" => (p::STOP, true),
        b"restart" => (p::RESTART, true),
        b"reload" => (p::RELOAD, false),
        b"logs" => (p::LOGS, false),
        b"reboot" => (p::REBOOT, false),
        b"poweroff" => (p::POWEROFF, false),
        b"halt" => (p::HALT, false),
        _ => return None,
    })
}
fn remaining(deadline: u64) -> Result<i32> {
    let ms = deadline.saturating_sub(syscall::monotonic_ms()?);
    if ms == 0 {
        Err(Errno::ETIMEDOUT)
    } else {
        Ok(ms.min(i32::MAX as u64) as i32)
    }
}

pub fn request(op: u16, name: &[u8]) -> Result<bool> {
    let deadline = syscall::monotonic_ms()?.saturating_add(10_000);
    request_until(op, name, deadline, |bytes| syscall::write_all(1, bytes))
}

/// One deadline covers the complete request and all pages. The callback receives
/// only successful response data; mutation requests are never resubmitted.
fn request_until(
    op: u16,
    name: &[u8],
    deadline: u64,
    mut output: impl FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    let paged = matches!(op, p::LIST | p::LOGS | p::LIST_JSON);
    let mut cursor = 0u32;
    // Bound a listing even while records are being appended or reloaded.
    for _ in 0..1024 {
        if syscall::monotonic_ms()? >= deadline {
            return Err(Errno::ETIMEDOUT);
        }
        let fd = loop {
            let ms = remaining(deadline)?;
            match syscall::control_connect(p::SOCKET) {
                Ok(fd) => break fd,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => syscall::sleep_ms(ms.min(10) as u32),
                Err(e) => return Err(e),
            }
        };
        if syscall::peer_uid(&fd)? != 0 {
            return Err(Errno::EACCES);
        }
        let mut bytes = [0u8; p::MAX];
        let c = cursor.to_le_bytes();
        let n = p::encode(&mut bytes, op, if paged { &c } else { name }).ok_or(Errno::EINVAL)?;
        // A failed nonblocking seqpacket send transfers no bytes. Once it
        // succeeds we must not resubmit, even if the reply is lost.
        loop {
            let ms = remaining(deadline)?;
            match syscall::send_packet(&fd, &bytes[..n]) {
                Ok(()) => break,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => match syscall::wait_writable(&fd, ms) {
                    Ok(true) | Err(Errno::EINTR) => continue,
                    Ok(false) => return Err(Errno::ETIMEDOUT),
                    Err(e) => return Err(e),
                },
                Err(e) => return Err(e),
            }
        }
        let n = loop {
            let ms = remaining(deadline)?;
            match syscall::wait_readable(&fd, ms) {
                Ok(true) => {}
                Ok(false) => return Err(Errno::ETIMEDOUT),
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
            match syscall::recv_packet(&fd, &mut bytes) {
                Ok(n) => break n,
                Err(Errno::EAGAIN | Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
        };
        let (reply, body) = p::decode(&bytes[..n]).ok_or(Errno::EIO)?;
        if reply != p::REPLY || body.len() < p::REPLY_HEADER {
            return Err(Errno::EIO);
        }
        let code = p::cursor(&body[..4]).ok_or(Errno::EIO)?;
        let next = p::cursor(&body[4..8]).ok_or(Errno::EIO)?;
        if code != 0 {
            syscall::write_all(2, &body[p::REPLY_HEADER..])?;
            syscall::write_all(2, b"\n")?;
            return Ok(false);
        }
        if next != p::END && (!paged || next <= cursor) {
            return Err(Errno::EIO);
        }
        if op == p::LIST_JSON && cursor == 0 {
            output(b"[")?;
        }
        output(&body[p::REPLY_HEADER..])?;
        if next == p::END {
            if op == p::LIST_JSON {
                output(b"]\n")?;
            }
            return Ok(true);
        }
        cursor = next;
    }
    Err(Errno::E2BIG)
}

/// Observe the desired state after accepting exactly one start/stop request.
/// This is a state wait, not a transaction ID: another client can change it.
pub fn request_wait(op: u16, name: &[u8], timeout_ms: u32) -> Result<bool> {
    if !matches!(op, p::START | p::STOP) || !(1..=300_000).contains(&timeout_ms) {
        return Err(Errno::EINVAL);
    }
    let deadline = syscall::monotonic_ms()?.saturating_add(u64::from(timeout_ms));
    if !request_until(op, name, deadline, |bytes| syscall::write_all(1, bytes))? {
        return Ok(false);
    }
    loop {
        remaining(deadline)?;
        let mut state = [0; 8];
        let mut len = 0;
        if !request_until(p::SERVICE_STATE, name, deadline, |bytes| {
            if bytes.len() > state.len() - len {
                return Err(Errno::EIO);
            }
            state[len..len + bytes.len()].copy_from_slice(bytes);
            len += bytes.len();
            Ok(())
        })? {
            return Ok(false);
        }
        match wait_outcome(op, &state[..len])? {
            Some(true) => {
                syscall::write_all(1, b"Desired state reached\n")?;
                return Ok(true);
            }
            Some(false) => {
                syscall::write_all(2, b"Service did not reach desired state\n")?;
                return Ok(false);
            }
            None => syscall::sleep_ms(remaining(deadline)?.min(100) as u32),
        }
    }
}

fn wait_outcome(op: u16, state: &[u8]) -> Result<Option<bool>> {
    match (op, state) {
        (p::START, b"Active") | (p::STOP, b"Inactive") => Ok(Some(true)),
        (_, b"Failed") | (p::START, b"Inactive") => Ok(Some(false)),
        (_, b"Pending") | (p::STOP, b"Active") => Ok(None),
        _ => Err(Errno::EIO),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_wait_states() {
        assert_eq!(wait_outcome(p::START, b"Active"), Ok(Some(true)));
        assert_eq!(wait_outcome(p::STOP, b"Inactive"), Ok(Some(true)));
        assert_eq!(wait_outcome(p::START, b"Inactive"), Ok(Some(false)));
        assert_eq!(wait_outcome(p::START, b"Failed"), Ok(Some(false)));
        assert_eq!(wait_outcome(p::STOP, b"Active"), Ok(None));
        assert_eq!(wait_outcome(p::STOP, b"Pending"), Ok(None));
        assert_eq!(wait_outcome(p::STOP, b"garbage"), Err(Errno::EIO));
    }
}
