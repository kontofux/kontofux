/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Process hardening for Kontofux's processes on Linux.
//!
//! - [`disable_core_dumps`]: no core files with decrypted data (both
//!   processes).
//! - [`harden_process`]: everything that applies to the whole bank helper
//!   process: its own session (no controlling terminal), no new
//!   privileges, not dumpable (no core dumps, no `ptrace`/`/proc/<pid>/mem`
//!   access by other processes of the user), resource limits.
//! - [`close_inherited_fds`]: closes descriptors the helper didn't ask for.
//! - [`landlock`]: restricts the file system (and, from Landlock ABI 4,
//!   TCP ports) to what the helper needs.
//! - [`seccomp`]: refuses system calls and arguments no part of the helper
//!   needs.
//! - [`policy`]: what each kind of process may do once restricted (limits,
//!   readable files, TCP ports, sockets, environment), and applying it.
//! - [`stdio`]: moves the protocol and log channels off descriptors 0, 1
//!   and 2.
//! - [`address`]: which IP addresses a process connecting for a plugin may
//!   reach (only globally routable ones).
//! - [`login_window`]: how the sign-in window of website plugins is
//!   started (bubblewrap's arguments, its environment).
//!
//! Landlock and seccomp restrictions apply to the calling thread and the
//! threads it starts afterwards, so a process applies them before it starts
//! any thread. Both degrade gracefully: on a kernel without them the
//! process runs unrestricted and the returned status says so.
//!
//! See `docs/threat-model.md` for what each measure protects against.

#![cfg(target_os = "linux")]

pub mod address;
pub mod landlock;
pub mod login_window;
pub mod policy;
pub mod seccomp;
pub mod stdio;

use std::fmt;
use std::io;

/// Environment variable that makes the sandbox tests fail instead of
/// skipping where the kernel can't enforce Landlock or seccomp (set in CI).
pub const REQUIRE_SANDBOX_ENV_VAR: &str = "KONTOFUX_TEST_REQUIRE_SANDBOX";

/// Whether tests must fail rather than skip when Landlock or seccomp is
/// unavailable ([`REQUIRE_SANDBOX_ENV_VAR`] is `1`). For test suites only.
pub fn tests_require_sandbox() -> bool {
    std::env::var_os(REQUIRE_SANDBOX_ENV_VAR).is_some_and(|value| value == "1")
}

/// Environment variable that makes the tests of the sign-in window and its
/// accessibility proxy fail instead of skipping where what they need is
/// missing: a display, bubblewrap, xdg-dbus-proxy, unprivileged user
/// namespaces. Not set in CI, whose containers allow no user namespaces.
pub const REQUIRE_LOGIN_WINDOW_ENV_VAR: &str = "KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW";

/// Whether tests must fail rather than skip where the sign-in window or
/// its proxy can't run ([`REQUIRE_LOGIN_WINDOW_ENV_VAR`] is `1`). For test
/// suites only.
pub fn tests_require_login_window() -> bool {
    std::env::var_os(REQUIRE_LOGIN_WINDOW_ENV_VAR).is_some_and(|value| value == "1")
}

/// Whether bubblewrap works here, with every namespace and a `/proc` of its
/// own as the sign-in window and its proxy need it; where not, says that
/// the test is skipped, or panics if it must run
/// ([`tests_require_login_window`]). For test suites only.
pub fn tests_can_use_bubblewrap() -> bool {
    let mut command = std::process::Command::new(login_window::BUBBLEWRAP);
    command.args(["--unshare-all", "--ro-bind", "/usr", "/usr", "--proc", "/proc", "--dev", "/dev"]);
    for (name, entry) in login_window::root_entries() {
        if let login_window::RootEntry::Link(target) = entry {
            command.arg("--symlink").arg(target).arg(format!("/{name}"));
        }
    }
    let output = command.arg("/usr/bin/true").output();
    if output.as_ref().is_ok_and(|output| output.status.success()) {
        return true;
    }
    let why = output.map_or_else(|e| e.to_string(), |output| String::from_utf8_lossy(&output.stderr).into_owned());
    assert!(!tests_require_login_window(), "bubblewrap is required, but can't run here: {why}");
    eprintln!("skipped: bubblewrap can't run here ({})", why.trim());
    false
}

