/* run.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Running a plugin as Kontofux's plugin host does, in its library: set
//! the login up (unless a kept state names it), read its accounts, read
//! their balances and transactions.
//!
//! The plugin runs on a worker thread that first restricts itself as the
//! plugin host does (`kontofux_sandbox::policy::PLUGIN_HOST`: system files
//! only, nothing writable, TCP only to HTTPS and DNS, or to the test
//! server's port, or none for a replay; seccomp), where the kernel can.
//! This thread, unrestricted, only talks to the developer (the plugin's
//! prompts come through a channel) and reads and writes the files the
//! developer named, before and after. Both share one process: the worker's
//! sandbox is a second layer behind wasmtime's, not the plugin host's own
//! process boundary.

use std::net::SocketAddr;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kontofux_banking::log_forward::{LogFilter, LOG_ENV_VAR};
use kontofux_banking::plugin::PluginCode;
use kontofux_banking::types::{AccountFetch, DateRange, FetchRequest, FetchedData, RemoteAccount};
use kontofux_banking::{
    Answer, BankBackend, BankError, ConnectionRef, Event, Interaction, Interrupted, Operation, Prompt, SetupRequest,
    SetupResponse, Statement,
};
use kontofux_model::extras::keys;
use kontofux_model::{BackendState, ConnectionKind, Date, PluginLogin, PluginSettings, SignerId, Timestamp};
use kontofux_plugin_host::egress::{self, Destination, HttpError, HttpRequest, HttpResponse, SystemResolver, Tap};
use kontofux_plugin_host::redact::Redactor;
use kontofux_plugin_host::{clock, HostConfig, PluginBackend, PluginRuntime, RuntimeLimits};
use kontofux_plugin_testkit::fixture::{self, Exchange, RecordedRequest, RecordedResponse, Replay};
use kontofux_plugin_testkit::scrub::{self, Scrubber, SecretPass};
use kontofux_plugin_testkit::Method;
use kontofux_sandbox::landlock::LandlockStatus;
use kontofux_sandbox::policy::{Reach, PLUGIN_HOST};
use kontofux_sandbox::seccomp::SeccompStatus;
use zeroize::Zeroizing;

use crate::args::{Recording, RunArgs, Source};
use crate::bundle;
use crate::kept::{self, Kept};
use crate::paths;
use crate::terminal::{self, Typed, TypedSecret};

/// The largest test certificate authority read.
const MAX_CA_LEN: usize = 64 << 10;

/// The secrets typed in this run, for redaction and scrubbing.
type Secrets = Arc<Mutex<Vec<TypedSecret>>>;

/// A [`SecretPass`] replacing `secrets` in every form the plugin host's
/// log redaction knows.
fn secret_pass(secrets: &Secrets) -> SecretPass {
    let mut redactor = Redactor::default();
    for (typed, secret) in secrets.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        match typed {
            Typed::Bundle => redactor.add_bundle(secret.as_bytes()),
            Typed::Password | Typed::Code | Typed::Cookie => redactor.add(secret.as_bytes()),
        }
    }
    Box::new(move |text| redactor.redact(text))
}

/// Keeps the cookie values a sign-in brought among the run's secrets, so a
/// recording scrubs them like a typed password.
fn keep_cookies(secrets: &Secrets, answer: &Answer) {
    if let Answer::SignIn(kontofux_banking::SignInAnswer::SignedIn(cookies)) = answer {
        let mut kept = secrets.lock().unwrap_or_else(PoisonError::into_inner);
        kept.extend(cookies.as_slice().iter().map(|cookie| (Typed::Cookie, Zeroizing::new(cookie.value.clone()))));
    }
}

fn method(method: egress::Method) -> Method {
    match method {
        egress::Method::Get => Method::Get,
        egress::Method::Head => Method::Head,
        egress::Method::Post => Method::Post,
        egress::Method::Put => Method::Put,
        egress::Method::Patch => Method::Patch,
        egress::Method::Delete => Method::Delete,
    }
}

fn recorded_request(request: &HttpRequest) -> RecordedRequest {
    RecordedRequest {
        method: method(request.method),
        url: request.url.clone(),
        headers: request.headers.clone(),
        body: request.body.clone(),
    }
}

/// Answers from recorded exchanges: a request in the recorded form (its
/// secrets and settings scrubbed) gets the first unused exchange of its
/// method, address and body; any other is refused.
struct Replaying {
    replay: Mutex<Replay>,
    secrets: Secrets,
    /// The settings' values (scrubbed in the recorded requests).
    values: Vec<String>,
    /// The names scrubbed besides the default ones: the fixtures'
    /// `scrub.toml` and `--secret-field`.
    secret_fields: Vec<String>,
    /// What had no recorded exchange.
    missing: Mutex<Vec<String>>,
}

impl Tap for Replaying {
    fn answer(&self, request: &HttpRequest) -> Option<Result<HttpResponse, HttpError>> {
        let normalised = Scrubber::for_replay(secret_pass(&self.secrets), &self.values, &self.secret_fields)
            .request(&recorded_request(request));
        let answer = self.replay.lock().unwrap_or_else(PoisonError::into_inner).answer(&normalised);
        Some(match answer {
            Some(response) => {
                Ok(HttpResponse { status: response.status, headers: response.headers, body: response.body })
            }
            None => {
                let missing = format!("{} {}", fixture::method_name(normalised.method), normalised.url);
                self.missing.lock().unwrap_or_else(PoisonError::into_inner).push(missing.clone());
                Err(HttpError::Refused(format!("no recorded exchange for {missing}")))
            }
        })
    }

    fn observe(&self, _request: &HttpRequest, _response: &Result<HttpResponse, HttpError>) {}
}

/// Keeps every exchange made, as it was (in memory only, until it is
/// scrubbed).
#[derive(Default)]
struct Recorder {
    exchanges: Mutex<Vec<Exchange>>,
}

impl Tap for Recorder {
    fn answer(&self, _request: &HttpRequest) -> Option<Result<HttpResponse, HttpError>> {
        None
    }

    fn observe(&self, request: &HttpRequest, response: &Result<HttpResponse, HttpError>) {
        if let Ok(response) = response {
            let response = RecordedResponse {
                status: response.status,
                headers: response.headers.clone(),
                body: response.body.clone(),
            };
            let exchange = Exchange { request: recorded_request(request), response };
            self.exchanges.lock().unwrap_or_else(PoisonError::into_inner).push(exchange);
        }
    }
}

/// What the worker tells this thread.
enum ToMain {
    Prompt(Prompt),
    ClosePrompt,
    Event(Event),
    Done(Box<Report>),
}

/// The worker's side of the plugin's prompts and events.
struct Relay {
    to_main: Sender<ToMain>,
    answers: Rc<Receiver<Answer>>,
}

impl Interaction for Relay {
    fn open_prompt(&mut self, prompt: &Prompt) -> Result<(), Interrupted> {
        self.to_main.send(ToMain::Prompt(prompt.clone())).map_err(|_| Interrupted::Disconnected)
    }

    fn wait_answer(&mut self, timeout: Duration) -> Result<Option<Answer>, Interrupted> {
        match self.answers.recv_timeout(timeout) {
            Ok(answer) => Ok(Some(answer)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Interrupted::Disconnected),
        }
    }

    fn close_prompt(&mut self) {
        let _ = self.to_main.send(ToMain::ClosePrompt);
    }

    fn pause(&mut self, duration: Duration) -> Result<(), Interrupted> {
        std::thread::sleep(duration.min(Duration::from_secs(60)));
        Ok(())
    }

    fn event(&mut self, event: Event) {
        let _ = self.to_main.send(ToMain::Event(event));
    }

    fn is_cancelled(&self) -> bool {
        false
    }

    fn on_cancel(&mut self, _notify: Box<dyn Fn() + Send>) {}

    fn checkpoint(
        &mut self,
        _state: Option<&BackendState>,
        _statements: Vec<(u32, Statement)>,
    ) -> Result<bool, Interrupted> {
        // The state comes back with the operation's outcome.
        Ok(true)
    }
}

/// What the run did.
struct Report {
    sandbox: String,
    login: String,
    set_up: Option<Result<(), BankError>>,
    accounts: Option<Result<Vec<RemoteAccount>, BankError>>,
    fetched: Option<Result<FetchedData, BankError>>,
    state: Option<BackendState>,
    failed_to_start: Option<String>,
}

impl Report {
    fn failed(&self) -> bool {
        self.failed_to_start.is_some()
            || matches!(self.set_up, Some(Err(_)))
            || matches!(self.accounts, Some(Err(_)) | None)
            || matches!(self.fetched, Some(Err(_)) | None)
            || self.fetched.as_ref().is_some_and(|fetched| {
                fetched.as_ref().is_ok_and(|data| data.accounts.iter().any(|account| account.outcome.is_err()))
            })
    }
}

/// Everything the worker gets.
struct Work {
    code: PluginCode,
    destination: Destination,
    tap: Option<Arc<dyn Tap>>,
    today: Date,
    locale: String,
    log_filter: LogFilter,
    online: Reach,
    /// Run even without any sandbox (`--no-sandbox-i-understand`).
    without_sandbox: bool,
    /// Restricts the plugin's thread ([`restrict`]; tests pass another).
    sandbox: fn(&Reach) -> Applied,
    kind: ConnectionKind,
    kept: Option<Kept>,
    from: Date,
}

/// What the sandbox of the plugin's thread came to: Landlock and seccomp
/// enforced, or why it failed.
type Applied = Result<(bool, bool), String>;

/// Restricts the calling thread (and the threads it starts) as the plugin
/// host restricts itself; what applied.
fn restrict(reach: &Reach) -> Applied {
    let restrictions = PLUGIN_HOST.restrictions(reach, false);
    restrictions
        .apply()
        .map(|applied| {
            (
                matches!(applied.landlock, LandlockStatus::Enforced { .. }),
                matches!(applied.seccomp, SeccompStatus::Enforced),
            )
        })
        .map_err(|e| e.to_string())
}

/// Whether the plugin may run under `applied`, and what to say about it:
/// not without any sandbox (a failure, or neither Landlock nor seccomp),
/// unless the developer said `--no-sandbox-i-understand`.
fn judge(applied: Applied, without_sandbox: bool) -> Result<String, String> {
    let none = match applied {
        Ok((true, true)) => return Ok("Landlock and seccomp".into()),
        Ok((true, false)) => return Ok("Landlock only (no seccomp here)".into()),
        Ok((false, true)) => return Ok("seccomp only (no Landlock here)".into()),
        Ok((false, false)) => "neither Landlock nor seccomp applies here".to_owned(),
        Err(e) => format!("the sandbox failed: {e}"),
    };
    if without_sandbox {
        Ok(format!("NONE ({none}; run anyway: --no-sandbox-i-understand)"))
    } else {
        Err(format!(
            "no sandbox for the plugin's thread ({none}): the plugin doesn't run. \
             To run it anyway, unprotected, pass --no-sandbox-i-understand"
        ))
    }
}

fn state_of(op: &Operation) -> Option<BackendState> {
    op.backend_state()
}

/// The worker: sandbox, load, set up, read accounts, fetch.
fn work(work: Work, to_main: Sender<ToMain>, answers: Receiver<Answer>) {
    let judged = judge((work.sandbox)(&work.online), work.without_sandbox);
    let answers = Rc::new(answers);
    let relay = || Box::new(Relay { to_main: to_main.clone(), answers: Rc::clone(&answers) });
    let backend_id = work.code.plugin.backend_id();
    let mut report = Report {
        sandbox: judged.clone().unwrap_or_else(|_| "none".into()),
        login: String::new(),
        set_up: None,
        accounts: None,
        fetched: None,
        state: None,
        failed_to_start: None,
    };
    if let Err(refused) = judged {
        report.failed_to_start = Some(refused);
        let _ = to_main.send(ToMain::Done(Box::new(report)));
        return;
    }
    let config = HostConfig {
        limits: RuntimeLimits::default(),
        http: egress::Limits::default(),
        destination: work.destination,
        resolver: Box::new(|| Box::new(SystemResolver)),
        today: work.today,
        locale: work.locale,
        log_filter: work.log_filter,
        tap: work.tap,
        extras: kontofux_plugin_host::extras::LeftOut::Fails,
    };
    let runtime = match PluginRuntime::load(work.code, config) {
        Ok(runtime) => runtime,
        Err(e) => {
            report.failed_to_start = Some(e);
            let _ = to_main.send(ToMain::Done(Box::new(report)));
            return;
        }
    };
    let mut backend = PluginBackend::new(runtime);
    let mut state = work.kept.as_ref().map(|kept| BackendState {
        backend: backend_id.clone(),
        login: kept.login.clone(),
        format: kept.format,
        data: kept.data.to_vec(),
        captured_at: Timestamp::now(),
    });
    report.login = match &work.kept {
        Some(kept) => kept.login.clone(),
        None => {
            let login = match kontofux_app::plugins::new_login_ref() {
                Ok(login) => login,
                Err(e) => {
                    report.failed_to_start = Some(format!("no random login reference: {e}"));
                    let _ = to_main.send(ToMain::Done(Box::new(report)));
                    return;
                }
            };
            let op = Operation::new(backend_id.clone(), relay(), None);
            let request = SetupRequest::CreateLogin {
                name: "kontofux-plugin-dev".into(),
                kind: work.kind.clone(),
                login: Some(login.clone()),
            };
            let result = backend.setup(&op, &request).map(drop);
            state = state_of(&op);
            report.set_up = Some(result);
            login
        }
    };
    let connection = ConnectionRef { kind: work.kind, backend_ref: Some(report.login.clone()) };
    if !matches!(report.set_up, Some(Err(_))) {
        let op = Operation::new(backend_id.clone(), relay(), state.clone());
        let result = backend.setup(&op, &SetupRequest::RefreshAccounts { connection: connection.clone() });
        state = state_of(&op).or(state);
        report.accounts = Some(result.and_then(|response| match response {
            SetupResponse::Accounts(accounts) => Ok(accounts),
            _ => Err(BankError::new(kontofux_banking::BankErrorKind::Backend, "not a list of accounts")),
        }));
    }
    if let Some(Ok(accounts)) = &report.accounts {
        let fetch = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: accounts
                .iter()
                .map(|account| AccountFetch {
                    account: account.reference.clone(),
                    balances: true,
                    transactions: Some(DateRange { from: work.from, to: None }),
                    holdings: false,
                    pending_list: true,
                    depot_movements: None,
                })
                .collect(),
            statements: Vec::new(),
            movements_without_tan: false,
        };
        let op = Operation::new(backend_id, relay(), state.clone());
        report.fetched = Some(backend.fetch_account_data(&op, &connection, &fetch));
        state = state_of(&op).or(state);
    }
    report.state = state;
    let _ = to_main.send(ToMain::Done(Box::new(report)));
}

/// The plugin's code, as the plugin host gets it: unsigned, with what its
/// manifest declares granted.
fn plugin_code(manifest: &kontofux_app::plugins::Manifest, code: Vec<u8>) -> PluginCode {
    PluginCode {
        plugin: manifest.id.clone(),
        signer: SignerId::from_bytes([0; 32]),
        version: manifest.version,
        api: manifest.api,
        grant: kontofux_app::plugins::grant(&manifest.permissions),
        code,
    }
}

/// A minimal logger for the run: one line per record on standard error.
struct Logger {
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = kontofux_banking::display::line(&record.args().to_string(), 4096);
            eprintln!("{} {}: {line}", record.level(), record.target());
        }
    }

    fn flush(&self) {}
}

fn install_logger(plugin_log: bool) {
    let level = if plugin_log { log::LevelFilter::Debug } else { log::LevelFilter::Info };
    if log::set_logger(Box::leak(Box::new(Logger { level }))).is_ok() {
        log::set_max_level(level);
    }
}

fn destination(source: &Source) -> Result<(Destination, Reach), String> {
    Ok(match source {
        Source::Live => (Destination::Public, Reach::Services(Vec::new())),
        Source::Replay(_) => (Destination::Offline, Reach::Offline),
        Source::TestServer { address, ca } => {
            let address: SocketAddr = address
                .parse()
                .ok()
                .filter(|address: &SocketAddr| address.ip().is_loopback() && address.port() != 0)
                .ok_or("--test-server must be a loopback address with its port, e.g. 127.0.0.1:4443")?;
            let ca = bundle::read_bounded(ca, MAX_CA_LEN)?;
            (Destination::TestServer { address, ca }, Reach::OnlyPorts(vec![address.port()]))
        }
    })
}

/// The texts seen in the run that are names: of the accounts, their
/// owners, the counterparties and card holders.
fn seen_names(report: &Report) -> Vec<String> {
    let mut seen = Vec::new();
    if let Some(Ok(accounts)) = &report.accounts {
        for account in accounts {
            seen.extend(account.name.clone());
            seen.extend(account.owner.clone());
        }
    }
    if let Some(Ok(fetched)) = &report.fetched {
        for account in &fetched.accounts {
            let Ok(data) = &account.outcome else { continue };
            for transaction in data.transactions.iter().flatten() {
                seen.extend(transaction.counterparty_name.clone());
                seen.extend(transaction.extras.text(keys::CARD_HOLDER).map(str::to_owned));
            }
        }
    }
    seen.sort();
    seen.dedup();
    seen
}

fn print_report(report: &Report) {
    println!("sandbox of the plugin's thread: {}", report.sandbox);
    if let Some(e) = &report.failed_to_start {
        println!("the plugin didn't load: {e}");
        return;
    }
    match &report.set_up {
        Some(Ok(())) => println!("set up: ok (login {})", report.login),
        Some(Err(e)) => println!("set up: failed: {e}"),
        None => println!("set up: skipped, the kept state's login {}", report.login),
    }
    match &report.accounts {
        Some(Ok(accounts)) => {
            println!("accounts: {}", accounts.len());
            for account in accounts {
                println!(
                    "  {} {:?} {} {}",
                    account.reference.backend_ref.as_deref().unwrap_or("?"),
                    account.account_type,
                    account.name.as_deref().unwrap_or("(no name)"),
                    account.reference.iban.as_deref().unwrap_or(""),
                );
            }
        }
        Some(Err(e)) => println!("accounts: failed: {e}"),
        None => {}
    }
    match &report.fetched {
        Some(Ok(fetched)) => {
            for (index, account) in fetched.accounts.iter().enumerate() {
                match &account.outcome {
                    Ok(data) => {
                        let balance = data.booked_balance.as_ref().map(|b| b.amount.to_string()).unwrap_or("-".into());
                        let transactions = data.transactions.as_ref().map_or(0, Vec::len);
                        let incomplete = if data.incomplete { ", incomplete" } else { "" };
                        println!("account {}: balance {balance}, {transactions} transactions{incomplete}", index + 1);
                        for transaction in data.transactions.iter().flatten() {
                            println!(
                                "  {} {:>14} {:?} {}",
                                transaction.booking_date,
                                transaction.amount.to_string(),
                                transaction.status,
                                transaction.counterparty_name.as_deref().unwrap_or(&transaction.purpose)
                            );
                        }
                    }
                    Err(e) => println!("account {}: failed: {e}", index + 1),
                }
            }
        }
        Some(Err(e)) => println!("fetch: failed: {e}"),
        None => {}
    }
}

fn print_event(event: &Event) {
    match event {
        Event::Progress(progress) => eprintln!("progress: {progress:?}"),
        Event::PinChecked { accepted, .. } => {
            eprintln!("the provider {} the secret", if *accepted { "accepted" } else { "refused" })
        }
        other => eprintln!("event: {other:?}"),
    }
}

/// Fails unless the recording directory `dir` is empty.
fn ensure_empty(dir: &std::path::Path) -> Result<(), String> {
    let mut entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    match entries.next() {
        None => Ok(()),
        Some(_) => Err(format!("the recording directory {} is not empty: record into a new one", dir.display())),
    }
}

/// Scrubs, reviews and (if confirmed) writes the recorded exchanges.
fn finish_recording(
    recording: &Recording,
    exchanges: Vec<Exchange>,
    secrets: &Secrets,
    settings: &[(String, String)],
    secret_fields: &[String],
    seen: &[String],
) -> Result<(), String> {
    let mut values: Vec<String> = settings.iter().map(|(_, value)| value.clone()).collect();
    values.extend(recording.scrub.iter().cloned());
    let scrubber = Scrubber::for_recording(secret_pass(secrets), &values, secret_fields);
    let scrubbed: Vec<Exchange> = exchanges.iter().map(|exchange| scrubber.exchange(exchange)).collect();
    drop(exchanges);
    let findings = scrub::review(&scrubbed, seen);
    println!("recorded: {} exchanges", scrubbed.len());
    if findings.is_empty() {
        println!("review: nothing found that still looks personal (read every fixture all the same)");
    } else {
        println!("review: what still looks personal (add --scrub <text> for it, or edit it out later):");
        for finding in &findings {
            println!("  {finding}");
        }
    }
    if !recording.confirmed {
        println!("nothing written: run again with --confirm-scrubbed once the review is clean");
        return Ok(());
    }
    // Nothing is written into a directory with anything in it (another
    // recording's fixtures or scrub.toml): all or nothing.
    ensure_empty(&recording.dir)?;
    let mut written = fixture::write_dir(&recording.dir, &scrubbed).map_err(|e| e.to_string())?;
    if !secret_fields.is_empty() {
        // A replay scrubs its requests the same way.
        let settings = fixture::ScrubSettings { secret_fields: secret_fields.to_vec() };
        written.push(fixture::write_scrub_settings(&recording.dir, &settings).map_err(|e| e.to_string())?);
    }
    for path in written {
        println!("wrote {}", path.display());
    }
    println!("read every fixture before you commit it (docs/plugins.md, \"Fixtures\")");
    Ok(())
}

/// `kontofux-plugin-dev run`.
pub fn run(args: RunArgs) -> Result<bool, String> {
    install_logger(args.log);
    let forbidden = paths::this_user_s_data_dirs()?;
    // Checked before anything is created.
    let state_dir = paths::check_throwaway(&args.state_dir, &forbidden)?;
    let record_dir =
        args.record.as_ref().map(|recording| paths::check_throwaway(&recording.dir, &forbidden)).transpose()?;
    if let Source::Replay(dir) = &args.source {
        paths::check_throwaway(dir, &forbidden)?;
    }
    for dir in std::iter::once(&state_dir).chain(&record_dir) {
        create_private_dir(dir)?;
    }
    if let Some(dir) = &record_dir {
        // Checked before the run, so a live run isn't done in vain.
        ensure_empty(dir)?;
    }
    let manifest_text = bundle::read_manifest(&args.manifest)?;
    let manifest = bundle::parse_manifest(&manifest_text)?;
    let code = bundle::read_code(&args.code)?;
    let settings = PluginSettings::new(
        args.settings
            .iter()
            .map(|(key, value)| kontofux_model::plugin::PluginSetting { key: key.clone(), value: value.clone() }),
    )
    .map_err(|e| format!("the settings: {e:?}"))?;
    let kept = kept::load(&state_dir)?;
    if kept.is_some() {
        eprintln!("using the state kept in {}", state_dir.display());
    }
    let (destination, reach) = destination(&args.source)?;
    let secrets: Secrets = Arc::default();
    let values: Vec<String> = args.settings.iter().map(|(_, value)| value.clone()).collect();
    let (replaying, recording) = match (&args.source, &args.record) {
        (Source::Replay(dir), _) => {
            let replay = Replay::from_dir(dir).map_err(|e| e.to_string())?;
            let mut secret_fields = replay.secret_fields().to_vec();
            secret_fields.extend(args.secret_fields.iter().cloned());
            let tap = Arc::new(Replaying {
                replay: Mutex::new(replay),
                secrets: Arc::clone(&secrets),
                values,
                secret_fields,
                missing: Mutex::default(),
            });
            (Some(tap), None)
        }
        (_, Some(_)) => (None, Some(Arc::new(Recorder::default()))),
        _ => (None, None),
    };
    let tap: Option<Arc<dyn Tap>> = match (&replaying, &recording) {
        (Some(tap), _) => Some(Arc::clone(tap) as Arc<dyn Tap>),
        (_, Some(tap)) => Some(Arc::clone(tap) as Arc<dyn Tap>),
        _ => None,
    };
    let filter_spec = if args.log { Some("plugin=debug".to_owned()) } else { std::env::var(LOG_ENV_VAR).ok() };
    let today = args.today.unwrap_or_else(clock::local_today);
    let from = Date::from_day_number(today.day_number() - i64::from(args.days));
    let sign_in_settings = settings.clone();
    let kind = ConnectionKind::Plugin(PluginLogin {
        plugin: manifest.id.clone(),
        signer: SignerId::from_bytes([0; 32]),
        settings,
    });
    let work_order = Work {
        code: plugin_code(&manifest, code),
        destination,
        tap,
        today,
        locale: clock::locale(|name| std::env::var(name).ok()),
        log_filter: LogFilter::from_spec(filter_spec.as_deref()).0,
        online: reach,
        without_sandbox: args.without_sandbox,
        sandbox: restrict,
        kind,
        kept,
        from,
    };
    if args.without_sandbox {
        eprintln!("WARNING: --no-sandbox-i-understand: if no sandbox applies, the plugin runs UNPROTECTED");
    }
    if matches!(args.source, Source::Live) {
        eprintln!(
            "running {} {} against its live hosts: {}",
            manifest.id,
            manifest.version,
            manifest.permissions.hosts.join(", ")
        );
    }

    let (to_main, from_worker) = mpsc::channel();
    let (to_worker, answers) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("plugin".into())
        .spawn(move || work(work_order, to_main, answers))
        .map_err(|e| format!("can't start the plugin's thread: {e}"))?;
    let report = loop {
        match from_worker.recv() {
            Ok(ToMain::Prompt(Prompt::SignIn(asked))) => {
                let answer = crate::sign_in::sign_in(&manifest, &sign_in_settings, &asked.login, &args.source);
                keep_cookies(&secrets, &answer);
                let _ = to_worker.send(answer);
            }
            Ok(ToMain::Prompt(prompt)) => {
                let (answer, typed) = terminal::answer(&prompt).map_err(|e| format!("can't read the answer: {e}"))?;
                if let Some(typed) = typed {
                    secrets.lock().unwrap_or_else(PoisonError::into_inner).push(typed);
                }
                // A worker gone away ends the loop below.
                let _ = to_worker.send(answer);
            }
            Ok(ToMain::ClosePrompt) => eprintln!("(the prompt was closed)"),
            Ok(ToMain::Event(event)) => print_event(&event),
            Ok(ToMain::Done(report)) => break report,
            Err(_) => {
                let _ = worker.join();
                return Err("the plugin's thread stopped unexpectedly".into());
            }
        }
    };
    let _ = worker.join();
    print_report(&report);

    let mut failed = report.failed();
    if let Some(replaying) = &replaying {
        let missing = replaying.missing.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for request in &missing {
            println!("no recorded exchange for {request}");
        }
        let unused = replaying.replay.lock().unwrap_or_else(PoisonError::into_inner).unused();
        for exchange in &unused {
            println!("unused recorded exchange: {exchange}");
        }
        failed |= !missing.is_empty() || !unused.is_empty();
    }
    if let (Some(recording), Some(tapped), Some(dir)) = (&args.record, &recording, &record_dir) {
        println!("recorded on {today}: replay with --today {today}");
        let exchanges = std::mem::take(&mut *tapped.exchanges.lock().unwrap_or_else(PoisonError::into_inner));
        let recording = Recording { dir: dir.clone(), ..recording.clone() };
        finish_recording(&recording, exchanges, &secrets, &args.settings, &args.secret_fields, &seen_names(&report))?;
    }
    keep_or_remove(&state_dir, args.keep_state, &report)?;
    Ok(!failed)
}

/// Creates `dir` (and what leads to it) if it isn't there, the last one
/// for its owner only.
fn create_private_dir(dir: &Path) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Keeps the login's state for the next run (`--keep-state`), or removes
/// a kept one.
fn keep_or_remove(dir: &Path, keep: bool, report: &Report) -> Result<(), String> {
    if !keep {
        return kept::remove(dir);
    }
    let Some(state) = &report.state else { return Ok(()) };
    let kept = Kept { login: state.login.clone(), format: state.format, data: Zeroizing::new(state.data.clone()) };
    let path = kept::save(dir, &kept)?;
    eprintln!("kept the login's state in {} (not encrypted: delete it when you are done)", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_runs_only_under_a_sandbox_unless_the_developer_says_otherwise() {
        assert_eq!(judge(Ok((true, true)), false), Ok("Landlock and seccomp".into()));
        assert!(judge(Ok((true, false)), false).is_ok());
        assert!(judge(Ok((false, true)), false).is_ok());
        for none in [Ok((false, false)), Err("blocked".to_owned())] {
            let refused = judge(none.clone(), false).unwrap_err();
            assert!(refused.contains("--no-sandbox-i-understand"), "{refused}");
            let anyway = judge(none, true).unwrap();
            assert!(anyway.starts_with("NONE"), "{anyway}");
        }
    }

    /// Where nothing restricts the plugin's thread, the plugin isn't even
    /// loaded (its code here isn't one) and the run fails.
    #[test]
    fn without_a_sandbox_the_plugin_is_not_loaded() {
        let run = |without_sandbox: bool| {
            let work_order = Work {
                code: PluginCode {
                    plugin: kontofux_model::PluginId::new("example").unwrap(),
                    signer: SignerId::from_bytes([0; 32]),
                    version: kontofux_model::PluginVersion { major: 1, minor: 0, patch: 0 },
                    api: kontofux_banking::plugin::PLUGIN_API,
                    grant: kontofux_banking::plugin::PluginGrant {
                        kind: kontofux_model::PluginKind::Aggregator,
                        hosts: vec!["api.example.com".into()],
                        credentials: kontofux_model::PluginCredentials::None,
                        logins: vec![],
                        links: vec![],
                    },
                    code: b"not a component".to_vec(),
                },
                destination: Destination::Offline,
                tap: None,
                today: Date::new(2026, 12, 19).unwrap(),
                locale: "en".into(),
                log_filter: LogFilter::from_spec(None).0,
                online: Reach::Offline,
                without_sandbox,
                sandbox: |_| Ok((false, false)),
                kind: ConnectionKind::Plugin(PluginLogin {
                    plugin: kontofux_model::PluginId::new("example").unwrap(),
                    signer: SignerId::from_bytes([0; 32]),
                    settings: PluginSettings::default(),
                }),
                kept: None,
                from: Date::new(2026, 11, 19).unwrap(),
            };
            let (to_main, from_worker) = mpsc::channel();
            let (_to_worker, answers) = mpsc::channel();
            work(work_order, to_main, answers);
            match from_worker.recv().unwrap() {
                ToMain::Done(report) => report,
                _ => panic!("the report first"),
            }
        };
        let refused = run(false);
        assert!(refused.failed());
        assert!(
            refused.failed_to_start.as_deref().is_some_and(|why| why.contains("no sandbox")),
            "{:?}",
            refused.failed_to_start
        );
        let anyway = run(true);
        assert!(anyway.sandbox.starts_with("NONE"));
        assert!(
            anyway.failed_to_start.as_deref().is_some_and(|why| why.contains("not a plugin component")),
            "loaded (and found no component): {:?}",
            anyway.failed_to_start
        );
    }

    /// The runner links the app's library: its tests run in dev mode, as
    /// every crate's that uses it (its `test-support` feature).
    /// A recording scrubs the session cookies a sign-in brought.
    #[test]
    fn the_sign_in_s_cookies_are_scrubbed() {
        use kontofux_banking::sign_in::{Cookie, Cookies};
        let cookie = Cookie {
            name: "session".into(),
            value: "cookie-value-0123456789".into(),
            domain: "api.example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires: None,
        };
        let cookies = Cookies::for_hosts(vec![cookie], &["api.example.com".to_owned()]).unwrap();
        let secrets: Secrets = Arc::default();
        keep_cookies(&secrets, &Answer::SignIn(kontofux_banking::SignInAnswer::SignedIn(cookies)));
        let scrub = secret_pass(&secrets);
        let scrubbed = scrub("Cookie: session=cookie-value-0123456789");
        assert!(!scrubbed.contains("cookie-value-0123456789"), "{scrubbed}");
    }

    #[test]
    fn tests_run_in_dev_mode() {
        assert!(kontofux_app::dev_mode::is_dev_mode());
    }
}
