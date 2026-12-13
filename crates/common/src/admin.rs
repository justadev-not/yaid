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
    let paged = matches!(op, p::LIST | p::LOGS);
    let mut cursor = 0u32;
    let deadline = syscall::monotonic_ms()?.saturating_add(10_000);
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
        syscall::write_all(1, &body[p::REPLY_HEADER..])?;
        if next == p::END {
            return Ok(true);
        }
        if !paged || next <= cursor {
            return Err(Errno::EIO);
        }
        cursor = next;
    }
    Err(Errno::E2BIG)
}
