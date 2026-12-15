/* bank_service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The app's side of online banking: runs bank operations in the bank
// helper process (`kontofux-bank-helper`, see config::BANK_HELPER).
//
// For each operation the helper is started with `gio::Subprocess`, and the
// protocol of `kontofux-banking` is driven from the GTK main loop with
// asynchronous I/O on its pipes, so the UI never blocks: a handshake, then
// one request; meanwhile prompts become dialogs (`bank_prompts`) and
// progress is shown in a dialog (`bank_progress`); finally the response,
// whose updated backend state is stored in the database right away. The
// protocol rules themselves are checked by `kontofux_banking::client`. The
// helper's log arrives on its standard error and goes to the app's logger.
//
// A PIN the user lets Kontofux remember for a connection is handled by a
// `PinKeeper` (`kontofux_banking_app::remembered_pin`): it answers that
// connection's PIN prompt without a dialog, offers "Remember PIN" in its
// PIN dialogs, and its changes (store after the bank accepted, delete after
// a rejection) go to the connection in the database right away.
//
// The helper gets only an allow-listed environment and `/` as working
// directory, and reports in its `Ready` message what its sandbox enforces:
// a helper without any sandbox gets no request (the operation fails with
// an explanation), reduced protection is told once per run in a toast, and
// the details are in the About dialog's troubleshooting information.
//
// A series of operations can share one progress dialog, or show progress
// in the caller's own view (`ProgressScope`); cancelling it stops the
// series. The progress dialog is presented only by its `ProgressDisplay`,
// which keeps it from covering what the user has to deal with: the
// operation's questions, the notices between the operations of a series,
// the window's question whether to cancel (see `bank_progress`).
//
// One operation runs at a time, and the application is held while it does.
// A request arriving while a quick local query (capabilities, a file import,
// a bank directory lookup) runs waits for it instead of failing as busy.
// Such queries show no progress unless they take unusually long, and are
// stopped if they take far too long (a hung helper must not block online
// banking until the app restarts). Cancelling sends `Cancel`; a helper that
// hasn't finished after a grace period is killed. The helper keeps nothing
// on disk: the backend's state of the request's login travels with the
// request, comes back with the response, and is stored durably in the
// database when the backend asks for a checkpoint (before an order leaves).
//
// In dev mode the helper reaches only the local demo bank: it gets the demo
// bank's certificate authority (`KONTOFUX_DEMOBANK_CA`), and requests to any
// other server are refused (docs/architecture.md, "Dev mode: the demo bank").
// The demo database's connection "Demo Bank (offline)" runs in the helper's
// offline demo backend (`--demo-offline`), only in dev mode
// (docs/architecture.md, "Dev mode: the offline demo bank"): see
// `helper_mode`.
// Closing a window during an operation asks first (see `KontofuxWindow`),
// except for quick queries; the end of the desktop session waits for an
// order only (see `kontofux_app::lifecycle`).
//
// The helper is trusted no further than necessary: `ClientSession` holds its
// messages to the protocol (one prompt at a time, only where the request may
// ask, PINs only for the request's own login), the PIN dialog names the
// connection from the app's own data, and its log lines can neither claim
// the app's own log targets nor flood the log.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking::client::{ClientError, ClientEvent, ClientSession};
use kontofux_banking::framing::{self, FrameError};
use kontofux_banking::log_forward::{parse_record, sanitize_line, Admission, LineBudget, MAX_MESSAGE_LEN};
use kontofux_banking::protocol::{ClientMessage, PromptId, ServiceMessage, PROTOCOL_VERSION};
use kontofux_banking::sandbox::{Protection, SandboxReport};
use kontofux_banking::{
    Answer, BankDirectoryEntry, BankError, BankErrorKind, Capabilities, ClientInfo, ComponentVersion, ConnectionRef,
    Event, LoginReport, OrderField, Prompt, Request, RequestProblem, Response, SetupRequest, SetupResponse, StateLogin,
    Statement,
};
use kontofux_banking_app::finished::{self, FinishedRequest, StateStored};
use kontofux_banking_app::login_states;
use kontofux_banking_app::remembered_pin::{login_outcome, PinKeeper, PinPrompt};
use kontofux_core::{
    offline_demo, BackendId, BackendState, BankConnection, ConnectionKind, Database, PinStorage, Timestamp,
};
use zeroize::Zeroizing;

use crate::application::{KontofuxApplication, OrderHold};
use crate::bank_progress::{step_subtitle, CancelWarning, InlineProgress, ProgressDisplay, UserTurn};
use crate::bank_prompts::{OrderContext, PinContext, RememberOffer};
use crate::config::BANK_HELPER;
use kontofux_app::asked_once::AskedOnce;
use kontofux_app::change::Change;

/// How long the helper may take to start and answer the handshake.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a cancelled operation may take to stop before the helper is
/// killed.
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// How long the helper may take to exit after the session.
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Operations running longer than this get a progress dialog.
const PROGRESS_DELAY: Duration = Duration::from_millis(800);
/// Quick local queries ([`Request::is_interruptible_without_asking`])
/// running longer than this get a progress dialog, with its Cancel button.
const SILENT_PROGRESS_DELAY: Duration = Duration::from_secs(5);
/// Quick local queries running longer than this are stopped: the helper
/// hangs. (Parsing the largest statement file takes a few seconds.)
const SILENT_DEADLINE: Duration = Duration::from_secs(120);
/// Longest log line accepted from the helper; longer ones are cut.
const MAX_LOG_LINE: usize = 4 * MAX_MESSAGE_LEN + 64;
/// Where dev mode finds the demo bank's certificate authority (the demo
/// bank's `var/tls/ca.der`).
const DEMO_BANK_CA_ENV_VAR: &str = "KONTOFUX_DEMOBANK_CA";

/// Why a bank operation didn't produce a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BankFailure {
    /// Another bank operation is running.
    Busy,
    /// The operation needs the unlocked database.
    Locked,
    /// Online banking can't run here (the helper is missing, broken or from
    /// another build). The detail is for the log.
    Unavailable(String),
    /// Dev mode reaches only the local demo bank: its certificate isn't
    /// configured, or the request names another server.
    DemoBankOnly,
    /// The connection belongs to dev mode's offline demo bank, which runs
    /// only in dev mode: nothing was started.
    DemoOnly,
    /// The helper could apply none of its sandbox (neither Landlock nor
    /// seccomp), so it got no request: a compromised helper would have the
    /// user's files.
    NoSandbox,
    /// The user cancelled before the request was sent: nothing was.
    CancelledBeforeStart,
    /// The request's connection was set up with another banking backend
    /// than the helper runs: only that one can read its login, so it was
    /// not sent (docs/architecture.md §10). Set the connection up again.
    OtherBackend,
    /// The login state the app holds doesn't fit the request; it was not
    /// sent. The detail is for the log.
    StateMismatch(String),
    /// The helper stopped or broke the protocol during the operation; its
    /// outcome is unknown.
    Interrupted(String),
    /// A quick local query took far too long and was stopped (only such
    /// queries are stopped by time, never anything sent to the bank).
    NotResponding,
    /// The operation failed.
    Bank(BankError),
}

impl fmt::Display for BankFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BankFailure::Busy => f.write_str("another bank operation is running"),
            BankFailure::Locked => f.write_str("the database is locked"),
            BankFailure::Unavailable(detail) => write!(f, "online banking unavailable: {detail}"),
            BankFailure::DemoBankOnly => write!(
                f,
                "dev mode only reaches the local demo bank: set {DEMO_BANK_CA_ENV_VAR} and use its server on this machine"
            ),
            BankFailure::DemoOnly => f.write_str("the offline demo bank's connection works only in dev mode"),
            BankFailure::NoSandbox => {
                f.write_str("online banking unavailable: the bank helper can't be sandboxed here")
            }
            BankFailure::CancelledBeforeStart => f.write_str("cancelled before the request was sent"),
            BankFailure::OtherBackend => f.write_str("the connection belongs to another banking backend"),
            BankFailure::StateMismatch(detail) => write!(f, "the login state doesn't fit the request: {detail}"),
            BankFailure::Interrupted(detail) => write!(f, "bank operation interrupted: {detail}"),
            BankFailure::NotResponding => f.write_str("the bank helper stopped responding"),
            BankFailure::Bank(error) => write!(f, "{error}"),
        }
    }
}

impl BankFailure {
    /// A message for the user (translated, without technical details).
    pub(crate) fn user_message(&self) -> String {
        match self {
            BankFailure::Busy => gettext("Another bank operation is still running."),
            BankFailure::Locked => gettext("Unlock your database first."),
            BankFailure::Unavailable(_) => {
                gettext("Online banking is not available: the bank helper could not be started.")
            }
            BankFailure::DemoBankOnly => gettext(
                "In demo mode, online banking only works with the demo bank on this computer. Start it, set KONTOFUX_DEMOBANK_CA to its certificate (var/tls/ca.der) and use its server address.",
            ),
            BankFailure::DemoOnly => gettext(
                "This bank connection belongs to the demo mode. It only works when Kontofux is started with --dev.",
            ),
            BankFailure::NoSandbox => gettext(
                "Online banking is not available: this system cannot isolate the bank helper from your files. See About Kontofux → Troubleshooting.",
            ),
            BankFailure::CancelledBeforeStart => gettext("The operation was cancelled."),
            BankFailure::OtherBackend => gettext(
                "This bank connection was set up with another online banking component than Kontofux uses now. Remove the connection and set it up again; your accounts and transactions stay.",
            ),
            BankFailure::StateMismatch(_) => {
                gettext("The online banking data in your database could not be used.")
            }
            BankFailure::Interrupted(_) => gettext("The connection to the bank helper was lost unexpectedly."),
            BankFailure::NotResponding => {
                gettext("The bank helper stopped responding, so the operation was stopped. Please try again.")
            }
            BankFailure::Bank(error) => match error.kind {
                BankErrorKind::Cancelled => gettext("The operation was cancelled."),
                BankErrorKind::TimedOut => {
                    gettext("The operation was stopped because a question was not answered in time.")
                }
                BankErrorKind::Busy => gettext("Another bank operation is still running."),
                BankErrorKind::Unsupported => gettext("This operation is not supported yet."),
                BankErrorKind::Network => gettext(
                    "Could not connect to the bank. Check your internet connection and the bank's server address.",
                ),
                BankErrorKind::Security => {
                    gettext("The bank's server could not be verified, so no connection was made.")
                }
                BankErrorKind::BadCredentials => gettext("The bank did not accept the login name or PIN."),
                BankErrorKind::AccessBlocked => {
                    gettext("The bank has blocked access for this login. Only your bank can unblock it.")
                }
                BankErrorKind::ProductNotRegistered => gettext(
                    "This build of Kontofux has no FinTS registration, so it does not connect to banks: they only admit finance software registered with the German banking industry. The builds the Kontofux project publishes are registered.",
                ),
                BankErrorKind::TanMethodRequired => gettext(
                    "Your bank wants a TAN method chosen for this login first. Choose one in Bank Connections → TAN Method, then try again.",
                ),
                BankErrorKind::LoginDataChanged => gettext(
                    "Your bank has changed the login data for this connection. Set up the connection again with the new login name or customer ID.",
                ),
                BankErrorKind::Rejected => gettext("The bank rejected the request."),
                BankErrorKind::OrdersUnsettled => gettext(
                    "Kontofux can't send further orders until you have checked the payment orders whose outcome is unknown. Open Payment Orders and record what your account shows.",
                ),
                BankErrorKind::Stale => gettext(
                    "Your bank's parameters changed after you reviewed the order. Nothing was sent: review it again.",
                ),
                BankErrorKind::NotFound => gettext("The bank login or account was not found."),
                BankErrorKind::InvalidRequest => match error.problem {
                    Some(problem) => request_problem_text(problem),
                    None => gettext("Your bank's rules for this account don't allow this request."),
                },
                BankErrorKind::Protocol => gettext("The bank helper did not respond correctly."),
                BankErrorKind::InvalidState => gettext("The online banking data in your database could not be used."),
                BankErrorKind::Unavailable => gettext("Online banking is not available on this system."),
                BankErrorKind::NotSaved => gettext(
                    "Kontofux could not save your data, so nothing was sent to the bank. Make sure there is free disk space, then try again.",
                ),
                BankErrorKind::Backend => gettext("The banking backend reported an error."),
            },
        }
    }
}

/// What to change about a request the bank's rules refused, as a whole
/// sentence (with the bank's limit where it announced one).
pub(crate) fn request_problem_text(problem: RequestProblem) -> String {
    match problem {
        RequestProblem::NotAccepted => {
            gettext("The name, IBAN or BIC contains characters or a format your bank doesn't accept for SEPA payments.")
        }
        RequestProblem::CharacterNotAccepted { field, character, position } => {
            let what = match field {
                OrderField::OrderingName => gettext("Your account's holder name"),
                OrderField::PayeeName => gettext("The payee's name"),
                OrderField::Purpose => gettext("The purpose"),
            };
            // Translators: {field} is e.g. "The purpose", {character} the
            // character, {position} its position counted from 1.
            gettext("{field} contains “{character}” (character {position}), which can't be sent to your bank.")
                .replace("{field}", &what)
                .replace("{character}", &character.to_string())
                .replace("{position}", &position.saturating_add(1).to_string())
        }
        RequestProblem::PurposeTooLong { max_len: Some(max) } => ngettext(
            "The purpose is too long for your bank: it accepts at most {max} character, as sent (umlauts and ß are spelled out).",
            "The purpose is too long for your bank: it accepts at most {max} characters, as sent (umlauts and ß are spelled out).",
            max,
        )
        .replace("{max}", &max.to_string()),
        RequestProblem::PurposeTooLong { max_len: None } => gettext("The purpose is too long for your bank."),
        RequestProblem::NameTooLong { max_len: Some(max) } => ngettext(
            "The payee's name is too long for your bank: it accepts at most {max} character.",
            "The payee's name is too long for your bank: it accepts at most {max} characters.",
            max,
        )
        .replace("{max}", &max.to_string()),
        RequestProblem::NameTooLong { max_len: None } => gettext("The payee's name is too long for your bank."),
        RequestProblem::ScheduleNotOffered => {
            gettext("Your bank doesn't offer this schedule (interval or execution day) for standing orders.")
        }
        RequestProblem::ExecutionDateNotAllowed { earliest, latest } => {
            let mut text = gettext("Your bank doesn't accept this execution date.");
            if let Some(earliest) = earliest {
                text.push(' ');
                text.push_str(&gettext("The earliest is {date}.").replace("{date}", &kontofux_app::dates::format_date(earliest)));
            }
            if let Some(latest) = latest {
                text.push(' ');
                text.push_str(&gettext("The latest is {date}.").replace("{date}", &kontofux_app::dates::format_date(latest)));
            }
            text
        }
        RequestProblem::NotChangeable(part) => {
            // Translators: {part} is e.g. "the amount".
            gettext("Your bank doesn't let you change {part} of this standing order.")
                .replace("{part}", &standing_order_part_text(part))
        }
        RequestProblem::UnknownFormat => {
            gettext("The file's format isn't recognised. It must be a camt, MT940 or MT942 statement.")
        }
    }
}

/// A part of a standing order, as part of a sentence.
pub(crate) fn standing_order_part_text(part: kontofux_core::StandingOrderPart) -> String {
    use kontofux_core::StandingOrderPart as Part;
    match part {
        Part::PayeeName => gettext("the recipient's name"),
        Part::PayeeAccount => gettext("the recipient's IBAN or BIC"),
        Part::Amount => gettext("the amount"),
        Part::Purpose => gettext("the purpose"),
        Part::FirstExecution => gettext("the first execution"),
        Part::Period => gettext("the frequency"),
        Part::Cycle => gettext("the interval"),
        Part::ExecutionDay => gettext("the day of execution"),
        Part::LastExecution => gettext("the last execution"),
    }
}

impl BankFailure {
    /// Whether the failure came before the request reached a helper, so
    /// nothing was sent to the bank.
    pub(crate) fn sent_nothing(&self) -> bool {
        match self {
            BankFailure::Busy
            | BankFailure::Locked
            | BankFailure::Unavailable(_)
            | BankFailure::DemoBankOnly
            | BankFailure::DemoOnly
            | BankFailure::NoSandbox
            | BankFailure::CancelledBeforeStart
            | BankFailure::OtherBackend
            | BankFailure::StateMismatch(_) => true,
            BankFailure::Interrupted(_) | BankFailure::NotResponding | BankFailure::Bank(_) => false,
        }
    }

    /// Whether the user cancelled the operation (before or after it was
    /// sent).
    pub(crate) fn is_cancelled(&self) -> bool {
        match self {
            BankFailure::CancelledBeforeStart => true,
            BankFailure::Bank(error) => error.kind == BankErrorKind::Cancelled,
            _ => false,
        }
    }

    /// What the bank itself said about the failure, if anything: untrusted
    /// plain text, never markup.
    pub(crate) fn bank_message(&self) -> Option<&str> {
        match self {
            BankFailure::Bank(error) => error.bank_message.as_deref(),
            _ => None,
        }
    }
}

/// The application's bank service; see the module documentation.
#[derive(Default)]
pub(crate) struct BankService {
    active: RefCell<Option<Rc<Active>>>,
    /// What the backend can do; doesn't change while the app runs. Asked
    /// from the helper when first needed, not at startup: a helper start
    /// costs a process and its sandbox, and many runs need no bank.
    capabilities: AskedOnce<Capabilities, BankFailure>,
    /// A synchronization (a series of operations) is running.
    syncing: Cell<bool>,
    /// What the last helper reported about its sandbox.
    sandbox: RefCell<Option<SandboxReport>>,
    /// Reduced protection was told to the user in this run.
    reduced_protection_told: Cell<bool>,
    /// Woken when the running operation ends (see [`BankService::until_idle`]).
    idle_waiters: RefCell<Vec<futures_channel::oneshot::Sender<()>>>,
    /// Bank directory entries looked up in this run, by country and bank
    /// code; the directory doesn't change while the app runs.
    bank_lookups: RefCell<HashMap<(String, String), Option<BankDirectoryEntry>>>,
    /// How the operations of a series show their progress (see
    /// [`ProgressScope`]).
    scope: RefCell<Option<Rc<ScopeState>>>,
}

/// Shows a series of operations (a synchronization of several banks, the
/// steps of a login setup) as one: in one progress dialog that stays open
/// between them and names the current step, or in the caller's own view.
/// Operations started while it exists use it; it ends when dropped. Only
/// one exists at a time: a second one, while the first lives, is inert and
/// its operations show progress the first one's way.
pub(crate) struct ProgressScope {
    app: glib::WeakRef<KontofuxApplication>,
    state: Rc<ScopeState>,
    registered: bool,
}

pub(crate) struct ScopeState {
    presenter: Presenter,
    /// The user cancelled from the scope's dialog: the caller stops the
    /// series (see [`ProgressScope::is_cancelled`]).
    cancelled: Cell<bool>,
}

enum Presenter {
    /// One dialog, presented once an operation needs it, closed with the
    /// scope.
    Dialog(Rc<ProgressDisplay>),
    /// The caller shows progress itself; no dialog.
    Inline(InlineProgress),
}

impl ProgressScope {
    /// Operations show their progress in one shared dialog.
    pub(crate) fn dialog(app: &KontofuxApplication) -> Self {
        Self::new(app, |state| {
            let state = Weak::clone(state);
            let weak_app = app.downgrade();
            // The series' Cancel stops the running operation and the rest.
            Presenter::Dialog(ProgressDisplay::new(app, CancelWarning::None, move || {
                if let Some(state) = state.upgrade() {
                    state.cancelled.set(true);
                }
                if let Some(app) = weak_app.upgrade() {
                    app.bank_service().cancel();
                }
            }))
        })
    }

    /// Operations show no progress dialog; `show` gets their status texts.
    /// The caller offers cancelling itself (see [`ProgressScope::cancel`]).
    pub(crate) fn inline(app: &KontofuxApplication, show: impl Fn(&str) + 'static) -> Self {
        Self::new(app, |_| Presenter::Inline(InlineProgress::new(show)))
    }

    fn new(app: &KontofuxApplication, presenter: impl FnOnce(&Weak<ScopeState>) -> Presenter) -> Self {
        let state = Rc::new_cyclic(|state| ScopeState { presenter: presenter(state), cancelled: Cell::new(false) });
        let mut current = app.bank_service().scope.borrow_mut();
        let registered = current.is_none();
        if registered {
            *current = Some(Rc::clone(&state));
        }
        Self { app: app.downgrade(), state, registered }
    }

    /// Names the operation that comes next: `name`, number `number` of
    /// `total`.
    pub(crate) fn set_step(&self, name: &str, number: usize, total: usize) {
        if let Presenter::Dialog(display) = &self.state.presenter {
            display.dialog().set_subtitle(Some(&step_subtitle(name, number, total)));
        }
    }

    /// Cancels the running operation and marks the series as cancelled.
    pub(crate) fn cancel(&self) {
        self.state.cancelled.set(true);
        if let Some(app) = self.app.upgrade() {
            app.bank_service().cancel();
        }
    }

    /// Whether the user cancelled the series.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.state.cancelled.get()
    }
}

impl Drop for ProgressScope {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        if let Some(app) = self.app.upgrade() {
            let mut current = app.bank_service().scope.borrow_mut();
            if current.as_ref().is_some_and(|state| Rc::ptr_eq(state, &self.state)) {
                *current = None;
            }
        }
        if let Presenter::Dialog(display) = &self.state.presenter {
            display.end();
        }
    }
}

/// Marks a synchronization as running until dropped; see
/// [`BankService::begin_sync`].
pub(crate) struct SyncGuard<'a>(&'a BankService);

impl Drop for SyncGuard<'_> {
    fn drop(&mut self) {
        self.0.syncing.set(false);
    }
}

impl BankService {
    /// Marks a synchronization as running, unless one already is.
    pub(crate) fn begin_sync(&self) -> Option<SyncGuard<'_>> {
        (!self.syncing.replace(true)).then_some(SyncGuard(self))
    }

    /// The troubleshooting information of the About dialog: the banking
    /// library's version and the helper's sandbox, as far as known in this
    /// run (English, technical).
    pub(crate) fn debug_info(&self) -> String {
        let capabilities = self.capabilities.known();
        debug_info(self.sandbox.borrow().as_ref(), capabilities.as_ref().map(|c| c.components.as_slice()))
    }

    /// Takes note of a helper's sandbox report: whether the operation may
    /// run in it, and whether the user should hear about reduced protection
    /// (once per run).
    fn note_sandbox(&self, report: &SandboxReport) -> SandboxVerdict {
        self.sandbox.replace(Some(report.clone()));
        let protection = report.protection();
        match protection {
            Protection::Full => log::debug!("Bank helper sandbox: {report}"),
            Protection::None => log::error!("Bank helper sandbox: {report}; not running the operation"),
            Protection::Reduced | Protection::TurnedOff => log::warn!("Bank helper sandbox: {report}"),
        }
        let verdict = sandbox_verdict(protection, self.reduced_protection_told.get());
        if verdict == SandboxVerdict::RunAndTell {
            self.reduced_protection_told.set(true);
        }
        verdict
    }

    /// Whether an operation is running.
    pub(crate) fn is_busy(&self) -> bool {
        self.active.borrow().is_some()
    }

    /// Whether the running operation may be stopped without asking (a
    /// quick query that changes nothing).
    pub(crate) fn can_stop_silently(&self) -> bool {
        self.active.borrow().as_ref().is_none_or(|active| active.stop_silently)
    }

    /// Whether the running operation sends a payment or standing order
    /// change: cancelling it leaves its outcome unknown.
    pub(crate) fn is_sending_order(&self) -> bool {
        self.active.borrow().as_ref().is_some_and(|active| active.sends_order)
    }

    /// Asks the running operation to stop; see the module documentation.
    pub(crate) fn cancel(&self) {
        let active = self.active.borrow().clone();
        if let Some(active) = active {
            active.cancel();
        }
    }

    /// Keeps the running operation's progress from being presented on top
    /// of `dialog`, which the user deals with meanwhile, until it closes.
    pub(crate) fn keep_progress_below(&self, dialog: &impl IsA<adw::Dialog>) {
        let display = self.active.borrow().as_ref().and_then(|active| active.display.clone());
        if let Some(display) = display {
            display.hold_while_open(dialog);
        }
    }

    /// Waits until no operation runs.
    async fn until_idle(&self) {
        if !self.is_busy() {
            return;
        }
        let (sender, receiver) = futures_channel::oneshot::channel();
        self.idle_waiters.borrow_mut().push(sender);
        // An error means the service is gone with the app; nothing to wait
        // for then.
        let _ = receiver.await;
    }

    /// Wakes everyone waiting in [`BankService::until_idle`].
    fn notify_idle(&self) {
        let waiters = std::mem::take(&mut *self.idle_waiters.borrow_mut());
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
}

/// The backend's capabilities, asked from the helper once per app run
/// (callers arriving meanwhile share that answer).
pub(crate) async fn capabilities(app: &KontofuxApplication) -> Result<Capabilities, BankFailure> {
    let ask = || async {
        match run(app, Request::Capabilities).await? {
            Response::Capabilities(capabilities) => Ok(capabilities),
            _ => Err(BankFailure::Interrupted("unexpected response to a capabilities request".into())),
        }
    };
    app.bank_service().capabilities.get(ask).await
}

/// The backend's capabilities if they are known already: no helper needed.
pub(crate) fn known_capabilities(app: &KontofuxApplication) -> Option<Capabilities> {
    app.bank_service().capabilities.known()
}

/// Runs a login setup step (see [`SetupRequest`]).
pub(crate) async fn setup(app: &KontofuxApplication, request: SetupRequest) -> Result<SetupResponse, BankFailure> {
    setup_response(run(app, Request::Setup(request)).await)
}

/// Looks `bank_code` up in the backend's bank directory of `country` (an
/// ISO 3166 alpha-2 code); `None` if the bank isn't in it. Each bank is
/// looked up once per app run.
pub(crate) async fn lookup_bank(
    app: &KontofuxApplication,
    country: &str,
    bank_code: &str,
) -> Result<Option<BankDirectoryEntry>, BankFailure> {
    let key = (country.to_ascii_lowercase(), bank_code.to_owned());
    if let Some(entry) = app.bank_service().bank_lookups.borrow().get(&key) {
        return Ok(entry.clone());
    }
    let request = SetupRequest::LookupBank { country: key.0.clone(), bank_code: key.1.clone() };
    match setup(app, request).await? {
        SetupResponse::Bank(entry) => {
            app.bank_service().bank_lookups.borrow_mut().insert(key, entry.clone());
            Ok(entry)
        }
        _ => Err(BankFailure::Interrupted("unexpected response to a bank lookup".into())),
    }
}

/// Runs a setup step for a login that has no bank connection yet, with
/// `keeper` handling its PIN (the setup assistant's "Remember PIN");
/// returns the keeper with the step's changes. `name` is what the
/// connection is going to be called, for the PIN dialog.
pub(crate) async fn setup_with_pin(
    app: &KontofuxApplication,
    request: SetupRequest,
    keeper: PinKeeper,
    name: Option<String>,
) -> (Result<SetupResponse, BankFailure>, PinKeeper) {
    let login = keeper.login().to_owned();
    let target = PinTarget { keeper, connection_id: None };
    let (result, target) = run_with_pin(app, Request::Setup(request), Some((target, name)), Hooks::default()).await;
    // The keeper passed in always comes back; should it not, nothing is
    // remembered (fail closed).
    let keeper = target.map_or_else(|| PinKeeper::new(login, PinStorage::Off), |target| target.keeper);
    (setup_response(result), keeper)
}

fn setup_response(result: Result<Response, BankFailure>) -> Result<SetupResponse, BankFailure> {
    match result? {
        Response::Setup(response) => Ok(response),
        _ => Err(BankFailure::Interrupted("unexpected response to a setup request".into())),
    }
}

/// How the app identifies itself to banks: its version. The FinTS product
/// registration is built into the bank helper, so the app never holds it.
fn client_info() -> ClientInfo {
    ClientInfo { product_version: kontofux_core::fints::product_version(kontofux_app::VERSION) }
}

/// Runs `request` in a new helper process and returns its response. The
/// PIN of the request's bank connection is handled as the user chose for
/// it (see [`PinKeeper::for_request`]).
pub(crate) async fn run(app: &KontofuxApplication, request: Request) -> Result<Response, BankFailure> {
    run_with_pin(app, request, None, Hooks::default()).await.0
}

/// Runs `request` like [`run`]; `recorder` records what its outcome means
/// in the same change of the database as the backend's state and report
/// (see [`Hooks`]). It is not called if the request ends without a
/// response (it never started, or the helper was lost).
///
/// The only way to send an order: `_session` makes the end of the desktop
/// session wait for it.
pub(crate) async fn run_recording(
    app: &KontofuxApplication,
    request: Request,
    recorder: &dyn OutcomeRecorder,
    _session: &OrderHold,
) -> Result<Response, BankFailure> {
    run_with_pin(app, request, None, Hooks { outcome: Some(recorder), ..Hooks::default() }).await.0
}

/// Where the documents a request hands over at its checkpoints go
/// (electronic statements): the app stores them durably before it
/// answers the checkpoint, and only then may the backend acknowledge them
/// to the bank.
pub(crate) trait DocumentStore {
    /// Stores `documents` (by the index of the request's account they
    /// belong to); `true` once every one is kept or was known already.
    fn store<'a>(
        &'a self,
        app: &'a KontofuxApplication,
        documents: Vec<(u32, Statement)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + 'a>>;
}

/// [`run`] for a request whose documents go to `documents` at its
/// checkpoints.
pub(crate) async fn run_storing(
    app: &KontofuxApplication,
    request: Request,
    documents: &dyn DocumentStore,
) -> Result<Response, BankFailure> {
    run_with_pin(app, request, None, Hooks { documents: Some(documents), ..Hooks::default() }).await.0
}

/// The name Kontofux has for the stored connection `connection` refers to.
fn connection_name(database: &Database, connection: &ConnectionRef) -> Option<String> {
    stored_connections(database, connection).next().map(|stored| stored.name.clone())
}

/// The stored bank connections `connection` names: its login (backend
/// reference, bank code and user id).
fn stored_connections<'a>(
    database: &'a Database,
    connection: &'a ConnectionRef,
) -> impl Iterator<Item = &'a BankConnection> + Clone {
    let ConnectionKind::FinTsPinTan(wanted) = &connection.kind;
    database.bank_connections.iter().filter(move |stored| {
        let ConnectionKind::FinTsPinTan(login) = &stored.kind;
        stored.backend_ref.is_some()
            && stored.backend_ref == connection.backend_ref
            && login.bank_code == wanted.bank_code
            && login.user_id == wanted.user_id
    })
}

/// The backend the stored connection `connection` names belongs to: the
/// offline demo backend if any such connection is the demo's (fail
/// closed), else the first one's; `None` if none is stored.
fn stored_backend<'a>(database: &'a Database, connection: &'a ConnectionRef) -> Option<&'a BackendId> {
    let mut backends = stored_connections(database, connection).map(|stored| &stored.backend);
    backends.clone().find(|backend| is_offline_demo(backend)).or_else(|| backends.next())
}

/// Whether `backend` is dev mode's offline demo backend.
fn is_offline_demo(backend: &BackendId) -> bool {
    backend.as_str() == offline_demo::BACKEND_ID
}

/// The remembered-PIN handling of an operation's login.
struct PinTarget {
    keeper: PinKeeper,
    /// The connection whose PIN storage the changes go to; `None` for a
    /// login being set up, whose caller keeps the keeper.
    connection_id: Option<u64>,
}

/// [`run`] with the PIN handling of `setup` (a login without a connection,
/// and the name it is going to have) instead of the request's connection,
/// and the request's `documents` going there; returns the PIN handling
/// again.
async fn run_with_pin(
    app: &KontofuxApplication,
    request: Request,
    setup: Option<(PinTarget, Option<String>)>,
    hooks: Hooks<'_>,
) -> (Result<Response, BankFailure>, Option<PinTarget>) {
    debug_assert!(!request.sends_order() || hooks.outcome.is_some(), "an order is sent by run_recording");
    let (setup_pin, setup_name) = setup.map_or((None, None), |(target, name)| (Some(target), name));
    let service = app.bank_service();
    // A quick local query ends soon (at the latest when it is stopped as
    // hung); anything else makes this one fail as busy.
    while service.is_busy() {
        if !service.can_stop_silently() {
            return (Err(BankFailure::Busy), setup_pin);
        }
        service.until_idle().await;
    }
    // The user cancelled the series this request belongs to: nothing more
    // of it runs. An order is never part of a series (see `Active::start`).
    if !request.sends_order() && service.scope.borrow().as_ref().is_some_and(|scope| scope.cancelled.get()) {
        return (Err(BankFailure::CancelledBeforeStart), setup_pin);
    }
    if request.uses_backend_state() && app.session().is_none() {
        return (Err(BankFailure::Locked), setup_pin);
    }
    let ca = demo_bank_ca(std::env::var_os(DEMO_BANK_CA_ENV_VAR));
    let backend = request.connection().and_then(|connection| {
        let session = app.session();
        session.as_ref().and_then(|session| stored_backend(&session.database, connection).cloned())
    });
    let mode = match helper_mode(&request, backend.as_ref(), kontofux_app::dev_mode::is_dev_mode(), ca) {
        Ok(mode) => mode,
        Err(failure) => return (Err(failure), setup_pin),
    };

    let pin_context = request.connection().map(|connection| {
        let name = setup_name
            .or_else(|| app.session().as_ref().and_then(|session| connection_name(&session.database, connection)));
        PinContext::of(connection, name.as_deref())
    });
    let active = match Active::start(app, &request, pin_context, mode) {
        Ok(active) => active,
        Err(detail) => return (Err(BankFailure::Unavailable(detail)), setup_pin),
    };
    active.pin.replace(setup_pin);
    service.active.replace(Some(Rc::clone(&active)));
    let result = drive(app, &active, request, hooks).await;
    active.close_dialogs();
    // The series' progress, which stays open, must not cover these notices.
    let series = active.display.as_ref().filter(|_| active.shares_progress());
    let pin = active.pin.take();
    if pin.as_ref().is_some_and(|pin| pin.keeper.rejection_untold()) {
        show_stored_pin_rejected(app, series);
    }
    show_bank_messages(app, &active.bank_messages.take(), series);
    active.shut_down().await;
    service.active.take();
    service.notify_idle();
    app.on_bank_operation_finished();
    if let Err(failure) = &result {
        log::warn!("Bank operation failed: {failure}");
    }
    (result, pin)
}

/// Tells the user, without alarm, that online banking runs with reduced
/// protection on this system (see the troubleshooting information).
fn tell_reduced_protection(app: &KontofuxApplication) {
    let window = app.active_window().and_downcast::<crate::window::KontofuxWindow>();
    if let Some(window) = window {
        window.show_toast(&gettext(
            "Online banking runs with reduced protection on this system. See About Kontofux → Troubleshooting.",
        ));
    }
}

/// Most bank messages kept from one operation: a dialog has room for a few.
const MAX_BANK_MESSAGES: usize = 8;

/// A message of the bank to the user (untrusted plain text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BankMessage {
    pub(crate) subject: String,
    pub(crate) text: String,
}

/// Adds `message` to an operation's `messages`, unless it is there already
/// (a bank repeats its notice in every dialog) or there are enough.
pub(crate) fn keep_bank_message(messages: &mut Vec<BankMessage>, message: BankMessage) {
    if !messages.contains(&message) && messages.len() < MAX_BANK_MESSAGES {
        messages.push(message);
    }
}

/// The heading and body of the dialog showing the bank's `messages`.
pub(crate) fn bank_messages_texts(messages: &[BankMessage]) -> (String, String) {
    let heading = ngettext("Message from Your Bank", "Messages from Your Bank", messages.len() as u32);
    let body = messages
        .iter()
        .map(|message| match (message.subject.trim(), message.text.trim()) {
            ("", text) => text.to_owned(),
            (subject, "") => subject.to_owned(),
            (subject, text) => format!("{subject}\n{text}"),
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (heading, body)
}

/// Shows the bank's messages of an operation, if it sent any; `series` is
/// the progress of the series it belongs to, kept from covering them.
fn show_bank_messages(app: &KontofuxApplication, messages: &[BankMessage], series: Option<&Rc<ProgressDisplay>>) {
    if messages.is_empty() {
        return;
    }
    let (heading, body) = bank_messages_texts(messages);
    let dialog = adw::AlertDialog::new(Some(&heading), None);
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.set_body(&body);
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    show_notice(app, &dialog, series);
}

/// Tells the user that the bank rejected a stored PIN, which is deleted
/// (see [`show_bank_messages`] for `series`).
fn show_stored_pin_rejected(app: &KontofuxApplication, series: Option<&Rc<ProgressDisplay>>) {
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Stored PIN Deleted")),
        Some(&gettext(
            "Your bank did not accept the stored PIN, so it has been deleted and will not be sent again. Enter the PIN the next time you are asked; with “Remember PIN” checked, the new PIN is stored once your bank accepts it.",
        )),
    );
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    show_notice(app, &dialog, series);
}

/// Shows `notice` once an operation is over; the progress of its series
/// (`series`), if any, waits until it is closed.
fn show_notice(app: &KontofuxApplication, notice: &adw::AlertDialog, series: Option<&Rc<ProgressDisplay>>) {
    if let Some(series) = series {
        series.hold_while_open(notice);
    }
    notice.present(app.active_window().as_ref());
}

/// The troubleshooting information: `components` from the backend's
/// capabilities and `sandbox` from the last helper, `None` while this run
/// hasn't learnt them yet. English and technical, for bug reports.
fn debug_info(sandbox: Option<&SandboxReport>, components: Option<&[ComponentVersion]>) -> String {
    let library = match components {
        Some([]) => "none reported".to_owned(),
        Some(components) => components
            .iter()
            .map(|component| format!("{} {}", component.name, component.version))
            .collect::<Vec<_>>()
            .join(", "),
        None => "not known yet (not asked in this session)".to_owned(),
    };
    let sandbox = match sandbox {
        Some(report) => report.to_string(),
        None => "not known yet (no bank operation in this session)".to_owned(),
    };
    format!("Banking library: {library}\nBank helper sandbox: {sandbox}")
}

/// What to do with a helper after its sandbox report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SandboxVerdict {
    Run,
    /// Run, and tell the user that protection is reduced.
    RunAndTell,
    Refuse,
}

/// The verdict for `protection`, given whether reduced protection was
/// already told in this run.
fn sandbox_verdict(protection: Protection, already_told: bool) -> SandboxVerdict {
    match protection {
        Protection::Full => SandboxVerdict::Run,
        Protection::Reduced | Protection::TurnedOff if already_told => SandboxVerdict::Run,
        Protection::Reduced | Protection::TurnedOff => SandboxVerdict::RunAndTell,
        Protection::None => SandboxVerdict::Refuse,
    }
}

/// Environment variables the helper gets from the app's environment: what
/// it reads itself (its log filter and sandbox switch), locale and time
/// zone. Nothing else reaches the process that parses the bank's data: no
/// tokens, bus, agent or p11-kit server addresses, no paths, no trust-store
/// overrides (`SSL_CERT_FILE`, `SSL_CERT_DIR`, which the helper refuses),
/// no variables that change the libraries' behaviour (`SSLKEYLOGFILE`,
/// `LD_*`, `TMPDIR`).
const HELPER_ENVIRONMENT: &[&str] = &["KONTOFUX_LOG", "KONTOFUX_BANK_HELPER_SANDBOX", "LANG", "LANGUAGE", "TZ"];

/// The helper's environment (`NAME=value` entries) from the app's.
fn helper_environment(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<OsString> {
    vars.into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| HELPER_ENVIRONMENT.contains(&name) || name.starts_with("LC_"))
        })
        .map(|(name, value)| {
            let mut entry = name;
            entry.push("=");
            entry.push(value);
            entry
        })
        .collect()
}

/// The demo bank's certificate authority, from the value of
/// [`DEMO_BANK_CA_ENV_VAR`]: an absolute path, else none.
fn demo_bank_ca(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Dev mode's demo bank for the helper of `request`: the certificate
/// authority `ca` it trusts, alone. Outside dev mode none. A request that
/// names a bank server needs the certificate and may name only servers on
/// this machine (fail closed); so does a bank lookup, which only the demo
/// bank's directory answers in dev mode. Others get it if it is set.
fn demo_bank_for(request: &Request, dev_mode: bool, ca: Option<PathBuf>) -> Result<Option<PathBuf>, BankFailure> {
    if !dev_mode {
        return Ok(None);
    }
    let servers = request.server_urls();
    if servers.is_empty() {
        let lookup = matches!(request, Request::Setup(SetupRequest::LookupBank { .. }));
        return if lookup && ca.is_none() { Err(BankFailure::DemoBankOnly) } else { Ok(ca) };
    }
    if ca.is_none() || !servers.iter().all(|url| kontofux_core::fints::is_loopback_server(url)) {
        return Err(BankFailure::DemoBankOnly);
    }
    Ok(ca)
}

/// How the helper of a request runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperMode {
    /// The kontofux-fints backend with the system's trusted certificates.
    Banks,
    /// Dev mode: the kontofux-fints backend trusting only the demo bank's
    /// certificate authority at this path, and only loopback servers.
    DemoBank(PathBuf),
    /// Dev mode: the offline demo backend, for the demo connection; no
    /// network at all.
    OfflineDemo,
}

/// The helper mode of `request`, whose connection belongs to `backend` as
/// the database has it (`None`: no connection, or none stored). A
/// connection of the offline demo backend runs in it, only in dev mode
/// (outside it the request fails before any helper starts); every other
/// request as [`demo_bank_for`] says, with the certificate `ca` in dev mode.
fn helper_mode(
    request: &Request,
    backend: Option<&BackendId>,
    dev_mode: bool,
    ca: Option<PathBuf>,
) -> Result<HelperMode, BankFailure> {
    match backend {
        Some(backend) if is_offline_demo(backend) => {
            if dev_mode {
                Ok(HelperMode::OfflineDemo)
            } else {
                Err(BankFailure::DemoOnly)
            }
        }
        _ => Ok(demo_bank_for(request, dev_mode, ca)?.map_or(HelperMode::Banks, HelperMode::DemoBank)),
    }
}

/// Whether a helper started in `mode` runs the backend that mode is for:
/// the offline demo backend exactly when it was asked for.
fn runs_expected_backend(mode: &HelperMode, backend: &BackendId) -> bool {
    is_offline_demo(backend) == (*mode == HelperMode::OfflineDemo)
}

/// The helper's arguments besides the program: protocol, what its sandbox
/// lets it reach (nothing for a request that never talks to the bank, else
/// the request's bank server ports) and, in dev mode, the demo bank's
/// certificate; for the offline demo backend only that (no network at
/// all).
fn helper_arguments(request: &Request, mode: &HelperMode) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--protocol".into(), PROTOCOL_VERSION.to_string().into()];
    let demo_bank = match mode {
        HelperMode::Banks => None,
        HelperMode::DemoBank(ca) => Some(ca.as_path()),
        HelperMode::OfflineDemo => {
            args.push("--demo-offline".into());
            return args;
        }
    };
    if request.contacts_bank() {
        // 443 is always allowed, except to the demo bank, which gets only
        // the ports named.
        let named = |port: &u16| demo_bank.is_some() || *port != kontofux_core::fints::HTTPS_PORT;
        for port in request.server_ports().into_iter().filter(named) {
            args.extend(["--connect-port".into(), port.to_string().into()]);
        }
    } else {
        args.push("--offline".into());
    }
    if let Some(ca) = demo_bank {
        args.extend(["--demo-bank".into(), ca.as_os_str().to_owned()]);
    }
    args
}

/// One running helper process and the operation in it.
struct Active {
    process: gio::Subprocess,
    /// How the helper was started.
    mode: HelperMode,
    stdout: gio::InputStream,
    writer: FrameWriter,
    session: RefCell<ClientSession>,
    /// The operation may be stopped without asking the user.
    stop_silently: bool,
    /// The operation sends an order (see [`Request::sends_order`]).
    sends_order: bool,
    /// The order it sends, as the app built the request: what the TAN,
    /// approval and payee dialogs restate.
    order: Option<OrderContext>,
    /// Whose PIN its PIN dialogs ask for: its connection, as the app knows
    /// it.
    pin_context: Option<PinContext>,
    cancel_requested: Cell<bool>,
    /// It was a quick local query and was stopped for taking far too long.
    timed_out: Cell<bool>,
    /// The operation is over; no more dialogs.
    finished: Cell<bool>,
    /// Open prompt dialogs, to close them when they become moot.
    prompts: RefCell<HashMap<PromptId, adw::Dialog>>,
    /// The remembered-PIN handling of the operation's login, if any.
    pin: RefCell<Option<PinTarget>>,
    /// The bank's messages to the user, shown when the operation is over.
    bank_messages: RefCell<Vec<BankMessage>>,
    /// Where its progress shows: its own dialog or its series' (see
    /// [`Active::shares_progress`]); `None` when the caller's own view
    /// shows it.
    display: Option<Rc<ProgressDisplay>>,
    /// The series this operation belongs to, if any: its dialog (not this
    /// operation's) or the caller's own view shows the progress.
    scope: Option<Rc<ScopeState>>,
    app: glib::WeakRef<KontofuxApplication>,
    /// Keeps the application running until the helper is gone.
    _hold: gio::ApplicationHoldGuard,
}

/// Whether a quick local query reaching its deadline is stopped as hung:
/// not once it ended, and not when the user cancelled it already (it is
/// then reported as cancelled, not as "not responding").
fn stops_at_deadline(finished: bool, cancel_requested: bool) -> bool {
    !finished && !cancel_requested
}

impl Active {
    fn start(
        app: &KontofuxApplication,
        request: &Request,
        pin_context: Option<PinContext>,
        mode: HelperMode,
    ) -> Result<Rc<Self>, String> {
        let args = helper_arguments(request, &mode);
        let argv: Vec<&OsStr> =
            std::iter::once(OsStr::new(BANK_HELPER)).chain(args.iter().map(OsString::as_os_str)).collect();
        let flags =
            gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
        let launcher = gio::SubprocessLauncher::new(flags);
        launcher.set_environ(&helper_environment(std::env::vars_os()));
        launcher.set_cwd("/");
        let process = launcher.spawn(&argv).map_err(|e| format!("can't start {BANK_HELPER}: {e}"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (process.stdin_pipe(), process.stdout_pipe(), process.stderr_pipe())
        else {
            process.force_exit();
            return Err("the bank helper's pipes are missing".into());
        };
        forward_log(stderr);

        // An order shows its own dialog, with its own cancel warning, and
        // its outcome never depends on another operation's Cancel.
        let scope = if request.sends_order() { None } else { app.bank_service().scope.borrow().clone() };
        let warning = if request.sends_order() { CancelWarning::OrderOutcome } else { CancelWarning::None };
        let display = match scope.as_ref().map(|scope| &scope.presenter) {
            Some(Presenter::Dialog(display)) => {
                // A cancelled series keeps showing "Cancelling…".
                let cancelled = scope.as_ref().is_some_and(|scope| scope.cancelled.get());
                display.begin_run((!cancelled).then_some(warning));
                Some(Rc::clone(display))
            }
            Some(Presenter::Inline(_)) => None,
            None => {
                let weak_app = app.downgrade();
                Some(ProgressDisplay::new(app, warning, move || {
                    if let Some(app) = weak_app.upgrade() {
                        app.bank_service().cancel();
                    }
                }))
            }
        };
        let active = Rc::new(Self {
            process,
            mode,
            stdout,
            writer: FrameWriter::new(stdin),
            session: RefCell::new(ClientSession::new()),
            stop_silently: request.is_interruptible_without_asking(),
            sends_order: request.sends_order(),
            order: OrderContext::of(request),
            pin_context,
            cancel_requested: Cell::new(false),
            timed_out: Cell::new(false),
            finished: Cell::new(false),
            prompts: RefCell::default(),
            pin: RefCell::default(),
            bank_messages: RefCell::default(),
            display,
            scope,
            app: app.downgrade(),
            _hold: app.hold(),
        });
        let delay = if active.stop_silently { SILENT_PROGRESS_DELAY } else { PROGRESS_DELAY };
        let weak = Rc::downgrade(&active);
        glib::timeout_add_local_once(delay, move || {
            if let Some(active) = weak.upgrade() {
                active.make_progress_due();
            }
        });
        if active.stop_silently {
            // Nothing sent to the bank, so nothing whose outcome stopping
            // could leave unknown.
            let weak = Rc::downgrade(&active);
            glib::timeout_add_local_once(SILENT_DEADLINE, move || {
                let stop =
                    |active: &Rc<Active>| stops_at_deadline(active.finished.get(), active.cancel_requested.get());
                if let Some(active) = weak.upgrade().filter(stop) {
                    log::warn!("The bank helper did not answer a quick query in time; stopping it");
                    active.timed_out.set(true);
                    active.cancel();
                }
            });
        }
        Ok(active)
    }

    fn send(&self, message: &ClientMessage) {
        match framing::encode_message(message) {
            Ok(frame) => self.writer.send(frame),
            Err(e) => log::error!("Can't send a message to the bank helper: {e}"),
        }
    }

    fn cancel(self: &Rc<Self>) {
        if self.cancel_requested.replace(true) {
            return;
        }
        log::info!("Cancelling the bank operation");
        if let Some(display) = &self.display {
            display.dialog().set_cancelling();
        }
        let message = self.session.borrow().cancel();
        match message {
            Some(message) => self.send(&message),
            // Not running a request (yet): nothing to wait for.
            None => self.kill(),
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(CANCEL_GRACE, move || {
            if let Some(active) = weak.upgrade() {
                // The identifier is gone once the process has ended.
                if active.process.identifier().is_some() {
                    log::warn!("The bank helper did not stop in time; terminating it");
                    active.kill();
                }
            }
        });
    }

    fn kill(&self) {
        self.process.force_exit();
    }

    /// The operation has taken noticeable time or reported something: its
    /// progress shows, once nothing is the user's turn (see
    /// [`ProgressDisplay`]).
    fn make_progress_due(&self) {
        // A series' dialog outlives its operations: an ended one's timer
        // must not show it.
        if self.finished.get() {
            return;
        }
        if let Some(display) = &self.display {
            display.make_due();
        }
    }

    /// Whether the progress dialog belongs to a series, which closes it.
    fn shares_progress(&self) -> bool {
        matches!(self.scope.as_ref().map(|scope| &scope.presenter), Some(Presenter::Dialog(_)))
    }

    fn on_event(self: &Rc<Self>, event: &Event) {
        if let Event::BankMessage { subject, text } = event {
            let message = BankMessage { subject: subject.clone(), text: text.clone() };
            keep_bank_message(&mut self.bank_messages.borrow_mut(), message);
            return;
        }
        if let Some(pin) = self.pin.borrow_mut().as_mut() {
            pin.keeper.on_event(event);
        }
        self.apply_pin_changes();
        let shows_progress = matches!(event, Event::Log { .. } | Event::LeftOut(_) | Event::AnswerNotDelivered);
        if shows_progress && !self.stop_silently {
            self.make_progress_due();
        }
        if let Some(display) = &self.display {
            display.dialog().apply(event);
        }
        if let Some(Presenter::Inline(inline)) = self.scope.as_ref().map(|scope| &scope.presenter) {
            inline.apply(event);
        }
    }

    /// Stores the PIN keeper's changes in the connection and saves.
    fn apply_pin_changes(&self) {
        let mut pin = self.pin.borrow_mut();
        let Some(pin) = pin.as_mut() else { return };
        let Some(connection_id) = pin.connection_id else {
            // A login being set up: the keeper's own storage is the state.
            pin.keeper.take_changes();
            return;
        };
        let Some(app) = self.app.upgrade() else { return };
        // Saved only if it changed something.
        app.try_mutate(Change::Hidden, |database| {
            if pin.keeper.apply_changes(database, connection_id) {
                Ok(())
            } else {
                Err(())
            }
        });
    }

    fn on_prompt(self: &Rc<Self>, id: PromptId, prompt: Prompt) {
        if self.cancel_requested.get() {
            // Asked just before the helper saw the cancellation: the user
            // already declined everything.
            self.answer(id, Answer::Cancel);
            return;
        }
        let action =
            self.pin.borrow_mut().as_mut().map_or(PinPrompt::NotThisLogin, |pin| pin.keeper.on_prompt(&prompt));
        self.apply_pin_changes();
        let offer = match action {
            PinPrompt::Answer(answer) => {
                // The stored PIN, for exactly this connection's prompt.
                self.answer(id, answer);
                return;
            }
            PinPrompt::Ask { remember, stored_rejected } => Some(RememberOffer { remember, stored_rejected }),
            PinPrompt::NotThisLogin => None,
        };
        let Some(parent) = self.app.upgrade().and_then(|app| app.active_window()) else {
            // Nobody to ask.
            self.answer(id, Answer::Cancel);
            return;
        };
        // The user's turn from now on, before the dialog is shown: no
        // progress may be presented on top of it meanwhile.
        if let Some(display) = &self.display {
            display.begin_turn(UserTurn::Prompt(id));
        }
        let weak = Rc::downgrade(self);
        let order = self.order.clone();
        let pin_context = self.pin_context.clone();
        glib::spawn_future_local(async move {
            // The operation may have ended (or the prompt expired) before
            // this first ran; then there is nothing to ask. From here to
            // the dialog being shown nothing else can run.
            let Some(active) = weak.upgrade() else {
                return;
            };
            let open = active.session.borrow().is_prompt_open(id);
            if !open {
                active.end_turn(id);
                return;
            }
            drop(active);
            let register = {
                let weak = Weak::clone(&weak);
                move |dialog: &adw::Dialog| {
                    if let Some(active) = weak.upgrade() {
                        active.prompts.borrow_mut().insert(id, dialog.clone());
                    }
                }
            };
            let answer = match (&prompt, offer) {
                (Prompt::Secret(secret), Some(offer)) => {
                    let (answer, remember) = crate::bank_prompts::ask_pin(
                        parent.upcast_ref(),
                        secret,
                        pin_context.as_ref(),
                        offer,
                        register,
                    )
                    .await;
                    if let Some(active) = weak.upgrade() {
                        if let Some(pin) = active.pin.borrow_mut().as_mut() {
                            pin.keeper.on_answer(&prompt, &answer, remember);
                        }
                        active.apply_pin_changes();
                    }
                    answer
                }
                _ => {
                    crate::bank_prompts::ask(
                        parent.upcast_ref(),
                        &prompt,
                        order.as_ref(),
                        pin_context.as_ref(),
                        register,
                    )
                    .await
                }
            };
            if let Some(active) = weak.upgrade() {
                active.prompts.borrow_mut().remove(&id);
                // Answered: waiting on the bank again.
                active.end_turn(id);
                active.answer(id, answer);
            }
        });
    }

    /// The question `id` is over: answered, closed, or moot. Ignored once
    /// the operation is over: its questions ended with it, and a series'
    /// next operation numbers its own from 1 again.
    fn end_turn(&self, id: PromptId) {
        if self.finished.get() {
            return;
        }
        if let Some(display) = &self.display {
            display.end_turn(UserTurn::Prompt(id));
        }
    }

    fn answer(&self, id: PromptId, answer: Answer) {
        // `None` if the prompt expired or the operation ended meanwhile.
        let message = self.session.borrow_mut().answer(id, answer);
        if let Some(message) = message {
            self.send(&message);
        }
    }

    fn close_prompt(&self, id: PromptId) {
        let dialog = self.prompts.borrow_mut().remove(&id);
        if let Some(dialog) = dialog {
            dialog.force_close();
        }
        self.end_turn(id);
    }

    fn close_dialogs(&self) {
        self.finished.set(true);
        let prompts: Vec<_> = self.prompts.borrow_mut().drain().map(|(_, dialog)| dialog).collect();
        for dialog in prompts {
            dialog.force_close();
        }
        if let Some(display) = &self.display {
            if self.shares_progress() {
                display.end_operation();
            } else {
                display.end();
            }
        }
    }

    /// Ends the session and waits for the helper to exit, killing it if it
    /// doesn't.
    async fn shut_down(&self) {
        self.send(&ClientMessage::Shutdown);
        self.writer.close();
        if glib::future_with_timeout(EXIT_TIMEOUT, self.process.wait_future()).await.is_err() {
            log::warn!("The bank helper did not exit; terminating it");
            self.kill();
            let _ = self.process.wait_future().await;
        }
        if self.process.has_exited() && self.process.exit_status() != 0 {
            log::warn!("The bank helper exited with status {}", self.process.exit_status());
        }
    }

    fn failure(&self, detail: String) -> BankFailure {
        if self.timed_out.get() {
            BankFailure::NotResponding
        } else if self.cancel_requested.get() {
            BankFailure::Bank(BankError::cancelled())
        } else {
            BankFailure::Interrupted(detail)
        }
    }
}

/// Runs a session with the helper: handshake, then `request` until its
/// response.
async fn drive(
    app: &KontofuxApplication,
    active: &Rc<Active>,
    request: Request,
    hooks: Hooks<'_>,
) -> Result<Response, BankFailure> {
    let backend = handshake(app, active).await?;
    if !runs_expected_backend(&active.mode, &backend) {
        return Err(BankFailure::Unavailable(format!(
            "the bank helper runs backend {backend}, not the one it was started for"
        )));
    }
    admit(app, active, &backend, &request)?;
    let (state, settled) = login_data(app, &backend, &request)?;
    let context = RequestContext::of(backend, &request);
    if active.pin.borrow().is_none() {
        let session = app.session();
        let found =
            session.as_ref().and_then(|session| PinKeeper::for_request(&session.database, &context.backend, &request));
        if let Some((connection_id, keeper)) = found {
            active.pin.replace(Some(PinTarget { keeper, connection_id: Some(connection_id) }));
        }
    }
    let start = active.session.borrow_mut().start(request, state, settled, client_info()).map_err(|e| match e {
        ClientError::WrongBackend | ClientError::WrongLogin => BankFailure::StateMismatch(e.to_string()),
        e => BankFailure::Interrupted(e.to_string()),
    })?;
    active.send(&start);
    serve(app, active, &context, hooks).await
}

/// What a caller adds to a request: where the documents it hands over go,
/// and what its outcome changes in the database. That change is made with
/// the backend's state and report, in one change of the database, so one
/// save holds them all (docs/architecture.md, "Payments").
#[derive(Clone, Copy, Default)]
pub(crate) struct Hooks<'a> {
    pub(crate) documents: Option<&'a dyn DocumentStore>,
    pub(crate) outcome: Option<&'a dyn OutcomeRecorder>,
}

/// Records what a request's outcome means in the database (see [`Hooks`]).
pub(crate) trait OutcomeRecorder {
    fn record(&self, database: &mut Database, outcome: &Result<Response, BankError>);
}

/// What the end of a request needs to know about it.
struct RequestContext {
    backend: BackendId,
    /// The existing login it runs on, the only one with a report.
    login: Option<String>,
    /// It creates the login.
    new_login: bool,
    /// The order it sends, left to its own result when the backend's
    /// tracked orders are reconciled.
    in_flight: Option<u64>,
}

impl RequestContext {
    fn of(backend: BackendId, request: &Request) -> Self {
        let login = match request.state_login() {
            StateLogin::Existing(login) => Some(login.to_owned()),
            StateLogin::None | StateLogin::New => None,
        };
        let in_flight = match request {
            Request::SubmitOrder { order, .. } => Some(order.order_ref()),
            _ => None,
        };
        Self { backend, login, new_login: request.state_login() == StateLogin::New, in_flight }
    }
}

/// The handshake with the helper up to its `Ready`: the backend it runs,
/// once its sandbox is good enough.
async fn handshake(app: &KontofuxApplication, active: &Rc<Active>) -> Result<BackendId, BankFailure> {
    let unavailable = |detail: String| BankFailure::Unavailable(detail);
    active.writer.send(framing::frame_bytes(&ClientSession::handshake()).map_err(|e| unavailable(e.to_string()))?);
    let reply = glib::future_with_timeout(STARTUP_TIMEOUT, read_frame(&active.stdout))
        .await
        .map_err(|_| unavailable("no handshake from the bank helper".into()))?
        .map_err(|e| unavailable(format!("no handshake from the bank helper: {e}")))?;
    active.session.borrow_mut().receive_handshake(&reply).map_err(|e| unavailable(e.to_string()))?;
    let ready = glib::future_with_timeout(STARTUP_TIMEOUT, read_message(&active.stdout))
        .await
        .map_err(|_| unavailable("the bank helper did not get ready".into()))?
        .map_err(|e| unavailable(e.to_string()))?;
    let backend = match active.session.borrow_mut().receive(ready) {
        Ok(ClientEvent::Ready(backend)) => backend,
        Ok(_) => return Err(unavailable("unexpected first message from the bank helper".into())),
        Err(e) => return Err(unavailable(e.to_string())),
    };
    let sandbox = active.session.borrow().sandbox().cloned();
    let Some(sandbox) = sandbox else {
        return Err(unavailable("no sandbox report from the bank helper".into()));
    };
    match app.bank_service().note_sandbox(&sandbox) {
        SandboxVerdict::Run => {}
        SandboxVerdict::RunAndTell => tell_reduced_protection(app),
        SandboxVerdict::Refuse => return Err(BankFailure::NoSandbox),
    }
    Ok(backend)
}

/// Whether `request` may go to the helper of `backend`: not once the user
/// cancelled, and only for a connection of that backend.
fn admit(
    app: &KontofuxApplication,
    active: &Active,
    backend: &BackendId,
    request: &Request,
) -> Result<(), BankFailure> {
    if active.cancel_requested.get() {
        return Err(BankFailure::CancelledBeforeStart);
    }
    let Some(login) = request.connection().and_then(|connection| connection.backend_ref.as_deref()) else {
        return Ok(());
    };
    let session = app.session();
    let owner = session.as_ref().map(|session| login_states::owner_check(&session.database, backend, login));
    if let Some(Err(owner)) = owner {
        log::warn!("A request for a connection of backend {owner} went to backend {backend}; not sent");
        return Err(BankFailure::OtherBackend);
    }
    Ok(())
}

/// The state of the request's own login, the only one that goes to the
/// helper, with the tracked orders of that login the app has settled.
fn login_data(
    app: &KontofuxApplication,
    backend: &BackendId,
    request: &Request,
) -> Result<(Option<BackendState>, Vec<String>), BankFailure> {
    match request.state_login() {
        StateLogin::Existing(login) => {
            let session = app.session();
            let Some(session) = session.as_ref() else {
                return Err(BankFailure::Locked);
            };
            let database = &session.database;
            let settled = kontofux_banking_app::orders::settled_orders(database, backend, login);
            Ok((database.backend_state(backend, login).cloned(), settled))
        }
        StateLogin::New if app.session().is_none() => Err(BankFailure::Locked),
        StateLogin::New | StateLogin::None => Ok((None, Vec::new())),
    }
}

/// Serves the running request until its response.
async fn serve(
    app: &KontofuxApplication,
    active: &Rc<Active>,
    context: &RequestContext,
    hooks: Hooks<'_>,
) -> Result<Response, BankFailure> {
    loop {
        let message = read_message(&active.stdout).await.map_err(|e| active.failure(e.to_string()))?;
        let event = active.session.borrow_mut().receive(message);
        match event.map_err(|e| active.failure(e.to_string()))? {
            ClientEvent::Event(event) => active.on_event(&event),
            ClientEvent::Prompt { id, prompt } => active.on_prompt(id, prompt),
            ClientEvent::PromptClosed(id) => active.close_prompt(id),
            ClientEvent::Received => {}
            ClientEvent::Checkpoint { id, state, statements } => {
                let stored = checkpoint(app, state, statements, context.new_login, hooks.documents).await;
                let reply = active.session.borrow_mut().checkpoint_done(id, stored);
                if let Some(reply) = reply {
                    active.send(&reply);
                }
            }
            ClientEvent::Finished { outcome, state, report } => {
                let outcome = finish(app, context, outcome, state, report, hooks.outcome);
                if let Some(pin) = active.pin.borrow_mut().as_mut() {
                    // A payment not sent because the login was refused
                    // still answers with a result: it counts as a failed
                    // login here.
                    pin.keeper.finish(login_outcome(&outcome));
                }
                active.apply_pin_changes();
                return outcome.map_err(|error| match error.kind {
                    BankErrorKind::Cancelled if active.timed_out.get() => BankFailure::NotResponding,
                    _ => BankFailure::Bank(error),
                });
            }
            ClientEvent::Ready(_) => return Err(active.failure("second ready message".into())),
        }
    }
}

/// A checkpoint: stores `statements` and `state` and waits until everything
/// changed so far is on disk; whether all of it is.
async fn checkpoint(
    app: &KontofuxApplication,
    state: Option<BackendState>,
    statements: Vec<(u32, Statement)>,
    new_login: bool,
    documents: Option<&dyn DocumentStore>,
) -> bool {
    let kept = match (statements.is_empty(), documents) {
        (true, _) => true,
        (false, Some(documents)) => documents.store(app, statements).await,
        (false, None) => {
            log::error!("A bank operation handed over documents nobody stores; they are not kept");
            false
        }
    };
    // The state is stored either way: it may hold more than what the
    // documents need.
    if let Some(state) = state {
        if app.mutate(Change::Hidden, |db| finished::store_state(db, state, new_login)) != Some(StateStored::Stored) {
            log::error!("A bank operation's checkpoint state could not be stored");
            return false;
        }
    }
    let saved = app.saver().flush(app).await;
    if !saved {
        log::warn!("A bank operation's checkpoint could not be saved; the backend does not go on");
    }
    saved && kept
}

/// Applies what a request returned, with what `recorder` makes of its
/// outcome, in one change of the database; the outcome as it stands then.
fn finish(
    app: &KontofuxApplication,
    context: &RequestContext,
    outcome: Result<Response, BankError>,
    state: Option<BackendState>,
    report: Option<LoginReport>,
    recorder: Option<&dyn OutcomeRecorder>,
) -> Result<Response, BankError> {
    if state.is_none() && report.is_none() && recorder.is_none() {
        // Nothing to store (a query, a file import): the database may even
        // be locked.
        return outcome;
    }
    let request = FinishedRequest {
        backend: &context.backend,
        login: context.login.as_deref(),
        new_login: context.new_login,
        state,
        report,
        in_flight: context.in_flight,
    };
    let mut outcome = outcome;
    let applied = app.mutate(Change::Hidden, |database| {
        let applied = finished::apply(database, request, Timestamp::now());
        if applied.state == Some(StateStored::LoginInUse) {
            outcome = Err(BankError::new(BankErrorKind::InvalidState, "the bank login is already set up"));
        }
        if let Some(recorder) = recorder {
            recorder.record(database, &outcome);
        }
        applied
    });
    let Some(applied) = applied else {
        // Requests that change the database need it unlocked, and an
        // order's outcome is recorded before it may lock: this can't
        // happen, and must not pass silently if it did.
        log::error!("A bank operation's results could not be stored: no database is open");
        return outcome;
    };
    // What the bank said (an order's outcome, the backend's state) is
    // saved at once, not after the delay for edits.
    app.saver().hurry(app);
    if applied.state == Some(StateStored::LoginInUse) {
        log::error!("The backend state of a new login would replace a login in use; it is not stored");
    }
    if let Some(reconciled) = &applied.reconciled {
        tell_reconciled(app, reconciled);
    }
    outcome
}

/// Tells the user about payment orders the backend's record settled: one
/// recorded as not executed that the bank accepted (the user may have sent
/// it again), or one whose outcome was unknown.
fn tell_reconciled(app: &KontofuxApplication, reconciled: &kontofux_banking_app::orders::Reconciled) {
    let Some(window) = app.active_window().and_downcast::<crate::window::KontofuxWindow>() else { return };
    if !reconciled.executed_despite.is_empty() {
        crate::payment_orders_view::warn_executed_despite(&window, reconciled.executed_despite.len());
    } else if !reconciled.accepted.is_empty() {
        let count = u32::try_from(reconciled.accepted.len()).unwrap_or(u32::MAX);
        window.show_toast(&ngettext(
            "Your bank confirmed a payment order whose outcome was unknown.",
            "Your bank confirmed payment orders whose outcome was unknown.",
            count,
        ));
    }
}

// ---------------------------------------------------------------------------
// Frames over the helper's pipes
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ReadError {
    Closed,
    Io(glib::Error),
    Frame(FrameError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Closed => f.write_str("the bank helper closed the connection"),
            ReadError::Io(e) => write!(f, "reading from the bank helper failed: {e}"),
            ReadError::Frame(e) => write!(f, "{e}"),
        }
    }
}

/// Reads exactly `buffer.len()` bytes; `Ok(false)` at a clean end of stream
/// before the first byte.
async fn read_exact<B: AsMut<[u8]> + Send + 'static>(
    stream: &gio::InputStream,
    buffer: B,
) -> Result<Option<B>, ReadError> {
    let (mut buffer, read, error) =
        stream.read_all_future(buffer, glib::Priority::DEFAULT).await.map_err(|(_, e)| ReadError::Io(e))?;
    if let Some(error) = error {
        return Err(ReadError::Io(error));
    }
    match read {
        0 => Ok(None),
        n if n == buffer.as_mut().len() => Ok(Some(buffer)),
        _ => Err(ReadError::Frame(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into()))),
    }
}

/// Largest piece of a frame read at once.
const READ_CHUNK: usize = 64 << 10;

/// Reads one frame. The payload buffer grows with the data that arrives
/// (see [`framing::PayloadBuffer`]), so a helper announcing a large frame
/// can't make the app allocate it up front.
async fn read_frame(stream: &gio::InputStream) -> Result<Zeroizing<Vec<u8>>, ReadError> {
    let header = read_exact(stream, [0u8; framing::HEADER_LEN]).await?.ok_or(ReadError::Closed)?;
    let mut payload = framing::PayloadBuffer::new(framing::payload_len(header).map_err(ReadError::Frame)?);
    while !payload.is_complete() {
        let chunk = Zeroizing::new(vec![0u8; payload.remaining().min(READ_CHUNK)]);
        let (chunk, read) =
            stream.read_future(chunk, glib::Priority::DEFAULT).await.map_err(|(_, e)| ReadError::Io(e))?;
        if read == 0 {
            return Err(ReadError::Frame(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into())));
        }
        payload.extend(&chunk[..read]).map_err(ReadError::Frame)?;
    }
    payload.finish().ok_or(ReadError::Frame(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into())))
}

async fn read_message(stream: &gio::InputStream) -> Result<ServiceMessage, ReadError> {
    let payload = read_frame(stream).await?;
    framing::decode_message(&payload).map_err(ReadError::Frame)
}

/// Writes frames to the helper one after another (a GIO stream allows one
/// pending operation at a time), from a queue filled by any part of the
/// UI. Frames may hold secrets; they are wiped once written.
struct FrameWriter {
    inner: Rc<WriterState>,
}

struct WriterState {
    stream: gio::OutputStream,
    queue: RefCell<VecDeque<Zeroizing<Vec<u8>>>>,
    writing: Cell<bool>,
    closing: Cell<bool>,
    failed: Cell<bool>,
}

impl FrameWriter {
    fn new(stream: gio::OutputStream) -> Self {
        Self {
            inner: Rc::new(WriterState {
                stream,
                queue: RefCell::default(),
                writing: Cell::new(false),
                closing: Cell::new(false),
                failed: Cell::new(false),
            }),
        }
    }

    fn send(&self, frame: Zeroizing<Vec<u8>>) {
        let inner = &self.inner;
        if inner.failed.get() || inner.closing.get() {
            return;
        }
        inner.queue.borrow_mut().push_back(frame);
        self.drain();
    }

    /// Closes the stream once everything queued is written.
    fn close(&self) {
        if !self.inner.closing.replace(true) {
            self.drain();
        }
    }

    fn drain(&self) {
        if self.inner.writing.replace(true) {
            return;
        }
        let inner = Rc::clone(&self.inner);
        glib::spawn_future_local(async move {
            loop {
                let frame = inner.queue.borrow_mut().pop_front();
                let Some(frame) = frame else {
                    break;
                };
                // A partial write (some bytes, then an error) failed too: the
                // helper got a truncated frame.
                let error = match inner.stream.write_all_future(frame, glib::Priority::DEFAULT).await {
                    Ok((_, _, None)) => None,
                    Ok((_, _, Some(e))) | Err((_, e)) => Some(e),
                };
                if let Some(e) = error {
                    log::warn!("Writing to the bank helper failed: {e}");
                    inner.failed.set(true);
                    inner.queue.borrow_mut().clear();
                    break;
                }
            }
            inner.writing.set(false);
            if inner.closing.get() {
                let _ = inner.stream.close_future(glib::Priority::DEFAULT).await;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// The helper's log
// ---------------------------------------------------------------------------

/// Passes the helper's log records (one per line on its standard error) to
/// the app's logger, under their original targets, so the app's log filter
/// applies; a record claiming one of the app's own targets is no record
/// (`parse_record`). Anything else on that channel (e.g. a dynamic loader
/// error before the helper's logger runs) is logged as a warning,
/// sanitised. At most `LineBudget` lines a second are forwarded.
fn forward_log(stderr: gio::InputStream) {
    glib::spawn_future_local(async move {
        let mut pending: Vec<u8> = Vec::new();
        let mut budget = LineBudget::default();
        let mut forward = |bytes: &[u8]| match budget.admit(Instant::now()) {
            Admission::Forward => forward_line(bytes),
            Admission::ForwardAfterDropping { dropped } => {
                log::warn!(target: "kontofux::bank_helper", "{dropped} log lines of the bank helper were dropped");
                forward_line(bytes);
            }
            Admission::Drop => {}
        };
        loop {
            match stderr.read_future(vec![0u8; 4096], glib::Priority::DEFAULT_IDLE).await {
                Ok((_, 0)) | Err(_) => break,
                Ok((buffer, read)) => {
                    pending.extend_from_slice(&buffer[..read]);
                    while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=end).collect();
                        forward(&line[..end]);
                    }
                    if pending.len() > MAX_LOG_LINE {
                        forward(&pending);
                        pending.clear();
                    }
                }
            }
        }
        if !pending.is_empty() {
            forward(&pending);
        }
    });
}

fn forward_line(bytes: &[u8]) {
    let line = String::from_utf8_lossy(bytes);
    match parse_record(&line) {
        Some(record) => log::log!(target: &record.target, record.level, "{}", record.message),
        None if line.trim().is_empty() => {}
        None => log::warn!(target: "kontofux::bank_helper", "{}", sanitize_line(&line)),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn message(subject: &str, text: &str) -> BankMessage {
        BankMessage { subject: subject.into(), text: text.into() }
    }

    #[test]
    fn the_banks_messages_are_shown_once_each_and_bounded() {
        let mut messages = Vec::new();
        keep_bank_message(&mut messages, message("Hinweis", "Neue AGB"));
        keep_bank_message(&mut messages, message("Hinweis", "Neue AGB"));
        keep_bank_message(&mut messages, message("", "Wartung am Sonntag"));
        assert_eq!(messages.len(), 2, "a repeated message is kept once");
        let (heading, body) = bank_messages_texts(&messages);
        assert_eq!(heading, "Messages from Your Bank");
        assert_eq!(body, "Hinweis\nNeue AGB\n\nWartung am Sonntag");
        assert_eq!(bank_messages_texts(&messages[..1]).0, "Message from Your Bank");
        for n in 0..2 * MAX_BANK_MESSAGES {
            keep_bank_message(&mut messages, message("Nr.", &n.to_string()));
        }
        assert_eq!(messages.len(), MAX_BANK_MESSAGES);
    }

    #[test]
    fn every_failure_has_a_message() {
        let kinds = [
            BankErrorKind::Cancelled,
            BankErrorKind::TimedOut,
            BankErrorKind::Busy,
            BankErrorKind::Unsupported,
            BankErrorKind::Network,
            BankErrorKind::Security,
            BankErrorKind::BadCredentials,
            BankErrorKind::AccessBlocked,
            BankErrorKind::ProductNotRegistered,
            BankErrorKind::Rejected,
            BankErrorKind::OrdersUnsettled,
            BankErrorKind::Stale,
            BankErrorKind::NotFound,
            BankErrorKind::InvalidRequest,
            BankErrorKind::InvalidState,
            BankErrorKind::Unavailable,
            BankErrorKind::Protocol,
            BankErrorKind::NotSaved,
            BankErrorKind::Backend,
        ];
        for kind in kinds {
            let failure = BankFailure::Bank(BankError::new(kind, "secret detail"));
            let message = failure.user_message();
            assert!(!message.is_empty() && !message.contains("secret"), "{kind:?}");
        }
        for failure in [
            BankFailure::Busy,
            BankFailure::Locked,
            BankFailure::Unavailable("detail".into()),
            BankFailure::DemoBankOnly,
            BankFailure::DemoOnly,
            BankFailure::NoSandbox,
            BankFailure::CancelledBeforeStart,
            BankFailure::OtherBackend,
            BankFailure::StateMismatch("detail".into()),
            BankFailure::Interrupted("detail".into()),
            BankFailure::NotResponding,
        ] {
            assert!(!failure.user_message().contains("detail"));
        }
    }

    /// The registration is built into the bank helper: a build without one
    /// says so instead of sending the user to Preferences.
    #[test]
    fn a_build_without_a_registration_says_so() {
        let message = BankFailure::Bank(BankError::new(BankErrorKind::ProductNotRegistered, "x")).user_message();
        assert!(message.starts_with("This build of Kontofux has no FinTS registration"), "{message}");
        assert!(!message.contains("Preferences"));
    }

    #[test]
    fn a_query_cancelled_before_its_deadline_is_not_reported_as_hung() {
        assert!(stops_at_deadline(false, false));
        assert!(!stops_at_deadline(false, true), "the user's cancellation counts");
        assert!(!stops_at_deadline(true, false));
    }

    #[test]
    fn debug_info_names_the_library_version_once_known() {
        let components = [ComponentVersion { name: "kontofux-fints".into(), version: "0.4.1".into() }];
        let sandbox = SandboxReport::TurnedOff;

        let known = debug_info(Some(&sandbox), Some(&components));
        let unknown = debug_info(None, None);

        assert_eq!(
            known,
            "Banking library: kontofux-fints 0.4.1\nBank helper sandbox: turned off (KONTOFUX_BANK_HELPER_SANDBOX=off)"
        );
        assert_eq!(
            unknown,
            "Banking library: not known yet (not asked in this session)\n\
             Bank helper sandbox: not known yet (no bank operation in this session)"
        );
        assert!(debug_info(None, Some(&[])).starts_with("Banking library: none reported\n"));
    }

    #[test]
    fn a_helper_without_sandbox_gets_no_request_and_reduced_protection_is_told_once() {
        assert_eq!(sandbox_verdict(Protection::Full, false), SandboxVerdict::Run);
        assert_eq!(sandbox_verdict(Protection::Reduced, false), SandboxVerdict::RunAndTell);
        assert_eq!(sandbox_verdict(Protection::Reduced, true), SandboxVerdict::Run);
        assert_eq!(sandbox_verdict(Protection::TurnedOff, false), SandboxVerdict::RunAndTell);
        assert_eq!(sandbox_verdict(Protection::None, false), SandboxVerdict::Refuse);
        assert_eq!(sandbox_verdict(Protection::None, true), SandboxVerdict::Refuse);
    }

    #[test]
    fn the_helper_gets_only_allow_listed_variables() {
        let vars = [
            ("LANG", "de_DE.UTF-8"),
            ("LC_MONETARY", "de_DE.UTF-8"),
            ("TZ", "Europe/Berlin"),
            ("KONTOFUX_LOG", "debug"),
            ("KONTOFUX_BANK_HELPER_SANDBOX", "off"),
            ("HOME", "/home/u"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("P11_KIT_SERVER_ADDRESS", "unix:path=/run/flatpak/p11-kit/pkcs11"),
            ("SSL_CERT_FILE", "/tmp/ca.pem"),
            ("SSL_CERT_DIR", "/tmp/certs"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
            ("GITHUB_TOKEN", "secret"),
            ("SSLKEYLOGFILE", "/tmp/keys"),
            ("LD_PRELOAD", "/tmp/x.so"),
            ("TMPDIR", "/tmp"),
            ("PATH", "/usr/bin"),
        ];
        let env = helper_environment(vars.iter().map(|(name, value)| (OsString::from(name), OsString::from(value))));
        assert_eq!(
            env,
            [
                "LANG=de_DE.UTF-8",
                "LC_MONETARY=de_DE.UTF-8",
                "TZ=Europe/Berlin",
                "KONTOFUX_LOG=debug",
                "KONTOFUX_BANK_HELPER_SANDBOX=off",
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn the_helper_is_told_which_ports_to_allow() {
        let version = PROTOCOL_VERSION.to_string();
        let args = helper_arguments(&sync("https://fints.example:8443/"), &HelperMode::Banks);
        assert_eq!(args, ["--protocol", &version, "--connect-port", "8443"].map(OsString::from));
        let args = helper_arguments(&sync("https://fints.example/"), &HelperMode::Banks);
        assert_eq!(args, ["--protocol", &version].map(OsString::from), "443 is always allowed");
    }

    #[test]
    fn a_request_that_never_talks_to_the_bank_gets_no_network() {
        let version = PROTOCOL_VERSION.to_string();
        let create = kontofux_banking::Request::Setup(kontofux_banking::SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: kontofux_core::ConnectionKind::FinTsPinTan(login("https://fints.example:8443/")),
        });
        assert_eq!(
            helper_arguments(&create, &HelperMode::Banks),
            ["--protocol", &version, "--offline"].map(OsString::from)
        );
        let ca = Path::new("/home/dev/kontofux-demobank/var/tls/ca.der");
        assert_eq!(
            helper_arguments(&Request::Capabilities, &HelperMode::DemoBank(ca.into())),
            ["--protocol", &version, "--offline", "--demo-bank", ca.to_str().unwrap()].map(OsString::from)
        );
    }

    #[test]
    fn the_demo_bank_helper_gets_its_certificate_and_only_the_ports_named() {
        let ca = Path::new("/home/dev/kontofux-demobank/var/tls/ca.der");
        let version = PROTOCOL_VERSION.to_string();
        let args = helper_arguments(&sync("https://127.0.0.1:443/fints/demo"), &HelperMode::DemoBank(ca.into()));
        assert_eq!(
            args,
            ["--protocol", &version, "--connect-port", "443", "--demo-bank", ca.to_str().unwrap()].map(OsString::from)
        );
    }

    fn login(url: &str) -> kontofux_core::FinTsPinTan {
        kontofux_core::FinTsPinTan {
            bank_code: "99912345".into(),
            bic: None,
            server_url: url.into(),
            user_id: "alice".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }
    }

    fn sync(url: &str) -> Request {
        let connection = ConnectionRef {
            kind: kontofux_core::ConnectionKind::FinTsPinTan(login(url)),
            backend_ref: Some("1".into()),
        };
        Request::Setup(SetupRequest::RefreshAccounts { connection })
    }

    #[test]
    fn dev_mode_reaches_only_the_demo_bank() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let demo = sync("https://127.0.0.1:3443/fints/demo");
        assert_eq!(demo_bank_for(&demo, true, ca()), Ok(ca()));
        assert_eq!(demo_bank_for(&demo, true, None), Err(BankFailure::DemoBankOnly), "no certificate, no banking");
        let real = sync("https://fints.example.com/");
        assert_eq!(demo_bank_for(&real, true, ca()), Err(BankFailure::DemoBankOnly), "never a real bank");
        // Nothing to reach: offline requests run with or without it.
        assert_eq!(demo_bank_for(&Request::Capabilities, true, None), Ok(None));
        assert_eq!(demo_bank_for(&Request::Capabilities, true, ca()), Ok(ca()));
        // Outside dev mode there is no demo bank.
        assert_eq!(demo_bank_for(&real, false, ca()), Ok(None));
    }

    /// Regression: without the certificate, a lookup ran in a helper
    /// without the demo bank's directory and found nothing, without saying
    /// why.
    #[test]
    fn a_dev_mode_lookup_needs_the_demo_bank() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let lookup = Request::Setup(SetupRequest::LookupBank { country: "DE".into(), bank_code: "99912345".into() });
        assert_eq!(demo_bank_for(&lookup, true, None), Err(BankFailure::DemoBankOnly));
        assert_eq!(demo_bank_for(&lookup, true, ca()), Ok(ca()));
        assert_eq!(demo_bank_for(&lookup, false, None), Ok(None));
    }

    fn demo_sync() -> Request {
        let connection = ConnectionRef { kind: offline_demo::connection_kind(), backend_ref: Some("demo".into()) };
        Request::Setup(SetupRequest::RefreshAccounts { connection })
    }

    /// The demo connection runs in the offline demo backend, only in dev
    /// mode; everything else as before, in both modes.
    #[test]
    fn the_helper_mode_follows_the_connection_s_backend_and_dev_mode() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        let loopback = sync("https://127.0.0.1:3443/fints/demo");
        let real = sync("https://fints.example.com/");
        for (request, backend, dev_mode, ca, expected) in [
            (demo_sync(), Some(&demo), true, None, Ok(HelperMode::OfflineDemo)),
            (demo_sync(), Some(&demo), true, ca(), Ok(HelperMode::OfflineDemo)),
            (demo_sync(), Some(&demo), false, None, Err(BankFailure::DemoOnly)),
            (demo_sync(), Some(&demo), false, ca(), Err(BankFailure::DemoOnly)),
            // A demo connection's server never reaches a bank otherwise.
            (demo_sync(), Some(&fints), true, ca(), Err(BankFailure::DemoBankOnly)),
            (demo_sync(), None, true, ca(), Err(BankFailure::DemoBankOnly)),
            (real.clone(), Some(&fints), false, None, Ok(HelperMode::Banks)),
            (real.clone(), None, false, ca(), Ok(HelperMode::Banks)),
            (real, Some(&fints), true, ca(), Err(BankFailure::DemoBankOnly)),
            (loopback.clone(), Some(&fints), true, ca(), Ok(HelperMode::DemoBank(ca().unwrap()))),
            (loopback, Some(&fints), true, None, Err(BankFailure::DemoBankOnly)),
            (Request::Capabilities, None, true, None, Ok(HelperMode::Banks)),
            (Request::Capabilities, None, false, None, Ok(HelperMode::Banks)),
        ] {
            assert_eq!(helper_mode(&request, backend, dev_mode, ca), expected, "{request:?} {backend:?} {dev_mode}");
        }
    }

    #[test]
    fn the_offline_demo_helper_gets_no_network_and_nothing_else() {
        let version = PROTOCOL_VERSION.to_string();
        let expected = ["--protocol", &version, "--demo-offline"].map(OsString::from);
        assert_eq!(helper_arguments(&demo_sync(), &HelperMode::OfflineDemo), expected, "talks to the \"bank\"");
        assert_eq!(helper_arguments(&Request::Capabilities, &HelperMode::OfflineDemo), expected);
    }

    #[test]
    fn a_helper_must_run_the_backend_it_was_started_for() {
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        assert!(runs_expected_backend(&HelperMode::OfflineDemo, &demo));
        assert!(runs_expected_backend(&HelperMode::Banks, &fints));
        assert!(runs_expected_backend(&HelperMode::DemoBank("/ca.der".into()), &fints));
        assert!(!runs_expected_backend(&HelperMode::OfflineDemo, &fints));
        assert!(!runs_expected_backend(&HelperMode::Banks, &demo));
        assert!(!runs_expected_backend(&HelperMode::DemoBank("/ca.der".into()), &demo));
    }

    /// The backend of a request's connection comes from the database; a
    /// login the demo connection shares with another one counts as the
    /// demo's.
    #[test]
    fn the_connection_s_backend_is_looked_up_fail_closed() {
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        let mut database = Database::default();
        let real = ConnectionRef {
            kind: ConnectionKind::FinTsPinTan(login("https://fints.example/")),
            backend_ref: Some("1".into()),
        };
        database.add_bank_connection("Bank".into(), real.kind.clone(), fints.clone(), Some("1".into()));
        assert_eq!(stored_backend(&database, &real), Some(&fints));
        let Request::Setup(SetupRequest::RefreshAccounts { connection: demo_connection }) = demo_sync() else {
            unreachable!()
        };
        assert_eq!(stored_backend(&database, &demo_connection), None, "not stored");

        database.add_bank_connection("Copy".into(), demo_connection.kind.clone(), fints.clone(), Some("demo".into()));
        database.add_bank_connection("Demo".into(), demo_connection.kind.clone(), demo.clone(), Some("demo".into()));
        assert_eq!(stored_backend(&database, &demo_connection), Some(&demo));
        assert_eq!(connection_name(&database, &demo_connection).as_deref(), Some("Copy"), "the first one's name");
    }

    #[test]
    fn the_demo_bank_certificate_is_named_by_an_absolute_path() {
        assert_eq!(demo_bank_ca(Some("/srv/ca.der".into())), Some(PathBuf::from("/srv/ca.der")));
        assert_eq!(demo_bank_ca(Some("ca.der".into())), None);
        assert_eq!(demo_bank_ca(Some("".into())), None);
        assert_eq!(demo_bank_ca(None), None);
    }

    #[test]
    fn the_helper_path_is_absolute() {
        assert!(Path::new(BANK_HELPER).is_absolute());
    }
}
