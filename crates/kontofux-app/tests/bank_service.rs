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
//! The host's clock moves only when a test says so: the driver's deadlines
//! and grace periods are tested without waiting for them. No network, no
//! helper process, temporary directories only.

#[allow(dead_code)]
mod support;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::{poll_fn, Future};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use kontofux_app::bank_progress::{BeforeOrder, CancelWarning, StepNames};
use kontofux_app::bank_prompts::OrderContext;
use kontofux_app::bank_service::{
    Answering, BankFailure, BankNotice, BankService, BankShell, HelperChannels, HelperLauncher, HelperProcess,
    OutcomeRecorder, ProgressCancel, ProgressView, Question, Reply, WindowLauncher,
};
use kontofux_app::bank_sync::SyncReport;
use kontofux_app::change::Change;
use kontofux_app::host::{Host, LocalFuture};
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::sign_in_window::{AccessibilityChannel, Companion, ScreenReading, SignInCommand, SignInTrust};
use kontofux_banking::framing;
use kontofux_banking::protocol::{PromptId, ServiceMessage};
use kontofux_banking::sandbox::{LandlockReport, SandboxReport, SeccompReport};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::sign_in::{Cookie, Cookies, WindowEnd, WindowNetwork, WindowReply, WindowRequest};
use kontofux_banking::types::{AccountFetchResult, AccountRef, ConnectionRef, FetchRequest};
use kontofux_banking::{
    AccountData, AccountHeldOrders, AccountStatements, AccountStatementsResult, Answer, BankBackend, BankError,
    BankErrorKind, Capabilities, DecoupledPrompt, Event, FetchedData, HeldListing, HeldOrdersFetch, InstantAnswer,
    InstantOrder, InstantOutcome, Interrupted, Operation, OrderRequest, OrderResult, PaymentOutcome, PreparedOrder,
    Progress, Prompt, Request, Response, Secret, SecretPrompt, Severity, SignInAnswer, SignInPrompt, Statement,
    StatementsRequest, SyncHeldOrders, SyncStatements, SyncStatementsResult, TanChallenge, TanPrompt,
};
use kontofux_banking_app::payments::{self, Delivery};
use kontofux_banking_app::statements::StatementScope;
use kontofux_banking_app::sync::{self, ConnectionPlan, SyncOptions, SyncScope};
use kontofux_banking_demo::DemoBackend;
use kontofux_core::extras::keys;
use kontofux_core::{
    generate_end_to_end_reference, offline_demo, Availability, BackendId, BankExtras, BankService as Offer, Currency,
    Database, Date, ExemptionChange, ExemptionList, HeldAttempt, HeldExemptionOrder, HeldFetching, HeldKind, HeldList,
    HeldOutcome, HeldPayment, InstantStatus, ListedTransfer, LoginSecret, MaritalStatus, Money, MoreServices,
    PaymentDraft, PaymentOrder, PaymentOrderKind, PaymentOrderState, PaymentRules, PinChange, StatementOutcome,
    StatementSchedule, Timestamp, TrustedPayeeList, TrustedPayeeOrder,
};
use kontofux_platform::helper::{Input, Output};

use support::{Fixture, PASSWORD};

/// The PIN the test bank accepts, and a TAN.
const PIN: &str = "4711";
const TAN: &str = "123456";

/// How long a test waits for the bank's threads.
const PATIENCE: Duration = Duration::from_secs(60);

/// The driver's times (`driver.rs`): how long the helper may take to answer
/// the handshake, to stop after a Cancel, and to exit after the session.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const CANCEL_GRACE: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Just before one of them.
const MOMENT: Duration = Duration::from_millis(1);

/// Where the test bank waits for the test (see [`Bank::pause`]): an order
/// about to leave, after its checkpoint;
const LEAVING: &str = "leaving";
/// a sync after the PIN, before its TAN;
const BEFORE_TAN: &str = "before the TAN";
/// a sync's approval while it is open, and once it was closed;
const APPROVAL_OPEN: &str = "approval open";
const APPROVAL_CLOSED: &str = "approval closed";
/// a sync after its account data and lists of held orders, before its
/// electronic statements;
const BEFORE_STATEMENTS: &str = "before the statements";
/// a query of the capabilities;
const CAPABILITIES: &str = "capabilities";
/// the "helper" before its first question reaches the app: then it
/// delivers it, closes its output and tells the test again.
const ASKED_AND_GONE: &str = "asked and gone";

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
    /// A sync asks for an approval on another device instead of a TAN, and
    /// closes it itself (the bank got the approval).
    approval: bool,
    /// What it does with a request for electronic statements.
    statements: Statements,
    /// It refuses the lists of the orders it holds.
    refuses_lists: bool,
    /// What it says about an instant transfer it is asked about; nothing if
    /// `None`.
    instant_outcome: Option<InstantOutcome>,
    /// It turns every login away with an error of this kind.
    login_fails: Option<BankErrorKind>,
    /// It gives these lists only with a TAN.
    lists_want_tan: bool,
    /// Before any order it says that it reads the trusted recipients, and
    /// asks for a TAN then.
    reads_list_first: bool,
    /// It wants a TAN for the login before an order.
    login_wants_tan: bool,
    /// The statements the app kept ([`Operation::store_statements`]).
    acknowledged: Vec<u32>,
    /// Where the bank waits for the test, by name; see [`Bank::pause`].
    gates: HashMap<&'static str, Gate>,
}

/// What the test bank does when it is asked for electronic statements.
#[derive(Default, Clone, Copy)]
enum Statements {
    /// One per account, numbered by its place in the request from 1 on.
    #[default]
    OneEach,
    /// The same, once a TAN is entered for each account; along with a sync
    /// the user may skip it.
    AsksForTan,
    /// Asks for a TAN like `AsksForTan`, but reports it skipped however the
    /// user answered: a broken or hostile helper.
    ClaimsSkipped,
    Refuses,
}

/// The bank's side of a [`Waypoint`].
struct Gate {
    reached: mpsc::Sender<()>,
    go_on: mpsc::Receiver<()>,
}

/// The test's side of a [`Gate`]: hears when the bank got there, lets it go
/// on (also when dropped).
struct Waypoint {
    reached: mpsc::Receiver<()>,
    go_on: mpsc::Sender<()>,
}

impl Waypoint {
    fn go_on(&self) {
        self.go_on.send(()).unwrap();
    }
}

