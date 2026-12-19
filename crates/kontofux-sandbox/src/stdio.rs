/* stdio.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Taking over the standard file descriptors of a process the app talks
//! to over them (the bank helper, the plugin host).
//!
//! The app talks to the process over its standard input and output and
//! reads its log from standard error. Anything else that printed to
//! standard output (a library, a panic message written by mistake) would
//! corrupt the protocol stream. So, before anything else runs, the process
//! moves the three channels to new descriptors (close-on-exec) and points
//! 0, 1 and 2 at `/dev/null`.

use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// The process's own channels, separate from descriptors 0, 1 and 2.
pub struct Channels {
    /// Protocol frames from the app (was standard input).
    pub input: File,
    /// Protocol frames to the app (was standard output).
    pub output: File,
    /// Log records to the app (was standard error).
    pub log: File,
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn duplicate(fd: RawFd) -> io::Result<File> {
    // SAFETY: F_DUPFD_CLOEXEC on a standard descriptor; fails cleanly if it
    // isn't open.
    let new = check(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) })?;
    // SAFETY: `new` is a fresh descriptor owned by nobody else.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(new) }))
}

/// Whether `fd` is a terminal (the process was started by hand).
pub fn is_terminal(fd: RawFd) -> bool {
    // SAFETY: isatty only queries the descriptor.
    unsafe { libc::isatty(fd) == 1 }
}

/// Moves the standard channels to new descriptors and silences 0, 1 and 2.
pub fn take_over() -> io::Result<Channels> {
    let channels = Channels {
        input: duplicate(libc::STDIN_FILENO)?,
        output: duplicate(libc::STDOUT_FILENO)?,
        log: duplicate(libc::STDERR_FILENO)?,
    };
    // SAFETY: a valid NUL-terminated path; the result is checked.
    let null = check(unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) })?;
    // SAFETY: `null` is a fresh descriptor owned by nobody else.
    let null = unsafe { OwnedFd::from_raw_fd(null) };
    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: dup2 between two open descriptors only changes the table.
        check(unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&null), fd) })?;
    }
    Ok(channels)
}
