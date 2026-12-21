/* login_window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How the sign-in window of website plugins (`kontofux-login-window`) is
//! started: natively inside bubblewrap, in the Flatpak directly (there is
//! no bubblewrap inside it; WebKit uses the Flatpak's own sub-sandbox).
//! Pure: the caller gathers the facts ([`Display::from_environment`],
//! [`RootEntry`], the GPU's device nodes) and starts the program with
//! exactly the arguments and environment given here.
//!
//! Natively the window sees (docs/threat-model.md, "The sign-in window"):
//!
//! - `/usr` (and the root's links into it) read-only, the parts of `/etc`
//!   that GTK, fontconfig, Mesa, glibc's resolver and GnuTLS's trust store
//!   need, and the GPU-related parts of `/sys` read-only;
//! - `/proc` of its own PID namespace, a minimal `/dev` and the GPU's
//!   device nodes;
//! - its own executable, the display's socket (only the one in use) and
//!   the X authority file; while the screen reader is on, the
//!   accessibility bus's socket ([`Sandbox::accessibility`]);
//! - a fresh temporary file system as `/tmp`, where its private home,
//!   cache and runtime directory live: it is gone when the window ends,
//!   however it ends;
//!
//! and nothing else: no home directory, no Kontofux data, no session bus,
//! no `/run`. New user, PID, IPC, UTS and cgroup namespaces, the network
//! shared (its own Landlock domain then lets it reach only its proxy). It
//! dies with the app. WebKit's own bubblewrap for its web processes runs
//! nested inside.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The bubblewrap program the window is started with natively.
pub const BUBBLEWRAP: &str = "/usr/bin/bwrap";

/// Variables passed on from the app's environment as they are: the log
/// filter, locale and time zone.
pub const PASSED: &[&str] = &["KONTOFUX_LOG", "LANG", "LANGUAGE", "TZ"];
/// Prefixes of variables passed on as they are.
pub const PASSED_PREFIXES: &[&str] = &["LC_"];

/// Where the window's private directories are inside bubblewrap.
pub const PRIVATE_DIR: &str = "/tmp/kontofux-sign-in";

/// Entries of `/etc` the window may read (if they exist): the dynamic
/// linker, fonts, GTK and graphics configuration, name resolution, time
/// zone, users (GLib looks the user up) and the TLS trust store.
pub const ETC: &[&str] = &[
    "alternatives",
    "drirc",
    "egl",
    "fonts",
    "gai.conf",
    "glvnd",
    "gnutls",
    "group",
    "gtk-4.0",
    "host.conf",
    "hosts",
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "localtime",
    "nsswitch.conf",
    "OpenCL",
    "passwd",
    "resolv.conf",
    "timezone",
    "vulkan",
    "xdg",
];

/// Entries of `/etc` that hold the system's trusted certificates: left out
/// when the window trusts only a test server's certificate authority.
pub const ETC_TRUST: &[&str] = &["ca-certificates", "pki", "ssl"];

/// Where the window writes a test server's certificate authority (PEM),
/// on a file system of its own: GnuTLS's system trust store on Debian and
/// its derivatives.
pub const TEST_TRUST_FILE: &str = "/etc/ssl/certs/ca-certificates.crt";

/// The parts of `/sys` the window may read: the device trees the GPU's
/// drivers look into, which WebKit's own bubblewrap also binds for its web
/// processes (it fails if one is missing).
pub const SYS: &[&str] = &["/sys/block", "/sys/bus", "/sys/class", "/sys/dev", "/sys/devices"];

/// Other system directories the window may read: fontconfig's cache (else
/// every sign-in would build it again).
pub const OTHER: &[&str] = &["/var/cache/fontconfig"];

/// Directories of the root that are links into `/usr` on a merged-`/usr`
/// system, or directories of their own on others.
pub const ROOT_DIRS: &[&str] = &["bin", "lib", "lib32", "lib64", "libx32", "sbin"];

/// What one of [`ROOT_DIRS`] is on this system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootEntry {
    /// A symbolic link to this target (e.g. `usr/lib`).
    Link(PathBuf),
    /// A directory of its own.
    Directory,
    Missing,
}

/// The display the window shows on: only the one the app uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Display {
    /// A Wayland compositor's socket.
    Wayland { socket: PathBuf },
    /// A local X server: its display number and socket, and the
    /// authority file, if one is named.
    X11 { number: u32, socket: PathBuf, authority: Option<PathBuf> },
}

impl Display {
    /// The display of the app's environment `var`: Wayland if
    /// `WAYLAND_DISPLAY` names a socket (relative to `XDG_RUNTIME_DIR`, or
    /// absolute), else a local X display (`DISPLAY=:N` or `:N.S`). `None`
    /// for none, or a remote X display.
    pub fn from_environment(var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        if let Some(name) = var("WAYLAND_DISPLAY").filter(|name| !name.is_empty()) {
            let name = PathBuf::from(name);
            let socket = if name.is_absolute() {
                Some(name)
            } else {
                var("XDG_RUNTIME_DIR")
                    .map(PathBuf::from)
                    .filter(|dir| dir.is_absolute())
                    .filter(|_| name.components().count() == 1)
                    .map(|dir| dir.join(name))
            };
            if let Some(socket) = socket {
                return Some(Display::Wayland { socket });
            }
        }
        let display = var("DISPLAY")?;
        let number = display.to_str()?.strip_prefix(':')?;
        let number = number.split_once('.').map_or(number, |(number, _screen)| number);
        let number: u32 = number.parse().ok()?;
        let authority = var("XAUTHORITY").map(PathBuf::from).filter(|path| path.is_absolute());
        Some(Display::X11 { number, socket: PathBuf::from(format!("/tmp/.X11-unix/X{number}")), authority })
    }
}

/// Where the window's TLS trust comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The system's trusted certificates (the real sites, and dev mode's
    /// demo page, whose certificate the window pins itself).
    System,
    /// Only a test server's certificate authority, which the window writes
    /// to [`TEST_TRUST_FILE`] on a file system of its own: none of the
    /// system's certificates are there.
    TestServer,
}

/// What the window is started with natively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox<'a> {
    /// The window's executable (absolute).
    pub window: &'a Path,
    pub display: &'a Display,
    /// The app's environment, from which only the allowed variables pass.
    pub environment: &'a [(OsString, OsString)],
    /// What each of [`ROOT_DIRS`] is on this system, by name.
    pub root: &'a [(&'a str, RootEntry)],
    /// The GPU's device nodes (`/dev/dri`, `/dev/nvidia*`) that exist.
    pub gpu: &'a [PathBuf],
    pub trust: Trust,
    /// The accessibility bus's socket, for screen readers: bound into the
    /// window (only this socket, never the session bus) and named in
    /// `AT_SPI_BUS_ADDRESS`. Given only while the screen reader is on
    /// (`kontofux_app::sign_in_window::accessibility_bus`): through it a
    /// compromised window could read and operate every accessible
    /// application (docs/threat-model.md, "The sign-in window").
    pub accessibility: Option<&'a Path>,
}

/// A program, its arguments and its whole environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
}

/// The variables of `environment` that pass ([`PASSED`],
/// [`PASSED_PREFIXES`]).
pub fn passed_environment(environment: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    environment
        .iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                PASSED.contains(&name) || PASSED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
            })
        })
        .cloned()
        .collect()
}

/// The window's environment with its private directories below `private`
/// and the display as the window sees it (`runtime` is its runtime
/// directory, where a Wayland socket is bound as `wayland-0`).
fn window_environment(
    passed: Vec<(OsString, OsString)>,
    private: &Path,
    display: &[(&str, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut environment = passed;
    let dir = |name: &str| private.join(name).into_os_string();
    environment.extend([
        ("HOME".into(), dir("home")),
        ("XDG_CONFIG_HOME".into(), dir("config")),
        ("XDG_DATA_HOME".into(), dir("data")),
        ("XDG_CACHE_HOME".into(), dir("cache")),
        ("XDG_STATE_HOME".into(), dir("state")),
        ("TMPDIR".into(), dir("tmp")),
        ("PATH".into(), "/usr/bin:/bin".into()),
        // No dconf (it needs the session bus): settings stay in memory.
        ("GSETTINGS_BACKEND".into(), "memory".into()),
    ]);
    environment.extend(display.iter().map(|(name, value)| (OsString::from(name), value.clone())));
    environment
}

/// The private directories made below the private directory.
const PRIVATE_SUBDIRS: &[&str] = &["home", "config", "data", "cache", "state", "tmp", "runtime"];

fn push(args: &mut Vec<OsString>, parts: &[&OsStr]) {
    args.extend(parts.iter().map(|part| part.to_os_string()));
}

/// The native command: bubblewrap around the window (see the module
/// documentation).
pub fn bubblewrap(sandbox: &Sandbox<'_>) -> Command {
    let mut args: Vec<OsString> = Vec::new();
    let a = |text: &'static str| OsStr::new(text);
    push(
        &mut args,
        &[
            a("--die-with-parent"),
            a("--new-session"),
            a("--unshare-user"),
            a("--unshare-pid"),
            a("--unshare-ipc"),
            a("--unshare-uts"),
            a("--unshare-cgroup-try"),
            a("--ro-bind"),
            a("/usr"),
            a("/usr"),
        ],
    );
    for (name, entry) in sandbox.root {
        if !ROOT_DIRS.contains(name) {
            continue;
        }
        let at = PathBuf::from("/").join(name);
        match entry {
            RootEntry::Link(target) => push(&mut args, &[a("--symlink"), target.as_os_str(), at.as_os_str()]),
            RootEntry::Directory => push(&mut args, &[a("--ro-bind"), at.as_os_str(), at.as_os_str()]),
            RootEntry::Missing => {}
        }
    }
    push(&mut args, &[a("--dir"), a("/etc")]);
    let trusted: &[&str] = match sandbox.trust {
        Trust::System => ETC_TRUST,
        Trust::TestServer => &[],
    };
    let mut etc: Vec<&str> = ETC.iter().chain(trusted).copied().collect();
    etc.sort_unstable();
    for entry in etc {
        let path = PathBuf::from("/etc").join(entry);
        push(&mut args, &[a("--ro-bind-try"), path.as_os_str(), path.as_os_str()]);
    }
    if sandbox.trust == Trust::TestServer {
        push(&mut args, &[a("--dir"), a("/etc/ssl"), a("--tmpfs"), a("/etc/ssl/certs")]);
    }
    for path in SYS.iter().chain(OTHER) {
        push(&mut args, &[a("--ro-bind-try"), a(path), a(path)]);
    }
    push(&mut args, &[a("--proc"), a("/proc"), a("--dev"), a("/dev")]);
    for device in sandbox.gpu {
        push(&mut args, &[a("--dev-bind-try"), device.as_os_str(), device.as_os_str()]);
    }
    push(&mut args, &[a("--tmpfs"), a("/tmp")]);
    let private = Path::new(PRIVATE_DIR);
    push(&mut args, &[a("--perms"), a("0700"), a("--dir"), private.as_os_str()]);
    for name in PRIVATE_SUBDIRS {
        let dir = private.join(name);
        push(&mut args, &[a("--perms"), a("0700"), a("--dir"), dir.as_os_str()]);
    }
    let runtime = private.join("runtime");
    let mut display: Vec<(&str, OsString)> = vec![("XDG_RUNTIME_DIR", runtime.clone().into_os_string())];
    match sandbox.display {
        Display::Wayland { socket } => {
            let inside = runtime.join("wayland-0");
            push(&mut args, &[a("--ro-bind"), socket.as_os_str(), inside.as_os_str()]);
            display.extend([("WAYLAND_DISPLAY", "wayland-0".into()), ("GDK_BACKEND", "wayland".into())]);
        }
        Display::X11 { number, socket, authority } => {
            let inside = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
            push(&mut args, &[a("--dir"), a("/tmp/.X11-unix"), a("--ro-bind"), socket.as_os_str(), inside.as_os_str()]);
            display.extend([("DISPLAY", format!(":{number}").into()), ("GDK_BACKEND", "x11".into())]);
            if let Some(authority) = authority {
                let inside = private.join("Xauthority");
                push(&mut args, &[a("--ro-bind"), authority.as_os_str(), inside.as_os_str()]);
                display.push(("XAUTHORITY", inside.into_os_string()));
            }
        }
    }
    if let Some(bus) = sandbox.accessibility {
        let inside = runtime.join("at-spi-bus");
        push(&mut args, &[a("--ro-bind"), bus.as_os_str(), inside.as_os_str()]);
        display.push(("AT_SPI_BUS_ADDRESS", unix_path_address(&inside)));
    }
    let window = sandbox.window.as_os_str();
    push(&mut args, &[a("--ro-bind"), window, window, a("--chdir"), a("/"), a("--"), window]);
    let environment = window_environment(passed_environment(sandbox.environment), private, &display);
    Command { program: PathBuf::from(BUBBLEWRAP), args, environment }
}

/// The D-Bus address of the Unix socket at `path`, its bytes escaped as
/// D-Bus addresses require.
pub fn unix_path_address(path: &Path) -> OsString {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut address = String::from("unix:path=");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_/.*".contains(&byte) {
            address.push(char::from(byte));
        } else {
            let _ = write!(address, "%{byte:02x}");
        }
    }
    address.into()
}

/// The command in the Flatpak, where the window is started directly: its
/// private directories below `private` (a fresh directory the caller made,
/// mode 0700, and removes afterwards), the display as the app has it, the
/// session bus, through which WebKit reaches the Flatpak portal that
/// sandboxes its web processes, and the accessibility bus's socket only if
/// given (as [`Sandbox::accessibility`]; the window sees it at the same
/// path).
pub fn direct(
    window: &Path,
    display: &Display,
    environment: &[(OsString, OsString)],
    private: &Path,
    session_bus: Option<OsString>,
    accessibility: Option<&Path>,
) -> Command {
    let mut shown: Vec<(&str, OsString)> = Vec::new();
    let var = |name: &str| environment.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    if let Some(runtime) = var("XDG_RUNTIME_DIR") {
        shown.push(("XDG_RUNTIME_DIR", runtime));
    }
    match display {
        Display::Wayland { socket } => {
            shown.extend([("WAYLAND_DISPLAY", socket.clone().into_os_string()), ("GDK_BACKEND", "wayland".into())]);
        }
        Display::X11 { number, authority, .. } => {
            shown.extend([("DISPLAY", format!(":{number}").into()), ("GDK_BACKEND", "x11".into())]);
            if let Some(authority) = authority {
                shown.push(("XAUTHORITY", authority.clone().into_os_string()));
            }
        }
    }
    if let Some(bus) = session_bus {
        shown.push(("DBUS_SESSION_BUS_ADDRESS", bus));
    }
    if let Some(bus) = accessibility {
        shown.push(("AT_SPI_BUS_ADDRESS", unix_path_address(bus)));
    }
    let environment = window_environment(passed_environment(environment), private, &shown);
    Command { program: window.to_path_buf(), args: Vec::new(), environment }
}

/// Whether `path` is a Unix socket itself (not a link to one): what the
/// caller checks before giving it to the window as its accessibility bus,
/// so that nothing else is ever bound there.
pub fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// What each of [`ROOT_DIRS`] is on this system.
pub fn root_entries() -> Vec<(&'static str, RootEntry)> {
    ROOT_DIRS
        .iter()
        .map(|name| {
            let path = Path::new("/").join(name);
            let entry = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    std::fs::read_link(&path).map_or(RootEntry::Missing, RootEntry::Link)
                }
                Ok(meta) if meta.is_dir() => RootEntry::Directory,
                _ => RootEntry::Missing,
            };
            (*name, entry)
        })
        .collect()
}

/// The GPU's device nodes on this system: `/dev/dri` and NVIDIA's
/// `/dev/nvidia*`.
pub fn gpu_devices() -> Vec<PathBuf> {
    let mut devices: Vec<PathBuf> = std::fs::read_dir("/dev")
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with("nvidia")))
                .collect()
        })
        .unwrap_or_default();
    devices.sort();
    if Path::new("/dev/dri").is_dir() {
        devices.insert(0, PathBuf::from("/dev/dri"));
    }
    devices
}

/// The private directories the caller makes below `private` before
/// [`direct`] (natively, bubblewrap makes them).
pub fn private_subdirs(private: &Path) -> Vec<PathBuf> {
    PRIVATE_SUBDIRS.iter().map(|name| private.join(name)).collect()
}

#[cfg(test)]
mod tests;
