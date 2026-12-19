/* common/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the host's tests share: the test plugin (built from `tests/guest`
//! for `wasm32-wasip2`, once per test program, into cargo's temporary
//! directory), its grant, and a loopback HTTPS server with certificates
//! made up per run. Nothing reaches the network.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use kontofux_banking::plugin::{PluginCode, PluginGrant, PluginLink};
use kontofux_model::{PluginCredentials, PluginId, PluginKind, PluginVersion, SignerId};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;

/// The hosts the test plugin is granted.
pub const HOSTS: [&str; 2] = ["api.example.com", "login.example.com"];

/// The test plugin, built with or without its `filesystem` feature.
pub fn guest(filesystem: bool) -> Vec<u8> {
    static PLAIN: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
    static FILESYSTEM: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
    let cell = if filesystem { &FILESYSTEM } else { &PLAIN };
    cell.get_or_init(|| build_guest(filesystem)).clone().unwrap_or_else(|e| panic!("{e}"))
}

fn build_guest(filesystem: bool) -> Result<Vec<u8>, String> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/guest/Cargo.toml");
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plugin-test-guest").join(if filesystem {
        "filesystem"
    } else {
        "plain"
    });
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .args(["build", "--release", "--locked", "--target", "wasm32-wasip2", "--manifest-path"])
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    if filesystem {
        command.args(["--features", "filesystem"]);
    }
    let output = command.output().map_err(|e| format!("can't run cargo: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "building the test plugin failed (is the wasm32-wasip2 target installed? \
             `rustup target add wasm32-wasip2`):\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let wasm = target.join("wasm32-wasip2/release/kontofux_plugin_host_test_guest.wasm");
    std::fs::read(&wasm).map_err(|e| format!("{}: {e}", wasm.display()))
}

/// An in-tree plugin of the plugin kit's workspace (`plugins/`), built
/// for `wasm32-wasip2` once per test program.
/// The in-tree plugins built so far, by package.
type Built = Mutex<Vec<(&'static str, Vec<u8>)>>;

pub fn in_tree_plugin(package: &'static str) -> Vec<u8> {
    static BUILT: OnceLock<Built> = OnceLock::new();
    let built = BUILT.get_or_init(Mutex::default);
    let mut built = built.lock().unwrap();
    if let Some((_, wasm)) = built.iter().find(|(name, _)| *name == package) {
        return wasm.clone();
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/Cargo.toml");
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plugins");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["build", "--release", "--locked", "--target", "wasm32-wasip2", "-p", package, "--manifest-path"])
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .output()
        .expect("cargo runs");
    assert!(output.status.success(), "building {package} failed:\n{}", String::from_utf8_lossy(&output.stderr));
    let wasm = target.join("wasm32-wasip2/release").join(format!("{}.wasm", package.replace('-', "_")));
    let wasm = std::fs::read(&wasm).unwrap_or_else(|e| panic!("{}: {e}", wasm.display()));
    built.push((package, wasm.clone()));
    wasm
}

pub fn plugin_id() -> PluginId {
    PluginId::new("test").unwrap()
}

pub fn signer() -> SignerId {
    SignerId::from_bytes([7; 32])
}

pub fn grant(kind: PluginKind) -> PluginGrant {
    match kind {
        PluginKind::Aggregator => PluginGrant {
            kind,
            hosts: HOSTS.iter().map(|host| (*host).to_owned()).collect(),
            credentials: PluginCredentials::CredentialBundle,
            logins: vec![],
            links: vec![PluginLink::Renew],
        },
        PluginKind::Website => PluginGrant {
            kind,
            hosts: HOSTS.iter().map(|host| (*host).to_owned()).collect(),
            credentials: PluginCredentials::Password,
            logins: vec!["main".into()],
            links: vec![],
        },
    }
}

pub fn code(kind: PluginKind, wasm: Vec<u8>) -> PluginCode {
    PluginCode {
        plugin: plugin_id(),
        signer: signer(),
        version: PluginVersion { major: 1, minor: 0, patch: 0 },
        api: kontofux_banking::plugin::PLUGIN_API,
        grant: grant(kind),
        code: wasm,
    }
}

/// A certificate authority made up for one test run.
pub struct Authority {
    root: Vec<u8>,
    issuer: Issuer<'static, KeyPair>,
}

impl Authority {
    pub fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.distinguished_name.push(DnType::CommonName, "Kontofux plugin test authority");
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let root = params.self_signed(&key).unwrap().der().to_vec();
        Self { root, issuer: Issuer::new(params, key) }
    }

    /// The root, DER.
    pub fn root(&self) -> Vec<u8> {
        self.root.clone()
    }

    fn server(&self, names: &[&str]) -> Arc<ServerConfig> {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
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

/// What the test server got: each request's first line and headers.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub requests: Arc<Mutex<Vec<String>>>,
    pub connections: Arc<AtomicU32>,
}

/// A loopback HTTPS server for the granted hosts, answering by path:
/// `/ok` → 200 `hello`, `/slow` → the same after 300 ms, `/big` → a body of 17 MiB, `/redirect` → 302 to
/// another host, `/headers` → the request's headers. Serves until the test
/// program ends.
pub struct TestServer {
    pub address: SocketAddr,
    pub authority: Authority,
    pub seen: Seen,
}

impl TestServer {
    pub fn start() -> Self {
        let authority = Authority::new();
        let config = authority.server(&HOSTS);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Seen::default();
        let shared = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (config, seen) = (Arc::clone(&config), shared.clone());
                std::thread::spawn(move || serve(stream, config, &seen));
            }
        });
        Self { address, authority, seen }
    }
}

fn serve(stream: TcpStream, config: Arc<ServerConfig>, seen: &Seen) {
    seen.connections.fetch_add(1, Ordering::SeqCst);
    let Ok(connection) = rustls::ServerConnection::new(config) else { return };
    let mut tls = rustls::StreamOwned::new(connection, stream);
    let mut head = Vec::new();
    {
        let mut reader = BufReader::new(&mut tls);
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
    }
    let path = head.first().and_then(|line| line.split(' ').nth(1)).unwrap_or("/").to_owned();
    seen.requests.lock().unwrap().push(head.join("\n"));
    let respond =
        |tls: &mut rustls::StreamOwned<rustls::ServerConnection, TcpStream>, status: &str, extra: &str, body: &[u8]| {
            let head =
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len());
            let _ = tls.write_all(head.as_bytes());
            let _ = tls.write_all(body);
            let _ = tls.flush();
        };
    match path.as_str() {
        "/ok" => respond(&mut tls, "200 OK", "", b"hello"),
        "/slow" => {
            std::thread::sleep(std::time::Duration::from_millis(300));
            respond(&mut tls, "200 OK", "", b"slow")
        }
        "/big" => {
            let len = 17 << 20;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
            let _ = tls.write_all(head.as_bytes());
            let chunk = vec![b'x'; 1 << 20];
            for _ in 0..17 {
                if tls.write_all(&chunk).is_err() {
                    return;
                }
            }
        }
        "/redirect" => respond(&mut tls, "302 Found", "Location: https://evil.example.com/\r\n", b""),
        "/headers" => {
            let body = head[1..].join("\n");
            respond(&mut tls, "200 OK", "", body.as_bytes())
        }
        _ => respond(&mut tls, "404 Not Found", "", b""),
    }
    let mut rest = [0u8; 1];
    let _ = tls.read(&mut rest);
}
