//! Version 1, little-endian, one request and one reply per connection.
pub const SOCKET: &core::ffi::CStr = c"/run/yaid/control.sock";
pub const MAX: usize = 4096;
pub const HEADER: usize = 12;
pub const REPLY_HEADER: usize = 8;
pub const REPLY_DATA: usize = MAX - HEADER - REPLY_HEADER;
pub const LIST: u16 = 1;
pub const STATUS: u16 = 2;
pub const START: u16 = 3;
pub const STOP: u16 = 4;
pub const RESTART: u16 = 5;
pub const RELOAD: u16 = 6;
pub const LOGS: u16 = 7;
pub const REBOOT: u16 = 8;
pub const POWEROFF: u16 = 9;
pub const HALT: u16 = 10;
pub const LIST_JSON: u16 = 11;
pub const STATUS_JSON: u16 = 12;
pub const SERVICE_STATE: u16 = 13;
pub const fn read_only(op: u16) -> bool {
    matches!(
        op,
        LIST | STATUS | LOGS | LIST_JSON | STATUS_JSON | SERVICE_STATE
    )
}
pub const REPLY: u16 = 0x8000;
pub const END: u32 = u32::MAX;
pub fn encode(out: &mut [u8], op: u16, body: &[u8]) -> Option<usize> {
    let n = HEADER.checked_add(body.len())?;
    if n > MAX || n > out.len() {
        return None;
    }
    out[..4].copy_from_slice(b"YAID");
    out[4..6].copy_from_slice(&1u16.to_le_bytes());
    out[6..8].copy_from_slice(&op.to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_le_bytes());
    out[12..n].copy_from_slice(body);
    Some(n)
}
pub fn decode(packet: &[u8]) -> Option<(u16, &[u8])> {
    if packet.len() < HEADER || packet.len() > MAX || &packet[..6] != b"YAID\x01\x00" {
        return None;
    }
    let op = u16::from_le_bytes(packet[6..8].try_into().ok()?);
    let len = u32::from_le_bytes(packet[8..12].try_into().ok()?) as usize;
    if len != packet.len() - HEADER {
        return None;
    }
    Some((op, &packet[HEADER..]))
}
pub fn cursor(body: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(body.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_length_and_header_boundary() {
        let mut bytes = [0; MAX + 1];
        let body = [0x5a; MAX - HEADER];
        for size in 0..=body.len() {
            let n = encode(&mut bytes, LOGS, &body[..size]).unwrap();
            assert_eq!(decode(&bytes[..n]), Some((LOGS, &body[..size])));
            assert!(decode(&bytes[..n - 1]).is_none());
            assert!(decode(&bytes[..n + 1]).is_none());
        }
        for pos in 0..6 {
            let n = encode(&mut bytes, LOGS, b"abc").unwrap();
            bytes[pos] ^= 0xff;
            assert!(decode(&bytes[..n]).is_none());
        }
    }
    #[test]
    fn roundtrip_and_validation() {
        let mut b = [0; MAX];
        let n = encode(&mut b, START, b"foo.service").expect("encode");
        assert_eq!(decode(&b[..n]), Some((START, &b"foo.service"[..])));
        assert_eq!(decode(&b[..n - 1]), None);
        b[4] = 2;
        assert_eq!(decode(&b[..n]), None);
        assert_eq!(encode(&mut b, LIST, &[0; MAX]), None);
        assert_eq!(cursor(&[1, 0, 0, 0]), Some(1));
        assert_eq!(cursor(&[1, 0]), None);
    }
}
