/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::collections::HashMap;

use super::*;

fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs.iter().map(|(name, value)| (OsString::from(name), OsString::from(value))).collect()
}

fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
}

const APP_ENVIRONMENT: &[(&str, &str)] = &[
    ("HOME", "/home/erika"),
    ("KONTOFUX_LOG", "debug"),
    ("LANG", "de_DE.UTF-8"),
    ("LC_TIME", "de_DE.UTF-8"),
    ("LANGUAGE", "de"),
    ("TZ", "Europe/Berlin"),
    ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
    ("SSH_AUTH_SOCK", "/run/user/1000/keyring/ssh"),
    ("XDG_RUNTIME_DIR", "/run/user/1000"),
    ("DISPLAY", ":1"),
    ("XAUTHORITY", "/run/user/1000/gdm/Xauthority"),
    ("LD_PRELOAD", "/tmp/evil.so"),
    ("SSL_CERT_FILE", "/tmp/evil.pem"),
    ("GTK_MODULES", "evil"),
    ("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS", "1"),
    ("KONTOFUX_PLUGIN_TEST_SERVER", "127.0.0.1:4443"),
];

fn x11() -> Display {
    Display::X11 {
        number: 1,
        socket: "/tmp/.X11-unix/X1".into(),
        authority: Some("/run/user/1000/gdm/Xauthority".into()),
    }
}

fn root() -> Vec<(&'static str, RootEntry)> {
    vec![
        ("bin", RootEntry::Link("usr/bin".into())),
        ("lib", RootEntry::Link("usr/lib".into())),
        ("lib64", RootEntry::Link("usr/lib64".into())),
        ("lib32", RootEntry::Missing),
        ("sbin", RootEntry::Directory),
        ("home", RootEntry::Directory),
    ]
}

fn command(display: &Display, trust: Trust) -> Command {
    let environment = env(APP_ENVIRONMENT);
    let root = root();
    let gpu = [PathBuf::from("/dev/dri"), PathBuf::from("/dev/nvidia0")];
    bubblewrap(&Sandbox {
        window: Path::new("/opt/kontofux/libexec/kontofux-login-window"),
        display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust,
        accessibility: None,
    })
}

fn args(command: &Command) -> Vec<String> {
    command.args.iter().map(|arg| arg.to_str().unwrap().to_owned()).collect()
}

/// The pairs `--<option> <from> <to>` (or `--<option> <path>`) in order.
fn binds(args: &[String], option: &str) -> Vec<String> {
    args.windows(2).filter(|pair| pair[0] == option).map(|pair| pair[1].clone()).collect()
}

fn environment(command: &Command) -> HashMap<String, String> {
    command
        .environment
        .iter()
        .map(|(name, value)| (name.to_str().unwrap().to_owned(), value.to_str().unwrap().to_owned()))
        .collect()
}

#[test]
fn the_window_runs_in_new_namespaces_and_dies_with_the_app() {
    let command = command(&x11(), Trust::System);
    let args = args(&command);
    assert_eq!(command.program, PathBuf::from("/usr/bin/bwrap"));
    for option in [
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
    ] {
        assert!(args.iter().any(|arg| arg == option), "{option}");
    }
    // The network is shared: Landlock, not a namespace, confines it.
    assert!(!args.iter().any(|arg| arg == "--unshare-net" || arg == "--unshare-all"));
    let end = args.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(&args[end + 1..], ["/opt/kontofux/libexec/kontofux-login-window"]);
}

