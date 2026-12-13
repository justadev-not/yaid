use super::*;
fn unix_address(path: &CStr) -> Result<([u8; 110], usize)> {
    let bytes = path.to_bytes_with_nul();
    if bytes.len() > 108 {
        return Err(Errno::EINVAL);
    }
    let mut addr = [0; 110];
    addr[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    addr[2..2 + bytes.len()].copy_from_slice(bytes);
    Ok((addr, bytes.len() + 2))
}
pub fn control_listener(path: &CStr) -> Result<Fd> {
    let (addr, len) = unix_address(path)?;
    let fd = Fd::from_result(unsafe {
        call(
            nr::SOCKET,
            [AF_UNIX, SOCK_SEQPACKET | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0],
        )
    })?;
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
    let fd = Fd::from_result(unsafe {
        call(
            nr::SOCKET,
            [AF_UNIX, SOCK_SEQPACKET | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0],
        )
    })?;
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
                SOL_SOCKET as usize,
                SO_PEERCRED,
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
                MSG_NOSIGNAL,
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
                MSG_CMSG_CLOEXEC,
                0,
                0,
                0,
            ],
        )
    })?;
    if n > bytes.len() || msg.flags & (MSG_TRUNC | MSG_CTRUNC) != 0 {
        return Err(Errno(90));
    }
    Ok(n)
}
pub fn wait_readable(fd: &Fd, timeout: i32) -> Result<bool> {
    wait_socket(fd, timeout, POLLIN)
}
pub fn wait_writable(fd: &Fd, timeout: i32) -> Result<bool> {
    wait_socket(fd, timeout, POLLOUT)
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

/// Bind a readiness socket to a kernel-allocated abstract address. Linux
/// autobind (a sockaddr containing only AF_UNIX) returns five hex digits.
/// The returned name uses the conventional '@' spelling for NOTIFY_SOCKET.
pub fn notify_socket() -> Result<(Fd, [u8; 7])> {
    let fd = Fd::from_result(unsafe {
        call(
            nr::SOCKET,
            [AF_UNIX, SOCK_DGRAM | O_NONBLOCK | O_CLOEXEC, 0, 0, 0, 0],
        )
    })?;
    let family = AF_UNIX as u16;
    let one = 1i32;
    let mut address = [0u8; 110];
    let mut length = address.len() as u32;
    // SAFETY: all socket arguments point to correctly sized live storage.
    unsafe {
        decode(call(
            nr::BIND,
            [fd.raw() as usize, &family as *const _ as usize, 2, 0, 0, 0],
        ))?;
        decode(call(
            nr::SETSOCKOPT,
            [
                fd.raw() as usize,
                SOL_SOCKET as usize,
                SO_PASSCRED,
                &one as *const _ as usize,
                4,
                0,
            ],
        ))?;
        decode(call(
            nr::GETSOCKNAME,
            [
                fd.raw() as usize,
                address.as_mut_ptr() as usize,
                &mut length as *mut _ as usize,
                0,
                0,
                0,
            ],
        ))?;
    }
    if length != 8
        || address[..2] != family.to_ne_bytes()
        || address[2] != 0
        || !address[3..8].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(Errno::EIO);
    }
    let mut name = *b"@00000\0";
    name[1..6].copy_from_slice(&address[3..8]);
    Ok((fd, name))
}

/// Datagram credentials are supplied by the kernel for each message. Reject
/// truncation and ancillary data other than the single credentials record.
pub fn recv_notify(fd: &Fd, bytes: &mut [u8]) -> Result<(usize, i32, u32)> {
    let iov = IoVec {
        base: bytes.as_mut_ptr() as usize,
        len: bytes.len(),
    };
    let mut control = [0u64; 4]; // CMSG_SPACE(sizeof(ucred)) = 32
    let mut msg = MsgHdr {
        name: 0,
        namelen: 0,
        pad: 0,
        iov: &iov as *const _ as usize,
        iovlen: 1,
        control: control.as_mut_ptr() as usize,
        controllen: 32,
        flags: 0,
        pad2: 0,
    };
    // SAFETY: kernel receives valid iovec/control storage. MSG_CMSG_CLOEXEC
    // is defense in depth; no SCM_RIGHTS are accepted by this receiver.
    let n = decode(unsafe {
        call(
            nr::RECVMSG,
            [
                fd.raw() as usize,
                &mut msg as *mut _ as usize,
                MSG_CMSG_CLOEXEC,
                0,
                0,
                0,
            ],
        )
    })?;
    // A malicious sender may attach SCM_RIGHTS: close any installed fds before
    // rejecting. The small buffer bounds the number that can be delivered.
    let mut raw = [0u8; 32];
    for (i, word) in control.iter().enumerate() {
        raw[i * 8..i * 8 + 8].copy_from_slice(&word.to_ne_bytes());
    }
    let mut offset = 0;
    let mut creds = None;
    let mut invalid = msg.flags & (MSG_TRUNC | MSG_CTRUNC) != 0 || n > bytes.len();
    while offset + 16 <= msg.controllen.min(32) {
        let length = usize::from_ne_bytes(
            raw[offset..offset + 8]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        if length < 16 || offset + length > msg.controllen.min(32) {
            invalid = true;
            break;
        }
        let level = i32::from_ne_bytes(
            raw[offset + 8..offset + 12]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        let kind = i32::from_ne_bytes(
            raw[offset + 12..offset + 16]
                .try_into()
                .map_err(|_| Errno::EINVAL)?,
        );
        if level == SOL_SOCKET && kind == SCM_RIGHTS {
            for chunk in raw[offset + 16..offset + length].chunks_exact(4) {
                let received = i32::from_ne_bytes(chunk.try_into().map_err(|_| Errno::EINVAL)?);
                if received >= 0 {
                    drop(Fd(received));
                }
            }
            invalid = true;
        } else if level == SOL_SOCKET && kind == SCM_CREDENTIALS && length == 28 && creds.is_none()
        {
            let pid = i32::from_ne_bytes(
                raw[offset + 16..offset + 20]
                    .try_into()
                    .map_err(|_| Errno::EINVAL)?,
            );
            let uid = u32::from_ne_bytes(
                raw[offset + 20..offset + 24]
                    .try_into()
                    .map_err(|_| Errno::EINVAL)?,
            );
            creds = Some((pid, uid));
        } else {
            invalid = true;
        }
        offset += (length + 7) & !7;
    }
    if invalid {
        return Err(Errno::EINVAL);
    }
    let (pid, uid) = creds.ok_or(Errno::EINVAL)?;
    Ok((n, pid, uid))
}