impl Bank {
    /// If the test set a gate `at`: tells it the bank got there and waits
    /// until it lets the bank go on. Only once per gate.
    fn pause(bank: &Mutex<Bank>, at: &str) {
        let gate = lock(bank).gates.remove(at);
        if let Some(gate) = gate {
            let _ = gate.reached.send(());
            let _ = gate.go_on.recv();
        }
    }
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
        if let Some(kind) = lock(&self.bank).login_fails {
            return Err(BankError::new(kind, "not now"));
        }
        op.emit(Event::PinChecked { login: offline_demo::LOGIN.into(), accepted });
        if accepted {
            Ok(())
        } else {
            Err(BankError::new(BankErrorKind::BadCredentials, "9931").with_bank_message("PIN falsch"))
        }
    }

    /// Hands the statement of the request's account `index` to the app;
    /// `None` if the user skipped the TAN the bank asked for (`skippable`:
    /// along with a sync).
    fn hand_over(&self, op: &Operation, index: u32, skippable: bool) -> Result<Option<AccountStatements>, BankError> {
        op.emit(Event::Progress(Progress::Statements { account: index }));
        let does = lock(&self.bank).statements;
        match does {
            Statements::AsksForTan => match self.ask_tan(op, skippable) {
                Ok(()) => {}
                Err(Interrupted::Skipped) => return Ok(None),
                Err(reason) => return Err(reason.into()),
            },
            Statements::ClaimsSkipped => match self.ask_tan(op, skippable) {
                Ok(()) => {}
                Err(_) => return Ok(None),
            },
            Statements::Refuses => return Err(BankError::new(BankErrorKind::Rejected, "9010")),
            Statements::OneEach => {}
        }
        let statement = Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: format!("%PDF-1.7 {index}").into_bytes(),
            year: Some(2026),
            number: Some(index + 1),
            period_start: None,
            period_end: None,
            extras: BankExtras::default(),
        };
        op.store_statements(index, vec![statement])?;
        lock(&self.bank).acknowledged.push(index + 1);
        Ok(Some(AccountStatements::default()))
    }

    /// The lists of the request's place `index`: no standing orders, and one
    /// scheduled transfer.
    fn held_orders(&self, op: &Operation, index: u32, asked: &HeldOrdersFetch) -> AccountHeldOrders {
        enum Given {
            List,
            NeedsTan,
            Refused,
            Interrupted(Interrupted),
        }
        fn list<T>(given: Given, orders: Vec<T>) -> SyncHeldOrders<T> {
            match given {
                Given::List => SyncHeldOrders::Read(HeldListing::all(orders)),
                Given::NeedsTan => SyncHeldOrders::NeedsTan,
                Given::Refused => SyncHeldOrders::failed(BankError::new(BankErrorKind::Rejected, "9010")),
                Given::Interrupted(Interrupted::Skipped) => SyncHeldOrders::Skipped,
                Given::Interrupted(_) => SyncHeldOrders::NotTried,
            }
        }
        // Whether the bank gives a list; asks for its TAN if that may be.
        let given = || {
            let (refused, wants_tan) = {
                let bank = lock(&self.bank);
                (bank.refuses_lists, bank.lists_want_tan)
            };
            match (refused, wants_tan, asked.ask_for_tan) {
                (true, ..) => Given::Refused,
                (false, true, true) => self.ask_tan(op, true).map_or_else(Given::Interrupted, |()| Given::List),
                (false, true, false) => Given::NeedsTan,
                (false, false, _) => Given::List,
            }
        };
        let transfer = || ListedTransfer {
            payment: HeldPayment {
                payee_name: "Erika Mustermann".into(),
                payee_iban: "DE53123456780000004300".into(),
                payee_bic: None,
                amount: Money::from_minor(12_345, Currency::EUR),
                purpose: format!("Rechnung {index}"),
                end_to_end_reference: None,
            },
            execution_date: Date::new(2030, 1, 2).unwrap(),
            change: Availability::Offered,
            delete: Availability::Offered,
            backend_ref: None,
            extras: BankExtras::default(),
        };
        AccountHeldOrders {
            account: asked.account.clone(),
            standing_orders: asked.standing_orders.then(|| {
                op.emit(Event::Progress(Progress::StandingOrders { account: index }));
                list(given(), vec![])
            }),
            scheduled_transfers: asked.scheduled_transfers.then(|| {
                op.emit(Event::Progress(Progress::ScheduledTransfers { account: index }));
                list(given(), vec![transfer()])
            }),
        }
    }

    fn ask_tan(&self, op: &Operation, skippable: bool) -> Result<(), Interrupted> {
        let prompt = TanPrompt {
            text: "TAN".into(),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
            skippable,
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
        Bank::pause(&self.bank, CAPABILITIES);
        Ok(Capabilities { backend: self.id(), ..self.demo.capabilities()? })
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        lock(&self.bank).requests += 1;
        op.emit(Event::Progress(Progress::LoggingIn));
        self.log_in(op)?;
        op.emit(Event::Log { severity: Severity::Info, text: "Umsätze werden abgerufen".into() });
        let approval = lock(&self.bank).approval;
        if approval {
            let prompt = DecoupledPrompt {
                text: "Bitte in der App freigeben".into(),
                polls_left: None,
                automatic: true,
                retry: false,
                payee_check: None,
                skippable: false,
            };
            let open = op.await_approval(prompt)?;
            Bank::pause(&self.bank, APPROVAL_OPEN);
            // The bank has the approval: the prompt closes.
            drop(open);
            Bank::pause(&self.bank, APPROVAL_CLOSED);
        } else {
            Bank::pause(&self.bank, BEFORE_TAN);
            self.ask_tan(op, false)?;
        }
        let accounts = (0..)
            .zip(&fetch.accounts)
            .map(|(index, asked)| {
                op.emit(Event::Progress(Progress::AccountData { account: index }));
                AccountFetchResult {
                    account: asked.account.clone(),
                    outcome: Ok(AccountData {
                        transactions: asked.transactions.map(|_| Vec::new()),
                        read_range: asked.transactions,
                        ..AccountData::default()
                    }),
                }
            })
            .collect();
        let held_orders =
            (0..).zip(&fetch.held_orders).map(|(index, asked)| self.held_orders(op, index, asked)).collect();
        Bank::pause(&self.bank, BEFORE_STATEMENTS);
        let statements = (0..).zip(&fetch.statements).map(|(index, account)| SyncStatementsResult {
            account: account.clone(),
            outcome: match self.hand_over(op, index, true) {
                Ok(Some(statements)) => SyncStatements::Fetched(statements),
                Ok(None) => SyncStatements::Skipped,
                Err(error) => SyncStatements::Failed(error),
            },
        });
        let outcome = lock(&self.bank).instant_outcome.unwrap_or(InstantOutcome::NotAnswered);
        let answer = |order: &InstantOrder| InstantAnswer { order_ref: order.order_ref, outcome };
        let instant_orders = fetch.instant_orders.iter().map(answer).collect();
        Ok(FetchedData { accounts, held_orders, instant_orders, statements: statements.collect() })
    }

    fn list_scheduled_transfers(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        _account: &AccountRef,
    ) -> Result<HeldListing<ListedTransfer>, BankError> {
        self.log_in(op)?;
        if lock(&self.bank).lists_want_tan {
            self.ask_tan(op, false)?;
        }
        Ok(HeldListing::all(vec![]))
    }

    fn fetch_statements(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        self.log_in(op)?;
        let outcome = |index| self.hand_over(op, index, false).map(|statements| statements.expect("nothing skipped"));
        let accounts = (0..).zip(&request.accounts);
        Ok(accounts
            .map(|(index, account)| AccountStatementsResult { account: account.clone(), outcome: outcome(index) })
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
        op.emit(Event::Progress(Progress::LoggingIn));
        self.log_in(op)?;
        let login_wants_tan = lock(&self.bank).login_wants_tan;
        if login_wants_tan {
            self.ask_tan(op, false)?;
        }
        // What the backend must remember once the order has left.
        op.store_state(offline_demo::LOGIN, 1, b"before the order leaves".to_vec());
        op.checkpoint()?;
        Bank::pause(&self.bank, LEAVING);
        let reads_list_first = lock(&self.bank).reads_list_first;
        if reads_list_first {
            op.emit(Event::Progress(Progress::TrustedPayees));
            self.ask_tan(op, false)?;
        }
        op.emit(Event::Progress(Progress::Order));
        self.ask_tan(op, false)?;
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

/// How the "helper process" stands; shared with its threads.
#[derive(Default)]
struct ProcessState {
    /// Its exit code once the service thread ended by itself.
    code: Option<i32>,
    /// It was killed, or died: ended, without an exit code.
    gone: bool,
    /// How often the driver killed it.
    kills: usize,
    waiting: Vec<Waker>,
    /// The protocol towards the driver; closed when the process is gone,
    /// as a real helper's standard output is.
    stdout: Option<PipeWriter>,
}

impl ProcessState {
    fn ended(&self) -> bool {
        self.gone || self.code.is_some()
    }
}

/// The service thread, as the driver handles a helper process. A thread
/// can't be killed: a kill (or a death the test causes) makes it look
/// ended and closes its output, and the thread is left to end once its
/// input closes or the test lets its bank go on.
#[derive(Clone, Default)]
struct FakeProcess {
    state: Arc<Mutex<ProcessState>>,
    /// The driver's reader thread handed over all of the protocol, its end
    /// included (see [`DriverEnd`]).
    read_to_end: Arc<AtomicBool>,
}

impl FakeProcess {
    /// The process is gone, as if it crashed.
    fn die(&self) {
        let mut state = lock(&self.state);
        state.gone = true;
        state.stdout = None;
        state.waiting.drain(..).for_each(Waker::wake);
    }

    fn kills(&self) -> usize {
        lock(&self.state).kills
    }

    /// The service thread ended with `code`.
    fn exit(&self, code: i32) {
        let mut state = lock(&self.state);
        if !state.gone {
            state.code = Some(code);
        }
        state.waiting.drain(..).for_each(Waker::wake);
    }
}

impl HelperProcess for FakeProcess {
    fn kill(&self) -> io::Result<()> {
        lock(&self.state).kills += 1;
        self.die();
        Ok(())
    }

    fn has_ended(&self) -> bool {
        lock(&self.state).ended()
    }

    fn exit_code(&self) -> Option<i32> {
        let state = lock(&self.state);
        state.code.filter(|_| !state.gone)
    }

    fn wait(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let process = self.clone();
        Box::pin(poll_fn(move |context| {
            // Checked and registered under one lock: an end in between would
            // wake nobody, and the driver would wait forever (the test's
            // clock, which would fire its timeout, stands still).
            let mut state = lock(&process.state);
            if state.ended() {
                return Poll::Ready(());
            }
            if !state.waiting.iter().any(|waker| waker.will_wake(context.waker())) {
                state.waiting.push(context.waker().clone());
            }
            Poll::Pending
        }))
    }
}

/// The driver's end of the protocol from a "helper", which its reader
/// thread drops once it handed over the end of the stream (it drops its
/// channel to the driver first: `kontofux_platform::helper`'s
/// `forward_chunks`); then the driver sees that end when it next reads.
struct DriverEnd {
    pipe: PipeReader,
    /// Not the process: its state holds the other end of the pipe.
    read_to_end: Arc<AtomicBool>,
}

impl Read for DriverEnd {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.pipe.read(buffer)
    }
}

impl Drop for DriverEnd {
    fn drop(&mut self) {
        self.read_to_end.store(true, Ordering::Release);
    }
}

/// Reads one frame (its header and payload) from `pipe`; `None` at its end.
fn read_frame(pipe: &mut PipeReader) -> Option<Vec<u8>> {
    let mut header = [0u8; framing::HEADER_LEN];
    pipe.read_exact(&mut header).ok()?;
    let mut frame = header.to_vec();
    frame.resize(framing::HEADER_LEN + framing::payload_len(header).ok()?, 0);
    pipe.read_exact(&mut frame[framing::HEADER_LEN..]).ok()?;
    Some(frame)
}

/// Passes the service's frames on to the driver through `process`'s
/// output, until either end closes; with the gate [`ASKED_AND_GONE`], the
/// output closes right after the first question.
fn forward_frames(mut from_service: PipeReader, process: FakeProcess, bank: Arc<Mutex<Bank>>) {
    while let Some(frame) = read_frame(&mut from_service) {
        let message = framing::decode_message::<ServiceMessage>(&frame[framing::HEADER_LEN..]).ok();
        let gone_after = if matches!(message, Some(ServiceMessage::Prompt { .. })) {
            lock(&bank).gates.remove(ASKED_AND_GONE)
        } else {
            None
        };
        if let Some(gate) = &gone_after {
            let _ = gate.reached.send(());
            let _ = gate.go_on.recv();
        }
        let mut state = lock(&process.state);
        let Some(stdout) = state.stdout.as_mut() else { return };
        if stdout.write_all(&frame).is_err() {
            return;
        }
        if let Some(gate) = gone_after {
            state.stdout = None;
            let _ = gate.reached.send(());
            return;
        }
    }
    lock(&process.state).stdout = None;
}

/// How a helper was started: its arguments and environment.
type Started = (Vec<OsString>, Vec<(OsString, OsString)>);

/// Starts the bank service with a [`TestBackend`] on a thread instead of
/// the helper, reporting `sandbox`; writes down how it was started. A
/// silent launcher's "helper" never says anything.
struct InProcessLauncher {
    bank: Arc<Mutex<Bank>>,
    sandbox: SandboxReport,
    today: Date,
    silent: Cell<bool>,
    started: RefCell<Vec<Started>>,
    processes: RefCell<Vec<FakeProcess>>,
    /// The other ends of a silent helper's input and log, kept open.
    held: RefCell<Vec<(PipeReader, PipeWriter)>>,
}

impl HelperLauncher for InProcessLauncher {
    fn start(&self, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Result<HelperChannels, String> {
        let pipe = || io::pipe().map_err(|e| e.to_string());
        let (requests, to_service) = pipe()?;
        let (from_service, responses) = pipe()?;
        let (output, stdout) = pipe()?;
        let (log, log_writer) = pipe()?;
        let demo = DemoBackend::on(self.today);
        let offline = args.iter().any(|arg| arg == "--demo-offline");
        let id = if offline { demo.id() } else { BackendId::new("testfints").unwrap() };
        self.started.borrow_mut().push((args, environment));
        let process = FakeProcess::default();
        lock(&process.state).stdout = Some(stdout);
        self.processes.borrow_mut().push(process.clone());
        if self.silent.get() {
            self.held.borrow_mut().push((requests, log_writer));
        } else {
            let backend = TestBackend { id, bank: Arc::clone(&self.bank), demo };
            let config = ServiceConfig { sandbox: self.sandbox.clone(), ..ServiceConfig::default() };
            let (forwarding, bank) = (process.clone(), Arc::clone(&self.bank));
            thread::spawn(move || forward_frames(from_service, forwarding, bank));
            let ending = process.clone();
            thread::spawn(move || {
                let served = serve(backend, requests, responses, config);
                drop(log_writer);
                ending.exit(if served.is_ok() { 0 } else { 1 });
            });
        }
        Ok(HelperChannels {
            input: Input::from_writer(to_service).map_err(|e| e.to_string())?,
            output: Output::from_reader(DriverEnd { pipe: output, read_to_end: Arc::clone(&process.read_to_end) })
                .map_err(|e| e.to_string())?,
            log: Output::from_reader(log).map_err(|e| e.to_string())?,
            process: Box::new(process),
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
    /// Skips the TAN.
    Skips,
    /// Leaves the question open until it is withdrawn.
    LeavesOpen,
    /// Opens the page a link prompt offers.
    Opens,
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

    fn set_status(&self, text: Option<String>) {
        self.calls.borrow_mut().push(format!("status {text:?}"));
    }

    fn set_cancelling(&self) {
        self.calls.borrow_mut().push("cancelling".into());
    }

    fn add_line(&self, _: Severity, text: String) {
        self.calls.borrow_mut().push(format!("line {text}"));
    }
}

/// What a scripted sign-in window does.
enum WindowScript {
    /// Answers this at once.
    Replies(WindowReply),
    /// Stays open, answering nothing, until it is closed.
    StaysOpen,
}

/// Answers from a script; declines once it runs out.
#[derive(Default)]
struct Shell {
    /// The sign-in windows it starts, in order; none left: it has none.
    windows: RefCell<VecDeque<WindowScript>>,
    /// What the sign-in windows were sent.
    window_requests: Arc<Mutex<Vec<WindowRequest>>>,
    /// How each was started.
    window_trusts: RefCell<Vec<SignInTrust>>,
    /// How each was to reach screen readers.
    window_accessibility: RefCell<Vec<Option<AccessibilityChannel>>>,
    /// What it says about screen reading (off by default).
    screen_reading: RefCell<ScreenReading>,
    /// Set: the screen reading is answered only once the test sends it.
    screen_reading_held: Cell<bool>,
    held_screen_reading: RefCell<Option<oneshot::Sender<ScreenReading>>>,
    /// How many of the windows' companions are gone.
    companions_dropped: Rc<Cell<usize>>,
    window_processes: RefCell<Vec<FakeProcess>>,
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
            Prompt::Credential(_) => "credential",
            Prompt::OpenLink(_) => "link",
            Prompt::SignIn(_) => "sign-in",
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
            Some(Scripted::Skips) => Box::pin(std::future::ready(Reply { answer: Answer::Skip, remember: false })),
            Some(Scripted::Opens) => Box::pin(std::future::ready(Reply { answer: Answer::Approved, remember: false })),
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

    fn sign_in_window(
        &self,
        trust: SignInTrust,
        accessibility: Option<AccessibilityChannel>,
    ) -> kontofux_app::bank_service::SignInWindowFuture {
        if self.windows.borrow().is_empty() {
            return Box::pin(std::future::ready(Err("no sign-in window here".into())));
        }
        self.window_trusts.borrow_mut().push(trust);
        self.window_accessibility.borrow_mut().push(accessibility);
        let companion = DropCounter(Rc::clone(&self.companions_dropped));
        Box::pin(std::future::ready(Ok(SignInCommand {
            program: "/usr/bin/bwrap".into(),
            args: vec!["--die-with-parent".into()],
            environment: vec![],
            private_dir: None,
            companion: Some(Companion::new(companion)),
        })))
    }

    fn screen_reading(&self) -> kontofux_app::bank_service::ScreenReadingFuture {
        if self.screen_reading_held.get() {
            let (reading, read) = oneshot::channel();
            self.held_screen_reading.replace(Some(reading));
            return Box::pin(async move { read.await.unwrap_or_default() });
        }
        Box::pin(std::future::ready(self.screen_reading.borrow().clone()))
    }
}

/// Counts its drops.
struct DropCounter(Rc<Cell<usize>>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// The tests' sign-in windows: scripted by the shell, started in-process.
impl WindowLauncher for Shell {
    fn start(&self, command: SignInCommand) -> Result<HelperChannels, String> {
        assert_eq!(command.program, std::path::Path::new("/usr/bin/bwrap"), "the shell's command");
        let script = self.windows.borrow_mut().pop_front().ok_or("no sign-in window here")?;
        let pipe = || io::pipe().map_err(|e| e.to_string());
        let (mut requests, to_window) = pipe()?;
        let (output, stdout) = pipe()?;
        let (log, log_writer) = pipe()?;
        let process = FakeProcess::default();
        lock(&process.state).stdout = Some(stdout);
        self.window_processes.borrow_mut().push(process.clone());
        let (sent, window) = (Arc::clone(&self.window_requests), process.clone());
        thread::spawn(move || {
            let _log = log_writer;
            let Some(frame) = read_frame(&mut requests) else { return };
            if let Ok(request) = framing::decode_message::<WindowRequest>(&frame[framing::HEADER_LEN..]) {
                lock(&sent).push(request);
            }
            if let WindowScript::Replies(reply) = script {
                let frame = framing::encode_message(&reply).unwrap();
                if let Some(stdout) = lock(&window.state).stdout.as_mut() {
                    let _ = stdout.write_all(&frame);
                }
            }
            // Until the app closes its side (or it is killed).
            let _ = io::copy(&mut requests, &mut io::sink());
            lock(&window.state).stdout = None;
            window.exit(0);
        });
        Ok(HelperChannels {
            input: Input::from_writer(to_window).map_err(|e| e.to_string())?,
            output: Output::from_reader(DriverEnd { pipe: output, read_to_end: Arc::clone(&process.read_to_end) })
                .map_err(|e| e.to_string())?,
            log: Output::from_reader(log).map_err(|e| e.to_string())?,
            process: Box::new(process),
        })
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
        let launcher = Rc::new(InProcessLauncher {
            bank: Arc::clone(&bank),
            sandbox,
            today,
            silent: Cell::new(false),
            started: RefCell::default(),
            processes: RefCell::default(),
            held: RefCell::default(),
        });
        let service = BankService::with_launcher(&fixture.app, shell.clone(), launcher.clone());
        Banking { fixture, shell, launcher, bank, service, today }
    }

    /// Runs `request` to its end.
    fn run(&self, request: Request) -> Result<Response, BankFailure> {
        let service = Rc::clone(&self.service);
        self.fixture.host.wait(async move { service.run(request).await })
    }

    /// Starts `request`; its result arrives in the returned slot.
    fn start(&self, request: Request) -> Outcome {
        let result = Outcome::default();
        let service = Rc::clone(&self.service);
        let slot = Rc::clone(&result);
        self.fixture.host.spawn(Box::pin(async move {
            slot.replace(Some(service.run(request).await));
        }));
        result
    }

    /// Starts sending the order `order_id` with `request`, its outcome
    /// recorded as the payment dialog does; how often the recorder was
    /// called is counted in `recorded`.
    fn send_order(&self, order_id: u64, request: Request, recorded: &Rc<Cell<usize>>) -> Outcome {
        let result = Outcome::default();
        let service = Rc::clone(&self.service);
        let slot = Rc::clone(&result);
        let session = self.fixture.app.hold_session_for_order();
        let recorder = OrderRecorder { order_id, calls: Rc::clone(recorded) };
        self.fixture.host.spawn(Box::pin(async move {
            slot.replace(Some(service.run_recording(request, &recorder, &session).await));
        }));
        result
    }

    /// The bank waits at `at` once it gets there (see [`Bank::pause`]).
    fn stop_at(&self, at: &'static str) -> Waypoint {
        let (reached, reached_heard) = mpsc::channel();
        let (go_on_sender, go_on) = mpsc::channel();
        self.bank().gates.insert(at, Gate { reached, go_on });
        Waypoint { reached: reached_heard, go_on: go_on_sender }
    }

    /// Runs the application until the bank got to `waypoint`.
    fn until_reached(&self, waypoint: &Waypoint) {
        let deadline = Instant::now() + PATIENCE;
        while waypoint.reached.try_recv().is_err() {
            assert!(Instant::now() < deadline, "the bank never got there");
            self.fixture.host.run_ready();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits, without running the application, until the driver's reader
    /// thread handed over all the last helper's output, its end included.
    fn until_read_to_end(&self) {
        let deadline = Instant::now() + PATIENCE;
        let read_to_end = Arc::clone(&self.process().read_to_end);
        while !read_to_end.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the output was never read to its end");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The last helper started.
    fn process(&self) -> FakeProcess {
        self.launcher.processes.borrow().last().expect("a helper was started").clone()
    }

    /// The question the shell has open now (there must be exactly one).
    fn open_question(&self) -> PromptId {
        let open = self.shell.open.borrow();
        assert_eq!(open.len(), 1, "one open question");
        *open.keys().next().unwrap()
    }

    /// The user answers the open question `id` with `text`.
    fn type_into(&self, id: PromptId, text: &str) {
        let reply = self.shell.open.borrow_mut().remove(&id).expect("an open question");
        let _ = reply.send(Reply { answer: Answer::Secret(Secret::new(text.into())), remember: false });
    }

    /// An order as the payment dialog validates, prepares, reviews and
    /// stores it before sending: its id and the request that sends it.
    /// Everything changed so far is on disk.
    fn order_to_send(&self) -> (u64, Request) {
        self.order_of_kind_to_send(PaymentOrderKind::Transfer)
    }

    /// As [`Self::order_to_send`], of the `kind` given.
    fn order_of_kind_to_send(&self, kind: PaymentOrderKind) -> (u64, Request) {
        let account = self.read(|database| database.account_by_iban(offline_demo::ACCOUNTS[0].iban).unwrap().id);
        let draft = PaymentDraft {
            account_id: account,
            kind,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE53123456780000004300".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, Currency::EUR),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules { today: self.today, instant_transfers: true, dated_transfers: false };
        self.ready_to_send(
            PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, Timestamp::now()).unwrap(),
        )
    }

    /// The removal of the first trusted recipient, as
    /// [`Self::order_to_send`].
    fn trusted_removal_to_send(&self) -> (u64, Request) {
        let connection = self.connection_id();
        self.offer([Offer::TrustedPayeeList, Offer::TrustedPayeeRemoval]);
        let entries = offline_demo::trusted_payees();
        let removal = TrustedPayeeOrder::Remove(entries[0].clone());
        let list = TrustedPayeeList { entries: &entries, complete: true };
        self.ready_to_send(PaymentOrder::for_trusted_payee(connection, &removal, Some(list), Timestamp::now()).unwrap())
    }

    /// The deletion of the exemption order of the demo bank's list at
    /// `position`, as [`Self::order_to_send`].
    fn exemption_deletion_to_send(&self, position: usize) -> (u64, Request) {
        let connection = self.connection_id();
        self.offer([Offer::ExemptionOrderList, Offer::ExemptionOrderRemoval]);
        let entries = offline_demo::exemption_orders(self.today);
        let held = entries[position].held().unwrap();
        let held = HeldExemptionOrder { marital_status: Some(MaritalStatus::Single), ..held };
        let deletion = ExemptionChange::Delete { held, partner_consent: false };
        let list = ExemptionList { entries: &entries, complete: true };
        self.ready_to_send(PaymentOrder::for_exemption(connection, &deletion, Some(list), Timestamp::now()).unwrap())
    }

    /// The banks offer `services` for the login.
    fn offer(&self, services: [Offer; 2]) {
        let mut offered = MoreServices::default();
        services.into_iter().for_each(|service| offered.set(service, Availability::Offered, false));
        let note = |database: &mut Database| {
            database.bank_connections.iter_mut().for_each(|bank| bank.services = Some(offered));
        };
        self.fixture.app.mutate(Change::Hidden, note).unwrap();
    }

    /// Prepares, reviews and stores the validated `order`.
    fn ready_to_send(&self, mut order: PaymentOrder) -> (u64, Request) {
        let app = &self.fixture.app;
        let prepare = app.mutate(Change::Hidden, |database| payments::prepare_request(database, &mut order)).unwrap();
        let Ok(Response::Prepared(prepared)) = self.run(prepare.unwrap()) else { panic!("prepared") };
        self.read(|database| payments::check_prepared(database, &order, &prepared)).unwrap();
        let sending = app
            .mutate(Change::Hidden, |database| payments::begin_sending(database, order, prepared, Timestamp::now()))
            .unwrap()
            .unwrap();
        assert!(self.fixture.host.wait(app.flush()));
        sending
    }

    fn order_state(&self, order_id: u64) -> PaymentOrderState {
        self.read(|database| database.payment_order(order_id).unwrap().state().clone())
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
        self.sync_plan().request()
    }

    fn sync_plan(&self) -> ConnectionPlan {
        self.sync_plan_on(self.today)
    }

    /// How many instant transfers tomorrow's sync asks about.
    fn instant_orders_tomorrow(&self) -> usize {
        self.sync_plan_on(self.today.add_days(1)).instant_orders.len()
    }

    fn sync_plan_on(&self, today: Date) -> ConnectionPlan {
        let operations = self.fixture.host.wait({
            let service = Rc::clone(&self.service);
            async move { service.capabilities().await }
        });
        let options = SyncOptions { today, history_from: None };
        let mut plans =
            self.read(|database| sync::plan(database, SyncScope::All, options, operations.unwrap().operations));
        assert_eq!(plans.len(), 1, "the demo connection");
        plans.remove(0)
    }

    /// Synchronizes the demo connection as `plan` says, with the PIN and the
    /// TAN of its account data; what it reports arrives in the slot.
    fn start_sync(&self, plan: ConnectionPlan) -> Rc<RefCell<Option<SyncReport>>> {
        self.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
        let (app, service, today) = (self.fixture.app.clone(), Rc::clone(&self.service), self.today);
        let result = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&result);
        self.fixture.host.spawn(Box::pin(async move {
            let mut report = SyncReport::default();
            app.synchronize_connection(&service, &plan, today, || false, &mut report).await;
            slot.replace(Some(report));
        }));
        result
    }

    /// Synchronizes everything that is due now, to its end.
    fn synchronize(&self) -> SyncReport {
        let report = self.start_sync(self.sync_plan());
        self.fixture.host.run_until(|| report.borrow().is_some());
        let report = report.take();
        report.unwrap()
    }

    /// Has the statements of the demo connection's first two accounts
    /// fetched daily; their ids.
    fn fetch_statements_daily(&self) -> [u64; 2] {
        let connection = self.connection_id();
        let accounts: Vec<u64> =
            self.read(|db| db.account_links_of(connection).take(2).map(|link| link.account_id).collect());
        for account in &accounts {
            self.fixture.app.set_statement_schedule(*account, Some(StatementSchedule::EveryDays(1)));
        }
        accounts.try_into().unwrap()
    }

    /// How the last fetch of the statements of `account` went, if it was
    /// today, and how many are stored.
    fn statements_of(&self, account: u64) -> (Option<StatementOutcome>, usize) {
        self.read(|db| {
            let last = db.account_link(account).unwrap().statement_fetch.last;
            assert!(last.is_none_or(|last| last.day == self.today));
            (last.map(|last| last.outcome), db.statements_of(account).len())
        })
    }

    /// The purposes of the scheduled transfers kept for `account`, and how
    /// the last attempt to read them ended.
    fn scheduled_transfers_of(&self, account: u64) -> (Option<Vec<String>>, Option<HeldAttempt>) {
        self.read(|db| {
            let kept = match db.held_scheduled_transfers(account) {
                HeldList::NeverRead => None,
                HeldList::Read { orders, .. } => {
                    Some(orders.iter().map(|order| order.payment.purpose.clone()).collect())
                }
            };
            (kept, db.held_orders_attempt(account, HeldKind::ScheduledTransfers).0)
        })
    }

    /// Whether the next sync today fetches statements.
    fn statements_are_due(&self) -> bool {
        !self.sync_plan().statements.is_empty()
    }

    fn bank(&self) -> MutexGuard<'_, Bank> {
        lock(&self.bank)
    }
}

/// Where a started operation's result arrives.
type Outcome = Rc<RefCell<Option<Result<Response, BankFailure>>>>;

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

    assert!(
        matches!(response, Ok(Response::AccountData(ref accounts)) if !accounts.accounts.is_empty()),
        "{response:?}"
    );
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
    let result = banking.start(request);
    banking.fixture.host.run_until(|| !banking.shell.open.borrow().is_empty());
    let asked = banking.open_question();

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
    calls: Rc<Cell<usize>>,
}

impl OutcomeRecorder for OrderRecorder {
    fn record(&self, database: &mut Database, outcome: &Result<Response, BankError>) {
        self.calls.set(self.calls.get() + 1);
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
    let (order_id, request) = banking.order_to_send();
    let leaving = banking.stop_at(LEAVING);
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
    banking.fixture.recorder.forget();

    let recorded = Rc::new(Cell::new(0));
    let result = banking.send_order(order_id, request, &recorded);
    // Until the backend is about to let the order go.
    banking.until_reached(&leaving);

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
    leaving.go_on();
    host.run_until(|| result.borrow().is_some());

    assert!(matches!(result.take().unwrap(), Ok(Response::Order(_))));
    assert_eq!(banking.order_state(order_id), PaymentOrderState::Accepted);
    assert_eq!(recorded.get(), 1);
    assert_eq!(banking.bank().received, [PIN, TAN]);
    assert_eq!(banking.bank().requests, 1, "sent once");
    // An order shows its own progress, with the warning about cancelling.
    assert_eq!(banking.shell.views.borrow().last().unwrap().0, CancelWarning::OrderOutcome);
    let asked = banking.shell.asked.borrow();
    assert!(asked.iter().any(|question| question.order.is_some()), "the TAN restates the order");
}

/// The backend asks for an instant transfer's status after sending it: the
/// progress says what takes so long, for no other order.
#[test]
fn sending_an_instant_transfer_says_that_kontofux_waits_for_its_status() {
    for (kind, waits) in [(PaymentOrderKind::InstantTransfer, true), (PaymentOrderKind::Transfer, false)] {
        let banking = Banking::new("bank-instant", full_sandbox());
        let (order_id, request) = banking.order_of_kind_to_send(kind);
        banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
        let result = banking.send_order(order_id, request, &Rc::new(Cell::new(0)));
        banking.fixture.host.run_until(|| result.borrow().is_some());

        assert_eq!(banking.order_state(order_id), PaymentOrderState::Accepted);
        let calls = banking.shell.views.borrow().last().unwrap().1.calls.borrow().join("\n");
        assert_eq!(calls.contains("Sending Instant Transfer…"), waits, "{calls}");
        assert_eq!(calls.contains("waits for your bank to confirm"), waits, "{calls}");
    }
}

/// The TANs for the login, and for the list the bank wants before a trusted
/// recipient is removed, aren't shown as the order's, and say what they are for.
/// Where the app sends an order that reads no list first, every TAN after the
/// login restates it, whatever the helper says it is doing.
#[test]
fn a_tan_before_the_order_isnt_shown_as_the_orders() {
    for removes in [true, false] {
        let banking = Banking::new("bank-order-list", full_sandbox());
        banking.bank().reads_list_first = true;
        banking.bank().login_wants_tan = true;
        let (order_id, request) = if removes { banking.trusted_removal_to_send() } else { banking.order_to_send() };
        banking.shell.answers([PIN, TAN, TAN, TAN].map(|text| Scripted::Types(text, false)));
        let result = banking.send_order(order_id, request, &Rc::new(Cell::new(0)));
        banking.fixture.host.run_until(|| result.borrow().is_some());

        assert_eq!(banking.order_state(order_id), PaymentOrderState::Accepted);
        let asked = banking.shell.asked.borrow();
        let [_, login, list, order] = asked.as_slice() else { panic!("{} questions", asked.len()) };
        assert_eq!((login.before_order, login.order.is_none()), (Some(BeforeOrder::Login), true));
        assert_eq!(list.before_order, removes.then_some(BeforeOrder::TrustedPayees));
        assert_eq!(list.order.is_none(), removes);
        assert!(order.before_order.is_none() && order.order.is_some());
        let steps = [login, list, order].map(|question| question.step.as_deref());
        let (reading, sending) = ("Reading the list of trusted recipients", "Sending your order");
        let listing = if removes { reading } else { sending };
        assert_eq!(steps, ["Logging in to your bank", listing, sending].map(Some));
    }
}

/// The question for the order's TAN says who holds an exemption order that isn't
/// at the connection's bank, from the app's own record of the order.
#[test]
fn a_tan_for_an_exemption_order_held_elsewhere_says_so() {
    for (position, held_at) in [(0, None), (2, Some("87654321"))] {
        let banking = Banking::new("bank-exemption-elsewhere", full_sandbox());
        let (order_id, request) = banking.exemption_deletion_to_send(position);
        banking.shell.answers([PIN, TAN].map(|text| Scripted::Types(text, false)));
        let result = banking.send_order(order_id, request, &Rc::new(Cell::new(0)));
        banking.fixture.host.run_until(|| result.borrow().is_some());

        let asked = banking.shell.asked.borrow();
        let Some(OrderContext::Exemption { elsewhere, .. }) = &asked.last().unwrap().order else { panic!("no order") };
        assert_eq!(elsewhere.as_deref(), held_at);
    }
}

#[test]
fn an_order_is_not_sent_without_its_outcome_recorder() {
    let banking = Banking::new("bank-order-unrecorded", full_sandbox());
    let (order_id, request) = banking.order_to_send();
    let started = banking.launcher.started.borrow().len();

    let result = banking.run(request);

    assert_eq!(result.unwrap_err(), BankFailure::UnrecordedOrder);
    assert_eq!(banking.launcher.started.borrow().len(), started, "no helper started for it");
    assert_eq!(banking.bank().requests, 0);
    assert_eq!(banking.order_state(order_id), PaymentOrderState::Sending, "left to its caller");
}

/// A request the protocol refuses (here a fetch of no account) fails at
/// once and starts nothing: no helper would take it, so no answer would
/// ever come.
#[test]
fn a_request_the_protocol_refuses_fails_at_once_and_starts_nothing() {
    let banking = Banking::new("bank-invalid-request", full_sandbox());
    let Request::FetchAccountData { connection, mut fetch } = banking.sync_request() else {
        panic!("a sync fetches account data")
    };
    fetch.accounts.clear();
    fetch.statements.clear();
    let started = banking.launcher.started.borrow().len();
    let requests = banking.bank().requests;

    let failure = banking.run(Request::FetchAccountData { connection, fetch }).unwrap_err();

    assert!(matches!(failure, BankFailure::InvalidRequest(_)), "{failure:?}");
    assert!(failure.sent_nothing());
    assert_eq!(banking.launcher.started.borrow().len(), started, "no helper started for it");
    assert_eq!(banking.bank().requests, requests);

    let (banking, host) = banking_with_plugin_host("bank-plugin-invalid-request", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let fetch = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![],
        statements: vec![],
        movements_without_tan: false,
    };
    let failure = banking.run(Request::FetchAccountData { connection, fetch }).unwrap_err();
    assert!(matches!(failure, BankFailure::InvalidRequest(_)), "{failure:?}");
    assert!(host.started.borrow().is_empty() && lock(&host.loaded).is_empty(), "no plugin host started");
}

#[test]
fn a_helper_that_never_answers_the_handshake_is_given_up_and_killed() {
    let banking = Banking::new("bank-handshake", full_sandbox());
    let host = &banking.fixture.host;
    banking.launcher.silent.set(true);
    let kept_alive = host.kept_alive();

    let result = banking.start(Request::Capabilities);
    host.advance(STARTUP_TIMEOUT - MOMENT);
    assert!(result.borrow().is_none(), "still waiting for the handshake");
    host.advance(MOMENT);
    // Given up; the helper gets its time to exit, then it is killed.
    assert!(result.borrow().is_none(), "waiting for the helper to exit");
    host.advance(EXIT_TIMEOUT - MOMENT);
    assert_eq!(banking.process().kills(), 0);
    host.advance(MOMENT);

    assert_eq!(banking.process().kills(), 1);
    assert!(matches!(result.take(), Some(Err(BankFailure::Unavailable(_)))));
    assert!(!banking.service.is_busy());
    assert_eq!(host.kept_alive(), kept_alive, "the process may end");
    assert_eq!(banking.shell.finished.get(), 1);
}

#[test]
fn a_helper_that_ignores_cancel_is_killed_after_the_grace_period() {
    let banking = Banking::new("bank-cancel-grace", full_sandbox());
    let host = &banking.fixture.host;
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false)]);
    // The backend is busy with something that doesn't hear the Cancel.
    let busy = banking.stop_at(BEFORE_TAN);
    let result = banking.start(request);
    banking.until_reached(&busy);

    banking.service.cancel();
    host.advance(CANCEL_GRACE - MOMENT);
    assert_eq!(banking.process().kills(), 0);
    host.advance(MOMENT);
    assert_eq!(banking.process().kills(), 1);
    host.run_until(|| result.borrow().is_some());

    let failure = result.take().unwrap().unwrap_err();
    assert!(failure.is_cancelled(), "{failure:?}");
    assert_eq!(banking.bank().received, [PIN], "no TAN");
    assert_eq!(banking.process().kills(), 1, "killed once");
}

#[test]
fn a_lock_requested_during_an_operation_waits_until_it_ends() {
    let banking = Banking::new("bank-lock", full_sandbox());
    let (host, app) = (&banking.fixture.host, &banking.fixture.app);
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::LeavesOpen]);
    let result = banking.start(request);
    host.run_until(|| !banking.shell.open.borrow().is_empty());
    let tan = banking.open_question();

    app.request_lock(LockTrigger::User);
    host.run_ready();
    assert!(app.session().is_some(), "unlocked while the operation waits for its TAN");
    assert!(!banking.fixture.recorder.has_heard("locked: User"));
    banking.type_into(tan, TAN);
    host.run_until(|| result.borrow().is_some());

    assert!(result.take().unwrap().is_ok());
    banking.fixture.wait_to_hear("locked: User");
    assert!(app.session().is_none());
}

#[test]
fn a_question_the_backend_closes_is_withdrawn_while_the_operation_goes_on() {
    let banking = Banking::new("bank-approval", full_sandbox());
    let host = &banking.fixture.host;
    banking.bank().approval = true;
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::LeavesOpen]);
    let (open, closed) = (banking.stop_at(APPROVAL_OPEN), banking.stop_at(APPROVAL_CLOSED));
    let result = banking.start(request);
    banking.until_reached(&open);
    host.run_until(|| !banking.shell.open.borrow().is_empty());
    let approval = banking.open_question();

    open.go_on();
    banking.until_reached(&closed);
    host.run_until(|| !banking.shell.withdrawn.borrow().is_empty());

    assert_eq!(banking.shell.withdrawn.borrow().as_slice(), [approval]);
    assert!(result.borrow().is_none(), "the operation goes on");
    closed.go_on();
    host.run_until(|| result.borrow().is_some());
    assert!(result.take().unwrap().is_ok());
    assert_eq!(banking.shell.asked(), [("pin", true), ("decoupled", false)]);
}

#[test]
fn the_question_of_a_helper_that_ended_meanwhile_is_not_asked() {
    let banking = Banking::new("bank-asked-and-gone", full_sandbox());
    let host = &banking.fixture.host;
    let request = banking.sync_request();
    let gone = banking.stop_at(ASKED_AND_GONE);
    let result = banking.start(request);
    banking.until_reached(&gone);

    // The PIN prompt and the end of the helper's output arrive together,
    // before the app looks again.
    gone.go_on();
    gone.reached.recv_timeout(PATIENCE).unwrap();
    banking.until_read_to_end();
    host.run_until(|| result.borrow().is_some());

    let failure = result.take().unwrap().unwrap_err();
    assert!(matches!(failure, BankFailure::Interrupted(_)), "{failure:?}");
    assert!(banking.shell.asked.borrow().is_empty(), "nobody asked for a PIN");
}

#[test]
fn a_dropped_operation_kills_its_helper_and_frees_the_service() {
    let banking = Banking::new("bank-dropped", full_sandbox());
    let host = &banking.fixture.host;
    let request = banking.sync_request();
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::LeavesOpen]);
    let kept_alive = host.kept_alive();
    let finished = banking.shell.finished.get();
    let service = Rc::clone(&banking.service);
    let operation: Rc<RefCell<Option<LocalFuture>>> =
        Rc::new(RefCell::new(Some(Box::pin(async move { drop(service.run(request).await) }))));
    let polled = Rc::clone(&operation);
    host.spawn(Box::pin(poll_fn(move |context| match polled.borrow_mut().as_mut() {
        Some(future) => future.as_mut().poll(context),
        None => Poll::Ready(()),
    })));
    host.run_until(|| !banking.shell.open.borrow().is_empty());
    let tan = banking.open_question();

    drop(operation.borrow_mut().take());

    assert!(!banking.service.is_busy());
    assert_eq!(banking.process().kills(), 1);
    assert_eq!(banking.shell.withdrawn.borrow().as_slice(), [tan]);
    assert_eq!(banking.shell.finished.get(), finished + 1);
    assert_eq!(host.kept_alive(), kept_alive, "the process may end");
    // The next operation runs.
    assert!(banking.run(Request::Capabilities).is_ok());
}

