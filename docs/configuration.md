# Configuration

## Files and security

`/etc/yaid/yaid.conf` is optional (default target `default.target`, no hostname
change). `/etc/yaid/services/` must exist. `*.service` and `*.target` files are
loaded; filename is the identifier. Neither file presence nor definition order
enables a service: the default target pulls in its dependencies. Definitions
are sorted by name before resolving dependencies. Keep `/etc`, `/etc/yaid` and
its service directory under administrator control. yaid verifies the two
immediate directories and files are root-owned and not group/world writable;
file opens reject symlinks. Service definition symlinks are not supported.

INI is UTF-8. Blank lines and full-line `#` or `;` comments are ignored.
Section/key names are case-sensitive. Unknown keys, wrong sections, duplicate
scalar keys, duplicate list entries where ambiguous and embedded NUL are
rejected. Unquoted values are trimmed, not split. Double-quoted values permit
`\\`, `\"`, `\n`, `\t`; no other escapes. Empty quoted arguments are legal.
No inline comment syntax, includes, shell parsing, expansion or interpolation.
Identifiers are ASCII letters, digits, dot, underscore and hyphen; may not begin
with dot; must end in `.service` or `.target`. Invalid individual definitions
are logged and omitted; missing required dependencies then fail their jobs.
Capacity overflow of the registry/string pool rejects the boot configuration
rather than silently selecting a filesystem-order-dependent subset.

## Global configuration

```ini
[yaid]
default_target = default.target
hostname = myhost
cgroups = true
root_remount = keep
```

`hostname` is optional, at most 64 ASCII alphanumeric, dash or dot bytes.
`cgroups` defaults to true when support is compiled in. Unavailable cgroups
produce a warning and degrade to main-process supervision. `root_remount`
is `keep` (default), `ro` or `rw`; remount failures are reported. Global
configuration errors enter emergency mode when the runtime can be initialized.

## Service definition

```ini
[service]
type = simple
exec = /usr/sbin/sshd
arg = -D
arg = -e
cwd = /
env = PATH=/usr/sbin:/usr/bin:/sbin:/bin
uid = 0
gid = 0
umask = 022
input = null
output = console

[dependencies]
requires = network.service
wants = logger.service
after = firewall.service

[restart]
policy = on-failure
delay = 1s
limit = 5
interval = 60s

[timeouts]
dependency = 300s
start = 30s
stop = 10s
```

`type` is required. `exec` and `cwd` are absolute paths. `arg` appends one
literal argument; `argv[0]` is the executable path. `env` appends a unique
`NAME=value` entry; there is no inheritance from PID 1's environment. Default
PATH is `/usr/sbin:/usr/bin:/sbin:/bin` if not specified. `NOTIFY_SOCKET` is
reserved. `uid` and `gid` are numeric and must be specified together if changed;
defaults are 0. `group` is repeatable and defaults to no supplementary groups.
`umask` is octal, default 022. `cwd` defaults to `/`. `input` is `null` (default)
or `console`; `output` is `console` (default) or `null` for stdout/stderr. Service
stdout is not collected by PID 1. Optional `stderr = log` redirects stderr
to a bounded, nonblocking diagnostic pipe when log-history is compiled in;
records are retained in a separate root-only history quota. `stderr = inherit`
(default) uses the normal output destination. If history is compiled out,
`log` falls back to normal output. Long messages can split, and overload can
lose output; this is not reliable journaling. `cgroup = false` opts an individual
service out of containment while retaining pidfd supervision. Default true,
subject to the global setting and compiled kernel support. Child setup resets the handled signal
dispositions and mask, creates a session, applies credentials and marks all
inherited descriptors above 2 close-on-exec, except an explicitly configured
readiness descriptor. Services are executed directly.

`tty = /dev/ttyN` optionally attaches all three standard descriptors to a
specific terminal and acquires it as the child's controlling terminal. This
overrides `input` and `output` (explicit `stderr = log` can redirect fd 2 afterward). A terminal already owned by another session
is not forcibly stolen. Getty programs that establish their own controlling
terminal should normally be left to do so (as in the Alpine profile).

An active oneshot may specify a teardown command:

```ini
[stop]
exec = /usr/sbin/example-cleanup
arg = --all
```

This runs under the same identity, environment and working directory, with
null input, using the existing stop timeout. It runs on stop, restart and
orderly shutdown; a failed teardown does not trigger a restart. No stop
commands for other service types. No shell is implied.

### Deferred console services

An optional interactive simple service can explicitly defer launch until
PID 1 has finished printing the successful boot summary:

```ini
[service]
type = simple
exec = /usr/bin/login-service
input = console
after_boot = true
```