/// Upper bounds for [`harden_process`]. Each limit only ever lowers the
/// current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Open file descriptors (`RLIMIT_NOFILE`).
    pub max_open_files: u64,
    /// Largest file the process may write, in bytes (`RLIMIT_FSIZE`).
    pub max_file_size: u64,
    /// Heap and private mappings, in bytes (`RLIMIT_DATA`).
    pub max_data_size: u64,
}

/// A hardening step that failed, with the system error.
#[derive(Debug)]
pub struct HardeningError {
    /// What was attempted, e.g. `"set PR_SET_NO_NEW_PRIVS"`.
    pub step: &'static str,
    pub error: io::Error,
}

impl fmt::Display for HardeningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "can't {}: {}", self.step, self.error)
    }
}

impl std::error::Error for HardeningError {}

fn check(step: &'static str, result: libc::c_int) -> Result<(), HardeningError> {
    if result < 0 {
        Err(HardeningError { step, error: io::Error::last_os_error() })
    } else {
        Ok(())
    }
}

/// Sets `PR_SET_NO_NEW_PRIVS` for the calling thread (and what it starts
/// later): exec can't grant privileges (setuid, file capabilities). Needed
/// before an unprivileged process may install seccomp or Landlock rules.
pub fn set_no_new_privs() -> Result<(), HardeningError> {
    // SAFETY: prctl with integer arguments only.
    check("set PR_SET_NO_NEW_PRIVS", unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })
}

/// Sets the core file size limit to 0 (soft and hard), so a crash leaves no
/// memory image with decrypted data on disk. systemd-coredump honours it as
/// well.
pub fn disable_core_dumps() -> Result<(), HardeningError> {
    lower_limit(libc::RLIMIT_CORE, 0, "limit the core file size")
}

/// Hardens the whole process: a new session (`setsid`: no controlling
/// terminal, so no `/dev/tty` to inject input into, and a process group of
/// its own), [`set_no_new_privs`], not dumpable (the kernel then neither
/// writes core dumps nor lets other processes of the same user attach with
/// `ptrace` or read `/proc/<pid>/mem`), [`disable_core_dumps`] and
/// `limits`. Fails if the process already leads a process group (a child
/// started normally never does).
///
/// Not for the GTK app: a non-dumpable process's `/proc/<pid>` entries
/// belong to root, which breaks the desktop portals' identification of
/// the app (they read `/proc/<pid>/root`).
pub fn harden_process(limits: ResourceLimits) -> Result<(), HardeningError> {
    // SAFETY: setsid takes no arguments and only changes this process.
    check("start a new session", unsafe { libc::setsid() })?;
    set_no_new_privs()?;
    // SAFETY: prctl with integer arguments only.
    check("clear PR_SET_DUMPABLE", unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) })?;
    disable_core_dumps()?;
    lower_limit(libc::RLIMIT_NOFILE, limits.max_open_files, "limit the open files")?;
    lower_limit(libc::RLIMIT_FSIZE, limits.max_file_size, "limit the file size")?;
    lower_limit(libc::RLIMIT_DATA, limits.max_data_size, "limit the data size")
}

/// Whether the process is dumpable (`PR_GET_DUMPABLE`).
pub fn is_dumpable() -> bool {
    // SAFETY: prctl with integer arguments only.
    unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) == 1 }
}

/// Lowers a resource limit (soft and hard) to at most `max`.
fn lower_limit(resource: libc::__rlimit_resource_t, max: u64, step: &'static str) -> Result<(), HardeningError> {
    let mut current = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `current` is a valid rlimit to be filled in.
    check(step, unsafe { libc::getrlimit(resource, &mut current) })?;
    let lowered = libc::rlimit { rlim_cur: current.rlim_cur.min(max), rlim_max: current.rlim_max.min(max) };
    if (lowered.rlim_cur, lowered.rlim_max) == (current.rlim_cur, current.rlim_max) {
        return Ok(());
    }
    // SAFETY: a valid rlimit; lowering needs no privileges.
    check(step, unsafe { libc::setrlimit(resource, &lowered) })
}

