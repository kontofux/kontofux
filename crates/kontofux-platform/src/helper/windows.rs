/* windows.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The helper's start on Windows: a plain start, without confinement yet
//! (there is no Windows helper; an AppContainer, a job object and process
//! mitigations come with it). The environment gets `SystemRoot`, without
//! which Windows' own libraries (e.g. Winsock) don't initialise, and the
//! working directory is the system directory, not the app's.
//!
//! `std` starts the child with handle inheritance on, so besides the three
//! pipes every inheritable handle of the app reaches it (std's own handles
//! aren't inheritable); an explicit `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
//! comes with the Windows helper.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::Command;

const SYSTEM_ROOT: &str = "SystemRoot";

/// Adds `SystemRoot` to the environment and sets the working directory.
pub(super) fn prepare(command: &mut Command, environment: &[(OsString, OsString)]) -> io::Result<()> {
    let given = environment.iter().find(|(name, _)| name.eq_ignore_ascii_case(SYSTEM_ROOT)).map(|(_, value)| value);
    let system_root = match given {
        Some(root) => root.clone(),
        None => {
            let root = std::env::var_os(SYSTEM_ROOT).unwrap_or_default();
            command.env(SYSTEM_ROOT, &root);
            root
        }
    };
    let system_root = PathBuf::from(system_root);
    if !system_root.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "SystemRoot is not set"));
    }
    command.current_dir(system_root.join("System32"));
    Ok(())
}

/// Waiting for the process handle needs the Windows API, which this crate
/// doesn't use yet: the waiter thread checks regularly instead. (The
/// handle stays valid until it is closed, so a kill never reaches another
/// process.)
pub(super) fn wait_until_ended(_id: u32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
