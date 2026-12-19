/* state.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the host keeps for one call into the plugin: the store's data.
//!
//! Every operation runs in a fresh instance with a fresh [`HostState`], so
//! nothing of one operation (memory, HTTP counts, secrets) reaches the next.

use std::time::{Duration, Instant};

use kontofux_banking::log_forward::{Admission, LineBudget, LogFilter, MAX_MESSAGE_LEN};
use kontofux_banking::plugin::{PluginGrant, PromptBudget};
use kontofux_banking::Operation;
use kontofux_model::{Date, PluginId};
use log::Level;
use wasmtime::component::ResourceTable;
use wasmtime::ResourceLimiter;

use crate::egress::Egress;
use crate::redact::Redactor;

/// Why the host stopped the plugin's call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// It computed longer than a call may.
    OutOfTime,
    /// Its operation ran longer than one may (prompts aside).
    OperationTooLong,
    /// It wanted more memory than a call may have.
    OutOfMemory,
    /// It held more host resources than it may.
    TooManyResources,
    /// It called `exit`.
    Exited,
    /// It broke a rule of the interface (the detail is logged).
    Violation,
}

/// What a call may do, from its request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRules {
    /// The login the call serves (its backend reference), if any: the only
    /// one whose state and secret it gets.
    pub login: Option<String>,
    /// It may ask the user (the request talks to the service).
    pub may_prompt: bool,
    /// How many accounts its request names (for progress steps).
    pub accounts: u32,
}

/// The two time limits of a call. The plugin's own computing time is the
/// wall time minus the time the host spends in blocking imports for it
/// (HTTP, prompts), at most `budget`. The operation as a whole, the wall
/// time minus only the time the user takes to answer prompts, is at most
/// `operation`: so a plugin can't keep the operation going for hours with
/// slow requests either.
#[derive(Debug, Clone, Copy)]
pub struct CallClock {
    pub start: Instant,
    /// Time in blocking imports (HTTP and prompts).
    pub in_host: Duration,
    /// Of that, time waiting for the user.
    pub in_prompts: Duration,
    pub budget: Duration,
    pub operation: Duration,
}

impl CallClock {
    pub fn new(budget: Duration, operation: Duration) -> Self {
        Self { start: Instant::now(), in_host: Duration::ZERO, in_prompts: Duration::ZERO, budget, operation }
    }

    fn computing(&self) -> Duration {
        self.start.elapsed().saturating_sub(self.in_host)
    }

    fn operating(&self) -> Duration {
        self.start.elapsed().saturating_sub(self.in_prompts)
    }

    /// Whether the plugin has used up its time, or the operation its own.
    pub fn is_out(&self) -> bool {
        self.computing() >= self.budget || self.operating() >= self.operation
    }

    /// How long the plugin may still compute (and the operation run).
    pub fn left(&self) -> Duration {
        self.budget.saturating_sub(self.computing()).min(self.operation_left())
    }

    /// How long the operation may still run.
    pub fn operation_left(&self) -> Duration {
        self.operation.saturating_sub(self.operating())
    }
}

/// The plugin's log: dropped unless `KONTOFUX_LOG` names it (`plugin` or
/// `plugin::<id>`), redacted, one bounded line each, rate-limited.
#[derive(Debug)]
pub struct PluginLog {
    target: String,
    level: Option<log::LevelFilter>,
    budget: LineBudget,
}

impl PluginLog {
    pub fn new(plugin: &PluginId, filter: &LogFilter) -> Self {
        let target = format!("plugin::{plugin}");
        let level = filter.named_level(&target);
        Self { target, level, budget: LineBudget::new(LineBudget::DEFAULT_PER_SECOND) }
    }

    pub fn enabled(&self, level: Level) -> bool {
        self.level.is_some_and(|max| level <= max)
    }

    /// Logs `message` at `level` (if enabled), every secret of `redactor`
    /// replaced: in the plugin's text, again once it is one plain line (so
    /// invisible characters between a secret's letters don't hide it), and
    /// only then cut to the log's length (a cut can't split a secret any
    /// more). Secrets shorter than [`crate::redact::MIN_NEEDLE_LEN`] are not
    /// replaced (see there).
    pub fn write(&mut self, level: Level, message: &str, redactor: &Redactor) {
        if !self.enabled(level) {
            return;
        }
        match self.budget.admit(Instant::now()) {
            Admission::Drop => return,
            Admission::ForwardAfterDropping { dropped } => {
                log::warn!(target: &self.target, "({dropped} lines of the plugin's log dropped)");
            }
            Admission::Forward => {}
        }
        let plain = kontofux_banking::display::line(&redactor.redact(message), usize::MAX);
        let line = kontofux_banking::display::line(&redactor.redact(&plain), MAX_MESSAGE_LEN);
        log::log!(target: &self.target, level, "{line}");
    }
}

/// The longest line of the plugin's log the host takes. A longer one is
/// dropped whole, never split: a split could cut a secret in two, out of
/// reach of the redaction.
pub const MAX_LOG_INPUT: usize = 64 << 10;

/// What replaces a line of the plugin's log that was too long.
pub const DROPPED_LINE: &str = "(a line of the plugin's log was too long and was dropped)";

/// Bytes the plugin wrote to standard output or error, cut into lines.
#[derive(Debug, Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
    /// The current line grew beyond [`MAX_LOG_INPUT`]: the rest of it is
    /// dropped.
    overlong: bool,
}

impl LineBuffer {
    /// Adds `bytes`; returns the complete lines (a line that grew too long
    /// as [`DROPPED_LINE`]).
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                lines.extend(self.take());
                continue;
            }
            if self.overlong {
                continue;
            }
            if self.pending.len() >= MAX_LOG_INPUT {
                self.pending = Vec::new();
                self.overlong = true;
                continue;
            }
            self.pending.push(byte);
        }
        lines
    }

    /// What is left, as a last line.
    pub fn finish(&mut self) -> Option<String> {
        self.take()
    }

    fn take(&mut self) -> Option<String> {
        if std::mem::take(&mut self.overlong) {
            return Some(DROPPED_LINE.to_owned());
        }
        let line = std::mem::take(&mut self.pending);
        (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned())
    }
}

/// The bounds of a call's memories, tables and instances. All its linear
/// memories together get at most `memory` bytes; growing beyond traps.
#[derive(Debug)]
pub struct Limiter {
    pub memory: usize,
    pub table_elements: usize,
    pub instances: usize,
    pub tables: usize,
    pub memories: usize,
    /// Bytes of linear memory granted so far.
    used: usize,
    /// A limit was hit.
    pub(crate) exceeded: bool,
}

impl Limiter {
    pub fn new(memory: usize, table_elements: usize, instances: usize, tables: usize, memories: usize) -> Self {
        Self { memory, table_elements, instances, tables, memories, used: 0, exceeded: false }
    }
}

impl ResourceLimiter for Limiter {
    fn memory_growing(&mut self, current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        let total = self.used.saturating_add(desired.saturating_sub(current));
        if total > self.memory {
            self.exceeded = true;
            return Err(wasmtime::Error::msg("the plugin used too much memory"));
        }
        self.used = total;
        Ok(true)
    }

    fn table_growing(&mut self, _current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.table_elements {
            self.exceeded = true;
            return Err(wasmtime::Error::msg("the plugin's table grew too large"));
        }
        Ok(true)
    }

    fn instances(&self) -> usize {
        self.instances
    }

    fn tables(&self) -> usize {
        self.tables
    }

    fn memories(&self) -> usize {
        self.memories
    }
}

/// The store's data for one call.
pub struct HostState {
    pub(crate) table: ResourceTable,
    /// Host resources the plugin holds now (pollables, streams).
    pub(crate) resources: usize,
    pub(crate) limits: Limiter,
    pub(crate) op: Operation,
    pub(crate) grant: PluginGrant,
    pub(crate) rules: CallRules,
    pub(crate) egress: Egress,
    pub(crate) redactor: Redactor,
    pub(crate) budget: PromptBudget,
    pub(crate) log: PluginLog,
    /// The consent's end was logged in this call.
    pub(crate) consent_logged: bool,
    /// A secret was handed out in this call (its verdict may follow).
    pub(crate) secret_handed_out: bool,
    pub(crate) clock: CallClock,
    pub(crate) stop: Option<Stop>,
    pub(crate) today: Date,
    pub(crate) locale: String,
    pub(crate) stdout: LineBuffer,
    pub(crate) stderr: LineBuffer,
    /// When the plugin's monotonic clock started.
    pub(crate) epoch: Instant,
}

impl HostState {
    /// Ends the call with `stop`: the error the import returns traps.
    pub(crate) fn stop(&mut self, stop: Stop, why: &str) -> wasmtime::Error {
        log::warn!("plugin stopped: {why}");
        self.stop.get_or_insert(stop);
        wasmtime::Error::msg(why.to_owned())
    }

    /// Runs `blocking` (an import that waits for the network) without
    /// counting its time against the plugin's computing time (it counts
    /// against the operation's).
    pub(crate) fn in_host<R>(&mut self, blocking: impl FnOnce(&mut Self) -> R) -> R {
        let started = Instant::now();
        let result = blocking(self);
        self.clock.in_host += started.elapsed();
        result
    }

    /// Runs `asking` (a prompt: waits for the user) without counting its
    /// time against either limit.
    pub(crate) fn in_prompt<R>(&mut self, asking: impl FnOnce(&mut Self) -> R) -> R {
        let started = Instant::now();
        let result = asking(self);
        let took = started.elapsed();
        self.clock.in_host += took;
        self.clock.in_prompts += took;
        result
    }

    /// Logs the plugin's own text about a failure (its `other` error):
    /// only through its log, so redacted and dropped unless named, never in
    /// the app's error.
    pub(crate) fn log_failure(&mut self, text: &str) {
        let text = if text.len() > MAX_LOG_INPUT { DROPPED_LINE } else { text };
        self.log.write(Level::Warn, &format!("failed: {text}"), &self.redactor);
    }

    /// Logs what is left in the output buffers.
    pub(crate) fn flush_output(&mut self) {
        let lines: Vec<(Level, String)> = [(Level::Info, self.stdout.finish()), (Level::Warn, self.stderr.finish())]
            .into_iter()
            .filter_map(|(level, line)| line.map(|line| (level, line)))
            .collect();
        for (level, line) in lines {
            self.log.write(level, &line, &self.redactor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_cut_into_lines_and_an_overlong_one_dropped_whole() {
        let mut buffer = LineBuffer::default();
        assert_eq!(buffer.push(b"one\ntw"), vec!["one".to_owned()]);
        assert_eq!(buffer.push(b"o\n\nthree"), vec!["two".to_owned()]);
        assert_eq!(buffer.finish(), Some("three".into()));
        assert_eq!(buffer.finish(), None);
        let long = vec![b'x'; MAX_LOG_INPUT + 5];
        assert!(buffer.push(&long).is_empty(), "nothing of it until its end");
        assert_eq!(buffer.push(b"tail\nnext\n"), vec![DROPPED_LINE.to_owned(), "next".to_owned()]);
        let exactly = vec![b'y'; MAX_LOG_INPUT];
        assert_eq!(buffer.push(&exactly), Vec::<String>::new());
        assert_eq!(buffer.finish().map(|line| line.len()), Some(MAX_LOG_INPUT));
    }

    /// A secret is replaced however long the line, and also with invisible
    /// characters between its letters.
    #[test]
    fn the_log_replaces_secrets_before_it_cuts() {
        let mut redactor = Redactor::default();
        redactor.add(b"hunter2-secret");
        let filter = LogFilter::from_spec(Some("plugin=trace")).0;
        let mut log = PluginLog::new(&PluginId::new("demo").unwrap(), &filter);
        let _ = log::set_logger(&CAPTURE);
        log::set_max_level(log::LevelFilter::Trace);
        let padding = "x".repeat(MAX_MESSAGE_LEN - 15);
        log.write(Level::Info, &format!("{padding}hunter2-secret end"), &redactor);
        log.write(Level::Info, "zero h\u{200b}unter2-secret width", &redactor);
        let lines = CAPTURE.0.lock().unwrap().clone();
        assert!(lines.iter().all(|line| !line.contains("hunter") && !line.contains("secret")), "{lines:?}");
        assert!(lines.iter().any(|line| line.starts_with("zero [redacted] width")), "{lines:?}");
    }

    struct Capture(std::sync::Mutex<Vec<String>>);
    static CAPTURE: Capture = Capture(std::sync::Mutex::new(Vec::new()));

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
        fn flush(&self) {}
    }

    #[test]
    fn the_operation_s_limit_leaves_out_only_the_prompts() {
        let mut clock = CallClock::new(Duration::from_secs(60), Duration::from_millis(50));
        clock.start -= Duration::from_millis(80);
        clock.in_host = Duration::from_millis(80);
        assert!(clock.is_out(), "time in HTTP counts against the operation");
        clock.in_prompts = Duration::from_millis(80);
        assert!(!clock.is_out(), "time waiting for the user doesn't");
    }

    #[test]
    fn the_plugin_log_is_off_unless_named() {
        let plugin = PluginId::new("demo").unwrap();
        let log = |spec: Option<&str>| PluginLog::new(&plugin, &LogFilter::from_spec(spec).0);
        assert!(!log(None).enabled(Level::Error), "not even errors by default");
        assert!(!log(Some("trace")).enabled(Level::Error), "a bare level names no plugin");
        assert!(!log(Some("plugin::other=debug")).enabled(Level::Error));
        assert!(log(Some("plugin=debug")).enabled(Level::Debug));
        assert!(log(Some("plugin::demo=info")).enabled(Level::Info));
        assert!(!log(Some("plugin::demo=info")).enabled(Level::Debug));
    }

    #[test]
    fn all_memories_together_are_bounded() {
        let mut limiter = Limiter::new(100, 10, 1, 1, 2);
        assert!(limiter.memory_growing(0, 60, None).unwrap());
        assert!(limiter.memory_growing(0, 40, None).unwrap(), "a second memory: 100 in all");
        assert!(limiter.memory_growing(60, 61, None).is_err());
        assert!(limiter.exceeded);
        let mut tables = Limiter::new(100, 10, 1, 1, 2);
        assert!(tables.table_growing(0, 10, None).unwrap());
        assert!(tables.table_growing(10, 11, None).is_err());
    }

    #[test]
    fn computing_time_leaves_out_the_time_in_the_host() {
        let mut clock = CallClock::new(Duration::from_millis(50), Duration::from_secs(600));
        clock.start -= Duration::from_millis(80);
        assert!(clock.is_out());
        clock.in_host = Duration::from_millis(60);
        assert!(!clock.is_out());
        assert!(clock.left() > Duration::ZERO);
    }
}
