# Administration and recovery

## yaau

```
yaau list [--json]
yaau status SERVICE [--json]
yaau start SERVICE [--wait MS]
yaau stop SERVICE [--wait MS]
yaau restart SERVICE
yaau reload
yaau logs
yaau check [--directory PATH]
yaau reboot
yaau poweroff
```

`halt`, `poweroff` and `reboot` also accept `--force`. This skips the managed
shutdown grace period, not all cleanup. Avoid it unless orderly shutdown is
not possible. The client exits 0 on success, 1 on failure and 2 for usage
errors. `--help` and `--version` describe the installed client.

List, status and manager logs are available without root. Mutations require
UID 0. `check` is offline and requires access to the trusted config files.
Use `check --directory PATH` to validate an alternate configuration tree
with the same root-ownership and permission checks as `/etc/yaid`.
The client uses a local Unix socket, not a shell or a network protocol.
Do not pass a connected administrative socket to an untrusted process.

Accepted means queued or initiated, not finished. Query status for start,
stop and restart; check the logs for reload completion. A lost reply does
not roll back an operation. Check state before retrying.

`--json` emits a service object for status and an array of service objects
for list. Fields include `name`, `state`, `pid` (null when absent), `reason`,
`starts_in_history`, and `last_exit` (null or an object with `code` and `status`).
The paged listing is live, not a snapshot; discard output on nonzero exit.

`start` and `stop` accept `--wait MS` (1 to 300000 milliseconds). The client
submits the mutation once, then polls read-only state until Active or fully
Inactive respectively, a terminal failure, or the shared monotonic deadline.
This observes service state, not a unique job ID; other clients can change the
state. Timing out does not cancel the accepted operation. Restart and reload
remain asynchronous. Blocking terminal output may extend the client lifetime.

Service states:

- `Inactive`: no active instance or pending start.
- `Queued`: waiting for prerequisites or capacity.
- `Starting`: executing or waiting for readiness.
- `Active`: started according to the service type, not necessarily healthy.
- `Stopping`: terminating the old process/tree or running a stop hook.
- `Backoff`: awaiting a restart delay or retirement of the old instance.
- `Failed`: the attempt failed and no automatic start is currently pending.

Status can include the main PID, last exit status/signal, reason for a
failure, waiting prerequisite, elapsed runtime, retained start-history count,
remaining transition deadline and cgroup retirement status. A completed
oneshot or target can be Active without a PID. Dependencies are startup
relationships; a failed prerequisite does not stop already running dependents.

The manager writes console output and plain kernel log messages. The optional
volatile history has separate public manager and root-only service stderr
rings. It discards old records as needed. Use a separate
logger for durable application logs, and do not put secrets in manager
messages. Captured stderr is nonblocking and lossy.

## Recovery with yaesh

Automatic root shell launch requires compiled emergency-shell support,
`/usr/bin/yaesh` or `/sbin/yaesh`, and `yaid.emergency_shell=1` on a trusted
local console. Do not enable this on an untrusted console. Use an ordinary
authenticated login whenever possible.

If the ordinary manager is still available, repair the configuration, check
it with yaau if available, then `reload`. Check logs and status. A successful
repaired boot stops the automatic recovery shell. yaesh can also be started
manually, subject to normal kernel permissions.

`help` lists the commands. yaesh is not a POSIX shell. Arguments are literal;
quotes and a small set of escapes are supported. No scripts, pipelines,
substitution, variable expansion or globbing. `exec` runs an absolute
executable path and waits for it. It reports the exit status.

Common recovery operations:

```
ls /etc/yaid/services
cat /etc/yaid/yaid.conf
cp /etc/yaid/yaid.conf /etc/yaid/yaid.conf.bak
write /etc/yaid/yaid.conf "[yaid]\ndefault_target=default.target"
reload
logs
status default.target
```

`cp` requires a nonexistent destination. `write FILE TEXT` appends a newline,
writes an exclusive sibling temporary file, preserves ordinary ownership and
mode on replacement, synchronizes it, renames it and synchronizes the parent
directory. Destination operations use an open parent directory. Use these
commands only in trusted directories; identity checks cannot prevent every
concurrent change by a writer with access to the directory. If the last sync
fails, the replacement may already be visible.
ACLs, extended attributes and hard-link identity are not preserved. Back up
important files. These are recovery tools, not general-purpose file utilities.

Other commands include `cd`, `pwd`, `mv`, `rm`, `mkdir`, `rmdir`, `chmod MODE
PATH`, `chown UID GID PATH`, `mount DEVICE DIRECTORY TYPE [OPTIONS]`,
`umount`, `remount-ro`, `remount-rw`, `sync`, `ps` and `kill`. In the isolated
last-resort reaper, normal IPC may be unavailable; in panic mode the shell
can synchronize and invoke a kernel power operation directly. That path is
best effort and not an orderly service shutdown. Exit does not spawn an
unconditional login loop.
