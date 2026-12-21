/* main.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! `kontofux-login-window`: the sign-in window of one website plugin's
//! sign-in, in two processes.
//!
//! **The launcher** is what the app starts (from libexecdir; natively
//! inside bubblewrap, see `kontofux_sandbox::login_window`) and writes one
//! request to on its standard input. It
//!
//! 1. disables core dumps (the password is in its memory), dies with the
//!    app, closes inherited descriptors and moves its channels off
//!    descriptors 0 and 1;
//! 2. reads and checks the request, and refuses to run where Landlock
//!    can't restrict the window's network (Linux older than 6.7);
//! 3. listens for the window on a Unix socket in the private directory and
//!    runs the checking proxy there, in threads that restrict themselves to
//!    their own Landlock domain and seccomp filter first (in dev mode also
//!    the demo page, likewise);
//! 4. starts **the window** (this program, `--window`), hands it the
//!    request, and restricts itself (no file, no network); it ends with the
//!    window, and when the app closes its side the window ends with it.
//!
//! The window answers the app itself, on the standard output it shares
//! with the launcher. Before GTK starts it moves into a network namespace
//! of its own (natively), restricts itself (`isolation`), and reaches the
//! proxy only through its forwarder (`forward`): see `window.rs`.

mod window;

use std::fs::File;
use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;

use kontofux_banking::child_log;
use kontofux_banking::framing::{encode_message, read_message, write_message};
use kontofux_banking::sign_in::{WindowEnd, WindowNetwork, WindowReply, WindowRequest};
use kontofux_login_window::demo::DemoServer;
use kontofux_login_window::isolation::{self, Mode};
use kontofux_login_window::proxy::{self, Route, Rules};
use kontofux_login_window::{pem, WindowJob};
use kontofux_sandbox::login_window::TEST_TRUST_FILE;
use kontofux_sandbox::policy::{self, Restrictions, HTTPS_AND_DNS};
use kontofux_sandbox::stdio;

const EXIT_USAGE: u8 = 2;
const EXIT_SETUP: u8 = 3;

/// The window's own argument.
const WINDOW: &str = "--window";

fn main() -> ExitCode {
    if stdio::is_terminal(libc::STDIN_FILENO) || stdio::is_terminal(libc::STDOUT_FILENO) {
        eprintln!("kontofux-login-window is started by Kontofux and can't be used on a terminal.");
        return ExitCode::from(EXIT_USAGE);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(debug_assertions)]
    if args.first().map(String::as_str) == Some("--probe") {
        return probe::run(&args[1..]);
    }
    // SAFETY: getppid only reads.
    let parent = unsafe { libc::getppid() };
    // SAFETY: prctl with these arguments only sets the signal this process
    // gets when its parent (the app, bubblewrap or the launcher) ends.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) };
    // SAFETY: as above.
    if unsafe { libc::getppid() } != parent {
        return ExitCode::from(EXIT_SETUP);
    }
    let is_window = args.first().map(String::as_str) == Some(WINDOW);
    // The window's network namespace first, while it has one thread only.
    let isolated = if is_window { isolation::enter(Mode::here()) } else { Ok(()) };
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
    let log = channels.log.try_clone();
    child_log::install(channels.log);
    let (input, mut output) = (channels.input, channels.output);
    let reply = if is_window {
        let proxy = args.get(1).map(PathBuf::from);
        match (isolated, proxy) {
            (Ok(()), Some(proxy)) => run_window(input, &proxy),
            (Err(problem), _) => Err(problem),
            (_, None) => Err("no proxy named".into()),
        }
    } else {
        match log {
            Ok(log) => run_launcher(input, &output, log),
            Err(e) => Err(format!("can't share its log: {e}")),
        }
    };
    let reply = match reply {
        Ok(Some(reply)) => reply,
        // The window answered (or the app went away): nothing to say.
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

/// The launcher (see the module documentation); `Ok(None)` once the window
/// ran (it answered itself), an answer only if the window didn't start.
fn run_launcher(mut input: File, output: &File, log: File) -> Result<Option<WindowReply>, String> {
    let request: WindowRequest = read_message(&mut input).map_err(|e| format!("no valid request: {e}"))?;
    if !request.shown && !cfg!(debug_assertions) {
        return Err("only a debug build runs a sign-in without showing its window".into());
    }
    let abi = isolation::require_landlock()?;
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
    let socket = isolation::proxy_socket().ok_or("no private directory (TMPDIR)")?;
    let listener = UnixListener::bind(&socket).map_err(|e| format!("can't start its proxy: {e}"))?;
    let unix = request.network == WindowNetwork::Live && policy::name_resolution_needs_unix_sockets();
    let rules = Rules { declared: request.hosts.iter().chain(&request.login_hosts).cloned().collect(), route };
    restricted_thread("sign-in-proxy", policy::login_proxy_restrictions(&ports, unix), move || {
        proxy::serve(listener, rules, proxy::resolve)
    })?;
    let demo_certificate = match demo {
        Some(demo) => {
            let certificate = demo.certificate.clone();
            restricted_thread("sign-in-demo", policy::login_demo_restrictions(), move || demo.serve())?;
            Some(certificate)
        }
        None => None,
    };
    log::debug!("sign-in window: Landlock ABI {abi}");

    let program = std::env::current_exe().map_err(|e| format!("can't find itself: {e}"))?;
    let shared = output.try_clone().map_err(|e| format!("can't share its output: {e}"))?;
    let mut window = Command::new(program)
        .arg(WINDOW)
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(shared))
        .stderr(Stdio::from(log))
        .spawn()
        .map_err(|e| format!("can't start the window: {e}"))?;
    // The job (with the password) and its frame are wiped once handed over
    // (`Secret`, `Zeroizing`); only the window keeps the password then.
    let frame = encode_message(&WindowJob { request, demo_certificate }).map_err(|e| e.to_string());
    let sent = frame.and_then(|frame| match window.stdin.take() {
        Some(mut stdin) => stdin.write_all(&frame).map_err(|e| format!("can't hand the window its request: {e}")),
        None => Err("the window has no input".into()),
    });
    if let Err(problem) = sent {
        let _ = window.kill();
        let _ = window.wait();
        return Err(problem);
    }
    // From here on it only waits: for the window, or for the app to go.
    // The window answers; should this fail, it is stopped first, so that
    // only one answer is ever written.
    let watching = policy::login_launcher_restrictions().apply().map_err(|e| e.to_string()).and_then(|applied| {
        // Fail closed, as for its threads.
        let enforced = matches!(applied.landlock, kontofux_sandbox::landlock::LandlockStatus::Enforced { .. })
            && applied.seccomp == kontofux_sandbox::seccomp::SeccompStatus::Enforced;
        if !enforced {
            return Err(format!("its own restrictions aren't enforced here ({applied:?})"));
        }
        log::debug!("sign-in launcher: Landlock {:?}, seccomp {:?}", applied.landlock, applied.seccomp);
        std::thread::Builder::new()
            .name("sign-in-app".into())
            .spawn(move || {
                let mut byte = [0u8; 1];
                // Anything but the end is ignored: the app sends one request.
                while matches!(std::io::Read::read(&mut input, &mut byte), Ok(1..)) {}
                // The app went away: the window ends with this process.
                std::process::exit(0);
            })
            .map_err(|e| format!("can't watch the app: {e}"))
    });
    if let Err(problem) = watching {
        // Not answered here (the window may already have): this process
        // ends, and the window with it (it dies with its parent).
        log::error!("the sign-in launcher can't go on: {problem}");
        std::process::exit(i32::from(EXIT_SETUP));
    }
    let _ = window.wait();
    Ok(None)
}

/// The window: reads its job from the launcher, starts its forwarder to
/// the proxy at `proxy`, restricts itself and shows the page.
fn run_window(mut input: File, proxy: &Path) -> Result<Option<WindowReply>, String> {
    let WindowJob { request, demo_certificate } =
        read_message(&mut input).map_err(|e| format!("no valid request from the launcher: {e}"))?;
    drop(input);
    let mode = Mode::here();
    let private = isolation::private_dir().ok_or("no private directory (TMPDIR)")?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("can't start its forwarder: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let proxy = proxy.to_path_buf();
    restricted_thread("sign-in-forwarder", policy::login_forwarder_restrictions(), move || {
        kontofux_login_window::forward::serve(listener, proxy)
    })?;
    let restricted = isolation::restrict_window(mode, port, &private)?;
    log::debug!("sign-in window ({mode:?}): {restricted}");
    let main_loop = glib::MainLoop::new(None, false);
    Ok(window::run(request, port, demo_certificate, &main_loop))
}

/// Starts `serve` in a thread that applies `restrictions` to itself first
/// (it may accept on the socket it was given, never bind or listen);
/// returns once they apply, enforced, or fails (then nothing is served).
fn restricted_thread(
    name: &str,
    restrictions: Restrictions,
    serve: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let (applied, outcome) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let result = restrictions.apply_serving().map_err(|e| e.to_string()).and_then(|applied| {
                let enforced = matches!(applied.landlock, kontofux_sandbox::landlock::LandlockStatus::Enforced { .. })
                    && applied.seccomp == kontofux_sandbox::seccomp::SeccompStatus::Enforced;
                if enforced {
                    Ok(applied)
                } else {
                    Err(format!("its restrictions aren't enforced here ({applied:?})"))
                }
            });
            let ok = result.is_ok();
            let _ = applied.send(result);
            if ok {
                serve();
            }
        })
        .map_err(|e| format!("can't start {name}: {e}"))?;
    let applied = outcome.recv().map_err(|_| format!("{name} ended before it was restricted"))??;
    log::debug!("{name}: Landlock {:?}, seccomp {:?}", applied.landlock, applied.seccomp);
    Ok(())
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

/// What the window's isolation lets a process reach, for the tests
/// (`tests/isolation.rs`): a debug build only. It restricts itself as the
/// window does in the mode given, then tries what a compromised web engine
/// would, and prints what worked. It reads, sends and writes nothing else.
#[cfg(debug_assertions)]
mod probe {
    use std::net::{SocketAddr, TcpStream, UdpSocket};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::UnixStream;
    use std::process::ExitCode;
    use std::time::Duration;

    use kontofux_login_window::isolation::{self, Mode};

    /// `--probe <none|native|flatpak> <pid> <tcp port> <udp port> <abstract name> <file>`.
    pub fn run(args: &[String]) -> ExitCode {
        let [mode, pid, tcp, udp, name, file] = args else { return ExitCode::from(2) };
        let mode = match mode.as_str() {
            "native" => Some(Mode::Native),
            "flatpak" => Some(Mode::Flatpak),
            _ => None,
        };
        if let Some(mode) = mode {
            if let Err(e) = isolation::enter(mode) {
                println!("setup={e}");
                return ExitCode::from(3);
            }
        }
        if let Some(mode) = mode {
            if let Err(e) = isolation::restrict_window(mode, 1, std::path::Path::new("/nonexistent")) {
                println!("setup={e}");
                return ExitCode::from(3);
            }
        }
        let outcome = |worked: bool| if worked { "reached" } else { "refused" };
        let memory = std::fs::File::open(format!("/proc/{pid}/mem")).is_ok();
        let tcp_port: u16 = tcp.parse().unwrap_or(0);
        let tcp = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], tcp_port)), Duration::from_secs(2));
        let udp_port: u16 = udp.parse().unwrap_or(0);
        let udp = UdpSocket::bind("127.0.0.1:0")
            .and_then(|socket| socket.send_to(b"probe", SocketAddr::from(([127, 0, 0, 1], udp_port))));
        let abstract_socket = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
            .and_then(|address| UnixStream::connect_addr(&address));
        let read = std::fs::read(file).is_ok();
        // The accessibility bus, if it was given one (a plain path here).
        let accessibility = std::env::var("AT_SPI_BUS_ADDRESS")
            .ok()
            .map(|address| address.strip_prefix("unix:path=").is_some_and(|path| UnixStream::connect(path).is_ok()));
        println!(
            "memory={} tcp={} udp-sent={} abstract={} file={} accessibility={}",
            outcome(memory),
            outcome(tcp.is_ok()),
            outcome(udp.is_ok()),
            outcome(abstract_socket.is_ok()),
            outcome(read),
            accessibility.map_or("none", outcome)
        );
        ExitCode::SUCCESS
    }
}
