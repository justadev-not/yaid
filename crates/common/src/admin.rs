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
pub fn request(op: u16, name: &[u8]) -> Result<bool> {
    let paged = matches!(op, p::LIST | p::LOGS);
    let mut cursor = 0u32;
    let deadline = syscall::monotonic_ms()?.saturating_add(10_000);
    // Bound a listing even while records are being appended or reloaded.
    for _ in 0..1024 {
        if syscall::monotonic_ms()? >= deadline {
            return Err(Errno(110));
        }
        let fd = syscall::control_connect(p::SOCKET)?;
        if syscall::peer_uid(&fd)? != 0 {
            return Err(Errno(13));
        }
        let mut bytes = [0u8; p::MAX];
        let c = cursor.to_le_bytes();
        let n = p::encode(&mut bytes, op, if paged { &c } else { name }).ok_or(Errno::EINVAL)?;
        syscall::send_packet(&fd, &bytes[..n])?;
        loop {
            let remaining = deadline.saturating_sub(syscall::monotonic_ms()?);
            if remaining == 0 {
                return Err(Errno(110));
            }
            match syscall::wait_readable(&fd, remaining as i32) {
                Ok(true) => break,
                Ok(false) => return Err(Errno(110)),
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
        }
        let n = syscall::recv_packet(&fd, &mut bytes)?;
        let (reply, body) = p::decode(&bytes[..n]).ok_or(Errno::EIO)?;
        if reply != p::REPLY || body.len() < 8 {
            return Err(Errno::EIO);
        }
        let code = p::cursor(&body[..4]).ok_or(Errno::EIO)?;
        let next = p::cursor(&body[4..8]).ok_or(Errno::EIO)?;
        if code != 0 {
            syscall::write_all(2, &body[8..])?;
            syscall::write_all(2, b"\n")?;
            return Ok(false);
        }
        syscall::write_all(1, &body[8..])?;
        if next == p::END {
            return Ok(true);
        }
        if !paged || next <= cursor {
            return Err(Errno::EIO);
        }
        cursor = next;
    }
    Err(Errno(7))
}
