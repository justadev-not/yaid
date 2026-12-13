//! Parsers for variable-length records returned by Linux.
use crate::syscall::{Errno, Result};
use core::ffi::CStr;

pub const DT_DIR: u8 = 4;

pub struct DirEntry<'a> {
    pub kind: u8,
    pub name: &'a CStr,
}

/// The kernel fills a batch of linux_dirent64 records. Fail closed on a malformed batch.
pub fn directory_entries(mut bytes: &[u8]) -> impl Iterator<Item = Result<DirEntry<'_>>> {
    core::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let entry = (|| {
            let header = bytes.get(..20).ok_or(Errno::EIO)?;
            let len = u16::from_ne_bytes([header[16], header[17]]) as usize;
            if len < 20 {
                return Err(Errno::EIO);
            }
            let record = bytes.get(..len).ok_or(Errno::EIO)?;
            let name = CStr::from_bytes_until_nul(&record[19..]).map_err(|_| Errno::EIO)?;
            if name.to_bytes().is_empty() {
                return Err(Errno::EIO);
            }
            bytes = &bytes[len..];
            Ok(DirEntry {
                kind: header[18],
                name,
            })
        })();
        if entry.is_err() {
            bytes = &[];
        }
        Some(entry)
    })
}

/// Fields starting at field 3 (state). The comm field can contain ')' and spaces.
pub fn proc_stat_fields(stat: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    let close = stat.iter().rposition(|&b| b == b')').ok_or(Errno::EIO)?;
    Ok(stat[close + 1..]
        .split(|b| b.is_ascii_whitespace())
        .filter(|v| !v.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_batch() {
        let mut record = [0; 24];
        record[16..18].copy_from_slice(&24u16.to_ne_bytes());
        record[18] = DT_DIR;
        record[19..23].copy_from_slice(b"foo\0");
        let entry = directory_entries(&record).next().unwrap().unwrap();
        assert_eq!(entry.name.to_bytes(), b"foo");
        assert_eq!(entry.kind, DT_DIR);
        for n in 1..24 {
            assert!(directory_entries(&record[..n]).next().unwrap().is_err());
        }
        record[19..].fill(b'x');
        assert!(directory_entries(&record).next().unwrap().is_err());
    }
    #[test]
    fn malformed_record_stops_batch_without_resynchronizing() {
        let mut valid = [0u8; 24];
        valid[16..18].copy_from_slice(&24u16.to_ne_bytes());
        valid[18] = DT_DIR;
        valid[19..24].copy_from_slice(b"name\0");
        for len in [0u16, 1, 19, 49, u16::MAX] {
            let mut batch = [0u8; 72];
            batch[..24].copy_from_slice(&valid);
            batch[24..48].copy_from_slice(&valid);
            batch[48..].copy_from_slice(&valid);
            batch[40..42].copy_from_slice(&len.to_ne_bytes());
            let mut entries = directory_entries(&batch);
            assert_eq!(entries.next().unwrap().unwrap().name.to_bytes(), b"name");
            assert!(entries.next().unwrap().is_err());
            assert!(entries.next().is_none());
        }
        valid[19] = 0;
        let mut entries = directory_entries(&valid);
        assert!(entries.next().unwrap().is_err());
        assert!(entries.next().is_none());
    }
    #[test]
    fn proc_comm_can_contain_parentheses() {
        let mut fields = proc_stat_fields(b"123 (one ) \xff two) S 1 2 3").unwrap();
        assert_eq!(fields.next(), Some(b"S".as_slice()));
        assert_eq!(fields.nth(2), Some(b"3".as_slice()));
        assert!(proc_stat_fields(b"broken").is_err());
    }
}
