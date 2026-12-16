/* logging.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The `log` backend of the app: everything logged through the `log` crate,
// by Kontofux itself and by the libraries it uses (including the banking
// backend's), goes to GLib's structured logging, which writes to the systemd
// journal (or stderr) like the rest of the GNOME stack. Domains are the log
// targets (e.g. `kontofux_app::saver`).
//
// Which messages are passed on is decided here, per target, from defaults
// plus the `KONTOFUX_LOG` environment variable. Kontofux's own code logs at
// `Info`. Every other target stays at `Warn` unless it is named explicitly:
// the libraries behind the banking backend forward their own messages, and
// from `Info` down those can contain account data. GLib then applies its
// own rule on top: info and debug messages only appear for domains listed
// in `G_MESSAGES_DEBUG`.
//
// The filter (`kontofux_banking::log_forward`) is the same one the bank
// helper applies to its own records before sending them to the app, which
// logs them again under their original targets (see `bank_service`). The
// helper also keeps the banking library's own targets off unless named.
//
// GLib's levels mean something else than those of other libraries: an
// `Error` record becomes a GLib CRITICAL, which is meant for programming
// errors in the app. Other libraries' errors are therefore logged as
// warnings (`glib_level`).

use gtk::glib::{GlibLogger, GlibLoggerDomain, GlibLoggerFormat};
use kontofux_banking::log_forward::{is_own_target, LogFilter, LOG_ENV_VAR};
use log::{Level, Log, Metadata, Record};

struct Logger {
    filter: LogFilter,
    glib: GlibLogger,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.enabled(metadata.target(), metadata.level())
    }

    fn log(&self, record: &Record<'_>) {
        // Disabled messages are dropped here, never printed anywhere.
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = glib_level(record.target(), record.level());
        if level == record.level() {
            self.glib.log(record);
        } else {
            self.glib.log(
                &Record::builder()
                    .level(level)
                    .target(record.target())
                    .args(*record.args())
                    .module_path(record.module_path())
                    .file(record.file())
                    .line(record.line())
                    .build(),
            );
        }
    }

    fn flush(&self) {}
}

/// Installs the logger. Call once, first thing in `main`.
pub(crate) fn init() {
    let spec = std::env::var(LOG_ENV_VAR).ok();
    let (filter, invalid) = LogFilter::from_spec(spec.as_deref());
    let max_level = filter.max_level();
    let logger = Logger { filter, glib: GlibLogger::new(GlibLoggerFormat::Structured, GlibLoggerDomain::CrateTarget) };
    // One logger for the whole process lifetime, hence leaked.
    if log::set_logger(Box::leak(Box::new(logger))).is_err() {
        return;
    }
    log::set_max_level(max_level);
    for directive in invalid {
        log::warn!("Ignoring invalid {LOG_ENV_VAR} directive {directive:?}");
    }
}

/// The level a record of `level` for `target` is handed to GLib with:
/// at most `Warn` (GLib WARNING) for other libraries' targets, whose
/// errors aren't programming errors of the app (see the module comment).
fn glib_level(target: &str, level: Level) -> Level {
    if is_own_target(target) {
        level
    } else {
        level.max(Level::Warn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_libraries_errors_are_warnings_for_glib() {
        assert_eq!(glib_level("rustls::client", Level::Error), Level::Warn);
        assert_eq!(glib_level("unknown", Level::Error), Level::Warn);
        assert_eq!(glib_level("somelib", Level::Warn), Level::Warn);
        assert_eq!(glib_level("somelib", Level::Info), Level::Info, "never raised");
        assert_eq!(glib_level("somelib", Level::Trace), Level::Trace);
    }

    #[test]
    fn kontofuxs_own_levels_are_kept() {
        assert_eq!(glib_level("kontofux::saver", Level::Error), Level::Error);
        assert_eq!(glib_level("kontofux_banking_fints", Level::Error), Level::Error);
        assert_eq!(glib_level("kontofux_bank_helper", Level::Warn), Level::Warn);
    }
}
