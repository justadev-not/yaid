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
                if directory { 0x200 } else { 0 },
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
                usize::from(!replace),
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
    let flags = O_WRONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK | 0x40 | 0x80;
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
