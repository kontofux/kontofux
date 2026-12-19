/* demo.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Dev mode's demo login page, which the window serves itself on loopback
//! for the demo website plugin (`kontofux --dev`): no website is visited.
//!
//! The proxy sends every declared host here. The page is served over TLS
//! with a certificate made for this one run, which only this window's web
//! view trusts (pinned for the declared hosts). Any user name and password
//! sign in: the form is posted, answered with a redirect to the login's
//! success address, and that page sets the session cookie.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use kontofux_banking::sign_in::{https_host, WindowRequest};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;

use crate::pem;

/// Where the demo form is posted.
const POST_PATH: &str = "/kontofux-demo-sign-in";
/// Most connections served at once.
const MAX_CONNECTIONS: usize = 16;
/// Longest request (head and body) read.
const MAX_REQUEST_LEN: usize = 16 << 10;

/// The addresses of the demo login, from the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pages {
    /// The host and path of the form (the login's start and fill page).
    pub form: Vec<(String, String)>,
    /// The host and path of the success page, and its whole address.
    pub success: (String, String),
    pub success_url: String,
}

/// The host and path of an https address (no query).
fn host_and_path(url: &str) -> Option<(String, String)> {
    let host = https_host(url)?;
    let rest = url.strip_prefix("https://")?;
    let path = rest.find('/').map_or("/", |start| &rest[start..]);
    let path = path.split(['?', '#']).next().unwrap_or("/");
    Some((host.to_owned(), path.to_owned()))
}

impl Pages {
    pub fn of(request: &WindowRequest) -> Option<Self> {
        let form = [&request.start, &request.fill.page].iter().filter_map(|url| host_and_path(url)).collect();
        let success = host_and_path(&request.success)?;
        Some(Pages { form, success, success_url: request.success.clone() })
    }
}

/// A response of the demo page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

const FORM: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>Demo Bank: Sign In</title>
<style>body{font-family:sans-serif;max-width:24rem;margin:3rem auto;padding:0 1rem}
label,input,button{display:block;width:100%;margin:.4rem 0;font-size:1rem}
input,button{padding:.5rem;box-sizing:border-box}p{color:#555}</style></head>
<body><h1>Demo Bank</h1>
<p>This is Kontofux's demo login page (dev mode). Nothing leaves this computer: any user name and password sign in.</p>
<form method="post" action="/kontofux-demo-sign-in">
<label for="username">User name</label><input id="username" name="username" autocomplete="username">
<label for="password">Password</label><input id="password" name="password" type="password" autocomplete="current-password">
<button type="submit">Sign In</button></form></body></html>
"#;

const SIGNED_IN: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Demo Bank</title></head>
<body><h1>Demo Bank</h1><p>Signed in.</p></body></html>
"#;

/// The demo page's answer to `method` `path` on `host`; `session` is the
/// value of the session cookie the success page sets.
pub fn respond(pages: &Pages, method: &str, host: &str, path: &str, session: &str) -> Response {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let html = vec![("Content-Type", "text/html; charset=utf-8".to_owned())];
    let is_form = pages.form.iter().any(|(form_host, form_path)| form_host == host && form_path == path);
    match method {
        "GET" if is_form => Response { status: "200 OK", headers: html, body: FORM.to_owned() },
        "POST" if path == POST_PATH && pages.form.iter().any(|(form_host, _)| form_host == host) => Response {
            status: "303 See Other",
            headers: vec![("Location", pages.success_url.clone())],
            body: String::new(),
        },
        "GET" if (host, path) == (pages.success.0.as_str(), pages.success.1.as_str()) => {
            let mut headers = html;
            headers.push(("Set-Cookie", format!("demo_session={session}; Path=/; Secure; HttpOnly; SameSite=Lax")));
            Response { status: "200 OK", headers, body: SIGNED_IN.to_owned() }
        }
        _ => Response { status: "404 Not Found", headers: Vec::new(), body: String::new() },
    }
}

/// The demo page's server, bound before the window restricts itself.
pub struct DemoServer {
    listener: TcpListener,
    config: Arc<ServerConfig>,
    pages: Pages,
    /// The certificate (PEM) the web view pins for the declared hosts.
    pub certificate: String,
}

impl DemoServer {
    /// A server for `request`'s login on a loopback port, with a
    /// certificate for its declared hosts made now.
    pub fn bind(request: &WindowRequest) -> Result<Self, String> {
        let pages = Pages::of(request).ok_or("the demo login has no valid addresses")?;
        let names: Vec<String> = request.hosts.iter().chain(&request.login_hosts).cloned().collect();
        let made =
            rcgen::generate_simple_self_signed(names).map_err(|e| format!("can't make the demo certificate: {e}"))?;
        let der = made.cert.der().to_vec();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .and_then(|builder| builder.with_no_client_auth().with_single_cert(vec![der.clone().into()], key))
            .map_err(|e| format!("can't set up the demo page's TLS: {e}"))?;
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("can't serve the demo page: {e}"))?;
        Ok(DemoServer { listener, config: Arc::new(config), pages, certificate: pem("CERTIFICATE", &der) })
    }

    pub fn port(&self) -> io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    /// Serves until the process ends, each connection in a thread of its
    /// own (in this thread's Landlock domain and seccomp filter).
    pub fn serve(self) {
        let session = format!("{:016x}", RandomState::new().build_hasher().finish());
        let (pages, open) = (Arc::new(self.pages), Arc::new(AtomicUsize::new(0)));
        for stream in crate::duplex::connections(&self.listener) {
            if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                open.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let (config, pages, session, closed) =
                (Arc::clone(&self.config), Arc::clone(&pages), session.clone(), Arc::clone(&open));
            let started = std::thread::Builder::new().name("sign-in-demo".into()).spawn(move || {
                serve_one(stream, config, &pages, &session);
                closed.fetch_sub(1, Ordering::SeqCst);
            });
            if started.is_err() {
                open.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

fn serve_one(stream: TcpStream, config: Arc<ServerConfig>, pages: &Pages, session: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(connection) = rustls::ServerConnection::new(config) else { return };
    let mut tls = rustls::StreamOwned::new(connection, stream);
    let Some((method, path, host)) = read_request(&mut tls) else { return };
    let response = respond(pages, &method, &host, &path, session);
    let mut head =
        format!("HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n", response.status, response.body.len());
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = tls.write_all(head.as_bytes());
    let _ = tls.write_all(response.body.as_bytes());
    let _ = tls.flush();
    tls.conn.send_close_notify();
    let _ = tls.flush();
}

/// The method, path and host of one request (its body is read and
/// dropped: the demo signs in with anything).
fn read_request(stream: &mut impl Read) -> Option<(String, String, String)> {
    let mut reader = BufReader::new(stream.take(MAX_REQUEST_LEN as u64));
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut parts = first.split_whitespace();
    let (method, path) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let (mut host, mut length) = (String::new(), 0usize);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "host" => host = value.trim().trim_end_matches(":443").to_owned(),
                "content-length" => length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    let mut body = vec![0u8; length.min(MAX_REQUEST_LEN)];
    reader.read_exact(&mut body).ok()?;
    Some((method, path, host))
}

#[cfg(test)]
mod tests;