The configured default target must have `wants = login.service`, not
`requires` or `after`; no other service may refer to this deferred service.
It may have ordinary prerequisites of its own, provided they are acyclic.
The service must have console input or a configured `tty`. This restriction
preserves the meaning of required dependencies and avoids circular waiting.
Default is false. Deferred services receive a fresh dependency deadline
after the boot summary, are excluded from the initial outcome and timing,
and are not automatically launched if the initial target fails. An active
emergency shell must release the console before handover. During runtime
normal start/restart requests still use ordinary service semantics; a
failed late launch is visible through `yaau status` and logs. Independent
secondary recovery consoles can remain ordinary services. This cannot
prevent arbitrary service output or kernel messages from appearing on a
console; it coordinates yaid's own boot reporting with explicitly deferred
interactive services.

## Types

| Type | Initial successful startup |
|---|---|
| `simple` | Exec error pipe closes without an error, subject to exit checks. Not application readiness. |
| `oneshot` | Child exits with an accepted status, and owned cgroup descendants retire; remains logically active, no PID. |
| `notify` | Exec success plus authenticated socket notification or inherited readiness pipe. |
| `forking` | Initial child exits with accepted status; validated live adopted daemon in its service cgroup or launcher session. |
| `target` | Scheduled dependencies finish, all required dependencies active. No process. |

For oneshots, optional `warn_exit = 75` (any nonzero exit status 1–255)
marks that particular exit as successful with a warning and leaves the task
Active. Other nonzero statuses remain failures unless accepted by `success_exit`.
Warning exit is not accepted for other types.
This does not change stop-hook exit semantics.

`notify` uses a distinct Linux abstract UNIX datagram socket for each launch;
Linux assigns the abstract address; `NOTIFY_SOCKET` contains `@` followed
by the assigned name. Basic sd_notify
`READY=1` messages (newline-separated fields) are supported, other fields
ignored. No notification proxy, watchdog or reload protocol. The sender must be the exact managed main PID; a daemon may legitimately
drop privileges after exec. The single reaper retains the PID identity
until exit is processed. Privileged processes are trusted; unauthorized
messages are discarded. The bounded receiver rejects truncated ancillary data
and closes any received SCM_RIGHTS descriptors. Socket creation can still fail if kernel resources are exhausted.

For `forking`, add `pid_file = /run/example.pid`. The path must be canonical
under `/run`, no symlinks or nested mounts. The launcher must write the final
PID before exiting, and the daemon must be adopted by PID 1. yaid keeps the launcher unreaped
during PID validation. With cgroups active, membership proves association
even after `setsid()`. Without cgroups, the original-session check remains;
use foreground or notify mode for detached daemons. An unproven PID is
never signalled as the daemon's main process.

`target` files contain `type = target`, optional dependencies and optional
`[timeouts] dependency` only. A
`.target` filename must have target type; other types use `.service`.

## Dependencies and lifecycle

- `requires`: pulls in the service, waits for successful startup and requires
  it to be active at the dependent's own start. Subsequent failure does not
  stop an already started dependent.
- `wants`: pulls in service and waits for first startup result; tolerates
  failure. Missing optional dependencies log a warning.
- `after`: ordering only; does not pull in the named service, tolerates failure.

All may be repeated once per relation/name. Cycles are detected before
launching selected services; cycle members fail. Independent jobs continue.
Initial boot records each service's **first** startup outcome; a later retry
cannot retroactively turn a failed startup transaction into a successful boot.
After startup, an automatic restart checks current dependency state again;
required unavailable dependencies prevent restart, pending dependencies may
wait up to the dependency timeout. A completed oneshot remains logically active.

Policies: `never` (default), `always`, `on-failure`. `always` is rejected for
oneshot tasks, and targets cannot have restart policies. A startup timeout
causes the configured stop signal (default SIGTERM) to the known main PID,
SIGKILL after the stop timeout, and no
replacement is started until the old process has been reaped. Uninterruptible
kernel processes cannot be guaranteed to exit. With cgroups enabled, termination includes descendant cleanup; without
it, only main-process termination is guaranteed. Startup result may be reported before a
failed process's termination completes; no replacement overlaps its old PID.
Durations are positive integer `ms`, `s` or `m`, at most 24 hours. Defaults:
start 30s, stop 10s, delay 1s, limit 5 attempts in 60s, including initial start.
Limit is bounded by the build-time restart history capacity (16 by default).
A clean exit after at least five seconds of active execution resets the
rate-limit history; abnormal exits remain limited.

## Limits and boot output

See `limits.rs` for all configurable compile-time capacities. The current
registry has one process slot per service, shared by its main process and stop
hook. `START_PROCESS_LIMIT` caps new starts and defaults to the service count;
`CGROUP_TASK_BUDGET` separately bounds graceful descendant termination scans
(1024 tasks). Untracked child reaping does not consume any slot. A config file is limited to
64 KiB, total stored strings to 512 KiB, and values to less than 4096 bytes.
The combined serialized configuration (filenames, lengths and file contents)
is limited to 2 MiB for both boot and reload.

