/* sign_in_window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// How the sign-in window of website plugins (`kontofux-login-window`,
// installed to libexecdir) is started on this system, for the bank
// service, which starts it and writes it its request
// (`kontofux_app::sign_in_window`). This process never links WebKit: the
// window is a process of its own.
//
// Natively it runs inside bubblewrap, with exactly what
// `kontofux_sandbox::login_window::bubblewrap` gives it: no home
// directory, no Kontofux data, no session bus, the display's socket only.
// In the Flatpak there is no bubblewrap: it is started directly, with a
// private directory of its own (removed again afterwards) and the session
// bus, through which WebKit asks the Flatpak portal to sandbox its web
// processes; the Flatpak's own sandbox hides the home directory.
//
// Screen readers reach the window only through a filtered accessibility
// channel, never the desktop's accessibility bus itself
// (`kontofux_app::sign_in_window::accessibility_channel` decides from what
// `screen_reading` finds). In the Flatpak that is the Flatpak's own,
// filtered channel, always (the screen reader setting can't be read
// there: no dconf, and the settings portal doesn't share it). Natively,
// only while GNOME's screen reader is on: the app looks the bus's address
// up itself (`AT_SPI_BUS_ADDRESS`, else `org.a11y.Bus` on its own
// session-bus connection) and starts `xdg-dbus-proxy` toward it with the
// Flatpak's rules, in a sandbox of its own and for this window only; the
// window gets only the proxy's socket. Without xdg-dbus-proxy, or if it
// fails, the window has no accessibility channel.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_app::bank_service::{ScreenReadingFuture, SignInWindowFuture};
use kontofux_app::sign_in_window::{
    session_bus_sockets, AccessibilityChannel, Companion, ScreenReading, SignInCommand, SignInTrust,
};
use kontofux_sandbox::login_window::{
    accessibility_proxy, bubblewrap, direct, find_accessibility_proxy, gpu_devices, is_socket, private_subdirs,
    root_entries, usable_accessibility_bus, AccessibilityProxy, Display, Sandbox, Trust, BUBBLEWRAP,
};

/// GNOME's screen reader setting.
const SCREEN_READER_SCHEMA: &str = "org.gnome.desktop.a11y.applications";
const SCREEN_READER_KEY: &str = "screen-reader-enabled";
/// How long the accessibility bus's address may take to come.
const BUS_ADDRESS_TIMEOUT_MS: i32 = 2_000;

fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// How the window is started trusting `trust`, reaching screen readers
/// through `accessibility` if it can, see the module documentation; why
/// not, if it can't be here.
pub(crate) fn command(trust: SignInTrust, accessibility: Option<AccessibilityChannel>) -> SignInWindowFuture {
    Box::pin(async move {
        let flatpak = in_flatpak();
        let channel = match accessibility {
            Some(AccessibilityChannel::Filtered(socket)) if flatpak => usable_socket(socket).map(Channel::Filtered),
            Some(AccessibilityChannel::ThroughProxy(bus)) if !flatpak => {
                if usable_accessibility_bus(&bus, &session_buses()) {
                    start_proxy(bus).await.map(Channel::Proxy)
                } else {
                    log::warn!("The accessibility bus isn't a socket of its own: the sign-in window opens without it");
                    None
                }
            }
            Some(other) => {
                log::warn!("The sign-in window can't use {other:?} here: it opens without an accessibility channel");
                None
            }
            None => None,
        };
        start(trust, flatpak, channel)
    })
}

/// How the window reaches screen readers, once ready.
enum Channel {
    /// Given as it is (the Flatpak's).
    Filtered(PathBuf),
    /// The window's own proxy, which runs as long as the window.
    Proxy(AccessibilityProxy),
}

/// `socket`, if it is one.
fn usable_socket(socket: PathBuf) -> Option<PathBuf> {
    if is_socket(&socket) {
        Some(socket)
    } else {
        log::warn!("The accessibility bus isn't a socket: the sign-in window opens without it");
        None
    }
}

/// The window's accessibility proxy toward the bus at `bus`, in a fresh
/// private directory; `None` (logged) without xdg-dbus-proxy or if it
/// doesn't start.
async fn start_proxy(bus: PathBuf) -> Option<AccessibilityProxy> {
    let Some(program) = find_accessibility_proxy(std::env::var_os("PATH").as_deref()) else {
        log::warn!("Screen readers can't read the sign-in window: install xdg-dbus-proxy for them");
        return None;
    };
    let dir = fresh_private_dir("kontofux-a11y")
        .inspect_err(|e| log::warn!("The sign-in window's accessibility proxy {e}"))
        .ok()?;
    let command = accessibility_proxy(&program, &bus, &dir, &root_entries());
    // Spawned here, on the main thread, which lives as long as the app:
    // the proxy's `--die-with-parent` is tied to the spawning thread (see
    // `AccessibilityProxy::spawn`); only the waiting is done elsewhere.
    let proxy = AccessibilityProxy::spawn(&command, dir)
        .inspect_err(|why| log::warn!("The sign-in window's accessibility proxy failed ({why}): it opens without it"))
        .ok()?;
    once_ready(proxy).await
}

/// The proxy once it listens; `None` (logged) if it doesn't in time.
/// Dropping the future (a sign-in cancelled meanwhile) stops the proxy too:
/// the waiting thread then drops it once its wait is over.
async fn once_ready(mut proxy: AccessibilityProxy) -> Option<AccessibilityProxy> {
    let waited = gio::spawn_blocking(move || {
        let ready = proxy.wait_ready();
        (proxy, ready)
    })
    .await;
    match waited {
        Ok((proxy, Ok(()))) => Some(proxy),
        Ok((_, Err(why))) => {
            log::warn!("The sign-in window's accessibility proxy failed ({why}): it opens without it");
            None
        }
        Err(_) => {
            log::warn!("The sign-in window's accessibility proxy failed: it opens without it");
            None
        }
    }
}

fn start(trust: SignInTrust, flatpak: bool, channel: Option<Channel>) -> Result<SignInCommand, String> {
    let window = crate::config::LOGIN_WINDOW.ok_or("this build of Kontofux has no sign-in window")?;
    let window = Path::new(window);
    let environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let display =
        Display::from_environment(|name| std::env::var_os(name)).ok_or("there is no display to show it on")?;
    if flatpak {
        if trust == SignInTrust::TestServer {
            return Err("in the Flatpak the sign-in window can't trust a test server only".into());
        }
        let private = private_dir()?;
        let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        let accessibility = match &channel {
            Some(Channel::Filtered(socket)) => Some(socket.as_path()),
            _ => None,
        };
        let command = direct(window, &display, &environment, &private, bus, accessibility);
        return Ok(SignInCommand {
            program: command.program,
            args: command.args,
            environment: command.environment,
            private_dir: Some(private),
            companion: None,
        });
    }
    if !Path::new(BUBBLEWRAP).is_file() {
        return Err(format!("the sign-in window needs bubblewrap ({BUBBLEWRAP})"));
    }
    let (root, gpu) = (root_entries(), gpu_devices());
    let trust = match trust {
        SignInTrust::System => Trust::System,
        SignInTrust::TestServer => Trust::TestServer,
    };
    let proxy = match channel {
        Some(Channel::Proxy(proxy)) => Some(proxy),
        _ => None,
    };
    let socket = proxy.as_ref().map(AccessibilityProxy::socket);
    let sandbox = Sandbox {
        window,
        display: &display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust,
        accessibility: socket.as_deref(),
    };
    let command = bubblewrap(&sandbox);
    Ok(SignInCommand {
        program: command.program,
        args: command.args,
        environment: command.environment,
        private_dir: None,
        companion: proxy.map(Companion::new),
    })
}

/// In the Flatpak its filtered channel; else whether GNOME's screen reader
/// is on now and, only then, the accessibility bus's address and the
/// session bus's, see the module documentation. Read in dev mode too: it
/// is the desktop's setting, not Kontofux's.
pub(crate) fn screen_reading() -> ScreenReadingFuture {
    Box::pin(async {
        if in_flatpak() {
            return ScreenReading::Flatpak;
        }
        if !screen_reader_on() {
            return ScreenReading::default();
        }
        let bus_address = match std::env::var("AT_SPI_BUS_ADDRESS") {
            Ok(address) if !address.is_empty() => Some(address),
            _ => session_bus_a11y_address().await,
        };
        ScreenReading::Desktop { screen_reader_on: true, bus_address, session_buses: session_buses() }
    })
}

/// The session bus's sockets (`session_bus_sockets`: what
/// `DBUS_SESSION_BUS_ADDRESS` names, and always the runtime directory's
/// `bus`).
fn session_buses() -> Vec<PathBuf> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    session_bus_sockets(address.as_deref(), Some(&glib::user_runtime_dir()))
}

/// GNOME's screen reader setting; off without its schema or key.
fn screen_reader_on() -> bool {
    let Some(schema) =
        gio::SettingsSchemaSource::default().and_then(|source| source.lookup(SCREEN_READER_SCHEMA, true))
    else {
        return false;
    };
    // Reading a key of another type would abort.
    if !schema.has_key(SCREEN_READER_KEY) || schema.key(SCREEN_READER_KEY).value_type().as_str() != "b" {
        return false;
    }
    gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None).boolean(SCREEN_READER_KEY)
}

/// The accessibility bus's address from its launcher on the session bus
/// (`org.a11y.Bus`), asked on the app's own connection.
async fn session_bus_a11y_address() -> Option<String> {
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .inspect_err(|e| log::info!("No session bus to find the accessibility bus on: {e}"))
        .ok()?;
    let reply = connection
        .call_future(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
            None,
            Some(glib::VariantTy::new("(s)").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            BUS_ADDRESS_TIMEOUT_MS,
        )
        .await
        .inspect_err(|e| log::info!("The accessibility bus's address isn't known: {e}"))
        .ok()?;
    reply.get::<(String,)>().map(|(address,)| address)
}

/// A fresh private directory (mode 0700) `<prefix>-<random>` below the
/// runtime directory (memory, gone with the session; short enough for a
/// Unix socket path). Not below the home directory: the window may read
/// nothing there (Kontofux's data is there).
fn fresh_private_dir(prefix: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let parent = gtk::glib::user_runtime_dir();
    // Made only if it isn't there yet, so the name needs no secrecy.
    let name = format!("{:08x}{:08x}", gtk::glib::random_int(), gtk::glib::random_int());
    let private = parent.join(format!("{prefix}-{name}"));
    std::fs::DirBuilder::new().mode(0o700).create(&private).map_err(|e| format!("can't make its directory: {e}"))?;
    Ok(private)
}

/// The window's private directory in the Flatpak, with its subdirectories.
fn private_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let private = fresh_private_dir("kontofux-sign-in")?;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    for dir in private_subdirs(&private) {
        if let Err(e) = builder.create(&dir) {
            let _ = std::fs::remove_dir_all(&private);
            return Err(format!("can't make its directory: {e}"));
        }
    }
    Ok(private)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_sandbox::login_window::Command;
    use std::future::Future;
    use std::time::{Duration, Instant};

    /// A sign-in cancelled while its proxy is waited for leaves neither the
    /// proxy nor its directory behind.
    #[test]
    fn a_cancelled_wait_stops_the_proxy() {
        let dir = std::env::temp_dir().join(format!("kontofux-cancelled-proxy-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // Runs, but never says it is ready.
        let command = Command { program: "/usr/bin/sleep".into(), args: vec!["60".into()], environment: Vec::new() };
        let proxy = AccessibilityProxy::spawn(&command, dir.clone()).unwrap();
        let mut waiting = Box::pin(once_ready(proxy));
        let polled = waiting.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        assert!(polled.is_pending(), "it waits");
        drop(waiting);
        // Dropping the proxy kills its process, waits for it and then
        // removes the directory.
        let deadline = Instant::now() + Duration::from_secs(30);
        while dir.exists() {
            assert!(Instant::now() < deadline, "the proxy outlived the cancelled sign-in");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
