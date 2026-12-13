//! The single event-loop owner of mutable service state. A service has one
//! managed main process at a time; adopted orphans are reaped independently.
mod events;
mod lifecycle;
mod reload;
mod schedule;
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
    syscall::{self, ChildExit, Errno, Fd, Result},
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceId(u16);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Handle(u16);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum EventSource {
    Pid = 16,
    Exec = 17,
    Ready = 18,
    Stderr = 19,
    #[cfg(feature = "cgroups")]
    Group = 20,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EventToken(u64);
impl EventToken {
    fn new(generation: u64, handle: Handle, source: EventSource) -> Self {
        Self(((generation & ((1u64 << 40) - 1)) << 24) | (u64::from(handle.0) << 8) | source as u64)
    }
    fn handle(self) -> Handle {
        Handle((self.0 >> 8) as u16)
    }
    fn source(self) -> Option<EventSource> {
        Some(match self.0 as u8 {
            16 => EventSource::Pid,
            17 => EventSource::Exec,
            18 => EventSource::Ready,
            19 => EventSource::Stderr,
            #[cfg(feature = "cgroups")]
            20 => EventSource::Group,
            _ => return None,
        })
    }
}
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reason {
    None,
    RestartLimit,
    Registration,
    Spawn,
    #[cfg(feature = "cgroups")]
    CgroupCreation,
    Exec,
    ExecReport,
    ReadinessEof,
    ReadinessChannel,
    PidfdReadiness,
    StopExec,
    StopReport,
    StopFailed,
    Warning,
    StartupTimeout,
    TerminationIncomplete,
    ConsoleBusy,
    #[cfg(feature = "cgroups")]
    CgroupNotRetired,
    DependencyUnavailable,
    DependencyTimeout,
    ProcessCapacity,
    StopRegistration,
}
impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::None => "",
            Self::RestartLimit => "restart rate limit",
            Self::Registration => "process registration failed",
            Self::Spawn => "process creation failed",
            #[cfg(feature = "cgroups")]
            Self::CgroupCreation => "cgroup creation failed",
            Self::Exec => "child setup or exec failed",
            Self::ExecReport => "exec reporting failed",
            Self::ReadinessEof => "readiness pipe closed before newline",
            Self::ReadinessChannel => "readiness channel failed",
            Self::PidfdReadiness => "pidfd readiness check failed",
            Self::StopExec => "stop command execution failed",
            Self::StopReport => "stop command report failed",
            Self::StopFailed => "stop command failed",
            Self::Warning => "Completed with warning",
            Self::StartupTimeout => "startup timeout",
            Self::TerminationIncomplete => "termination incomplete after SIGKILL",
            Self::ConsoleBusy => "recovery console did not release",
            #[cfg(feature = "cgroups")]
            Self::CgroupNotRetired => "previous cgroup not retired",
            Self::DependencyUnavailable => "required dependency unavailable",
            Self::DependencyTimeout => "dependency wait timeout",
            Self::ProcessCapacity => "process capacity exhausted",
            Self::StopRegistration => "stop registration failed",
        }
    }
}
struct Slot {
    handle: Option<Handle>,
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
    reason: Reason,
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
    fn token(&self, source: EventSource) -> EventToken {
        EventToken::new(
            self.generation,
            self.handle.expect("unassigned service handle"),
            source,
        )
    }
    const EMPTY: Self = Self {
        handle: None,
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
        reason: Reason::None,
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
type SlotStorage =
    yaid_common::storage::StaticStorage<core::mem::MaybeUninit<[Slot; limits::SERVICES]>>;
static SLOTS: SlotStorage = SlotStorage::new(core::mem::MaybeUninit::uninit());
static STAGED_SLOTS: SlotStorage = SlotStorage::new(core::mem::MaybeUninit::uninit());

fn initialize_slots(
    storage: &'static mut core::mem::MaybeUninit<[Slot; limits::SERVICES]>,
) -> &'static mut [Slot; limits::SERVICES] {
    let ptr = storage.as_mut_ptr().cast::<Slot>();
    for i in 0..limits::SERVICES {
        // SAFETY: the claim is exclusive and all elements are initialized in place.
        unsafe {
            ptr.add(i).write(Slot::EMPTY);
        }
    }
    // SAFETY: every element has been initialized, and the storage is exclusive.
    unsafe { storage.assume_init_mut() }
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
    handles: [Option<ServiceId>; limits::SERVICES],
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
    /// single-threaded for the manager lifetime.
    pub unsafe fn boot(
        config: &'a mut Config,
        staging: &'a mut Config,
        root: Option<usize>,
        log: &Logger,
    ) -> Self {
        let slots = initialize_slots(SLOTS.try_claim().expect("slot storage already claimed"));
        let staging_slots = initialize_slots(
            STAGED_SLOTS
                .try_claim()
                .expect("staging slots already claimed"),
        );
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
            handles: [None; limits::SERVICES],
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
                if d.id().is_none() && d.relation == Relation::Wants {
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
        self.slots[id].reason = Reason::None;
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
            let Some(dep) = d.id() else {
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
                    || (slot.state == State::Failed && slot.reason == Reason::RestartLimit))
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
            // A retry changes the current attempt, not its first boot outcome.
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
    fn manual_retry_keeps_first_boot_outcome() {
        let mut config = Config::new();
        let mut staging = Config::new();
        config.cgroups = false;
        crate::config::parse_service(&mut config, "default.target", "[service]\ntype=target")
            .unwrap();
        let log = Logger::validation();
        // This is the only host test that claims the manager's static slots.
        let mut manager = unsafe { Manager::boot(&mut config, &mut staging, Some(0), &log) };
        for outcome in [Outcome::Failure, Outcome::Success] {
            manager.slots[0].state = State::Failed;
            manager.slots[0].boot_outcome = outcome;
            manager.request_start(0, 100, &log).unwrap();
            assert_eq!(manager.slots[0].state, State::Queued);
            assert_eq!(manager.slots[0].boot_outcome, outcome);
            let mut out = yaid_common::fixed::TextBuffer::<1024>::new();
            manager.detail(0, 100, &mut out);
            let text = core::str::from_utf8(out.as_bytes()).unwrap();
            assert!(text.contains("Starts in rate history: 0"));
            assert!(text.contains("Deadline remaining:"));
            assert!(!out.truncated());
            let mut json = yaid_common::fixed::TextBuffer::<512>::new();
            manager.json_status(0, &mut json);
            assert_eq!(json.as_bytes(), b"{\"name\":\"default.target\",\"state\":\"Queued\",\"pid\":null,\"reason\":\"\",\"starts_in_history\":0,\"last_exit\":null}");
            assert_eq!(manager.observed_state(0), b"Pending");
        }
    }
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
        slot.handle = Some(Handle(17));
        slot.generation = 1;
        let old = slot.token(EventSource::Pid);
        assert_ne!(old, slot.token(EventSource::Exec));
        slot.generation += 1;
        assert_ne!(old, slot.token(EventSource::Pid));
        assert_eq!(old.handle(), Handle(17));
        assert_eq!(old.source(), Some(EventSource::Pid));
        assert_eq!(EventToken(4).source(), None);
    }
}
