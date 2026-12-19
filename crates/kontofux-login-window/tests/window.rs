/* window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The sign-in window's whole flow, started as the app starts it (inside
//! bubblewrap, with its environment allow list), against a loopback test
//! server with a certificate authority made for this run: nothing leaves
//! this machine. No input is simulated and nothing is looked at: the test
//! pages answer by themselves (their own scripts submit the form once the
//! window filled it in), and the test reads only the window's answer and
//! what the server received. The window is not shown (a debug build's
//! `shown: false`).
//!
//! These need a display and bubblewrap; without them they are skipped,
//! unless `KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW=1`. One window at a time:
//! WebKit's processes take a lot of memory.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use kontofux_banking::framing::{decode_message, encode_message, read_frame};
use kontofux_banking::secret::Secret;
use kontofux_banking::sign_in::{Fill, WindowEnd, WindowNetwork, WindowReply, WindowRequest, WindowTexts};
use kontofux_sandbox::login_window::{
    bubblewrap, gpu_devices, root_entries, Display, RootEntry, Sandbox, Trust, BUBBLEWRAP,
};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;

const WINDOW: &str = env!("CARGO_BIN_EXE_kontofux-login-window");
const REQUIRE: &str = "KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW";
const HOSTS: [&str; 2] = ["api.bank.test", "login.bank.test"];
const USERNAME: &str = "o'brien\"</script>${x}`";
const PASSWORD: &str = "p\"w`${1+1}</script>'";

/// One window at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The display to use, if the window can run here at all. Not in a
/// release build: its window refuses to run unshown.
fn usable_display() -> Option<Display> {
    if !cfg!(debug_assertions) {
        eprintln!("skipped: a release build's sign-in window is always shown");
        return None;
    }
    let display = Display::from_environment(|name| std::env::var_os(name));
    let mut probe = vec!["--unshare-user".to_owned(), "--ro-bind".into(), "/usr".into(), "/usr".into()];
    for (name, entry) in root_entries() {
        if let RootEntry::Link(target) = entry {
            probe.extend(["--symlink".into(), target.display().to_string(), format!("/{name}")]);
        }
    }
    probe.push("/usr/bin/true".into());
    let bubblewrap = Command::new(BUBBLEWRAP)
        .args(&probe)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let usable = display.filter(|_| bubblewrap);
    if usable.is_none() {
        assert!(std::env::var_os(REQUIRE).is_none(), "{REQUIRE} is set, but there is no display or bubblewrap here");
        eprintln!("skipped: the sign-in window needs a display and bubblewrap");
    }
    usable
}

/// A certificate authority and a server certificate signed by it.
struct Authority {
    root: Vec<u8>,
    issuer: Issuer<'static, KeyPair>,
}

impl Authority {
    fn new(name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.distinguished_name.push(DnType::CommonName, name);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let root = params.self_signed(&key).unwrap().der().to_vec();
        Self { root, issuer: Issuer::new(params, key) }
    }

    fn server(&self) -> Arc<ServerConfig> {
        let names: Vec<String> = HOSTS.iter().map(|name| (*name).to_owned()).collect();
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(names).unwrap().signed_by(&key, &self.issuer).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], key)
            .unwrap();
        Arc::new(config)
    }
}

/// What the server received: per request its method, host, path and body.
type Seen = Arc<Mutex<Vec<(String, String, String, String)>>>;

const FORM: &str = r#"<!DOCTYPE html><html><head><title>Sign in</title></head><body>
<form method="post" action="/post"><input id="user" name="user"><input id="pass" name="pass" type="password"></form>
<script>
const pass = document.getElementById("pass");
pass.addEventListener("change", () => {
  // The page's own (untrusted) input event, once the window listens: not
  // the user editing it.
  setTimeout(() => {
    pass.dispatchEvent(new Event("input", { bubbles: true }));
    setTimeout(() => document.forms[0].submit(), 200);
  }, 100);
});
</script>
</body></html>"#;

/// A form whose post leads back to it (the site refused the password); the
/// second time it moves on by itself (as if the user typed the right one).
const RETRY_FORM: &str = r#"<!DOCTYPE html><html><body>
<form method="post" action="/retry-post"><input id="user" name="user"><input id="pass" name="pass" type="password"></form>
<script>
if (sessionStorage.getItem("tried")) {
  setTimeout(() => { location.href = "https://api.bank.test/overview"; }, 4500);
} else {
  sessionStorage.setItem("tried", "1");
  document.getElementById("pass").addEventListener("change", () => document.forms[0].submit());
}
</script></body></html>"#;

const NO_PASSWORD_FIELD: &str = r#"<!DOCTYPE html><html><body><input id="user" name="user">
<script>setTimeout(() => { location.href = "https://api.bank.test/overview"; }, 4500);</script></body></html>"#;

const AWAY: &str = r#"<!DOCTYPE html><html><body><img src="https://tracker.test/pixel.png">
<script>location.href = "https://evil.test/phish";
setTimeout(() => { location.href = "data:text/html,<h1>Sign in</h1>"; }, 1000);</script></body></html>"#;

/// The test site: the form pages on the sign-in host, the success page on
/// the API host.
fn respond(method: &str, host: &str, path: &str) -> (String, Vec<String>, String) {
    let ok = "200 OK".to_owned();
    let html = |body: &str| (ok.clone(), vec!["Content-Type: text/html".to_owned()], body.to_owned());
    match (method, host, path) {
        ("GET", "login.bank.test", "/signin") => {
            let (status, mut headers, body) = html(FORM);
            headers.push("Set-Cookie: login_only=1; Path=/; Secure".into());
            (status, headers, body)
        }
        ("GET", "login.bank.test", "/no-password") => html(NO_PASSWORD_FIELD),
        ("GET", "login.bank.test", "/retry") => html(RETRY_FORM),
        ("POST", "login.bank.test", "/retry-post") => {
            ("303 See Other".into(), vec!["Location: https://login.bank.test/retry".into()], String::new())
        }
        ("GET", "login.bank.test", "/away") => html(AWAY),
        ("POST", "login.bank.test", "/post") => (
            "303 See Other".into(),
            vec![
                "Location: https://api.bank.test/overview".into(),
                "Set-Cookie: shared=2; Domain=bank.test; Path=/; Secure".into(),
            ],
            String::new(),
        ),
        ("GET", "api.bank.test", "/overview") => {
            let (status, mut headers, body) = html("<html><body>Signed in</body></html>");
            headers.push("Set-Cookie: api_session=3; Path=/; Secure; HttpOnly".into());
            (status, headers, body)
        }
        _ => ("404 Not Found".into(), Vec::new(), String::new()),
    }
}

fn serve(stream: TcpStream, config: Arc<ServerConfig>, seen: Seen) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let Ok(connection) = rustls::ServerConnection::new(config) else { return };
    let mut tls = rustls::StreamOwned::new(connection, stream);
    let (method, path, host, body) = {
        let mut reader = BufReader::new(&mut tls);
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = first.split_whitespace();
        let (method, path) = (parts.next().unwrap_or("").to_owned(), parts.next().unwrap_or("").to_owned());
        let (mut host, mut length) = (String::new(), 0usize);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                match name.to_ascii_lowercase().as_str() {
                    "host" => host = value.trim().to_owned(),
                    "content-length" => length = value.trim().parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        let mut body = vec![0u8; length.min(64 << 10)];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        (method, path, host, String::from_utf8_lossy(&body).into_owned())
    };
    seen.lock().unwrap().push((method.clone(), host.clone(), path.clone(), body));
    let (status, headers, body) = respond(&method, &host, &path);
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for header in headers {
        head.push_str(&header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = tls.write_all(head.as_bytes());
    let _ = tls.write_all(body.as_bytes());
    let _ = tls.flush();
}

struct TestServer {
    port: u16,
    seen: Seen,
}

fn test_server(authority: &Authority) -> TestServer {
    let config = authority.server();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Seen::default();
    let shared = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (config, seen) = (Arc::clone(&config), Arc::clone(&shared));
            std::thread::spawn(move || serve(stream, config, seen));
        }
    });
    TestServer { port, seen }
}

fn request(page: &str, network: WindowNetwork, timeout_secs: u32) -> WindowRequest {
    WindowRequest {
        texts: WindowTexts {
            title: "Sign In to Test Card".into(),
            cancel: "_Cancel".into(),
            blocked: "Stopped.".into(),
        },
        start: format!("https://login.bank.test{page}"),
        success: "https://api.bank.test/overview".into(),
        fill: Fill {
            page: format!("https://login.bank.test{page}"),
            username: "#user".into(),
            password: "#pass".into(),
        },
        hosts: vec!["api.bank.test".into()],
        login_hosts: vec!["login.bank.test".into()],
        username: Some(USERNAME.into()),
        password: Some(Secret::new(PASSWORD.into())),
        network,
        timeout_secs,
        shown: false,
    }
}

/// The window, started as the app starts it.
fn start(display: &Display, trust: Trust) -> Child {
    let mut environment: Vec<_> = std::env::vars_os().filter(|(name, _)| name != "KONTOFUX_LOG").collect();
    environment.push(("KONTOFUX_LOG".into(), "info".into()));
    let (root, gpu) = (root_entries(), gpu_devices());
    let command = bubblewrap(&Sandbox {
        window: Path::new(WINDOW),
        display,
        environment: &environment,
        root: &root,
        gpu: &gpu,
        trust,
        accessibility: None,
    });
    Command::new(&command.program)
        .args(&command.args)
        .env_clear()
        .envs(command.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Sends `request` and waits (at most `wait`) for the answer; kills the
/// window if none comes. The window's log is printed for a failing test.
fn sign_in(display: &Display, trust: Trust, request: &WindowRequest, wait: Duration) -> Option<WindowReply> {
    sign_in_logged(display, trust, request, wait).0
}

/// [`sign_in`], with the window's log.
fn sign_in_logged(
    display: &Display,
    trust: Trust,
    request: &WindowRequest,
    wait: Duration,
) -> (Option<WindowReply>, String) {
    let mut window = start(display, trust);
    let mut input = window.stdin.take().unwrap();
    input.write_all(&encode_message(request).unwrap()).unwrap();
    let mut output = window.stdout.take().unwrap();
    let mut log = window.stderr.take().unwrap();
    let (sender, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(read_frame(&mut output).ok());
    });
    let reply = answer.recv_timeout(wait).ok().flatten();
    drop(input);
    let started = Instant::now();
    while window.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = window.kill();
    let status = window.wait();
    let mut lines = String::new();
    let _ = log.read_to_string(&mut lines);
    eprintln!("--- the window ended ({status:?}); its log:\n{lines}");
    (reply.map(|frame| decode_message(&frame).unwrap()), lines)
}

fn cookies(reply: &WindowReply) -> HashMap<String, String> {
    match reply {
        WindowReply::SignedIn { cookies, .. } => {
            cookies.as_slice().iter().map(|cookie| (cookie.name.clone(), cookie.domain.clone())).collect()
        }
        WindowReply::Ended { .. } => HashMap::new(),
    }
}

/// Percent-decodes a form value.
fn form_value(body: &str, name: &str) -> Option<String> {
    let value = body.split('&').find_map(|pair| pair.strip_prefix(&format!("{name}=")))?;
    let bytes = value.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                decoded.push(u8::from_str_radix(std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?, 16).ok()?);
                index += 2;
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8(decoded).ok()
}

/// The form is filled in with the values exactly as given (quotes, markup
/// and template syntax stay text), the page's own script submits it, and
/// at the success address the window answers with the cookies of the
/// declared host only: not the sign-in host's own.
#[test]
fn the_window_fills_in_the_form_and_hands_over_only_the_declared_hosts_cookies() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let authority = Authority::new("Kontofux sign-in test authority");
    let server = test_server(&authority);
    let network = WindowNetwork::TestServer { port: server.port, ca: authority.root.clone() };

    let reply = sign_in(&display, Trust::TestServer, &request("/signin", network, 30), Duration::from_secs(60));

    let reply = reply.expect("the window answered");
    assert!(matches!(reply, WindowReply::SignedIn { fields_missing: false, password_worked: true, .. }), "{reply:?}");
    let cookies = cookies(&reply);
    assert_eq!(cookies.get("api_session").map(String::as_str), Some("api.bank.test"));
    assert_eq!(cookies.get("shared").map(String::as_str), Some(".bank.test"));
    assert!(!cookies.contains_key("login_only"), "{cookies:?}");
    let seen = server.seen.lock().unwrap();
    let post = seen.iter().find(|(method, ..)| method == "POST").expect("the form was posted");
    assert_eq!(form_value(&post.3, "user").as_deref(), Some(USERNAME));
    assert_eq!(form_value(&post.3, "pass").as_deref(), Some(PASSWORD));
}

/// The form page loading again after the fill means the site refused what
/// was filled in: the window says the password didn't work, so the app
/// doesn't store it.
#[test]
fn a_form_shown_again_means_the_password_didn_t_work() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let authority = Authority::new("Kontofux sign-in test authority");
    let server = test_server(&authority);
    let network = WindowNetwork::TestServer { port: server.port, ca: authority.root.clone() };

    let reply = sign_in(&display, Trust::TestServer, &request("/retry", network, 30), Duration::from_secs(60));

    let reply = reply.expect("the window answered");
    assert!(matches!(reply, WindowReply::SignedIn { password_worked: false, fields_missing: false, .. }), "{reply:?}");
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.iter().filter(|(method, ..)| method == "POST").count(), 1, "filled and posted once");
}

/// A form page without the declared password field: the user could still
/// sign in by hand (here the page moves on by itself), and the window says
/// the page changed.
#[test]
fn a_missing_field_still_signs_in_and_is_reported() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let authority = Authority::new("Kontofux sign-in test authority");
    let server = test_server(&authority);
    let network = WindowNetwork::TestServer { port: server.port, ca: authority.root.clone() };

    let reply = sign_in(&display, Trust::TestServer, &request("/no-password", network, 30), Duration::from_secs(60));

    let reply = reply.expect("the window answered");
    assert!(matches!(reply, WindowReply::SignedIn { fields_missing: true, .. }), "{reply:?}");
}

/// A page that leaves the declared hosts stays where it is, and its
/// resources elsewhere are never requested; the sign-in then times out.
#[test]
fn the_page_cant_leave_the_declared_hosts() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let authority = Authority::new("Kontofux sign-in test authority");
    let server = test_server(&authority);
    let network = WindowNetwork::TestServer { port: server.port, ca: authority.root.clone() };

    let (reply, log) =
        sign_in_logged(&display, Trust::TestServer, &request("/away", network, 8), Duration::from_secs(40));

    // (That page has no form either.)
    let reply = reply.expect("the window answered");
    assert_eq!(reply, WindowReply::Ended { end: WindowEnd::TimedOut, fields_missing: true });
    // The navigation policy stopped both (a data: page never reaches the
    // proxy).
    assert!(log.contains("stopped a page outside the sign-in: evil.test"), "{log}");
    assert!(log.contains("stopped a page outside the sign-in: (data address)"), "{log}");
    let seen = server.seen.lock().unwrap();
    assert!(seen.iter().all(|(_, host, ..)| HOSTS.contains(&host.as_str())), "{seen:?}");
    assert!(seen.iter().any(|(_, _, path, _)| path == "/away"));
}

/// A server whose certificate another authority signed ends the sign-in:
/// there is no "proceed anyway".
#[test]
fn a_certificate_error_ends_the_sign_in() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let (trusted, other) = (Authority::new("Trusted"), Authority::new("Other"));
    let server = test_server(&other);
    let network = WindowNetwork::TestServer { port: server.port, ca: trusted.root.clone() };

    let reply = sign_in(&display, Trust::TestServer, &request("/signin", network, 30), Duration::from_secs(60));

    assert_eq!(reply, Some(WindowReply::Ended { end: WindowEnd::Refused, fields_missing: false }));
    assert!(server.seen.lock().unwrap().is_empty(), "nothing was sent over the untrusted connection");
}

/// Dev mode's demo page: served by the window itself, its fields found;
/// nobody presses its button here, so the sign-in times out.
#[test]
fn the_demo_page_is_served_by_the_window_itself() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let mut request = request("/signin", WindowNetwork::Demo, 8);
    request.hosts = vec!["card.demo.invalid".into()];
    request.login_hosts = vec!["login.demo.invalid".into()];
    request.start = "https://login.demo.invalid/signin".into();
    request.success = "https://card.demo.invalid/overview".into();
    request.fill = Fill { page: request.start.clone(), username: "#username".into(), password: "#password".into() };

    let reply = sign_in(&display, Trust::System, &request, Duration::from_secs(40));

    assert_eq!(reply, Some(WindowReply::Ended { end: WindowEnd::TimedOut, fields_missing: false }));
}

/// The app going away (its end of standard input closed) ends the window
/// without an answer.
#[test]
fn the_window_ends_with_the_app() {
    let Some(display) = usable_display() else { return };
    let _one = one_at_a_time();
    let mut window = start(&display, Trust::System);
    let mut input = window.stdin.take().unwrap();
    let request = {
        let mut request = request("/signin", WindowNetwork::Demo, 60);
        request.hosts = vec!["card.demo.invalid".into()];
        request.login_hosts = vec!["login.demo.invalid".into()];
        request.start = "https://login.demo.invalid/signin".into();
        request.success = "https://card.demo.invalid/overview".into();
        request.fill.page = request.start.clone();
        request
    };
    input.write_all(&encode_message(&request).unwrap()).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    drop(input);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = window.try_wait().unwrap() {
            break Some(status);
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = window.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut output = Vec::new();
    let _ = window.stdout.take().unwrap().read_to_end(&mut output);
    let _ = window.wait();
    assert!(status.is_some(), "the window didn't end");
    assert!(output.is_empty(), "no answer");
}
