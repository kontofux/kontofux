/* main.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! `kontofux-login-window`: the sign-in window of one website plugin's
//! sign-in.
//!
//! The app starts it (from libexecdir; natively inside bubblewrap, see
//! `kontofux_sandbox::login_window`) and writes one request on its
//! standard input; it answers once on its standard output and ends. In
//! this order, before GTK or WebKit start:
//!
//! 1. no core dumps (the password is in its memory while it fills it in),
//!    death with the app, no inherited descriptors, the protocol channels
//!    off descriptors 0 and 1;
//! 2. the request is read and checked;
//! 3. its proxy (and in dev mode its demo page) listens on loopback, each
//!    in a thread that restricts itself to its own Landlock domain and
//!    seccomp filter before it serves;
//! 4. the main thread restricts itself with network-only Landlock: TCP
//!    only to the proxy's port, no TCP bind. WebKit's network and web
//!    processes inherit it, so nothing reaches the network but through
//!    the proxy;
//! 5. the window (`window.rs`).

mod window;

use std::fs::File;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use kontofux_banking::child_log;
use kontofux_banking::framing::{read_message, write_message};
use kontofux_banking::sign_in::{WindowEnd, WindowNetwork, WindowReply, WindowRequest};
use kontofux_login_window::demo::DemoServer;
use kontofux_login_window::pem;
use kontofux_login_window::proxy::{self, Route, Rules};
use kontofux_sandbox::landlock::{self, LandlockStatus};
use kontofux_sandbox::login_window::TEST_TRUST_FILE;
use kontofux_sandbox::policy::{self, Restrictions, HTTPS_AND_DNS};
use kontofux_sandbox::stdio;

const EXIT_USAGE: u8 = 2;
const EXIT_SETUP: u8 = 3;

fn main() -> ExitCode {
    if stdio::is_terminal(libc::STDIN_FILENO) || stdio::is_terminal(libc::STDOUT_FILENO) {
        eprintln!("kontofux-login-window is started by Kontofux and can't be used on a terminal.");
        return ExitCode::from(EXIT_USAGE);
    }
    // SAFETY: prctl with these arguments only sets the signal this process
    // gets when its parent (the app, or bubblewrap) ends.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) };
    if let Err(e) = kontofux_sandbox::disable_core_dumps().and_then(|()| kontofux_sandbox::close_inherited_fds(&[])) {
        eprintln!("kontofux-login-window: {e}");
        return ExitCode::from(EXIT_SETUP);
    }
    let channels = match stdio::take_over() {
        Ok(channels) => channels,
        Err(e) => {
            eprintln!("kontofux-login-window: can't set up its file descriptors: {e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };
    // Standard error leads to the app's log again (not to /dev/null, as for
    // the bank helper): the web engine's processes inherit it, and their own
    // messages (a sandbox that can't start, say) are what tells why a
    // sign-in failed. The app logs such lines sanitised and bounded.
    // SAFETY: dup2 between two open descriptors only changes the table.
    if unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&channels.log), libc::STDERR_FILENO) } < 0 {
        eprintln!("kontofux-login-window: can't keep its log");
    }
    child_log::install(channels.log);
    let (mut input, mut output) = (channels.input, channels.output);
    let request: WindowRequest = match read_message(&mut input) {
        Ok(request) => request,
        Err(e) => {
            log::error!("the sign-in window got no valid request: {e}");
            return ExitCode::from(EXIT_SETUP);
        }
    };
    let reply = match run(request, input) {
        Ok(Some(reply)) => reply,
        // The app went away: nobody to answer.
        Ok(None) => return ExitCode::SUCCESS,
        Err(problem) => {
            log::error!("the sign-in window can't run: {problem}");
            WindowReply::Ended { end: WindowEnd::Unavailable, fields_missing: false }
        }
    };
    if let Err(e) = write_message(&mut output, &reply) {
        log::error!("the sign-in window couldn't answer: {e}");
        return ExitCode::from(EXIT_SETUP);
    }
    ExitCode::SUCCESS
}

/// Sets everything up as the module documentation says and runs the
/// window; `None` if the app went away meanwhile.
fn run(request: WindowRequest, input: File) -> Result<Option<WindowReply>, String> {
    if !request.shown && !cfg!(debug_assertions) {
        return Err("only a debug build runs a sign-in without showing its window".into());
    }
    let (route, ports, demo) = match &request.network {
        WindowNetwork::Live => (Route::Public, HTTPS_AND_DNS.to_vec(), None),
        WindowNetwork::Demo => {
            let demo = DemoServer::bind(&request)?;
            let port = demo.port().map_err(|e| e.to_string())?;
            (Route::Loopback(SocketAddr::from(([127, 0, 0, 1], port))), vec![port], Some(demo))
        }
        WindowNetwork::TestServer { port, ca } => {
            trust_only(ca)?;
            (Route::Loopback(SocketAddr::from(([127, 0, 0, 1], *port))), vec![*port], None)
        }
    };
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("can't start its proxy: {e}"))?;
    let proxy_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let unix = request.network == WindowNetwork::Live && policy::name_resolution_needs_unix_sockets();
    let rules = Rules { declared: request.hosts.iter().chain(&request.login_hosts).cloned().collect(), route };
    restricted_thread("sign-in-proxy", policy::login_proxy_restrictions(&ports, unix), move || {
        proxy::serve(listener, rules, proxy::resolve)
    })?;
    let certificate = match demo {
        Some(demo) => {
            let certificate = demo.certificate.clone();
            restricted_thread("sign-in-demo", policy::login_demo_restrictions(), move || demo.serve())?;
            Some(certificate)
        }
        None => None,
    };
    match landlock::restrict_self(&policy::login_window_landlock(proxy_port)).map_err(|e| e.to_string())? {
        LandlockStatus::Enforced { abi, .. } => {
            log::debug!("sign-in window: TCP only to its proxy (Landlock ABI {abi})")
        }
        other => log::warn!("sign-in window: Landlock can't confine it here ({other:?})"),
    }
    let main_loop = glib::MainLoop::new(None, false);
    let app_gone = Arc::new(AtomicBool::new(false));
    watch_the_app(input, main_loop.clone(), Arc::clone(&app_gone));
    let reply = window::run(request, proxy_port, certificate, &main_loop);
    Ok(reply.filter(|_| !app_gone.load(Ordering::SeqCst)))
}

/// Starts `serve` in a thread that applies `restrictions` to itself first;
/// returns once they apply (or failed, then nothing is served).
fn restricted_thread(
    name: &str,
    restrictions: Restrictions,
    serve: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let (applied, outcome) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let result = restrictions.apply_serving();
            let ok = result.is_ok();
            let _ = applied.send(result.map_err(|e| e.to_string()));
            if ok {
                serve();
            }
        })
        .map_err(|e| format!("can't start {name}: {e}"))?;
    let applied = outcome.recv().map_err(|_| format!("{name} ended before it was restricted"))??;
    log::debug!("{name}: Landlock {:?}, seccomp {:?}", applied.landlock, applied.seccomp);
    Ok(())
}

/// Ends the window when the app closes its side of standard input (it was
/// cancelled, or the app ended): nothing is answered then.
fn watch_the_app(mut input: File, main_loop: glib::MainLoop, app_gone: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new().name("sign-in-app".into()).spawn(move || {
        let mut byte = [0u8; 1];
        // Anything but the end is ignored: the app sends one request.
        while matches!(input.read(&mut byte), Ok(1..)) {}
        app_gone.store(true, Ordering::SeqCst);
        // Through the main context: a quit before the loop runs would be
        // lost, this one waits for it.
        glib::MainContext::default().invoke(move || main_loop.quit());
    });
}

/// Makes the test server's certificate authority (DER) the only trusted
/// one: it is written as GnuTLS's system trust file, which bubblewrap left
/// on an empty file system of its own (`Trust::TestServer`). Refused if
/// the file is there already: then the system's certificates would count.
fn trust_only(ca: &[u8]) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(TEST_TRUST_FILE)
        .map_err(|e| format!("can't trust only the test server here ({TEST_TRUST_FILE}: {e})"))?;
    file.write_all(pem("CERTIFICATE", ca).as_bytes()).map_err(|e| format!("can't write the test trust: {e}"))
}