#[test]
fn an_order_whose_helper_is_lost_after_its_checkpoint_stays_sending() {
    let banking = Banking::new("bank-order-lost", full_sandbox());
    let (order_id, request) = banking.order_to_send();
    let leaving = banking.stop_at(LEAVING);
    banking.shell.answers([Scripted::Types(PIN, false)]);
    let recorded = Rc::new(Cell::new(0));
    let result = banking.send_order(order_id, request, &recorded);
    banking.until_reached(&leaving);

    banking.process().die();
    banking.fixture.host.run_until(|| result.borrow().is_some());

    let failure = result.take().unwrap().unwrap_err();
    assert!(matches!(failure, BankFailure::Interrupted(_)), "{failure:?}");
    assert_eq!(recorded.get(), 0, "no outcome to record");
    assert_eq!(banking.order_state(order_id), PaymentOrderState::Sending, "its caller settles it");
    assert_eq!(banking.bank().requests, 1, "not sent again");
}

#[test]
fn an_order_answered_with_an_error_is_recorded_as_unknown() {
    let banking = Banking::new("bank-order-error", full_sandbox());
    let (order_id, request) = banking.order_to_send();
    // The TAN is declined after the order's checkpoint.
    banking.shell.answers([Scripted::Types(PIN, false)]);
    let recorded = Rc::new(Cell::new(0));
    let result = banking.send_order(order_id, request, &recorded);
    banking.fixture.host.run_until(|| result.borrow().is_some());

    let failure = result.take().unwrap().unwrap_err();
    assert!(failure.is_cancelled(), "{failure:?}");
    assert_eq!(recorded.get(), 1);
    assert_eq!(banking.order_state(order_id), PaymentOrderState::Unknown);
    assert_eq!(banking.bank().requests, 1, "not sent again");
}

#[test]
fn a_second_operation_fails_as_busy_but_waits_for_a_quick_query() {
    let banking = Banking::new("bank-busy", full_sandbox());
    let host = &banking.fixture.host;
    let (request, other) = (banking.sync_request(), banking.sync_request());
    banking.shell.answers([Scripted::Types(PIN, false), Scripted::LeavesOpen]);
    let sync = banking.start(request);
    host.run_until(|| !banking.shell.open.borrow().is_empty());

    assert_eq!(banking.run(other).unwrap_err(), BankFailure::Busy);
    banking.service.cancel();
    host.run_until(|| sync.borrow().is_some());

    let held_up = banking.stop_at(CAPABILITIES);
    let quick = banking.start(Request::Capabilities);
    banking.until_reached(&held_up);
    let started = banking.launcher.started.borrow().len();
    let next = banking.start(Request::Capabilities);
    host.run_ready();
    assert_eq!(banking.launcher.started.borrow().len(), started, "waits for the quick query");
    held_up.go_on();
    host.run_until(|| quick.borrow().is_some() && next.borrow().is_some());
    assert!(quick.take().unwrap().is_ok() && next.take().unwrap().is_ok());
    assert_eq!(banking.launcher.started.borrow().len(), started + 1);
}

