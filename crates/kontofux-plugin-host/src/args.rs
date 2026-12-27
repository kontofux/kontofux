/* args.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The host's command line. Strict: `--protocol` once and required,
//! `--offline` and `--demo` at most once each, nothing else. The host never
//! derives paths on its own; its plugin comes over the protocol.

use std::ffi::OsString;
use std::fmt;

use kontofux_banking::PROTOCOL_VERSION;

/// The parsed command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Args {
    /// The operation reaches nothing (`--offline`).
    pub offline: bool,
    /// Dev mode (`--demo`): demo plugins may run, and the plugin reaches
    /// only the loopback test server (if one is named) or nothing.
    pub demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgsError {
    Unknown(String),
    Missing(&'static str),
    Repeated(&'static str),
    MissingValue(&'static str),
    BadProtocol(String),
}

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgsError::Unknown(arg) => write!(f, "unknown argument {arg:?}"),
            ArgsError::Missing(option) => write!(f, "{option} is required"),
            ArgsError::Repeated(option) => write!(f, "{option} given more than once"),
            ArgsError::MissingValue(option) => write!(f, "{option} needs a value"),
            ArgsError::BadProtocol(version) => {
                write!(f, "the app speaks protocol version {version}, this host {PROTOCOL_VERSION}")
            }
        }
    }
}

impl std::error::Error for ArgsError {}

pub const USAGE: &str = "usage: kontofux-plugin-host --protocol VERSION [--offline] [--demo] \
                         (internal plugin host of Kontofux, started by the app)";

impl Args {
    /// Parses the arguments after the program name.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, ArgsError> {
        let mut protocol: Option<OsString> = None;
        let mut offline = false;
        let mut demo = false;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let flag = match arg.to_str() {
                Some("--protocol") => {
                    if protocol.is_some() {
                        return Err(ArgsError::Repeated("--protocol"));
                    }
                    protocol = Some(args.next().ok_or(ArgsError::MissingValue("--protocol"))?);
                    continue;
                }
                Some("--offline") => (&mut offline, "--offline"),
                Some("--demo") => (&mut demo, "--demo"),
                _ => return Err(ArgsError::Unknown(arg.to_string_lossy().into_owned())),
            };
            if std::mem::replace(flag.0, true) {
                return Err(ArgsError::Repeated(flag.1));
            }
        }
        let protocol = protocol.ok_or(ArgsError::Missing("--protocol"))?;
        if protocol.to_str() != Some(PROTOCOL_VERSION.to_string().as_str()) {
            return Err(ArgsError::BadProtocol(protocol.to_string_lossy().into_owned()));
        }
        Ok(Self { offline, demo })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, ArgsError> {
        Args::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn the_app_s_arguments_are_accepted() {
        let version = PROTOCOL_VERSION.to_string();
        assert_eq!(parse(&["--protocol", &version]), Ok(Args { offline: false, demo: false }));
        assert_eq!(parse(&["--offline", "--protocol", &version, "--demo"]), Ok(Args { offline: true, demo: true }));
    }

    #[test]
    fn everything_else_is_refused() {
        let version = PROTOCOL_VERSION.to_string();
        assert_eq!(parse(&[]), Err(ArgsError::Missing("--protocol")));
        assert_eq!(parse(&["--protocol"]), Err(ArgsError::MissingValue("--protocol")));
        assert_eq!(parse(&["--protocol", "1"]), Err(ArgsError::BadProtocol("1".into())));
        assert_eq!(parse(&["--protocol", &version, "--protocol", &version]), Err(ArgsError::Repeated("--protocol")));
        assert_eq!(parse(&["--protocol", &version, "--demo", "--demo"]), Err(ArgsError::Repeated("--demo")));
        assert_eq!(parse(&["--protocol", &version, "--offline", "--offline"]), Err(ArgsError::Repeated("--offline")));
        for unknown in ["--dev", "--plugin", "/path/plugin.wasm", "--demo=1", "--connect-port"] {
            assert_eq!(parse(&["--protocol", &version, unknown]), Err(ArgsError::Unknown(unknown.into())));
        }
    }
}