/// The current limit (soft, hard) of `resource`.
pub fn resource_limit(resource: libc::__rlimit_resource_t) -> io::Result<(u64, u64)> {
    let mut current = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `current` is a valid rlimit to be filled in.
    if unsafe { libc::getrlimit(resource, &mut current) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((current.rlim_cur, current.rlim_max))
}

/// Closes every descriptor from 3 up except those in `keep`, so nothing
/// the starting process leaked (by accident or not) stays reachable. Call
/// it before starting threads or libraries that open descriptors.
pub fn close_inherited_fds(keep: &[libc::c_int]) -> Result<(), HardeningError> {
    let mut keep: Vec<libc::c_int> = keep.iter().copied().filter(|&fd| fd >= 3).collect();
    keep.sort_unstable();
    keep.dedup();
    // Close the ranges between the descriptors to keep.
    let mut first: libc::c_uint = 3;
    for fd in keep.iter().map(|&fd| fd as libc::c_uint).chain([libc::c_uint::MAX]) {
        if fd > first {
            close_range(first, fd - 1)?;
        }
        first = fd.saturating_add(1);
    }
    Ok(())
}

fn close_range(first: libc::c_uint, last: libc::c_uint) -> Result<(), HardeningError> {
    // SAFETY: close_range only closes descriptors; none of the closed ones
    // is owned by Rust code at this point (see `close_inherited_fds`).
    let result = unsafe { libc::syscall(libc::SYS_close_range, first, last, 0 as libc::c_uint) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOSYS) {
        return Err(HardeningError { step: "close inherited file descriptors", error });
    }
    // Kernels before 5.9: close what /proc lists.
    let open: Vec<libc::c_uint> = std::fs::read_dir("/proc/self/fd")
        .map_err(|error| HardeningError { step: "list open file descriptors", error })?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| (first..=last).contains(fd))
        .collect();
    for fd in open {
        // SAFETY: as above; EBADF (the directory's own descriptor, closed
        // by now) is harmless.
        unsafe { libc::close(fd as libc::c_int) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;
    use crate::policy::BANK_HELPER;

    /// Runs `f` in a forked child, returning whether it returned true: for
    /// process-wide changes the test process must not get.
    pub(crate) fn in_child(f: impl FnOnce() -> bool) -> bool {
        // SAFETY: the child only runs `f`, which makes system calls and
        // allocates (glibc's malloc is safe to use after fork), never
        // prints (other threads' stdout lock may be held), and leaves with
        // _exit, also after a panic.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(false);
            // SAFETY: ends the child without running the parent's atexit
            // handlers or destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for our own child.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }

    #[test]
    fn hardening_makes_the_process_undumpable_and_limited() {
        assert!(in_child(|| {
            harden_process(BANK_HELPER.limits).is_ok()
                && !is_dumpable()
                // SAFETY: getsid/getpid only query this process.
                && unsafe { libc::getsid(0) == libc::getpid() }
                && resource_limit(libc::RLIMIT_CORE).unwrap() == (0, 0)
                && resource_limit(libc::RLIMIT_NOFILE).unwrap().1 <= BANK_HELPER.limits.max_open_files
                && resource_limit(libc::RLIMIT_FSIZE).unwrap().1 <= BANK_HELPER.limits.max_file_size
                && resource_limit(libc::RLIMIT_DATA).unwrap().1 <= BANK_HELPER.limits.max_data_size
                // Limits only go down: lowering again changes nothing.
                && lower_limit(libc::RLIMIT_NOFILE, u64::MAX, "limit the open files").is_ok()
                && resource_limit(libc::RLIMIT_NOFILE).unwrap().1 <= BANK_HELPER.limits.max_open_files
        }));
    }

    #[test]
    fn core_dumps_can_be_disabled_alone() {
        assert!(in_child(|| disable_core_dumps().is_ok()
            && resource_limit(libc::RLIMIT_CORE).unwrap() == (0, 0)
            && is_dumpable()));
    }

    #[test]
    fn inherited_descriptors_are_closed_except_the_kept_ones() {
        assert!(in_child(|| {
            let keep = std::fs::File::open("/dev/null").unwrap();
            let leaked = std::fs::File::open("/dev/null").unwrap();
            let (keep_fd, leaked_fd) = (keep.as_raw_fd(), leaked.as_raw_fd());
            std::mem::forget(leaked);
            // SAFETY: F_GETFD only queries the descriptor table.
            let is_open = |fd| unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0;
            close_inherited_fds(&[keep_fd]).is_ok() && is_open(keep_fd) && !is_open(leaked_fd) && is_open(2)
        }));
    }
}
