//! The single event-loop owner of mutable service state. A service has one
//! managed main process at a time; adopted orphans are reaped independently.
mod events;
mod reload;
mod status;
mod stop;

use crate::{
    config::{Config, Kind, Relation, Restart},
    dependency::Graph,
    limits,
    logging::Logger,
    process::{self, Exec, Process},
};
use yaid_common::{
    abi::*,
    syscall::{self, ChildExit, Fd, Result},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Inactive,
    Queued,
    Starting,
    Active,
    Stopping,
    Failed,
    Backoff,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Pending,
    Success,
    Failure,
}
// Source identifiers occupy the low byte. The handle is stable across reload,
// and each launch gets a fresh 40-bit registration generation.
const PID_EVENT: u64 = 16;
const EXEC_EVENT: u64 = 17;
const READY_EVENT: u64 = 18;
const STDERR_EVENT: u64 = 19;
#[cfg(feature = "cgroups")]
const GROUP_EVENT: u64 = 20;
const NO_HANDLE: usize = usize::MAX;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Completion {
    None,
    Success,
    Warning,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopPhase {
    None,
    Terminating,
    Killing,
    Hook,
    HookKilling,
}
impl StopPhase {
    fn killed(self) -> bool {
        matches!(self, Self::Killing | Self::HookKilling)
    }
    fn hook(self) -> bool {
        matches!(self, Self::Hook | Self::HookKilling)
    }
    fn escalate(self) -> Self {
        if self.hook() {
            Self::HookKilling
        } else {
            Self::Killing
        }
    }
}
struct Slot {
    handle: usize,
    generation: u64,
    dirty: bool,
    diagnostic_ready: bool,
    completion: Completion,
    stop_phase: StopPhase,
    #[cfg(feature = "cgroups")]
    group_event: Option<Fd>,
    #[cfg(feature = "cgroups")]
    watch_failed: bool,
    state: State,
    boot_outcome: Outcome,
    attempt_failed: bool,
    process: Option<Process>,
    deadline: u64,
    readiness_received: bool,
    exec_confirmed: bool,
    forking_launcher: bool,
    starts: [u64; limits::RESTART_HISTORY],
    start_count: usize,
    announced: bool,
    desired: bool,
    manual_restart: bool,
    last_exit: Option<(i32, i32)>,
    reason: &'static str,
    began: u64,
    #[cfg(feature = "cgroups")]
    group: Option<crate::cgroup::Group>,
    #[cfg(feature = "cgroups")]
    cleanup_after: u64,
    #[cfg(feature = "cgroups")]
    cleanup_error: bool,
}
impl Slot {
    fn dependency_outcome(&self, relation: Relation) -> Outcome {
        let pending = matches!(self.state, State::Queued | State::Starting);
        let replacing = self.state == State::Stopping && self.manual_restart;
        match relation {
            Relation::After if pending => Outcome::Pending,
            Relation::Wants if pending || replacing => Outcome::Pending,
            Relation::Requires => match self.state {
                State::Active => Outcome::Success,
                State::Queued | State::Starting => Outcome::Pending,
                State::Backoff if !self.attempt_failed => Outcome::Pending,
                State::Stopping if replacing => Outcome::Pending,
                _ => Outcome::Failure,
            },
            _ => Outcome::Success,
        }
    }
    fn drop_process(&mut self, epoll: &Fd) {
        if let Some(mut p) = self.process.take() {
            let _ = syscall::epoll_remove(epoll, &p.pidfd);
            process::close_registered(epoll, &mut p.exec);
            process::close_registered(epoll, &mut p.notify);
            process::close_registered(epoll, &mut p.diagnostic);
        }
    }
    fn token(&self, source: u64) -> u64 {
        ((self.generation & ((1u64 << 40) - 1)) << 24) | ((self.handle as u64) << 8) | source
    }
    const EMPTY: Self = Self {
        handle: NO_HANDLE,
        generation: 0,
        dirty: false,
        diagnostic_ready: false,
        completion: Completion::None,
        stop_phase: StopPhase::None,
        #[cfg(feature = "cgroups")]
        group_event: None,
        #[cfg(feature = "cgroups")]
        watch_failed: false,
        state: State::Inactive,
        boot_outcome: Outcome::Pending,
        attempt_failed: false,
        process: None,
        deadline: 0,
        readiness_received: false,
        exec_confirmed: false,
        forking_launcher: false,
        starts: [0; limits::RESTART_HISTORY],
        start_count: 0,
        announced: false,
        desired: false,
        manual_restart: false,
        last_exit: None,
        reason: "",
        began: 0,
        #[cfg(feature = "cgroups")]
        group: None,
        #[cfg(feature = "cgroups")]
        cleanup_after: 0,
        #[cfg(feature = "cgroups")]
        cleanup_error: false,
    };
}
// Uninitialized static backing keeps large optional descriptor niches out
// of the on-disk ELF data segment. Each slot is initialized once at boot.
static mut SLOTS: core::mem::MaybeUninit<[Slot; limits::SERVICES]> =
    core::mem::MaybeUninit::uninit();
static mut STAGED_SLOTS: core::mem::MaybeUninit<[Slot; limits::SERVICES]> =
    core::mem::MaybeUninit::uninit();
/// # Safety
/// Storage must be exclusive, aligned, and uninitialized for the returned lifetime.
unsafe fn initialize_slots<'a>(
    storage: *mut core::mem::MaybeUninit<[Slot; limits::SERVICES]>,
) -> &'a mut [Slot; limits::SERVICES] {
    let ptr = storage.cast::<Slot>();
    for i in 0..limits::SERVICES {
        unsafe {
            ptr.add(i).write(Slot::EMPTY);
        }
    }
    unsafe { &mut *storage.cast::<[Slot; limits::SERVICES]>() }
}

