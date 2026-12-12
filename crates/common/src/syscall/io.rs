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
