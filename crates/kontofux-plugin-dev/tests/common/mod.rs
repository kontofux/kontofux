/* common/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the runner's tests share: the template plugin built for
//! `wasm32-wasip2` (once per test program, into cargo's temporary
//! directory), throwaway directories with a made-up home, the runner
//! started with them, and a loopback HTTPS server of the template's
//! made-up API. Nothing reaches the network.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, OnceLock};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;

pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

pub fn template_manifest() -> PathBuf {
    repository().join("plugins/template/manifest.toml")
}

pub fn template_fixtures() -> PathBuf {
    repository().join("plugins/template/tests/fixtures")
}

/// The template plugin's component.
pub fn template() -> PathBuf {
    static BUILT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    BUILT.get_or_init(build_template).clone().unwrap_or_else(|e| panic!("{e}"))
}

fn build_template() -> Result<PathBuf, String> {
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plugins");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "build",
            "--release",
            "--locked",
            "--target",
            "wasm32-wasip2",
            "-p",
            "kontofux-plugin-template",
            "--manifest-path",
        ])
        .arg(repository().join("plugins/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .output()
        .map_err(|e| format!("can't run cargo: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "building the template plugin failed (is the wasm32-wasip2 target installed?):\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(target.join("wasm32-wasip2/release/kontofux_plugin_template.wasm"))
}

/// A throwaway directory with a made-up home in it, removed when dropped.
pub struct Scratch {
    pub root: PathBuf,
}

impl Scratch {
    pub fn new(label: &str) -> Self {
        let mut random = [0u8; 8];
        getrandom_fill(&mut random);
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("plugin-dev-{label}-{:016x}", u64::from_le_bytes(random)));
        std::fs::create_dir_all(root.join("home")).unwrap();
        Self { root }
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn getrandom_fill(bytes: &mut [u8]) {
    let mut file = std::fs::File::open("/dev/urandom").unwrap();
    file.read_exact(bytes).unwrap();
}

/// Runs the runner with `args` under the scratch's home, `input` on its
/// standard input.
pub fn runner(scratch: &Scratch, args: &[&std::ffi::OsStr], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kontofux-plugin-dev"))
        .args(args)
        .env_clear()
        .env("HOME", scratch.home())
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A runner that ends without reading its input (refused arguments, no
    // terminal to ask on) closes the pipe: what it printed is the result.
    if let Err(e) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
    }
    child.wait_with_output().unwrap()
}

pub fn text(output: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}\n--- stderr\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A certificate authority made up for one test run, and a server
/// certificate of `api.example.com` from it.
pub struct Authority {
    pub root: Vec<u8>,
    pub server: Arc<ServerConfig>,
}

impl Authority {
    pub fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.distinguished_name.push(DnType::CommonName, "Kontofux plugin-dev test authority");
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let root = params.self_signed(&key).unwrap().der().to_vec();
        let issuer = Issuer::new(params, key);
        let server_key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec!["api.example.com".to_owned()])
            .unwrap()
            .signed_by(&server_key, &issuer)
            .unwrap();
        let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));
        let server = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], server_key)
            .unwrap();
        Self { root, server: Arc::new(server) }
    }
}

/// The template's made-up API on loopback, answering with data that looks
/// personal (a real-format IBAN, names, an e-mail address), for the
/// scrubbing to take out. Serves until the test program ends.
pub struct ApiServer {
    pub address: SocketAddr,
    pub ca: Vec<u8>,
}

/// What the server says (the made-up "personal" data the recording must
/// scrub).
pub const OWNER_IBAN: &str = "DE89370400440532013000";
pub const PAYEE: &str = "Erika Mustermann";
pub const API_KEY: &str = "sk-made-up-0123456789";

impl ApiServer {
    pub fn start() -> Self {
        let authority = Authority::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let config = Arc::clone(&authority.server);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let config = Arc::clone(&config);
                std::thread::spawn(move || serve(stream, config));
            }
        });
        Self { address, ca: authority.root }
    }
}

fn serve(stream: TcpStream, config: Arc<ServerConfig>) {
    let Ok(connection) = rustls::ServerConnection::new(config) else { return };
    let mut tls = rustls::StreamOwned::new(connection, stream);
    let mut reader = BufReader::new(&mut tls);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line == "\r\n" {
            break;
        }
        head.push(line.trim_end().to_owned());
    }
    let length = head
        .iter()
        .find_map(|line| {
            line.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let target = head.first().and_then(|line| line.split(' ').nth(1)).unwrap_or("/").to_owned();
    let path = target.split('?').next().unwrap_or("/");
    let body = String::from_utf8_lossy(&body);
    let (status, answer) = match path {
        "/v1/session" if body.contains(API_KEY) => {
            ("200 OK", r#"{"token": "tok-live-77", "consent_until": "2027-06-30"}"#.to_owned())
        }
        "/v1/session" => ("401 Unauthorized", String::new()),
        "/v1/accounts" => (
            "200 OK",
            format!(
                r#"{{"accounts": [{{"id": "acc-9", "iban": "{OWNER_IBAN}", "name": "Giro of {PAYEE}", "currency": "EUR", "type": "checking"}}]}}"#
            ),
        ),
        "/v1/accounts/acc-9/balance" => {
            ("200 OK", r#"{"booked": "42.00", "available": null, "currency": "EUR", "date": "2026-12-19"}"#.to_owned())
        }
        "/v1/accounts/acc-9/transactions" => (
            "200 OK",
            format!(
                r#"{{"transactions": [{{"id": "t-1", "booked": "2026-12-10", "amount": "-20.00", "currency": "EUR", "pending": false, "counterparty": "{PAYEE}", "counterparty_iban": "{OWNER_IBAN}", "purpose": "Thanks"}}], "next_page": null}}"#
            ),
        ),
        _ => ("404 Not Found", String::new()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nSet-Cookie: sid=live-session; Path=/; Secure\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = tls.write_all(response.as_bytes());
    let _ = tls.flush();
}
