/* sandbox.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the bank helper's sandbox enforces, as the helper reports it in
//! [`ServiceMessage::Ready`](crate::protocol::ServiceMessage::Ready), before
//! it has read any request (so before it has seen any data a bank or a file
//! could have crafted).
//!
//! The app decides what to do with it ([`SandboxReport::protection`]): run
//! normally, tell the user that protection is reduced, or refuse to run an
//! operation in a helper that isn't isolated at all.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::validate::{self, ensure, Validate};

/// The helper's sandbox as applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxReport {
    /// Turned off on purpose (`KONTOFUX_BANK_HELPER_SANDBOX=off` in the
    /// app's environment). The process hardening still applies.
    TurnedOff,
    /// Applied as far as the kernel supports it.
    Applied {
        /// `None`: the kernel can't enforce Landlock (or only an ABI older
        /// than the helper uses).
        landlock: Option<LandlockReport>,
        /// `None`: no seccomp filter (kernel or architecture).
        seccomp: Option<SeccompReport>,
    },
}

/// The enforced Landlock restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockReport {
    /// The kernel's Landlock ABI version.
    pub abi: u32,
    /// TCP limited to the bank's and DNS ports (ABI 4, Linux 6.7).
    pub network: bool,
    /// Signals and abstract Unix sockets limited to the helper (ABI 6,
    /// Linux 6.12).
    pub scoped: bool,
}

/// The installed seccomp filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeccompReport {
    /// Why Unix sockets stay allowed; empty if they are refused.
    pub unix_sockets_for: Vec<UnixSocketNeed>,
}

/// What on this system needs Unix sockets inside the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnixSocketNeed {
    /// Host names can only be resolved through a socket (e.g.
    /// nss-resolve without the `dns` fallback).
    NameResolution,
}

/// How well the helper is isolated, in the terms the app acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Landlock and seccomp are both enforced.
    Full,
    /// One of them is missing on this system.
    Reduced,
    /// The user turned the sandbox off.
    TurnedOff,
    /// Neither can be enforced on this system.
    None,
}

impl SandboxReport {
    /// What the app makes of the report.
    pub fn protection(&self) -> Protection {
        match self {
            SandboxReport::TurnedOff => Protection::TurnedOff,
            SandboxReport::Applied { landlock: Some(_), seccomp: Some(_) } => Protection::Full,
            SandboxReport::Applied { landlock: None, seccomp: None } => Protection::None,
            SandboxReport::Applied { .. } => Protection::Reduced,
        }
    }
}

impl fmt::Display for UnixSocketNeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UnixSocketNeed::NameResolution => "name resolution",
        })
    }
}

/// A one-line technical summary (English, for logs and the troubleshooting
/// information).
impl fmt::Display for SandboxReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (landlock, seccomp) = match self {
            SandboxReport::TurnedOff => return f.write_str("turned off (KONTOFUX_BANK_HELPER_SANDBOX=off)"),
            SandboxReport::Applied { landlock, seccomp } => (landlock, seccomp),
        };
        match landlock {
            Some(landlock) => {
                write!(f, "Landlock ABI {}: file system", landlock.abi)?;
                if landlock.network {
                    f.write_str(", TCP ports")?;
                }
                if landlock.scoped {
                    f.write_str(", signals and abstract sockets")?;
                }
            }
            None => f.write_str("no Landlock")?,
        }
        match seccomp {
            Some(seccomp) if seccomp.unix_sockets_for.is_empty() => f.write_str("; seccomp filter, no Unix sockets"),
            Some(seccomp) => {
                f.write_str("; seccomp filter, Unix sockets allowed for ")?;
                for (index, need) in seccomp.unix_sockets_for.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{need}")?;
                }
                Ok(())
            }
            None => f.write_str("; no seccomp filter"),
        }
    }
}

impl Validate for SandboxReport {
    fn validate(&self) -> validate::Result {
        let SandboxReport::Applied { landlock, seccomp } = self else {
            return Ok(());
        };
        if let Some(landlock) = landlock {
            // The helper uses Landlock from ABI 2; anything absurd is a
            // broken helper.
            ensure((2..=1000).contains(&landlock.abi), "sandbox.landlock.abi", "out of range")?;
        }
        if let Some(seccomp) = seccomp {
            let needs = &seccomp.unix_sockets_for;
            ensure(needs.len() <= 3, "sandbox.seccomp.unix_sockets_for", "too many")?;
            let unique = needs.iter().enumerate().all(|(index, need)| !needs[..index].contains(need));
            ensure(unique, "sandbox.seccomp.unix_sockets_for", "repeated")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(landlock: bool, seccomp: bool) -> SandboxReport {
        SandboxReport::Applied {
            landlock: landlock.then_some(LandlockReport { abi: 6, network: true, scoped: true }),
            seccomp: seccomp.then(|| SeccompReport { unix_sockets_for: vec![] }),
        }
    }

    #[test]
    fn protection_follows_what_was_enforced() {
        assert_eq!(applied(true, true).protection(), Protection::Full);
        assert_eq!(applied(true, false).protection(), Protection::Reduced);
        assert_eq!(applied(false, true).protection(), Protection::Reduced);
        assert_eq!(applied(false, false).protection(), Protection::None);
        assert_eq!(SandboxReport::TurnedOff.protection(), Protection::TurnedOff);
    }

    #[test]
    fn the_summary_names_every_part() {
        assert_eq!(
            applied(true, true).to_string(),
            "Landlock ABI 6: file system, TCP ports, signals and abstract sockets; seccomp filter, no Unix sockets"
        );
        let partial = SandboxReport::Applied {
            landlock: Some(LandlockReport { abi: 3, network: false, scoped: false }),
            seccomp: Some(SeccompReport { unix_sockets_for: vec![UnixSocketNeed::NameResolution] }),
        };
        assert_eq!(
            partial.to_string(),
            "Landlock ABI 3: file system; seccomp filter, Unix sockets allowed for name resolution"
        );
        assert_eq!(applied(false, false).to_string(), "no Landlock; no seccomp filter");
        assert_eq!(SandboxReport::TurnedOff.to_string(), "turned off (KONTOFUX_BANK_HELPER_SANDBOX=off)");
    }

    #[test]
    fn implausible_reports_are_invalid() {
        assert!(applied(true, true).validate().is_ok());
        let old_abi = SandboxReport::Applied {
            landlock: Some(LandlockReport { abi: 1, network: false, scoped: false }),
            seccomp: None,
        };
        assert!(old_abi.validate().is_err());
        let repeated = SandboxReport::Applied {
            landlock: None,
            seccomp: Some(SeccompReport {
                unix_sockets_for: vec![UnixSocketNeed::NameResolution, UnixSocketNeed::NameResolution],
            }),
        };
        assert!(repeated.validate().is_err());
    }
}
