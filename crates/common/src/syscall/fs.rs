use super::*;
pub fn unlink(path: &CStr, directory: bool) -> Result<()> {
    unlink_at_raw(AT_FDCWD, path, directory)
}
pub fn unlink_at(dir: &Fd, path: &CStr, directory: bool) -> Result<()> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    unlink_at_raw(dir.raw(), path, directory)
}
fn unlink_at_raw(dir: i32, path: &CStr, directory: bool) -> Result<()> {
    decode(unsafe {
        call(
            nr::UNLINKAT,
            [
                dir as usize,
                path.as_ptr() as usize,
                if directory { AT_REMOVEDIR } else { 0 },
                0,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn chmod(path: &CStr, mode: u32) -> Result<()> {
    decode(unsafe {
        call(
            nr::FCHMODAT,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                mode as usize,
                0,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn chown(path: &CStr, uid: u32, gid: u32) -> Result<()> {
    decode(unsafe {
        call(
            nr::FCHOWNAT,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                uid as usize,
                gid as usize,
                AT_SYMLINK_NOFOLLOW,
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn rename(from: &CStr, to: &CStr) -> Result<()> {
    rename_raw(AT_FDCWD, from, to, true)
}
pub fn rename_at(dir: &Fd, from: &CStr, to: &CStr, replace: bool) -> Result<()> {
    if !single_component(from) || !single_component(to) {
        return Err(Errno::EINVAL);
    }
    rename_raw(dir.raw(), from, to, replace)
}
fn rename_raw(dir: i32, from: &CStr, to: &CStr, replace: bool) -> Result<()> {
    decode(unsafe {
        call(
            nr::RENAMEAT2,
            [
                dir as usize,
                from.as_ptr() as usize,
                dir as usize,
                to.as_ptr() as usize,
                if replace { 0 } else { RENAME_NOREPLACE },
                0,
            ],
        )
    })
    .map(|_| ())
}
pub fn chdir(path: &CStr) -> Result<()> {
    decode(unsafe { call(nr::CHDIR, [path.as_ptr() as usize, 0, 0, 0, 0, 0]) }).map(|_| ())
}
pub fn cwd(buf: &mut [u8]) -> Result<usize> {
    decode(unsafe {
        call(
            nr::GETCWD,
            [buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0, 0],
        )
    })
}
/// Create a new regular file in a pinned directory; never open a preexisting name.
pub fn create_file_at(dir: &Fd, path: &CStr) -> Result<Fd> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    let flags = O_WRONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK | O_CREAT | O_EXCL;
    let fd = Fd::from_result(unsafe {
        call(
            nr::OPENAT,
            [
                dir.raw() as usize,
                path.as_ptr() as usize,
                flags,
                0o600,
                0,
                0,
            ],
        )
    })?;
    regular_file(&fd, false)?;
    Ok(fd)
}
/// Remount the root filesystem, preserving common security and atime flags.
pub fn remount_root(readonly: bool) -> Result<()> {
    remount(c"/", readonly)
}
pub fn remount(path: &CStr, readonly: bool) -> Result<()> {
    let mut st = StatFs([0; 15]);
    decode(unsafe {
        call(
            nr::STATFS,
            [
                path.as_ptr() as usize,
                &mut st as *mut _ as usize,
                0,
                0,
                0,
                0,
            ],
        )
    })?;
    let current = st.0[10] as usize;
    let mut flags = 32 | (current & (2 | 4 | 8 | 16 | 64 | 1024 | 2048));
    if current & 4096 != 0 {
        flags |= 1 << 21;
    }
    if current & 8192 != 0 {
        flags |= 256;
    }
    if readonly {
        flags |= 1;
    }
    mount(c"none", path, c"none", flags, None)
}

pub fn symlink(target: &CStr, path: &CStr) -> Result<()> {
    decode(unsafe {
        call(
            nr::SYMLINKAT,
            [
                target.as_ptr() as usize,
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                0,
                0,
                0,
            ],
        )
    })
    .map(|_| ())
}

/// Metadata needed to preserve ordinary ownership and mode during recovery writes.
pub fn regular_metadata(fd: &Fd) -> Result<(u32, u32, u32)> {
    let mut st = Statx([0; 256]);
    decode(unsafe {
        call(
            nr::STATX,
            [
                fd.raw() as usize,
                c"".as_ptr() as usize,
                AT_EMPTY_PATH,
                0x1b,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    if st.mask() & 0x1b != 0x1b || st.mode() & S_IFMT != S_IFREG {
        return Err(Errno::EINVAL);
    }
    let uid = u32::from_ne_bytes([st.0[20], st.0[21], st.0[22], st.0[23]]);
    let gid = u32::from_ne_bytes([st.0[24], st.0[25], st.0[26], st.0[27]]);
    Ok((uid, gid, (st.mode() & 0o777) as u32))
}
pub fn set_file_metadata(fd: &Fd, uid: u32, gid: u32, mode: u32) -> Result<()> {
    decode(unsafe {
        call(
            nr::FCHOWN,
            [fd.raw() as usize, uid as usize, gid as usize, 0, 0, 0],
        )
    })?;
    decode(unsafe { call(nr::FCHMOD, [fd.raw() as usize, mode as usize, 0, 0, 0, 0]) }).map(|_| ())
}
pub fn fsync(fd: &Fd) -> Result<()> {
    decode(unsafe { call(nr::FSYNC, [fd.raw() as usize, 0, 0, 0, 0, 0]) }).map(|_| ())
}

pub fn open(path: &CStr, flags: usize) -> Result<Fd> {
    open_at_raw(AT_FDCWD, path, flags)
}
pub fn open_at(dir: &Fd, path: &CStr, flags: usize) -> Result<Fd> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    open_at_raw(dir.raw(), path, flags)
}
fn single_component(path: &CStr) -> bool {
    let b = path.to_bytes();
    !b.is_empty() && !b.contains(&b'/') && !matches!(b, b"." | b"..")
}
fn open_at_raw(dir: i32, path: &CStr, flags: usize) -> Result<Fd> {
    // No creating opens are supported by this wrapper.
    if flags & !(O_RDWR | O_WRONLY | O_NOCTTY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW | O_DIRECTORY)
        != 0
        || flags & 3 == 3
    {
        return Err(Errno::EINVAL);
    }
    // SAFETY: CStr guarantees NUL termination; mode is zero.
    Fd::from_result(unsafe {
        call(
            nr::OPENAT,
            [dir as usize, path.as_ptr() as usize, flags, 0, 0, 0],
        )
    })
}

pub fn mkdir(path: &CStr, mode: u32) -> Result<()> {
    mkdir_at_raw(AT_FDCWD, path, mode)
}
pub fn mkdir_at(dir: &Fd, path: &CStr, mode: u32) -> Result<()> {
    if !single_component(path) {
        return Err(Errno::EINVAL);
    }
    mkdir_at_raw(dir.raw(), path, mode)
}
fn mkdir_at_raw(dir: i32, path: &CStr, mode: u32) -> Result<()> {
    // SAFETY: path is a NUL-terminated string valid for the duration of the call.
    decode(unsafe {
        call(
            nr::MKDIRAT,
            [dir as usize, path.as_ptr() as usize, mode as usize, 0, 0, 0],
        )
    })
    .map(|_| ())
}

pub struct Directory {
    pub mount_id: u64,
}
pub fn directory(path: &CStr) -> Result<Directory> {
    path_mount(path, true)
}
pub fn mount_id(path: &CStr) -> Result<u64> {
    path_mount(path, false).map(|d| d.mount_id)
}
fn path_mount(path: &CStr, directory_only: bool) -> Result<Directory> {
    let mut result = Statx([0; 256]);
    // SAFETY: path is NUL terminated; result is correctly sized and aligned.
    decode(unsafe {
        call(
            nr::STATX,
            [
                AT_FDCWD as usize,
                path.as_ptr() as usize,
                AT_SYMLINK_NOFOLLOW,
                (STATX_TYPE | STATX_MNT_ID) as usize,
                &mut result as *mut Statx as usize,
                0,
            ],
        )
    })?;
    if result.mask() & (STATX_TYPE | STATX_MNT_ID) != STATX_TYPE | STATX_MNT_ID {
        return Err(Errno::EOPNOTSUPP);
    }
    if directory_only && result.mode() & S_IFMT != S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    Ok(Directory {
        mount_id: result.mount_id(),
    })
}
pub fn filesystem_type(path: &CStr) -> Result<i64> {
    let mut result = StatFs([0; 15]);
    // SAFETY: path is NUL terminated; result matches x86-64 kernel statfs.
    decode(unsafe {
        call(
            nr::STATFS,
            [
                path.as_ptr() as usize,
                &mut result as *mut StatFs as usize,
                0,
                0,
                0,
                0,
            ],
        )
    })?;
    Ok(result.0[0])
}
pub fn mount(
    source: &CStr,
    target: &CStr,
    kind: &CStr,
    flags: usize,
    data: Option<&CStr>,
) -> Result<()> {
    // SAFETY: all string arguments are NUL terminated; optional data is either
    // a valid filesystem option string or NULL. This wrapper handles only
    // the string-valued mount interfaces used by essential pseudo-filesystems.
    decode(unsafe {
        call(
            nr::MOUNT,
            [
                source.as_ptr() as usize,
                target.as_ptr() as usize,
                kind.as_ptr() as usize,
                flags,
                data.map_or(0, |s| s.as_ptr() as usize),
                0,
            ],
        )
    })
    .map(|_| ())
}

pub fn file_identity(fd: &Fd) -> Result<(u64, u64, u32)> {
    let mut st = Statx([0; 256]);
    let mask = 0x1104; // STATX_MNT_ID | STATX_INO | STATX_NLINK
    // SAFETY: exact statx buffer, empty path and valid descriptor.
    decode(unsafe {
        call(
            nr::STATX,
            [
                fd.raw() as usize,
                c"".as_ptr() as usize,
                AT_EMPTY_PATH,
                mask,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    if st.mask() as usize & mask != mask {
        return Err(Errno::EIO);
    }
    let ino = u64::from_ne_bytes(st.0[32..40].try_into().map_err(|_| Errno::EIO)?);
    let mount = u64::from_ne_bytes(st.0[144..152].try_into().map_err(|_| Errno::EIO)?);
    let links = u32::from_ne_bytes(st.0[16..20].try_into().map_err(|_| Errno::EIO)?);
    Ok((mount, ino, links))
}
pub fn getdents(fd: &Fd, bytes: &mut [u8]) -> Result<usize> {
    // SAFETY: the slice is writable and the kernel receives its exact length.
    decode(unsafe {
        call(
            nr::GETDENTS64,
            [
                fd.raw() as usize,
                bytes.as_mut_ptr() as usize,
                bytes.len(),
                0,
                0,
                0,
            ],
        )
    })
}

/// Check the opened file, not a separately resolved pathname. Configuration
/// and PID files are regular files; special files must not be read as config.
pub fn regular_file(fd: &Fd, trusted: bool) -> Result<()> {
    check_file_type(fd, S_IFREG, trusted)
}
pub fn trusted_directory(fd: &Fd) -> Result<()> {
    check_file_type(fd, S_IFDIR, true)
}
fn check_file_type(fd: &Fd, kind: u16, trusted: bool) -> Result<()> {
    let mut st = Statx([0; 256]);
    // SAFETY: empty C string and native statx buffer, valid for the call.
    decode(unsafe {
        call(
            nr::STATX,
            [
                fd.raw() as usize,
                c"".as_ptr() as usize,
                AT_EMPTY_PATH,
                0x0b,
                &mut st as *mut _ as usize,
                0,
            ],
        )
    })?;
    let uid = u32::from_ne_bytes([st.0[20], st.0[21], st.0[22], st.0[23]]);
    if st.mask() & 0x0b != 0x0b
        || st.mode() & S_IFMT != kind
        || (trusted && (uid != 0 || st.mode() & 0o022 != 0))
    {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// Open a file within an already opened directory. No symlink traversal or
/// escape is permitted. For PID files, also prohibit nested mounts (e.g. FUSE).
pub fn open_beneath(dir: &Fd, path: &CStr, same_mount: bool) -> Result<Fd> {
    if path.to_bytes().is_empty() || path.to_bytes().starts_with(b"/") {
        return Err(Errno::EINVAL);
    }
    // struct open_how: flags, mode, resolve, each native u64.
    let how = [
        (O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK) as u64,
        0,
        0x08 | 0x04 | if same_mount { 0x01 } else { 0 },
    ];
    // SAFETY: valid directory descriptor, NUL-terminated relative path,
    // and exact open_how layout. No creation flags.
    Fd::from_result(unsafe {
        call(
            nr::OPENAT2,
            [
                dir.raw() as usize,
                path.as_ptr() as usize,
                how.as_ptr() as usize,
                24,
                0,
                0,
            ],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_replacement_follows_open_directory() {
        extern crate std;
        use std::{ffi::CString, fs, os::unix::ffi::OsStrExt};
        let base = std::env::temp_dir().join(std::format!("yaid-relative-{}", getpid()));
        fs::create_dir(&base).unwrap();
        let original = base.join("original");
        let moved = base.join("moved");
        fs::create_dir(&original).unwrap();
        let path = CString::new(original.as_os_str().as_bytes()).unwrap();
        let dir = open(&path, O_RDONLY | O_DIRECTORY | O_CLOEXEC).unwrap();
        fs::rename(&original, &moved).unwrap();
        fs::create_dir(&original).unwrap();
        let fd = create_file_at(&dir, c"temp").unwrap();
        write_all(fd.raw(), b"data").unwrap();
        rename_at(&dir, c"temp", c"file", false).unwrap();
        assert_eq!(fs::read(moved.join("file")).unwrap(), b"data");
        assert!(!original.join("file").exists());
        assert_eq!(create_file_at(&dir, c"file").unwrap_err(), Errno::EEXIST);
        let fd2 = create_file_at(&dir, c"temp").unwrap();
        assert_eq!(rename_at(&dir, c"temp", c"file", false), Err(Errno::EEXIST));
        drop(fd2);
        drop(fd);
        fs::remove_dir_all(&base).unwrap();
    }
}
