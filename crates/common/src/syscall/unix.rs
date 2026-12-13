use super::*;
fn unix_address(path: &CStr) -> Result<([u8; 110], usize)> {
    let bytes = path.to_bytes_with_nul();
    if bytes.len() > 108 {
        return Err(Errno::EINVAL);
    }
    let mut addr = [0; 110];
    addr[..2].copy_from_slice(&1u16.to_ne_bytes());
    addr[2..2 + bytes.len()].copy_from_slice(bytes);
    Ok((addr, bytes.len() + 2))
}
pub fn control_listener(path: &CStr) -> Result<Fd> {
    let (addr, len) = unix_address(path)?;
    let fd =
        Fd::from_result(unsafe { call(nr::SOCKET, [1, 5 | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0]) })?;
    unsafe {
        decode(call(
            nr::BIND,
            [fd.raw() as usize, addr.as_ptr() as usize, len, 0, 0, 0],
        ))?;
        decode(call(nr::LISTEN, [fd.raw() as usize, 32, 0, 0, 0, 0]))?;
    }
    Ok(fd)
}
pub fn control_connect(path: &CStr) -> Result<Fd> {
    let (addr, len) = unix_address(path)?;
    let fd =
        Fd::from_result(unsafe { call(nr::SOCKET, [1, 5 | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0]) })?;
    decode(unsafe {
        call(
            nr::CONNECT,
            [fd.raw() as usize, addr.as_ptr() as usize, len, 0, 0, 0],
        )
    })?;
    Ok(fd)
}
pub fn accept(fd: &Fd) -> Result<Fd> {
    Fd::from_result(unsafe {
        call(
            nr::ACCEPT4,
            [fd.raw() as usize, 0, 0, O_CLOEXEC | O_NONBLOCK, 0, 0],
        )
    })
}
pub fn peer_uid(fd: &Fd) -> Result<u32> {
    let mut creds = [0u32; 3];
    let mut len = 12u32;
    decode(unsafe {
        call(
            nr::GETSOCKOPT,
            [
                fd.raw() as usize,
                1,
                17,
                creds.as_mut_ptr() as usize,
                &mut len as *mut _ as usize,
                0,
            ],
        )
    })?;
    if len != 12 {
        return Err(Errno::EIO);
    }
    Ok(creds[1])
}
pub fn send_packet(fd: &Fd, bytes: &[u8]) -> Result<()> {
    let n = decode(unsafe {
        call(
            nr::SENDTO,
            [
                fd.raw() as usize,
                bytes.as_ptr() as usize,
                bytes.len(),
                0x4000,
                0,
                0,
            ],
        )
    })?;
    if n != bytes.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}
pub fn recv_packet(fd: &Fd, bytes: &mut [u8]) -> Result<usize> {
    // recvmsg exposes truncation explicitly. No ancillary buffer is supplied;
    // Linux discards/ closes any received descriptor rights, and sets CTRUNC.
    let iov = IoVec {
        base: bytes.as_mut_ptr() as usize,
        len: bytes.len(),
    };
    let mut msg = MsgHdr {
        name: 0,
        namelen: 0,
        pad: 0,
        iov: &iov as *const _ as usize,
        iovlen: 1,
        control: 0,
        controllen: 0,
        flags: 0,
        pad2: 0,
    };
    let n = decode(unsafe {
        call(
            nr::RECVMSG,
            [
                fd.raw() as usize,
                &mut msg as *mut _ as usize,
                0x40000000,
                0,
                0,
                0,
            ],
        )
    })?;
    if n > bytes.len() || msg.flags & (0x20 | 0x08) != 0 {
        return Err(Errno(90));
    }
    Ok(n)
}
pub fn wait_readable(fd: &Fd, timeout: i32) -> Result<bool> {
    wait_socket(fd, timeout, 1)
}
pub fn wait_writable(fd: &Fd, timeout: i32) -> Result<bool> {
    wait_socket(fd, timeout, 4)
}
fn wait_socket(fd: &Fd, timeout: i32, events: i16) -> Result<bool> {
    #[repr(C)]
    struct Poll {
        fd: i32,
        events: i16,
        returned: i16,
    }
    let mut p = Poll {
        fd: fd.raw(),
        events,
        returned: 0,
    };
    let mut time = Timespec {
        sec: i64::from(timeout.max(0)) / 1000,
        nsec: (i64::from(timeout.max(0)) % 1000) * 1_000_000,
    };
    let ptr = if timeout < 0 {
        0
    } else {
        &mut time as *mut _ as usize
    };
    decode(unsafe { call(nr::PPOLL, [&mut p as *mut _ as usize, 1, ptr, 0, 0, 0]) }).map(|n| n != 0)
}

/// Remove only a stale Unix socket in the trusted runtime directory.
pub fn unlink_socket(path: &CStr) -> Result<()> {
    let mut st = Statx([0; 256]);
    decode(unsafe {
        call(
            nr::STATX,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                AT_SYMLINK_NOFOLLOW,
                STATX_TYPE as usize,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    if st.mask() & STATX_TYPE == 0 || st.mode() & S_IFMT != 0o140000 {
        return Err(Errno::EINVAL);
    }
    unlink(path, false)
}
