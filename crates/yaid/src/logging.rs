//! Plain kernel records and a separate, bounded terminal presentation.
use crate::limits;
use core::{
    cell::Cell,
    fmt::{self, Write},
};
use yaid_common::{
    abi::*,
    fixed::TextBuffer,
    syscall::{self, Fd},
};

#[derive(Clone, Copy)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}
impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
    fn priority(self) -> u8 {
        match self {
            Self::Error => 3,
            Self::Warn => 4,
            Self::Info => 6,
            Self::Debug => 7,
        }
    }
    fn marker(self) -> &'static str {
        match self {
            Self::Error => "[!]",
            Self::Warn => "[~]",
            Self::Info => "[+]",
            Self::Debug => "[.]",
        }
    }
    fn color(self) -> &'static str {
        match self {
            Self::Error => "\x1b[31m",
            Self::Warn => "\x1b[33m",
            Self::Info => "\x1b[32m",
            Self::Debug => "\x1b[2m",
        }
    }
}

#[cfg(feature = "log-history")]
struct Ring {
    entries: [[u8; limits::LOG_MESSAGE_BYTES]; limits::LOG_RECORDS],
    lengths: [usize; limits::LOG_RECORDS],
    sequence: [u64; limits::LOG_RECORDS],
    next: u64,
    evicted: Option<u64>,
}
#[cfg(feature = "log-history")]
impl Ring {
    const fn new() -> Self {
        Self {
            entries: [[0; limits::LOG_MESSAGE_BYTES]; limits::LOG_RECORDS],
            lengths: [0; limits::LOG_RECORDS],
            sequence: [0; limits::LOG_RECORDS],
            next: 0,
            evicted: None,
        }
    }
    fn push(&mut self, line: &[u8], sequence: u64) {
        let i = self.next as usize % limits::LOG_RECORDS;
        if self.next >= limits::LOG_RECORDS as u64 {
            self.evicted = Some(self.sequence[i]);
        }
        let n = line.len().min(limits::LOG_MESSAGE_BYTES);
        self.entries[i][..n].copy_from_slice(&line[..n]);
        self.lengths[i] = n;
        self.sequence[i] = sequence;
        self.next = self.next.saturating_add(1);
    }
    fn oldest(&self) -> u64 {
        self.next.saturating_sub(limits::LOG_RECORDS as u64)
    }
    fn index(position: u64) -> usize {
        position as usize % limits::LOG_RECORDS
    }
}
#[cfg(feature = "log-history")]
struct History {
    public: Ring,
    private: Ring,
    next: u64,
}
#[cfg(feature = "log-history")]
impl History {
    const fn new() -> Self {
        Self {
            public: Ring::new(),
            private: Ring::new(),
            next: 0,
        }
    }
    fn push(&mut self, line: &[u8], private: bool) {
        // Independent quotas: a noisy service cannot evict manager diagnostics.
        let ring = if private {
            &mut self.private
        } else {
            &mut self.public
        };
        ring.push(line, self.next);
        self.next = self.next.saturating_add(1);
    }
}
#[cfg(feature = "log-history")]
static mut HISTORY: History = History::new();
#[cfg(feature = "log-history")]
static HISTORY_CLAIMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "log-history")]
fn claim_history() -> Option<core::cell::RefCell<&'static mut History>> {
    use core::sync::atomic::Ordering;
    if HISTORY_CLAIMED.swap(true, Ordering::AcqRel) {
        return None;
    }
    // SAFETY: the atomic claim succeeds once for the lifetime of the process.
    // All subsequent accesses go through this exclusive reference.
    Some(core::cell::RefCell::new(unsafe {
        &mut *(&raw mut HISTORY)
    }))
}
pub struct Logger {
    #[cfg(feature = "log-history")]
    history: Option<core::cell::RefCell<&'static mut History>>,
    console: Option<Fd>,
    connected: bool,
    validation: bool,
    kmsg: Option<Fd>,
    start: u64,
    warnings: Cell<bool>,
    errors: Cell<bool>,
    pending: Cell<bool>,
    console_quiet: Cell<bool>,
}
impl Logger {
    /// Only the first runtime logger receives the static history buffer.
    pub fn early() -> Self {
        let log = Self::new(false);
        #[cfg(feature = "log-history")]
        let log = Self {
            history: claim_history(),
            ..log
        };
        log
    }
    fn new(validation: bool) -> Self {
        Self {
            #[cfg(feature = "log-history")]
            history: None,
            console: None,
            connected: false,
            validation,
            kmsg: None,
            start: syscall::monotonic_ms().unwrap_or(0),
            warnings: Cell::new(false),
            errors: Cell::new(false),
            pending: Cell::new(false),
            console_quiet: Cell::new(false),
        }
    }
    pub fn validation() -> Self {
        Self::new(true)
    }
    fn fd(&self) -> i32 {
        self.console
            .as_ref()
            .map_or(if self.connected { -1 } else { 2 }, Fd::raw)
    }
    pub fn quiet_console(&self, quiet: bool) {
        self.clear_progress();
        self.console_quiet.set(quiet);
    }
    pub fn reset_outcome(&self) {
        self.warnings.set(false);
        self.errors.set(false);
    }
    pub fn elapsed(&self) -> u64 {
        syscall::monotonic_ms()
            .unwrap_or(self.start)
            .saturating_sub(self.start)
    }
    pub fn connect(&mut self) {
        self.connected = true;
        self.console = syscall::open(
            c"/dev/console",
            O_WRONLY | O_NONBLOCK | O_NOCTTY | O_CLOEXEC | O_NOFOLLOW,
        )
        .ok();
        self.kmsg =
            syscall::open(c"/dev/kmsg", O_WRONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW).ok();
    }
    fn tty(&self) -> Option<usize> {
        syscall::terminal_width(self.fd())
    }
    fn colored(&self) -> bool {
        limits::COLOR && self.tty().is_some()
    }
    fn clear_progress(&self) {
        if self.pending.replace(false) {
            let _ = syscall::write_all(self.fd(), b"\r\x1b[K");
        }
    }
    pub fn banner(&self) {
        let mut line = TextBuffer::<512>::new();
        let _ = write!(
            line,
            "{}\nYet Another Initialization Daemon\nVersion {} ({})\n\n",
            include_str!("logo.txt"),
            env!("CARGO_PKG_VERSION"),
            yaid_common::ARCH_NAME
        );
        let _ = syscall::write_all(self.fd(), line.as_bytes());
    }
    // Replace controls/non-ASCII in the terminal rendering so messages cannot
    // inject terminal commands or break the column calculation. Config values
    // themselves retain their original UTF-8 bytes for execve.
    fn render(&self, message: &[u8], marker: &str, color: &str, progress: bool, severity: bool) {
        self.clear_progress();
        let tty = self.tty();
        let width = tty.unwrap_or(80);
        let colored = limits::COLOR && tty.is_some();
        let time = self.elapsed();
        let mut stamp = TextBuffer::<40>::new();
        let _ = write!(stamp, "[{}.{:03}] ", time / 1000, time % 1000);
        let mut line = TextBuffer::<{ limits::LOG_MESSAGE_BYTES + 128 }>::new();
        if colored {
            let _ = line.write_str("\x1b[2m");
        }
        let _ = line.write_str(core::str::from_utf8(stamp.as_bytes()).unwrap_or(""));
        if colored {
            let _ = line.write_str("\x1b[0m");
            if severity {
                let _ = line.write_str(color);
            }
        }
        let available = width.saturating_sub(stamp.as_bytes().len() + marker.len() + 2);
        let shown = message.len().min(available);
        for (i, &b) in message[..shown].iter().enumerate() {
            let b = if message.len() > shown && i >= shown.saturating_sub(3) {
                b'.'
            } else if b.is_ascii_graphic() || b == b' ' {
                b
            } else {
                b'?'
            };
            let _ = line.write_char(b as char);
        }
        if colored && severity {
            let _ = line.write_str("\x1b[0m");
        }
        // Leave the last terminal column unused: some consoles auto-wrap there.
        let padding = width
            .saturating_sub(stamp.as_bytes().len() + shown + marker.len() + 1)
            .max(1);
        if tty.is_some() && width >= stamp.as_bytes().len() + shown + marker.len() + 2 {
            // CHA: leave the final cell unused to avoid automatic wrapping.
            let _ = write!(line, "\x1b[{}G", width - marker.len());
        } else {
            for _ in 0..padding.min(80) {
                let _ = line.write_char(' ');
            }
        }
        if colored {
            let _ = line.write_str(color);
        }
        let _ = line.write_str(marker);
        if colored {
            let _ = line.write_str("\x1b[0m");
        }
        if !progress {
            let _ = line.write_char('\n');
        }
        let _ = syscall::write_all(self.fd(), line.as_bytes());
        self.pending.set(progress);
        // Preserve the complete diagnostic if the visible line was shortened.
        if !progress && message.len() > shown {
            let mut detail = TextBuffer::<{ limits::LOG_MESSAGE_BYTES + 8 }>::new();
            let _ = detail.write_str("  ");
            for &b in message {
                let _ = detail.write_char(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                });
            }
            let _ = detail.write_char('\n');
            let _ = syscall::write_all(self.fd(), detail.as_bytes());
        }
    }
    pub fn log(&self, level: Level, message: fmt::Arguments<'_>) {
        if matches!(level, Level::Debug) && !limits::DEBUG_LOGGING && !cfg!(feature = "boot-probe")
        {
            return;
        }
        if matches!(level, Level::Warn) {
            self.warnings.set(true);
        }
        if matches!(level, Level::Error) {
            self.errors.set(true);
        }
        let mut text = TextBuffer::<{ limits::LOG_MESSAGE_BYTES - 40 }>::new();
        let _ = text.write_fmt(message);
        if self.validation {
            let mut line = TextBuffer::<{ limits::LOG_MESSAGE_BYTES }>::new();
            let _ = write!(line, "{}: ", level.name());
            for &b in text.as_bytes() {
                let _ = line.write_char(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                });
            }
            let _ = line.write_char('\n');
            let _ = syscall::write_all(2, line.as_bytes());
            return;
        }
        if !self.console_quiet.get() {
            self.render(
                text.as_bytes(),
                level.marker(),
                level.color(),
                false,
                matches!(level, Level::Warn | Level::Error),
            );
        }
        {
            let mut record = TextBuffer::<{ limits::LOG_MESSAGE_BYTES }>::new();
            let _ = write!(record, "<{}>yaid: {}: ", level.priority(), level.name());
            for &b in text.as_bytes() {
                let _ = record.write_char(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                });
            }
            let _ = record.write_char('\n');
            #[cfg(feature = "log-history")]
            if let Some(history) = &self.history {
                history.borrow_mut().push(record.as_bytes(), false);
            }
            if let Some(fd) = &self.kmsg {
                let _ = syscall::write(fd.raw(), record.as_bytes());
            }
        }
    }
    /// Service stderr is data, not a manager severity or console message.
    /// Keep it out of public IPC, console and the potentially public kernel log.
    pub fn diagnostic(&self, service: &str, data: &[u8]) {
        #[cfg(feature = "log-history")]
        {
            let mut record = TextBuffer::<{ limits::LOG_MESSAGE_BYTES }>::new();
            let _ = write!(record, "{}: stderr: ", service);
            for &b in data {
                if record.as_bytes().len() + 1 >= limits::LOG_MESSAGE_BYTES {
                    break;
                }
                let _ = record.write_char(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                });
            }
            let _ = record.write_char('\n');
            if let Some(history) = &self.history {
                history.borrow_mut().push(record.as_bytes(), true);
            }
        }
        #[cfg(not(feature = "log-history"))]
        {
            let _ = (service, data);
        }
    }
    pub fn history(&self, cursor: u32, out: &mut [u8], privileged: bool) -> (u32, usize) {
        #[cfg(feature = "log-history")]
        {
            let Some(history) = &self.history else {
                return (u32::MAX, 0);
            };
            let h = history.borrow();
            let mut a = h.public.oldest();
            let mut b = if privileged {
                h.private.oldest()
            } else {
                h.private.next
            };
            let cursor = u64::from(cursor);
            let mut n = 0;
            if h.public.evicted.is_some_and(|seq| seq >= cursor)
                || (privileged && h.private.evicted.is_some_and(|seq| seq >= cursor))
            {
                let marker = crate::limits::LOG_LOSS_MARKER;
                if out.len() >= marker.len() {
                    out[..marker.len()].copy_from_slice(marker);
                    n = marker.len();
                }
            }
            while a < h.public.next || b < h.private.next {
                let public_seq = if a < h.public.next {
                    h.public.sequence[Ring::index(a)]
                } else {
                    u64::MAX
                };
                let private_seq = if b < h.private.next {
                    h.private.sequence[Ring::index(b)]
                } else {
                    u64::MAX
                };
                let (ring, pos, seq) = if public_seq < private_seq {
                    (&h.public, &mut a, public_seq)
                } else {
                    (&h.private, &mut b, private_seq)
                };
                let i = Ring::index(*pos);
                if seq < cursor {
                    *pos += 1;
                    continue;
                }
                let len = ring.lengths[i];
                if n + len > out.len() {
                    return (seq.min(u32::MAX as u64 - 1) as u32, n);
                }
                out[n..n + len].copy_from_slice(&ring.entries[i][..len]);
                n += len;
                *pos += 1;
            }
            (u32::MAX, n)
        }
        #[cfg(not(feature = "log-history"))]
        {
            let _ = (cursor, out, privileged);
            (u32::MAX, 0)
        }
    }
    pub fn can_animate(&self) -> bool {
        limits::ANIMATION && self.tty().is_some()
    }
    pub fn starting(&self, message: fmt::Arguments<'_>) {
        let mut text = TextBuffer::<{ limits::LOG_MESSAGE_BYTES - 40 }>::new();
        let _ = text.write_fmt(message);
        self.render(text.as_bytes(), "[-]", "\x1b[36m", false, false);
    }
    pub fn progress(&self, message: fmt::Arguments<'_>, frame: usize) {
        if !self.can_animate() {
            return;
        }
        let mut text = TextBuffer::<{ limits::LOG_MESSAGE_BYTES - 40 }>::new();
        let _ = text.write_fmt(message);
        self.render(
            text.as_bytes(),
            ["[-]", "[\\]", "[|]", "[/]"][frame % 4],
            "\x1b[36m",
            true,
            false,
        );
    }
    pub fn finish(&self, success: bool) {
        self.clear_progress();
        let (level, suffix) = if !success || self.errors.get() {
            (Level::Error, " (with errors)")
        } else if self.warnings.get() {
            (Level::Warn, " (with warnings)")
        } else {
            (Level::Info, "")
        };
        let mut text = TextBuffer::<256>::new();
        let _ = text.write_char('\n');
        if self.colored() {
            let _ = text.write_str(level.color());
        }
        if success {
            let _ = write!(text, "System ready in {}ms{}.", self.elapsed(), suffix);
        } else {
            let _ = text.write_str("Initialization failed. Entering emergency mode.");
        }
        if self.colored() {
            let _ = text.write_str("\x1b[0m");
        }
        let _ = text.write_str("\n\n");
        let _ = syscall::write_all(self.fd(), text.as_bytes());
    }
    pub fn info(&self, message: fmt::Arguments<'_>) {
        self.log(Level::Info, message);
    }
    pub fn warn(&self, message: fmt::Arguments<'_>) {
        self.log(Level::Warn, message);
    }
    pub fn error(&self, message: fmt::Arguments<'_>) {
        self.log(Level::Error, message);
    }
    pub fn debug(&self, message: fmt::Arguments<'_>) {
        self.log(Level::Debug, message);
    }
}

