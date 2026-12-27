/* main.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! `kontofux-plugin-host`: runs one plugin for one operation.
//!
//! The app starts it (from libexecdir) after its plugin gate let the
//! operation run, talks to it over its standard input and output with the
//! bank service protocol, and sends it the approved plugin right after the
//! handshake. Before it reads anything it sandboxes itself
//! ([`PLUGIN_HOST`]: system files only, nothing writable, TCP only to HTTPS
//! and DNS, or to nothing for an offline operation, seccomp), and reports
//! what applies in its `Ready`.
//!
//! In dev mode (`--demo`) demo plugins may run, and the plugin reaches only
//! the loopback test server the app names (`KONTOFUX_PLUGIN_TEST_SERVER`,
//! trusting only `KONTOFUX_PLUGIN_TEST_CA`), or nothing. Outside dev mode
//! the host refuses to run with either variable set, and refuses demo and
//! unsigned plugins.

mod args;

use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use kontofux_banking::child_log;
use kontofux_banking::log_forward::{LogFilter, LOG_ENV_VAR};
use kontofux_banking::plugin::PluginCode;
use kontofux_banking::sandbox::{LandlockReport, Protection, SandboxReport, SeccompReport, UnixSocketNeed};
use kontofux_banking::service::{serve_plugin, ServiceConfig};
use kontofux_plugin_host::clock;
use kontofux_plugin_host::egress::{Destination, SystemResolver};
use kontofux_plugin_host::{HostConfig, PluginBackend, PluginRuntime, RuntimeLimits};
use kontofux_sandbox::landlock::LandlockStatus;
use kontofux_sandbox::policy::{self, Reach, Restrictions, PLUGIN_HOST, PLUGIN_TEST_SERVER_VARS};
use kontofux_sandbox::seccomp::{SeccompStatus, Sockets};
use kontofux_sandbox::stdio;

use crate::args::{Args, USAGE};

/// Exit codes (besides success).
const EXIT_USAGE: u8 = 2;
const EXIT_SETUP: u8 = 3;
const EXIT_SESSION: u8 = 4;

/// The largest test certificate authority read.
const MAX_CA_LEN: u64 = 64 << 10;

/// What the ids of demo plugins start with (as the app's gate has it).
const DEMO_PREFIX: &str = "demo-";

fn main() -> ExitCode {
    if stdio::is_terminal(libc::STDIN_FILENO) || stdio::is_terminal(libc::STDOUT_FILENO) {
        eprintln!("kontofux-plugin-host is started by Kontofux and can't be used on a terminal.\n{USAGE}");
        return ExitCode::from(EXIT_USAGE);
    }
    if let Err(e) = kontofux_sandbox::close_inherited_fds(&[]) {
        eprintln!("kontofux-plugin-host: {e}");
        return ExitCode::from(EXIT_SETUP);
    }
    let channels = match stdio::take_over() {
        Ok(channels) => channels,
        Err(e) => {
            eprintln!("kontofux-plugin-host: can't set up its file descriptors: {e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };
    child_log::install(channels.log);
    if let Err(e) = kontofux_sandbox::harden_process(PLUGIN_HOST.limits) {
        log::error!("{e}");
        return ExitCode::from(EXIT_SETUP);
    }
    let args = match Args::parse(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            log::error!("{e}; {USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if let Some(name) = PLUGIN_HOST.environment.refused_variable(|name| std::env::var_os(name).is_some()) {
        log::error!("refusing to run with {name} set: only the system's trusted certificates are used");
        return ExitCode::from(EXIT_SETUP);
    }
    // Before the sandbox, which hides the certificate's file.
    let destination = match destination(&args) {
        Ok(destination) => destination,
        Err(e) => {
            log::error!("{e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };
    // Before the sandbox, which hides the system's time zone.
    let today = clock::local_today();
    let locale = clock::locale(|name| std::env::var(name).ok());

    let sandbox = match restrict(&destination) {
        Ok(report) => report,
        Err(e) => {
            log::error!("{e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };

    let (log_filter, _) = LogFilter::from_spec(std::env::var(LOG_ENV_VAR).ok().as_deref());
    let demo = args.demo;
    let protection = sandbox.protection();
    let load = move |code: PluginCode| {
        // The app refuses such a host too; this is the backstop: a plugin
        // is never compiled, let alone run, without any sandbox.
        protected(protection)?;
        let unsigned = code.signer.as_bytes() == &[0; 32];
        if !demo && (code.plugin.as_str().starts_with(DEMO_PREFIX) || unsigned) {
            return Err("demo and unsigned plugins run only in dev mode".to_owned());
        }
        let config = HostConfig {
            limits: RuntimeLimits::default(),
            http: Default::default(),
            destination,
            resolver: Box::new(|| Box::new(SystemResolver)),
            today,
            locale,
            log_filter,
            // Only a developer's runner replays or records.
            tap: None,
            extras: kontofux_plugin_host::extras::LeftOut::Logged,
        };
        log::info!("running plugin {} {}", code.plugin, code.version);
        PluginRuntime::load(code, config).map(PluginBackend::new)
    };
    let config = ServiceConfig { sandbox, ..ServiceConfig::default() };
    match serve_plugin(load, channels.input, channels.output, config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("plugin service stopped: {e}");
            ExitCode::from(EXIT_SESSION)
        }
    }
}

/// Whether a plugin may be loaded under a sandbox of `protection`: not
/// without one at all.
fn protected(protection: Protection) -> Result<(), String> {
    match protection {
        Protection::None => Err("no sandbox applies here (neither Landlock nor seccomp): no plugin runs".into()),
        Protection::Full | Protection::Reduced | Protection::TurnedOff => Ok(()),
    }
}

/// Where the plugin's requests go (see the module docs).
fn destination(args: &Args) -> Result<Destination, String> {
    let server = std::env::var_os(PLUGIN_TEST_SERVER_VARS[0]);
    let ca = std::env::var_os(PLUGIN_TEST_SERVER_VARS[1]);
    if !args.demo {
        if server.is_some() || ca.is_some() {
            return Err("refusing to run with a test server outside dev mode".into());
        }
        return Ok(if args.offline { Destination::Offline } else { Destination::Public });
    }
    if args.offline {
        return Ok(Destination::Offline);
    }
    let (Some(server), Some(ca)) = (server, ca) else {
        log::info!("dev mode without a plugin test server: the plugin reaches nothing");
        return Ok(Destination::Offline);
    };
    let address: SocketAddr = server
        .to_str()
        .and_then(|text| text.parse().ok())
        .filter(|address: &SocketAddr| address.ip().is_loopback() && address.port() != 0)
        .ok_or("the plugin test server must be a loopback address with its port")?;
    let path = Path::new(&ca);
    if !path.is_absolute() {
        return Err("the plugin test server's certificate authority must be an absolute path".into());
    }
    let mut der = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_CA_LEN + 1).read_to_end(&mut der))
        .map_err(|e| format!("can't read the plugin test server's certificate authority: {e}"))?;
    if der.is_empty() || der.len() as u64 > MAX_CA_LEN {
        return Err("the plugin test server's certificate authority is empty or too large".into());
    }
    Ok(Destination::TestServer { address, ca: der })
}

/// The Landlock policy and seccomp filter for what `destination` reaches.
/// Never Unix sockets, unlike the bank helper on a system whose name
/// service needs one: Landlock doesn't restrict connecting to a socket
/// file, and a plugin's host has no business with local services. glibc
/// then resolves through DNS (`/etc/resolv.conf`) where `hosts:` names
/// `dns`; where it names only a Unix socket service, plugins can't resolve
/// their hosts (docs/threat-model.md).
fn restrictions(destination: &Destination) -> Restrictions {
    let reach = match destination {
        Destination::Offline => Reach::Offline,
        Destination::Public => Reach::Services(Vec::new()),
        Destination::TestServer { address, .. } => Reach::OnlyPorts(vec![address.port()]),
    };
    PLUGIN_HOST.restrictions(&reach, false)
}

/// Landlock and seccomp for what `destination` reaches; what applied, for
/// the app. An error means a restriction failed half-way, which is fatal.
fn restrict(destination: &Destination) -> Result<SandboxReport, kontofux_sandbox::HardeningError> {
    if *destination == Destination::Public && policy::name_resolution_needs_unix_sockets() {
        log::warn!("sandbox: this system resolves names only through a local service, which plugins can't reach");
    }
    let restrictions = restrictions(destination);
    let unix_sockets_for = match restrictions.sockets {
        Sockets::IpAndUnix => vec![UnixSocketNeed::NameResolution],
        Sockets::Ip | Sockets::None => Vec::new(),
    };
    let applied = restrictions.apply()?;
    let landlock = match applied.landlock {
        LandlockStatus::Enforced { abi, network, scoped } => Some(LandlockReport { abi, network, scoped }),
        LandlockStatus::Unavailable(reason) => {
            log::warn!("sandbox: no file system restriction: {reason}");
            None
        }
    };
    let seccomp = match applied.seccomp {
        SeccompStatus::Enforced => Some(SeccompReport { unix_sockets_for }),
        SeccompStatus::UnsupportedArchitecture => {
            log::warn!("sandbox: no seccomp filter for this architecture");
            None
        }
        SeccompStatus::Unavailable => {
            log::warn!("sandbox: the kernel can't install a seccomp filter");
            None
        }
    };
    let report = SandboxReport::Applied { landlock, seccomp };
    match report.protection() {
        Protection::Full => log::debug!("sandbox: {report}"),
        _ => log::warn!("sandbox: reduced protection: {report}"),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever the plugin reaches, and whatever this system's name
    /// service would need, the host gets no Unix socket.
    #[test]
    fn the_host_never_gets_unix_sockets() {
        let test_server = Destination::TestServer { address: "127.0.0.1:4443".parse().unwrap(), ca: vec![1] };
        for (destination, sockets) in
            [(Destination::Public, Sockets::Ip), (test_server, Sockets::Ip), (Destination::Offline, Sockets::None)]
        {
            assert_eq!(restrictions(&destination).sockets, sockets, "{destination:?}");
        }
    }

    #[test]
    fn no_plugin_loads_without_any_sandbox() {
        assert!(protected(Protection::None).is_err());
        for protection in [Protection::Full, Protection::Reduced, Protection::TurnedOff] {
            assert_eq!(protected(protection), Ok(()));
        }
    }
}
