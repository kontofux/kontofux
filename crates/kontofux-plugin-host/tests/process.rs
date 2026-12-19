/* process.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The built host binary, driven like the app drives it: over pipes, with
//! an environment of only what the app passes, without network.

mod common;

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use kontofux_banking::framing::{self, read_frame, read_message, write_message};
use kontofux_banking::log_forward::parse_record;
use kontofux_banking::protocol::{
    ClientMessage, Handshake, HandshakeReply, RequestId, ServiceMessage, PROTOCOL_VERSION,
};
use kontofux_banking::sandbox::{Protection, SandboxReport};
use kontofux_banking::{BankErrorKind, ClientInfo, Request, Response, SetupRequest, SetupResponse};
use kontofux_model::plugin::PluginSetting;
use kontofux_model::{ConnectionKind, PluginId, PluginKind, PluginLogin, PluginSettings};

use common::{code, guest, plugin_id, signer};

const HOST: &str = env!("CARGO_BIN_EXE_kontofux-plugin-host");
const LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

fn spawn(args: &[&str], env: &[(&str, &str)]) -> Child {
    let version = PROTOCOL_VERSION.to_string();
    Command::new(HOST)
        .arg("--protocol")
        .arg(&version)
        .args(args)
        .env_clear()
        .env("KONTOFUX_LOG", "debug")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the host binary starts")
}

fn handshake(stdin: &mut ChildStdin, stdout: &mut ChildStdout) {
    let frame = framing::frame_bytes(&Handshake { version: PROTOCOL_VERSION }.encode()).unwrap();
    stdin.write_all(&frame).unwrap();
    let reply = HandshakeReply::decode(&read_frame(stdout).unwrap()).unwrap();
    assert!(reply.accepted);
}

/// Waits for the host; its exit code and log lines.
fn finish(mut child: Child) -> (i32, Vec<String>) {
    drop(child.stdin.take());
    let mut log = String::new();
    child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    let status = child.wait().unwrap();
    (status.code().expect("exited normally"), log.lines().map(str::to_owned).collect())
}

fn create(plugin: &PluginId, scenario: &str) -> Request {
    let settings = PluginSettings::new([PluginSetting { key: "scenario".into(), value: scenario.into() }]).unwrap();
    let kind = ConnectionKind::Plugin(PluginLogin { plugin: plugin.clone(), signer: signer(), settings });
    Request::Setup(SetupRequest::CreateLogin { name: "Test".into(), kind, login: Some(LOGIN.into()) })
}

/// Runs `request` to its response, skipping what comes before it.
fn run(
    stdin: &mut ChildStdin,
    stdout: &mut ChildStdout,
    id: u64,
    request: Request,
) -> Result<Response, kontofux_banking::BankError> {
    let message = ClientMessage::Request {
        id: RequestId(id),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request,
    };
    write_message(stdin, &message).unwrap();
    loop {
        match read_message(stdout).unwrap() {
            ServiceMessage::Response { outcome, .. } => return outcome,
            ServiceMessage::Event { .. } | ServiceMessage::State { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// The host loads the plugin, says so in `Ready` with a full sandbox, and
/// serves its request.
#[test]
fn the_host_runs_its_plugin_sandboxed() {
    let mut child = spawn(&["--demo"], &[]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout);
    let plugin = code(PluginKind::Aggregator, guest(false));
    let expected = plugin.loaded();
    write_message(&mut stdin, &ClientMessage::LoadPlugin(plugin)).unwrap();
    let ServiceMessage::Ready { backend, sandbox, plugin } = read_message(&mut stdout).unwrap() else {
        panic!("not ready")
    };
    assert_eq!(backend, plugin_id().backend_id());
    assert_eq!(plugin, Some(expected));
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(sandbox.protection(), Protection::Full, "{sandbox}");
    }
    if let SandboxReport::Applied { seccomp: Some(seccomp), .. } = &sandbox {
        assert!(seccomp.unix_sockets_for.is_empty(), "dev mode without a test server: no network at all");
    }
    let response = run(&mut stdin, &mut stdout, 1, create(&plugin_id(), "ok")).unwrap();
    assert!(matches!(response, Response::Setup(SetupResponse::Login(ref login)) if login.backend_ref == LOGIN));
    // The plugin's file system access, had it any, would end here: the
    // host itself can't read the user's files any more.
    let detail = run(&mut stdin, &mut stdout, 2, create(&plugin_id(), "env")).unwrap_err().detail;
    assert!(detail.ends_with(" en"), "no locale passed: {detail}");
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:?}");
    assert!(log.iter().all(|line| parse_record(line).is_some()), "{log:?}");
}

/// Outside dev mode a test server is never used: the host refuses to run.
#[test]
fn a_test_server_outside_dev_mode_is_refused() {
    for env in [
        &[("KONTOFUX_PLUGIN_TEST_SERVER", "127.0.0.1:4443")][..],
        &[("KONTOFUX_PLUGIN_TEST_CA", "/tmp/ca.der")],
        &[("SSL_CERT_FILE", "/tmp/roots.pem")],
    ] {
        let child = spawn(&[], env);
        let (code, log) = finish(child);
        assert_eq!(code, 3, "{env:?}: {log:?}");
    }
    // In dev mode, a test server that isn't this machine is refused too.
    let child =
        spawn(&["--demo"], &[("KONTOFUX_PLUGIN_TEST_SERVER", "93.184.215.14:443"), ("KONTOFUX_PLUGIN_TEST_CA", "/x")]);
    assert_eq!(finish(child).0, 3);
}

/// Demo plugins and unsigned ones run only in dev mode.
#[test]
fn demo_and_unsigned_plugins_run_only_in_dev_mode() {
    let demo = kontofux_banking::plugin::PluginCode {
        plugin: PluginId::new("demo-card").unwrap(),
        ..code(PluginKind::Aggregator, guest(false))
    };
    let unsigned = kontofux_banking::plugin::PluginCode {
        signer: kontofux_model::SignerId::from_bytes([0; 32]),
        ..code(PluginKind::Aggregator, guest(false))
    };
    for plugin in [demo, unsigned] {
        let mut child = spawn(&[], &[]);
        let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        handshake(&mut stdin, &mut stdout);
        write_message(&mut stdin, &ClientMessage::LoadPlugin(plugin)).unwrap();
        assert!(read_frame(&mut stdout).is_err(), "never ready");
        drop(stdin);
        let (code, log) = finish(child);
        assert_eq!(code, 4, "{log:?}");
    }
}

/// An offline operation's host reaches nothing, whatever its plugin asks.
#[test]
fn an_offline_host_reaches_nothing() {
    let mut child = spawn(&["--offline"], &[]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout);
    write_message(&mut stdin, &ClientMessage::LoadPlugin(code(PluginKind::Aggregator, guest(false)))).unwrap();
    let ServiceMessage::Ready { sandbox, .. } = read_message(&mut stdout).unwrap() else { panic!("not ready") };
    if let SandboxReport::Applied { landlock: Some(landlock), .. } = &sandbox {
        assert!(landlock.network || landlock.abi < 4, "TCP restricted where the kernel can");
    }
    let settings = PluginSettings::new([
        PluginSetting { key: "scenario".into(), value: "http".into() },
        PluginSetting { key: "url".into(), value: "https://api.example.com/ok".into() },
    ])
    .unwrap();
    let kind = ConnectionKind::Plugin(PluginLogin { plugin: plugin_id(), signer: signer(), settings });
    let request = Request::Setup(SetupRequest::CreateLogin { name: "Test".into(), kind, login: Some(LOGIN.into()) });
    let error = run(&mut stdin, &mut stdout, 1, request).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::Backend);
    assert!(error.detail.contains("HttpError::Refused"), "{error:?}");
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    assert_eq!(finish(child).0, 0);
}