// -- Electronic statements -----------------------------------------------------

#[test]
fn statements_that_are_due_come_along_with_a_sync_once_a_day() {
    let banking = Banking::new("statements-due", full_sandbox());
    let accounts = banking.fetch_statements_daily();

    let report = banking.synchronize();

    assert_eq!(banking.shell.asked(), [("pin", true), ("tan", false)], "one PIN; the TAN is the account data's");
    assert_eq!(banking.bank().requests, 1, "one request");
    assert_eq!((report.new_statements, report.failures.len(), report.notices.len()), (2, 0, 0));
    assert!(report.updated_accounts > 0 && report.summary().ends_with(", 2 new statements"), "{}", report.summary());
    assert_eq!(banking.bank().acknowledged, [1, 2]);
    for account in accounts {
        assert_eq!(banking.statements_of(account), (Some(StatementOutcome::Done), 1));
    }
    assert!(!banking.statements_are_due(), "fetched today");

    // Switched off, by hand and tomorrow's sync are independent of it.
    banking.fixture.app.set_statement_schedule(accounts[0], None);
    let tomorrow = SyncOptions { today: banking.today.add_days(1), history_from: None };
    let operations = kontofux_banking::SupportedOperations { statements: true, ..Default::default() };
    let plans = banking.read(|db| sync::plan(db, SyncScope::All, tomorrow, operations));
    let due: Vec<u64> = plans.iter().flat_map(|plan| &plan.statements).map(|planned| planned.account_id).collect();
    assert_eq!(due, [accounts[1]]);
}

#[test]
fn a_statement_that_cannot_be_stored_costs_the_sync_nothing_else() {
    let banking = Banking::new("statements-not-stored", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    // No directory can be where a file is.
    let directory = banking.fixture.app.dirs().database_path().with_file_name("attachments");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::write(&directory, "in the way").unwrap();

    let report = banking.synchronize();

    assert!(report.updated_accounts > 0 && report.failures.is_empty(), "{report:?}");
    assert_eq!((report.new_statements, report.notices.len(), report.statements_failed.len()), (0, 0, 2));
    assert!(banking.bank().acknowledged.is_empty(), "the bank offers them again");
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::Failed), 0));
    assert!(!banking.statements_are_due(), "tried again tomorrow");
    assert_eq!(report.heading(), "Synchronization Complete");
}

/// One sync window: the progress names each step, a TAN for statements is
/// asked like any other, for the step it is for, and may be skipped. A
/// skipped one is asked again on the next day with a sync, and is no
/// failure.
#[test]
fn a_tan_for_statements_is_asked_for_its_step_and_may_be_skipped() {
    let banking = Banking::new("statements-tan", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    let names = accounts.map(|account| banking.read(|db| db.account(account).unwrap().name.clone()));
    banking.bank().statements = Statements::AsksForTan;
    let plan = banking.sync_plan();

    let report = banking.start_sync(plan);
    banking.shell.answers([Scripted::Skips, Scripted::Types(TAN, false)]);
    banking.fixture.host.run_until(|| report.borrow().is_some());
    let report = report.take().unwrap();

    let asked: Vec<(String, Option<String>, bool)> = banking
        .shell
        .asked
        .borrow()
        .iter()
        .map(|question| {
            let kind = if matches!(question.prompt, Prompt::Secret(_)) { "pin" } else { "tan" };
            (kind.to_owned(), question.step.clone(), question.prompt.is_skippable())
        })
        .collect();
    let statements_of = |name: &str| Some(format!("Fetching statements for {name}"));
    assert_eq!(
        asked,
        [
            ("pin".to_owned(), None, false),
            ("tan".to_owned(), None, false),
            ("tan".to_owned(), statements_of(&names[0]), true),
            ("tan".to_owned(), statements_of(&names[1]), true),
        ]
    );
    let statuses: Vec<String> = banking
        .shell
        .views
        .borrow()
        .last()
        .unwrap()
        .1
        .calls
        .borrow()
        .iter()
        .filter(|call| call.starts_with("status "))
        .cloned()
        .collect();
    assert!(statuses.iter().any(|status| status.contains("Fetching transactions for")), "{statuses:?}");
    assert!(statuses.last().is_some_and(|status| status.contains(&format!("Fetching statements for {}", names[1]))));

    assert!(report.updated_accounts > 0 && report.failures.is_empty() && report.notices.is_empty(), "{report:?}");
    assert!(!report.stopped && !report.cancelled);
    assert_eq!((report.new_statements, report.statements_skipped.clone()), (1, vec![names[0].clone()]));
    assert!(report.summary().ends_with(&format!("Statements of {} were skipped; asked again tomorrow.", names[0])));
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::NeedsTan), 0));
    assert_eq!(banking.statements_of(accounts[1]), (Some(StatementOutcome::Done), 1));
    assert_eq!(banking.bank().acknowledged, [2], "only what was stored");
    assert!(!banking.statements_are_due(), "asked again tomorrow, not today");
    let tomorrow = banking.read(|db| db.account_link(accounts[0]).unwrap().statement_fetch.next_due(banking.today));
    assert_eq!(tomorrow, Some(banking.today.add_days(1)), "not paused");
}

/// Cancel is not Skip: the synchronization stops, the account data are
/// kept, and the statements count as no attempt.
#[test]
fn cancelling_at_a_statements_tan_cancels_the_synchronization_and_keeps_the_account_data() {
    let banking = Banking::new("statements-tan-cancel", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    banking.bank().statements = Statements::AsksForTan;

    // The script runs out at the statements' TAN: the user cancels.
    let report = banking.synchronize();

    assert!(report.updated_accounts > 0 && report.failures.is_empty(), "{report:?}");
    assert!(report.cancelled && report.stopped);
    assert_eq!(banking.statements_of(accounts[0]), (None, 0));
    assert!(banking.statements_are_due(), "tried again with the next sync");
}

/// The app keeps its own record of the user's Cancel: a helper that says
/// the TAN was skipped can't keep the synchronization going.
#[test]
fn the_user_s_cancel_stops_the_synchronization_whatever_the_helper_says() {
    let banking = Banking::new("statements-tan-claimed", full_sandbox());
    banking.fetch_statements_daily();
    banking.bank().statements = Statements::ClaimsSkipped;

    // The script runs out at the statements' TAN: the user cancels.
    let report = banking.synchronize();

    assert_eq!(report.statements_skipped.len(), 2, "what the helper claims");
    assert!(report.cancelled && report.stopped, "{report:?}");
    assert_eq!(report.heading(), "Synchronization Cancelled");
}

/// The bank refusing a fetch by hand changes nothing about the schedule's
/// last attempt; one that succeeds is the last one.
#[test]
fn a_fetch_by_hand_counts_for_the_schedule_once_it_reached_the_bank() {
    let banking = Banking::new("statements-by-hand", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    let by_hand = || {
        banking.shell.answers([Scripted::Types(PIN, false)]);
        let (app, service, today) = (banking.fixture.app.clone(), Rc::clone(&banking.service), banking.today);
        let scope = StatementScope::Account(accounts[0]);
        let fetched = async move { app.fetch_statements(&service, scope, today).await };
        banking.fixture.host.wait(fetched).expect("unlocked").expect("a bank")
    };
    banking.bank().statements = Statements::Refuses;
    assert_eq!(by_hand().failures.len(), 1);
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::Failed), 0));
    banking.bank().statements = Statements::OneEach;
    let fetched = by_hand();
    assert_eq!((fetched.stored, fetched.failures.len()), (1, 0));
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::Done), 1));
    let next = banking.read(|db| db.account_link(accounts[0]).unwrap().statement_fetch.next_due(banking.today));
    assert_eq!(next, Some(banking.today.add_days(1)), "done for today");
    let calls = banking.shell.views.borrow().last().unwrap().1.calls.borrow().clone();
    let step = format!(
        "status Some({:?})",
        format!("Fetching statements for {}", banking.read(|db| db.account(accounts[0]).unwrap().name.clone()))
    );
    assert!(calls.contains(&step), "{calls:?}");
}

/// The one case in which statements cost a sync its account data: the
/// helper is gone. The next sync, on the same day, gets them.
#[test]
fn a_helper_lost_at_the_statements_does_not_keep_the_next_sync_from_the_account_data() {
    let banking = Banking::new("statements-lost", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    let plan = banking.sync_plan();
    let at_statements = banking.stop_at(BEFORE_STATEMENTS);
    let report = banking.start_sync(plan);
    banking.until_reached(&at_statements);

    banking.process().die();
    at_statements.go_on();
    banking.fixture.host.run_until(|| report.borrow().is_some());

    let report = report.take().unwrap();
    assert_eq!((report.updated_accounts, report.failures.len()), (0, 1));
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::Failed), 0));
    assert!(!banking.statements_are_due());
    assert!(banking.synchronize().updated_accounts > 0);
}

/// They come along without a question, each named while it is fetched, and
/// are kept for their views.
#[test]
fn a_sync_brings_along_the_lists_of_the_orders_the_bank_holds() {
    let banking = Banking::new("held-orders", full_sandbox());
    let plan = banking.sync_plan();
    let lists: Vec<_> = plan.held_orders.iter().map(|planned| (planned.account_id, planned.fetch.clone())).collect();
    let index = lists.iter().position(|(_, fetch)| fetch.scheduled_transfers).expect("the demo bank lists them");
    let account = lists[index].0;

    let report = banking.synchronize();

    assert!(report.failures.is_empty() && report.held_orders_failed.is_empty(), "{report:?}");
    assert_eq!(banking.shell.asked(), [("pin", true), ("tan", false)], "for the account data");
    let done = HeldAttempt { day: banking.today, outcome: HeldOutcome::Done };
    assert_eq!(banking.scheduled_transfers_of(account), (Some(vec![format!("Rechnung {index}")]), Some(done)));
    let name = banking.read(|db| db.account(account).unwrap().name.clone());
    let step = format!("status Some({:?})", format!("Fetching scheduled transfers for {name}"));
    let calls = banking.shell.views.borrow().last().unwrap().1.calls.borrow().clone();
    assert!(calls.contains(&step), "{calls:?}");
}

/// The account data count, the lists kept stay, and nothing but the summary
/// says it. No other try on the same day.
#[test]
fn a_refused_list_of_held_orders_costs_the_sync_nothing() {
    let banking = Banking::new("held-orders-refused", full_sandbox());
    banking.synchronize();
    let account =
        banking.sync_plan().held_orders.iter().find(|planned| planned.fetch.scheduled_transfers).unwrap().account_id;
    let kept = banking.scheduled_transfers_of(account).0;
    assert!(kept.is_some());
    banking.bank().refuses_lists = true;

    let report = banking.synchronize();

    assert!(report.updated_accounts > 0 && report.failures.is_empty() && report.notices.is_empty(), "{report:?}");
    assert!(report.summary().contains("could not all be fetched"), "{}", report.summary());
    let failed = HeldAttempt { day: banking.today, outcome: HeldOutcome::Failed };
    assert_eq!(banking.scheduled_transfers_of(account), (kept, Some(failed)));
    assert!(banking.sync_plan().held_orders.is_empty(), "tomorrow again");
}

/// A sync leaves out a list the bank wants a TAN for, without a question; by
/// hand it comes with one. The next sync asks again, which costs no TAN.
#[test]
fn a_list_that_wants_a_tan_comes_only_by_hand() {
    let banking = Banking::new("held-orders-by-hand", full_sandbox());
    banking.bank().lists_want_tan = true;
    banking.synchronize();
    let planned = || {
        let plan = banking.sync_plan();
        let planned = plan.held_orders.iter().find(|planned| planned.fetch.scheduled_transfers).unwrap().clone();
        (plan.connection.clone(), planned)
    };
    let (connection, list) = planned();
    let attempt = |outcome| Some(HeldAttempt { day: banking.today, outcome });
    let known = banking.scheduled_transfers_of(list.account_id);
    assert_eq!(known, (Some(vec![]), attempt(HeldOutcome::NeedsTan)), "the list from before stays");

    banking.shell.answers([Scripted::Types(PIN, false), Scripted::Types(TAN, false)]);
    let request = Request::ListScheduledTransfers { connection, account: list.fetch.account.clone() };
    let fetched = {
        let service = Rc::clone(&banking.service);
        banking.fixture.host.wait(async move { service.fetch(request, &StepNames::default(), None).await })
    };
    let Ok(Response::ScheduledTransfers(listing)) = fetched.response else { panic!("{:?}", fetched.response) };
    let state = banking.fixture.app.keep_held_orders(list.account_id, banking.connection_id(), listing);

    assert!(state.is_current() && state.doubts().is_empty());
    assert_eq!(banking.scheduled_transfers_of(list.account_id), (Some(vec![]), attempt(HeldOutcome::Done)));
    assert_eq!(planned().1, list);
}

/// Chosen for an account whose bank wants a TAN for its lists, each list's TAN is
/// asked for with the list's name, and may be skipped: no failure, and asked
/// again tomorrow.
#[test]
fn a_tan_for_a_list_is_asked_for_only_where_the_user_chose_that_and_may_be_skipped() {
    let banking = Banking::new("held-orders-tan", full_sandbox());
    banking.bank().lists_want_tan = true;
    let both = |plan: &ConnectionPlan| {
        let lists = plan.held_orders.iter();
        lists.filter(|planned| planned.fetch.standing_orders && planned.fetch.scheduled_transfers).count()
    };
    let plan = banking.sync_plan();
    assert!(both(&plan) > 0);
    let account =
        plan.held_orders.iter().find(|p| p.fetch.standing_orders && p.fetch.scheduled_transfers).unwrap().account_id;
    banking.fixture.app.set_held_fetching(account, HeldFetching::Always);

    let report = banking.start_sync(banking.sync_plan());
    banking.shell.answers([Scripted::Skips, Scripted::Types(TAN, false)]);
    banking.fixture.host.run_until(|| report.borrow().is_some());
    let report = report.take().unwrap();

    let name = banking.read(|db| db.account(account).unwrap().name.clone());
    let asked: Vec<(Option<String>, bool)> = banking.shell.asked.borrow()[2..]
        .iter()
        .map(|question| (question.step.clone(), question.prompt.is_skippable()))
        .collect();
    let step = |list: &str| (Some(format!("Fetching {list} for {name}")), true);
    assert_eq!(asked, [step("standing orders"), step("scheduled transfers")]);
    assert!(report.failures.is_empty() && report.notices.is_empty() && !report.stopped, "{report:?}");
    let skipped = format!("Standing orders or scheduled transfers of {name} were skipped; asked again tomorrow.");
    assert!(report.summary().ends_with(&skipped), "{}", report.summary());
    let (standing, _) = banking.read(|db| db.held_orders_attempt(account, HeldKind::StandingOrders));
    assert_eq!(standing, Some(HeldAttempt { day: banking.today, outcome: HeldOutcome::Declined }));
    assert!(banking.scheduled_transfers_of(account).0.is_some());

    let planned_on = |day| banking.sync_plan_on(day).held_orders.into_iter().find(|p| p.account_id == account).unwrap();
    assert!(!planned_on(banking.today).fetch.standing_orders, "not today");
    let tomorrow = planned_on(banking.today.add_days(1)).fetch;
    assert!(tomorrow.standing_orders && tomorrow.ask_for_tan);
    banking.fixture.app.set_held_fetching(account, HeldFetching::ByHand);
    let plan = banking.sync_plan_on(banking.today.add_days(1));
    assert!(plan.held_orders.iter().all(|planned| planned.account_id != account), "only by hand");
}

/// Cancel at a list's TAN is not Skip: the synchronization stops, the account
/// data are kept, and neither the lists nor the statements count as tried.
#[test]
fn cancelling_at_a_list_s_tan_cancels_the_synchronization_and_keeps_the_account_data() {
    let banking = Banking::new("held-orders-tan-cancel", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    banking.bank().lists_want_tan = true;
    banking.fixture.app.set_held_fetching(accounts[0], HeldFetching::Always);
    let attempts = || {
        let kinds = [HeldKind::StandingOrders, HeldKind::ScheduledTransfers];
        banking.read(|db| kinds.map(|kind| db.held_orders_attempt(accounts[0], kind)))
    };
    let before = attempts();

    // The script runs out at the first list's TAN: the user cancels.
    let report = banking.synchronize();

    assert!(report.updated_accounts > 0 && report.failures.is_empty(), "{report:?}");
    assert!(report.cancelled && report.stopped);
    assert!(report.held_orders_failed.is_empty() && report.held_orders_skipped.is_empty(), "{report:?}");
    assert_eq!(attempts(), before);
    let asks_again = banking.sync_plan().held_orders.iter().any(|planned| planned.account_id == accounts[0]);
    assert!(asks_again && banking.statements_are_due(), "tried again with the next sync");
}

/// A bank may refuse the statements while the TAN skipped for a list is open:
/// they count as skipped, too, which pauses nothing.
#[test]
fn a_tan_skipped_for_a_list_makes_no_failure_of_the_statements() {
    for (answers, outcome) in [
        ([Scripted::Skips, Scripted::Skips], StatementOutcome::NeedsTan),
        ([Scripted::Types(TAN, false), Scripted::Types(TAN, false)], StatementOutcome::Failed),
    ] {
        let banking = Banking::new("held-orders-skipped", full_sandbox());
        let accounts = banking.fetch_statements_daily();
        banking.fixture.app.set_held_fetching(accounts[0], HeldFetching::Always);
        {
            let mut bank = banking.bank();
            bank.lists_want_tan = true;
            bank.statements = Statements::Refuses;
        }

        let report = banking.start_sync(banking.sync_plan());
        banking.shell.answers(answers);
        banking.fixture.host.run_until(|| report.borrow().is_some());

        assert!(report.take().unwrap().updated_accounts > 0);
        assert_eq!(banking.statements_of(accounts[0]), (Some(outcome), 0));
    }
}

/// Sends an instant transfer the bank hadn't settled when Kontofux stopped
/// asking.
fn open_instant_transfer(banking: &Banking) -> u64 {
    let (id, _) = banking.order_of_kind_to_send(PaymentOrderKind::InstantTransfer);
    let mut extras = BankExtras::builder();
    extras.text(keys::ORDER_ID, "IP-1");
    let outcome = kontofux_core::PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: Some(InstantStatus::InProcess),
        extras: extras.build(),
    };
    let recorded = banking
        .fixture
        .app
        .mutate(Change::Hidden, |database| database.record_payment_outcome(id, outcome, Timestamp::now()));
    recorded.unwrap().unwrap();
    id
}

