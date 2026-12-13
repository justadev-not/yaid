//! Essential virtual filesystems only; no fstab, networking or device manager.
use crate::logging::Logger;
use core::{ffi::CStr, fmt::Write};
use yaid_common::fixed::TextBuffer;
use yaid_common::{
    abi::*,
    syscall::{self, Errno, Result},
};

struct MountSpec {
    path: &'static CStr,
    parent: &'static CStr,
    kind: &'static CStr,
    magic: i64,
    flags: usize,
    options: Option<&'static CStr>,
}
const MOUNTS: [MountSpec; 6] = [
    MountSpec {
        path: c"/dev",
        parent: c"/",
        kind: c"devtmpfs",
        magic: TMPFS_MAGIC,
        flags: MS_NOSUID,
        options: None,
    },
    MountSpec {
        path: c"/proc",
        parent: c"/",
        kind: c"proc",
        magic: PROC_SUPER_MAGIC,
        flags: MS_NOSUID | MS_NODEV | MS_NOEXEC,
        options: None,
    },
    MountSpec {
        path: c"/sys",
        parent: c"/",
        kind: c"sysfs",
        magic: SYSFS_MAGIC,
        flags: MS_NOSUID | MS_NODEV | MS_NOEXEC,
        options: None,
    },
    MountSpec {
        path: c"/run",
        parent: c"/",
        kind: c"tmpfs",
        magic: TMPFS_MAGIC,
        flags: MS_NOSUID | MS_NODEV,
        options: Some(c"mode=0755"),
    },
    MountSpec {
        path: c"/dev/pts",
        parent: c"/dev",
        kind: c"devpts",
        magic: 0x1cd1,
        flags: MS_NOSUID | MS_NOEXEC,
        options: Some(c"mode=0620,gid=5,ptmxmode=0666"),
    },
    MountSpec {
        path: c"/dev/shm",
        parent: c"/dev",
        kind: c"tmpfs",
        magic: TMPFS_MAGIC,
        flags: MS_NOSUID | MS_NODEV,
        options: Some(c"mode=1777"),
    },
];

#[derive(Clone, Copy)]
enum MountResult {
    Existing,
    Mounted,
}
fn valid_fs(spec: &MountSpec, magic: i64) -> bool {
    magic == spec.magic || (spec.path == c"/dev" && magic == RAMFS_MAGIC)
}
fn ensure_mount(spec: &MountSpec, options: Option<&CStr>) -> Result<MountResult> {
    let root = syscall::directory(spec.parent)?;
    let target = match syscall::directory(spec.path) {
        Ok(target) => target,
        Err(Errno::ENOENT) => {
            match syscall::mkdir(spec.path, 0o755) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(error) => return Err(error),
            }
            syscall::directory(spec.path)?
        }
        Err(error) => return Err(error),
    };
    if root.mount_id != target.mount_id {
        // Never stack a new mount over an unexpected existing filesystem.
        if valid_fs(spec, syscall::filesystem_type(spec.path)?) {
            return Ok(MountResult::Existing);
        }
        return Err(Errno::EINVAL);
    }
    syscall::mount(spec.kind, spec.path, spec.kind, spec.flags, options)?;
    // Verify the actual resulting mount, rather than assuming success.
    if syscall::directory(spec.path)?.mount_id == root.mount_id
        || !valid_fs(spec, syscall::filesystem_type(spec.path)?)
    {
        return Err(Errno::EIO);
    }
    Ok(MountResult::Mounted)
}

pub struct BootResult {
    pub degraded: bool,
    pub standard_ready: bool,
}
pub fn initialize(log: &mut Logger) -> BootResult {
    let mut degraded = false;
    let mut standard_ready = false;
    // /dev comes first so later messages can use the actual console and kmsg.
    for (index, spec) in MOUNTS.iter().enumerate() {
        let mut devpts = TextBuffer::<80>::new();
        let options = if spec.path == c"/dev/pts" {
            if let Some(gid) = devpts_gid(log) {
                let _ = write!(devpts, "mode=0620,gid={gid},ptmxmode=0666\0");
                CStr::from_bytes_with_nul(devpts.as_bytes())
                    .ok()
                    .or(spec.options)
            } else {
                spec.options
            }
        } else {
            spec.options
        };
        let result = ensure_mount(spec, options);
        if index == 0 {
            // SAFETY: early boot, before opening persistent descriptors.
            if let Err(error) = unsafe { syscall::install_console() } {
                log.warn(format_args!("console attachment failed: {error}"));
                degraded = true;
            }
            match syscall::ensure_standard() {
                Ok(()) => standard_ready = true,
                Err(error) => {
                    log.error(format_args!("Standard descriptors unavailable: {error}"));
                    degraded = true;
                }
            }
            if standard_ready {
                log.connect();
            }
        }
        let path = spec.path.to_str().unwrap_or("<invalid path>");
        match result {
            Ok(MountResult::Existing) => log.info(format_args!("Retaining existing mount {path}")),
            Ok(MountResult::Mounted) => log.info(format_args!("Mounting {path}")),
            Err(error) => {
                log.error(format_args!("Mounting {path}: {error}"));
                degraded = true;
            }
        }
    }
    for (target, path) in [
        (c"/proc/self/fd", c"/dev/fd"),
        (c"/proc/self/fd/0", c"/dev/stdin"),
        (c"/proc/self/fd/1", c"/dev/stdout"),
        (c"/proc/self/fd/2", c"/dev/stderr"),
    ] {
        match syscall::symlink(target, path) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => {
                degraded = true;
                log.warn(format_args!("Device symlink: {e}"));
            }
        }
    }
    BootResult {
        degraded,
        standard_ready,
    }
}

// Boot-time override because devpts is mounted before persistent configuration.
fn devpts_gid(log: &Logger) -> Option<u32> {
    let mut bytes = [0; 4096];
    let text = crate::config::read_file(c"/proc/cmdline", &mut bytes, false).ok()?;
    let mut value = None;
    for arg in text.split_ascii_whitespace() {
        if let Some(raw) = arg.strip_prefix("yaid.devpts_gid=") {
            match raw.parse::<u32>() {
                Ok(gid) if gid != u32::MAX && value.is_none() => value = Some(gid),
                _ => {
                    log.warn(format_args!(
                        "Invalid or duplicate yaid.devpts_gid; using conventional GID 5"
                    ));
                    return None;
                }
            }
        }
    }
    value
}
