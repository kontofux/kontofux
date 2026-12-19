/* log_forward.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Logging across the process boundary, and the log filter shared by the
//! app and the bank helper.
//!
//! The helper writes its log records to its standard error, one line each
//! ([`encode_record`]); the app reads them ([`parse_record`]) and passes
//! them to its own logger under the original target, so the same
//! [`LogFilter`] rules apply to both processes. Lines are untrusted input
//! for the app: anything that isn't a well-formed record is not a record, a
//! record can't claim a target of the app's own code (`kontofux`, see
//! [`parse_record`]), messages carry no control or invisible formatting
//! characters, and the app forwards at most [`LineBudget`] lines a second.

use std::time::{Duration, Instant};

use log::{Level, LevelFilter};

use crate::display;

/// Environment variable that adjusts log levels, e.g.
/// `KONTOFUX_LOG=debug` (Kontofux's own code at debug) or
/// `KONTOFUX_LOG=kontofux::saver=trace,somelib=info`. The app passes its
/// environment on to the helper.
pub const LOG_ENV_VAR: &str = "KONTOFUX_LOG";

/// Prefix of every record line (with the line format's version).
const PREFIX: &str = "KFXLOG1";

/// Longest target accepted from a record line.
const MAX_TARGET_LEN: usize = 128;

/// Longest message forwarded; longer ones are cut.
pub const MAX_MESSAGE_LEN: usize = 4096;

/// Default level of Kontofux's own targets (see [`is_own_target`]).
const OWN_DEFAULT: LevelFilter = LevelFilter::Info;

/// Level of every other target unless a directive names it. Never changed
/// by a bare level: other libraries — above all the banking backend's —
/// can log account data at lower levels.
const OTHERS: LevelFilter = LevelFilter::Warn;

/// Per-target log levels: a level for Kontofux's own targets, `warn` for
/// the rest, and `target=level` directives on top, where a directive
/// applies to its target and everything below it (`somelib` covers
/// `somelib::module`); among directives the longest match wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFilter {
    own: LevelFilter,
    /// Sorted by descending target length, so the first match is the most
    /// specific one.
    directives: Vec<(String, LevelFilter)>,
}

impl LogFilter {
    /// The default levels with the comma-separated directives of `spec`
    /// applied on top (a bare level sets the level of Kontofux's own
    /// targets, `target=level` sets or replaces that target's level).
    /// Returns the directives that couldn't be parsed alongside; they are
    /// ignored.
    pub fn from_spec(spec: Option<&str>) -> (Self, Vec<String>) {
        let mut filter = Self { own: OWN_DEFAULT, directives: Vec::new() };
        let invalid = spec.map(|spec| filter.apply(spec)).unwrap_or_default();
        (filter, invalid)
    }

    fn apply(&mut self, spec: &str) -> Vec<String> {
        let mut invalid = Vec::new();
        for directive in spec.split(',').map(str::trim).filter(|d| !d.is_empty()) {
            match directive.split_once('=') {
                None => match directive.parse() {
                    Ok(level) => self.own = level,
                    Err(_) => invalid.push(directive.to_owned()),
                },
                Some((target, level)) => match (target.trim(), level.trim().parse()) {
                    (target, Ok(level)) if is_valid_target(target) => {
                        self.directives.retain(|(existing, _)| existing != target);
                        self.directives.push((target.to_owned(), level));
                    }
                    _ => invalid.push(directive.to_owned()),
                },
            }
        }
        self.directives.sort_by_key(|(target, _)| std::cmp::Reverse(target.len()));
        invalid
    }

    /// The level up to which `target` logs.
    pub fn level_for(&self, target: &str) -> LevelFilter {
        let directive = self.directives.iter().find(|(prefix, _)| target_matches(target, prefix));
        directive.map(|(_, level)| *level).unwrap_or(if is_own_target(target) { self.own } else { OTHERS })
    }

    /// The level a directive sets for `target` (or a target above it), if
    /// one does: `None` where only a default applies. For targets that log
    /// only when the user names them (a plugin's log).
    pub fn named_level(&self, target: &str) -> Option<LevelFilter> {
        self.directives.iter().find(|(prefix, _)| target_matches(target, prefix)).map(|(_, level)| *level)
    }

    /// Whether a record of `level` for `target` passes.
    pub fn enabled(&self, target: &str, level: Level) -> bool {
        level <= self.level_for(target)
    }

    /// The most verbose level any target may log at, for `log`'s global
    /// fast path.
    pub fn max_level(&self) -> LevelFilter {
        self.directives.iter().map(|(_, level)| *level).fold(self.own.max(OTHERS), Ord::max)
    }
}

/// Whether `target` belongs to Kontofux's own code: the `kontofux` binary or
/// one of the `kontofux_*` crates, but not the banking library's
/// `kontofux_fints*` crates, which are another library (§11 of
/// `docs/architecture.md`).
pub fn is_own_target(target: &str) -> bool {
    let library = target.starts_with("kontofux_fints");
    target_matches(target, "kontofux") || (target.starts_with("kontofux_") && !library)
}

fn is_valid_target(target: &str) -> bool {
    !target.is_empty() && target.split("::").all(|part| !part.is_empty() && !part.contains(char::is_whitespace))
}

/// Whether `target` is `prefix` or a module below it.
fn target_matches(target: &str, prefix: &str) -> bool {
    target.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// A log record received from the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedRecord {
    pub level: Level,
    pub target: String,
    pub message: String,
}

/// One line (with trailing newline) describing a log record. Line breaks
/// and backslashes in the message are escaped, other control characters
/// replaced, and long messages cut, so a record is always exactly one line.
pub fn encode_record(level: Level, target: &str, message: &str) -> String {
    let target = if target.len() <= MAX_TARGET_LEN && is_forwardable_target(target) { target } else { "unknown" };
    let mut line = format!("{PREFIX} {} {target} ", level.as_str());
    for (count, c) in message.chars().enumerate() {
        if count >= MAX_MESSAGE_LEN {
            line.push('…');
            break;
        }
        match c {
            '\\' => line.push_str("\\\\"),
            '\n' => line.push_str("\\n"),
            '\t' => line.push_str("\\t"),
            c if !display::is_allowed(c) => line.push('\u{fffd}'),
            c => line.push(c),
        }
    }
    line.push('\n');
    line
}

fn is_forwardable_target(target: &str) -> bool {
    is_valid_target(target) && target.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-:".contains(&b))
}

/// Whether `target` is the app's own (the `kontofux` binary's modules),
/// which no record from the helper may claim: the helper's code logs under
/// its crates' names (`kontofux_bank_helper`, `kontofux_banking_fints`,
/// …), and a forged record under the app's would read like the app's own.
fn is_app_target(target: &str) -> bool {
    target_matches(target, "kontofux")
}

/// Parses a line written by [`encode_record`] (without its newline).
/// `None` for anything else, including a record claiming one of the app's
/// own targets.
pub fn parse_record(line: &str) -> Option<ForwardedRecord> {
    let rest = line.strip_prefix(PREFIX)?.strip_prefix(' ')?;
    let (level, rest) = rest.split_once(' ')?;
    let (target, escaped) = rest.split_once(' ')?;
    let level = level.parse().ok()?;
    if target.len() > MAX_TARGET_LEN || !is_forwardable_target(target) || is_app_target(target) {
        return None;
    }
    let mut message = String::with_capacity(escaped.len().min(MAX_MESSAGE_LEN * 4));
    let mut chars = escaped.chars();
    let mut count = 0;
    while let Some(c) = chars.next() {
        if count >= MAX_MESSAGE_LEN {
            message.push('…');
            break;
        }
        let c = match c {
            '\\' => match chars.next()? {
                '\\' => '\\',
                'n' => '\n',
                't' => '\t',
                _ => return None,
            },
            c if !display::is_allowed(c) => '\u{fffd}',
            c => c,
        };
        message.push(c);
        count += 1;
    }
    Some(ForwardedRecord { level, target: target.to_owned(), message })
}

/// Text from the helper that isn't a record, made a harmless single line
/// of at most [`MAX_MESSAGE_LEN`] characters.
pub fn sanitize_line(line: &str) -> String {
    line.chars().take(MAX_MESSAGE_LEN).map(|c| if display::is_allowed(c) { c } else { '\u{fffd}' }).collect()
}

/// How many lines from the helper the app forwards per second; more are
/// dropped, so a helper can't flood the log.
#[derive(Debug)]
pub struct LineBudget {
    per_second: u32,
    window_start: Option<Instant>,
    used: u32,
    dropped: u64,
}

/// What to do with a line, see [`LineBudget::admit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Forward,
    /// Forward it, after noting that `dropped` lines were dropped before.
    ForwardAfterDropping {
        dropped: u64,
    },
    Drop,
}

impl LineBudget {
    /// Lines per second the app forwards by default.
    pub const DEFAULT_PER_SECOND: u32 = 200;

    pub fn new(per_second: u32) -> Self {
        Self { per_second, window_start: None, used: 0, dropped: 0 }
    }

    /// Whether a line arriving at `now` may be forwarded.
    pub fn admit(&mut self, now: Instant) -> Admission {
        let in_window =
            self.window_start.is_some_and(|start| now.saturating_duration_since(start) < Duration::from_secs(1));
        if !in_window {
            self.window_start = Some(now);
            self.used = 0;
        }
        if self.used >= self.per_second {
            self.dropped += 1;
            return Admission::Drop;
        }
        self.used += 1;
        match std::mem::take(&mut self.dropped) {
            0 => Admission::Forward,
            dropped => Admission::ForwardAfterDropping { dropped },
        }
    }
}

impl Default for LineBudget {
    fn default() -> Self {
        Self::new(Self::DEFAULT_PER_SECOND)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_level_comes_only_from_a_directive() {
        let (filter, _) = LogFilter::from_spec(Some("trace,plugin=debug,other::x=info"));
        assert_eq!(filter.named_level("plugin"), Some(LevelFilter::Debug));
        assert_eq!(filter.named_level("plugin::demo"), Some(LevelFilter::Debug));
        assert_eq!(filter.named_level("plugins"), None);
        assert_eq!(filter.named_level("other"), None);
        let (default, _) = LogFilter::from_spec(Some("trace"));
        assert_eq!(default.named_level("plugin::demo"), None, "a bare level names nothing");
        assert_eq!(LogFilter::from_spec(None).0.named_level("plugin::demo"), None);
    }

    #[test]
    fn defaults_log_own_code_at_info_and_everything_else_at_warn() {
        let (filter, invalid) = LogFilter::from_spec(None);
        assert!(invalid.is_empty());
        assert_eq!(filter.level_for("kontofux"), LevelFilter::Info);
        assert_eq!(filter.level_for("kontofux::saver"), LevelFilter::Info);
        assert_eq!(filter.level_for("kontofux_core::storage"), LevelFilter::Info);
        assert_eq!(filter.level_for("kontofux_bank_helper"), LevelFilter::Info);
        assert_eq!(filter.level_for("somelib"), LevelFilter::Warn);
        assert_eq!(filter.level_for("somelib::module"), LevelFilter::Warn);
        assert_eq!(filter.level_for("kontofuxlib"), LevelFilter::Warn);
        assert_eq!(filter.max_level(), LevelFilter::Info);
        assert!(filter.enabled("somelib", Level::Warn));
        assert!(!filter.enabled("somelib", Level::Info));
    }

    /// The banking library's crates share the prefix but are another
    /// library: their records may hold account data.
    #[test]
    fn the_banking_library_is_not_kontofux_s_own() {
        let (filter, _) = LogFilter::from_spec(Some("debug"));
        for target in ["kontofux_fints", "kontofux_fints::driver", "kontofux_fints_banking", "kontofux_fints_http::tls"]
        {
            assert!(!is_own_target(target), "{target}");
            assert_eq!(filter.level_for(target), LevelFilter::Warn, "{target}");
        }
        assert!(is_own_target("kontofux_banking_fints::orders"), "the adapter is Kontofux's");
        assert_eq!(filter.level_for("kontofux_banking_fints"), LevelFilter::Debug);
    }

    #[test]
    fn a_bare_level_does_not_open_up_other_libraries() {
        let (filter, _) = LogFilter::from_spec(Some("trace"));
        assert_eq!(filter.level_for("kontofux::window"), LevelFilter::Trace);
        assert_eq!(filter.level_for("kontofux_banking::service"), LevelFilter::Trace);
        assert_eq!(filter.level_for("somelib::module"), LevelFilter::Warn);

        let (quiet, _) = LogFilter::from_spec(Some("error"));
        assert_eq!(quiet.level_for("kontofux::window"), LevelFilter::Error);
        assert_eq!(quiet.level_for("somelib"), LevelFilter::Warn);
        assert_eq!(quiet.max_level(), LevelFilter::Warn);
    }

    #[test]
    fn explicit_directives_override_and_the_most_specific_wins() {
        let (filter, invalid) = LogFilter::from_spec(Some(" somelib=info , somelib::module=debug,kontofux::saver=off"));
        assert!(invalid.is_empty(), "{invalid:?}");
        assert_eq!(filter.level_for("somelib::other"), LevelFilter::Info);
        assert_eq!(filter.level_for("somelib::module"), LevelFilter::Debug);
        assert_eq!(filter.level_for("kontofux::saver"), LevelFilter::Off);
        assert_eq!(filter.level_for("kontofux::window"), LevelFilter::Info);
        assert_eq!(filter.max_level(), LevelFilter::Debug);
    }

    #[test]
    fn prefixes_match_whole_path_segments_only() {
        let (filter, _) = LogFilter::from_spec(Some("some=error"));
        assert_eq!(filter.level_for("somelib::module"), LevelFilter::Warn);
        assert!(target_matches("somelib::module", "somelib"));
        assert!(target_matches("somelib", "somelib"));
        assert!(!target_matches("somelibx", "somelib"));
    }

    #[test]
    fn invalid_directives_are_reported_and_ignored() {
        let (filter, invalid) = LogFilter::from_spec(Some("loud,somelib=verbose,=info,a b=info,kontofux=debug"));
        assert_eq!(invalid, ["loud", "somelib=verbose", "=info", "a b=info"]);
        assert_eq!(filter.level_for("somelib"), LevelFilter::Warn);
        assert_eq!(filter.level_for("kontofux::x"), LevelFilter::Debug);
    }

    #[test]
    fn records_round_trip_as_single_lines() {
        let message = "line one\nline two\twith \\ backslash";
        let line = encode_record(Level::Warn, "somelib::module", message);
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.ends_with('\n'));
        let record = parse_record(line.trim_end_matches('\n')).unwrap();
        assert_eq!(
            record,
            ForwardedRecord { level: Level::Warn, target: "somelib::module".into(), message: message.into() }
        );
    }

    #[test]
    fn control_characters_and_odd_targets_are_neutralised() {
        let line = encode_record(Level::Error, "bad target\n", "bell\u{7}\r");
        let record = parse_record(line.trim_end()).unwrap();
        assert_eq!(record.target, "unknown");
        assert_eq!(record.message, "bell\u{fffd}\u{fffd}");
    }

    /// Regression: a helper could log as one of the app's own modules and
    /// put invisible formatting into its lines.
    #[test]
    fn records_can_neither_claim_the_apps_targets_nor_hide_text() {
        for target in ["kontofux", "kontofux::application", "kontofux::bank_helper"] {
            let line = encode_record(Level::Error, target, "database deleted");
            assert_eq!(parse_record(line.trim_end()), None, "{target}");
        }
        let line = encode_record(Level::Warn, "kontofux_banking_fints::store", "a\u{202E}b\u{2028}c");
        let record = parse_record(line.trim_end()).unwrap();
        assert_eq!(record.message, "a\u{fffd}b\u{fffd}c");
        assert_eq!(parse_record("KFXLOG1 INFO kontofux_banking x\u{2029}y").unwrap().message, "x\u{fffd}y");
        assert_eq!(sanitize_line("loader\u{1b}[2J error\u{200F}"), "loader\u{fffd}[2J error\u{fffd}");
    }

    #[test]
    fn the_line_budget_drops_floods_and_reports_them() {
        let start = Instant::now();
        let mut budget = LineBudget::new(3);
        let admitted: Vec<Admission> = (0..5).map(|_| budget.admit(start)).collect();
        assert_eq!(
            admitted,
            [Admission::Forward, Admission::Forward, Admission::Forward, Admission::Drop, Admission::Drop]
        );
        let later = start + Duration::from_millis(1500);
        assert_eq!(budget.admit(later), Admission::ForwardAfterDropping { dropped: 2 });
        assert_eq!(budget.admit(later), Admission::Forward);
    }

    #[test]
    fn long_messages_are_cut() {
        let line = encode_record(Level::Info, "kontofux_bank_helper", &"x".repeat(MAX_MESSAGE_LEN * 2));
        let record = parse_record(line.trim_end()).unwrap();
        assert_eq!(record.message.chars().count(), MAX_MESSAGE_LEN + 1);
    }

    #[test]
    fn anything_else_is_not_a_record() {
        for line in [
            "",
            "error while loading shared libraries: libexample.so.1",
            "KFXLOG1",
            "KFXLOG1 LOUD kontofux hello",
            "KFXLOG1 INFO kontofux",
            "KFXLOG1 INFO bad\u{1b}target hello",
            "KFXLOG1 INFO kontofux_banking dangling\\",
            "KFXLOG1 INFO kontofux_banking bad\\escape",
            "KFXLOG2 INFO kontofux hello",
        ] {
            assert_eq!(parse_record(line), None, "{line:?}");
        }
    }
}