/// A synchronization asks what became of an instant transfer. Only a failure
/// is told, once, as the user may have to pay again.
#[test]
fn a_sync_learns_what_became_of_an_instant_transfer() {
    for status in [InstantStatus::Executed, InstantStatus::Failed, InstantStatus::InProcess] {
        let banking = Banking::new("instant-again", full_sandbox());
        let id = open_instant_transfer(&banking);
        banking.bank().instant_outcome = Some(InstantOutcome::Reported { status, code: None });

        let report = banking.synchronize();

        assert_eq!(banking.read(|db| db.payment_order(id).unwrap().instant_status()), Some(status));
        assert!(report.updated_accounts > 0 && report.failures.is_empty(), "{report:?}");
        let told: Vec<_> = report.notices.iter().map(|notice| notice.message.as_str()).collect();
        if status == InstantStatus::Failed {
            let [text] = told[..] else { panic!("{told:?}") };
            assert!(text.contains("Erika Mustermann") && text.contains("should come back"), "{text}");
            assert!(!report.notices[0].subject.is_empty(), "the account's name");
        } else {
            assert!(told.is_empty(), "{told:?}");
        }
        assert_eq!(banking.sync_plan().instant_orders.len(), usize::from(status == InstantStatus::InProcess));
        assert!(banking.synchronize().notices.is_empty(), "told once");
    }
}

/// A TAN isn't asked for, and a question that ended the dialog or the helper
/// gives the next sync of the day a chance: it goes without them.
#[test]
fn a_question_about_an_instant_transfer_that_costs_something_isnt_asked_again_that_day() {
    let banking = Banking::new("instant-given-up", full_sandbox());
    open_instant_transfer(&banking);
    banking.bank().instant_outcome = Some(InstantOutcome::WantsTan);
    assert!(banking.synchronize().notices.is_empty());
    assert_eq!(banking.sync_plan().instant_orders, []);

    let banking = Banking::new("instant-ended", full_sandbox());
    open_instant_transfer(&banking);
    banking.bank().instant_outcome = Some(InstantOutcome::EndedDialog);
    banking.synchronize();
    assert_eq!(banking.sync_plan().instant_orders, []);
    assert_eq!(banking.instant_orders_tomorrow(), 1);

    let banking = Banking::new("instant-lost", full_sandbox());
    let id = open_instant_transfer(&banking);
    let plan = banking.sync_plan();
    assert_eq!(plan.instant_orders.len(), 1);
    let after_question = banking.stop_at(BEFORE_STATEMENTS);
    let report = banking.start_sync(plan);
    banking.until_reached(&after_question);
    banking.process().kill().unwrap();
    after_question.go_on();
    banking.fixture.host.run_until(|| report.borrow().is_some());
    assert_eq!(banking.sync_plan().instant_orders, []);
    assert_eq!(banking.instant_orders_tomorrow(), 1);
    let status = banking.read(|db| db.payment_order(id).unwrap().instant_status());
    assert_eq!(status, Some(InstantStatus::InProcess));
}

/// A bank that turns a login away ("not now") was asked nothing.
#[test]
fn a_login_that_fails_leaves_an_instant_transfer_open() {
    let banking = Banking::new("instant-login-failed", full_sandbox());
    open_instant_transfer(&banking);
    banking.bank().login_fails = Some(BankErrorKind::Backend);
    for _ in 0..2 {
        assert_eq!(banking.synchronize().failures.len(), 1);
        assert_eq!(banking.instant_orders_tomorrow(), 1);
    }
}

/// If the helper dies, perhaps over a list, the next sync of the day gets
/// the account data without them.
#[test]
fn a_helper_lost_after_the_lists_of_held_orders_keeps_no_sync_from_the_account_data() {
    let banking = Banking::new("held-orders-lost", full_sandbox());
    let plan = banking.sync_plan();
    assert!(!plan.held_orders.is_empty());
    let after_lists = banking.stop_at(BEFORE_STATEMENTS);
    let report = banking.start_sync(plan);
    banking.until_reached(&after_lists);

    banking.process().die();
    after_lists.go_on();
    banking.fixture.host.run_until(|| report.borrow().is_some());

    assert_eq!(report.take().unwrap().updated_accounts, 0);
    assert!(banking.sync_plan().held_orders.is_empty());
    assert!(banking.synchronize().updated_accounts > 0);
}

/// A connection contacted only for statements, whose PIN the user
/// declines (`series_cancelled` false), or whose series the user cancels.
fn sync_statements_alone(banking: &Banking, series_cancelled: bool) -> SyncReport {
    let mut plan = banking.sync_plan();
    plan.accounts.clear();
    plan.held_orders.clear();
    let (app, service, today) = (banking.fixture.app.clone(), Rc::clone(&banking.service), banking.today);
    let report = async move {
        let mut report = SyncReport::default();
        app.synchronize_connection(&service, &plan, today, || series_cancelled, &mut report).await;
        report
    };
    banking.fixture.host.wait(report)
}

/// Not asked again that day, and the series goes on.
#[test]
fn a_pin_declined_for_statements_alone_skips_the_connection_for_the_day() {
    let banking = Banking::new("statements-declined", full_sandbox());
    let accounts = banking.fetch_statements_daily();

    let report = sync_statements_alone(&banking, false);

    assert_eq!(banking.shell.asked(), [("pin", true)]);
    assert!(!report.stopped && !report.cancelled && report.failures.is_empty(), "{report:?}");
    assert_eq!(report.statements_declined.len(), 1);
    assert_eq!(banking.statements_of(accounts[0]), (Some(StatementOutcome::Declined), 0));
    assert!(!banking.statements_are_due(), "asked again tomorrow");
}

/// Cancel on the login's TAN, not the PIN: the synchronization stops, as
/// everywhere, and the statements count as no attempt.
#[test]
fn a_tan_cancelled_for_statements_alone_cancels_the_synchronization() {
    let banking = Banking::new("statements-alone-tan", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    banking.shell.answers([Scripted::Types(PIN, false)]);

    let report = sync_statements_alone(&banking, false);

    assert_eq!(banking.shell.asked(), [("pin", true), ("tan", false)]);
    let bank = banking.read(|db| db.bank_connection(banking.connection_id()).unwrap().name.clone());
    let step = banking.shell.asked.borrow()[1].step.clone();
    assert_eq!(step, Some(format!("Fetching statements from {bank}")), "for all of its accounts");
    assert!(report.stopped && report.cancelled && report.statements_declined.is_empty(), "{report:?}");
    assert!(!report.summary().contains("No PIN"));
    assert_eq!(banking.statements_of(accounts[0]), (None, 0));
    assert!(banking.statements_are_due());
}

#[test]
fn a_cancelled_synchronization_records_no_declined_pin() {
    let banking = Banking::new("statements-cancelled", full_sandbox());
    let accounts = banking.fetch_statements_daily();

    let report = sync_statements_alone(&banking, true);

    assert!(report.stopped && report.cancelled && report.statements_declined.is_empty(), "{report:?}");
    assert_eq!(banking.statements_of(accounts[0]), (None, 0));
    assert!(banking.statements_are_due());
}

#[test]
fn a_failed_login_is_no_attempt_to_fetch_statements() {
    let banking = Banking::new("statements-login", full_sandbox());
    let accounts = banking.fetch_statements_daily();
    let plan = banking.sync_plan();
    banking.shell.answers([Scripted::Types("99999", false)]);

    let report = banking.start_sync(plan);
    banking.fixture.host.run_until(|| report.borrow().is_some());

    assert_eq!(report.take().unwrap().failures.len(), 1);
    assert_eq!(banking.statements_of(accounts[0]), (None, 0));
    assert!(banking.statements_are_due(), "the next sync tries again");
}

// ---------------------------------------------------------------------------
// Plugin connections
// ---------------------------------------------------------------------------

const PLUGIN_LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

fn plugin_login() -> kontofux_core::plugin::PluginLogin {
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
    PluginLogin {
        plugin: PluginId::new("example-card").unwrap(),
        signer: SignerId::from_bytes([1; 32]),
        settings: PluginSettings::default(),
    }
}

impl Banking {
    /// Adds a connection through the plugin "example-card", approved as
    /// `enabled`, with "Allow Plugins" `allowed`, a stored state and a
    /// remembered secret; its id.
    fn add_plugin_connection(&self, allowed: bool, enabled: bool) -> u64 {
        use kontofux_core::plugin::{PluginCredentials, PluginKind, PluginVersion};
        use kontofux_core::{BackendState, ConnectionKind, PluginApproval, PluginLinks, PluginPermissions};
        let login = plugin_login();
        let backend = login.plugin.backend_id();
        self.fixture
            .app
            .mutate(Change::Hidden, |database| {
                database
                    .record_plugin_approval(PluginApproval {
                        plugin: login.plugin.clone(),
                        signer: login.signer,
                        enabled,
                        bundle_hash: [9; 32],
                        permissions: PluginPermissions {
                            kind: PluginKind::Aggregator,
                            hosts: vec!["api.example.org".into()],
                            login_hosts: vec![],
                            logins: vec![],
                            links: PluginLinks::default(),
                            account_types: vec![kontofux_core::AccountType::Checking],
                            credentials: PluginCredentials::CredentialBundle,
                        },
                        highest_version: PluginVersion { major: 1, minor: 0, patch: 0 },
                    })
                    .unwrap();
                database.set_plugins_allowed(allowed);
                let kind = ConnectionKind::Plugin(login.clone());
                let id = database.add_bank_connection("Card".into(), kind, backend.clone(), Some(PLUGIN_LOGIN.into()));
                database.set_backend_state(BackendState {
                    backend: backend.clone(),
                    login: PLUGIN_LOGIN.into(),
                    format: 1,
                    data: vec![1, 2, 3],
                    captured_at: Timestamp(0),
                });
                database.change_pin_storage(id, PinChange::Remember);
                database.change_pin_storage(id, PinChange::Accepted(LoginSecret::new("api-key".into()).unwrap()));
                id
            })
            .unwrap()
    }
}

/// No request of a plugin connection or a new plugin login starts a
/// helper, whatever its plugin's switches say: a disabled plugin's setup
/// starts nothing, and nothing of a plugin connection ever goes to the bank
/// helper.
#[test]
fn no_plugin_request_starts_anything() {
    use kontofux_banking::SetupRequest;
    let banking = Banking::new("bank-plugin-gate", full_sandbox());
    let connection = ConnectionRef {
        kind: kontofux_core::ConnectionKind::Plugin(plugin_login()),
        backend_ref: Some(PLUGIN_LOGIN.into()),
    };
    let requests = || {
        [
            Request::Setup(SetupRequest::CreateLogin {
                name: "Card".into(),
                kind: kontofux_core::ConnectionKind::Plugin(plugin_login()),
                login: Some("p1.BBECAwQFBgcICQoLDA0ODw".into()),
            }),
            Request::Setup(SetupRequest::RefreshAccounts { connection: connection.clone() }),
            Request::FetchAccountData {
                connection: connection.clone(),
                fetch: FetchRequest {
                    held_orders: vec![],
                    instant_orders: vec![],
                    accounts: vec![],
                    statements: vec![],
                    movements_without_tan: false,
                },
            },
            Request::FetchStatements {
                connection: connection.clone(),
                request: StatementsRequest { accounts: vec![] },
            },
        ]
    };
    let mut first = true;
    for (allowed, enabled) in [(false, false), (true, false), (false, true), (true, true)] {
        if first {
            first = false;
        } else {
            banking.fixture.app.mutate(Change::Hidden, |database| {
                database.forget_plugin(&plugin_login().plugin);
                database.bank_connections.retain(|stored| stored.backend_ref.as_deref() != Some(PLUGIN_LOGIN));
            });
        }
        banking.add_plugin_connection(allowed, enabled);
        for request in requests() {
            let failure = banking.run(request.clone()).unwrap_err();
            assert!(failure.sent_nothing(), "{failure:?} for {request:?}");
        }
    }
    assert!(banking.launcher.started.borrow().is_empty(), "no helper started");
    assert_eq!(banking.bank().requests, 0);
}

/// "Forget" waits for the running operation: it would write the plugin's
/// state back. Once forgotten, nothing of the old signer comes back, not
/// even through an earlier undo point.
#[test]
fn a_plugin_is_forgotten_only_while_no_operation_runs() {
    let banking = Banking::new("bank-plugin-forget", full_sandbox());
    let (host, app) = (&banking.fixture.host, &banking.fixture.app);
    let card = banking.add_plugin_connection(true, true);
    let plugin = plugin_login().plugin;
    let (_, undo) = app.mutate_with_undo(Change::Hidden, |_| Ok::<_, ()>(())).unwrap().unwrap();

    banking.shell.answers([Scripted::Types(PIN, false), Scripted::LeavesOpen]);
    let result = banking.start(banking.sync_request());
    host.run_until(|| !banking.shell.open.borrow().is_empty());
    assert_eq!(
        kontofux_app::plugins::forget(app, &banking.service, &plugin),
        Err(kontofux_app::plugins::ForgetError::Running)
    );
    assert!(banking.read(|database| database.plugins().approval(&plugin).is_some()));
    let tan = banking.open_question();
    banking.type_into(tan, TAN);
    host.run_until(|| result.borrow().is_some());
    assert!(result.take().unwrap().is_ok());

    let forgotten = kontofux_app::plugins::forget(app, &banking.service, &plugin).unwrap();

    assert_eq!(forgotten.map(|approval| approval.signer), Some(plugin_login().signer));
    banking.read(|database| {
        assert!(database.plugins().approval(&plugin).is_none());
        assert!(database.backend_state(&plugin.backend_id(), PLUGIN_LOGIN).is_none());
        let connection = database.bank_connections.iter().find(|stored| stored.id == card).unwrap();
        assert_eq!(connection.pin, kontofux_core::PinStorage::Off);
    });
    assert_eq!(app.undo(undo), kontofux_app::undo::UndoOutcome::Outdated);
    assert!(banking.read(|database| database.backend_state(&plugin.backend_id(), PLUGIN_LOGIN).is_none()));
}

// ---------------------------------------------------------------------------
// The plugin host
// ---------------------------------------------------------------------------

/// The test plugin's code: no component, the in-process "host" never runs it.
const PLUGIN_CODE: &[u8] = b"\0asm\x0d\0\x01\0 the code of the test plugin";

/// What the in-process plugin host's backend does when asked for the
/// accounts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PluginBehaviour {
    /// Answers two accounts.
    Answers,
    /// Asks for a PIN, which an aggregator with a credential bundle may not.
    AsksForAPassword,
    /// Asks for its password while its login is created (then fails).
    AsksForAPasswordAtSetup,
    /// Asks for its password when refreshing, and reports it accepted.
    AsksForAPasswordAndAccepts,
    /// Asks to open its page `0` first.
    OpensLink(kontofux_banking::plugin::PluginLink),
    /// Signs in through the sign-in window (its login `main`), reports the
    /// password accepted or rejected if `verdict` says so, then fails if
    /// `then_fails`.
    SignsIn { verdict: Option<bool>, then_fails: bool },
    /// Says its consent ends on `until` (if given), then fails if
    /// `then_fails`.
    SaysConsentEnds { until: Option<kontofux_core::Date>, then_fails: bool },
}

/// A plugin backend in this process, as the plugin host would run it.
struct InProcessPlugin {
    id: BackendId,
    behaviour: PluginBehaviour,
    /// What its sign-ins brought: the cookies' names, or how they ended.
    signed_in: Arc<Mutex<Vec<String>>>,
    /// How many requests reached it.
    requests: Arc<AtomicU32>,
    /// If set, its first request waits for a message on it (after counting).
    hold: Option<mpsc::Receiver<()>>,
}

impl BankBackend for InProcessPlugin {
    fn id(&self) -> BackendId {
        self.id.clone()
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if let PluginBehaviour::SaysConsentEnds { until, then_fails } = self.behaviour {
            if let Some(until) = until {
                op.emit(kontofux_banking::Event::ConsentExpires { until });
            }
            if then_fails {
                return Err(BankError::new(BankErrorKind::ServiceUnavailable, "the service is away"));
            }
        }
        let accounts: Vec<_> = fetch
            .accounts
            .iter()
            .map(|asked| AccountFetchResult { account: asked.account.clone(), outcome: Ok(AccountData::default()) })
            .collect();
        Ok(FetchedData::from(accounts))
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Err(BankError::unsupported("capabilities"))
    }

