//! Build-time configuration. Change constants and rebuild; no dynamic sizing.
pub const EVENT_BATCH: usize = 64;
pub const SIGNAL_BUDGET: usize = 64;
pub const REAP_BUDGET: usize = 128;
pub const LOG_MESSAGE_BYTES: usize = 512;
#[cfg(feature = "log-history")]
pub const LOG_LOSS_MARKER: &[u8] = b"[yaid: earlier log records discarded]\n";
pub const DEBUG_LOGGING: bool = false;

const _: () = {
    assert!(EVENT_BATCH > 0 && EVENT_BATCH <= 1024);
    assert!(SIGNAL_BUDGET > 0 && SIGNAL_BUDGET <= 4096);
    assert!(REAP_BUDGET > 0 && REAP_BUDGET <= 4096);
    assert!(LOG_MESSAGE_BYTES >= 128 && LOG_MESSAGE_BYTES <= yaid_common::protocol::REPLY_DATA);
    #[cfg(feature = "log-history")]
    assert!(LOG_MESSAGE_BYTES + LOG_LOSS_MARKER.len() <= yaid_common::protocol::REPLY_DATA);
};

pub const SERVICES: usize = 256;
pub const DIRECTORY_ENTRIES: usize = 4096;
// One owned main process or stop hook per service slot.
pub const START_PROCESS_LIMIT: usize = SERVICES;
// Separate bound on tasks visited during graceful cgroup termination.
pub const CGROUP_TASK_BUDGET: usize = 1024;
pub const DEPENDENCIES: usize = 32;
pub const ARGUMENTS: usize = 64;
pub const ENVIRONMENT: usize = 64;
pub const GROUPS: usize = 32;
pub const STRINGS: usize = 512 * 1024;
pub const CONFIG_BYTES: usize = 64 * 1024;
pub const CONFIG_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
pub const RELOAD_MS: u64 = 10_000;
pub const NAME_BYTES: usize = 128;
pub const PATH_BYTES: usize = 4096;
pub const RESTART_HISTORY: usize = 16;
pub const STABLE_EXIT_MS: u64 = 5_000;
pub const NOTIFY_BUDGET: usize = 32;
pub const COLOR: bool = true;
pub const ANIMATION: bool = true;
const _: () = {
    assert!(SERVICES > 0 && SERVICES <= u16::MAX as usize && DIRECTORY_ENTRIES >= SERVICES);
    assert!(START_PROCESS_LIMIT > 0 && START_PROCESS_LIMIT <= SERVICES);
    assert!(CGROUP_TASK_BUDGET > 0 && DEPENDENCIES > 0 && ARGUMENTS > 0 && ENVIRONMENT > 0);
    assert!(STRINGS <= u32::MAX as usize && CONFIG_BYTES > 0 && CONFIG_BYTES <= u32::MAX as usize);
    assert!(NAME_BYTES > 0 && NAME_BYTES + 22 <= 256 && NAME_BYTES < PATH_BYTES);
    assert!(CONFIG_SNAPSHOT_BYTES >= CONFIG_BYTES + NAME_BYTES + 8);
    assert!(RESTART_HISTORY > 0 && RESTART_HISTORY <= 255);
};

// Administration and shutdown bounds.
pub const IPC_CLIENTS: usize = 32;
pub const IPC_ROOT_RESERVED: usize = 4;
pub const IPC_BUDGET: usize = 8;
pub const IPC_TIMEOUT_MS: u64 = 2000;
pub const LOG_RECORDS: usize = 128;
pub const SHUTDOWN_MS: u64 = 60_000;
pub const UNMANAGED_GRACE_MS: u64 = 1500;
pub const CLEANUP_MS: u64 = 30_000;
pub const SHUTDOWN_MOUNTS: usize = 256;
pub const MOUNT_PATH_STORAGE: usize = 128 * 1024;
pub const MOUNT_LINE_BYTES: usize = 16 * 1024;
pub const SWAP_TABLE_BYTES: usize = 32 * 1024;

const _: () = {
    assert!(IPC_CLIENTS > IPC_ROOT_RESERVED && IPC_ROOT_RESERVED > 0 && IPC_BUDGET > 0);
    assert!(LOG_RECORDS > 0);
};

// Separate from execution timeouts; bounds dependency waits and cleanup retries.
pub const DEPENDENCY_WAIT_MS: u64 = 300_000;
pub const IPC_RETRY_MS: u64 = 250;
pub const DIAGNOSTIC_BUDGET: usize = 4;
pub const CGROUP_DEPTH: usize = 16;
pub const CGROUP_SCAN_BUDGET: usize = 4096;
pub const CGROUP_RETRY_MS: u64 = 250;

pub const CGROUP_WATCH_FALLBACK_MS: u64 = 1000;
pub const KILL_REPORT_MS: u64 = 1000;
const _: () = {
    assert!(CGROUP_RETRY_MS > 0 && CGROUP_WATCH_FALLBACK_MS >= CGROUP_RETRY_MS);
    assert!(DIAGNOSTIC_BUDGET > 0 && NOTIFY_BUDGET > 0);
};

pub const CGROUP_BUDGET: usize = 8;
pub const START_BUDGET: usize = 16;
const _: () = {
    assert!(CGROUP_BUDGET > 0 && START_BUDGET > 0);
};