#[cfg(all(test, feature = "log-history"))]
mod tests {
    use super::*;
    #[test]
    fn history_has_one_owner() {
        assert!(Logger::validation().history.is_none());
        let log = Logger::early();
        assert!(log.history.is_some());
        assert!(Logger::early().history.is_none());
        assert!(Logger::validation().history.is_none());
        log.diagnostic("test", b"private");
        let mut out = [0; 512];
        assert_eq!(log.history(0, &mut out, false).1, 0);
        assert!(log.history(0, &mut out, true).1 > 0);
        {
            let mut history = log.history.as_ref().unwrap().borrow_mut();
            let record = [b'x'; limits::LOG_MESSAGE_BYTES];
            for i in 1..=limits::LOG_RECORDS + 2 {
                history.public.push(&record, i as u64 + 10);
            }
        }
        let mut page = [0; yaid_common::protocol::REPLY_DATA];
        let mut cursor = 0;
        let mut pages = 0;
        loop {
            let (next, count) = log.history(cursor, &mut page, false);
            assert!(count > 0);
            assert!(next > cursor);
            pages += 1;
            assert!(pages <= limits::LOG_RECORDS);
            if next == u32::MAX {
                break;
            }
            cursor = next;
        }
    }
    #[test]
    fn eviction_tracks_actual_sequence() {
        let mut ring = Ring::new();
        for n in 0..=limits::LOG_RECORDS {
            ring.push(b"line", 2 * n as u64 + 7);
        }
        assert_eq!(ring.evicted, Some(7));
        assert_eq!(ring.oldest(), 1);
        assert_eq!(ring.sequence[Ring::index(ring.oldest())], 9);
    }
}