#[test]
fn the_window_sees_no_home_no_data_no_bus_and_no_run() {
    let command = command(&x11(), Trust::System);
    let args = args(&command);
    let sources: Vec<String> = ["--ro-bind", "--ro-bind-try", "--bind", "--bind-try", "--dev-bind", "--dev-bind-try"]
        .iter()
        .flat_map(|option| binds(&args, option))
        .collect();
    for source in &sources {
        let allowed = source == "/usr"
            || source.starts_with("/etc/")
            || source.starts_with("/sys/")
            || source == "/var/cache/fontconfig"
            || source.starts_with("/dev/")
            || source == "/sbin"
            || source == "/tmp/.X11-unix/X1"
            || source == "/run/user/1000/gdm/Xauthority"
            || source == "/opt/kontofux/libexec/kontofux-login-window";
        assert!(allowed, "binds {source}");
    }
    assert!(!args.iter().any(|arg| arg == "--bind" || arg == "--bind-try"), "nothing writable is bound");
    assert!(!sources
        .iter()
        .any(|source| source == "/etc" || source == "/sys" || source == "/home" || source == "/run"));
    // Only root directories it knows, as they are on this system.
    assert!(args.windows(3).any(|w| w == ["--symlink", "usr/lib", "/lib"]));
    assert!(args.windows(3).any(|w| w == ["--ro-bind", "/sbin", "/sbin"]));
    assert!(!args.iter().any(|arg| arg.contains("lib32") || arg == "/home"));
    // A fresh /tmp, its private directories closed to others.
    assert!(args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
    assert!(args.windows(4).any(|w| w == ["--perms", "0700", "--dir", PRIVATE_DIR]));
}

#[test]
fn only_the_allowed_variables_pass_and_the_private_directories_are_inside() {
    let environment = environment(&command(&x11(), Trust::System));
    let mut names: Vec<&str> = environment.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "DISPLAY",
            "GDK_BACKEND",
            "GSETTINGS_BACKEND",
            "HOME",
            "KONTOFUX_LOG",
            "LANG",
            "LANGUAGE",
            "LC_TIME",
            "PATH",
            "TMPDIR",
            "TZ",
            "XAUTHORITY",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "XDG_STATE_HOME",
        ]
    );
    for name in ["HOME", "TMPDIR", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "XAUTHORITY"] {
        assert!(environment[name].starts_with(PRIVATE_DIR), "{name}");
    }
    assert_eq!(environment["DISPLAY"], ":1");
    assert_eq!(environment["LANG"], "de_DE.UTF-8");
}

#[test]
fn wayland_binds_only_its_socket_into_the_private_runtime_directory() {
    let wayland = Display::Wayland { socket: "/run/user/1000/wayland-0".into() };
    let command = command(&wayland, Trust::System);
    let args = args(&command);
    let inside = format!("{PRIVATE_DIR}/runtime/wayland-0");
    assert!(args.windows(3).any(|w| w == ["--ro-bind", "/run/user/1000/wayland-0", inside.as_str()]));
    assert!(!args.iter().any(|arg| arg.contains("X11") || arg.contains("Xauthority")));
    let environment = environment(&command);
    assert_eq!(environment["WAYLAND_DISPLAY"], "wayland-0");
    assert_eq!(environment["GDK_BACKEND"], "wayland");
    assert!(!environment.contains_key("DISPLAY"));
}

#[test]
fn a_test_server_s_trust_replaces_the_system_s_certificates() {
    let system = args(&command(&x11(), Trust::System));
    let test = args(&command(&x11(), Trust::TestServer));
    assert!(system.windows(3).any(|w| w == ["--ro-bind-try", "/etc/ssl", "/etc/ssl"]));
    assert!(!system.iter().any(|arg| arg == "/etc/ssl/certs"), "the system's store is not replaced");
    let bound = binds(&test, "--ro-bind-try");
    for trust in ETC_TRUST {
        let path = format!("/etc/{trust}");
        assert!(!bound.contains(&path), "{path}");
    }
    assert!(test.windows(4).any(|w| w == ["--dir", "/etc/ssl", "--tmpfs", "/etc/ssl/certs"]));
    assert!(TEST_TRUST_FILE.starts_with("/etc/ssl/certs/"));
}

#[test]
fn the_display_comes_from_the_app_s_environment() {
    let x = Display::from_environment(lookup(&[("DISPLAY", ":0.1"), ("XAUTHORITY", "relative")]));
    assert_eq!(x, Some(Display::X11 { number: 0, socket: "/tmp/.X11-unix/X0".into(), authority: None }));
    assert_eq!(Display::from_environment(lookup(&[("DISPLAY", "remote:0")])), None);
    assert_eq!(Display::from_environment(lookup(&[("DISPLAY", ":x")])), None);
    assert_eq!(Display::from_environment(lookup(&[])), None);
    let wayland = Display::from_environment(lookup(&[
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("DISPLAY", ":0"),
    ]));
    assert_eq!(wayland, Some(Display::Wayland { socket: "/run/user/1000/wayland-1".into() }));
    let absolute = Display::from_environment(lookup(&[("WAYLAND_DISPLAY", "/run/w/socket")]));
    assert_eq!(absolute, Some(Display::Wayland { socket: "/run/w/socket".into() }));
    // A name with a path, or no runtime directory: X11 instead.
    let odd = lookup(&[("WAYLAND_DISPLAY", "../wayland-0"), ("XDG_RUNTIME_DIR", "/run/user/1000"), ("DISPLAY", ":2")]);
    assert!(matches!(Display::from_environment(odd), Some(Display::X11 { number: 2, .. })));
}

