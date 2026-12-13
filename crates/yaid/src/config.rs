//! Bounded INI subset. All strings are NUL-terminated in a fixed byte pool.
//! Reloads are parsed separately before replacing the live configuration.
use crate::{limits, logging::Logger};
use core::{ffi::CStr, fmt, str};
use yaid_common::{
    abi::*,
    syscall::{self, Errno},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Simple,
    Oneshot,
    Notify,
    Forking,
    Target,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Restart {
    Never,
    Always,
    Failure,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Relation {
    After,
    Requires,
    Wants,
}
#[derive(Clone, Copy, Default, Debug)]
pub struct Text {
    offset: u32,
    length: u32,
}
impl Text {
    pub const EMPTY: Self = Self {
        offset: 0,
        length: 0,
    };
}
#[derive(Clone, Copy, Debug)]
pub struct Dependency {
    pub name: Text,
    pub relation: Relation,
    pub id: Option<usize>,
}
impl Dependency {
    const EMPTY: Self = Self {
        name: Text::EMPTY,
        relation: Relation::After,
        id: None,
    };
}
#[derive(Clone, Copy)]
pub struct Service {
    pub name: Text,
    pub kind: Kind,
    pub exec: Text,
    pub cwd: Text,
    pub pid_file: Text,
    pub tty: Text,
    pub stop_exec: Text,
    pub stop_args: [Text; limits::ARGUMENTS],
    pub stop_argc: usize,
    pub args: [Text; limits::ARGUMENTS],
    pub argc: usize,
    pub env: [Text; limits::ENVIRONMENT],
    pub envc: usize,
    pub deps: [Dependency; limits::DEPENDENCIES],
    pub depc: usize,
    pub uid: u32,
    pub gid: u32,
    pub groups: [u32; limits::GROUPS],
    pub groupc: usize,
    pub umask: u32,
    pub null_output: bool,
    pub stderr_log: bool,
    pub cgroup: bool,
    pub warn_exit: u8,
    pub success_exit: u8,
    pub ready_fd: u16,
    pub stop_signal: i32,
    pub dependency_timeout: u64,
    pub null_input: bool,
    pub after_boot: bool,
    pub restart: Restart,
    pub delay: u64,
    pub interval: u64,
    pub limit: usize,
    pub start_timeout: u64,
    pub stop_timeout: u64,
}
impl Service {
    const EMPTY: Self = Self {
        name: Text::EMPTY,
        kind: Kind::Simple,
        exec: Text::EMPTY,
        cwd: Text::EMPTY,
        pid_file: Text::EMPTY,
        tty: Text::EMPTY,
        stop_exec: Text::EMPTY,
        stop_args: [Text::EMPTY; limits::ARGUMENTS],
        stop_argc: 0,
        args: [Text::EMPTY; limits::ARGUMENTS],
        argc: 0,
        env: [Text::EMPTY; limits::ENVIRONMENT],
        envc: 0,
        deps: [Dependency::EMPTY; limits::DEPENDENCIES],
        depc: 0,
        uid: 0,
        gid: 0,
        groups: [0; limits::GROUPS],
        groupc: 0,
        umask: 0,
        null_output: false,
        stderr_log: false,
        cgroup: false,
        warn_exit: 0,
        success_exit: 0,
        ready_fd: 0,
        stop_signal: 0,
        dependency_timeout: 0,
        null_input: false,
        after_boot: false,
        restart: Restart::Never,
        delay: 0,
        interval: 0,
        limit: 0,
        start_timeout: 0,
        stop_timeout: 0,
    };
    fn defaults(name: Text) -> Self {
        Self {
            name,
            null_input: true,
            cgroup: true,
            umask: 0o022,
            delay: 1000,
            interval: 60_000,
            limit: 5.min(limits::RESTART_HISTORY),
            start_timeout: 30_000,
            stop_timeout: 10_000,
            stop_signal: 15,
            dependency_timeout: limits::DEPENDENCY_WAIT_MS,
            ..Self::EMPTY
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RootRemount {
    Keep,
    Ro,
    Rw,
}
impl RootRemount {
    pub fn readonly(self) -> Option<bool> {
        match self {
            Self::Keep => None,
            Self::Ro => Some(true),
            Self::Rw => Some(false),
        }
    }
}
pub struct Config {
    pool: [u8; limits::STRINGS],
    used: usize,
    pub services: [Service; limits::SERVICES],
    pub count: usize,
    sorted: bool,
    pub target: Text,
    pub hostname: Text,
    pub cgroups: bool,
    pub root_remount: RootRemount,
}
impl Config {
    pub const fn new() -> Self {
        Self {
            pool: [0; limits::STRINGS],
            used: 0,
            services: [Service::EMPTY; limits::SERVICES],
            count: 0,
            sorted: false,
            target: Text::EMPTY,
            hostname: Text::EMPTY,
            cgroups: false,
            root_remount: RootRemount::Keep,
        }
    }
    pub fn reset(&mut self) {
        self.used = 0;
        self.count = 0;
        self.sorted = false;
        self.target = Text::EMPTY;
        self.hostname = Text::EMPTY;
        self.cgroups = true;
        self.root_remount = RootRemount::Keep;
    }
    fn store(&mut self, value: &str) -> Result<Text, &'static str> {
        if value.as_bytes().contains(&0) {
            return Err("embedded NUL");
        }
        if value.is_empty() {
            return Ok(Text::EMPTY);
        }
        self.used = self.used.max(1);
        let end = self
            .used
            .checked_add(value.len())
            .and_then(|n| n.checked_add(1))
            .ok_or("string capacity")?;
        if end > self.pool.len() {
            return Err("string capacity");
        }
        let result = Text {
            offset: self.used as u32,
            length: value.len() as u32,
        };
        self.pool[self.used..end - 1].copy_from_slice(value.as_bytes());
        self.pool[end - 1] = 0;
        self.used = end;
        Ok(result)
    }
    pub fn text(&self, value: Text) -> &str {
        str::from_utf8(self.cstr(value).to_bytes()).unwrap_or("")
    }
    pub fn cstr(&self, value: Text) -> &CStr {
        let start = value.offset as usize;
        CStr::from_bytes_with_nul(&self.pool[start..start + value.length as usize + 1])
            .unwrap_or(c"")
    }
    pub fn name(&self, id: usize) -> &str {
        self.text(self.services[id].name)
    }
    pub fn find(&self, name: &str) -> Option<usize> {
        if !self.sorted {
            return (0..self.count).find(|&id| self.name(id) == name);
        }
        self.services[..self.count]
            .binary_search_by(|def| self.text(def.name).cmp(name))
            .ok()
    }
    fn absolute(&mut self, value: &str) -> Result<Text, &'static str> {
        if !value.starts_with('/') || value.len() >= limits::PATH_BYTES {
            return Err("expected bounded absolute path");
        }
        self.store(value)
    }
}

#[derive(Debug)]
pub struct ParseError {
    pub line: usize,
    pub reason: &'static str,
}
impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= limits::NAME_BYTES
        && !name.starts_with('.')
        && (name.ends_with(".service") || name.ends_with(".target"))
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}
fn duration(value: &str) -> Result<u64, &'static str> {
    let (number, factor) = if let Some(n) = value.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = value.strip_suffix('s') {
        (n, 1000)
    } else if let Some(n) = value.strip_suffix('m') {
        (n, 60_000)
    } else {
        return Err("duration needs ms, s or m");
    };
    let ms = number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or("invalid duration")?;
    if ms == 0 || ms > 86_400_000 {
        return Err("duration outside 1ms..24h");
    }
    Ok(ms)
}
fn number(value: &str) -> Result<u32, &'static str> {
    value.parse().map_err(|_| "invalid unsigned integer")
}