    fn setup(
        &mut self,
        op: &Operation,
        request: &kontofux_banking::SetupRequest,
    ) -> Result<kontofux_banking::SetupResponse, BankError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if let Some(hold) = self.hold.take() {
            let _ = hold.recv();
        }
        if self.behaviour == PluginBehaviour::AsksForAPasswordAtSetup {
            if let kontofux_banking::SetupRequest::CreateLogin { .. } = request {
                let prompt = SecretPrompt { text: String::new(), min_len: 1, max_len: 64, numeric: false, login: None };
                op.ask_secret(prompt).map_err(|_| BankError::cancelled())?;
                return Err(BankError::unsupported("this test plugin creates no login"));
            }
        }
        let kontofux_banking::SetupRequest::RefreshAccounts { connection } = request else {
            return Err(BankError::unsupported("this step"));
        };
        if self.behaviour == PluginBehaviour::AsksForAPasswordAndAccepts {
            let login = connection.backend_ref.clone().unwrap_or_default();
            let prompt = SecretPrompt {
                text: String::new(),
                min_len: 1,
                max_len: 64,
                numeric: false,
                login: Some(login.clone()),
            };
            op.ask_secret(prompt).map_err(|_| BankError::cancelled())?;
            op.emit(kontofux_banking::Event::PinChecked { login, accepted: true });
        }
        if self.behaviour == PluginBehaviour::AsksForAPassword {
            let prompt = SecretPrompt {
                text: String::new(),
                min_len: 1,
                max_len: 64,
                numeric: false,
                login: connection.backend_ref.clone(),
            };
            op.ask_secret(prompt).map_err(|_| BankError::cancelled())?;
        }
        if let PluginBehaviour::OpensLink(link) = self.behaviour {
            op.open_link(kontofux_banking::LinkPrompt { link }).map_err(|_| BankError::cancelled())?;
        }
        // Refreshing the accounts says it too: it must not count.
        if let PluginBehaviour::SaysConsentEnds { until: Some(until), .. } = self.behaviour {
            op.emit(kontofux_banking::Event::ConsentExpires { until });
        }
        if let PluginBehaviour::SignsIn { verdict, then_fails } = self.behaviour {
            let answer = op.sign_in(SignInPrompt { login: "main".into() }).map_err(|_| BankError::cancelled())?;
            let seen = match &answer {
                SignInAnswer::SignedIn(cookies) => {
                    cookies.as_slice().iter().map(|cookie| format!("{}@{}", cookie.name, cookie.domain)).collect()
                }
                other => vec![format!("{other:?}")],
            };
            lock(&self.signed_in).extend(seen);
            let SignInAnswer::SignedIn(_) = answer else { return Err(BankError::cancelled()) };
            if let Some(accepted) = verdict {
                let login = connection.backend_ref.clone().unwrap_or_default();
                op.emit(kontofux_banking::Event::PinChecked { login, accepted });
            }
            if then_fails {
                return Err(BankError::unsupported("reading the accounts after the sign-in"));
            }
        }
        Ok(kontofux_banking::SetupResponse::Accounts(vec![]))
    }
}

/// Starts [`InProcessPlugin`] behind `serve_plugin` on a thread instead of
/// the plugin host; writes down how it was started and what it was sent.
struct InProcessPluginHost {
    behaviour: PluginBehaviour,
    started: RefCell<Vec<Started>>,
    loaded: Arc<Mutex<Vec<kontofux_banking::plugin::PluginCode>>>,
    /// Runs (once) when the host is started, on the UI thread.
    on_start: RefCell<Option<Box<dyn FnOnce()>>>,
    /// If set, loading the plugin waits for a message on it.
    hold_load: Mutex<Option<mpsc::Receiver<()>>>,
    /// Requests that reached the plugin's backend.
    requests: Arc<AtomicU32>,
    /// If set, the plugin's first request waits for a message on it.
    hold_request: Mutex<Option<mpsc::Receiver<()>>>,
    /// The hosts started.
    processes: RefCell<Vec<FakeProcess>>,
    /// What the plugin's sign-ins brought.
    signed_in: Arc<Mutex<Vec<String>>>,
    /// Every byte the app sent the hosts.
    received: Arc<Mutex<Vec<u8>>>,
}

/// Reads on, keeping a copy of what it read.
struct Tee {
    pipe: PipeReader,
    copy: Arc<Mutex<Vec<u8>>>,
}

impl Read for Tee {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.pipe.read(buffer)?;
        lock(&self.copy).extend_from_slice(&buffer[..read]);
        Ok(read)
    }
}

impl HelperLauncher for InProcessPluginHost {
    fn start(&self, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Result<HelperChannels, String> {
        let pipe = || io::pipe().map_err(|e| e.to_string());
        let (requests, to_service) = pipe()?;
        let (from_service, responses) = pipe()?;
        let (output, stdout) = pipe()?;
        let (log, log_writer) = pipe()?;
        self.started.borrow_mut().push((args, environment));
        if let Some(on_start) = self.on_start.borrow_mut().take() {
            on_start();
        }
        let process = FakeProcess::default();
        lock(&process.state).stdout = Some(stdout);
        self.processes.borrow_mut().push(process.clone());
        let config = ServiceConfig { sandbox: full_sandbox(), ..ServiceConfig::default() };
        let (hold, reached) = (lock(&self.hold_load).take(), Arc::clone(&self.requests));
        let hold_request = lock(&self.hold_request).take();
        let (forwarding, bank) = (process.clone(), Arc::new(Mutex::new(Bank::default())));
        thread::spawn(move || forward_frames(from_service, forwarding, bank));
        let (ending, loaded, behaviour) = (process.clone(), Arc::clone(&self.loaded), self.behaviour);
        let (signed_in, requests) =
            (Arc::clone(&self.signed_in), Tee { pipe: requests, copy: Arc::clone(&self.received) });
        thread::spawn(move || {
            let load = move |code: kontofux_banking::plugin::PluginCode| {
                let id = code.plugin.backend_id();
                lock(&loaded).push(code);
                if let Some(hold) = hold {
                    let _ = hold.recv();
                }
                Ok(InProcessPlugin { id, behaviour, signed_in, requests: reached, hold: hold_request })
            };
            let served = kontofux_banking::service::serve_plugin(load, requests, responses, config);
            drop(log_writer);
            ending.exit(if served.is_ok() { 0 } else { 1 });
        });
        Ok(HelperChannels {
            input: Input::from_writer(to_service).map_err(|e| e.to_string())?,
            output: Output::from_reader(DriverEnd { pipe: output, read_to_end: Arc::clone(&process.read_to_end) })
                .map_err(|e| e.to_string())?,
            log: Output::from_reader(log).map_err(|e| e.to_string())?,
            process: Box::new(process),
        })
    }
}

/// The bytes of an unsigned bundle of the aggregator `test-card` of
/// `version`, holding `code` (its manifest names [`PLUGIN_CODE`]'s hash).
fn test_card_bundle(version: &str, code: &[u8]) -> Vec<u8> {
    test_card_bundle_keeping(version, code, "credential-bundle")
}

/// [`test_card_bundle`] whose connections keep `credentials`.
fn test_card_bundle_keeping(version: &str, code: &[u8], credentials: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(PLUGIN_CODE).iter().map(|byte| format!("{byte:02x}")).collect();
    let manifest = format!(
        "id = \"test-card\"\nname = \"Test Card\"\nversion = \"{version}\"\nkind = \"aggregator\"\napi = \"1.0\"\n\
         code = \"{digest}\"\ncredentials = \"{credentials}\"\naccount_types = [\"credit-card\"]\n\
         hosts = [\"api.example.org\"]\n\n[links]\nrenew = \"https://app.example.org/renew\"\n\n\
         [about]\nlicense = \"MIT\"\nsource = \"https://github.com/example/test\"\n"
    );
    let mut bundle = b"KFXPLUG1\x01".to_vec();
    for part in [&b""[..], manifest.as_bytes(), b"", code] {
        bundle.extend_from_slice(&(part.len() as u32).to_le_bytes());
        bundle.extend_from_slice(part);
    }
    bundle
}

/// An unsigned bundle (dev mode only, as under test) of the aggregator
/// `test-card`, installed in the user's plugin directory and approved;
/// with "Allow Plugins" on and a connection through it. Its connection.
fn install_test_plugin(banking: &Banking) -> ConnectionRef {
    install_test_plugin_with(banking, PLUGIN_CODE)
}

/// [`install_test_plugin`] with `code` in the bundle (the manifest names
/// [`PLUGIN_CODE`]'s hash).
fn install_test_plugin_with(banking: &Banking, code: &[u8]) -> ConnectionRef {
    install_test_plugin_keeping(banking, code, "credential-bundle")
}

/// [`install_test_plugin_with`] of a plugin whose connections keep
/// `credentials`.
fn install_test_plugin_keeping(banking: &Banking, code: &[u8], credentials: &str) -> ConnectionRef {
    use kontofux_app::plugins::{approve, read_bundle, Listed, ReadContext, TrustRoots};
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings};

    let bundle = test_card_bundle_keeping("1.0.0", code, credentials);
    let directory = banking.fixture.app.dirs().user_plugins_dir();
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("test-card.kfxplugin");
    std::fs::write(&path, bundle).unwrap();

    let login = PluginLogin {
        plugin: PluginId::new("test-card").unwrap(),
        signer: kontofux_app::plugins::signature::UNSIGNED_SIGNER,
        settings: PluginSettings::default(),
    };
    banking
        .fixture
        .app
        .mutate(Change::Hidden, |database| {
            let listed = read_bundle(
                &path,
                &ReadContext { roots: &TrustRoots::built_in(), registry: database.plugins(), dev_mode: true },
            );
            let Listed::Plugin(plugin) = listed else { panic!("{listed:?}") };
            approve(database, &plugin, true).unwrap();
            database.set_plugins_allowed(true);
            let kind = kontofux_core::ConnectionKind::Plugin(login.clone());
            database.add_bank_connection("Card".into(), kind, login.plugin.backend_id(), Some(PLUGIN_LOGIN.into()));
        })
        .unwrap();
    ConnectionRef { kind: kontofux_core::ConnectionKind::Plugin(login), backend_ref: Some(PLUGIN_LOGIN.into()) }
}

fn banking_with_plugin_host(label: &str, behaviour: PluginBehaviour) -> (Banking, Rc<InProcessPluginHost>) {
    let mut banking = Banking::new(label, full_sandbox());
    let host = Rc::new(InProcessPluginHost {
        behaviour,
        started: RefCell::default(),
        loaded: Arc::default(),
        on_start: RefCell::default(),
        hold_load: Mutex::default(),
        requests: Arc::default(),
        hold_request: Mutex::default(),
        processes: RefCell::default(),
        signed_in: Arc::default(),
        received: Arc::default(),
    });
    banking.service = BankService::with_launchers(
        &banking.fixture.app,
        banking.shell.clone(),
        banking.launcher.clone(),
        "/usr/libexec/kontofux-plugin-host".into(),
        host.clone(),
    );
    banking.service.set_window_launcher(banking.shell.clone());
    (banking, host)
}

/// A plugin's request goes through the gate to the plugin host, which gets
/// exactly the approved code and the approval's grant first, in dev mode,
/// with only the variables it may have; never to the bank helper.
#[test]
fn a_plugin_request_runs_in_the_plugin_host_with_the_approved_plugin() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-host", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    let response = banking.run(request).unwrap();
    assert!(matches!(response, Response::Setup(kontofux_banking::SetupResponse::Accounts(ref a)) if a.is_empty()));

    let loaded = lock(&host.loaded);
    let [code] = &loaded[..] else { panic!("sent {} plugins", loaded.len()) };
    assert_eq!(code.code, PLUGIN_CODE);
    assert_eq!(code.grant.hosts, ["api.example.org"]);
    assert_eq!(code.plugin.as_str(), "test-card");
    let started = host.started.borrow();
    let [(args, environment)] = &started[..] else { panic!("started {} hosts", started.len()) };
    assert!(args.contains(&OsString::from("--demo")), "{args:?}");
    assert!(!args.contains(&OsString::from("--offline")), "it reaches its service: {args:?}");
    let allowed = ["KONTOFUX_LOG", "LANG", "LANGUAGE", "TZ", "KONTOFUX_PLUGIN_TEST_SERVER", "KONTOFUX_PLUGIN_TEST_CA"];
    for (name, _) in environment {
        let name = name.to_str().unwrap();
        assert!(allowed.contains(&name) || name.starts_with("LC_"), "{name}");
    }
    assert!(banking.launcher.started.borrow().is_empty(), "no bank helper");
}

/// The driver holds the plugin to its approval end to end: a prompt its
/// approved kind may not ask (a PIN of an aggregator that keeps a
/// credential bundle) ends the session, and the user is never asked.
#[test]
fn a_prompt_the_approval_doesn_t_allow_ends_the_session() {
    let (banking, _host) = banking_with_plugin_host("bank-plugin-prompt", PluginBehaviour::AsksForAPassword);
    let connection = install_test_plugin(&banking);
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    let failure = banking.run(request).unwrap_err();
    assert!(matches!(failure, BankFailure::Interrupted(ref detail) if detail.contains("may not ask")), "{failure:?}");
    assert!(banking.shell.open.borrow().is_empty() && banking.shell.asked().is_empty(), "nothing asked");
}

/// A plugin that is switched off isn't looked for on disk, and nothing
/// starts.
#[test]
fn a_disabled_plugin_starts_no_host() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-off", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    banking.fixture.app.mutate(Change::Hidden, |database| database.set_plugin_enabled(&plugin, false)).unwrap();
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    assert_eq!(banking.run(request).unwrap_err(), BankFailure::PluginOff);
    assert!(host.started.borrow().is_empty() && lock(&host.loaded).is_empty());
}

/// "Allow Plugins" off: nothing starts, nothing is read.
#[test]
fn plugins_not_allowed_start_no_host() {
    let (banking, host) = banking_with_plugin_host("bank-plugins-off", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    banking.fixture.app.mutate(Change::Hidden, |database| database.set_plugins_allowed(false)).unwrap();
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    assert_eq!(banking.run(request).unwrap_err(), BankFailure::PluginsOff);
    assert!(host.started.borrow().is_empty() && lock(&host.loaded).is_empty());
}

/// A bundle whose code was swapped after it was approved (the manifest, and
/// so the approval, unchanged): the code is checked when it is read, and
/// nothing starts.
#[test]
fn swapped_code_starts_no_host() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-swapped", PluginBehaviour::Answers);
    let connection = install_test_plugin_with(&banking, b"\0asm\x0d\0\x01\0 another plugin's code");
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    assert_eq!(banking.run(request).unwrap_err(), BankFailure::PluginNeedsApproval);
    assert!(host.started.borrow().is_empty() && lock(&host.loaded).is_empty());
}

/// Switched off while its host starts, before the plugin is sent: the
/// plugin is never sent.
#[test]
fn a_plugin_switched_off_while_its_host_starts_is_never_sent() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-off-start", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    let app = banking.fixture.app.clone();
    host.on_start.replace(Some(Box::new(move || {
        app.mutate(Change::Hidden, |database| database.set_plugin_enabled(&plugin, false)).unwrap();
    })));
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    assert_eq!(banking.run(request).unwrap_err(), BankFailure::PluginOff);
    assert_eq!(host.started.borrow().len(), 1);
    assert!(lock(&host.loaded).is_empty(), "the plugin was never sent");
}

/// Switched off while the host loads its plugin: its request never reaches
/// it.
#[test]
fn a_plugin_switched_off_while_it_loads_gets_no_request() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-off-load", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    let (go, hold) = mpsc::channel();
    *lock(&host.hold_load) = Some(hold);
    let result = banking.start(Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection }));
    // Loading happens on the "host's" thread: nothing wakes the UI loop.
    let deadline = Instant::now() + PATIENCE;
    while lock(&host.loaded).is_empty() {
        assert!(Instant::now() < deadline, "the plugin was never sent");
        banking.fixture.host.run_ready();
        thread::sleep(MOMENT);
    }
    banking.fixture.app.mutate(Change::Hidden, |database| database.set_plugin_enabled(&plugin, false)).unwrap();
    go.send(()).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert_eq!(result.take().unwrap().unwrap_err(), BankFailure::PluginOff);
    assert_eq!(host.requests.load(Ordering::SeqCst), 0, "the request never reached the plugin");
}

/// Starts a refresh through the test plugin whose request waits in the
/// plugin until the returned sender is used; returns once the request
/// reached it.
fn start_waiting_plugin_operation(
    banking: &Banking,
    host: &InProcessPluginHost,
) -> (ConnectionRef, Outcome, mpsc::Sender<()>) {
    let connection = install_test_plugin(banking);
    let (go, hold) = mpsc::channel();
    *lock(&host.hold_request) = Some(hold);
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection: connection.clone() });
    let result = banking.start(request);
    let deadline = Instant::now() + PATIENCE;
    while host.requests.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the request never reached the plugin");
        banking.fixture.host.run_ready();
        thread::sleep(MOMENT);
    }
    (connection, result, go)
}

/// Switched off while its operation runs (the plugin, or "Allow Plugins"):
/// the host is killed at once, so nothing more reaches the plugin, and the
/// operation fails as switched off.
#[test]
fn switching_a_plugin_off_while_it_runs_stops_it_at_once() {
    for all in [false, true] {
        let (banking, host) = banking_with_plugin_host("bank-plugin-switch-off", PluginBehaviour::Answers);
        let (connection, result, go) = start_waiting_plugin_operation(&banking, &host);
        let plugin = connection.kind.plugin().unwrap().plugin.clone();
        let app = &banking.fixture.app;

        if all {
            kontofux_app::plugins::set_allowed(app, &banking.service, false).unwrap();
        } else {
            kontofux_app::plugins::set_enabled(app, &banking.service, &plugin, false).unwrap();
        }

        assert_eq!(host.processes.borrow()[0].kills(), 1, "killed right away");
        banking.fixture.host.run_until(|| result.borrow().is_some());
        let expected = if all { BankFailure::PluginsOff } else { BankFailure::PluginOff };
        assert_eq!(result.take().unwrap().unwrap_err(), expected);
        assert!(!banking.service.is_busy());
        let _ = go.send(());
    }
}

