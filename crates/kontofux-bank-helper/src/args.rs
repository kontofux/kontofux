/* args.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The helper's command line. Strict: exactly the known options, nothing
//! else; `--protocol` once and required, `--demo-bank` and `--offline` at
//! most once, `--connect-port` as often as needed but never with
//! `--offline`. The helper never derives paths on its own; everything comes
//! from the app.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use kontofux_banking::PROTOCOL_VERSION;

use crate::sandbox::Reach;

/// The parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub network: Network,
    /// Dev mode: the demo bank's certificate authority (DER), the only one
    /// trusted, and only loopback servers. Read before the sandbox applies.
    pub demo_bank: Option<PathBuf>,
}

/// What the operation may reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Network {
    /// Nothing (`--offline`): the request never talks to the bank.
    Offline,
    /// The bank: besides 443 and 53 the given TCP ports (a bank server's
    /// explicit port); in dev mode only them.
    Online { connect_ports: Vec<u16> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgsError {
    Unknown(String),
    Missing(&'static str),
    Repeated(&'static str),
    MissingValue(&'static str),
    BadProtocol(String),
    RelativeDemoBank,
    BadPort(String),
    TooMany(&'static str),
    PortsOffline,
}

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgsError::Unknown(arg) => write!(f, "unknown argument {arg:?}"),
            ArgsError::Missing(option) => write!(f, "{option} is required"),
            ArgsError::Repeated(option) => write!(f, "{option} given more than once"),
            ArgsError::MissingValue(option) => write!(f, "{option} needs a value"),
            ArgsError::BadProtocol(version) => {
                write!(f, "the app speaks protocol version {version}, this helper {PROTOCOL_VERSION}")
            }
            ArgsError::RelativeDemoBank => f.write_str("--demo-bank must be an absolute path"),
            ArgsError::BadPort(port) => write!(f, "--connect-port {port:?} is not a port from 1 to 65535"),
            ArgsError::TooMany(option) => write!(f, "{option} given too often"),
            ArgsError::PortsOffline => f.write_str("--connect-port and --offline exclude each other"),
        }
    }
}

impl std::error::Error for ArgsError {}

pub const USAGE: &str = "usage: kontofux-bank-helper --protocol VERSION [--demo-bank CA_FILE] \
                         [--offline | --connect-port PORT...] \
                         (internal helper of Kontofux, started by the app)";

/// Upper bound for `--connect-port`: the app passes a handful.
const MAX_PORTS: usize = 16;

impl Args {
    /// Parses the arguments after the program name.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, ArgsError> {
        let mut protocol: Option<OsString> = None;
        let mut demo_bank: Option<OsString> = None;
        let mut offline = false;
        let mut connect_ports = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (name, slot) = match arg.to_str() {
                Some("--protocol") => ("--protocol", &mut protocol),
                Some("--demo-bank") => ("--demo-bank", &mut demo_bank),
                Some("--offline") => {
                    if offline {
                        return Err(ArgsError::Repeated("--offline"));
                    }
                    offline = true;
                    continue;
                }
                Some("--connect-port") => {
                    let value = args.next().ok_or(ArgsError::MissingValue("--connect-port"))?;
                    let port = value
                        .to_str()
                        .filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|text| text.parse::<u16>().ok())
                        .filter(|&port| port != 0)
                        .ok_or_else(|| ArgsError::BadPort(value.to_string_lossy().into_owned()))?;
                    if connect_ports.len() == MAX_PORTS {
                        return Err(ArgsError::TooMany("--connect-port"));
                    }
                    connect_ports.push(port);
                    continue;
                }
                _ => return Err(ArgsError::Unknown(arg.to_string_lossy().into_owned())),
            };
            if slot.is_some() {
                return Err(ArgsError::Repeated(name));
            }
            *slot = Some(args.next().ok_or(ArgsError::MissingValue(name))?);
        }

        let protocol = protocol.ok_or(ArgsError::Missing("--protocol"))?;
        if protocol.to_str() != Some(PROTOCOL_VERSION.to_string().as_str()) {
            return Err(ArgsError::BadProtocol(protocol.to_string_lossy().into_owned()));
        }
        let demo_bank = demo_bank.map(PathBuf::from);
        if demo_bank.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(ArgsError::RelativeDemoBank);
        }
        let network = match (offline, connect_ports.is_empty()) {
            (true, true) => Network::Offline,
            (true, false) => return Err(ArgsError::PortsOffline),
            (false, _) => Network::Online { connect_ports },
        };
        Ok(Self { network, demo_bank })
    }

    /// Where the sandbox lets the helper connect to.
    pub fn reach(&self) -> Reach {
        match (&self.network, self.demo_bank.is_some()) {
            (Network::Offline, _) => Reach::Offline,
            (Network::Online { connect_ports }, false) => Reach::Banks(connect_ports.clone()),
            (Network::Online { connect_ports }, true) => Reach::DemoBank(connect_ports.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, ArgsError> {
        Args::parse(args.iter().map(OsString::from))
    }

    /// The arguments after `--protocol <version>`.
    fn with(extra: &[&str]) -> Result<Args, ArgsError> {
        let version = PROTOCOL_VERSION.to_string();
        let mut all = vec!["--protocol", &version];
        all.extend_from_slice(extra);
        parse(&all)
    }

    #[test]
    fn the_app_s_arguments_are_accepted() {
        let args = with(&[]).unwrap();
        assert_eq!(args, Args { network: Network::Online { connect_ports: vec![] }, demo_bank: None });
        assert_eq!(args.reach(), Reach::Banks(vec![]));
        let version = PROTOCOL_VERSION.to_string();
        let demo = parse(&["--demo-bank", "/srv/demobank/var/tls/ca.der", "--protocol", &version]).unwrap();
        assert_eq!(demo.demo_bank, Some(PathBuf::from("/srv/demobank/var/tls/ca.der")));
        assert_eq!(demo.reach(), Reach::DemoBank(vec![]));
    }

    #[test]
    fn ports_may_repeat() {
        let args = with(&["--connect-port", "8443", "--connect-port", "3000"]).unwrap();
        assert_eq!(args.network, Network::Online { connect_ports: vec![8443, 3000] });
        assert_eq!(args.reach(), Reach::Banks(vec![8443, 3000]));
        let demo = with(&["--connect-port", "3443", "--demo-bank", "/ca.der"]).unwrap();
        assert_eq!(demo.reach(), Reach::DemoBank(vec![3443]));
    }

    #[test]
    fn bad_ports_are_refused() {
        for port in ["0", "65536", "-1", "+443", "443 ", "", "x"] {
            assert_eq!(with(&["--connect-port", port]), Err(ArgsError::BadPort(port.into())), "{port:?}");
        }
        assert_eq!(with(&["--connect-port"]), Err(ArgsError::MissingValue("--connect-port")));
        let many: Vec<&str> = std::iter::repeat_n(["--connect-port", "1"], MAX_PORTS + 1).flatten().collect();
        assert_eq!(with(&many), Err(ArgsError::TooMany("--connect-port")));
    }

    #[test]
    fn offline_means_no_network_even_for_the_demo_bank() {
        let args = with(&["--offline"]).unwrap();
        assert_eq!(args.network, Network::Offline);
        assert_eq!(args.reach(), Reach::Offline);
        assert_eq!(with(&["--offline", "--demo-bank", "/ca.der"]).unwrap().reach(), Reach::Offline);
        assert_eq!(with(&["--offline", "--connect-port", "443"]), Err(ArgsError::PortsOffline));
        assert_eq!(with(&["--connect-port", "443", "--offline"]), Err(ArgsError::PortsOffline));
        assert_eq!(with(&["--offline", "--offline"]), Err(ArgsError::Repeated("--offline")));
    }

    #[test]
    fn the_demo_bank_is_named_once_by_an_absolute_path() {
        assert_eq!(with(&["--demo-bank", "ca.der"]), Err(ArgsError::RelativeDemoBank));
        assert_eq!(with(&["--demo-bank"]), Err(ArgsError::MissingValue("--demo-bank")));
        assert_eq!(with(&["--demo-bank", "/a.der", "--demo-bank", "/b.der"]), Err(ArgsError::Repeated("--demo-bank")));
    }

    #[test]
    fn everything_else_is_refused() {
        let version = PROTOCOL_VERSION.to_string();
        assert_eq!(parse(&[]), Err(ArgsError::Missing("--protocol")));
        assert_eq!(parse(&["--protocol"]), Err(ArgsError::MissingValue("--protocol")));
        assert_eq!(parse(&["--protocol", &version, "--protocol", &version]), Err(ArgsError::Repeated("--protocol")));
        assert_eq!(parse(&["--protocol", "0"]), Err(ArgsError::BadProtocol("0".into())));
        assert_eq!(
            parse(&["--protocol", &version, "--runtime-dir", "/run/user/1000/kontofux"]),
            Err(ArgsError::Unknown("--runtime-dir".into()))
        );
        assert_eq!(parse(&["--protocol", &version, "--dev"]), Err(ArgsError::Unknown("--dev".into())));
        assert_eq!(parse(&["--protocol", &version, "--hide", "/data"]), Err(ArgsError::Unknown("--hide".into())));
        assert_eq!(parse(&["--protocol=1"]), Err(ArgsError::Unknown("--protocol=1".into())));
        assert_eq!(parse(&["extra"]), Err(ArgsError::Unknown("extra".into())));
    }
}
