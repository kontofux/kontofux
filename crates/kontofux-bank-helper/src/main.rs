/* main.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! `kontofux-bank-helper`: Kontofux's bank helper process.
//!
//! The app starts it (from libexecdir) for each bank operation and talks to
//! it over its standard input and output with the protocol of
//! `kontofux-banking`. It is the composition root of online banking: the
//! only place that picks the concrete banking backend. Replacing the
//! backend means replacing the adapter constructed in [`main`]. The readers
//! of imported files (`kontofux-import-readers`) wrap it. Dev mode's
//! offline demo backend (`--demo-offline`) runs instead of it only with no
//! network at all.
//!
//! Running the banking library in its own process keeps a crash, a hang or
//! a memory blow-up inside it, a blocking network call (stopped by killing
//! the process), the parsers of untrusted bank data and files, and TLS away
//! from the app, which holds the decrypted database. The process is
//! sandboxed before it reads its first request (see [`sandbox`]), and
//! reports what the sandbox enforces in its `Ready` message.

mod args;
mod clock;
mod sandbox;

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use kontofux_banking::child_log;
use kontofux_banking::sandbox::SandboxReport;
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::BankBackend;
use kontofux_banking_demo::DemoBackend;
use kontofux_banking_fints::demo::MAX_CA_LEN;
use kontofux_banking_fints::{DemoBank, FintsBackend, HttpsConnector};
use kontofux_import_readers::WithFileReaders;
use kontofux_sandbox::policy::{BANK_HELPER, BANK_HELPER_SANDBOX_SWITCH};
use kontofux_sandbox::stdio;

use crate::args::{Args, Backend, USAGE};

/// Exit codes (besides success).
const EXIT_USAGE: u8 = 2;
const EXIT_SETUP: u8 = 3;
const EXIT_SESSION: u8 = 4;

fn main() -> ExitCode {
    if stdio::is_terminal(libc::STDIN_FILENO) || stdio::is_terminal(libc::STDOUT_FILENO) {
        eprintln!("kontofux-bank-helper is started by Kontofux and can't be used on a terminal.\n{USAGE}");
        return ExitCode::from(EXIT_USAGE);
    }
    // Nothing but the three standard channels may reach the banking
    // library.
    if let Err(e) = kontofux_sandbox::close_inherited_fds(&[]) {
        eprintln!("kontofux-bank-helper: {e}");
        return ExitCode::from(EXIT_SETUP);
    }
    // First of all, so nothing can write into the protocol stream.
    let channels = match stdio::take_over() {
        Ok(channels) => channels,
        Err(e) => {
            eprintln!("kontofux-bank-helper: can't set up its file descriptors: {e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };
    child_log::install(channels.log);
    if let Err(e) = kontofux_sandbox::harden_process(BANK_HELPER.limits) {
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

    if let Some(name) = BANK_HELPER.environment.refused_variable(|name| std::env::var_os(name).is_some()) {
        log::error!("refusing to run with {name} set: only the system's trusted certificates are used");
        return ExitCode::from(EXIT_SETUP);
    }

    match &args.backend {
        Backend::Banks => run(banks(HttpsConnector::Banks), &args, channels.input, channels.output),
        // Before the sandbox, which hides where the certificate may be.
        Backend::DemoBank(path) => match demo_bank(path) {
            Ok(demo_bank) => run(banks(HttpsConnector::Demo(demo_bank)), &args, channels.input, channels.output),
            Err(e) => {
                log::error!("can't use the demo bank's certificate: {e}");
                ExitCode::from(EXIT_SETUP)
            }
        },
        Backend::OfflineDemo => {
            log::info!("running the offline demo backend: nothing is sent to any bank");
            // Before the sandbox, which hides the system's time zone.
            run(DemoBackend::on(clock::local_today()), &args, channels.input, channels.output)
        }
    }
}

/// The backend for banks: the kontofux-fints backend, with the readers of
/// imported files around it (its own statement formats stay its own).
fn banks(connector: HttpsConnector) -> WithFileReaders<FintsBackend> {
    WithFileReaders::new(FintsBackend::new(connector))
}

/// Sandboxes the helper as `args` allow and serves `backend` on the
/// protocol channels until the app ends the session.
fn run<B: BankBackend>(backend: B, args: &Args, input: File, output: File) -> ExitCode {
    let sandbox = if BANK_HELPER.environment.sandbox_turned_off(|name| std::env::var(name).ok()) {
        log::warn!("sandbox: Landlock and seccomp turned off by {BANK_HELPER_SANDBOX_SWITCH}");
        SandboxReport::TurnedOff
    } else {
        let reach = args.reach();
        let unix_sockets_for = sandbox::unix_socket_needs(&reach);
        match sandbox::restrict(&reach, unix_sockets_for) {
            Ok(report) => report,
            Err(e) => {
                log::error!("{e}");
                return ExitCode::from(EXIT_SETUP);
            }
        }
    };

    let config = ServiceConfig { sandbox, ..ServiceConfig::default() };
    match serve(backend, input, output, config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("bank service stopped: {e}");
            ExitCode::from(EXIT_SESSION)
        }
    }
}

/// The demo bank of the certificate authority at `path` (bounded read).
fn demo_bank(path: &Path) -> Result<DemoBank, String> {
    let mut ca = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_CA_LEN as u64 + 1).read_to_end(&mut ca))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    DemoBank::new(ca).map_err(|e| e.to_string())
}