The exact logo is embedded from `logo.txt`. Timestamps use monotonic elapsed
milliseconds. ANSI colors and a small spinner can be disabled at build time.
The spinner appears only after 200ms, at most five frames per second, on a
console that reports terminal dimensions and if all selected services redirect
output away from the boot console. Otherwise pending operations print one
ordinary line. Status markers use current terminal dimensions and
bounded ANSI horizontal positioning (final column left unused to avoid wrap).
Historical lines are not repainted after a resize. Plain output uses spaces. Kernel logs
contain no ANSI or spinner frames. ANSI support is inferred from a tty ioctl,
not negotiated, so disable it for terminals that cannot render it. A console
shared with kernel output can still interleave messages.

The ready summary is green for a clean boot, yellow with warnings, red with
errors; a failed default target prints a red failure summary instead of ready.
An optional failed service may yield a red ready-with-errors summary while the
required target succeeds. Early failures may enter isolated emergency reaping if ordinary runtime
setup cannot finish. A failed startup transaction continues independent
work and supervision, with no successful ready claim. See [usage.md](usage.md) for recovery.

## Reload and administration

`yaau reload` returns Accepted while a short-lived internal child reads a
bounded snapshot (2 MiB default). PID 1 validates it in separate candidate
storage and commits only on success. Read timeout is 10 seconds. Check logs
for the result before issuing dependent commands.
Unlike degraded initial boot, reload rejects malformed definitions, missing
required dependencies and cycles. Stop changed or removed active executable services (including completed
oneshots) first. Active target dependency edits may be applied, but do not
automatically launch or stop their members. Request `yaau start TARGET` to
activate its new closure. Removing active targets still requires stopping them. Unchanged active
services keep their records and PIDs. Queued, starting or stopping jobs
prevent reload. Normal reload does not automatically start new definitions.
Boot-policy changes require reboot except when repairing emergency boot.
In emergency mode, a successful reload retries the default target.

See [design.md](design.md) for cgroups and shutdown, and [usage.md](usage.md) for recovery.

Queued jobs have a separate `dependency` timeout (300s default, configurable
per service or target). Execution timeout starts at launch. A stuck previous cgroup can prevent
relaunch; no new tree may overlap a group still owned by yaid.


## Readiness and exit policy

```ini
[service]
type = notify
exec = /usr/bin/example
readiness = pipe
ready_fd = 3
success_exit = 7
stop_signal = 15

[timeouts]
dependency = 20s
start = 10s
stop = 5s
```

- `readiness = socket` is the default for `notify`; `pipe` supplies a
  nonblocking write descriptor to the executed program. Write a newline to
  mark readiness. `ready_fd` defaults to 3, range 3–1023, and is only valid
  with pipe mode. A closed pipe before notification fails startup. It is an
  explicitly inherited capability: programs must not leak it inadvertently.
- `success_exit` allows one additional numeric exit code (1–255); zero is
  always successful. It cannot overlap `warn_exit`. Stop hooks still require 0.
- `stop_signal` is numeric, 1–64 excluding 19–22 (job-control signals).
  The default is 15. Final escalation remains SIGKILL.
- Compatible service requests can overlap. A duplicate start coalesces;
  a stop cancels pending startup, and restart waits for owned tree retirement.
  A start of a stopping service is rejected; use restart. Reload remains
  exclusive with pending startup/stop operations. A dependency pull-in cannot
  clear another service's restart-rate failure or cancel its backoff.
- `yaau check` works offline and uses the strict reload validator: malformed
  definitions, missing required dependencies and cycles fail; missing wants
  warn. It validates configuration, not executability or application readiness.

## Runtime attempts and kernel command line

- Dependencies use current attempt state, not the outcome of an earlier boot.
  A newly requested `wants` waits for a currently queued/starting dependency
  or manual replacement; a failed optional dependency does not block it.
  `requires` rejects a failed attempt in backoff. `after` remains ordering-only.
- An externally removed cgroup is distinguished from a live owned group.
  A replacement at the same path is not intentionally removed. This is not a
  security boundary against a concurrent privileged cgroup administrator.
- `yaid.devpts_gid=GID` on the kernel command line selects the numeric group
  for a devpts mount created by yaid (default 5). Existing devpts mounts are
  retained. Supply the actual tty group ID for a different userspace.
- Emergency recovery is trusted-console only; the last-resort handler
  releases abandoned internal file descriptors before opening its signal
  channel. If an authenticated console service may still own the console,
  it avoids launching another unauthenticated shell there.
