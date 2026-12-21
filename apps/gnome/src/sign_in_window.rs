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
// While GNOME's screen reader is on, the window also gets the
// accessibility bus's socket (`kontofux_app::sign_in_window::
// accessibility_bus` decides from what `screen_reading` finds): natively
// the app looks the bus's address up itself (`AT_SPI_BUS_ADDRESS`, else
// `org.a11y.Bus` on its own session-bus connection) and the window gets
// only that socket, never the session bus. In the Flatpak the setting
// can't be read (no dconf there, and the settings portal doesn't share it),
// so the window has no accessibility bus there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_app::bank_service::ScreenReadingFuture;
use kontofux_app::sign_in_window::{ScreenReading, SignInCommand, SignInTrust};
use kontofux_sandbox::login_window::{
    bubblewrap, direct, gpu_devices, is_socket, private_subdirs, root_entries, Display, Sandbox, Trust, BUBBLEWRAP,
};

/// GNOME's screen reader setting.
const SCREEN_READER_SCHEMA: &str = "org.gnome.desktop.a11y.applications";
const SCREEN_READER_KEY: &str = "screen-reader-enabled";
/// How long the accessibility bus's address may take to come.
const BUS_ADDRESS_TIMEOUT_MS: i32 = 2_000;

fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// How the window is started trusting `trust`, with the accessibility
/// bus's socket `accessibility` if it is one, see the module documentation;
/// why not, if it can't be here.
pub(crate) fn command(trust: SignInTrust, accessibility: Option<&Path>) -> Result<SignInCommand, String> {
    let window = crate::config::LOGIN_WINDOW.ok_or("this build of Kontofux has no sign-in window")?;
    let window = Path::new(window);
    let environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let display =
        Display::from_environment(|name| std::env::var_os(name)).ok_or("there is no display to show it on")?;
    let accessibility = accessibility.filter(|bus| {
        let socket = is_socket(bus);
        if !socket {
            log::warn!("The accessibility bus isn't a socket: the sign-in window opens without it");
        }
        socket
    });
    if in_flatpak() {
        if trust == SignInTrust::TestServer {
            return Err("in the Flatpak the sign-in window can't trust a test server only".into());
        }
        let private = private_dir()?;
        let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        let command = direct(window, &display, &environment, &private, bus, accessibility);
        return Ok(SignInCommand {
            program: command.program,
            args: command.args,
            environment: command.environment,
            private_dir: Some(private),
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
    let sandbox =
        Sandbox { window, display: &display, environment: &environment, root: &root, gpu: &gpu, trust, accessibility };
    let command = bubblewrap(&sandbox);
    Ok(SignInCommand {
        program: command.program,
        args: command.args,
        environment: command.environment,
        private_dir: None,
    })
}

/// Whether GNOME's screen reader is on now and, only then, the
/// accessibility bus's address, see the module documentation. Read in dev
/// mode too: it is the desktop's setting, not Kontofux's.
pub(crate) fn screen_reading() -> ScreenReadingFuture {
    Box::pin(async {
        if in_flatpak() || !screen_reader_on() {
            return ScreenReading::default();
        }
        let bus_address = match std::env::var("AT_SPI_BUS_ADDRESS") {
            Ok(address) if !address.is_empty() => Some(address),
            _ => session_bus_a11y_address().await,
        };
        ScreenReading { screen_reader_on: true, bus_address }
    })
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

/// A fresh private directory (mode 0700) for the window in the Flatpak,
/// below the sandbox's runtime directory (memory, gone with the session;
/// short enough for the proxy's Unix socket path), with its
/// subdirectories. Not below the home directory: the window may read
/// nothing there (Kontofux's data is there).
fn private_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let parent = gtk::glib::user_runtime_dir();
    // Made only if it isn't there yet, so the name needs no secrecy.
    let name = format!("{:08x}{:08x}", gtk::glib::random_int(), gtk::glib::random_int());
    let private = parent.join(format!("kontofux-sign-in-{name}"));
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(&private).map_err(|e| format!("can't make its directory: {e}"))?;
    for dir in private_subdirs(&private) {
        if let Err(e) = builder.create(&dir) {
            let _ = std::fs::remove_dir_all(&private);
            return Err(format!("can't make its directory: {e}"));
        }
    }
    Ok(private)
}
