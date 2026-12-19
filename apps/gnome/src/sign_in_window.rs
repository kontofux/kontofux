/* sign_in_window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Starting the sign-in window of website plugins (`kontofux-login-window`,
// installed to libexecdir) for the bank service, which writes it its
// request and reads its answer (`kontofux_app::sign_in_window`). This
// process never links WebKit: the window is a process of its own.
//
// Natively it runs inside bubblewrap, with exactly what
// `kontofux_sandbox::login_window::bubblewrap` gives it: no home
// directory, no Kontofux data, no session bus, the display's socket only.
// In the Flatpak there is no bubblewrap: it is started directly, with a
// private directory of its own (removed again afterwards) and the session
// bus, through which WebKit asks the Flatpak portal to sandbox its web
// processes; the Flatpak's own sandbox hides the home directory.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use kontofux_app::bank_service::{HelperChannels, HelperProcess};
use kontofux_app::sign_in_window::SignInTrust;
use kontofux_platform::helper::{self, Process};
use kontofux_sandbox::login_window::{
    bubblewrap, direct, gpu_devices, private_subdirs, root_entries, Display, Sandbox, Trust, BUBBLEWRAP,
};

/// Starts the window trusting `trust`, see the module documentation.
pub(crate) fn start(trust: SignInTrust) -> Result<HelperChannels, String> {
    let window = crate::config::LOGIN_WINDOW.ok_or("this build of Kontofux has no sign-in window")?;
    let window = Path::new(window);
    let environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let display =
        Display::from_environment(|name| std::env::var_os(name)).ok_or("there is no display to show it on")?;
    let (command, private) = if Path::new("/.flatpak-info").exists() {
        if trust == SignInTrust::TestServer {
            return Err("in the Flatpak the sign-in window can't trust a test server only".into());
        }
        let private = private_dir()?;
        let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        (direct(window, &display, &environment, &private, bus), Some(private))
    } else {
        if !Path::new(BUBBLEWRAP).is_file() {
            return Err(format!("the sign-in window needs bubblewrap ({BUBBLEWRAP})"));
        }
        let (root, gpu) = (root_entries(), gpu_devices());
        let trust = match trust {
            SignInTrust::System => Trust::System,
            SignInTrust::TestServer => Trust::TestServer,
        };
        let sandbox = Sandbox { window, display: &display, environment: &environment, root: &root, gpu: &gpu, trust };
        (bubblewrap(&sandbox), None)
    };
    let started = helper::start(&command.program, &command.args, &command.environment).map_err(|e| {
        if let Some(private) = &private {
            let _ = std::fs::remove_dir_all(private);
        }
        format!("can't start the sign-in window: {e}")
    })?;
    Ok(HelperChannels {
        input: started.stdin,
        output: started.stdout,
        log: started.stderr,
        process: Box::new(Window { process: started.process, private }),
    })
}

/// A fresh private directory (mode 0700) for the window in the Flatpak,
/// below the app's cache directory, with its subdirectories.
fn private_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let parent = gtk::glib::user_cache_dir();
    // Made only if it isn't there yet, so the name needs no secrecy.
    let name = format!("{:08x}{:08x}", gtk::glib::random_int(), gtk::glib::random_int());
    let private = parent.join(format!("kontofux-sign-in-{name}"));
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(&private).map_err(|e| format!("can't make its directory: {e}"))?;
    for dir in private_subdirs(&private) {
        builder.create(&dir).map_err(|e| format!("can't make its directory: {e}"))?;
    }
    Ok(private)
}

/// The window's process; its private directory (Flatpak) goes with it.
struct Window {
    process: Process,
    private: Option<PathBuf>,
}

impl HelperProcess for Window {
    fn kill(&self) -> io::Result<()> {
        self.process.kill()
    }

    fn has_ended(&self) -> bool {
        self.process.has_ended()
    }

    fn exit_code(&self) -> Option<i32> {
        self.process.exit_status().and_then(|status| status.code())
    }

    fn wait(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let ended = self.process.wait();
        Box::pin(async move {
            ended.await;
        })
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(private) = &self.private {
            if let Err(e) = std::fs::remove_dir_all(private) {
                log::warn!("Can't remove the sign-in window's directory: {e}");
            }
        }
    }
}