/// No inline comments or shell interpolation. Quoted values support a small
/// literal escape vocabulary; unquoted values are trimmed, not tokenized.
fn value<'a>(input: &'a str, scratch: &'a mut [u8]) -> Result<&'a str, &'static str> {
    let input = input.trim();
    if !input.starts_with('"') {
        return Ok(input);
    }
    if input.len() < 2 || !input.ends_with('"') {
        return Err("unterminated quoted value");
    }
    let mut pos = 0;
    let mut chars = input.as_bytes()[1..input.len() - 1].iter().copied();
    while let Some(mut byte) = chars.next() {
        if byte == b'"' {
            return Err("unescaped quote");
        }
        if byte == b'\\' {
            byte = match chars.next() {
                Some(b'\\') => b'\\',
                Some(b'"') => b'"',
                Some(b'n') => b'\n',
                Some(b't') => b'\t',
                _ => return Err("unknown escape"),
            };
        }
        *scratch.get_mut(pos).ok_or("value too long")? = byte;
        pos += 1;
    }
    str::from_utf8(&scratch[..pos]).map_err(|_| "invalid UTF-8")
}

fn lines(
    input: &str,
    mut field: impl FnMut(&str, &str, &str) -> Result<(), &'static str>,
) -> Result<(), ParseError> {
    let mut section = "";
    let mut scratch = [0u8; limits::PATH_BYTES];
    for (index, line) in input.lines().enumerate() {
        let err = |reason| ParseError {
            line: index + 1,
            reason,
        };
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or_else(|| err("invalid section"))?;
            if !matches!(
                section,
                "yaid" | "service" | "dependencies" | "restart" | "timeouts" | "stop"
            ) {
                return Err(err("unknown section"));
            }
            field(section, "", "").map_err(err)?;
            continue;
        }
        let (key, raw) = line
            .split_once('=')
            .ok_or_else(|| err("expected key = value"))?;
        if key.trim().is_empty() {
            return Err(err("empty key"));
        }
        let val = value(raw, &mut scratch).map_err(err)?;
        if val.len() >= limits::PATH_BYTES || val.as_bytes().contains(&0) {
            return Err(err("value too long or contains NUL"));
        }
        field(section, key.trim(), val).map_err(err)?;
    }
    Ok(())
}

