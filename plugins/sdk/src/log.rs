/* log.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The plugin's log, for its developer: dropped unless the user names the
//! plugin in `KONTOFUX_LOG` (`plugin::<id>=debug`); every secret the host
//! handed out is replaced first, as far as it can tell. Never log account
//! data (names, amounts, IBANs) in a released plugin: a user who turns the
//! log on for a bug report would put it into their system journal. What a
//! plugin prints to standard output or error goes to the same log.

pub use crate::bindings::kontofux::plugin::host::LogLevel;
use crate::sys;

pub fn log(level: LogLevel, message: &str) {
    sys::log(level, message)
}

pub fn error(message: &str) {
    log(LogLevel::Error, message)
}

pub fn warn(message: &str) {
    log(LogLevel::Warn, message)
}

pub fn info(message: &str) {
    log(LogLevel::Info, message)
}

pub fn debug(message: &str) {
    log(LogLevel::Debug, message)
}

pub fn trace(message: &str) {
    log(LogLevel::Trace, message)
}
