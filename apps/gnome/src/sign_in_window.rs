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

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kontofux_app::sign_in_window::{SignInCommand, SignInTrust};
use kontofux_sandbox::login_window::{
    bubblewrap, direct, gpu_devices, private_subdirs, root_entries, Display, Sandbox, Trust, BUBBLEWRAP,
};

/// How the window is started trusting `trust`, see the module
/// documentation; why not, if it can't be here.
pub(crate) fn command(trust: SignInTrust) -> Result<SignInCommand, String> {
    let window = crate::config::LOGIN_WINDOW.ok_or("this build of Kontofux has no sign-in window")?;
    let window = Path::new(window);
    let environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let display =
        Display::from_environment(|name| std::env::var_os(name)).ok_or("there is no display to show it on")?;
    if Path::new("/.flatpak-info").exists() {
        if trust == SignInTrust::TestServer {
            return Err("in the Flatpak the sign-in window can't trust a test server only".into());
        }
        let private = private_dir()?;
        let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        let command = direct(window, &display, &environment, &private, bus);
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
    // No accessibility bus (see `Sandbox::accessibility`): a later
    // "only while the screen reader is on" passes its socket here.
    let sandbox = Sandbox {
        window,
        display: &display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust,
        accessibility: None,
    };
    let command = bubblewrap(&sandbox);
    Ok(SignInCommand {
        program: command.program,
        args: command.args,
        environment: command.environment,
        private_dir: None,
    })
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