fn parse_global(config: &mut Config, input: &str) -> Result<(), ParseError> {
    let mut seen = 0u8;
    lines(input, |section, key, val| {
        if section != "yaid" {
            return Err("expected [yaid]");
        }
        let bit = match key {
            "" => return Ok(()),
            "default_target" => 1,
            "hostname" => 2,
            "cgroups" => 4,
            "root_remount" => 8,
            _ => return Err("unknown global key"),
        };
        if seen & bit != 0 {
            return Err("duplicate key");
        }
        seen |= bit;
        if bit == 1 {
            if !valid_name(val) || !val.ends_with(".target") {
                return Err("invalid default target");
            }
            config.target = config.store(val)?;
        } else if bit == 8 {
            config.root_remount = match val {
                "keep" => RootRemount::Keep,
                "ro" => RootRemount::Ro,
                "rw" => RootRemount::Rw,
                _ => return Err("expected keep, ro or rw"),
            };
        } else if bit == 4 {
            config.cgroups = match val {
                "true" => true,
                "false" => false,
                _ => return Err("expected true or false"),
            };
        } else {
            if val.is_empty()
                || val.len() > 64
                || !val
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            {
                return Err("invalid hostname");
            }
            config.hostname = config.store(val)?;
        }
        Ok(())
    })
}

