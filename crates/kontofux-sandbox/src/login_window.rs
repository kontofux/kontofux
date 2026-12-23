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
//!   the X authority file; while the screen reader is on, the socket of
//!   the accessibility proxy ([`Sandbox::accessibility`]);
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
    /// The socket of the accessibility proxy ([`AccessibilityProxy`]), for
    /// screen readers: bound into the window (only this socket, never the
    /// session bus or the desktop's accessibility bus itself) and named in
    /// `AT_SPI_BUS_ADDRESS`. Given only while the screen reader is on
    /// (`kontofux_app::sign_in_window::accessibility_channel`).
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

/// The root's directories of [`ROOT_DIRS`] as they are on this system:
/// links into `/usr`, or bound read-only.
fn push_root(args: &mut Vec<OsString>, root: &[(&str, RootEntry)]) {
    for (name, entry) in root {
        if !ROOT_DIRS.contains(name) {
            continue;
        }
        let at = PathBuf::from("/").join(name);
        match entry {
            RootEntry::Link(target) => push(args, &[OsStr::new("--symlink"), target.as_os_str(), at.as_os_str()]),
            RootEntry::Directory => push(args, &[OsStr::new("--ro-bind"), at.as_os_str(), at.as_os_str()]),
            RootEntry::Missing => {}
        }
    }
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
    push_root(&mut args, sandbox.root);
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
/// sandboxes its web processes, and the accessibility channel's socket only if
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
/// caller checks before using it for the window's accessibility channel,
/// so that nothing else is ever bound there.
pub fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// The accessibility proxy's program, `xdg-dbus-proxy` (Flatpak's and
/// WebKit's; Kontofux doesn't ship it).
pub const ACCESSIBILITY_PROXY: &str = "xdg-dbus-proxy";

/// What the accessibility proxy lets the window do on the desktop's
/// accessibility bus: Flatpak's rules for its applications (Flatpak's
/// `flatpak-run-dbus.c`; WebKit's for its web processes are the same).
/// Filtered, unique names visible; the window may register its own
/// accessible contents with the registry (`Embed`, `Unembed`), ask which
/// events and keys are listened for and tell the registry about its own
/// key events, and hear the registry's listener changes. It can't call or
/// hear any other application, the screen reader included; screen readers
/// still call it (a filtering proxy lets calls to its client through).
pub const ACCESSIBILITY_PROXY_RULES: &[&str] = &[
    "--filter",
    "--sloppy-names",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Socket.Embed@/org/a11y/atspi/accessible/root",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Socket.Unembed@/org/a11y/atspi/accessible/root",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Registry.GetRegisteredEvents@/org/a11y/atspi/registry",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.GetKeystrokeListeners@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.GetDeviceEventListeners@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.NotifyListenersSync@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.NotifyListenersAsync@/org/a11y/atspi/registry/deviceeventcontroller",
    "--broadcast=org.a11y.atspi.Registry=org.a11y.atspi.Registry.EventListenerRegistered@/org/a11y/atspi/registry",
    "--broadcast=org.a11y.atspi.Registry=org.a11y.atspi.Registry.EventListenerDeregistered@/org/a11y/atspi/registry",
];

/// The name of the proxy's socket in its directory.
pub const ACCESSIBILITY_PROXY_SOCKET: &str = "at-spi-bus";

/// How long the proxy may take to listen.
pub const ACCESSIBILITY_PROXY_READY: std::time::Duration = std::time::Duration::from_secs(2);

/// Where the accessibility proxy's program is: the first executable
/// [`ACCESSIBILITY_PROXY`] in the absolute directories of `path` (the
/// app's `PATH`), else in `/usr/libexec`.
pub fn find_accessibility_proxy(path: Option<&OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dirs = path.map(|path| std::env::split_paths(path).collect::<Vec<_>>()).unwrap_or_default();
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .chain([PathBuf::from("/usr/libexec")])
        .map(|dir| dir.join(ACCESSIBILITY_PROXY))
        .find(|program| {
            std::fs::metadata(program).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The accessibility proxy's command: `program` (xdg-dbus-proxy) toward the
/// desktop's accessibility bus at `bus` with [`ACCESSIBILITY_PROXY_RULES`],
/// listening at [`ACCESSIBILITY_PROXY_SOCKET`] in `dir` (a fresh private
/// directory), telling it is ready and watching for its end on its
/// standard output (`--fd=1`). In a bubblewrap sandbox of its own, since it
/// reads what the window sends: new namespaces (the network's too: it
/// reaches the bus by path), `/usr` read-only, the bus's socket and `dir`
/// only; no environment. It dies with the app.
pub fn accessibility_proxy(program: &Path, bus: &Path, dir: &Path, root: &[(&str, RootEntry)]) -> Command {
    let mut args: Vec<OsString> = Vec::new();
    let a = |text: &'static str| OsStr::new(text);
    push(
        &mut args,
        &[a("--die-with-parent"), a("--new-session"), a("--unshare-all"), a("--ro-bind"), a("/usr"), a("/usr")],
    );
    push_root(&mut args, root);
    let socket = dir.join(ACCESSIBILITY_PROXY_SOCKET);
    push(
        &mut args,
        &[
            a("--proc"),
            a("/proc"),
            a("--dev"),
            a("/dev"),
            a("--ro-bind"),
            bus.as_os_str(),
            bus.as_os_str(),
            a("--bind"),
            dir.as_os_str(),
            dir.as_os_str(),
            a("--ro-bind"),
            program.as_os_str(),
            program.as_os_str(),
            a("--chdir"),
            a("/"),
            a("--"),
            program.as_os_str(),
            a("--fd=1"),
        ],
    );
    args.push(unix_path_address(bus));
    args.push(socket.into_os_string());
    args.extend(ACCESSIBILITY_PROXY_RULES.iter().map(OsString::from));
    Command { program: PathBuf::from(BUBBLEWRAP), args, environment: Vec::new() }
}

/// The running accessibility proxy of one sign-in window: stopped, and its
/// directory removed, when dropped.
#[derive(Debug)]
pub struct AccessibilityProxy {
    process: std::process::Child,
    /// The other end of its standard output: it says it is ready there,
    /// and closing it ends the proxy.
    watch: std::os::unix::net::UnixStream,
    dir: PathBuf,
}

impl AccessibilityProxy {
    /// Starts `command` ([`accessibility_proxy`], whose directory `dir` the
    /// caller made and the proxy removes again); [`Self::wait_ready`] then
    /// waits until it listens. Fast (it doesn't wait).
    ///
    /// **Call it from a thread that lives as long as the proxy is needed**
    /// (the app's main thread), never from a worker pool's. Bubblewrap's
    /// `--die-with-parent` keeps a crashed app from leaving the proxy
    /// behind (tested); it rests on the kernel's parent-death signal, which
    /// fires when the *thread* that started a process ends, and a pool's
    /// idle thread ends after a while, mid sign-in. Bubblewrap 0.12 ties
    /// only its sandboxed process to itself and survives the spawning
    /// thread; other versions may not, so the thread matters.
    pub fn spawn(command: &Command, dir: PathBuf) -> Result<Self, String> {
        let fail = |dir: &Path, why: String| {
            let _ = std::fs::remove_dir_all(dir);
            Err(why)
        };
        let (watch, theirs) = match std::os::unix::net::UnixStream::pair() {
            Ok(pair) => pair,
            Err(e) => return fail(&dir, format!("can't make its channel: {e}")),
        };
        let started = std::process::Command::new(&command.program)
            .args(&command.args)
            .env_clear()
            .envs(command.environment.iter().cloned())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(std::os::fd::OwnedFd::from(theirs)))
            .spawn();
        match started {
            Ok(process) => Ok(AccessibilityProxy { process, watch, dir }),
            Err(e) => fail(&dir, format!("can't start it: {e}")),
        }
    }

    /// Waits, at most [`ACCESSIBILITY_PROXY_READY`], until the proxy
    /// listens; why not, if it didn't (then dropping it stops it and
    /// removes its directory). Blocks: call it off the UI thread (any
    /// thread: only [`Self::spawn`] ties the proxy to its thread).
    pub fn wait_ready(&mut self) -> Result<(), String> {
        use std::io::Read;
        let mut ready = [0u8; 1];
        let socket = self.socket();
        let watch = &mut self.watch;
        watch
            .set_read_timeout(Some(ACCESSIBILITY_PROXY_READY))
            .and_then(|()| watch.read(&mut ready))
            .map_err(|e| e.to_string())
            .and_then(|read| if read == 1 { Ok(()) } else { Err("it ended".into()) })
            .and_then(|()| if is_socket(&socket) { Ok(()) } else { Err("it made no socket".into()) })
            .map_err(|why| format!("it didn't listen: {why}"))
    }

    /// The socket the window gets.
    pub fn socket(&self) -> PathBuf {
        self.dir.join(ACCESSIBILITY_PROXY_SOCKET)
    }

    /// Whether its process is still running.
    pub fn is_running(&mut self) -> bool {
        self.process.try_wait().is_ok_and(|status| status.is_none())
    }
}

impl Drop for AccessibilityProxy {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Whether `a` and `b` are the same file (device and inode, links and
/// other names of it followed); `false` if either can't be read.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Whether `bus` may be the accessibility bus the proxy reaches: a socket
/// itself ([`is_socket`]) and none of `session_buses` (the session bus's
/// sockets, `kontofux_app::sign_in_window::session_bus_sockets`) under
/// another name.
pub fn usable_accessibility_bus(bus: &Path, session_buses: &[PathBuf]) -> bool {
    is_socket(bus) && !session_buses.iter().any(|session| is_same_file(bus, session))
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
