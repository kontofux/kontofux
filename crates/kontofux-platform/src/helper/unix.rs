/* unix.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The helper's start on Unix (Linux, macOS).
//!
//! What `std::process::Command` does by itself in the child: the three pipes
//! become descriptors 0 to 2, the signal mask is emptied and `SIGPIPE` gets
//! its default action back; descriptors Rust opened are close-on-exec. What
//! is added here, as GLib's spawn did it for GIO's subprocesses:
//!
//! - every descriptor from 3 up is marked close-on-exec, so a descriptor
//!   the app (or a library in it) opened without that flag doesn't reach the
//!   helper. They are marked, not closed: std's own pipe that reports a
//!   failed exec to the parent is one of them and must work until the exec;
//!   the exec then closes all of them at once;
//! - `SIGHUP`, `SIGINT`, `SIGTERM` and `SIGCHLD` get their default action
//!   (the app may have been started with them ignored, e.g. by `nohup`).
//!
//! The working directory is `/`. The process group and session stay the
//! app's, as with GIO; the helper starts its own session itself.

use std::ffi::OsString;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Most descriptors the fallback without `close_range` marks (a soft limit
/// of "unlimited" must not make the child loop for long).
const MOST_DESCRIPTORS: libc::c_int = 1 << 16;

/// Sets the working directory and what the child does before the exec.
pub(super) fn prepare(command: &mut Command, _environment: &[(OsString, OsString)]) -> io::Result<()> {
    command.current_dir("/");
    set_up_child(command, last_descriptor());
    Ok(())
}

/// The highest descriptor the app can have open: below its limit of open
/// files (determined here, in the parent: nothing in the child may
/// allocate or take a lock).
#[allow(unsafe_code)]
fn last_descriptor() -> libc::c_int {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `limit` is a valid rlimit for getrlimit to fill in.
    let count = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        limit.rlim_cur
    } else {
        MOST_DESCRIPTORS as libc::rlim_t
    };
    libc::c_int::try_from(count).unwrap_or(MOST_DESCRIPTORS).min(MOST_DESCRIPTORS) - 1
}

#[allow(unsafe_code)]
fn set_up_child(command: &mut Command, last_descriptor: libc::c_int) {
    // SAFETY: the closure runs in the child between fork and exec. The app
    // has other threads, whose locks (e.g. the allocator's) may stay held
    // forever in the child, so only async-signal-safe functions may run
    // there. It calls only `signal`, `syscall(SYS_close_range)` and `fcntl`,
    // thin wrappers of system calls that are async-signal-safe; it
    // allocates nothing, takes no lock and reads only the integer it
    // captured. It closes no descriptor (it only marks them close-on-exec),
    // so no descriptor std still uses in the child goes away under it, and
    // it changes nothing in the parent: descriptor flags belong to the
    // child's own descriptor table.
    unsafe {
        command.pre_exec(move || {
            reset_signal_actions();
            close_descriptors_on_exec(last_descriptor);
            Ok(())
        });
    }
}

/// Gives the signals the app may have ignored their default action back.
/// Runs in the child before the exec: async-signal-safe only.
#[allow(unsafe_code)]
fn reset_signal_actions() {
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGCHLD] {
        // SAFETY: `signal` is async-signal-safe, and SIG_DFL is a valid
        // action for each of these signals.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

/// Marks every descriptor from 3 up close-on-exec. Runs in the child
/// before the exec: async-signal-safe only, no allocation.
#[allow(unsafe_code)]
fn close_descriptors_on_exec(last_descriptor: libc::c_int) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: close_range with CLOSE_RANGE_CLOEXEC (Linux 5.11) only
        // sets the close-on-exec flag of the open descriptors in the range.
        let marked = unsafe {
            libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC)
        };
        if marked == 0 {
            return;
        }
    }
    // Older kernels, a filter refusing close_range, macOS: one by one.
    for descriptor in 3..=last_descriptor {
        // SAFETY: F_SETFD only sets the descriptor's flags; one that isn't
        // open fails with EBADF, which changes nothing.
        unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Waits until the process `id` (a child of this process) has ended,
/// without reaping it: until it is reaped its id can't be given to another
/// process, so a kill meanwhile still reaches this one.
#[allow(unsafe_code)]
pub(super) fn wait_until_ended(id: u32) -> io::Result<()> {
    loop {
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: `info` is writable memory for one siginfo_t, which
        // waitid fills in; it is not read here.
        let result = unsafe { libc::waitid(libc::P_PID, id, info.as_mut_ptr(), libc::WEXITED | libc::WNOWAIT) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
