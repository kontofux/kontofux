/* bank_service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank operation driver, headless: requests of an application on a
//! demo database run against `kontofux-banking`'s bank service in this
//! process, over pipes, the way they run in the bank helper. The backend is
//! this test's bank on the demo database's offline demo connection (the
//! only connection dev mode runs without the demo bank's certificate),
//! with the offline demo backend's answers where it has them. A scripted
//! shell answers the questions and writes down what it is asked and told.
//! No network, no helper process, temporary directories only.

#[allow(dead_code)]
mod support;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::{poll_fn, Future};
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use kontofux_app::bank_progress::CancelWarning;
use kontofux_app::bank_service::{
    Answering, BankFailure, BankNotice, BankService, BankShell, HelperChannels, HelperLauncher, HelperProcess,
    OutcomeRecorder, ProgressCancel, ProgressView, Question, Reply,
};
use kontofux_app::change::Change;
use kontofux_app::host::{Host, LocalFuture};
use kontofux_banking::protocol::PromptId;
use kontofux_banking::sandbox::{LandlockReport, SandboxReport, SeccompReport};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::types::{AccountFetchResult, ConnectionRef, FetchRequest};
use kontofux_banking::{
    AccountData, Answer, BankBackend, BankError, BankErrorKind, Capabilities, Event, Operation, OrderRequest,
    OrderResult, PaymentOutcome, PreparedOrder, Prompt, Request, Response, Secret, SecretPrompt, Severity,
    TanChallenge, TanPrompt,
};
use kontofux_banking_app::payments::{self, Delivery};
use kontofux_banking_app::sync::{self, SyncOptions, SyncScope};
use kontofux_banking_demo::DemoBackend;
use kontofux_core::{
    generate_end_to_end_reference, offline_demo, BackendId, BankExtras, Currency, Database, Date, LoginSecret, Money,
    PaymentDraft, PaymentOrderKind, PaymentOrderState, PaymentRules, PinChange, Timestamp,
};
use kontofux_platform::helper::{Input, Output};

use support::{Fixture, PASSWORD};

/// The PIN the test bank accepts, and a TAN.
const PIN: &str = "4711";
const TAN: &str = "123456";

/// How long a test waits for the bank's threads.
const PATIENCE: Duration = Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// The bank
// ---------------------------------------------------------------------------

/// What the test bank does and what it saw; shared with the service
/// threads.
#[derive(Default)]
struct Bank {
    /// Requests that reached the backend.
    requests: usize,
    /// The PINs and TANs it received, in order.
    received: Vec<String>,
    /// While set, an order that is about to leave tells the test through
    /// the first and waits for the second before it goes.
    leaving: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

/// The backend: the offline demo backend's capabilities and order checks,
/// with a PIN it checks, a TAN for every sync and a checkpoint before an
/// order leaves. Its id is the one the helper's mode is for: the offline
/// demo backend's for the demo connection, another for requests without a
/// connection (capabilities), as the helper runs the kontofux-fints
/// backend then.
struct TestBackend {
    id: BackendId,
    bank: Arc<Mutex<Bank>>,
    demo: DemoBackend,
}

impl TestBackend {
    /// Asks for the demo login's PIN and reports the verdict, as a bank's
    /// backend does once per dialog; a wrong PIN ends the operation.
    fn log_in(&self, op: &Operation) -> Result<(), BankError> {
        let prompt = SecretPrompt {
            text: "PIN".into(),
            min_len: 1,
            max_len: 20,
            numeric: false,
            login: Some(offline_demo::LOGIN.into()),
        };
        let pin = op.ask_secret(prompt)?;
        lock(&self.bank).received.push(pin.expose().to_owned());
        let accepted = pin.expose() == PIN;
        op.emit(Event::PinChecked { login: offline_demo::LOGIN.into(), accepted });
        if accepted {
            Ok(())
        } else {
            Err(BankError::new(BankErrorKind::BadCredentials, "9931").with_bank_message("PIN falsch"))
        }
    }

    fn ask_tan(&self, op: &Operation) -> Result<(), BankError> {
        let prompt = TanPrompt {
            text: "TAN".into(),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
        };
        let tan = op.ask_tan(prompt)?;
        lock(&self.bank).received.push(tan.expose().to_owned());
        Ok(())
    }
}

impl BankBackend for TestBackend {
    fn id(&self) -> BackendId {
        self.id.clone()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities { backend: self.id(), ..self.demo.capabilities()? })
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<Vec<AccountFetchResult>, BankError> {
        lock(&self.bank).requests += 1;
        self.log_in(op)?;
        op.emit(Event::Log { severity: Severity::Info, text: "Umsätze werden abgerufen".into() });
        self.ask_tan(op)?;
        Ok(fetch
            .accounts
            .iter()
            .map(|asked| AccountFetchResult {
                account: asked.account.clone(),
                outcome: Ok(AccountData {
                    transactions: asked.transactions.map(|_| Vec::new()),
                    read_range: asked.transactions,
                    ..AccountData::default()
                }),
            })
            .collect())
    }

    fn prepare_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        self.demo.prepare_order(op, connection, order)
    }

    fn submit_order(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        order: &OrderRequest,
        _prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        lock(&self.bank).requests += 1;
        self.log_in(op)?;
        // What the backend must remember once the order has left.
        op.store_state(offline_demo::LOGIN, 1, b"before the order leaves".to_vec());
        op.checkpoint()?;
        let leaving = lock(&self.bank).leaving.take();
        if let Some((tell, go_on)) = leaving {
            let _ = tell.send(());
            let _ = go_on.recv();
        }
        self.ask_tan(op)?;
        Ok(OrderResult {
            order_ref: order.order_ref(),
            outcome: PaymentOutcome::Accepted,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: BankExtras::default(),
        })
    }
}

// ---------------------------------------------------------------------------
// The "helper": the bank service on a thread, over pipes
// ---------------------------------------------------------------------------

/// How a service thread ended: `Some(code)` once it did.
#[derive(Default)]
struct Ended {
    code: Option<i32>,
    waiting: Vec<Waker>,
}

/// The service thread, as the driver handles a helper process.
struct ServiceThread {
    ended: Arc<Mutex<Ended>>,
}

impl HelperProcess for ServiceThread {
    fn kill(&self) -> io::Result<()> {
        // A thread can't be killed: the tests never need it (no timer of a
        // deadline or grace period fires in them).
        Ok(())
    }

    fn has_ended(&self) -> bool {
        lock(&self.ended).code.is_some()
    }

    fn exit_code(&self) -> Option<i32> {
        lock(&self.ended).code
    }

    fn wait(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let ended = Arc::clone(&self.ended);
        Box::pin(poll_fn(move |context| {
            let mut ended = lock(&ended);
            if ended.code.is_some() {
                return Poll::Ready(());
            }
            ended.waiting.push(context.waker().clone());
            Poll::Pending
        }))
    }
}

/// How a helper was started: its arguments and environment.
type Started = (Vec<OsString>, Vec<(OsString, OsString)>);

/// Starts the bank service with a [`TestBackend`] on a thread instead of
/// the helper, reporting `sandbox`; writes down how it was started.
struct InProcessLauncher {
    bank: Arc<Mutex<Bank>>,
    sandbox: SandboxReport,
    today: Date,
    started: RefCell<Vec<Started>>,
}

impl HelperLauncher for InProcessLauncher {
    fn start(&self, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Result<HelperChannels, String> {
        let pipe = || io::pipe().map_err(|e| e.to_string());
        let (requests, to_service) = pipe()?;
        let (from_service, responses) = pipe()?;
        let (log, log_writer) = pipe()?;
        let demo = DemoBackend::on(self.today);
        let offline = args.iter().any(|arg| arg == "--demo-offline");
        let id = if offline { demo.id() } else { BackendId::new("testfints").unwrap() };
        self.started.borrow_mut().push((args, environment));
        let backend = TestBackend { id, bank: Arc::clone(&self.bank), demo };
        let config = ServiceConfig { sandbox: self.sandbox.clone(), ..ServiceConfig::default() };
        let ended = Arc::new(Mutex::new(Ended::default()));
        let ending = Arc::clone(&ended);
        thread::spawn(move || {
            let served = serve(backend, requests, responses, config);
            drop(log_writer);
            let mut ended = lock(&ending);
            ended.code = Some(if served.is_ok() { 0 } else { 1 });
            ended.waiting.drain(..).for_each(Waker::wake);
        });
        Ok(HelperChannels {
            input: Input::from_writer(to_service).map_err(|e| e.to_string())?,
            output: Output::from_reader(from_service).map_err(|e| e.to_string())?,
            log: Output::from_reader(log).map_err(|e| e.to_string())?,
            process: Box::new(ServiceThread { ended }),
        })
    }
}

fn full_sandbox() -> SandboxReport {
    SandboxReport::Applied {
        landlock: Some(LandlockReport { abi: 6, network: true, scoped: true }),
        seccomp: Some(SeccompReport { unix_sockets_for: Vec::new() }),
    }
}

// ---------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------

/// How the scripted user answers the next question.
enum Scripted {
    /// Types this PIN or TAN (and checks "Remember PIN" or not).
    Types(&'static str, bool),
    /// Leaves the question open until it is withdrawn.
    LeavesOpen,
}

/// A progress dialog that writes down what it is told.
#[derive(Default)]
struct View {
    calls: RefCell<Vec<String>>,
}

impl ProgressView for View {
    fn present(&self) {
        self.calls.borrow_mut().push("present".into());
    }

    fn close(&self) {
        self.calls.borrow_mut().push("close".into());
    }

    fn begin_run(&self, warning: CancelWarning) {
        self.calls.borrow_mut().push(format!("begin run {warning:?}"));
    }

    fn set_subtitle(&self, text: Option<String>) {
        self.calls.borrow_mut().push(format!("subtitle {text:?}"));
    }

    fn set_cancelling(&self) {
        self.calls.borrow_mut().push("cancelling".into());
    }

    fn add_line(&self, _: Severity, text: String) {
        self.calls.borrow_mut().push(format!("line {text}"));
    }
}

/// Answers from a script; declines once it runs out.
#[derive(Default)]
struct Shell {
    script: RefCell<VecDeque<Scripted>>,
    asked: RefCell<Vec<Question>>,
    open: RefCell<HashMap<PromptId, oneshot::Sender<Reply>>>,
    withdrawn: RefCell<Vec<PromptId>>,
    told: RefCell<Vec<BankNotice>>,
    views: RefCell<Vec<(CancelWarning, Rc<View>)>>,
    finished: Cell<usize>,
}

impl Shell {
    fn answers(&self, script: impl IntoIterator<Item = Scripted>) {
        self.script.borrow_mut().extend(script);
    }

    /// The kinds of the questions asked so far, and whether "Remember PIN"
    /// came with them.
    fn asked(&self) -> Vec<(&'static str, bool)> {
        let kind = |prompt: &Prompt| match prompt {
            Prompt::Secret(_) => "pin",
            Prompt::Tan(_) => "tan",
            Prompt::Decoupled(_) => "decoupled",
            Prompt::PayeeVerification(_) => "payee",
        };
        self.asked.borrow().iter().map(|question| (kind(&question.prompt), question.remember.is_some())).collect()
    }
}

impl BankShell for Shell {
    fn ask(&self, id: PromptId, question: Question) -> Answering {
        self.asked.borrow_mut().push(question);
        match self.script.borrow_mut().pop_front() {
            Some(Scripted::Types(text, remember)) => {
                let reply = Reply { answer: Answer::Secret(Secret::new(text.into())), remember };
                Box::pin(std::future::ready(reply))
            }
            Some(Scripted::LeavesOpen) => {
                let (reply, replied) = oneshot::channel();
                self.open.borrow_mut().insert(id, reply);
                Box::pin(async move { replied.await.unwrap_or_else(|_| Reply::declined()) })
            }
            None => Box::pin(std::future::ready(Reply::declined())),
        }
    }

    fn withdraw(&self, id: PromptId) {
        self.withdrawn.borrow_mut().push(id);
        if let Some(reply) = self.open.borrow_mut().remove(&id) {
            let _ = reply.send(Reply::declined());
        }
    }

    fn progress_view(&self, warning: CancelWarning, _cancel: ProgressCancel) -> Rc<dyn ProgressView> {
        let view = Rc::new(View::default());
        self.views.borrow_mut().push((warning, Rc::clone(&view)));
        view
    }

    fn tell(&self, notice: BankNotice) -> LocalFuture {
        self.told.borrow_mut().push(notice);
        Box::pin(std::future::ready(()))
    }

    fn operation_finished(&self) {
        self.finished.set(self.finished.get() + 1);
    }
}

// ---------------------------------------------------------------------------
// The set-up
// ---------------------------------------------------------------------------

/// An application on an unlocked demo database with its bank service.
struct Banking {
    fixture: Fixture,
    shell: Rc<Shell>,
    launcher: Rc<InProcessLauncher>,
    bank: Arc<Mutex<Bank>>,
    service: Rc<BankService>,
    today: Date,
}

impl Banking {
    fn new(label: &str, sandbox: SandboxReport) -> Self {
        let today = kontofux_platform::time::today();
        let fixture = Fixture::unlocked_with(label, Some(today));
        let shell = Rc::new(Shell::default());
        let bank = Arc::new(Mutex::new(Bank::default()));
        let launcher =
            Rc::new(InProcessLauncher { bank: Arc::clone(&bank), sandbox, today, started: RefCell::default() });
        let service = BankService::with_launcher(&fixture.app, shell.clone(), launcher.clone());
        Banking { fixture, shell, launcher, bank, service, today }
    }

    /// Runs `request` to its end.
    fn run(&self, request: Request) -> Result<Response, BankFailure> {
        let service = Rc::clone(&self.service);
        self.fixture.host.wait(async move { service.run(request).await })
    }

    /// The demo connection's id.
    fn connection_id(&self) -> u64 {
        self.read(|database| {
            database.bank_connections.iter().find(|stored| stored.backend_ref.as_deref() == Some("demo")).unwrap().id
        })
    }

    fn read<R>(&self, read: impl FnOnce(&Database) -> R) -> R {
        self.fixture.app.with_database(read).expect("unlocked")
    }

    /// Stores `pin` as the demo connection's remembered PIN.
    fn remember_pin(&self, pin: &str) {
        let id = self.connection_id();
        let pin = LoginSecret::new(pin.into()).unwrap();
        self.fixture.app.mutate(Change::Hidden, |database| {
            database.change_pin_storage(id, PinChange::Remember);
            database.change_pin_storage(id, PinChange::Accepted(pin));
        });
    }

    fn stored_pin(&self) -> Option<String> {
        let id = self.connection_id();
        self.read(|database| {
            let connection = database.bank_connections.iter().find(|stored| stored.id == id).unwrap();
            connection.pin.stored().map(|pin| pin.expose().to_owned())
        })
    }

    /// The sync of every account of the demo connection.
    fn sync_request(&self) -> Request {
        let operations = self.fixture.host.wait({
            let service = Rc::clone(&self.service);
            async move { service.capabilities().await }
        });
        let options = SyncOptions { today: self.today, history_from: None };
        let plans = self.read(|database| sync::plan(database, SyncScope::All, options, operations.unwrap().operations));
        assert_eq!(plans.len(), 1, "the demo connection");
        plans[0].request()
    }

    fn bank(&self) -> MutexGuard<'_, Bank> {
        lock(&self.bank)
    }
}

impl Drop for Banking {
    fn drop(&mut self) {
        // Nothing the driver started is left behind.
        if !thread::panicking() {
            assert!(!self.service.is_busy());
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn a_sync_asks_for_the_pin_and_a_tan_and_returns_the_accounts() {
    let banking = Banking::new("bank-sync", full_sandbox());
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);

    let response = banking.run(request);

    assert!(matches!(response, Ok(Response::AccountData(ref accounts)) if !accounts.is_empty()), "{response:?}");
    assert_eq!(banking.shell.asked(), [("pin", true), ("tan", false)], "\"Remember PIN\" with the PIN only");
    let asked = banking.shell.asked.borrow();
    let pin = asked[0].pin.as_ref().expect("the PIN dialog names the connection");
    assert_eq!(pin.name.as_deref(), Some(offline_demo::CONNECTION_NAME));
    assert!(asked.iter().all(|question| question.order.is_none()), "a sync sends no order");
    assert_eq!(banking.bank().received, [PIN, TAN]);
    // The capabilities and the sync, each in a helper of its own with the
    // allow-listed environment only; the sync in the offline demo mode.
    let started = banking.launcher.started.borrow();
    assert_eq!(started.len(), 2);
    let (sync_args, _) = &started[1];
    assert!(sync_args.iter().any(|arg| arg == "--demo-offline"), "{sync_args:?}");
    assert!(!sync_args.iter().any(|arg| arg == "--connect-port" || arg == "--demo-bank"), "{sync_args:?}");
    for (_, environment) in started.iter() {
        let allowed = ["KONTOFUX_LOG", "KONTOFUX_BANK_HELPER_SANDBOX", "LANG", "LANGUAGE", "TZ"];
        for (name, _) in environment {
            let name = name.to_str().unwrap();
            assert!(allowed.contains(&name) || name.starts_with("LC_"), "{name} reached the helper");
        }
    }
    // The bank's log line made the progress due: presented then (the PIN
    // was answered, the TAN not asked yet), closed at the end.
    let views = banking.shell.views.borrow();
    let (warning, view) = views.last().unwrap();
    assert_eq!(*warning, CancelWarning::None);
    assert_eq!(view.calls.borrow().as_slice(), ["present", "line Umsätze werden abgerufen", "close"]);
    assert_eq!(banking.shell.finished.get(), 2);
    assert!(banking.shell.told.borrow().is_empty());
    assert!(banking.service.debug_info().contains("Bank helper sandbox: "), "{}", banking.service.debug_info());
}

#[test]
fn a_cancelled_operation_withdraws_its_question_and_sends_nothing_more() {
    let banking = Banking::new("bank-cancel", full_sandbox());
    let request = banking.sync_request();
    banking.shell.answers([Scripted::LeavesOpen]);
    let result = Rc::new(RefCell::new(None));
    let service = Rc::clone(&banking.service);
    let slot = Rc::clone(&result);
    banking.fixture.host.spawn(Box::pin(async move {
        slot.replace(Some(service.run(request).await));
    }));
    banking.fixture.host.run_until(|| !banking.shell.open.borrow().is_empty());
    let asked = *banking.shell.open.borrow().keys().next().unwrap();

    banking.service.cancel();
    banking.fixture.host.run_until(|| result.borrow().is_some());

    let failure = result.take().unwrap().unwrap_err();
    assert!(failure.is_cancelled(), "{failure:?}");
    assert_eq!(banking.shell.withdrawn.borrow().as_slice(), [asked]);
    assert!(banking.bank().received.is_empty(), "nothing was answered");
    let views = banking.shell.views.borrow();
    assert!(views.last().unwrap().1.calls.borrow().contains(&"cancelling".to_owned()));
    assert!(!banking.service.is_busy());
}

#[test]
fn a_helper_without_any_sandbox_gets_no_request() {
    let banking = Banking::new("bank-no-sandbox", SandboxReport::Applied { landlock: None, seccomp: None });

    let result = banking.run(Request::Capabilities);

    assert!(matches!(result, Err(BankFailure::NoSandbox)), "{result:?}");
    assert_eq!(banking.bank().requests, 0);
    assert!(banking.shell.asked.borrow().is_empty());
    assert!(banking.service.debug_info().contains("Bank helper sandbox: "), "{}", banking.service.debug_info());
    assert_eq!(banking.service.known_capabilities(), None);
}

#[test]
fn reduced_protection_is_told_once_per_run() {
    let reduced = SandboxReport::Applied { landlock: None, seccomp: Some(SeccompReport { unix_sockets_for: vec![] }) };
    let banking = Banking::new("bank-reduced", reduced);

    // Two helpers: the capabilities, then the sync.
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
    banking.run(request).unwrap();

    assert_eq!(banking.shell.told.borrow().as_slice(), [BankNotice::ReducedProtection]);
}

#[test]
fn a_remembered_pin_is_sent_for_its_login_without_asking() {
    let banking = Banking::new("bank-pin-accepted", full_sandbox());
    banking.remember_pin(PIN);
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(TAN, false)]);

    let response = banking.run(request);

    assert!(response.is_ok(), "{response:?}");
    assert_eq!(banking.shell.asked(), [("tan", false)], "only the TAN is asked");
    assert_eq!(banking.bank().received, [PIN, TAN]);
    assert_eq!(banking.stored_pin().as_deref(), Some(PIN));
    assert!(banking.shell.told.borrow().is_empty());
}

#[test]
fn a_remembered_pin_the_bank_rejects_is_deleted_and_the_user_told() {
    let banking = Banking::new("bank-pin-rejected", full_sandbox());
    banking.remember_pin("0000");
    let request = banking.sync_request();

    let result = banking.run(request);

    let failure = result.unwrap_err();
    assert!(matches!(&failure, BankFailure::Bank(error) if error.kind == BankErrorKind::BadCredentials), "{failure:?}");
    assert!(banking.shell.asked.borrow().is_empty(), "the stored PIN was sent, nobody asked");
    assert_eq!(banking.bank().received, ["0000"]);
    assert_eq!(banking.stored_pin(), None, "deleted");
    assert_eq!(banking.shell.told.borrow().as_slice(), [BankNotice::StoredPinRejected]);
    // The next operation asks again, saying why.
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, true), Scripted::Types(TAN, false)]);
    banking.run(request).unwrap();
    assert_eq!(banking.shell.asked(), [("pin", true), ("tan", false)]);
    assert_eq!(banking.stored_pin().as_deref(), Some(PIN), "remembered again once accepted");
}

/// Records the outcome of the order being sent, as the payment dialog does.
struct OrderRecorder {
    order_id: u64,
}

impl OutcomeRecorder for OrderRecorder {
    fn record(&self, database: &mut Database, outcome: &Result<Response, BankError>) {
        let delivery = match outcome {
            Ok(response) => Delivery::Answered(response.clone()),
            Err(_) => Delivery::Failed,
        };
        payments::finish_sending(database, self.order_id, delivery, Timestamp::now()).unwrap();
    }
}

#[test]
fn an_order_leaves_only_once_its_state_is_saved() {
    let banking = Banking::new("bank-order", full_sandbox());
    let app = banking.fixture.app.clone();
    let host = Rc::clone(&banking.fixture.host);
    // The order as the payment dialog validates, prepares and reviews it.
    let account = banking.read(|database| database.account_by_iban(offline_demo::ACCOUNTS[0].iban).unwrap().id);
    let draft = PaymentDraft {
        account_id: account,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE53123456780000004300".into(),
        payee_bic: None,
        amount: Money::from_minor(12_345, Currency::EUR),
        purpose: "Rechnung 4711".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: banking.today, instant_transfers: false, dated_transfers: false };
    let mut order =
        kontofux_core::PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, Timestamp::now())
            .unwrap();
    let prepare = app.mutate(Change::Hidden, |database| payments::prepare_request(database, &mut order)).unwrap();
    let Ok(Response::Prepared(prepared)) = banking.run(prepare.unwrap()) else { panic!("prepared") };
    banking.read(|database| payments::check_prepared(database, &order, &prepared)).unwrap();
    let (order_id, request) = app
        .mutate(Change::Hidden, |database| payments::begin_sending(database, order, prepared, Timestamp::now()))
        .unwrap()
        .unwrap();
    let (tell, leaving) = mpsc::channel();
    let (go_on, wait) = mpsc::channel();
    banking.bank().leaving = Some((tell, wait));
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
    assert!(host.wait(app.flush()));
    banking.fixture.recorder.forget();

    let result = Rc::new(RefCell::new(None));
    let service = Rc::clone(&banking.service);
    let slot = Rc::clone(&result);
    let session = app.hold_session_for_order();
    host.spawn(Box::pin(async move {
        let recorder = OrderRecorder { order_id };
        slot.replace(Some(service.run_recording(request, &recorder, &session).await));
    }));
    // Until the backend is about to let the order go.
    let deadline = Instant::now() + PATIENCE;
    while leaving.try_recv().is_err() {
        assert!(Instant::now() < deadline, "the order never got to leave");
        host.run_ready();
        thread::sleep(Duration::from_millis(1));
    }

    // Its state was stored and saved first: what is on disk now has it.
    let heard = banking.fixture.recorder.heard();
    assert_eq!(heard, ["changed Hidden", "saved: true"], "the checkpoint's change, then its save");
    assert!(!app.save_busy());
    let copy = banking.fixture.app.dirs().database_path().with_extension("copy");
    std::fs::copy(banking.fixture.app.dirs().database_path(), &copy).unwrap();
    let on_disk = kontofux_core::open_database(&copy, PASSWORD).unwrap();
    let backend = BackendId::new(offline_demo::BACKEND_ID).unwrap();
    let state = on_disk.database.backend_state(&backend, offline_demo::LOGIN).expect("the checkpoint's state");
    assert_eq!(state.data, b"before the order leaves");
    assert_eq!(*on_disk.database.payment_order(order_id).unwrap().state(), PaymentOrderState::Sending);
    drop(on_disk);
    std::fs::remove_file(&copy).unwrap();
    go_on.send(()).unwrap();
    host.run_until(|| result.borrow().is_some());

    assert!(matches!(result.take().unwrap(), Ok(Response::Order(_))));
    assert_eq!(
        banking.read(|database| database.payment_order(order_id).unwrap().state().clone()),
        PaymentOrderState::Accepted
    );
    assert_eq!(banking.bank().received, [PIN, TAN]);
    assert_eq!(banking.bank().requests, 1, "sent once");
    // An order shows its own progress, with the warning about cancelling.
    assert_eq!(banking.shell.views.borrow().last().unwrap().0, CancelWarning::OrderOutcome);
    let asked = banking.shell.asked.borrow();
    assert!(asked.iter().any(|question| question.order.is_some()), "the TAN restates the order");
}