#[test]
fn in_the_flatpak_the_window_gets_the_session_bus_and_private_directories() {
    let environment = env(APP_ENVIRONMENT);
    let command = direct(
        Path::new("/app/libexec/kontofux-login-window"),
        &x11(),
        &environment,
        Path::new("/var/cache/sign-in-1"),
        Some("unix:path=/run/flatpak/bus".into()),
        None,
    );
    assert_eq!(command.program, PathBuf::from("/app/libexec/kontofux-login-window"));
    assert!(command.args.is_empty());
    let shown = self::environment(&command);
    assert_eq!(shown["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/run/flatpak/bus");
    assert_eq!(shown["HOME"], "/var/cache/sign-in-1/home");
    assert_eq!(shown["XDG_RUNTIME_DIR"], "/run/user/1000");
    for refused in ["SSH_AUTH_SOCK", "LD_PRELOAD", "SSL_CERT_FILE", "GTK_MODULES", "KONTOFUX_PLUGIN_TEST_SERVER"] {
        assert!(!shown.contains_key(refused), "{refused}");
    }
    assert!(!shown.keys().any(|name| name.starts_with("WEBKIT_")));
    assert_eq!(private_subdirs(Path::new("/p")).len(), 7);
}

fn with_accessibility(accessibility: Option<&Path>) -> Command {
    let environment = env(APP_ENVIRONMENT);
    let (root, gpu, display) = (root(), [PathBuf::from("/dev/dri")], x11());
    bubblewrap(&Sandbox {
        window: Path::new("/usr/libexec/kontofux-login-window"),
        display: &display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust: Trust::System,
        accessibility,
    })
}

/// Natively, the accessibility proxy adds exactly its socket, bound into the
/// private runtime directory, and its address; everything else (the
/// namespaces, the binds, the environment) stays as it is without it, and
/// neither has the session bus.
#[test]
fn the_accessibility_bus_adds_only_its_socket() {
    let without = with_accessibility(None);
    let with = with_accessibility(Some(Path::new("/run/user/1000/at-spi/bus_0")));
    let inside = format!("{PRIVATE_DIR}/runtime/at-spi-bus");

    let (without_args, with_args) = (args(&without), args(&with));
    let added = ["--ro-bind", "/run/user/1000/at-spi/bus_0", inside.as_str()];
    let at = with_args.windows(3).position(|w| w == added).expect("the socket is bound");
    let mut rest = with_args.clone();
    rest.drain(at..at + 3);
    assert_eq!(rest, without_args, "nothing else changes");
    assert_eq!(with.program, without.program);

    let (without_env, mut with_env) = (environment(&without), environment(&with));
    assert!(!without_env.contains_key("AT_SPI_BUS_ADDRESS"));
    assert_eq!(with_env.remove("AT_SPI_BUS_ADDRESS"), Some(format!("unix:path={inside}")));
    assert_eq!(with_env, without_env, "nothing else changes");
    for command in [&without, &with] {
        assert!(!environment(command).contains_key("DBUS_SESSION_BUS_ADDRESS"));
        assert!(!args(command).iter().any(|arg| arg.contains("/run/user/1000/bus")), "no session bus");
    }
}

/// In the Flatpak the window sees the socket at the same path: only its
/// address is added.
#[test]
fn in_the_flatpak_the_accessibility_bus_adds_only_its_address() {
    let environment = env(APP_ENVIRONMENT);
    let start = |accessibility| {
        direct(
            Path::new("/app/libexec/kontofux-login-window"),
            &x11(),
            &environment,
            Path::new("/var/cache/sign-in-1"),
            Some("unix:path=/run/flatpak/bus".into()),
            accessibility,
        )
    };
    let without = start(None);
    let with = start(Some(Path::new("/run/flatpak/at-spi-bus")));
    assert_eq!((&with.program, &with.args), (&without.program, &without.args));
    let (without_env, mut with_env) = (self::environment(&without), self::environment(&with));
    assert!(!without_env.contains_key("AT_SPI_BUS_ADDRESS"));
    assert_eq!(with_env.remove("AT_SPI_BUS_ADDRESS").as_deref(), Some("unix:path=/run/flatpak/at-spi-bus"));
    assert_eq!(with_env, without_env, "nothing else changes");
}

/// The socket's path is escaped as D-Bus addresses require.
#[test]
fn a_socket_s_address_is_escaped() {
    assert_eq!(unix_path_address(Path::new("/run/a-b_c.d/e*")), "unix:path=/run/a-b_c.d/e*");
    assert_eq!(unix_path_address(Path::new("/run/a b,c;d=ä%")), "unix:path=/run/a%20b%2cc%3bd%3d%c3%a4%25");
}

/// Only a socket itself counts, not a link to one, a file or nothing.
#[test]
fn only_a_socket_is_a_socket() {
    use std::os::unix::net::UnixListener;
    let dir = std::env::temp_dir().join(format!("kontofux-login-window-socket-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (socket, link, file) = (dir.join("bus"), dir.join("link"), dir.join("file"));
    let _listener = UnixListener::bind(&socket).unwrap();
    std::os::unix::fs::symlink(&socket, &link).unwrap();
    std::fs::write(&file, b"").unwrap();
    let found = [&socket, &link, &file, &dir, &dir.join("missing")].map(|path| is_socket(path));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(found, [true, false, false, false, false]);
}

/// A private temporary directory of this test, removed on drop.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("kontofux-a11y-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        ScratchDir(path)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The proxy runs sandboxed with only the bus, its directory and its
/// program, toward the bus's socket by path, with exactly Flatpak's
/// publish-only rules: no rule to call, hear, own or talk to anything else.
#[test]
fn the_accessibility_proxy_lets_the_window_only_publish() {
    let command = accessibility_proxy(
        Path::new("/usr/bin/xdg-dbus-proxy"),
        Path::new("/run/user/1000/at-spi/bus_0"),
        Path::new("/run/user/1000/kontofux-a11y-1"),
        &root(),
    );
    assert_eq!(command.program, PathBuf::from("/usr/bin/bwrap"));
    assert!(command.environment.is_empty(), "no environment");
    let args = args(&command);
    let end = args.iter().position(|arg| arg == "--").unwrap();
    let (sandbox, proxy) = (&args[..end], &args[end + 1..]);
    for option in ["--die-with-parent", "--new-session", "--unshare-all"] {
        assert!(sandbox.iter().any(|arg| arg == option), "{option}");
    }
    let sources: Vec<String> =
        ["--ro-bind", "--bind", "--dev-bind"].iter().flat_map(|option| binds(sandbox, option)).collect();
    assert_eq!(
        sources,
        ["/usr", "/sbin", "/run/user/1000/at-spi/bus_0", "/usr/bin/xdg-dbus-proxy", "/run/user/1000/kontofux-a11y-1"]
    );
    assert_eq!(binds(sandbox, "--bind"), ["/run/user/1000/kontofux-a11y-1"], "only its directory is writable");
    assert_eq!(
        proxy,
        [
            "/usr/bin/xdg-dbus-proxy",
            "--fd=1",
            "unix:path=/run/user/1000/at-spi/bus_0",
            "/run/user/1000/kontofux-a11y-1/at-spi-bus",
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
        ]
    );
}

/// The proxy is the first executable on `PATH` (absolute entries only),
/// else in /usr/libexec.
#[test]
fn the_accessibility_proxy_is_found_on_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::new("find");
    let (first, second, plain) = (scratch.0.join("first"), scratch.0.join("second"), scratch.0.join("plain"));
    for dir in [&first, &second, &plain] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join(ACCESSIBILITY_PROXY), b"").unwrap();
    }
    for dir in [&first, &second] {
        std::fs::set_permissions(dir.join(ACCESSIBILITY_PROXY), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path =
        std::env::join_paths(["relative", plain.to_str().unwrap(), second.to_str().unwrap(), first.to_str().unwrap()])
            .unwrap();
    assert_eq!(find_accessibility_proxy(Some(&path)), Some(second.join(ACCESSIBILITY_PROXY)));
    let elsewhere = find_accessibility_proxy(Some(plain.as_os_str()));
    assert!(elsewhere.is_none_or(|found| found == Path::new("/usr/libexec").join(ACCESSIBILITY_PROXY)));
}

/// A proxy that doesn't start, or ends without listening, gives none, and
/// its directory is gone.
#[test]
fn a_proxy_that_doesn_t_listen_gives_none() {
    for program in ["/nonexistent/xdg-dbus-proxy", "/usr/bin/true"] {
        let scratch = ScratchDir::new("fails");
        let dir = scratch.0.join("proxy");
        std::fs::create_dir(&dir).unwrap();
        let command = Command { program: program.into(), args: Vec::new(), environment: Vec::new() };
        let started = AccessibilityProxy::spawn(&command, dir.clone()).and_then(|mut proxy| proxy.wait_ready());
        assert!(started.is_err(), "{program}");
        assert!(!dir.exists(), "{program}: its directory is removed");
    }
}

/// A proxy that runs but never says it is ready is waited for only so long,
/// then stopped, and its directory is gone.
#[test]
fn a_proxy_that_never_gets_ready_is_given_up() {
    let scratch = ScratchDir::new("silent");
    let dir = scratch.0.join("proxy");
    std::fs::create_dir(&dir).unwrap();
    let command = Command { program: "/usr/bin/sleep".into(), args: vec!["60".into()], environment: Vec::new() };
    let mut proxy = AccessibilityProxy::spawn(&command, dir.clone()).unwrap();
    let pid = libc::pid_t::try_from(proxy.process.id()).unwrap();
    let started = std::time::Instant::now();
    let ready = proxy.wait_ready();
    let waited = started.elapsed();
    assert!(ready.is_err_and(|why| why.contains("didn't listen")));
    // Generous above: a busy machine may be slow, but not as slow as the
    // stand-in, which would end the wait by ending itself.
    assert!(waited >= ACCESSIBILITY_PROXY_READY / 2 && waited < ACCESSIBILITY_PROXY_READY * 10, "{waited:?}");
    assert!(proxy.is_running(), "it is stopped by dropping it, not by waiting");
    drop(proxy);
    assert!(!is_alive(pid));
    assert!(!dir.exists(), "its directory is removed");
}

/// The real proxy's program, if it can run here in bubblewrap; else `None`
/// (or a failure, if required).
fn real_proxy_program() -> Option<PathBuf> {
    if !crate::tests_can_use_bubblewrap() {
        return None;
    }
    let program = find_accessibility_proxy(std::env::var_os("PATH").as_deref());
    if program.is_none() {
        assert!(!crate::tests_require_login_window(), "xdg-dbus-proxy is required");
        eprintln!("skipped: no xdg-dbus-proxy here");
    }
    program
}

/// The real proxy toward a stand-in bus in `scratch`, spawned on this
/// thread; `None` (or a failure, if required) where it can't run here.
fn real_proxy(scratch: &ScratchDir) -> Option<(AccessibilityProxy, std::os::unix::net::UnixListener)> {
    let program = real_proxy_program()?;
    let bus_path = scratch.0.join("bus");
    let bus = std::os::unix::net::UnixListener::bind(&bus_path).unwrap();
    let dir = scratch.0.join("proxy");
    std::fs::create_dir(&dir).unwrap();
    let command = accessibility_proxy(&program, &bus_path, &dir, &root_entries());
    Some((AccessibilityProxy::spawn(&command, dir).unwrap(), bus))
}

/// With xdg-dbus-proxy and bubblewrap here: the proxy listens in its
/// directory (waited for on another thread, as the app does), passes a
/// connection on to the bus, and is gone with its directory once dropped.
#[test]
fn the_accessibility_proxy_listens_until_dropped() {
    use std::os::unix::net::UnixStream;
    let scratch = ScratchDir::new("listens");
    let Some((mut proxy, bus)) = real_proxy(&scratch) else { return };
    let dir = scratch.0.join("proxy");
    let (proxy_back, ready) = std::thread::spawn(move || {
        let ready = proxy.wait_ready();
        (proxy, ready)
    })
    .join()
    .unwrap();
    let mut proxy = proxy_back;
    ready.expect("the proxy starts");
    // The waiting thread has ended: the proxy runs on (it is tied to the
    // thread that spawned it, this one).
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(proxy.is_running(), "the proxy ended with the thread that waited for it");
    let socket = proxy.socket();
    assert_eq!(socket, dir.join(ACCESSIBILITY_PROXY_SOCKET));
    let client = UnixStream::connect(&socket).unwrap();
    bus.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while bus.accept().is_err() {
        assert!(std::time::Instant::now() < deadline, "the proxy didn't connect to the bus");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(client);
    drop(proxy);
    assert!(!dir.exists(), "its directory is removed");
    assert!(UnixStream::connect(&socket).is_err());
}

/// Whether the process `pid` runs (a zombie doesn't).
fn is_alive(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z')))
}

/// The stand-in for the app and the proxy it started, both killed on drop
/// if they still run (a failed assertion leaves nothing behind).
struct StandInApp {
    process: std::process::Child,
    proxy: Option<libc::pid_t>,
}

impl Drop for StandInApp {
    fn drop(&mut self) {
        if let Some(proxy) = self.proxy.filter(|pid| is_alive(*pid)) {
            // SAFETY: a plain signal to the process this test started,
            // which still runs.
            unsafe { libc::kill(proxy, libc::SIGKILL) };
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The proxy dies with the app (bubblewrap's `--die-with-parent`): here a
/// shell stands in for the app, starts the proxy's command and is killed.
#[test]
fn the_proxy_ends_with_the_app() {
    let Some(program) = real_proxy_program() else { return };
    let scratch = ScratchDir::new("app-dies");
    let bus = scratch.0.join("bus");
    let _bus = std::os::unix::net::UnixListener::bind(&bus).unwrap();
    let dir = scratch.0.join("proxy");
    std::fs::create_dir(&dir).unwrap();
    let command = accessibility_proxy(&program, &bus, &dir, &root_entries());
    // The "app": starts the proxy, says its pid, then waits. The proxy
    // would end once its standard output hangs up; here that is /dev/null,
    // which never does, so only the app's death can end it.
    let process = std::process::Command::new("/bin/sh")
        .args(["-c", "\"$@\" > /dev/null & echo $!; exec sleep 30", "sh"])
        .arg(&command.program)
        .args(&command.args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut app = StandInApp { process, proxy: None };
    let mut line = String::new();
    let mut said = std::io::BufReader::new(app.process.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut said, &mut line).unwrap();
    let proxy = line.trim().parse().unwrap();
    app.proxy = Some(proxy);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(is_alive(proxy), "the proxy runs while the app does");
    app.process.kill().unwrap();
    app.process.wait().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while is_alive(proxy) {
        assert!(std::time::Instant::now() < deadline, "the proxy outlived the app");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Only a socket that isn't the session bus's under any name may be the
/// accessibility bus: not through a hard link to it, nor through a
/// directory linked to its directory.
#[test]
fn the_session_bus_isn_t_usable_under_another_name() {
    use std::os::unix::net::UnixListener;
    let scratch = ScratchDir::new("session");
    let runtime = scratch.0.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let session = runtime.join("bus");
    let _session = UnixListener::bind(&session).unwrap();
    let a11y = runtime.join("at-spi-bus");
    let _a11y = UnixListener::bind(&a11y).unwrap();
    let hard = scratch.0.join("hard-link");
    std::fs::hard_link(&session, &hard).unwrap();
    let alias = scratch.0.join("alias");
    std::os::unix::fs::symlink(&runtime, &alias).unwrap();
    let sessions = [session.clone()];

    assert!(usable_accessibility_bus(&a11y, &sessions));
    assert!(usable_accessibility_bus(&alias.join("at-spi-bus"), &sessions), "a linked directory is fine");
    for refused in [&session, &hard, &alias.join("bus"), &scratch.0.join("missing")] {
        assert!(!usable_accessibility_bus(refused, &sessions), "{}", refused.display());
    }
    assert!(is_same_file(&hard, &session) && is_same_file(&alias.join("bus"), &session));
    assert!(!is_same_file(&a11y, &session) && !is_same_file(&scratch.0.join("missing"), &session));
}