struct Reload {
    pid: i32,
    pidfd: Fd,
    snapshot: Fd,
    deadline: u64,
    cancelled: bool,
}
pub struct Manager<'a> {
    reload: Option<Reload>,
    config: &'a mut Config,
    staging: &'a mut Config,
    staging_slots: &'a mut [Slot; limits::SERVICES],
    slots: &'a mut [Slot; limits::SERVICES],
    graph: Graph,
    handles: [usize; limits::SERVICES],
    diagnostic_cursor: usize,
    root: Option<usize>,
    shutdown: bool,
    shutdown_frozen: bool,
    emergency: bool,
    #[cfg(feature = "cgroups")]
    cgroups: bool,
    serial: u64,
    boot_reported: bool,
    animate: bool,
    next_frame: u64,
    wake: bool,
}
impl<'a> Manager<'a> {
    /// # Safety
    /// Call once from PID 1's unique entry point. The caller must remain
    /// single-threaded for the manager lifetime and keep both static slot arrays exclusive.
    pub unsafe fn boot(
        config: &'a mut Config,
        staging: &'a mut Config,
        root: Option<usize>,
        log: &Logger,
    ) -> Self {
        // SAFETY: caller ensures exclusive access for the entire daemon lifetime.
        let slots = unsafe { initialize_slots(&raw mut SLOTS) };
        let staging_slots = unsafe { initialize_slots(&raw mut STAGED_SLOTS) };
        let graph = root.map_or_else(Graph::empty, |id| Graph::build(config, id));
        #[cfg(feature = "cgroups")]
        let cgroups = crate::cgroup::initialize(log, config.cgroups);

        let mut manager = Self {
            reload: None,
            config,
            staging,
            staging_slots,
            slots,
            graph,
            handles: [NO_HANDLE; limits::SERVICES],
            diagnostic_cursor: 0,
            root,
            shutdown: false,
            shutdown_frozen: false,
            emergency: root.is_none(),
            #[cfg(feature = "cgroups")]
            cgroups,
            serial: 0,
            boot_reported: root.is_none(),
            animate: log.can_animate(),
            next_frame: 0,
            wake: false,
        };
        manager.rebuild_handles();
        let now = syscall::monotonic_ms().unwrap_or(0);
        for id in 0..manager.config.count {
            if !manager.graph.selected[id] {
                continue;
            }
            let s = &manager.config.services[id];
            if s.kind != Kind::Target && !s.null_output {
                manager.animate = false;
            }
            if manager.graph.cycle[id] {
                manager.slots[id].state = State::Failed;
                manager.slots[id].boot_outcome = Outcome::Failure;
                log.error(format_args!(
                    "{}: dependency cycle",
                    manager.config.name(id)
                ));
            } else {
                manager.slots[id].state = State::Queued;
                manager.slots[id].desired = true;
                manager.slots[id].deadline = now.saturating_add(s.dependency_timeout);
            }
            for d in &s.deps[..s.depc] {
                if d.id.is_none() && d.relation == Relation::Wants {
                    log.warn(format_args!(
                        "{}: optional dependency {} missing",
                        manager.config.name(id),
                        manager.config.text(d.name)
                    ));
                }
            }
        }
        manager
    }
    fn record_boot_outcome(&mut self, id: usize, result: Outcome) {
        if self.slots[id].boot_outcome == Outcome::Pending {
            self.slots[id].boot_outcome = result;
        }
    }
    fn active(&mut self, id: usize, log: &Logger) {
        self.slots[id].state = State::Active;
        self.slots[id].reason = "";
        self.slots[id].deadline = 0;
        self.record_boot_outcome(id, Outcome::Success);
        log.info(format_args!(
            "{} {}",
            if self.config.services[id].kind == Kind::Target {
                "Reached"
            } else {
                "Started"
            },
            self.config.name(id)
        ));
    }
    fn dependencies(&self, id: usize) -> Outcome {
        let s = &self.config.services[id];
        let mut wait = false;
        for d in &s.deps[..s.depc] {
            let Some(dep) = d.id else {
                if d.relation == Relation::Requires {
                    return Outcome::Failure;
                }
                continue;
            };
            if !self.boot_reported
                && Some(id) == self.root
                && d.relation == Relation::Wants
                && self.config.services[dep].after_boot
            {
                continue;
            }
            match self.slots[dep].dependency_outcome(d.relation) {
                Outcome::Pending => wait = true,
                Outcome::Failure => return Outcome::Failure,
                Outcome::Success => {}
            }
        }
        if wait {
            Outcome::Pending
        } else {
            Outcome::Success
        }
    }
    fn restart(&mut self, id: usize, failed: bool, now: u64, epoll: &Fd, log: &Logger) {
        let s = &self.config.services[id];
        let slot = &mut self.slots[id];
        slot.drop_process(epoll);
        slot.attempt_failed = failed;
        slot.completion = Completion::None;
        slot.dirty = false;
        slot.diagnostic_ready = false;
        slot.readiness_received = false;
        slot.exec_confirmed = false;
        slot.forking_launcher = false;
        slot.stop_phase = StopPhase::None;
        slot.announced = false;
        #[cfg(feature = "cgroups")]
        if let Some(group) = &slot.group {
            match group.retire() {
                Ok(true) => {
                    slot.group = None;
                    process::close_registered(epoll, &mut slot.group_event);
                }
                result => {
                    if let Err(e) = result {
                        log.warn(format_args!(
                            "{}: cgroup retirement: {e}",
                            self.config.name(id)
                        ));
                    }
                    slot.cleanup_after = 0;
                    if let Err(e) = group.kill() {
                        log.error(format_args!(
                            "{}: cgroup cleanup: {e}",
                            self.config.name(id)
                        ));
                    }
                }
            }
        }
        let manual = core::mem::take(&mut slot.manual_restart);
        if manual && !self.shutdown {
            slot.start_count = 0;
        }
        let retry = !self.shutdown
            && slot.desired
            && (manual
                || s.restart == Restart::Always
                || (failed && s.restart == Restart::Failure));
        if retry {
            // Sliding window of actual launch attempts, not merely consecutive
            // failures. Initial start counts against the configured limit.
            let mut keep = 0;
            for i in 0..slot.start_count {
                let t = slot.starts[i];
                if now.saturating_sub(t) < s.interval {
                    slot.starts[keep] = t;
                    keep += 1;
                }
            }
            slot.start_count = keep;
            if keep >= s.limit {
                slot.state = State::Failed;
                slot.reason = "restart rate limit";
                slot.deadline = 0;
                log.error(format_args!(
                    "{}: restart rate limit reached",
                    self.config.name(id)
                ));
                return;
            }
            slot.state = State::Backoff;
            slot.deadline = now.saturating_add(s.delay);
            if manual || !failed {
                log.info(format_args!(
                    "{}: restarting in {}ms",
                    self.config.name(id),
                    s.delay
                ));
            } else {
                log.warn(format_args!(
                    "{}: restarting in {}ms",
                    self.config.name(id),
                    s.delay
                ));
            }
        } else {
            slot.desired = false;
            slot.state = if failed {
                State::Failed
            } else {
                State::Inactive
            };
            slot.deadline = 0;
        }
    }
    fn fail(&mut self, id: usize, now: u64, epoll: &Fd, log: &Logger) {
        self.record_boot_outcome(id, Outcome::Failure);
        let s = &self.config.services[id];
        let slot = &mut self.slots[id];
        slot.attempt_failed = true;
        slot.completion = Completion::None;
        if let Some(p) = &slot.process {
            // Startup failure: terminate the known process and wait for its
            // reap before recycling the slot or launching another instance.
            if let Err(e) = syscall::pidfd_signal(&p.pidfd, self.config.services[id].stop_signal) {
                if e.0 != 3 {
                    log.error(format_args!("{}: stop signal: {e}", self.config.name(id)));
                }
            }
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.terminate(
                    slot.process.as_ref().map(|p| p.pid),
                    self.config.services[id].stop_signal,
                ) {
                    log.warn(format_args!(
                        "{}: cgroup stop signal: {e}",
                        self.config.name(id)
                    ));
                }
            }
            slot.state = State::Stopping;
            slot.deadline = now.saturating_add(s.stop_timeout);
            slot.stop_phase = StopPhase::Terminating;
            if let Some(p) = &mut slot.process {
                process::close_registered(epoll, &mut p.exec);
                process::close_registered(epoll, &mut p.notify);
            }
        } else {
            self.restart(id, true, now, epoll, log);
        }
    }
    fn start(&mut self, id: usize, now: u64, epoll: &Fd, log: &Logger) {
        let s = &self.config.services[id];
        if s.kind == Kind::Target {
            self.active(id, log);
            return;
        }
        let slot = &mut self.slots[id];
        if slot.start_count >= limits::RESTART_HISTORY {
            slot.state = State::Failed;
            self.record_boot_outcome(id, Outcome::Failure);
            return;
        }
        slot.began = now;
        slot.attempt_failed = false;
        slot.reason = "";
        slot.starts[slot.start_count] = now;
        slot.start_count += 1;
        self.serial = self.serial.wrapping_add(1);
        slot.generation = self.serial;
        slot.dirty = true;
        #[cfg(feature = "cgroups")]
        if self.cgroups && s.cgroup {
            match crate::cgroup::Group::create(self.config.name(id), self.serial) {
                Ok(g) => {
                    slot.group = Some(g);
                    slot.cleanup_after = 0;
                    slot.cleanup_error = false;
                    slot.watch_failed = false;
                }
                Err(e) => {
                    log.error(format_args!(
                        "{}: cgroup creation: {e}",
                        self.config.name(id)
                    ));
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        #[cfg(feature = "cgroups")]
        let group = slot.group.as_ref().map(|g| &g.dir);
        #[cfg(not(feature = "cgroups"))]
        let group = None;
        // The summary has already been printed for deferred interactive jobs.
        // Quiet manager output before the child can write its first prompt.
        if s.after_boot {
            log.quiet_console(true);
        }
        match process::launch(self.config, s, self.serial, now, group) {
            Ok(p) => {
                let registration = Self::register(epoll, &p, slot);
                slot.process = Some(p);
                slot.state = State::Starting;
                slot.deadline = now.saturating_add(s.start_timeout);
                slot.forking_launcher = s.kind == Kind::Forking;
                if let Err(e) = registration {
                    log.error(format_args!(
                        "{}: epoll registration: {e}",
                        self.config.name(id)
                    ));
                    slot.reason = "process registration failed";
                    self.fail(id, now, epoll, log);
                }
            }
            Err(e) => {
                if s.after_boot && !self.console_in_use() {
                    log.quiet_console(false);
                }
                log.error(format_args!("{}: spawn: {e}", self.config.name(id)));
                self.fail(id, now, epoll, log);
            }
        }
    }
    /// Drain pipe and notify events before interpreting exits. An EOF alone
    /// cannot prove successful exec if the child died before exec; handle that
    /// conservatively in the child-exit path.
    fn check_start(&mut self, id: usize, now: u64, epoll: &Fd, log: &Logger, exiting: bool) {
        if self.slots[id].state != State::Starting {
            return;
        }
        let slot = &mut self.slots[id];
        let Some(p) = &mut slot.process else { return };
        if !slot.exec_confirmed {
            match process::execution(p, epoll) {
                Ok(Exec::Complete) => slot.exec_confirmed = true,
                Ok(Exec::Pending) => {}
                Ok(Exec::Failed(stage, error)) => {
                    log.error(format_args!(
                        "{}: {}: {error}",
                        self.config.name(id),
                        if stage == 1 { "child setup" } else { "execve" }
                    ));
                    slot.reason = "child setup or exec failed";
                    self.fail(id, now, epoll, log);
                    return;
                }
                Err(error) => {
                    log.error(format_args!("{}: exec pipe: {error}", self.config.name(id)));
                    slot.reason = "exec reporting failed";
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        if self.config.services[id].kind == Kind::Notify && !slot.readiness_received {
            match process::notification(p) {
                Ok(ready) => slot.readiness_received = ready,
                Err(e) => {
                    if p.pipe_ready && e == syscall::Errno::EPIPE {
                        slot.reason = "readiness pipe closed before newline";
                        log.error(format_args!(
                            "{}: readiness pipe closed before newline",
                            self.config.name(id)
                        ));
                    } else {
                        slot.reason = "readiness channel failed";
                        log.error(format_args!(
                            "{}: readiness channel: {e}",
                            self.config.name(id)
                        ));
                    }
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
            if slot.readiness_received {
                process::close_registered(epoll, &mut p.notify);
            }
        }
        // An EOF from a killed pre-exec child is not a successful launch.
        // If its pidfd is already readable, let the authoritative reaper decide.
        if !exiting
            && slot.exec_confirmed
            && (self.config.services[id].kind == Kind::Simple
                || (self.config.services[id].kind == Kind::Notify && slot.readiness_received))
        {
            match syscall::wait_readable(&p.pidfd, 0) {
                Ok(false) => {}
                Ok(true) => return,
                Err(syscall::Errno::EINTR) => {
                    slot.dirty = true;
                    return;
                }
                Err(e) => {
                    slot.reason = "pidfd readiness check failed";
                    log.error(format_args!("{}: pidfd: {e}", self.config.name(id)));
                    self.fail(id, now, epoll, log);
                    return;
                }
            }
        }
        if !exiting
            && slot.exec_confirmed
            && (self.config.services[id].kind == Kind::Simple
                || (self.config.services[id].kind == Kind::Notify && slot.readiness_received))
        {
            self.active(id, log);
        }
    }
    fn drain_diagnostic(&mut self, id: usize, epoll: &Fd, log: &Logger) {
        let Some(p) = &mut self.slots[id].process else {
            return;
        };
        let Some(fd) = &p.diagnostic else {
            return;
        };
        let mut bytes = [0; 256];
        for _ in 0..limits::DIAGNOSTIC_BUDGET {
            match syscall::read(fd, &mut bytes) {
                Ok(0) => {
                    process::close_registered(epoll, &mut p.diagnostic);
                    break;
                }
                Ok(n) => {
                    for line in bytes[..n].split(|&b| b == b'\n').filter(|v| !v.is_empty()) {
                        log.diagnostic(self.config.name(id), line);
                    }
                }
                Err(syscall::Errno::EAGAIN) => break,
                Err(syscall::Errno::EINTR) => continue,
                Err(_) => {
                    process::close_registered(epoll, &mut p.diagnostic);
                    break;
                }
            }
        }
    }
    fn check_stop_exec(&mut self, id: usize, epoll: &Fd, log: &Logger) {
        let slot = &mut self.slots[id];
        if !slot.stop_phase.hook() {
            return;
        }
        let Some(p) = &mut slot.process else {
            return;
        };
        if p.exec.is_none() {
            return;
        }
        match process::execution(p, epoll) {
            Ok(Exec::Pending | Exec::Complete) => {}
            Ok(Exec::Failed(stage, e)) => {
                slot.stop_phase = slot.stop_phase.escalate();
                slot.reason = "stop command execution failed";
                log.error(format_args!(
                    "{}: stop command {}: {e}",
                    self.config.name(id),
                    if stage == 1 { "setup" } else { "execve" }
                ));
                let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
            }
            Err(e) => {
                slot.stop_phase = slot.stop_phase.escalate();
                slot.reason = "stop command report failed";
                process::close_registered(epoll, &mut p.exec);
                log.error(format_args!(
                    "{}: stop command report: {e}",
                    self.config.name(id)
                ));
                let _ = syscall::pidfd_signal(&p.pidfd, SIGKILL);
            }
        }
    }
    /// Called while the child is still a zombie: the PID is reserved until
    /// the event loop performs the matching waitid(P_PID) reap.
    pub fn child_exit(&mut self, child: ChildExit, now: u64, epoll: &Fd, log: &Logger) {
        if self.reload.as_ref().is_some_and(|r| r.pid == child.pid) {
            if let Some(worker) = self.reload.take() {
                if worker.cancelled {
                    return;
                }
                if child.code == CLD_EXITED && child.status == 0 {
                    if let Err(e) = self.apply_reload(&worker.snapshot, log) {
                        log.error(format_args!("Reload rejected: {e}"));
                    }
                } else {
                    log.error(format_args!("Reload rejected: configuration reader failed"));
                }
            }
            return;
        }
        let Some(id) = self.slots[..self.config.count]
            .iter()
            .position(|s| s.process.as_ref().is_some_and(|p| p.pid == child.pid))
        else {
            log.debug(format_args!(
                "Reaped unmanaged pid {} code {} status {}",
                child.pid, child.code, child.status
            ));
            return;
        };
        self.drain_diagnostic(id, epoll, log);
        self.check_stop_exec(id, epoll, log);
        self.check_start(id, now, epoll, log, true);
        self.slots[id].last_exit = Some((child.code, child.status));
        let s = &self.config.services[id];
        let success = child.code == CLD_EXITED
            && (child.status == 0
                || (!self.slots[id].stop_phase.hook()
                    && child.status == i32::from(s.success_exit)));
        let state = self.slots[id].state;
        if state == State::Stopping && self.slots[id].stop_phase.hook() {
            let slot = &mut self.slots[id];
            let succeeded = success && !slot.stop_phase.killed();
            slot.stop_phase = StopPhase::None;
            slot.drop_process(epoll);
            #[cfg(feature = "cgroups")]
            if let Some(g) = &slot.group {
                if let Err(e) = g.kill() {
                    log.warn(format_args!(
                        "{}: stop cgroup cleanup: {e}",
                        self.config.name(id)
                    ));
                }
            }
            if succeeded {
                log.info(format_args!("Stopped {}", self.config.name(id)));
            } else {
                log.error(format_args!(
                    "{}: stop command failed (code {}, status {})",
                    self.config.name(id),
                    child.code,
                    child.status
                ));
                slot.desired = false;
                slot.manual_restart = false;
                slot.reason = "stop command failed";
            }
            self.restart(id, !succeeded, now, epoll, log);
            self.wake = true;
            return;
        }
        if state == State::Stopping {
            #[cfg(feature = "cgroups")]
            if self.slots[id].group.is_some() {
                self.slots[id].drop_process(epoll);
                self.slots[id].cleanup_after = 0;
                return;
            }
            let explicit = !self.slots[id].desired || self.slots[id].manual_restart;
            self.restart(id, !explicit, now, epoll, log);
            return;
        }
        let warning = s.kind == Kind::Oneshot
            && s.warn_exit != 0
            && child.code == CLD_EXITED
            && child.status == i32::from(s.warn_exit);
        if state == State::Starting
            && self.slots[id].exec_confirmed
            && (success || warning)
            && !self.slots[id].stop_phase.killed()
        {
            match s.kind {
                Kind::Oneshot => {
                    self.slots[id].drop_process(epoll);
                    self.slots[id].completion = if warning {
                        Completion::Warning
                    } else {
                        Completion::Success
                    };
                    #[cfg(feature = "cgroups")]
                    if let Some(group) = &self.slots[id].group {
                        self.slots[id].cleanup_after = 0;
                        if let Err(e) = group.kill() {
                            log.warn(format_args!(
                                "{}: cgroup cleanup: {e}",
                                self.config.name(id)
                            ));
                        }
                    }
                    self.wake = true;
                    return;
                }
                Kind::Forking if self.slots[id].forking_launcher => {
                    match process::adopt(
                        self.config,
                        s,
                        child.pid,
                        #[cfg(feature = "cgroups")]
                        self.slots[id].group.as_ref(),
                    ) {
                        Ok(mut p) => {
                            p.diagnostic = self.slots[id]
                                .process
                                .as_mut()
                                .and_then(|old| old.diagnostic.take());
                            // The descriptor was already registered by the launcher.
                            let registration = syscall::epoll_add(
                                epoll,
                                &p.pidfd,
                                self.slots[id].token(PID_EVENT),
                            );
                            self.slots[id].drop_process(epoll);
                            self.slots[id].process = Some(p);
                            self.slots[id].forking_launcher = false;
                            if let Err(e) = registration {
                                log.error(format_args!(
                                    "{}: daemon registration: {e}",
                                    self.config.name(id)
                                ));
                                self.fail(id, now, epoll, log);
                            } else {
                                self.active(id, log);
                            }
                            return;
                        }
                        Err(e) => {
                            log.error(format_args!(
                                "{}: cannot validate daemon PID: {e}",
                                self.config.name(id)
                            ));
                        }
                    }
                }
                Kind::Simple => {
                    self.active(id, log);
                }
                Kind::Notify if self.slots[id].readiness_received => {
                    self.active(id, log);
                }
                _ => {}
            }
        }
        let failed = !success || self.slots[id].state != State::Active;
        // A normally completed, long-lived login/service is not a crash loop.
        if !failed && self.slots[id].start_count > 0 {
            let slot = &mut self.slots[id];
            if now.saturating_sub(slot.starts[slot.start_count - 1])
                >= crate::limits::STABLE_EXIT_MS
            {
                slot.start_count = 0;
            }
        }
        self.record_boot_outcome(
            id,
            if failed {
                Outcome::Failure
            } else {
                Outcome::Success
            },
        );
        if failed {
            log.error(format_args!(
                "{}: pid {} exited (code {}, status {})",
                self.config.name(id),
                child.pid,
                child.code,
                child.status
            ));
        } else {
            log.info(format_args!(
                "{}: exited successfully",
                self.config.name(id)
            ));
        }
        self.restart(id, failed, now, epoll, log);
    }
    /// Update readiness, timers and queued jobs; return nearest deadline.
    pub fn tick(
        &mut self,
        now: u64,
        epoll: &Fd,
        log: &Logger,
        recovery_console: bool,
    ) -> Option<u64> {
        // A global budget, rotating fairly over services with diagnostic events.
        for _ in 0..self.config.count {
            let id = self.diagnostic_cursor % self.config.count;
            self.diagnostic_cursor = (id + 1) % self.config.count;
            if self.slots[id].diagnostic_ready {
                self.slots[id].diagnostic_ready = false;
                self.drain_diagnostic(id, epoll, log);
                break;
            }
        }
        #[cfg(feature = "cgroups")]
        let mut cleanup_budget = limits::CGROUP_BUDGET;
        for id in 0..self.config.count {
            if core::mem::take(&mut self.slots[id].dirty) {
                self.check_stop_exec(id, epoll, log);
                self.check_start(id, now, epoll, log, false);
            }
            #[cfg(feature = "cgroups")]
            let slot = &mut self.slots[id];
            #[cfg(feature = "cgroups")]
            if slot.process.is_none() && slot.cleanup_after <= now && cleanup_budget > 0 {
                if let Some(group) = &slot.group {
                    cleanup_budget -= 1;
                    // Read the event file to acknowledge kernel change notifications.
                    if let Some(fd) = &slot.group_event {
                        if crate::cgroup::ack_events(fd).is_err() {
                            slot.watch_failed = true;
                            process::close_registered(epoll, &mut slot.group_event);
                        }
                    }
                    match group.retire() {
                        Ok(true) => {
                            slot.group = None;
                            process::close_registered(epoll, &mut slot.group_event);
                            slot.cleanup_error = false;
                            slot.watch_failed = false;
                        }
                        result => {
                            if let Err(e) = result {
                                if !slot.cleanup_error {
                                    log.warn(format_args!(
                                        "{}: cgroup retirement: {e}",
                                        self.config.name(id)
                                    ));
                                }
                                slot.cleanup_error = true;
                            }
                            if slot.group_event.is_none() && !slot.watch_failed {
                                if let Ok(fd) = group.watch(epoll, slot.token(GROUP_EVENT)) {
                                    slot.group_event = Some(fd);
                                }
                            }
                            slot.cleanup_after =
                                now.saturating_add(if slot.group_event.is_some() {
                                    limits::CGROUP_WATCH_FALLBACK_MS
                                } else {
                                    limits::CGROUP_RETRY_MS
                                });
                        }
                    }
                }
            }
            #[cfg(feature = "cgroups")]
            let retired = self.slots[id].group.is_none();
            #[cfg(not(feature = "cgroups"))]
            let retired = true;
            if retired && self.slots[id].process.is_none() {
                if self.slots[id].state == State::Starting
                    && self.slots[id].completion != Completion::None
                {
                    let warning = self.slots[id].completion == Completion::Warning;
                    self.slots[id].completion = Completion::None;
                    if warning {
                        self.slots[id].state = State::Active;
                        self.slots[id].reason = "Completed with warning";
                        self.slots[id].deadline = 0;
                        self.record_boot_outcome(id, Outcome::Success);
                        log.warn(format_args!(
                            "{} completed with warning",
                            self.config.name(id)
                        ));
                    } else {
                        self.active(id, log);
                    }
                } else if self.slots[id].state == State::Stopping {
                    let explicit = !self.slots[id].desired || self.slots[id].manual_restart;
                    self.restart(id, !explicit, now, epoll, log);
                }
            }
            let slot = &mut self.slots[id];
            if slot.deadline > now {
                continue;
            }
            match slot.state {
                State::Starting => {
                    slot.reason = "startup timeout";
                    log.error(format_args!("{}: startup timed out", self.config.name(id)));
                    self.fail(id, now, epoll, log);
                }
                State::Stopping if !slot.stop_phase.killed() => {
                    if let Some(p) = &slot.process {
                        match syscall::pidfd_signal(&p.pidfd, SIGKILL) {
                            Ok(()) => log.warn(format_args!(
                                "{}: sent SIGKILL after stop timeout",
                                self.config.name(id)
                            )),
                            Err(e) if e.0 == 3 => {}
                            Err(e) => {
                                log.error(format_args!("{}: SIGKILL: {e}", self.config.name(id)))
                            }
                        }
                    }
                    #[cfg(feature = "cgroups")]
                    if let Some(group) = &slot.group {
                        if let Err(e) = group.kill() {
                            log.error(format_args!("{}: cgroup kill: {e}", self.config.name(id)));
                        }
                    }
                    slot.stop_phase = slot.stop_phase.escalate();
                    slot.deadline = now.saturating_add(limits::KILL_REPORT_MS);
                }
                State::Stopping if slot.deadline != 0 => {
                    slot.reason = "termination incomplete after SIGKILL";
                    slot.deadline = 0;
                    log.warn(format_args!(
                        "{}: termination incomplete after SIGKILL",
                        self.config.name(id)
                    ));
                }
                State::Backoff => {
                    slot.state = State::Queued;
                    slot.deadline = now.saturating_add(self.config.services[id].dependency_timeout);
                }
                _ => {}
            }
        }
        if self.shutdown && !self.shutdown_frozen {
            self.shutdown_step(now, epoll, log);
        }
        if self.boot_reported && !self.shutdown && !self.console_in_use() && !recovery_console {
            log.quiet_console(false);
        }
        let mut processes = self.slots[..self.config.count]
            .iter()
            .filter(|s| s.process.is_some())
            .count();
        // At most N passes, each pass must transition at least one queued job.
        let mut transitions = 0;
        'schedule: for _ in 0..self.config.count {
            let mut changed = false;
            for id in 0..self.config.count {
                if self.shutdown || self.slots[id].state != State::Queued {
                    continue;
                }
                if self.config.services[id].after_boot && (!self.boot_reported || recovery_console)
                {
                    if self.boot_reported
                        && self.slots[id].deadline != 0
                        && now >= self.slots[id].deadline
                    {
                        self.slots[id].state = State::Failed;
                        self.slots[id].reason = "recovery console did not release";
                        self.slots[id].deadline = 0;
                        self.slots[id].desired = false;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: recovery console did not release",
                            self.config.name(id)
                        ));
                    }
                    continue;
                }
                if transitions >= limits::START_BUDGET {
                    self.wake = true;
                    break 'schedule;
                }
                #[cfg(feature = "cgroups")]
                if self.slots[id].group.is_some() {
                    if self.slots[id].deadline != 0 && self.slots[id].deadline <= now {
                        self.slots[id].state = State::Failed;
                        self.slots[id].reason = "previous cgroup not retired";
                        self.slots[id].deadline = 0;
                        changed = true;
                        transitions += 1;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: previous cgroup not retired",
                            self.config.name(id)
                        ));
                    }
                    continue;
                }
                let was_queued = self.slots[id].state;
                match self.dependencies(id) {
                    Outcome::Failure => {
                        self.slots[id].reason = "required dependency unavailable";
                        self.slots[id].state = State::Failed;
                        self.record_boot_outcome(id, Outcome::Failure);
                        log.error(format_args!(
                            "{}: required dependency unavailable",
                            self.config.name(id)
                        ));
                        changed = true;
                    }
                    Outcome::Pending => {
                        if self.slots[id].deadline != 0 && self.slots[id].deadline <= now {
                            self.slots[id].reason = "dependency wait timeout";
                            self.slots[id].state = State::Failed;
                            self.record_boot_outcome(id, Outcome::Failure);
                            log.error(format_args!(
                                "{}: dependency wait timed out",
                                self.config.name(id)
                            ));
                            changed = true;
                        }
                    }
                    Outcome::Success => {
                        if processes >= limits::PROCESSES
                            && self.config.services[id].kind != Kind::Target
                        {
                            self.slots[id].reason = "process capacity exhausted";
                            self.slots[id].state = State::Failed;
                            self.record_boot_outcome(id, Outcome::Failure);
                            log.error(format_args!(
                                "{}: managed process capacity exhausted",
                                self.config.name(id)
                            ));
                        } else {
                            self.start(id, now, epoll, log);
                            if self.slots[id].process.is_some() {
                                processes += 1;
                            }
                        }
                        changed = true;
                    }
                }
                if self.slots[id].state != was_queued {
                    transitions += 1;
                }
            }
            if !changed {
                break;
            }
        }
        if !self.shutdown
            && !self.boot_reported
            && self
                .root
                .is_some_and(|root| self.slots[root].boot_outcome != Outcome::Pending)
            && (0..self.config.count).all(|id| {
                !self.graph.selected[id]
                    || self.config.services[id].after_boot
                    || self.slots[id].boot_outcome != Outcome::Pending
            })
        {
            self.boot_reported = true;
            let success = self
                .root
                .is_some_and(|root| self.slots[root].boot_outcome == Outcome::Success);
            self.emergency = !success;
            log.finish(success);
            for id in 0..self.config.count {
                if self.config.services[id].after_boot && self.slots[id].state == State::Queued {
                    if success {
                        self.slots[id].deadline =
                            now.saturating_add(self.config.services[id].dependency_timeout);
                        self.wake = true;
                    } else {
                        self.slots[id].state = State::Inactive;
                        self.slots[id].desired = false;
                        self.slots[id].deadline = 0;
                        self.slots[id].boot_outcome = Outcome::Failure;
                    }
                }
            }
            if success && self.console_in_use() {
                log.quiet_console(true);
            }
        }
        if self
            .reload
            .as_ref()
            .is_some_and(|r| !r.cancelled && now >= r.deadline)
        {
            if let Some(worker) = &mut self.reload {
                worker.cancelled = true;
                let _ = syscall::pidfd_signal(&worker.pidfd, SIGKILL);
                log.error(format_args!("Configuration reload timed out"));
            }
        }
        let mut nearest = self
            .reload
            .as_ref()
            .filter(|r| !r.cancelled)
            .map(|r| r.deadline);
        #[cfg(feature = "cgroups")]
        for slot in &self.slots[..self.config.count] {
            if slot.process.is_none() && slot.group.is_some() {
                nearest = Some(nearest.map_or(slot.cleanup_after, |d| d.min(slot.cleanup_after)));
            }
        }
        for (id, slot) in self.slots[..self.config.count].iter().enumerate() {
            if self.config.services[id].after_boot
                && slot.state == State::Queued
                && !self.boot_reported
            {
                continue;
            }
            if slot.deadline != 0
                && matches!(
                    slot.state,
                    State::Starting | State::Stopping | State::Backoff | State::Queued
                )
            {
                nearest = Some(nearest.map_or(slot.deadline, |v: u64| v.min(slot.deadline)));
            }
        }
        if !self.shutdown && !self.boot_reported {
            // Animate only a single pending operation, and only if every
            // selected service redirects output away from the boot console.
            // Otherwise a long operation receives one ordinary pending line.
            let mut spinner = None;
            for id in 0..self.config.count {
                let slot = &mut self.slots[id];
                if slot.state != State::Starting {
                    continue;
                }
                let began = slot
                    .deadline
                    .saturating_sub(self.config.services[id].start_timeout);
                let show_at = began.saturating_add(200);
                if now < show_at {
                    nearest = Some(nearest.map_or(show_at, |v| v.min(show_at)));
                    continue;
                }
                if self.animate && log.can_animate() {
                    if spinner.is_none() {
                        spinner = Some(id);
                    }
                } else if !slot.announced {
                    log.starting(format_args!("Starting {}", self.config.name(id)));
                    slot.announced = true;
                }
            }
            if let Some(id) = spinner {
                if now >= self.next_frame {
                    log.progress(
                        format_args!("Starting {}", self.config.name(id)),
                        (now / 200) as usize,
                    );
                    self.next_frame = now.saturating_add(200);
                }
                nearest = Some(nearest.map_or(self.next_frame, |v| v.min(self.next_frame)));
            }
        }
        nearest
    }
}

impl Manager<'_> {
    pub fn work_pending(&mut self) -> bool {
        core::mem::take(&mut self.wake)
            || self.slots[..self.config.count]
                .iter()
                .any(|s| s.dirty || s.diagnostic_ready)
    }
    pub fn emergency(&self) -> bool {
        self.emergency
    }
    pub fn console_in_use(&self) -> bool {
        (0..self.config.count).any(|i| {
            self.slots[i].process.is_some()
                && (!self.config.services[i].null_input
                    || !self.config.cstr(self.config.services[i].tty).is_empty())
        })
    }
    pub fn shutting_down(&self) -> bool {
        self.shutdown
    }
    pub fn count(&self) -> usize {
        self.config.count
    }
    fn transaction_busy(&self) -> bool {
        self.reload.as_ref().is_some_and(|r| !r.cancelled)
            || self.slots[..self.config.count]
                .iter()
                .any(|s| matches!(s.state, State::Queued | State::Starting | State::Stopping))
    }
    pub fn request_start(
        &mut self,
        id: usize,
        now: u64,
        log: &Logger,
    ) -> core::result::Result<(), &'static str> {
        if self.shutdown {
            return Err("shutdown in progress");
        }
        if self.reload.as_ref().is_some_and(|r| !r.cancelled) {
            return Err("reload in progress; retry");
        }
        if self.slots[id].state == State::Stopping {
            return Err("service stopping; use restart");
        }
        if matches!(self.slots[id].state, State::Queued | State::Starting)
            || (self.slots[id].state == State::Active
                && self.config.services[id].kind != Kind::Target)
        {
            return Ok(());
        }
        let graph = Graph::build(self.config, id);
        if self.conflicts(&graph) {
            return Err("dependency cycle in pending jobs");
        }
        self.queue_closure(&graph, id, now, false);
        self.wake = true;
        log.info(format_args!("Queued {}", self.config.name(id)));
        Ok(())
    }
    fn conflicts(&self, graph: &Graph) -> bool {
        let mut selected = graph.selected;
        for i in 0..self.config.count {
            if matches!(
                self.slots[i].state,
                State::Queued | State::Starting | State::Backoff
            ) {
                selected[i] = true;
            }
        }
        Graph::has_cycle(self.config, selected)
    }
    fn queue_closure(&mut self, graph: &Graph, root: usize, now: u64, skip_root: bool) {
        for i in 0..self.config.count {
            if !graph.selected[i] || (skip_root && i == root) {
                continue;
            }
            let slot = &mut self.slots[i];
            if slot.state == State::Active
                && !(i == root && self.config.services[i].kind == Kind::Target)
            {
                continue;
            }
            // A dependency pull-in cannot bypass another service's backoff
            // or exhausted restart budget. An explicit request can retry it.
            if i != root
                && (slot.state == State::Backoff
                    || (slot.state == State::Failed && slot.reason == "restart rate limit"))
            {
                continue;
            }
            // Do not overwrite another operation or a still-owned process.
            if matches!(
                slot.state,
                State::Queued | State::Starting | State::Stopping
            ) || slot.process.is_some()
            {
                continue;
            }
            slot.state = State::Queued;
            if !self.boot_reported {
                slot.boot_outcome = Outcome::Pending;
            }
            slot.attempt_failed = false;
            slot.desired = true;
            slot.start_count = 0;
            slot.manual_restart = false;
            slot.deadline = now.saturating_add(self.config.services[i].dependency_timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_attempt_not_boot_result() {
        let mut slot = Slot::EMPTY;
        slot.boot_outcome = Outcome::Success;
        slot.state = State::Starting;
        assert_eq!(slot.dependency_outcome(Relation::Wants), Outcome::Pending);
        slot.state = State::Backoff;
        slot.attempt_failed = true;
        assert_eq!(
            slot.dependency_outcome(Relation::Requires),
            Outcome::Failure
        );
        slot.attempt_failed = false;
        assert_eq!(
            slot.dependency_outcome(Relation::Requires),
            Outcome::Pending
        );
        slot.state = State::Stopping;
        slot.manual_restart = true;
        assert_eq!(slot.dependency_outcome(Relation::Wants), Outcome::Pending);
        assert_eq!(
            slot.dependency_outcome(Relation::Requires),
            Outcome::Pending
        );
        slot.manual_restart = false;
        assert_eq!(
            slot.dependency_outcome(Relation::Requires),
            Outcome::Failure
        );
    }
    #[test]
    fn registration_generation_changes_token() {
        let mut slot = Slot::EMPTY;
        slot.handle = 17;
        slot.generation = 1;
        let old = slot.token(PID_EVENT);
        assert_ne!(old, slot.token(EXEC_EVENT));
        slot.generation += 1;
        assert_ne!(old, slot.token(PID_EVENT));
        assert_eq!((old >> 8) & 0xffff, 17);
    }
}
