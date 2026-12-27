/* isolation.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the window process can reach once it isolated itself, in each
//! mode, tried from inside by the window program's probe (debug builds
//! only, `--probe`): exactly the window's own isolation code, then what a
//! compromised web engine would try. Its parent here is this test, in the
//! place of the app: it must not be able to read the parent's memory
//! (`/proc/<pid>/mem`), reach a TCP port or UDP socket of this machine, an
//! abstract Unix socket, or a file in the home directory; given an
//! accessibility channel, it reaches only that socket more.
//!
//! No display is needed. Skipped where Landlock has no network rules
//! (unless `KONTOFUX_TEST_REQUIRE_SANDBOX=1`); what runs natively also where
//! unprivileged user namespaces, bubblewrap or xdg-dbus-proxy can't be used,
//! as in CI's containers (unless `KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW=1`).

// A release build's window program has no probe.
#![cfg(debug_assertions)]

use std::net::{TcpListener, UdpSocket};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use kontofux_sandbox::login_window::{
    accessibility_proxy, bubblewrap, find_accessibility_proxy, gpu_devices, root_entries, AccessibilityProxy, Display,
    Sandbox, Trust,
};

const WINDOW: &str = env!("CARGO_BIN_EXE_kontofux-login-window");

/// What the probe reached, by name.
#[derive(Debug)]
struct Reached(String);

impl Reached {
    fn get(&self, what: &str) -> &str {
        self.0
            .split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{what}=")))
            .unwrap_or_else(|| panic!("no {what} in {:?}", self.0))
    }

    fn refused(&self, what: &str) -> bool {
        self.get(what) == "refused"
    }
}

/// The things to reach, on this side.
struct Targets {
    tcp: TcpListener,
    udp: UdpSocket,
    _abstract_socket: UnixListener,
    abstract_name: String,
    file: PathBuf,
}

impl Targets {
    fn new(label: &str) -> Self {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let abstract_name = format!("kontofux-isolation-{label}-{}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
        let abstract_socket = UnixListener::bind_addr(&address).unwrap();
        // Below the home directory (the target directory), like the user's
        // data.
        let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("isolation-{label}-{}", std::process::id()));
        std::fs::write(&file, b"the user's data").unwrap();
        Targets { tcp, udp, _abstract_socket: abstract_socket, abstract_name, file }
    }

    fn args(&self, mode: &str) -> Vec<String> {
        vec![
            "--probe".into(),
            mode.into(),
            std::process::id().to_string(),
            self.tcp.local_addr().unwrap().port().to_string(),
            self.udp.local_addr().unwrap().port().to_string(),
            self.abstract_name.clone(),
            self.file.display().to_string(),
        ]
    }

    /// Whether the probe's datagram arrived here.
    fn udp_arrived(&self) -> bool {
        let mut buffer = [0u8; 16];
        self.udp.recv_from(&mut buffer).is_ok()
    }
}

impl Drop for Targets {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

fn run(command: &mut Command) -> Reached {
    let output = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "probe failed ({}): {stdout} {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Reached(stdout)
}

/// Whether Landlock with network rules is there; else skipped (or failed).
fn landlock_abi() -> Option<u32> {
    match kontofux_sandbox::landlock::abi_version() {
        Ok(abi) if abi >= 4 => Some(abi),
        other => {
            assert!(!kontofux_sandbox::tests_require_sandbox(), "Landlock with network rules is required: {other:?}");
            eprintln!("skipped: no Landlock with network rules here ({other:?})");
            None
        }
    }
}

/// Reading another process's memory is allowed between processes of the
/// user here (Yama's `ptrace_scope` 0): only then does a refusal show the
/// window's own isolation at work.
fn memory_is_readable_here() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").map_or(true, |scope| scope.trim() == "0")
}

/// The probe without isolation reaches everything: the test sees what it
/// tries.
#[test]
fn without_isolation_everything_is_reached() {
    let targets = Targets::new("none");
    let reached = run(Command::new(WINDOW).args(targets.args("none")));
    assert!(!reached.refused("tcp") && !reached.refused("abstract") && !reached.refused("file"), "{reached:?}");
    if memory_is_readable_here() {
        assert!(!reached.refused("memory"), "{reached:?}");
    }
    assert!(targets.udp_arrived());
}

/// As in the Flatpak (the app's direct child, its network shared): the
/// app's memory, other TCP ports, abstract sockets and the home directory
/// are out of reach. (UDP isn't restricted there: a documented residual.)
#[test]
fn as_in_the_flatpak_the_window_cant_read_the_app_s_memory_or_files() {
    let Some(abi) = landlock_abi() else { return };
    let targets = Targets::new("flatpak");
    let reached = run(Command::new(WINDOW).args(targets.args("flatpak")));
    assert!(reached.refused("memory"), "{reached:?}");
    assert!(reached.refused("tcp"), "{reached:?}");
    assert!(reached.refused("file"), "{reached:?}");
    if abi >= 6 {
        assert!(reached.refused("abstract"), "{reached:?}");
    }

    // Nor the runtime directory, where Kontofux keeps decrypted copies of
    // opened documents (`kontofux/documents`; here in a directory of this
    // test's own, never the app's) and the document portal its files.
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        assert!(!kontofux_sandbox::tests_require_login_window(), "XDG_RUNTIME_DIR is required");
        eprintln!("skipped in part: no runtime directory here (XDG_RUNTIME_DIR isn't set)");
        return;
    };
    let dir = runtime.join(format!("kontofux-isolation-{}", std::process::id()));
    let documents = dir.join("kontofux").join("documents");
    std::fs::create_dir_all(&documents).unwrap();
    let copy = documents.join("statement.pdf");
    std::fs::write(&copy, b"a decrypted statement").unwrap();
    let mut args = targets.args("flatpak");
    *args.last_mut().unwrap() = copy.display().to_string();
    let reached = run(Command::new(WINDOW).args(args));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(reached.refused("file"), "a document in the runtime directory: {reached:?}");
}

/// Whether a process may make a user and network namespace of its own here,
/// asked of util-linux's `unshare`, not of the window's own code; else
/// skipped (or failed).
fn own_network_works() -> bool {
    let status = Command::new("/usr/bin/unshare")
        .args(["--user", "--map-current-user", "--net", "/usr/bin/true"])
        .stderr(Stdio::null())
        .status();
    if status.as_ref().is_ok_and(|status| status.success()) {
        return true;
    }
    assert!(!kontofux_sandbox::tests_require_login_window(), "unprivileged user namespaces are required: {status:?}");
    eprintln!("skipped: no unprivileged user namespaces here ({status:?})");
    false
}

/// Natively the window has a network namespace of its own: no TCP, no UDP,
/// no abstract socket of this machine, and not the parent's memory.
#[test]
fn natively_the_window_reaches_no_network_and_not_the_app_s_memory() {
    let Some(_) = landlock_abi() else { return };
    if !own_network_works() {
        return;
    }
    let targets = Targets::new("native");
    let reached = run(Command::new(WINDOW).args(targets.args("native")));
    assert!(reached.refused("memory"), "{reached:?}");
    assert!(reached.refused("tcp"), "{reached:?}");
    assert!(reached.refused("abstract"), "{reached:?}");
    assert!(!targets.udp_arrived(), "a datagram left its namespace");
}

/// The probe inside bubblewrap as the app starts the window (with the
/// accessibility bus's socket `accessibility`), and what it was given to
/// reach; `None` where bubblewrap can't run here.
fn probe_in_bubblewrap(label: &str, accessibility: Option<&Path>) -> Option<(Reached, Targets)> {
    if !kontofux_sandbox::tests_can_use_bubblewrap() {
        return None;
    }
    let targets = Targets::new(label);
    let environment: Vec<_> = std::env::vars_os().collect();
    // No display is used: a stand-in for its socket.
    let socket =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("isolation-display-{label}-{}", std::process::id()));
    std::fs::write(&socket, b"").unwrap();
    let display = Display::Wayland { socket: socket.clone() };
    let (root, gpu) = (root_entries(), gpu_devices());
    let mut command = bubblewrap(&Sandbox {
        window: Path::new(WINDOW),
        display: &display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust: Trust::System,
        accessibility,
    });
    command.args.extend(targets.args("native").into_iter().map(Into::into));
    let reached = run(Command::new(&command.program).args(&command.args).env_clear().envs(command.environment));
    let _ = std::fs::remove_file(&socket);
    Some((reached, targets))
}

/// Inside bubblewrap, as the app starts it: also no file of the home
/// directory, and the app's process not even visible.
#[test]
fn inside_bubblewrap_the_window_reaches_nothing_of_the_app() {
    let Some(_) = landlock_abi() else { return };
    let Some((reached, targets)) = probe_in_bubblewrap("bwrap", None) else { return };
    for what in ["memory", "tcp", "abstract", "file"] {
        assert!(reached.refused(what), "{what}: {reached:?}");
    }
    assert_eq!(reached.get("accessibility"), "none", "{reached:?}");
    assert!(!targets.udp_arrived(), "a datagram left its namespace");
}

/// A Unix socket of this test standing in for the accessibility bus,
/// removed on drop.
struct BusStandIn {
    path: PathBuf,
    listener: UnixListener,
}

impl BusStandIn {
    fn new(label: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("a11y-{label}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        BusStandIn { path, listener }
    }
}

impl BusStandIn {
    /// Whether a connection arrived (waits a little).
    fn connected(&self) -> bool {
        self.listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if self.listener.accept().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

/// The window's accessibility proxy toward `bus`, as the app starts it;
/// `None` (or a failure, if required) where it can't run.
fn start_proxy(bus: &Path) -> Option<AccessibilityProxy> {
    if !kontofux_sandbox::tests_can_use_bubblewrap() {
        return None;
    }
    let Some(program) = find_accessibility_proxy(std::env::var_os("PATH").as_deref()) else {
        assert!(!kontofux_sandbox::tests_require_login_window(), "xdg-dbus-proxy is required");
        eprintln!("skipped: no xdg-dbus-proxy here");
        return None;
    };
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("a11y-proxy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let command = accessibility_proxy(&program, bus, &dir, &root_entries());
    let mut proxy = AccessibilityProxy::spawn(&command, dir).unwrap();
    proxy.wait_ready().expect("the accessibility proxy starts");
    Some(proxy)
}

impl Drop for BusStandIn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// While the screen reader is on, the window reaches the accessibility
/// channel it was given, and still nothing else: natively only the socket
/// of its accessibility proxy (which passes the connection on to the bus),
/// through its own network namespace and Landlock domain; in the Flatpak
/// the Flatpak's channel through its file-system Landlock (connecting
/// needs no Landlock right there).
#[test]
fn with_the_accessibility_bus_the_window_reaches_only_that_more() {
    let Some(abi) = landlock_abi() else { return };
    let bus = BusStandIn::new("native");
    if let Some(proxy) = start_proxy(&bus.path) {
        let socket = proxy.socket();
        if let Some((reached, targets)) = probe_in_bubblewrap("bwrap-a11y", Some(&socket)) {
            assert_eq!(reached.get("accessibility"), "reached", "{reached:?}");
            for what in ["memory", "tcp", "abstract", "file"] {
                assert!(reached.refused(what), "{what}: {reached:?}");
            }
            assert!(!targets.udp_arrived(), "a datagram left its namespace");
            assert!(bus.connected(), "the proxy passed the window's connection on to the bus");
        }
    }

    let bus = BusStandIn::new("flatpak");
    let targets = Targets::new("flatpak-a11y");
    let address = format!("unix:path={}", bus.path.display());
    let reached = run(Command::new(WINDOW).args(targets.args("flatpak")).env("AT_SPI_BUS_ADDRESS", address));
    assert_eq!(reached.get("accessibility"), "reached", "{reached:?}");
    for what in ["memory", "tcp", "file"] {
        assert!(reached.refused(what), "{what}: {reached:?}");
    }
    if abi >= 6 {
        assert!(reached.refused("abstract"), "{reached:?}");
    }
}