/// Switching off another plugin leaves a running operation alone.
#[test]
fn switching_another_plugin_off_leaves_the_operation_running() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-other-off", PluginBehaviour::Answers);
    let (_, result, go) = start_waiting_plugin_operation(&banking, &host);
    let other = kontofux_core::plugin::PluginId::new("other-card").unwrap();

    let switched = kontofux_app::plugins::set_enabled(&banking.fixture.app, &banking.service, &other, false);

    assert_eq!(switched, Err(kontofux_app::plugins::SwitchError::NotApproved));
    assert_eq!(host.processes.borrow()[0].kills(), 0);
    go.send(()).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert!(result.take().unwrap().is_ok());
}

/// A developer's key (like a plugin) isn't taken back while a bank
/// operation runs; afterwards it is.
#[test]
fn a_trusted_key_is_not_removed_while_an_operation_runs() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-key", PluginBehaviour::Answers);
    let (_, result, go) = start_waiting_plugin_operation(&banking, &host);
    let app = &banking.fixture.app;
    let signer = kontofux_core::plugin::SignerId::from_bytes([7; 32]);
    kontofux_app::plugins::trust(app, signer, "Erika").unwrap();

    let refused = kontofux_app::plugins::distrust(app, &banking.service, &signer);

    assert_eq!(refused, Err(kontofux_app::plugins::KeyError::Running));
    assert!(app.with_database(|database| database.plugins().trusts(&signer)).unwrap());
    go.send(()).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert_eq!(kontofux_app::plugins::distrust(app, &banking.service, &signer), Ok(true));
    assert!(!app.with_database(|database| database.plugins().trusts(&signer)).unwrap());
}

/// A plugin's page is offered at the address its approval declares (the
/// plugin names only which page); one it doesn't declare ends the session
/// without asking.
#[test]
fn a_plugin_s_page_is_opened_at_the_approval_s_address() {
    use kontofux_banking::plugin::PluginLink;
    let (banking, _host) = banking_with_plugin_host("bank-plugin-link", PluginBehaviour::OpensLink(PluginLink::Renew));
    let connection = install_test_plugin(&banking);
    banking.shell.answers([Scripted::Opens]);
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    assert!(banking.run(request).is_ok());
    let asked = banking.shell.asked.borrow();
    let [question] = &asked[..] else { panic!("asked {}", asked.len()) };
    assert_eq!(question.link.as_deref(), Some("https://app.example.org/renew"));

    let (banking, _host) = banking_with_plugin_host("bank-plugin-help", PluginBehaviour::OpensLink(PluginLink::Help));
    let connection = install_test_plugin(&banking);
    let request = Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection });
    let failure = banking.run(request).unwrap_err();
    assert!(matches!(failure, BankFailure::Interrupted(ref detail) if detail.contains("may not ask")), "{failure:?}");
    assert!(banking.shell.asked().is_empty(), "nothing asked");
}

/// Links a new account to the test plugin's connection as `card-1`.
fn link_card(banking: &Banking) {
    banking
        .fixture
        .app
        .mutate(Change::Hidden, |database| {
            let id = plugin_connection(database).id;
            let account = database.add_account(
                "Cards",
                "Card".into(),
                kontofux_core::AccountType::CreditCard,
                kontofux_core::Money::zero(kontofux_core::Currency::EUR),
            );
            let remote = kontofux_core::BankAccount {
                backend_ref: Some("card-1".into()),
                currency: Some(kontofux_core::Currency::EUR),
                ..kontofux_core::BankAccount::default()
            };
            database.link_bank_accounts(id, &[(remote, kontofux_core::LinkDecision::Link(account))]).unwrap();
        })
        .unwrap();
}

fn plugin_connection(database: &kontofux_core::Database) -> &kontofux_core::BankConnection {
    database.bank_connections.iter().find(|c| c.backend_ref.as_deref() == Some(PLUGIN_LOGIN)).unwrap()
}

fn plugin_connection_mut(database: &mut kontofux_core::Database) -> &mut kontofux_core::BankConnection {
    database.bank_connections.iter_mut().find(|c| c.backend_ref.as_deref() == Some(PLUGIN_LOGIN)).unwrap()
}

/// What an account service's plugin says about the consent's end is kept
/// on its connection when it fetched the accounts; a later fetch that says
/// nothing clears it (renewed meanwhile), a failed one leaves it, and
/// refreshing the accounts (all of them, linked or not) counts for nothing.
#[test]
fn the_consent_s_end_a_plugin_says_is_kept_on_its_connection() {
    let until = kontofux_core::Date::new(2026, 12, 30).unwrap();
    let kept = |banking: &Banking| {
        banking
            .fixture
            .app
            .with_database(|database| {
                plugin_connection(database).extras.get(kontofux_core::extras::keys::CONSENT_VALID_UNTIL)
            })
            .unwrap()
    };
    let refresh = |connection: &ConnectionRef| {
        Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection: connection.clone() })
    };
    let fetch = |connection: &ConnectionRef| {
        let account = kontofux_banking::AccountRef {
            backend_ref: Some("card-1".into()),
            iban: None,
            account_number: None,
            sub_account_id: None,
            bank_code: None,
        };
        let asked = kontofux_banking::types::AccountFetch {
            account,
            balances: true,
            transactions: None,
            holdings: false,
            pending_list: true,
            depot_movements: None,
        };
        Request::FetchAccountData {
            connection: connection.clone(),
            fetch: FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![asked],
                statements: vec![],
                movements_without_tan: false,
            },
        }
    };
    let says = |until, then_fails| PluginBehaviour::SaysConsentEnds { until, then_fails };

    let (refreshed, _host) = banking_with_plugin_host("bank-plugin-consent-refresh", says(Some(until), false));
    let connection = install_test_plugin(&refreshed);
    assert!(refreshed.run(refresh(&connection)).is_ok());
    assert_eq!(kept(&refreshed), None, "refreshing the accounts doesn't count");

    let (banking, _host) = banking_with_plugin_host("bank-plugin-consent", says(Some(until), false));
    let connection = install_test_plugin(&banking);
    link_card(&banking);
    let fetched = banking.run(fetch(&connection));
    assert!(fetched.is_ok(), "{fetched:?}");
    assert_eq!(kept(&banking), Some(until));

    let (failing, _host) = banking_with_plugin_host("bank-plugin-consent-fails", says(None, true));
    let connection = install_test_plugin(&failing);
    link_card(&failing);
    failing
        .fixture
        .app
        .mutate(Change::Hidden, |database| {
            let connection = plugin_connection_mut(database);
            let mut extras = connection.extras.edit();
            extras.put(kontofux_core::extras::keys::CONSENT_VALID_UNTIL, until);
            connection.extras = extras.build();
        })
        .unwrap();
    assert!(failing.run(fetch(&connection)).is_err());
    assert_eq!(kept(&failing), Some(until), "a failed read leaves it");

    let (silent, _host) = banking_with_plugin_host("bank-plugin-consent-renewed", says(None, false));
    let connection = install_test_plugin(&silent);
    link_card(&silent);
    silent
        .fixture
        .app
        .mutate(Change::Hidden, |database| {
            let connection = plugin_connection_mut(database);
            let mut extras = connection.extras.edit();
            extras.put(kontofux_core::extras::keys::CONSENT_VALID_UNTIL, until);
            connection.extras = extras.build();
        })
        .unwrap();
    assert!(silent.run(fetch(&connection)).is_ok());
    assert_eq!(kept(&silent), None, "renewed meanwhile");
}

/// A newer version asking for nothing more is approved by itself when the
/// bundles are read again (after unlocking or an install); with nothing to
/// update, the database isn't changed at all.
#[test]
fn an_update_that_asks_for_nothing_more_is_approved_by_itself() {
    let (banking, _host) = banking_with_plugin_host("bank-plugin-refresh", PluginBehaviour::Answers);
    let connection = install_test_plugin(&banking);
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    let app = banking.fixture.app.clone();
    let approved = |app: &kontofux_app::application::App| {
        app.with_database(|database| database.plugins().approval(&plugin).unwrap().highest_version.to_string()).unwrap()
    };
    // Held, so any change of the database copies it (Arc::make_mut).
    let before = app.database().unwrap();

    let refreshed = banking.fixture.host.wait({
        let app = app.clone();
        async move { kontofux_app::plugins::refresh(&app).await }
    });
    assert_eq!(refreshed.map(|(_, updated)| updated.len()), Some(0));
    assert!(std::sync::Arc::ptr_eq(&before, &app.database().unwrap()), "nothing to update: nothing changed");

    let directory = app.dirs().user_plugins_dir();
    std::fs::write(directory.join("test-card-1.1.0.kfxplugin"), test_card_bundle("1.1.0", PLUGIN_CODE)).unwrap();
    // What an interrupted install left goes when the plugins are read again.
    let stale = directory.join(".test-card-1.1.0-abcdef.kfxplugin.tmp-1-00ff");
    std::fs::write(&stale, b"half a copy").unwrap();
    // Nothing is updated while plugins aren't allowed.
    app.mutate(Change::Hidden, |database| database.set_plugins_allowed(false)).unwrap();
    let refreshed = banking.fixture.host.wait({
        let app = app.clone();
        async move { kontofux_app::plugins::refresh(&app).await }
    });
    assert_eq!(refreshed.map(|(_, updated)| updated.len()), Some(0));
    assert_eq!(approved(&app), "1.0.0");
    assert!(!stale.exists(), "the stale copy is removed");
    app.mutate(Change::Hidden, |database| database.set_plugins_allowed(true)).unwrap();
    let refreshed = banking.fixture.host.wait({
        let app = app.clone();
        async move { kontofux_app::plugins::refresh(&app).await }
    });
    let updated = refreshed.unwrap().1;
    assert_eq!(updated.iter().map(|id| id.as_str()).collect::<Vec<_>>(), ["test-card"]);
    assert_eq!(approved(&app), "1.1.0");
}

/// A plugin's new login has no connection yet: its password is still asked
/// in the plugin's words, naming the plugin and the connection to be, never
/// as an online banking PIN.
#[test]
fn a_plugin_s_setup_asks_for_its_password_in_its_own_words() {
    let (banking, _host) =
        banking_with_plugin_host("bank-plugin-setup-words", PluginBehaviour::AsksForAPasswordAtSetup);
    let connection = install_test_plugin_keeping(&banking, PLUGIN_CODE, "password");
    let login = connection.kind.plugin().unwrap().clone();
    for name in [Some("New Card"), None] {
        let Request::Setup(setup) =
            kontofux_app::plugins::create_login_request("New Card".into(), login.clone()).unwrap()
        else {
            panic!("a setup request");
        };
        let service = Rc::clone(&banking.service);
        let name = name.map(str::to_owned);
        let _ = banking
            .fixture
            .host
            .wait(async move { service.setup_with_pin(setup, kontofux_core::PinStorage::Off, name).await });
    }
    let asked = banking.shell.asked.borrow();
    let [named, unnamed] = &asked[..] else { panic!("asked {}", asked.len()) };
    let texts = kontofux_app::bank_prompts::secret_texts(named.pin.as_ref());
    assert_eq!(texts.heading, "Enter Password");
    assert_eq!(texts.body, "The password the plugin “test-card” uses for “New Card”.");
    let texts = kontofux_app::bank_prompts::secret_texts(unnamed.pin.as_ref());
    assert_eq!(texts.body, "The password the plugin “test-card” uses for this connection.");
}

/// The test plugin's bundle, as the catalog reads it.
fn test_card_plugin(banking: &Banking) -> kontofux_app::plugins::VerifiedPlugin {
    use kontofux_app::plugins::{read_bundle, Listed, ReadContext, TrustRoots};
    let path = banking.fixture.app.dirs().user_plugins_dir().join("test-card.kfxplugin");
    let listed = banking
        .fixture
        .app
        .with_database(|database| {
            read_bundle(
                &path,
                &ReadContext { roots: &TrustRoots::built_in(), registry: database.plugins(), dev_mode: true },
            )
        })
        .unwrap();
    let Listed::Plugin(plugin) = listed else { panic!("{listed:?}") };
    *plugin
}

/// An approval (which may change the secret the plugin's connections
/// keep) waits for the plugin's running operation to end.
#[test]
fn a_plugin_is_approved_only_while_no_operation_of_it_runs() {
    let (banking, host) = banking_with_plugin_host("bank-plugin-approve-running", PluginBehaviour::Answers);
    let (_, result, go) = start_waiting_plugin_operation(&banking, &host);
    let plugin = test_card_plugin(&banking);
    let app = &banking.fixture.app;

    let refused = kontofux_app::plugins::approve_plugin(app, &banking.service, &plugin);

    assert_eq!(refused, Err(kontofux_app::plugins::ApprovalFailed::Running));
    go.send(()).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert_eq!(kontofux_app::plugins::approve_plugin(app, &banking.service, &plugin), Ok(()));
}

/// Runs a refresh through the password test plugin (its connection
/// remembers nothing yet) whose password the user types, checking
/// "Remember", once `meanwhile` ran while the question was open; the
/// connection's PIN storage afterwards.
fn remembered_after(
    label: &str,
    meanwhile: impl FnOnce(&Banking, &kontofux_core::plugin::PluginId),
) -> kontofux_core::PinStorage {
    let (banking, _host) = banking_with_plugin_host(label, PluginBehaviour::AsksForAPasswordAndAccepts);
    let connection = install_test_plugin_keeping(&banking, PLUGIN_CODE, "password");
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    let app = banking.fixture.app.clone();
    let id =
        app.with_database(|database| database.bank_connections.iter().find(|c| c.name == "Card").unwrap().id).unwrap();
    banking.shell.answers([Scripted::LeavesOpen]);
    let result = banking.start(Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection }));
    banking.fixture.host.run_until(|| !banking.shell.open.borrow().is_empty());
    meanwhile(&banking, &plugin);
    let (_, reply) = banking.shell.open.borrow_mut().drain().next().unwrap();
    reply.send(Reply { answer: Answer::Secret(Secret::new("hunter2".into())), remember: true }).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    app.with_database(|database| database.bank_connection(id).unwrap().pin.clone()).unwrap()
}

/// The approval's kind of secret changed while the operation asked for
/// the password (an update approved by itself): what the user typed is
/// neither remembered nor stored, though they wanted it remembered.
/// Unchanged, it is stored (the control).
#[test]
fn a_password_typed_after_the_approval_s_secret_changed_is_not_stored() {
    let unchanged = remembered_after("bank-plugin-secret-kept", |_, _| {});
    assert!(matches!(unchanged, kontofux_core::PinStorage::Stored(_)), "{unchanged:?}");

    let changed = remembered_after("bank-plugin-stale-secret", |banking, plugin| {
        banking
            .fixture
            .app
            .mutate(Change::Hidden, |database| {
                let mut approval = database.plugins().approval(plugin).unwrap().clone();
                approval.permissions.credentials = kontofux_core::plugin::PluginCredentials::None;
                database.record_plugin_approval(approval).unwrap();
            })
            .unwrap();
    });
    assert_eq!(changed, kontofux_core::PinStorage::Off, "nothing stored");
}

/// Runs a refresh through the password test plugin whose connection has a
/// remembered password; `meanwhile` runs after the operation started,
/// before the plugin asks. Whether the user was asked (instead of the
/// remembered password being given).
fn asked_after(label: &str, meanwhile: impl FnOnce(&Banking, &kontofux_core::plugin::PluginId)) -> bool {
    let (banking, host) = banking_with_plugin_host(label, PluginBehaviour::AsksForAPasswordAndAccepts);
    let connection = install_test_plugin_keeping(&banking, PLUGIN_CODE, "password");
    let plugin = connection.kind.plugin().unwrap().plugin.clone();
    let app = banking.fixture.app.clone();
    app.mutate(Change::Hidden, |database| {
        let id = database.bank_connections.iter().find(|c| c.name == "Card").unwrap().id;
        let secret = kontofux_core::LoginSecret::new("remembered".into()).unwrap();
        database.bank_connection_mut(id).unwrap().pin = kontofux_core::PinStorage::Stored(secret);
    })
    .unwrap();
    let (go, hold) = mpsc::channel();
    *lock(&host.hold_request) = Some(hold);
    let result = banking.start(Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection }));
    let deadline = Instant::now() + PATIENCE;
    while host.requests.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the request never reached the plugin");
        banking.fixture.host.run_ready();
        thread::sleep(MOMENT);
    }
    meanwhile(&banking, &plugin);
    go.send(()).unwrap();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    !banking.shell.asked().is_empty()
}

/// A password remembered under an approval that no longer keeps one (its
/// secret changed while the operation ran) is never given to the plugin;
/// unchanged, it is (the control).
#[test]
fn a_remembered_password_isn_t_given_once_the_approval_s_secret_changed() {
    assert!(!asked_after("bank-plugin-secret-given", |_, _| {}), "answered from the remembered password");
    let asked = asked_after("bank-plugin-secret-withheld", |banking, plugin| {
        banking
            .fixture
            .app
            .mutate(Change::Hidden, |database| {
                let mut approval = database.plugins().approval(plugin).unwrap().clone();
                approval.permissions.credentials = kontofux_core::plugin::PluginCredentials::None;
                database.record_plugin_approval(approval).unwrap();
            })
            .unwrap();
    });
    assert!(asked, "the user was asked instead");
}

