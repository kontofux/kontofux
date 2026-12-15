/* launcher.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How the bank operation driver gets its helper: one process per
//! operation, started by `kontofux_platform::helper` ([`PlatformLauncher`]).
//! The trait lets the driver's tests run the bank service in-process over
//! pipes instead; nothing else starts helpers. Only those tests (this
//! crate's `test-support` feature) see the trait: an app can't pass a
//! launcher that ignores the helper's allow-listed environment, working
//! directory and closed descriptors, or reports a sandbox it hasn't.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;

use kontofux_platform::helper::{self, Input, Output, Process};

/// Starts the bank helper of one operation.
pub trait HelperLauncher {
    /// Starts a helper with `args` and exactly `environment`; why not (for
    /// the log) if it can't start.
    fn start(&self, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Result<HelperChannels, String>;
}

/// A started helper: its protocol channels, its log, and its process.
pub struct HelperChannels {
    /// The protocol to the helper (its standard input).
    pub input: Input,
    /// The protocol from the helper (its standard output).
    pub output: Output,
    /// The helper's log records, one per line (its standard error).
    pub log: Output,
    pub process: Box<dyn HelperProcess>,
}

/// The helper's process, as the driver handles it.
pub trait HelperProcess {
    /// Kills it at once; nothing if it has ended.
    fn kill(&self) -> io::Result<()>;

    /// Whether it has ended.
    fn has_ended(&self) -> bool;

    /// Its exit code once it has exited by itself; `None` while it runs,
    /// when it was killed, or if that isn't known.
    fn exit_code(&self) -> Option<i32>;

    /// Resolves once it has ended.
    fn wait(&self) -> Pin<Box<dyn Future<Output = ()>>>;
}

/// The app's launcher: starts the installed bank helper at `program`.
pub struct PlatformLauncher {
    program: PathBuf,
}

impl PlatformLauncher {
    /// Starts the helper at `program`, an absolute path.
    pub fn new(program: PathBuf) -> Self {
        PlatformLauncher { program }
    }
}

impl HelperLauncher for PlatformLauncher {
    fn start(&self, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Result<HelperChannels, String> {
        let path = &self.program;
        let started =
            helper::start(path, &args, &environment).map_err(|e| format!("can't start {}: {e}", path.display()))?;
        Ok(HelperChannels {
            input: started.stdin,
            output: started.stdout,
            log: started.stderr,
            process: Box::new(started.process),
        })
    }
}

impl HelperProcess for Process {
    fn kill(&self) -> io::Result<()> {
        Process::kill(self)
    }

    fn has_ended(&self) -> bool {
        Process::has_ended(self)
    }

    fn exit_code(&self) -> Option<i32> {
        self.exit_status().and_then(|status| status.code())
    }

    fn wait(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let ended = Process::wait(self);
        Box::pin(async move {
            ended.await;
        })
    }
}
