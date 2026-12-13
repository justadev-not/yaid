use super::*;
pub fn read_raw(fd: i32, data: &mut [u8]) -> Result<usize> {
    decode(unsafe {
        call(
            nr::READ,
            [fd as usize, data.as_mut_ptr() as usize, data.len(), 0, 0, 0],
        )
    })
}
pub fn write_all(fd: i32, mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        match write(fd, data) {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => data = &data[n..],
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Anonymous, close-on-exec scratch file. Its contents are bounded by the caller.
pub fn memory_file() -> Result<Fd> {
    Fd::from_result(unsafe {
        call(
            nr::MEMFD_CREATE,
            [c"yaid-config".as_ptr() as usize, 1, 0, 0, 0, 0],
        )
    })
}
pub fn rewind(fd: &Fd) -> Result<()> {
    decode(unsafe { call(nr::LSEEK, [fd.raw() as usize, 0, 0, 0, 0, 0]) }).map(|_| ())
}
pub fn read_exact(fd: &Fd, mut data: &mut [u8]) -> Result<()> {
    while !data.is_empty() {
        match read(fd, data) {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => data = &mut data[n..],
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
/// Close inherited descriptors in an internal child, except the scratch fd.
/// # Safety
/// Inherited descriptor owners, except `keep`, must never be used or dropped afterward.
pub unsafe fn close_worker_except(keep: &Fd) -> Result<()> {
    let fd = keep.raw() as usize;
    if fd < 3 {
        return Err(Errno::EINVAL);
    }
    if fd > 3 {
        decode(unsafe { call(nr::CLOSE_RANGE, [3, fd - 1, 0, 0, 0, 0]) })?;
    }
    decode(unsafe { call(nr::CLOSE_RANGE, [fd + 1, u32::MAX as usize, 0, 0, 0, 0]) }).map(|_| ())
}

/// Read a bounded regular or procfs file. An exact fit is accepted only at EOF.
/// Kernel records are bytes, not necessarily UTF-8.
pub fn read_regular_bytes<'a>(fd: &Fd, buffer: &'a mut [u8], trusted: bool) -> Result<&'a [u8]> {
    regular_file(fd, trusted)?;
    let mut used = 0;
    loop {
        if used == buffer.len() {
            let mut extra = [0u8; 1];
            match read(fd, &mut extra) {
                Ok(0) => break,
                Ok(_) => return Err(Errno::EFBIG),
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
        }
        match read(fd, &mut buffer[used..]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(&buffer[..used])
}

pub fn read_file_bytes<'a>(path: &CStr, buffer: &'a mut [u8]) -> Result<&'a [u8]> {
    let fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)?;
    read_regular_bytes(&fd, buffer, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_binary_read() {
        let fd = memory_file().unwrap();
        write_all(fd.raw(), b"a\xff\0").unwrap();
        rewind(&fd).unwrap();
        assert_eq!(
            read_regular_bytes(&fd, &mut [0; 3], false).unwrap(),
            b"a\xff\0"
        );
        rewind(&fd).unwrap();
        assert_eq!(
            read_regular_bytes(&fd, &mut [0; 2], false),
            Err(Errno::EFBIG)
        );
    }
}
