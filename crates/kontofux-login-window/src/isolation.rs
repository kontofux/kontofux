/* isolation.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How the window process (where WebKit runs) is isolated, beyond the
//! bubblewrap around it natively (docs/threat-model.md §6, "The sign-in
//! window"). It fails closed: without an enforced Landlock domain with
//! network rules (Linux 6.7 or later) the window doesn't run.
//!
//! - **Natively** it first moves into a user and network namespace of its
//!   own ([`enter_own_network`]): only its own loopback, so no address, no
//!   UDP and none of the host's abstract Unix sockets (the X server's, the
//!   session's) can be reached; then it drops every capability. Its
//!   checking proxy runs outside, in the launcher, reached over a Unix
//!   socket through the forwarder ([`crate::forward`]).
//! - **In the Flatpak** (no user namespaces allowed there) it shares the
//!   app's network; Landlock also restricts its files
//!   (`login_window_flatpak_landlock`): nothing of the home directory,
//!   where Kontofux's data is.
//! - Either way, the Landlock domain ([`restrict_window`]) allows TCP only
//!   to the forwarder's port, scopes signals and abstract Unix sockets
//!   (ABI 6), and keeps it from tracing or reading the memory of any
//!   process outside it (the app's included).

use std::io;
use std::path::{Path, PathBuf};

use kontofux_sandbox::landlock::{self, LandlockStatus, Unavailable};
use kontofux_sandbox::policy;

/// The oldest Landlock ABI the window runs with: network rules.
pub const MIN_ABI: u32 = 4;

/// Where the window runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Inside the bubblewrap the app started it in.
    Native,
    /// In the Flatpak's sandbox.
    Flatpak,
}

impl Mode {
    /// Where this process runs: a Flatpak sandbox has `/.flatpak-info`
    /// (natively bubblewrap's root has nothing of the host's root).
    pub fn here() -> Self {
        if Path::new("/.flatpak-info").exists() {
            Mode::Flatpak
        } else {
            Mode::Native
        }
    }
}

/// The kernel's Landlock ABI, if the window can run with it.
pub fn require_landlock() -> Result<u32, String> {
    let needs = "the sign-in window needs Linux 6.7 or later with Landlock (network rules)";
    match landlock::abi_version() {
        Ok(abi) if abi >= MIN_ABI => Ok(abi),
        Ok(abi) => Err(format!("{needs}; this kernel has Landlock ABI {abi}")),
        Err(reason) => Err(format!("{needs}: {reason}")),
    }
}

/// The window process's first step in `mode`, while it has one thread
/// only: natively its own network ([`enter_own_network`]); nothing in the
/// Flatpak, which allows no user namespaces.
pub fn enter(mode: Mode) -> Result<(), String> {
    match mode {
        Mode::Native => enter_own_network(),
        Mode::Flatpak => Ok(()),
    }
}

/// The process's own uid and gid map lines.
fn map_line(id: u32) -> String {
    format!("{id} {id} 1")
}

/// `struct ifreq` with its flags (the rest of the union unused).
#[repr(C)]
struct InterfaceFlags {
    name: [u8; libc::IFNAMSIZ],
    flags: libc::c_short,
    _rest: [u8; 22],
}

/// `struct __user_cap_header_struct`.
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: libc::c_int,
}

/// `struct __user_cap_data_struct`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

fn last_error(step: &str) -> String {
    format!("{step}: {}", io::Error::last_os_error())
}

/// Moves the calling process (single-threaded) into a user and network
/// namespace of its own, maps only its own uid and gid, brings the
/// loopback up and drops every capability.
pub fn enter_own_network() -> Result<(), String> {
    // SAFETY: plain system calls; the process has no other thread yet.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    // SAFETY: as above.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        return Err(last_error("can't make a network namespace of its own"));
    }
    for (file, content) in [("setgroups", "deny".to_owned()), ("uid_map", map_line(uid)), ("gid_map", map_line(gid))] {
        std::fs::write(Path::new("/proc/self").join(file), content)
            .map_err(|e| format!("can't map its ids ({file}): {e}"))?;
    }
    loopback_up()?;
    drop_capabilities()
}

fn loopback_up() -> Result<(), String> {
    // SAFETY: a plain socket for the interface ioctls, closed below.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(last_error("can't bring its loopback up"));
    }
    let mut request = InterfaceFlags { name: [0; libc::IFNAMSIZ], flags: 0, _rest: [0; 22] };
    request.name[..2].copy_from_slice(b"lo");
    // SAFETY: valid descriptor and request structure of the kernel's size.
    let result = unsafe {
        if libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut request) == 0 {
            request.flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            libc::ioctl(fd, libc::SIOCSIFFLAGS, &request)
        } else {
            -1
        }
    };
    let error = last_error("can't bring its loopback up");
    // SAFETY: our own descriptor.
    unsafe { libc::close(fd) };
    if result != 0 {
        return Err(error);
    }
    Ok(())
}

fn drop_capabilities() -> Result<(), String> {
    let header = CapHeader { version: CAPABILITY_VERSION_3, pid: 0 };
    let data = [CapData::default(); 2];
    // SAFETY: capset with a valid header and two (empty) data structures.
    if unsafe { libc::syscall(libc::SYS_capset, &header as *const CapHeader, data.as_ptr()) } != 0 {
        return Err(last_error("can't drop its capabilities"));
    }
    Ok(())
}

/// Restricts the calling thread (and what it starts) as the window is in
/// `mode`, connecting by TCP only to `forwarder_port`; `private` is its
/// private directory (Flatpak). Fails unless the domain is enforced with
/// its network rules.
pub fn restrict_window(mode: Mode, forwarder_port: u16, private: &Path) -> Result<String, String> {
    let policy = match mode {
        Mode::Native => policy::login_window_landlock(forwarder_port),
        Mode::Flatpak => policy::login_window_flatpak_landlock(
            forwarder_port,
            private,
            &kontofux_sandbox::login_window::gpu_devices(),
        ),
    };
    match landlock::restrict_self(&policy).map_err(|e| e.to_string())? {
        LandlockStatus::Enforced { abi, network: true, scoped } => {
            Ok(format!("Landlock ABI {abi}, TCP only to its forwarder, scoped: {scoped}"))
        }
        LandlockStatus::Enforced { abi, .. } => Err(format!("Landlock ABI {abi} can't restrict its network")),
        LandlockStatus::Unavailable(Unavailable::NothingToEnforce(abi)) => {
            Err(format!("the sign-in window needs Linux 6.7 or later (Landlock ABI {abi} has no network rules)"))
        }
        LandlockStatus::Unavailable(reason) => Err(format!("the sign-in window needs Landlock: {reason}")),
    }
}

/// The window's private directory: the parent of its `TMPDIR` (see
/// `kontofux_sandbox::login_window`).
pub fn private_dir() -> Option<PathBuf> {
    let tmp = PathBuf::from(std::env::var_os("TMPDIR")?);
    tmp.is_absolute().then(|| tmp.parent().map(Path::to_path_buf)).flatten()
}

/// Where the launcher's proxy listens: in the window's private temporary
/// directory.
pub fn proxy_socket() -> Option<PathBuf> {
    let tmp = PathBuf::from(std::env::var_os("TMPDIR")?);
    tmp.is_absolute().then(|| tmp.join("proxy"))
}
