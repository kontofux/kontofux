/* sign_in.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin's sign-in in the runner: the real sign-in window
//! (`kontofux-login-window`, next to the runner's own executable), started
//! as the app starts it (inside bubblewrap, with the same proxy and
//! isolation), with the manifest's login. The developer signs in by hand:
//! the runner keeps no passwords, so nothing is filled in; the window only
//! looks for the declared fields, and the runner says whether it found
//! them, so a broken selector shows before a release. A replay opens no
//! window: it signs in without cookies.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use kontofux_app::plugins::manifest::Manifest;
use kontofux_app::sign_in_window::{outcome, window_request, NoWindow, SignInSource};
use kontofux_banking::framing::{encode_message, read_message};
use kontofux_banking::sign_in::{Cookies, WindowNetwork, WindowReply, WindowTexts};
use kontofux_banking::{Answer, SignInAnswer};
use kontofux_model::PluginSettings;
use kontofux_sandbox::login_window::{bubblewrap, gpu_devices, root_entries, Display, Sandbox, Trust, BUBBLEWRAP};

use crate::args::Source;
use crate::bundle;

/// The largest test certificate authority read.
const MAX_CA_LEN: usize = 64 << 10;

/// The window's executable: beside the runner's.
fn window() -> Result<PathBuf, String> {
    let runner = std::env::current_exe().map_err(|e| format!("can't find the runner itself: {e}"))?;
    let window = runner.with_file_name("kontofux-login-window");
    window.is_file().then_some(window).ok_or_else(|| {
        format!("the sign-in window isn't built: no {} (cargo build -p kontofux-login-window)", runner.display())
    })
}

/// Where the window reaches the declared hosts, as the run's `source` says.
fn network(source: &Source) -> Result<Option<(WindowNetwork, Trust)>, String> {
    Ok(match source {
        Source::Live => Some((WindowNetwork::Live, Trust::System)),
        Source::Replay(_) => None,
        Source::TestServer { address, ca } => {
            let address: SocketAddr = address.parse().map_err(|_| "the test server is no address with a port")?;
            if address.ip() != std::net::Ipv4Addr::LOCALHOST {
                return Err("the sign-in window reaches a test server only at 127.0.0.1".into());
            }
            let ca = bundle::read_bounded(ca, MAX_CA_LEN)?;
            Some((WindowNetwork::TestServer { port: address.port(), ca }, Trust::TestServer))
        }
    })
}

/// Answers the plugin's sign-in for `login` (see the module documentation).
pub fn sign_in(manifest: &Manifest, settings: &PluginSettings, login: &str, source: &Source) -> Answer {
    match run(manifest, settings, login, source) {
        Ok(answer) => answer,
        Err(problem) => {
            eprintln!("The sign-in window can't open: {problem}");
            Answer::SignIn(SignInAnswer::Unavailable)
        }
    }
}

fn run(manifest: &Manifest, settings: &PluginSettings, login: &str, source: &Source) -> Result<Answer, String> {
    let Some((network, trust)) = network(source)? else {
        eprintln!("(a replay opens no sign-in window: signed in without cookies)");
        return Ok(Answer::SignIn(SignInAnswer::SignedIn(Cookies::default())));
    };
    let texts = WindowTexts {
        title: format!("Sign In (Plugin “{}”)", manifest.name),
        cancel: "_Cancel".into(),
        blocked: "Kontofux stopped a page outside this sign-in.".into(),
    };
    let source = SignInSource { permissions: &manifest.permissions, manifest, settings };
    let mut request = window_request(&source, login, None, network, texts).map_err(|no_window| match no_window {
        NoWindow::NotDeclared => format!("the manifest declares no login {login:?}"),
        other => format!("{other:?}"),
    })?;
    // No prefill: the runner keeps no passwords (and no user name either).
    request.username = None;
    let window = window()?;
    let display = Display::from_environment(|name| std::env::var_os(name)).ok_or("there is no display")?;
    if !std::path::Path::new(BUBBLEWRAP).is_file() {
        return Err(format!("it needs bubblewrap ({BUBBLEWRAP})"));
    }
    let environment: Vec<_> = std::env::vars_os().collect();
    let (root, gpu) = (root_entries(), gpu_devices());
    let command = bubblewrap(&Sandbox {
        window: &window,
        display: &display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust,
        accessibility: None,
    });
    eprintln!("Sign in by hand in the window that opens ({}).", request.start);
    let mut child = Command::new(&command.program)
        .args(&command.args)
        .env_clear()
        .envs(command.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("can't start it: {e}"))?;
    let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err("its pipes are missing".into());
    };
    let frame = encode_message(&request).map_err(|e| e.to_string())?;
    drop(request);
    input.write_all(&frame).map_err(|e| format!("can't send it the request: {e}"))?;
    let reply: Option<WindowReply> = read_message(&mut output).ok();
    drop(input);
    let _ = child.wait();
    report(reply.as_ref());
    Ok(outcome(reply, &manifest.permissions.hosts).answer)
}

/// Tells the developer how the sign-in went, and whether the declared
/// fields were found.
fn report(reply: Option<&WindowReply>) {
    let fields_missing = match reply {
        None => {
            eprintln!("The sign-in window ended without an answer.");
            return;
        }
        Some(WindowReply::SignedIn { cookies, fields_missing, .. }) => {
            eprintln!("Signed in: {} cookies of the declared hosts.", cookies.len());
            *fields_missing
        }
        Some(WindowReply::Ended { end, fields_missing }) => {
            eprintln!("The sign-in ended: {end:?}.");
            *fields_missing
        }
    };
    if fields_missing {
        eprintln!("WARNING: a declared field (logins.fill) is missing on the sign-in page: fix the selectors.");
    } else {
        eprintln!("The declared fields were found, or the fill page wasn't reached.");
    }
}
