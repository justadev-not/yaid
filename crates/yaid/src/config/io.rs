//! Trusted configuration reads and the reload snapshot format.
use super::*;
use yaid_common::{abi::*, syscall};

pub fn read_file<'a>(path: &CStr, buffer: &'a mut [u8], trusted: bool) -> Result<&'a str, Errno> {
    let fd = syscall::open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)?;
    read_open_file(&fd, buffer, trusted)
}
pub(crate) fn read_open_file<'a>(
    fd: &syscall::Fd,
    buffer: &'a mut [u8],
    trusted: bool,
) -> Result<&'a str, Errno> {
    let bytes = syscall::read_regular_bytes(fd, buffer, trusted)?;
    let text = str::from_utf8(bytes).map_err(|_| Errno::EINVAL)?;
    if text.as_bytes().contains(&0) {
        return Err(Errno::EINVAL);
    }
    Ok(text)
}

// The same serialized size budget applies to initial reads and reloads.
pub(super) fn account_definition(total: &mut usize, name: usize, len: usize) -> Result<(), Errno> {
    *total = total
        .checked_add(8)
        .and_then(|n| n.checked_add(name))
        .and_then(|n| n.checked_add(len))
        .ok_or(Errno::E2BIG)?;
    if *total > limits::CONFIG_SNAPSHOT_BYTES {
        return Err(Errno::E2BIG);
    }
    Ok(())
}
fn scan_files(
    directory: &CStr,
    mut visit: impl FnMut(&str, Result<&str, Errno>) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut data = [0u8; limits::CONFIG_BYTES];
    let mut total = 0;
    let base = syscall::open(directory, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)?;
    syscall::trusted_directory(&base)?;
    let global = match syscall::open_beneath(&base, c"yaid.conf", false) {
        Ok(fd) => read_open_file(&fd, &mut data, true),
        Err(e) => Err(e),
    };
    match global {
        Ok(text) => {
            account_definition(&mut total, 0, text.len())?;
            visit("", Ok(text))?;
        }
        Err(Errno::ENOENT) => {}
        Err(e) => return Err(e),
    }
    let dir = syscall::open_at(
        &base,
        c"services",
        O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
    )?;
    syscall::trusted_directory(&dir)?;
    let mut entries = [0u8; 4096];
    let mut scanned = 0;
    let mut definitions = 0;
    loop {
        let count = match syscall::getdents(&dir, &mut entries) {
            Err(Errno::EINTR) => continue,
            other => other?,
        };
        if count == 0 {
            break;
        }
        for entry in yaid_common::kernel_records::directory_entries(&entries[..count]) {
            let entry = entry?;
            scanned += 1;
            if scanned > limits::DIRECTORY_ENTRIES {
                return Err(Errno::E2BIG);
            }
            let Ok(name) = entry.name.to_str() else {
                continue;
            };
            if !valid_name(name) {
                continue;
            }
            definitions += 1;
            if definitions > limits::SERVICES {
                return Err(Errno::E2BIG);
            }
            let mut path = [0u8; limits::NAME_BYTES + 1];
            path[..name.len()].copy_from_slice(name.as_bytes());
            let path = CStr::from_bytes_until_nul(&path).map_err(|_| Errno::EINVAL)?;
            let read = match syscall::open_beneath(&dir, path, false) {
                Ok(fd) => read_open_file(&fd, &mut data, true),
                Err(e) => Err(e),
            };
            if let Ok(text) = read {
                account_definition(&mut total, name.len(), text.len())?;
            }
            visit(name, read)?;
        }
    }
    Ok(())
}
fn initialize_config(config: &mut Config) -> Result<(), Errno> {
    config.reset();
    config.target = config.store("default.target").map_err(|_| Errno::EINVAL)?;
    Ok(())
}
pub fn load(config: &mut Config, log: &Logger) -> Result<(), Errno> {
    initialize_config(config)?;
    let loaded = scan_files(c"/etc/yaid", |name, data| {
        if name.is_empty() {
            if let Err(e) = parse_global(config, data?) {
                log.error(format_args!("yaid.conf: {e}"));
                return Err(Errno::EINVAL);
            }
        } else {
            match data {
                Ok(text) => {
                    if let Err(e) = parse_service(config, name, text) {
                        log.error(format_args!("{name}: {e}"));
                        if e.reason == "string capacity" {
                            return Err(Errno::E2BIG);
                        }
                    }
                }
                Err(e) => log.error(format_args!("{name}: read failed: {e}")),
            }
        }
        Ok(())
    });
    if loaded == Err(Errno::E2BIG) {
        log.error(format_args!(
            "Configuration capacity exceeded (definitions, entries, strings or snapshot bytes)"
        ));
    }
    loaded?;
    finalize(config, log);
    validate_handover(config, log)
}
/// Only the worker touches the persistent configuration directory on reload.
/// The snapshot consists of length-prefixed UTF-8 filenames and file bytes.
/// No native Rust representation crosses the process boundary.
pub fn snapshot(fd: &syscall::Fd) -> Result<(), Errno> {
    snapshot_from(fd, c"/etc/yaid")
}
/// Offline validation may select a different directory with the same trust checks.
pub fn snapshot_from(fd: &syscall::Fd, directory: &CStr) -> Result<(), Errno> {
    scan_files(directory, |name, data| {
        let data = data?;
        syscall::write_all(fd.raw(), &(name.len() as u32).to_le_bytes())?;
        syscall::write_all(fd.raw(), &(data.len() as u32).to_le_bytes())?;
        syscall::write_all(fd.raw(), name.as_bytes())?;
        syscall::write_all(fd.raw(), data.as_bytes())?;
        Ok(())
    })?;
    // Explicit end marker; partial snapshots cannot be accepted.
    syscall::write_all(fd.raw(), &u32::MAX.to_le_bytes())
}
pub fn load_snapshot(config: &mut Config, log: &Logger, fd: &syscall::Fd) -> Result<(), Errno> {
    initialize_config(config)?;
    syscall::rewind(fd)?;
    let mut data = [0u8; limits::CONFIG_BYTES];
    let mut name = [0u8; limits::NAME_BYTES];
    let mut word = [0u8; 4];
    let mut total = 0usize;
    let mut global = false;
    loop {
        syscall::read_exact(fd, &mut word)?;
        let n = u32::from_le_bytes(word);
        if n == u32::MAX {
            break;
        }
        let n = n as usize;
        syscall::read_exact(fd, &mut word)?;
        let len = u32::from_le_bytes(word) as usize;
        if n > name.len() || len > data.len() {
            return Err(Errno::E2BIG);
        }
        account_definition(&mut total, n, len)?;
        syscall::read_exact(fd, &mut name[..n])?;
        syscall::read_exact(fd, &mut data[..len])?;
        let name = str::from_utf8(&name[..n]).map_err(|_| Errno::EINVAL)?;
        let text = str::from_utf8(&data[..len]).map_err(|_| Errno::EINVAL)?;
        if text.as_bytes().contains(&0) {
            return Err(Errno::EINVAL);
        }
        if n == 0 {
            if global || config.count != 0 {
                return Err(Errno::EINVAL);
            }
            global = true;
            if let Err(e) = parse_global(config, text) {
                log.error(format_args!("yaid.conf: {e}"));
                return Err(Errno::EINVAL);
            }
        } else if let Err(e) = parse_service(config, name, text) {
            log.error(format_args!("{name}: {e}"));
            return Err(Errno::EINVAL);
        }
    }
    if syscall::read(fd, &mut word)? != 0 {
        return Err(Errno::EINVAL);
    }
    finalize(config, log);
    validate_handover(config, log)
}