pub(crate) fn parse_service(
    config: &mut Config,
    name: &str,
    input: &str,
) -> Result<(), ParseError> {
    let fail = |reason| ParseError { line: 0, reason };
    if !valid_name(name) {
        return Err(fail("invalid service filename"));
    }
    if config.count == limits::SERVICES {
        return Err(fail("service capacity"));
    }
    if config.find(name).is_some() {
        return Err(fail("duplicate service"));
    }
    let checkpoint = config.used;
    let result = (|| {
        let mut s = Service::defaults(config.store(name).map_err(fail)?);
        let mut seen = 0u32;
        let mut pipe = false;
        lines(input, |section, key, val| {
            if key.is_empty() {
                return if section == "yaid" {
                    Err("invalid service section")
                } else {
                    Ok(())
                };
            }
            let bit = match (section, key) {
                ("service", "type") => 1,
                ("service", "exec") => 2,
                ("service", "cwd") => 3,
                ("service", "pid_file") => 4,
                ("service", "uid") => 5,
                ("service", "gid") => 6,
                ("service", "umask") => 7,
                ("service", "output") => 8,
                ("restart", "policy") => 9,
                ("restart", "delay") => 10,
                ("restart", "interval") => 11,
                ("restart", "limit") => 12,
                ("timeouts", "start") => 13,
                ("timeouts", "stop") => 14,
                ("service", "input") => 15,
                ("service", "tty") => 16,
                ("stop", "exec") => 17,
                ("service", "cgroup") => 18,
                ("service", "stderr") => 19,
                ("service", "warn_exit") => 20,
                ("service", "success_exit") => 21,
                ("service", "readiness") => 22,
                ("service", "ready_fd") => 23,
                ("service", "stop_signal") => 24,
                ("timeouts", "dependency") => 25,
                ("service", "after_boot") => 26,
                ("stop", "arg") => 0,
                ("service", "arg" | "env" | "group")
                | ("dependencies", "requires" | "wants" | "after") => 0,
                _ => return Err("unknown key"),
            };
            if bit != 0 {
                if seen & (1 << bit) != 0 {
                    return Err("duplicate key");
                }
                seen |= 1 << bit;
            }
            match (section, key) {
                ("service", "type") => {
                    s.kind = match val {
                        "simple" => Kind::Simple,
                        "oneshot" => Kind::Oneshot,
                        "notify" => Kind::Notify,
                        "forking" => Kind::Forking,
                        "target" => Kind::Target,
                        _ => return Err("unknown service type"),
                    }
                }
                ("service", "exec") => s.exec = config.absolute(val)?,
                ("service", "cwd") => s.cwd = config.absolute(val)?,
                ("service", "tty") => {
                    if !val.starts_with("/dev/") {
                        return Err("tty must be under /dev");
                    }
                    s.tty = config.absolute(val)?;
                }
                ("stop", "exec") => s.stop_exec = config.absolute(val)?,
                ("stop", "arg") => {
                    *s.stop_args
                        .get_mut(s.stop_argc)
                        .ok_or("stop argument capacity")? = config.store(val)?;
                    s.stop_argc += 1;
                }
                ("service", "pid_file") => s.pid_file = config.absolute(val)?,
                ("service", "uid") => {
                    s.uid = number(val)?;
                    if s.uid == u32::MAX {
                        return Err("invalid UID");
                    }
                }
                ("service", "gid") => {
                    s.gid = number(val)?;
                    if s.gid == u32::MAX {
                        return Err("invalid GID");
                    }
                }
                ("service", "group") => {
                    let n = number(val)?;
                    if n == u32::MAX {
                        return Err("invalid group");
                    }
                    *s.groups.get_mut(s.groupc).ok_or("group capacity")? = n;
                    s.groupc += 1;
                }
                ("service", "umask") => {
                    s.umask = u32::from_str_radix(val, 8).map_err(|_| "invalid octal umask")?;
                    if s.umask > 0o777 {
                        return Err("invalid umask");
                    }
                }
                ("service", "cgroup") => {
                    s.cgroup = match val {
                        "true" => true,
                        "false" => false,
                        _ => return Err("invalid cgroup value"),
                    };
                }
                ("service", "warn_exit") => {
                    s.warn_exit =
                        u8::try_from(number(val)?).map_err(|_| "invalid warning exit status")?;
                    if s.warn_exit == 0 {
                        return Err("warning exit status must be nonzero");
                    }
                }
                ("service", "success_exit") => {
                    s.success_exit =
                        u8::try_from(number(val)?).map_err(|_| "invalid success exit status")?;
                }
                ("service", "readiness") => {
                    pipe = match val {
                        "pipe" => true,
                        "socket" => false,
                        _ => return Err("invalid readiness mechanism"),
                    };
                }
                ("service", "ready_fd") => {
                    s.ready_fd = u16::try_from(number(val)?).map_err(|_| "invalid ready fd")?;
                    if !(3..=1023).contains(&s.ready_fd) {
                        return Err("ready fd must be 3..1023");
                    }
                }
                ("service", "stop_signal") => {
                    s.stop_signal =
                        i32::try_from(number(val)?).map_err(|_| "invalid stop signal")?;
                    if !(1..=64).contains(&s.stop_signal) || matches!(s.stop_signal, 19..=22) {
                        return Err("invalid stop signal");
                    }
                }
                ("timeouts", "dependency") => {
                    s.dependency_timeout = duration(val)?;
                }
                ("service", "stderr") => {
                    s.stderr_log = match val {
                        "inherit" => false,
                        "log" => true,
                        _ => return Err("invalid stderr destination"),
                    };
                }
                ("service", "output") => {
                    s.null_output = match val {
                        "console" => false,
                        "null" => true,
                        _ => return Err("unknown output"),
                    }
                }
                ("service", "after_boot") => {
                    s.after_boot = match val {
                        "true" => true,
                        "false" => false,
                        _ => return Err("invalid after_boot value"),
                    };
                }
                ("service", "input") => {
                    s.null_input = match val {
                        "console" => false,
                        "null" => true,
                        _ => return Err("unknown input"),
                    }
                }
                ("service", "arg") => {
                    *s.args.get_mut(s.argc).ok_or("argument capacity")? = config.store(val)?;
                    s.argc += 1;
                }
                ("service", "env") => {
                    let (key, _) = val.split_once('=').ok_or("expected NAME=value")?;
                    if key.is_empty()
                        || key == "NOTIFY_SOCKET"
                        || !key.bytes().enumerate().all(|(i, b)| {
                            b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                        })
                    {
                        return Err("invalid or reserved environment name");
                    }
                    if s.env[..s.envc].iter().any(|e| {
                        config
                            .text(*e)
                            .split_once('=')
                            .is_some_and(|(k, _)| k == key)
                    }) {
                        return Err("duplicate environment name");
                    }
                    *s.env.get_mut(s.envc).ok_or("environment capacity")? = config.store(val)?;
                    s.envc += 1;
                }
                ("dependencies", k) => {
                    if !valid_name(val) {
                        return Err("invalid dependency name");
                    }
                    let relation = match k {
                        "requires" => Relation::Requires,
                        "wants" => Relation::Wants,
                        _ => Relation::After,
                    };
                    if s.deps[..s.depc]
                        .iter()
                        .any(|d| d.relation == relation && config.text(d.name) == val)
                    {
                        return Err("duplicate dependency");
                    }
                    *s.deps.get_mut(s.depc).ok_or("dependency capacity")? = Dependency {
                        name: config.store(val)?,
                        relation,
                        id: None,
                    };
                    s.depc += 1;
                }
                ("restart", "policy") => {
                    s.restart = match val {
                        "never" => Restart::Never,
                        "always" => Restart::Always,
                        "on-failure" => Restart::Failure,
                        _ => return Err("invalid restart policy"),
                    }
                }
                ("restart", "delay") => s.delay = duration(val)?,
                ("restart", "interval") => s.interval = duration(val)?,
                ("restart", "limit") => {
                    s.limit = number(val)? as usize;
                    if s.limit == 0 || s.limit > limits::RESTART_HISTORY {
                        return Err("restart limit outside capacity");
                    }
                }
                ("timeouts", "start") => s.start_timeout = duration(val)?,
                ("timeouts", "stop") => s.stop_timeout = duration(val)?,
                _ => return Err("unknown key"),
            }
            Ok(())
        })?;
        if seen & (1 << 1) == 0 {
            return Err(fail("missing service type"));
        }
        if (s.kind == Kind::Target) != name.ends_with(".target") {
            return Err(fail("type and filename disagree"));
        }
        if (s.stop_exec.length != 0 || s.stop_argc != 0)
            && (s.kind != Kind::Oneshot || s.stop_exec.length == 0)
        {
            return Err(fail("stop commands require a oneshot and stop exec"));
        }
        if s.kind == Kind::Target {
            if seen & !((1 << 1) | (1 << 25)) != 0 || s.argc != 0 || s.envc != 0 || s.groupc != 0 {
                return Err(fail(
                    "target supports only type, dependencies and dependency timeout",
                ));
            }
        } else if s.exec.length == 0 {
            return Err(fail("missing exec"));
        }
        if (s.kind == Kind::Forking) != (s.pid_file.length != 0) {
            return Err(fail("pid_file required only for forking"));
        }
        if s.kind == Kind::Forking {
            let path = config.text(s.pid_file);
            if !path.starts_with("/run/")
                || path[5..]
                    .split('/')
                    .any(|p| p.is_empty() || p == "." || p == "..")
            {
                return Err(fail("pid_file must be a canonical path under /run"));
            }
        }
        if (seen & (1 << 5) != 0) != (seen & (1 << 6) != 0) {
            return Err(fail("specify uid and gid together"));
        }
        if seen & ((1 << 22) | (1 << 23)) != 0 && s.kind != Kind::Notify {
            return Err(fail("readiness requires notify"));
        }
        if s.ready_fd != 0 && !pipe {
            return Err(fail("ready_fd requires readiness=pipe"));
        }
        if pipe && s.ready_fd == 0 {
            s.ready_fd = 3;
        }
        if s.success_exit != 0 && s.success_exit == s.warn_exit {
            return Err(fail("success and warning exit status overlap"));
        }
        if s.warn_exit != 0 && s.kind != Kind::Oneshot {
            return Err(fail("warn_exit requires oneshot"));
        }
        if s.after_boot && (s.kind != Kind::Simple || (s.null_input && s.tty.length == 0)) {
            return Err(fail("after_boot requires an interactive simple service"));
        }
        if s.kind == Kind::Oneshot && s.restart == Restart::Always {
            return Err(fail("oneshot cannot restart always"));
        }
        config.sorted = false;
        config.services[config.count] = s;
        config.count += 1;
        Ok(())
    })();
    if result.is_err() {
        config.used = checkpoint;
    }
    result
}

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
fn account_definition(total: &mut usize, name: usize, len: usize) -> Result<(), Errno> {
    *total = total
        .checked_add(8)
        .and_then(|n| n.checked_add(name))
        .and_then(|n| n.checked_add(len))
        .ok_or(Errno(7))?;
    if *total > limits::CONFIG_SNAPSHOT_BYTES {
        return Err(Errno(7));
    }
    Ok(())
}
fn scan_files(
    mut visit: impl FnMut(&str, Result<&str, Errno>) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut data = [0u8; limits::CONFIG_BYTES];
    let mut total = 0;
    let base = syscall::open(
        c"/etc/yaid",
        O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
    )?;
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
                return Err(Errno(7));
            }
            let Ok(name) = entry.name.to_str() else {
                continue;
            };
            if !valid_name(name) {
                continue;
            }
            definitions += 1;
            if definitions > limits::SERVICES {
                return Err(Errno(7));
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
    let loaded = scan_files(|name, data| {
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
                            return Err(Errno(7));
                        }
                    }
                }
                Err(e) => log.error(format_args!("{name}: read failed: {e}")),
            }
        }
        Ok(())
    });
    if loaded == Err(Errno(7)) {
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
    scan_files(|name, data| {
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
            return Err(Errno(7));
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
fn finalize(config: &mut Config, log: &Logger) {
    let pool = &config.pool;
    config.services[..config.count].sort_unstable_by(|a, b| {
        let bytes = |t: Text| &pool[t.offset as usize..t.offset as usize + t.length as usize];
        bytes(a.name).cmp(bytes(b.name))
    });
    config.sorted = true;
    for i in 0..config.count {
        for j in 0..config.services[i].depc {
            let d = config.services[i].deps[j];
            config.services[i].deps[j].id = config.find(config.text(d.name));
        }
    }
    log.info(format_args!("Loaded {} services", config.count));
}

/// Deferred console services are optional direct wants of the boot target.
/// No other service may depend on one: otherwise deferral could deadlock
/// boot or falsely satisfy a required dependency.
fn validate_handover(config: &Config, log: &Logger) -> Result<(), Errno> {
    let root = config.find(config.text(config.target));
    for id in 0..config.count {
        if !config.services[id].after_boot {
            continue;
        }
        let mut wanted = false;
        for owner in 0..config.count {
            let def = &config.services[owner];
            for dep in &def.deps[..def.depc] {
                if dep.id != Some(id) {
                    continue;
                }
                if Some(owner) != root || dep.relation != Relation::Wants {
                    log.error(format_args!(
                        "{}: after_boot may only be wanted by the default target",
                        config.name(id)
                    ));
                    return Err(Errno::EINVAL);
                }
                wanted = true;
            }
        }
        if !wanted {
            log.error(format_args!(
                "{}: after_boot requires a default target wants edge",
                config.name(id)
            ));
            return Err(Errno::EINVAL);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn post_boot_console_is_optional_leaf() {
        let mut cfg = Config::new();
        let log = Logger::validation();
        parse_global(&mut cfg, "[yaid]\ndefault_target=default.target").unwrap();
        parse_service(
            &mut cfg,
            "console.service",
            "[service]\ntype=simple\nexec=/x\ninput=console\nafter_boot=true",
        )
        .unwrap();
        parse_service(
            &mut cfg,
            "default.target",
            "[service]\ntype=target\n[dependencies]\nwants=console.service",
        )
        .unwrap();
        finalize(&mut cfg, &log);
        assert!(validate_handover(&cfg, &log).is_ok());
        let root = cfg.find("default.target").unwrap();
        cfg.services[root].deps[0].relation = Relation::Requires;
        assert!(validate_handover(&cfg, &log).is_err());
        assert!(
            parse_service(
                &mut cfg,
                "bad.service",
                "[service]\ntype=oneshot\nexec=/x\nafter_boot=true\ninput=console"
            )
            .is_err()
        );
    }
    #[test]
    fn modern_service_options() {
        let mut cfg = Config::new();
        assert!(parse_service(&mut cfg, "pipe.service", "[service]\ntype=notify\nexec=/x\nreadiness=pipe\nready_fd=17\nsuccess_exit=7\nstop_signal=10\n[timeouts]\ndependency=12s").is_ok());
        let s = &cfg.services[0];
        assert_eq!(
            (
                s.ready_fd,
                s.success_exit,
                s.stop_signal,
                s.dependency_timeout
            ),
            (17, 7, 10, 12000)
        );
        assert!(
            parse_service(
                &mut cfg,
                "default-pipe.service",
                "[service]\ntype=notify\nexec=/x\nreadiness=pipe"
            )
            .is_ok()
        );
        assert_eq!(cfg.services[1].ready_fd, 3);
        for bad in [
            "[service]\ntype=simple\nexec=/x\nreadiness=pipe",
            "[service]\ntype=notify\nexec=/x\nready_fd=3",
            "[service]\ntype=notify\nexec=/x\nreadiness=pipe\nready_fd=2",
            "[service]\ntype=simple\nexec=/x\nstop_signal=19",
            "[service]\ntype=oneshot\nexec=/x\nsuccess_exit=7\nwarn_exit=7",
        ] {
            assert!(parse_service(&mut cfg, "bad.service", bad).is_err());
        }
    }
    #[test]
    fn literal_values_and_repeated_keys() {
        let mut cfg = Config::new();
        let data = "[service]\ntype=oneshot\nexec=/bin/example\narg=\"two words\"\narg=\"\"\nenv=X=$HOME\nuid=65534\ngid=65534\ngroup=123\n[timeouts]\nstart=5s\n";
        assert!(parse_service(&mut cfg, "example.service", data).is_ok());
        let s = &cfg.services[0];
        assert_eq!(cfg.text(s.args[0]), "two words");
        assert_eq!(cfg.text(s.args[1]), "");
        assert_eq!(cfg.text(s.env[0]), "X=$HOME");
        assert_eq!(s.start_timeout, 5000);
        assert!(s.cgroup);
        assert!(!s.stderr_log);
        assert_eq!(s.warn_exit, 0);
        assert_eq!((s.uid, s.gid, s.groups[0]), (65534, 65534, 123));
    }
    #[test]
    fn stop_command_and_terminal() {
        let mut cfg = Config::new();
        let text =
            "[service]\ntype=oneshot\nexec=/bin/start\n[stop]\nexec=/bin/stop\narg=one\narg=two\n";
        assert!(parse_service(&mut cfg, "mount.service", text).is_ok());
        assert_eq!(cfg.text(cfg.services[0].stop_exec), "/bin/stop");
        assert_eq!(cfg.services[0].stop_argc, 2);
        assert!(
            parse_service(
                &mut cfg,
                "tty.service",
                "[service]\ntype=simple\nexec=/bin/getty\ntty=/dev/tty1"
            )
            .is_ok()
        );
        assert!(
            parse_service(
                &mut cfg,
                "bad.service",
                "[service]\ntype=simple\nexec=/bin/x\n[stop]\nexec=/bin/y"
            )
            .is_err()
        );
    }
    #[test]
    fn invalid_definition_rolls_back() {
        let mut cfg = Config::new();
        for bad in [
            "[service]\ntype=simple\nexec=/x\nexec=/y",
            "[service]\ntype=unknown",
            "[service]\ntype=simple\nexec=x",
            "[service]\ntype=simple\nexec=/x\nenv=NOTIFY_SOCKET=x",
            "[service]\ntype=simple\nexec=/x\n=x",
            "[service]\ntype=forking\nexec=/x\npid_file=/run/../x",
        ] {
            assert!(parse_service(&mut cfg, "bad.service", bad).is_err());
            assert_eq!(cfg.count, 0);
            assert_eq!(cfg.used, 0);
        }
    }
    #[test]
    fn containment_diagnostics_and_warn_exit() {
        let mut cfg = Config::new();
        let input =
            "[service]\ntype=oneshot\nexec=/bin/example\ncgroup=false\nstderr=log\nwarn_exit=75";
        assert!(parse_service(&mut cfg, "example.service", input).is_ok());
        assert!(!cfg.services[0].cgroup);
        assert!(cfg.services[0].stderr_log);
        assert_eq!(cfg.services[0].warn_exit, 75);
        for input in [
            "[service]\ntype=simple\nexec=/x\nwarn_exit=1",
            "[service]\ntype=oneshot\nexec=/x\nwarn_exit=0",
            "[service]\ntype=oneshot\nexec=/x\nwarn_exit=256",
            "[service]\ntype=simple\nexec=/x\ncgroup=maybe",
        ] {
            assert!(parse_service(&mut cfg, "bad.service", input).is_err());
        }
    }
    #[test]
    fn global_and_durations() {
        let mut cfg = Config::new();
        assert!(parse_global(&mut cfg, "[yaid]\ndefault_target=boot.target\nhostname=vm").is_ok());
        assert_eq!(cfg.text(cfg.target), "boot.target");
        assert_eq!(cfg.text(cfg.hostname), "vm");
        assert_eq!(duration("5m"), Ok(300_000));
        assert!(duration("0ms").is_err());
        assert!(duration("18446744073709551615m").is_err());
    }
    #[test]
    fn argument_and_string_capacity_are_bounded() {
        extern crate std;
        use std::{format, string::String};
        let mut cfg = Config::new();
        let mut text = String::from("[service]\ntype=simple\nexec=/x\n");
        for _ in 0..limits::ARGUMENTS {
            text.push_str("arg=x\n");
        }
        assert!(parse_service(&mut cfg, "full.service", &text).is_ok());
        let before = cfg.used;
        text.push_str("arg=one-too-many\n");
        assert!(parse_service(&mut cfg, "overflow.service", &text).is_err());
        assert_eq!(cfg.used, before);
        assert_eq!(cfg.count, 1);
        for len in [0, 1, limits::NAME_BYTES, limits::NAME_BYTES + 1] {
            let name = format!("{}.service", "a".repeat(len));
            assert_eq!(
                valid_name(&name),
                len > 0 && name.len() <= limits::NAME_BYTES
            );
        }
        cfg.used = limits::STRINGS - 1;
        assert!(cfg.store("x").is_err());
    }
    #[test]
    fn shared_snapshot_capacity() {
        let mut used = limits::CONFIG_SNAPSHOT_BYTES - 9;
        assert_eq!(account_definition(&mut used, 1, 0), Ok(()));
        assert_eq!(used, limits::CONFIG_SNAPSHOT_BYTES);
        assert_eq!(account_definition(&mut used, 0, 0), Err(Errno(7)));
        assert_eq!(account_definition(&mut { usize::MAX }, 0, 0), Err(Errno(7)));
    }
    #[test]
    fn malformed_snapshots_fail() {
        let mut cfg = Config::new();
        let log = Logger::validation();
        for raw in [
            &b""[..],
            &b"\xff\xff\xff\xffx"[..],
            &b"\x01\x00\x00\x00\xff\xff\xff\xff"[..],
            &b"\x00\x00\x00\x00\x01\x00\x00\x00\0"[..],
        ] {
            let fd = syscall::memory_file().unwrap();
            syscall::write_all(fd.raw(), raw).unwrap();
            assert!(load_snapshot(&mut cfg, &log, &fd).is_err());
        }
    }
    #[test]
    fn target_does_not_execute() {
        let mut cfg = Config::new();
        assert!(
            parse_service(
                &mut cfg,
                "default.target",
                "[service]\ntype=target\nexec=/bin/x"
            )
            .is_err()
        );
        assert!(
            parse_service(
                &mut cfg,
                "default.target",
                "[service]\ntype=target\n[dependencies]\nrequires=example.service"
            )
            .is_ok()
        );
    }
}

/// Compare definitions semantically, without comparing offsets or padding.
pub(crate) fn equivalent(a: &Config, i: usize, b: &Config, j: usize) -> bool {
    let x = &a.services[i];
    let y = &b.services[j];
    x.kind == y.kind
        && a.text(x.exec) == b.text(y.exec)
        && a.text(x.cwd) == b.text(y.cwd)
        && a.text(x.pid_file) == b.text(y.pid_file)
        && a.text(x.tty) == b.text(y.tty)
        && a.text(x.stop_exec) == b.text(y.stop_exec)
        && x.stop_argc == y.stop_argc
        && x.stop_args[..x.stop_argc]
            .iter()
            .zip(&y.stop_args[..y.stop_argc])
            .all(|(p, q)| a.text(*p) == b.text(*q))
        && x.argc == y.argc
        && x.envc == y.envc
        && x.depc == y.depc
        && x.uid == y.uid
        && x.gid == y.gid
        && x.groupc == y.groupc
        && x.groups[..x.groupc] == y.groups[..y.groupc]
        && x.umask == y.umask
        && x.after_boot == y.after_boot
        && x.null_input == y.null_input
        && x.null_output == y.null_output
        && x.stderr_log == y.stderr_log
        && x.cgroup == y.cgroup
        && x.warn_exit == y.warn_exit
        && x.success_exit == y.success_exit
        && x.ready_fd == y.ready_fd
        && x.stop_signal == y.stop_signal
        && x.dependency_timeout == y.dependency_timeout
        && x.restart == y.restart
        && x.delay == y.delay
        && x.interval == y.interval
        && x.limit == y.limit
        && x.start_timeout == y.start_timeout
        && x.stop_timeout == y.stop_timeout
        && x.args[..x.argc]
            .iter()
            .zip(&y.args[..y.argc])
            .all(|(p, q)| a.text(*p) == b.text(*q))
        && x.env[..x.envc]
            .iter()
            .zip(&y.env[..y.envc])
            .all(|(p, q)| a.text(*p) == b.text(*q))
        && x.deps[..x.depc]
            .iter()
            .zip(&y.deps[..y.depc])
            .all(|(p, q)| p.relation == q.relation && a.text(p.name) == b.text(q.name))
}

/// Strict validation for offline checks and transactional reloads. Boot may
/// deliberately isolate invalid optional definitions instead of rejecting all.
pub fn validate(config: &Config, log: &Logger) -> Option<usize> {
    let root = config
        .find(config.text(config.target))
        .filter(|&id| config.services[id].kind == Kind::Target);
    let mut valid = root.is_some() && validate_handover(config, log).is_ok();
    if !valid {
        log.error(format_args!(
            "{}: default target missing or wrong type",
            config.text(config.target)
        ));
    }
    for (id, cycle) in crate::dependency::Graph::all_cycles(config)
        .iter()
        .enumerate()
        .take(config.count)
    {
        if *cycle {
            log.error(format_args!("{}: dependency cycle", config.name(id)));
            valid = false;
        }
    }
    for i in 0..config.count {
        let s = &config.services[i];
        for d in &s.deps[..s.depc] {
            if d.id.is_none() {
                match d.relation {
                    Relation::Requires => {
                        valid = false;
                        log.error(format_args!(
                            "{}: required dependency {} missing",
                            config.name(i),
                            config.text(d.name)
                        ));
                    }
                    Relation::Wants => log.warn(format_args!(
                        "{}: optional dependency {} missing",
                        config.name(i),
                        config.text(d.name)
                    )),
                    Relation::After => {}
                }
            }
        }
    }
    if valid { root } else { None }
}
