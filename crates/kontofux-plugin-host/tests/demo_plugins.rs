/* demo_plugins.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Dev mode's demo plugins (`plugins/demo-*`) in the built host binary:
//! they run with `--demo` (offline, as in dev mode without a test server),
//! and the host refuses them without it, whatever the app sends.

mod common;

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use kontofux_banking::framing::{self, read_frame, read_message, write_message};
use kontofux_banking::plugin::{PluginCode, PluginGrant, PluginLink};
use kontofux_banking::protocol::{
    ClientMessage, Handshake, HandshakeReply, RequestId, ServiceMessage, PROTOCOL_VERSION,
};
use kontofux_banking::sandbox::Protection;
use kontofux_banking::{
    Answer, ClientInfo, ConnectionRef, Prompt, Request, Response, SetupRequest, SetupResponse, SignInAnswer,
    SignInPrompt,
};
use kontofux_model::plugin::PluginSetting;
use kontofux_model::{
    BackendState, ConnectionKind, PluginCredentials, PluginId, PluginKind, PluginLogin, PluginSettings, PluginVersion,
    SignerId, Timestamp,
};

use common::in_tree_plugin;

const HOST: &str = env!("CARGO_BIN_EXE_kontofux-plugin-host");
const LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";
/// Demo plugins are never signed.
const UNSIGNED: SignerId = SignerId::from_bytes([0; 32]);

fn spawn(args: &[&str]) -> Child {
    Command::new(HOST)
        .env("KONTOFUX_LOG", "debug")
        .arg("--protocol")
        .arg(PROTOCOL_VERSION.to_string())
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the host binary starts")
}

fn handshake(stdin: &mut ChildStdin, stdout: &mut ChildStdout) {
    let frame = framing::frame_bytes(&Handshake { version: PROTOCOL_VERSION }.encode()).unwrap();
    stdin.write_all(&frame).unwrap();
    assert!(HandshakeReply::decode(&read_frame(stdout).unwrap()).unwrap().accepted);
}

fn finish(mut child: Child) -> i32 {
    drop(child.stdin.take());
    let mut log = String::new();
    child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    child.wait().unwrap().code().expect("exited normally")
}

/// The demo website plugin as its manifest declares it.
fn website() -> PluginCode {
    PluginCode {
        plugin: PluginId::new("demo-website").unwrap(),
        signer: UNSIGNED,
        version: PluginVersion { major: 0, minor: 1, patch: 0 },
        api: kontofux_banking::plugin::PLUGIN_API,
        grant: PluginGrant {
            kind: PluginKind::Website,
            hosts: vec!["card.demo.invalid".into()],
            credentials: PluginCredentials::Password,
            logins: vec!["main".into()],
            links: vec![PluginLink::Help],
        },
        code: in_tree_plugin("kontofux-plugin-demo-website"),
    }
}

/// The demo aggregator as its manifest declares it.
fn aggregator() -> PluginCode {
    PluginCode {
        plugin: PluginId::new("demo-aggregator").unwrap(),
        signer: UNSIGNED,
        version: PluginVersion { major: 0, minor: 1, patch: 0 },
        api: kontofux_banking::plugin::PLUGIN_API,
        grant: PluginGrant {
            kind: PluginKind::Aggregator,
            hosts: vec!["openbanking.demo.invalid".into()],
            credentials: PluginCredentials::CredentialBundle,
            logins: vec![],
            links: vec![PluginLink::Renew, PluginLink::Revoke],
        },
        code: in_tree_plugin("kontofux-plugin-demo-aggregator"),
    }
}

fn kind(plugin: &PluginCode, settings: &[(&str, &str)]) -> ConnectionKind {
    let settings =
        PluginSettings::new(settings.iter().map(|(k, v)| PluginSetting { key: (*k).into(), value: (*v).into() }))
            .unwrap();
    ConnectionKind::Plugin(PluginLogin { plugin: plugin.plugin.clone(), signer: UNSIGNED, settings })
}

/// The app's answer to the demo website's sign-in: the session cookie the
/// sign-in window's demo page sets.
fn signed_in() -> Answer {
    let cookie = kontofux_banking::sign_in::Cookie {
        name: "demo_session".into(),
        value: "0123456789abcdef".into(),
        domain: "card.demo.invalid".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    };
    let hosts = ["card.demo.invalid".to_owned()];
    Answer::SignIn(SignInAnswer::SignedIn(kontofux_banking::sign_in::Cookies::for_hosts(vec![cookie], &hosts).unwrap()))
}

/// Runs `request` (the `id`th) to its response; a sign-in is answered as
/// the app's sign-in window would.
fn request(
    stdin: &mut ChildStdin,
    stdout: &mut ChildStdout,
    id: u64,
    state: Option<BackendState>,
    request: Request,
) -> Response {
    let message =
        ClientMessage::Request { id: RequestId(id), state, settled: vec![], client: ClientInfo::default(), request };
    write_message(stdin, &message).unwrap();
    loop {
        match read_message(stdout).unwrap() {
            ServiceMessage::Response { outcome, .. } => return outcome.unwrap(),
            ServiceMessage::State { .. } | ServiceMessage::Event { .. } => {}
            ServiceMessage::Prompt { prompt, body: Prompt::SignIn(SignInPrompt { login }), .. } if login == "main" => {
                write_message(stdin, &ClientMessage::Answer { prompt, answer: signed_in() }).unwrap();
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// Starts the host in dev mode, offline, with `plugin` loaded.
fn demo_host(plugin: PluginCode) -> (Child, ChildStdin, ChildStdout) {
    let mut child = spawn(&["--demo", "--offline"]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout);
    write_message(&mut stdin, &ClientMessage::LoadPlugin(plugin)).unwrap();
    let ServiceMessage::Ready { sandbox, plugin, .. } = read_message(&mut stdout).unwrap() else { panic!("not ready") };
    assert!(plugin.is_some());
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(sandbox.protection(), Protection::Full, "{sandbox}");
    }
    (child, stdin, stdout)
}

#[test]
fn the_demo_website_signs_in_and_reads_its_card_in_dev_mode() {
    let plugin = website();
    let kind = kind(&plugin, &[("username", "demo")]);
    let (child, mut stdin, mut stdout) = demo_host(plugin);
    let create = Request::Setup(SetupRequest::CreateLogin {
        name: "Demo".into(),
        kind: kind.clone(),
        login: Some(LOGIN.into()),
    });
    let Response::Setup(SetupResponse::Login(login)) = request(&mut stdin, &mut stdout, 1, None, create) else {
        panic!()
    };
    assert_eq!(login.backend_ref, LOGIN);
    let refresh = Request::Setup(SetupRequest::RefreshAccounts {
        connection: ConnectionRef { kind, backend_ref: Some(LOGIN.into()) },
    });
    let Response::Setup(SetupResponse::Accounts(accounts)) = request(&mut stdin, &mut stdout, 2, None, refresh) else {
        panic!()
    };
    assert_eq!(accounts.len(), 1);
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    assert_eq!(finish(child), 0);
}

#[test]
fn the_demo_aggregator_reads_its_accounts_in_dev_mode() {
    let plugin = aggregator();
    let backend = plugin.plugin.backend_id();
    let kind = kind(&plugin, &[]);
    let (child, mut stdin, mut stdout) = demo_host(plugin);
    let state = BackendState {
        backend,
        login: LOGIN.into(),
        format: 1,
        data: br#"{"consent_until":{"year":2999,"month":1,"day":1}}"#.to_vec(),
        captured_at: Timestamp::now(),
    };
    let refresh = Request::Setup(SetupRequest::RefreshAccounts {
        connection: ConnectionRef { kind, backend_ref: Some(LOGIN.into()) },
    });
    let Response::Setup(SetupResponse::Accounts(accounts)) = request(&mut stdin, &mut stdout, 1, Some(state), refresh)
    else {
        panic!()
    };
    assert_eq!(accounts.len(), 2);
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    assert_eq!(finish(child), 0);
}

/// Outside dev mode the host never loads a demo plugin, online or not.
#[test]
fn outside_dev_mode_the_host_refuses_the_demo_plugins() {
    for plugin in [website(), aggregator()] {
        for args in [&[][..], &["--offline"]] {
            let mut child = spawn(args);
            let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
            handshake(&mut stdin, &mut stdout);
            write_message(&mut stdin, &ClientMessage::LoadPlugin(plugin.clone())).unwrap();
            assert!(read_frame(&mut stdout).is_err(), "{}: never ready", plugin.plugin);
            drop(stdin);
            assert_eq!(finish(child), 4, "{}", plugin.plugin);
        }
    }
}
