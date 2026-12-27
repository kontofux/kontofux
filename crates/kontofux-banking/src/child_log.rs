/* child_log.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The logger of a process the app starts (the bank helper, the plugin
//! host): records pass the same filter as in the app (`KONTOFUX_LOG`,
//! inherited from the app's environment) and go to the app as one line each
//! on the log channel, where the app's logger takes over. Targets that are
//! no Kontofux crate's (the backend's bank traces, `bank_trace`, a plugin's
//! log) are off unless named.

use std::fs::File;
use std::io::Write;
use std::sync::Mutex;

use crate::log_forward::{encode_record, LogFilter, LOG_ENV_VAR};
use log::{Log, Metadata, Record};

struct Logger {
    filter: LogFilter,
    out: Mutex<File>,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.enabled(metadata.target(), metadata.level())
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = record.args().to_string();
        let line = encode_record(record.level(), record.target(), &message);
        let mut out = self.out.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Nowhere to report a failure to: the app is gone.
        let _ = out.write_all(line.as_bytes());
    }

    fn flush(&self) {}
}

/// Installs the logger, writing to `out`. Call once, first thing.
pub fn install(out: File) {
    let spec = std::env::var(LOG_ENV_VAR).ok();
    let (filter, invalid) = LogFilter::from_spec(spec.as_deref());
    let max_level = filter.max_level();
    let logger = Logger { filter, out: Mutex::new(out) };
    // One logger for the process's lifetime, hence leaked.
    if log::set_logger(Box::leak(Box::new(logger))).is_err() {
        return;
    }
    log::set_max_level(max_level);
    for directive in invalid {
        log::warn!("Ignoring invalid {LOG_ENV_VAR} directive {directive:?}");
    }
    // Panics are logged instead of printed: standard error leads nowhere.
    // Only static messages are included; formatted ones could carry data.
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let message = info.payload().downcast_ref::<&str>().copied().unwrap_or("(message omitted)");
        log::error!("panic{location}: {message}");
    }));
}

#[cfg(test)]
mod tests {
    use log::Level;

    use super::*;

    #[test]
    fn other_targets_are_off_unless_named() {
        let (default, _) = LogFilter::from_spec(None);
        assert!(!default.enabled("bank_trace", Level::Debug));
        assert!(default.enabled("kontofux_bank_helper", Level::Info));
        let (verbose, _) = LogFilter::from_spec(Some("trace"));
        assert!(!verbose.enabled("bank_trace", Level::Debug), "a bare level never turns them on");

        let (named, _) = LogFilter::from_spec(Some("bank_trace=debug"));
        assert!(named.enabled("bank_trace", Level::Debug));
    }
}