/// "Forget Credentials" deletes an account service's stored credentials
/// and nothing else.
#[test]
fn an_account_service_s_credentials_are_forgotten_on_their_own() {
    let (banking, _host) = banking_with_plugin_host("bank-plugin-forget-credentials", PluginBehaviour::Answers);
    install_test_plugin(&banking);
    let app = &banking.fixture.app;
    let id = app
        .mutate(Change::Hidden, |database| {
            let id = database.bank_connections.iter().find(|c| c.name == "Card").unwrap().id;
            let bundle = kontofux_core::LoginSecret::new("api-key".into()).unwrap();
            database.bank_connection_mut(id).unwrap().pin = kontofux_core::PinStorage::Stored(bundle);
            id
        })
        .unwrap();
    let before = app.with_database(|database| (database.bank_connections.len(), database.plugins().clone())).unwrap();

    assert!(kontofux_app::bank_connections::forget_credentials(app, id));

    let pin = app.with_database(|database| database.bank_connection(id).unwrap().pin.clone()).unwrap();
    assert_eq!(pin, kontofux_core::PinStorage::Off);
    let after = app.with_database(|database| (database.bank_connections.len(), database.plugins().clone())).unwrap();
    assert_eq!(after, before, "the connection and the approval stay");
    assert!(!kontofux_app::bank_connections::forget_credentials(app, id), "nothing left to forget");
}

// ---------------------------------------------------------------------------
// A website plugin's sign-in window
// ---------------------------------------------------------------------------

const SITE_PASSWORD: &str = "site-password-4711";

/// The bytes of an unsigned bundle of the website plugin `demo-test-site`
/// (a demo plugin: dev mode, as under test, shows its demo page).
fn test_site_bundle() -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(PLUGIN_CODE).iter().map(|byte| format!("{byte:02x}")).collect();
    let manifest = format!(
        "id = \"demo-test-site\"\nname = \"Test Site\"\nversion = \"1.0.0\"\nkind = \"website\"\napi = \"1.0\"\n\
         code = \"{digest}\"\ncredentials = \"password\"\naccount_types = [\"credit-card\"]\n\
         hosts = [\"api.example.org\"]\nlogin_hosts = [\"login.example.org\"]\n\n\
         [[logins]]\nid = \"main\"\nstart = \"https://login.example.org/signin\"\n\
         success = \"https://api.example.org/overview\"\n\
         fill = {{ page = \"https://login.example.org/signin\", username = \"#user\", password = \"#pass\" }}\n\n\
         [[settings]]\nkey = \"user\"\nlabel = \"User\"\nkind = \"username\"\nrequired = true\n\n\
         [about]\nlicense = \"MIT\"\nsource = \"https://github.com/example/test\"\n"
    );
    let mut bundle = b"KFXPLUG1\x01".to_vec();
    for part in [&b""[..], manifest.as_bytes(), b"", PLUGIN_CODE] {
        bundle.extend_from_slice(&(part.len() as u32).to_le_bytes());
        bundle.extend_from_slice(part);
    }
    bundle
}

/// The website plugin installed and approved, "Allow Plugins" on, and a
/// connection "Site" of the user `erika` whose password storage is
/// `storage`: that connection and its id.
fn install_test_site(banking: &Banking, storage: kontofux_core::PinStorage) -> (ConnectionRef, u64) {
    use kontofux_app::plugins::{approve, read_bundle, Listed, ReadContext, TrustRoots};
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSetting, PluginSettings};

    let directory = banking.fixture.app.dirs().user_plugins_dir();
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("demo-test-site.kfxplugin");
    std::fs::write(&path, test_site_bundle()).unwrap();
    let settings = PluginSettings::new([PluginSetting { key: "user".into(), value: "erika".into() }]).unwrap();
    let login = PluginLogin {
        plugin: PluginId::new("demo-test-site").unwrap(),
        signer: kontofux_app::plugins::signature::UNSIGNED_SIGNER,
        settings,
    };
    let mut id = 0;
    banking
        .fixture
        .app
        .mutate(Change::Hidden, |database| {
            let listed = read_bundle(
                &path,
                &ReadContext { roots: &TrustRoots::built_in(), registry: database.plugins(), dev_mode: true },
            );
            let Listed::Plugin(plugin) = listed else { panic!("{listed:?}") };
            approve(database, &plugin, true).unwrap();
            database.set_plugins_allowed(true);
            let kind = kontofux_core::ConnectionKind::Plugin(login.clone());
            id =
                database.add_bank_connection("Site".into(), kind, login.plugin.backend_id(), Some(PLUGIN_LOGIN.into()));
            database.bank_connection_mut(id).unwrap().pin = storage;
        })
        .unwrap();
    (ConnectionRef { kind: kontofux_core::ConnectionKind::Plugin(login), backend_ref: Some(PLUGIN_LOGIN.into()) }, id)
}

fn site_cookie(name: &str, domain: &str) -> Cookie {
    Cookie {
        name: name.into(),
        value: format!("{name}-value-0123456789"),
        domain: domain.into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

/// The window's answer once signed in, with the cookies of both hosts.
fn signed_in_reply(fields_missing: bool) -> WindowScript {
    signed_in_with(fields_missing, true)
}

/// [`signed_in_reply`], saying whether the filled-in password worked.
fn signed_in_with(fields_missing: bool, password_worked: bool) -> WindowScript {
    let both = ["api.example.org".to_owned(), "login.example.org".to_owned()];
    let cookies = vec![site_cookie("session", "api.example.org"), site_cookie("login", "login.example.org")];
    WindowScript::Replies(WindowReply::SignedIn {
        cookies: Cookies::for_hosts(cookies, &both).unwrap(),
        fields_missing,
        password_worked,
    })
}

fn refresh(connection: ConnectionRef) -> Request {
    Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection })
}

fn stored_password(secret: &str) -> kontofux_core::PinStorage {
    kontofux_core::PinStorage::Stored(LoginSecret::new(secret.into()).unwrap())
}

/// The window opens the approved manifest's login (in dev mode the demo
/// page) with the connection's user name and its remembered password, and
/// the plugin gets only its declared host's cookies, never the password:
/// no byte of it reaches the plugin host.
#[test]
fn a_website_plugin_signs_in_through_the_window_with_its_approved_login() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, stored_password(SITE_PASSWORD));
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));

    banking.run(refresh(connection)).unwrap();

    let requests = lock(&banking.shell.window_requests);
    let [request] = &requests[..] else { panic!("{} windows", requests.len()) };
    assert_eq!(request.start, "https://login.example.org/signin");
    assert_eq!(request.success, "https://api.example.org/overview");
    assert_eq!((request.fill.username.as_str(), request.fill.password.as_str()), ("#user", "#pass"));
    assert_eq!(request.hosts, ["api.example.org"]);
    assert_eq!(request.login_hosts, ["login.example.org"]);
    assert_eq!(request.username.as_deref(), Some("erika"));
    assert_eq!(request.password.as_ref().map(Secret::expose), Some(SITE_PASSWORD));
    assert_eq!(request.network, WindowNetwork::Demo);
    assert!(
        request.texts.title.contains("Site") && request.texts.title.contains("Test Site"),
        "{}",
        request.texts.title
    );
    assert_eq!(*banking.shell.window_trusts.borrow(), [SignInTrust::System]);
    assert_eq!(*banking.shell.window_accessibility.borrow(), [None], "the screen reader is off");
    assert!(banking.shell.asked().is_empty(), "nothing asked: the password is remembered");
    assert_eq!(*lock(&host.signed_in), ["session@api.example.org"]);
    let received = lock(&host.received);
    assert!(!received.windows(SITE_PASSWORD.len()).any(|bytes| bytes == SITE_PASSWORD.as_bytes()));
    assert!(banking.shell.told.borrow().is_empty());
}

/// With "Remember Password" on and nothing stored, the password is asked
/// in Kontofux's dialog first and stored once the sign-in worked; a
/// cancelled sign-in stores nothing.
#[test]
fn a_remembered_website_password_is_stored_once_signed_in() {
    let (banking, _host) =
        banking_with_plugin_host("bank-sign-in-store", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, id) = install_test_site(&banking, kontofux_core::PinStorage::Pending);
    let storage = |banking: &Banking| banking.read(|database| database.bank_connection(id).unwrap().pin.clone());

    banking.shell.answers([Scripted::Types("typed-password-1", true)]);
    let cancelled = WindowReply::Ended { end: WindowEnd::Cancelled, fields_missing: false };
    banking.shell.windows.borrow_mut().push_back(WindowScript::Replies(cancelled));
    assert!(banking.run(refresh(connection.clone())).is_err());
    assert_eq!(banking.shell.asked(), [("pin", true)]);
    assert_eq!(storage(&banking), kontofux_core::PinStorage::Pending, "not stored without a sign-in");

    banking.shell.answers([Scripted::Types("typed-password-2", true)]);
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
    banking.run(refresh(connection)).unwrap();
    let requests = lock(&banking.shell.window_requests);
    assert_eq!(requests.last().unwrap().password.as_ref().map(Secret::expose), Some("typed-password-2"));
    assert_eq!(storage(&banking), stored_password("typed-password-2"));
}

/// The password is stored once the sign-in worked, even if the operation
/// fails afterwards (reading the accounts, say).
#[test]
fn a_remembered_website_password_is_stored_even_if_reading_fails_later() {
    let behaviour = PluginBehaviour::SignsIn { verdict: None, then_fails: true };
    let (banking, _host) = banking_with_plugin_host("bank-sign-in-then-fails", behaviour);
    let (connection, id) = install_test_site(&banking, kontofux_core::PinStorage::Pending);
    banking.shell.answers([Scripted::Types("typed-password-3", true)]);
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
    assert!(banking.run(refresh(connection)).is_err());
    let storage = banking.read(|database| database.bank_connection(id).unwrap().pin.clone());
    assert_eq!(storage, stored_password("typed-password-3"));
}

/// A typed password the site didn't take (the user fixed it on the page,
/// the form page loaded again) is not stored, though the sign-in and the
/// operation worked; nor one of a sign-in that ended unsigned.
#[test]
fn a_typed_website_password_that_didn_t_work_is_not_stored() {
    let (banking, _host) =
        banking_with_plugin_host("bank-sign-in-typo", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, id) = install_test_site(&banking, kontofux_core::PinStorage::Pending);
    let storage = |banking: &Banking| banking.read(|database| database.bank_connection(id).unwrap().pin.clone());
    banking.shell.answers([Scripted::Types("typo-password", true)]);
    banking.shell.windows.borrow_mut().push_back(signed_in_with(false, false));
    banking.run(refresh(connection.clone())).unwrap();
    assert_eq!(storage(&banking), kontofux_core::PinStorage::Pending);

    banking.shell.answers([Scripted::Types("typed-password", true)]);
    let timed_out = WindowReply::Ended { end: WindowEnd::TimedOut, fields_missing: false };
    banking.shell.windows.borrow_mut().push_back(WindowScript::Replies(timed_out));
    assert!(banking.run(refresh(connection)).is_err());
    assert_eq!(storage(&banking), kontofux_core::PinStorage::Pending);
}

/// Remembering off: nothing is asked and the window fills in no password.
#[test]
fn without_remembering_the_window_fills_in_no_password() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in-off", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
    banking.run(refresh(connection)).unwrap();
    assert!(banking.shell.asked().is_empty());
    assert_eq!(lock(&banking.shell.window_requests)[0].password.as_ref().map(Secret::expose), None);
    assert_eq!(lock(&host.signed_in).len(), 1);
}

/// The plugin's verdict "rejected" after the sign-in deletes the remembered
/// password; the user is told.
#[test]
fn a_rejected_website_password_is_deleted() {
    let behaviour = PluginBehaviour::SignsIn { verdict: Some(false), then_fails: false };
    let (banking, _host) = banking_with_plugin_host("bank-sign-in-rejected", behaviour);
    let (connection, id) = install_test_site(&banking, stored_password(SITE_PASSWORD));
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
    banking.run(refresh(connection)).unwrap();
    let storage = banking.read(|database| database.bank_connection(id).unwrap().pin.clone());
    assert_eq!(storage, kontofux_core::PinStorage::Pending);
    assert!(banking.shell.told.borrow().contains(&BankNotice::StoredPinRejected));
}

/// A form page without a declared field: the sign-in goes on, and the
/// user is told afterwards that the plugin's website changed.
#[test]
fn a_changed_sign_in_page_is_told_after_the_operation() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in-changed", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(true));
    banking.run(refresh(connection)).unwrap();
    assert_eq!(lock(&host.signed_in).len(), 1, "signed in by hand");
    assert_eq!(*banking.shell.told.borrow(), [BankNotice::SignInPageChanged { plugin: "Test Site".into() }]);
}

/// While the screen reader is on, the window is to reach screen readers
/// through the proxy toward the bus the shell found; an address it can't
/// be given leaves it without. Each window's companion goes with it.
#[test]
fn the_sign_in_window_gets_the_accessibility_bus_while_the_screen_reader_is_on() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in-a11y", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    for address in ["unix:path=/run/user/1000/at-spi/bus_0,guid=00", "unix:abstract=/tmp/dbus-1"] {
        banking.shell.screen_reading.replace(ScreenReading::Desktop {
            screen_reader_on: true,
            bus_address: Some(address.into()),
            session_buses: vec!["/run/user/1000/bus".into()],
        });
        banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
        banking.run(refresh(connection.clone())).unwrap();
    }
    banking.shell.screen_reading.replace(ScreenReading::Flatpak);
    banking.shell.windows.borrow_mut().push_back(signed_in_reply(false));
    banking.run(refresh(connection)).unwrap();
    assert_eq!(lock(&host.signed_in).len(), 3, "signed in each time");
    assert_eq!(
        *banking.shell.window_accessibility.borrow(),
        [
            Some(AccessibilityChannel::ThroughProxy("/run/user/1000/at-spi/bus_0".into())),
            None,
            Some(AccessibilityChannel::Filtered("/run/flatpak/at-spi-bus".into())),
        ]
    );
    assert_eq!(banking.shell.companions_dropped.get(), 3, "gone with their windows");
}

/// An operation cancelled while the screen reading is still being found
/// out opens no window.
#[test]
fn a_sign_in_cancelled_while_its_screen_reading_is_asked_opens_no_window() {
    let (banking, host) = banking_with_plugin_host(
        "bank-sign-in-a11y-cancel",
        PluginBehaviour::SignsIn { verdict: None, then_fails: false },
    );
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    banking.shell.screen_reading_held.set(true);
    banking.shell.windows.borrow_mut().push_back(WindowScript::StaysOpen);
    let result = banking.start(refresh(connection));
    let deadline = Instant::now() + PATIENCE;
    while banking.shell.held_screen_reading.borrow().is_none() {
        assert!(Instant::now() < deadline, "the screen reading wasn't asked");
        banking.fixture.host.run_ready();
        thread::sleep(Duration::from_millis(1));
    }
    banking.service.cancel();
    banking.fixture.host.run_ready();
    let reading = ScreenReading::Desktop {
        screen_reader_on: true,
        bus_address: Some("unix:path=/run/user/1000/at-spi/bus_0".into()),
        session_buses: Vec::new(),
    };
    let _ = banking.shell.held_screen_reading.take().unwrap().send(reading);
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert!(result.take().unwrap().is_err());
    assert!(banking.shell.window_processes.borrow().is_empty(), "no window started");
    assert_eq!(
        banking.shell.companions_dropped.get(),
        banking.shell.window_trusts.borrow().len(),
        "nothing left running"
    );
    assert!(lock(&host.signed_in).iter().all(|seen| !seen.contains('@')), "no cookies");
}

/// How the window ended reaches the plugin; without a window it says so.
#[test]
fn a_sign_in_that_ended_tells_the_plugin_why() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in-ended", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    for (end, fields_missing) in
        [(WindowEnd::TimedOut, false), (WindowEnd::Refused, false), (WindowEnd::TimedOut, true)]
    {
        let reply = WindowReply::Ended { end, fields_missing };
        banking.shell.windows.borrow_mut().push_back(WindowScript::Replies(reply));
        assert!(banking.run(refresh(connection.clone())).is_err());
    }
    // No window at all (none scripted: the shell has none).
    assert!(banking.run(refresh(connection)).is_err());
    assert_eq!(*lock(&host.signed_in), ["TimedOut", "Refused", "PageChanged", "Unavailable"]);
}

/// The window is closed when the operation is cancelled.
#[test]
fn the_sign_in_window_closes_with_the_operation() {
    let (banking, host) =
        banking_with_plugin_host("bank-sign-in-close", PluginBehaviour::SignsIn { verdict: None, then_fails: false });
    let (connection, _) = install_test_site(&banking, kontofux_core::PinStorage::Off);
    banking.shell.windows.borrow_mut().push_back(WindowScript::StaysOpen);
    let result = banking.start(refresh(connection));
    let deadline = Instant::now() + PATIENCE;
    while banking.shell.window_processes.borrow().is_empty() {
        assert!(Instant::now() < deadline, "no window opened");
        banking.fixture.host.run_ready();
        thread::sleep(Duration::from_millis(1));
    }
    banking.service.cancel();
    banking.fixture.host.run_until(|| result.borrow().is_some());
    assert!(result.take().unwrap().is_err());
    let window = banking.shell.window_processes.borrow()[0].clone();
    assert_eq!(window.kills(), 1, "the window was closed");
    assert!(lock(&host.signed_in).iter().all(|seen| !seen.contains('@')), "no cookies");
}
