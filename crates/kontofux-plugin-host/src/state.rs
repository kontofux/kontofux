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

/// How long the plugin itself has computed in this call: the wall time
/// minus the time spent in the host's blocking imports (HTTP, prompts).
#[derive(Debug, Clone, Copy)]
pub struct CallClock {
    pub start: Instant,
    pub in_host: Duration,
    pub budget: Duration,
}

impl CallClock {
    pub fn new(budget: Duration) -> Self {
        Self { start: Instant::now(), in_host: Duration::ZERO, budget }
    }

    /// Whether the plugin has used up its time.
    pub fn is_out(&self) -> bool {
        self.start.elapsed().saturating_sub(self.in_host) >= self.budget
    }

    /// How much computing time is left.
    pub fn left(&self) -> Duration {
        self.budget.saturating_sub(self.start.elapsed().saturating_sub(self.in_host))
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
    /// replaced.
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
        let line = kontofux_banking::display::line(&redactor.redact(message), MAX_MESSAGE_LEN);
        log::log!(target: &self.target, level, "{line}");
    }
}

/// Bytes the plugin wrote to standard output or error, cut into lines.
#[derive(Debug, Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    /// Adds `bytes`; returns the complete lines (a line longer than the
    /// log's limit counts as complete).
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' || self.pending.len() >= MAX_MESSAGE_LEN {
                lines.push(self.take());
                if byte == b'\n' {
                    continue;
                }
            }
            self.pending.push(byte);
        }
        lines
    }

    /// What is left, as a last line.
    pub fn finish(&mut self) -> Option<String> {
        (!self.pending.is_empty()).then(|| self.take())
    }

    fn take(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned()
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

    /// Runs `blocking` (an import that waits for the network or the user)
    /// without counting its time against the plugin's.
    pub(crate) fn in_host<R>(&mut self, blocking: impl FnOnce(&mut Self) -> R) -> R {
        let started = Instant::now();
        let result = blocking(self);
        self.clock.in_host += started.elapsed();
        result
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
    fn output_is_cut_into_bounded_lines() {
        let mut buffer = LineBuffer::default();
        assert_eq!(buffer.push(b"one\ntw"), vec!["one".to_owned()]);
        assert_eq!(buffer.push(b"o\n\nthree"), vec!["two".to_owned(), String::new()]);
        assert_eq!(buffer.finish(), Some("three".into()));
        assert_eq!(buffer.finish(), None);
        let long = vec![b'x'; MAX_MESSAGE_LEN + 5];
        let lines = buffer.push(&long);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].len(), MAX_MESSAGE_LEN);
        assert_eq!(buffer.finish().map(|rest| rest.len()), Some(5));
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
        let mut clock = CallClock::new(Duration::from_millis(50));
        clock.start -= Duration::from_millis(80);
        assert!(clock.is_out());
        clock.in_host = Duration::from_millis(60);
        assert!(!clock.is_out());
        assert!(clock.left() > Duration::ZERO);
    }
}
