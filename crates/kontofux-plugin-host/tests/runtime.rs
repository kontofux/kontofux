/* runtime.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin host's runtime with the test plugin, in this process: what a
//! plugin can and can't do. HTTP goes only to the loopback test server.

mod common;

use std::io;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use kontofux_banking::log_forward::LogFilter;
use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{AccountFetch, DateRange, FetchRequest, LoginStatus};
use kontofux_banking::{
    AccountRef, Answer, BankBackend, BankError, BankErrorKind, ConnectionRef, Event, Operation, Prompt, Secret,
    SetupRequest, SetupResponse, SignInAnswer, SignInPrompt,
};
use kontofux_model::plugin::PluginSetting;
use kontofux_model::{
    BackendState, ConnectionKind, Date, PluginKind, PluginLogin, PluginSettings, SignerId, Timestamp,
};
use kontofux_plugin_host::egress::{self, Destination, Resolve};
use kontofux_plugin_host::{HostConfig, PluginBackend, PluginRuntime, RuntimeLimits};

use common::{code, guest, plugin_id, signer, TestServer};

/// The app's choice of the new login's reference.
const LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

/// Log records of the plugin's targets this test program saw.
static RECORDS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        if record.target().starts_with("plugin::") || record.target() == "kontofux_plugin_host::extras" {
            RECORDS.get_or_init(Mutex::default).lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn records() -> Vec<String> {
    let _ = log::set_logger(&Capture);
    log::set_max_level(log::LevelFilter::Trace);
    RECORDS.get_or_init(Mutex::default).lock().unwrap().clone()
}

/// Answers every name with fixed addresses.
struct Fixed(Vec<IpAddr>);

impl Resolve for Fixed {
    fn resolve(&self, _host: &str) -> io::Result<Vec<IpAddr>> {
        Ok(self.0.clone())
    }
}

struct Setup {
    kind: PluginKind,
    destination: Destination,
    limits: RuntimeLimits,
    http: egress::Limits,
    resolve_to: Vec<IpAddr>,
    log: Option<&'static str>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            kind: PluginKind::Aggregator,
            destination: Destination::Offline,
            limits: RuntimeLimits::default(),
            http: egress::Limits::default(),
            resolve_to: vec![],
            log: None,
        }
    }
}

impl Setup {
    fn backend(self) -> PluginBackend {
        self.load(guest(false)).unwrap()
    }

    fn load(self, wasm: Vec<u8>) -> Result<PluginBackend, String> {
        let _ = records();
        let addresses = self.resolve_to.clone();
        let config = HostConfig {
            limits: self.limits,
            http: self.http,
            destination: self.destination,
            resolver: Box::new(move || Box::new(Fixed(addresses.clone()))),
            today: Date::new(2026, 12, 19).unwrap(),
            locale: "de-DE".into(),
            log_filter: LogFilter::from_spec(self.log).0,
            tap: None,
            extras: kontofux_plugin_host::extras::LeftOut::Logged,
        };
        PluginRuntime::load(code(self.kind, wasm), config).map(PluginBackend::new)
    }
}

fn kind(settings: &[(&str, &str)]) -> ConnectionKind {
    kind_of(signer(), settings)
}

fn kind_of(signer: SignerId, settings: &[(&str, &str)]) -> ConnectionKind {
    let settings = settings.iter().map(|(key, value)| PluginSetting { key: (*key).into(), value: (*value).into() });
    ConnectionKind::Plugin(PluginLogin {
        plugin: plugin_id(),
        signer,
        settings: PluginSettings::new(settings).unwrap(),
    })
}

fn op(script: &ScriptedInteraction, state: Option<BackendState>) -> Operation {
    Operation::new(plugin_id().backend_id(), Box::new(script.clone()), state)
}

fn create(settings: &[(&str, &str)]) -> SetupRequest {
    SetupRequest::CreateLogin { name: "Test".into(), kind: kind(settings), login: Some(LOGIN.into()) }
}

/// Runs a setup with these settings: `ok`, or the detail of the test
/// plugin's `other` error, which it also keeps in the login's state (the
/// app's error says only that the plugin failed); else the error.
fn setup(
    backend: &mut PluginBackend,
    script: &ScriptedInteraction,
    settings: &[(&str, &str)],
) -> Result<String, BankError> {
    let operation = op(script, None);
    match backend.setup(&operation, &create(settings)) {
        Ok(_) => Ok("ok".into()),
        Err(error) if error.kind == BankErrorKind::Backend && error.detail == "the plugin failed" => {
            let state = operation.backend_state().filter(|state| state.format == 99).expect("the test plugin's report");
            Ok(String::from_utf8(state.data).unwrap())
        }
        Err(error) => Err(error),
    }
}

#[test]
fn a_new_login_is_the_request_s_and_its_state_is_its_own() {
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    let operation = op(&script, None);
    let response = backend.setup(&operation, &create(&[("scenario", "ok")])).unwrap();
    let SetupResponse::Login(login) = response else { panic!("{response:?}") };
    assert_eq!(login.backend_ref, LOGIN);
    assert_eq!(login.kind, kind(&[("scenario", "ok")]));
    assert_eq!(login.status, LoginStatus::Ready);
    let state = operation.backend_state().unwrap();
    assert_eq!((state.login.as_str(), state.format, state.data.as_slice()), (LOGIN, 1, &b"first state"[..]));
    assert!(script.events().contains(&Event::Progress(kontofux_banking::Progress::LoggingIn)));
}

#[test]
fn a_plugin_gets_only_its_own_login_s_state() {
    let mut backend = Setup::default().backend();
    let state = |login: &str| BackendState {
        backend: plugin_id().backend_id(),
        login: login.into(),
        format: 1,
        data: b"kept".to_vec(),
        captured_at: Timestamp(0),
    };
    let request = create(&[("scenario", "state")]);
    let script = ScriptedInteraction::new();
    let mut report = |state: BackendState| {
        let operation = op(&script, Some(state));
        assert_eq!(backend.setup(&operation, &request).unwrap_err().detail, "the plugin failed");
        String::from_utf8(operation.backend_state().unwrap().data).unwrap()
    };
    assert_eq!(report(state(LOGIN)), "before: Some(\"kept\")");
    assert_eq!(report(state("p1.BBECAwQFBgcICQoLDA0ODw")), "before: None", "another login's state");
}

#[test]
fn a_request_of_another_plugin_or_signer_never_runs() {
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    let other = SetupRequest::CreateLogin {
        name: "Test".into(),
        kind: kind_of(SignerId::from_bytes([8; 32]), &[("scenario", "ok")]),
        login: Some(LOGIN.into()),
    };
    let operation = op(&script, None);
    assert_eq!(backend.setup(&operation, &other).unwrap_err().kind, BankErrorKind::InvalidRequest);
    assert_eq!(operation.backend_state(), None, "the plugin didn't run");
    let no_ref = SetupRequest::CreateLogin { name: "Test".into(), kind: kind(&[("scenario", "ok")]), login: None };
    assert_eq!(backend.setup(&operation, &no_ref).unwrap_err().kind, BankErrorKind::InvalidRequest);
}

/// The secret goes only to an aggregator, of its declared kind; it is
/// replaced in the plugin's log, and its verdict reaches the app.
#[test]
fn a_secret_is_handed_out_once_asked_and_never_logged() {
    const BUNDLE: &str = "{\"api_key\":\"ak_live_0123456789abcdef\"}";
    let mut backend = Setup { log: Some("plugin::test=info"), ..Setup::default() }.backend();
    let script = ScriptedInteraction::new();
    script.answer(Answer::Credential(Secret::new(BUNDLE.into())));
    let detail = setup(&mut backend, &script, &[("scenario", "credential")]).unwrap();
    assert_eq!(detail, format!("bundle of {} bytes", BUNDLE.len()));
    assert!(
        matches!(script.prompts()[..], [Prompt::Credential(ref prompt)] if prompt.login == LOGIN && prompt.message == "Your API key")
    );
    assert!(script.events().contains(&Event::PinChecked { login: LOGIN.into(), accepted: true }));
    let logged: Vec<String> = records()
        .into_iter()
        .filter(|line| line.starts_with("got the bundle") || line.starts_with("printed"))
        .collect();
    assert!(logged.iter().any(|line| line.starts_with("got the bundle")), "{logged:?}");
    assert!(logged.iter().any(|line| line.starts_with("printed")), "standard output is the log: {logged:?}");
    assert!(logged.iter().all(|line| !line.contains("ak_live") && line.contains("[redacted]")), "{logged:?}");
    assert_eq!(logged.len(), 2, "{logged:?}");

    // A password, which this plugin didn't declare, isn't asked.
    let script = ScriptedInteraction::new();
    assert_eq!(setup(&mut backend, &script, &[("scenario", "password")]).unwrap(), "PromptError::NotAllowed");
    assert!(script.prompts().is_empty());

    // A website plugin never gets one (only the sign-in window does).
    let mut website = Setup { kind: PluginKind::Website, ..Setup::default() }.backend();
    let script = ScriptedInteraction::new();
    assert_eq!(setup(&mut website, &script, &[("scenario", "password")]).unwrap(), "PromptError::NotAllowed");
    assert!(script.prompts().is_empty());
}

#[test]
fn the_plugin_log_is_dropped_unless_named() {
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    setup(&mut backend, &script, &[("scenario", "log"), ("text", "unnamed-marker-4711")]).unwrap();
    assert!(records().iter().all(|line| !line.contains("unnamed-marker-4711")), "not even an error");

    let mut named = Setup { log: Some("plugin=warn"), ..Setup::default() }.backend();
    setup(&mut named, &script, &[("scenario", "log"), ("text", "named-marker-4712")]).unwrap();
    let lines: Vec<_> = records().into_iter().filter(|line| line.contains("named-marker-4712")).collect();
    assert_eq!(lines.len(), 2, "the log call and standard error: {lines:?}");
}

#[test]
fn prompts_are_bounded_per_operation() {
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    for _ in 0..4 {
        script.answer(Answer::Credential(Secret::new("bundle-value".into())));
    }
    let detail = setup(&mut backend, &script, &[("scenario", "many-secrets")]).unwrap();
    assert_eq!(detail, "Ok(12),Ok(12),Ok(12),Err(PromptError::LimitReached)");
    assert_eq!(script.prompts().len(), 3);

    let script = ScriptedInteraction::new();
    for _ in 0..6 {
        script.answer(Answer::Secret(Secret::new("123456".into())));
    }
    let detail = setup(&mut backend, &script, &[("scenario", "many-codes")]).unwrap();
    assert_eq!(detail, "Ok(6),Ok(6),Ok(6),Ok(6),Ok(6),Err(PromptError::LimitReached)");
    assert_eq!(script.prompts().len(), 5);
}

/// A declared page goes to the app as its kind only (the app opens the
/// approval's address), within the operation's budget of 3; an undeclared
/// one is refused without asking; one the user declines is cancelled.
#[test]
fn only_declared_links_are_offered_within_the_budget() {
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    for _ in 0..3 {
        script.answer(Answer::Approved);
    }
    let detail = setup(&mut backend, &script, &[("scenario", "links")]).unwrap();
    assert_eq!(detail, "opened PromptError::NotAllowed opened opened PromptError::LimitReached");
    let renew = Prompt::OpenLink(kontofux_banking::LinkPrompt { link: kontofux_banking::plugin::PluginLink::Renew });
    assert_eq!(script.prompts(), vec![renew.clone(), renew.clone(), renew]);

    let declined = ScriptedInteraction::new();
    declined.answer(Answer::Cancel);
    let detail = setup(&mut backend, &declined, &[("scenario", "links")]).unwrap();
    assert!(detail.starts_with("PromptError::Cancelled PromptError::NotAllowed"), "{detail}");
}

/// An aggregator's word on its consent's end goes to the app, once per
/// call; a website plugin has no consent to say anything of.
#[test]
fn a_consent_s_end_is_said_once_per_call_and_only_by_an_aggregator() {
    let consent = |events: Vec<Event>| -> Vec<Event> {
        events.into_iter().filter(|event| matches!(event, Event::ConsentExpires { .. })).collect()
    };
    let mut backend = Setup::default().backend();
    let script = ScriptedInteraction::new();
    assert_eq!(setup(&mut backend, &script, &[("scenario", "consent")]).unwrap(), "ok");
    assert_eq!(consent(script.events()), [Event::ConsentExpires { until: Date::new(2026, 12, 30).unwrap() }]);

    let mut website = Setup { kind: PluginKind::Website, ..Setup::default() }.backend();
    let script = ScriptedInteraction::new();
    assert_eq!(setup(&mut website, &script, &[("scenario", "consent")]).unwrap(), "ok");
    assert_eq!(consent(script.events()), []);
}

fn cookie(name: &str, value: &str, domain: &str) -> kontofux_banking::sign_in::Cookie {
    kontofux_banking::sign_in::Cookie {
        name: name.into(),
        value: value.into(),
        domain: domain.into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

fn signed_in(cookies: Vec<kontofux_banking::sign_in::Cookie>) -> Answer {
    let hosts: Vec<String> = common::HOSTS.iter().map(|host| (*host).to_owned()).collect();
    let all = kontofux_banking::sign_in::Cookies::for_hosts(cookies, &hosts).unwrap();
    Answer::SignIn(SignInAnswer::SignedIn(all))
}

/// The sign-in window is asked for a declared login of a website plugin
/// only (once per operation); the plugin gets the cookies, which its log
/// never shows, and the verdict on the password the window filled in
/// reaches the app.
#[test]
fn a_website_plugin_signs_in_once_through_the_window() {
    let mut website = Setup { kind: PluginKind::Website, log: Some("plugin::test=info"), ..Setup::default() }.backend();
    let script = ScriptedInteraction::new();
    script.answer(signed_in(vec![
        cookie("session", "session-value-0123456789", "api.example.com"),
        cookie("shared", "shared-value-0123456789", ".example.com"),
    ]));
    let detail = setup(&mut website, &script, &[("scenario", "sign-in")]).unwrap();
    assert_eq!(detail, "2 cookies refused refused", "a second sign-in is refused");
    assert_eq!(script.prompts(), vec![Prompt::SignIn(SignInPrompt { login: "main".into() })]);
    let logged: Vec<String> = records().into_iter().filter(|line| line.starts_with("cookie ")).collect();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged.iter().all(|line| !line.contains("-value-") && line.contains("[redacted]")), "{logged:?}");

    let mut aggregator = Setup::default().backend();
    let script = ScriptedInteraction::new();
    let detail = setup(&mut aggregator, &script, &[("scenario", "sign-in")]).unwrap();
    assert_eq!(detail, "refused refused refused");
    assert!(script.prompts().is_empty());
}

/// How a sign-in ended reaches the plugin as its error; cookies of a host
/// it didn't declare never do.
#[test]
fn a_sign_in_that_ended_says_why() {
    let mut website = Setup { kind: PluginKind::Website, ..Setup::default() }.backend();
    for (answer, expected) in [
        (Answer::SignIn(SignInAnswer::TimedOut), "timed-out"),
        (Answer::SignIn(SignInAnswer::PageChanged), "page-changed"),
        (Answer::SignIn(SignInAnswer::Refused), "refused"),
        (Answer::SignIn(SignInAnswer::Unavailable), "unavailable"),
        (Answer::Cancel, "cancelled"),
    ] {
        let script = ScriptedInteraction::new();
        script.answer(answer);
        let detail = setup(&mut website, &script, &[("scenario", "sign-in")]).unwrap();
        assert_eq!(detail, format!("{expected} refused refused"));
    }
    let undeclared = vec![cookie("session", "session-value-0123456789", "evil.example.net")];
    let script = ScriptedInteraction::new();
    script.answer(Answer::SignIn(SignInAnswer::SignedIn(
        kontofux_banking::sign_in::Cookies::for_hosts(undeclared, &["evil.example.net".to_owned()]).unwrap(),
    )));
    let detail = setup(&mut website, &script, &[("scenario", "sign-in")]).unwrap();
    assert_eq!(detail, "refused refused refused");
}

fn quick() -> RuntimeLimits {
    RuntimeLimits { time: Duration::from_millis(300), ..RuntimeLimits::default() }
}

#[test]
fn an_endless_loop_is_stopped_at_its_deadline() {
    let mut backend = Setup { limits: quick(), ..Setup::default() }.backend();
    let started = Instant::now();
    let error = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "spin")]).unwrap_err();
    assert_eq!(error.detail, "the plugin computed too long");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

/// Sleeping is the plugin's own time: it can't wait out its deadline.
#[test]
fn sleeping_counts_against_the_deadline() {
    let mut backend = Setup { limits: quick(), ..Setup::default() }.backend();
    let started = Instant::now();
    let error = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "sleep")]).unwrap_err();
    assert_eq!(error.detail, "the plugin computed too long");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn a_memory_blow_up_is_stopped_at_the_limit() {
    let limits = RuntimeLimits { memory: 64 << 20, ..RuntimeLimits::default() };
    let mut backend = Setup { limits, ..Setup::default() }.backend();
    let error = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "hog")]).unwrap_err();
    assert_eq!(error.detail, "the plugin used too much memory");
    // The next operation runs in a fresh instance.
    assert_eq!(setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "ok")]).unwrap(), "ok");
}

#[test]
fn exiting_or_panicking_fails_the_operation_only() {
    let mut backend = Setup::default().backend();
    let error = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "exit")]).unwrap_err();
    assert_eq!(error.detail, "the plugin exited");
    let error = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "panic")]).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::Backend);
    assert!(error.detail.starts_with("the plugin stopped: "), "{error:?}");
    assert_eq!(setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "ok")]).unwrap(), "ok");
}

#[test]
fn the_plugin_sees_no_environment_arguments_or_directory() {
    let mut backend = Setup::default().backend();
    let detail = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "env")]).unwrap();
    // No working directory: the standard library then says `/`.
    assert!(detail == "0 0 None de-DE" || detail == "0 0 Some(\"/\") de-DE", "{detail}");
}

#[test]
fn a_plugin_importing_the_file_system_is_refused() {
    let Err(error) = Setup::default().load(guest(true)) else { panic!("loaded") };
    assert!(error.contains("wasi:filesystem/") && error.contains("which plugins can't use"), "{error}");
    let Err(error) = Setup::default().load(b"\0asm not a component".to_vec()) else { panic!("loaded") };
    assert!(error.starts_with("not a plugin component"), "{error}");
}

fn connection(settings: &[(&str, &str)]) -> ConnectionRef {
    ConnectionRef { kind: kind(settings), backend_ref: Some(LOGIN.into()) }
}

#[test]
fn accounts_are_the_plugin_s_checked() {
    let mut backend = Setup::default().backend();
    let request = |scenario| SetupRequest::RefreshAccounts { connection: connection(&[("scenario", scenario)]) };
    let script = ScriptedInteraction::new();
    let SetupResponse::Accounts(accounts) = backend.setup(&op(&script, None), &request("ok")).unwrap() else {
        panic!("no accounts")
    };
    let references: Vec<_> = accounts.iter().map(|a| a.reference.backend_ref.clone().unwrap()).collect();
    assert_eq!(references, ["card-1", "card-2"]);
    let error = backend.setup(&op(&script, None), &request("dup")).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::Backend);
}

#[test]
fn account_data_answers_each_account_in_order() {
    let mut backend = Setup::default().backend();
    let account = |reference: &str, transactions: bool| AccountFetch {
        account: AccountRef { backend_ref: Some(reference.into()), ..AccountRef::default() },
        balances: true,
        transactions: transactions.then(|| DateRange { from: Date::new(2026, 12, 1).unwrap(), to: None }),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    };
    let fetch = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![account("card-1", true), account("gone", true), account("card-2", false)],
        statements: vec![],
        movements_without_tan: false,
    };
    let script = ScriptedInteraction::new();
    let data = backend.fetch_account_data(&op(&script, None), &connection(&[("scenario", "ok")]), &fetch).unwrap();
    assert!(data.answers(&fetch));
    let first = data.accounts[0].outcome.as_ref().unwrap();
    let entry = &first.transactions.as_ref().unwrap()[0];
    assert_eq!((entry.amount.minor(), entry.bank_ref.as_deref()), (-5410, Some("card-1-1")));
    assert_eq!(first.booked_balance.unwrap().amount.minor(), -5410);
    assert_eq!(data.accounts[1].outcome.as_ref().unwrap_err().kind, BankErrorKind::NotFound);
    assert!(data.accounts[2].outcome.as_ref().unwrap().transactions.is_none());
    let error =
        backend.fetch_account_data(&op(&script, None), &connection(&[("scenario", "short")]), &fetch).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::Backend);
    let depot = FetchRequest { accounts: vec![AccountFetch { holdings: true, ..account("card-1", false) }], ..fetch };
    let error = backend.fetch_account_data(&op(&script, None), &connection(&[]), &depot).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::InvalidRequest);
}

/// An extra a later Kontofux might read otherwise (a known key's value in
/// another form, a key only Kontofux sets) never fails the answer: it is
/// left out, its key and why logged, never its value, and the rest kept.
#[test]
fn an_extra_kontofux_can_t_use_is_left_out_and_logged() {
    let mut backend = Setup::default().backend();
    let fetch = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![AccountFetch {
            account: AccountRef { backend_ref: Some("card-1".into()), ..AccountRef::default() },
            balances: false,
            transactions: Some(DateRange { from: Date::new(2026, 12, 1).unwrap(), to: None }),
            holdings: false,
            pending_list: true,
            depot_movements: None,
        }],
        statements: vec![],
        movements_without_tan: false,
    };
    let script = ScriptedInteraction::new();
    let connection = connection(&[("scenario", "odd-extras")]);
    let data = backend.fetch_account_data(&op(&script, None), &connection, &fetch).unwrap();
    let entry = &data.accounts[0].outcome.as_ref().unwrap().transactions.as_ref().unwrap()[0];
    assert_eq!(entry.extras.text(kontofux_model::extras::keys::CARD_BRAND), Some("Visa"));
    assert!(entry.extras.get(kontofux_model::extras::keys::CHARGES).is_none());
    assert!(!entry.extras.has(kontofux_model::extras::keys::POSSIBLE_DUPLICATE));
    let logged: Vec<String> =
        records().into_iter().filter(|line| line.starts_with("A plugin's answer had extras left out")).collect();
    assert_eq!(logged.len(), 1, "one line per answer: {logged:?}");
    assert!(logged[0].contains("charges: not an amount"), "{logged:?}");
    assert!(logged[0].contains("possible-duplicate"), "{logged:?}");
    let all = records();
    assert!(all.iter().all(|line| !line.contains("4711") && !line.contains("4712")), "never a value: {all:?}");
}

/// The test plugin's HTTP, through the loopback server.
fn http(server: &TestServer, url: &str, http: egress::Limits) -> String {
    let destination = Destination::TestServer { address: server.address, ca: server.authority.root() };
    let mut backend = Setup { destination, http, ..Setup::default() }.backend();
    setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "http"), ("url", url)]).unwrap()
}

#[test]
fn https_goes_only_to_granted_hosts_and_follows_no_redirect() {
    let server = TestServer::start();
    let limits = egress::Limits::default();
    assert_eq!(http(&server, "https://api.example.com/ok", limits), "200 hello");
    assert_eq!(http(&server, "https://login.example.com/ok", limits), "200 hello");
    let before = server.seen.requests.lock().unwrap().len();
    assert!(http(&server, "https://evil.example.com/ok", limits).starts_with("HttpError::Refused("));
    assert!(http(&server, "http://api.example.com/ok", limits).starts_with("HttpError::Refused("));
    assert!(http(&server, "https://api.example.com:8443/ok", limits).starts_with("HttpError::Refused("));
    assert_eq!(server.seen.requests.lock().unwrap().len(), before, "nothing refused was sent");
    assert_eq!(http(&server, "https://api.example.com/redirect", limits), "302 ");
    assert_eq!(server.seen.requests.lock().unwrap().len(), before + 1, "the redirect wasn't followed");
}

#[test]
fn an_oversize_response_is_refused() {
    let server = TestServer::start();
    assert_eq!(http(&server, "https://api.example.com/big", egress::Limits::default()), "HttpError::TooLarge");
}

#[test]
fn the_host_sets_the_framing_headers() {
    let server = TestServer::start();
    let destination = Destination::TestServer { address: server.address, ca: server.authority.root() };
    let mut backend = Setup { destination, ..Setup::default() }.backend();
    let script = ScriptedInteraction::new();
    let url = ("url", "https://api.example.com/headers");
    let detail = setup(&mut backend, &script, &[("scenario", "http-header"), url, ("header", "Host")]).unwrap();
    assert!(detail.starts_with("HttpError::Refused("), "{detail}");
    let detail = setup(&mut backend, &script, &[("scenario", "http-header"), url, ("header", "X-Test")]).unwrap();
    assert!(detail.contains("x-test: x") || detail.contains("X-Test: x"), "{detail}");
    assert!(!detail.to_ascii_lowercase().contains("user-agent"), "the host adds no identifying header: {detail}");
}

#[test]
fn requests_are_bounded_per_operation() {
    let server = TestServer::start();
    let destination = Destination::TestServer { address: server.address, ca: server.authority.root() };
    let http = egress::Limits { max_requests: 1, ..egress::Limits::default() };
    let mut backend = Setup { destination, http, ..Setup::default() }.backend();
    let settings = [("scenario", "http-twice"), ("url", "https://api.example.com/ok")];
    let detail = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap();
    assert_eq!(detail, "200 hello | HttpError::LimitReached");
    // A new operation, a new count.
    let detail = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap();
    assert_eq!(detail, "200 hello | HttpError::LimitReached");
}

#[test]
fn a_certificate_of_another_authority_is_refused() {
    let server = TestServer::start();
    let other = common::Authority::new();
    let destination = Destination::TestServer { address: server.address, ca: other.root() };
    let mut backend = Setup { destination, ..Setup::default() }.backend();
    let settings = [("scenario", "http"), ("url", "https://api.example.com/ok")];
    let detail = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap();
    assert!(detail.starts_with("HttpError::Tls("), "{detail}");
}

/// On the internet, a name that resolves to this machine or the local
/// network is refused before any connection (also a rebinding answer): the
/// plugin gets `Refused` (a connection attempt would end in `Network`).
#[test]
fn private_addresses_are_never_reached() {
    for address in ["127.0.0.1", "10.0.0.1", "::1", "169.254.169.254"] {
        let setup_with =
            Setup { destination: Destination::Public, resolve_to: vec![address.parse().unwrap()], ..Setup::default() };
        let mut backend = setup_with.backend();
        let settings = [("scenario", "http"), ("url", "https://api.example.com/ok")];
        let detail = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap();
        assert!(detail.starts_with("HttpError::Refused(") && detail.contains("non-public"), "{address}: {detail}");
    }
}

/// Slow requests can't keep an operation going: its wall time (prompts
/// aside) is bounded, however little the plugin computes itself.
#[test]
fn an_operation_of_slow_requests_is_stopped_at_its_limit() {
    let server = TestServer::start();
    let destination = Destination::TestServer { address: server.address, ca: server.authority.root() };
    let limits = RuntimeLimits { operation: Duration::from_secs(2), ..RuntimeLimits::default() };
    let mut backend = Setup { destination, limits, ..Setup::default() }.backend();
    let started = Instant::now();
    let settings = [("scenario", "http-loop"), ("url", "https://api.example.com/slow")];
    let error = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap_err();
    assert_eq!(error.detail, "the plugin's operation took too long");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

/// Refused requests count too: a plugin can't loop on them without end.
#[test]
fn refused_requests_use_up_the_operation_s_requests() {
    let http = egress::Limits { max_requests: 20, ..egress::Limits::default() };
    let mut backend = Setup { http, ..Setup::default() }.backend();
    let settings = [("scenario", "http-count"), ("url", "https://evil.example.com/")];
    assert_eq!(setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap(), "20 30");
}

#[test]
fn an_offline_operation_reaches_nothing() {
    let mut backend = Setup::default().backend();
    let settings = [("scenario", "http"), ("url", "https://api.example.com/ok")];
    let detail = setup(&mut backend, &ScriptedInteraction::new(), &settings).unwrap();
    assert!(detail.starts_with("HttpError::Refused(") && detail.contains("may not reach the network"), "{detail}");
}
