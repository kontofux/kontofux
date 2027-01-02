/* driver.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The app's side of online banking: runs bank operations in the bank
// helper process (`kontofux-bank-helper`, whose path the shell passes in
// `AppDirs::bank_helper`).
//
// For each operation the helper is started by `kontofux_platform::helper`
// (see `launcher`), whose threads read and write its pipes, and the
// protocol of `kontofux-banking` is driven on the UI thread (through the
// shell's `Host`), awaiting what those threads hand over, so the UI never
// blocks: a handshake, then one request; meanwhile the shell asks its
// questions in dialogs and shows the progress in a dialog (`BankShell`);
// finally the response, whose updated backend state is stored in the
// database right away. The protocol rules themselves are checked by
// `kontofux_banking::client`. The helper's log arrives on its standard
// error and goes to the app's logger.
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
// an explanation), reduced protection is told once per run (a toast in the
// GNOME app), and the details are in the troubleshooting information.
//
// A series of operations can share one progress dialog, or show progress
// in the caller's own view (`ProgressScope`); cancelling it stops the
// series. The progress dialog is presented only by its `ProgressDisplay`,
// which keeps it from covering what the user has to deal with: the
// operation's questions, the notices between the operations of a series,
// the window's question whether to cancel (see `progress` and
// `crate::bank_progress`).
//
// One operation runs at a time, and the process is kept alive (`Host`)
// while it does.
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
// Closing a window during an operation asks first (the GNOME app's
// `KontofuxWindow`), except for quick queries; the end of the desktop
// session waits for an order only (see `crate::lifecycle`).
//
// The helper is trusted no further than necessary: `ClientSession` holds its
// messages to the protocol (one prompt at a time, only where the request may
// ask, PINs only for the request's own login), the PIN dialog names the
// connection from the app's own data, and its log lines can neither claim
// the app's own log targets nor flood the log.
//
// What this module decides without running anything is its parent
// `bank_service`: the failures and their texts, the bank's messages, the
// sandbox verdict, and the helper's environment, mode and arguments.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::{poll_fn, Future};
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::Poll;
use std::time::Duration;

use futures_channel::oneshot;
use kontofux_banking::client::{ClientError, ClientEvent, ClientSession};
use kontofux_banking::framing::{self, FrameError};
use kontofux_banking::log_forward::{parse_record, sanitize_line, Admission, LineBudget, MAX_MESSAGE_LEN};
use kontofux_banking::plugin::PluginCode;
use kontofux_banking::protocol::{ClientMessage, PromptId, ServiceMessage};
use kontofux_banking::sandbox::{Protection, SandboxReport};
use kontofux_banking::validate::Validate;
use kontofux_banking::{
    Answer, BankDirectoryEntry, BankError, BankErrorKind, Capabilities, ClientInfo, ComponentVersion, Event,
    LoginReport, Progress, Prompt, Request, Response, SetupRequest, SetupResponse, StateLogin, Statement,
};
use kontofux_banking_app::finished::{self, ConsentReport, FinishedRequest, StateStored};
use kontofux_banking_app::login_states;
use kontofux_banking_app::remembered_pin::{login_outcome, PinKeeper, PinPrompt};
use kontofux_core::plugin::{PluginId, PluginKind};
use kontofux_core::{BackendId, BackendState, Database, Date, PinStorage, PluginPermissions, Timestamp};
use kontofux_platform::helper::{Input, Output};
use zeroize::Zeroizing;

use self::sign_in::{OpenWindow, SignInContext};
use super::launcher::{HelperLauncher, HelperProcess, PlatformLauncher, PlatformWindowLauncher, WindowLauncher};
use super::progress::{InlineProgress, ProgressDisplay, ProgressHold};
use super::shell::{BankNotice, BankShell, InlineStatus, Question};
use super::{
    connection_name, demo_bank_ca, helper_arguments, helper_environment, helper_mode, keep_bank_message,
    runs_expected_backend, sandbox_verdict, stored_backend, BankFailure, BankMessage, HelperMode, SandboxVerdict,
    DEMO_BANK_CA_ENV_VAR,
};
use crate::application::{App, OrderHold, UnlockHold};
use crate::asked_once::AskedOnce;
use crate::bank_progress::{
    instant_transfer_status, order_step, step_subtitle, BeforeOrder, CancelWarning, StepNames, UserTurn,
};
use crate::bank_prompts::{OrderContext, PinContext, RememberOffer};
use crate::change::Change;
use crate::host::{Host, KeepAlive};
use crate::plugins::{
    discover, gate, link_address, load_code, plugin_code, plugin_host_environment, prompt_permitted, still_approved,
    CodeError, GateContext, Listed, PluginLaunch, PluginTarget, ReadContext, TrustRoots, VerifiedPlugin,
};
use crate::worker;

mod sign_in;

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
/// The application's bank service; see the module documentation. The
/// shell makes one per application ([`BankService::new`]) and keeps it.
pub struct BankService {
    app: App,
    /// Asks, shows progress and tells (see [`BankShell`]).
    shell: Rc<dyn BankShell>,
    /// Starts the helper of each operation.
    launcher: Rc<dyn HelperLauncher>,
    /// Starts the plugin host of a plugin's operation, and where it is (for
    /// the gate); `None` in a build without one.
    plugin_host: Option<(PathBuf, Rc<dyn HelperLauncher>)>,
    /// Starts a website plugin's sign-in window as the shell says.
    window_launcher: RefCell<Rc<dyn WindowLauncher>>,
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
    idle_waiters: RefCell<Vec<oneshot::Sender<()>>>,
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
pub struct ProgressScope {
    service: Weak<BankService>,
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
    pub fn dialog(service: &Rc<BankService>) -> Self {
        Self::new(service, |state| {
            // The series' Cancel stops the running operation and the rest.
            let cancel = ProgressCancel { service: Rc::downgrade(service), series: Some(Weak::clone(state)) };
            Presenter::Dialog(ProgressDisplay::new(&*service.shell, CancelWarning::None, cancel))
        })
    }

    /// Operations show no progress dialog; `status` gets their status
    /// texts. The caller offers cancelling itself (see
    /// [`ProgressScope::cancel`]).
    pub fn inline(service: &Rc<BankService>, status: Rc<dyn InlineStatus>) -> Self {
        Self::new(service, |_| Presenter::Inline(InlineProgress::new(status)))
    }

    fn new(service: &Rc<BankService>, presenter: impl FnOnce(&Weak<ScopeState>) -> Presenter) -> Self {
        let state = Rc::new_cyclic(|state| ScopeState { presenter: presenter(state), cancelled: Cell::new(false) });
        let mut current = service.scope.borrow_mut();
        let registered = current.is_none();
        if registered {
            *current = Some(Rc::clone(&state));
        }
        Self { service: Rc::downgrade(service), state, registered }
    }

    /// Names the operation that comes next: `name`, number `number` of
    /// `total`.
    pub fn set_step(&self, name: &str, number: u32, total: u32) {
        if let Presenter::Dialog(display) = &self.state.presenter {
            display.set_subtitle(Some(step_subtitle(name, number, total)));
        }
    }

    /// Cancels the running operation and marks the series as cancelled.
    pub fn cancel(&self) {
        self.state.cancelled.set(true);
        if let Some(service) = self.service.upgrade() {
            service.cancel();
        }
    }

    /// Whether the user cancelled the series.
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.get()
    }
}

impl Drop for ProgressScope {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        if let Some(service) = self.service.upgrade() {
            let mut current = service.scope.borrow_mut();
            if current.as_ref().is_some_and(|state| Rc::ptr_eq(state, &self.state)) {
                *current = None;
            }
        }
        if let Presenter::Dialog(display) = &self.state.presenter {
            display.end();
        }
    }
}

/// What the user's Cancel in a progress dialog does (see
/// [`BankShell::progress_view`]): stops the running operation and, for a
/// series' dialog, the rest of the series.
#[derive(Clone)]
pub struct ProgressCancel {
    service: Weak<BankService>,
    series: Option<Weak<ScopeState>>,
}

impl ProgressCancel {
    /// The user asked to cancel (and confirmed, where that is asked).
    pub fn cancel(&self) {
        if let Some(state) = self.series.as_ref().and_then(Weak::upgrade) {
            state.cancelled.set(true);
        }
        if let Some(service) = self.service.upgrade() {
            service.cancel();
        }
    }
}

/// Marks a synchronization as running until dropped; see
/// [`BankService::begin_sync`].
pub struct SyncGuard(Rc<BankService>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.syncing.set(false);
    }
}

impl BankService {
    /// The bank service of `app`: `shell` asks the user and shows the
    /// progress, the helper is the one `app`'s directories name.
    pub fn new(app: &App, shell: Rc<dyn BankShell>) -> Rc<Self> {
        let launcher = Rc::new(PlatformLauncher::new(app.dirs().bank_helper().to_owned()));
        let plugin_host = app.dirs().plugin_host().map(|host| {
            let launcher: Rc<dyn HelperLauncher> = Rc::new(PlatformLauncher::new(host.to_owned()));
            (host.to_owned(), launcher)
        });
        Self::starting_with(app, shell, launcher, plugin_host)
    }

    /// [`Self::new`] with helpers started by `launcher` (the driver's tests
    /// run the bank service in-process), and no plugin host.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_launcher(app: &App, shell: Rc<dyn BankShell>, launcher: Rc<dyn HelperLauncher>) -> Rc<Self> {
        Self::starting_with(app, shell, launcher, None)
    }

    /// [`Self::with_launcher`] with a plugin host at `host` (for the gate),
    /// started by `plugin_launcher`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_launchers(
        app: &App,
        shell: Rc<dyn BankShell>,
        launcher: Rc<dyn HelperLauncher>,
        host: PathBuf,
        plugin_launcher: Rc<dyn HelperLauncher>,
    ) -> Rc<Self> {
        Self::starting_with(app, shell, launcher, Some((host, plugin_launcher)))
    }

    /// Starts the sign-in windows with `launcher` (the driver's tests,
    /// which start none for real).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_window_launcher(&self, launcher: Rc<dyn WindowLauncher>) {
        self.window_launcher.replace(launcher);
    }

    fn starting_with(
        app: &App,
        shell: Rc<dyn BankShell>,
        launcher: Rc<dyn HelperLauncher>,
        plugin_host: Option<(PathBuf, Rc<dyn HelperLauncher>)>,
    ) -> Rc<Self> {
        Rc::new(BankService {
            app: app.clone(),
            shell,
            launcher,
            plugin_host,
            window_launcher: RefCell::new(Rc::new(PlatformWindowLauncher)),
            active: RefCell::default(),
            capabilities: AskedOnce::default(),
            syncing: Cell::new(false),
            sandbox: RefCell::default(),
            reduced_protection_told: Cell::new(false),
            idle_waiters: RefCell::default(),
            bank_lookups: RefCell::default(),
            scope: RefCell::default(),
        })
    }

    /// Marks a synchronization as running, unless one already is.
    pub fn begin_sync(self: &Rc<Self>) -> Option<SyncGuard> {
        (!self.syncing.replace(true)).then(|| SyncGuard(Rc::clone(self)))
    }

    /// The troubleshooting information of the About dialog: the banking
    /// library's version and the helper's sandbox, as far as known in this
    /// run (English, technical).
    pub fn debug_info(&self) -> String {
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
    pub fn is_busy(&self) -> bool {
        self.active.borrow().is_some()
    }

    /// Whether the running operation may be stopped without asking (a
    /// quick query that changes nothing).
    pub fn can_stop_silently(&self) -> bool {
        self.active.borrow().as_ref().is_none_or(|active| active.stop_silently)
    }

    /// Whether the running operation sends a payment or standing order
    /// change: cancelling it leaves its outcome unknown.
    pub fn is_sending_order(&self) -> bool {
        self.active.borrow().as_ref().is_some_and(|active| active.sends_order)
    }

    /// Whether the running operation runs the plugin `plugin`.
    pub fn runs_plugin(&self, plugin: &PluginId) -> bool {
        self.active
            .borrow()
            .as_ref()
            .and_then(|active| active.plugin_launch.as_ref())
            .is_some_and(|launch| launch.approval.plugin == *plugin)
    }

    /// Stops the running operation at once if it runs the plugin `plugin`
    /// (with `None`, any plugin): for a plugin (or "Allow Plugins") just
    /// switched off. Its host is killed right away, so nothing more is sent
    /// to it; the operation fails with `failure` ([`BankFailure::PluginOff`]
    /// or [`BankFailure::PluginsOff`]) and its questions close. Says whether
    /// it stopped one. Not for the bank helper's operations.
    pub fn stop_plugin_operation(&self, plugin: Option<&PluginId>, failure: BankFailure) -> bool {
        let active = self.active.borrow().clone();
        let Some(active) = active else { return false };
        let Some(launch) = &active.plugin_launch else { return false };
        if plugin.is_some_and(|plugin| *plugin != launch.approval.plugin) {
            return false;
        }
        log::info!("Stopping the operation of the plugin {}: it was switched off", launch.approval.plugin);
        active.switch_off(failure);
        true
    }

    /// Asks the running operation to stop; see the module documentation.
    pub fn cancel(&self) {
        let active = self.active.borrow().clone();
        if let Some(active) = active {
            active.cancel();
        }
    }

    /// Keeps the running operation's progress from being presented on top
    /// of a dialog the user deals with meanwhile, until the returned hold
    /// is dropped (when that dialog closes); `None` if nothing runs.
    pub fn hold_progress(&self) -> Option<ProgressHold> {
        let display = self.active.borrow().as_ref().and_then(|active| active.display.clone());
        display.map(|display| display.hold())
    }

    /// Waits until no operation runs.
    async fn until_idle(&self) {
        if !self.is_busy() {
            return;
        }
        let (sender, receiver) = oneshot::channel();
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

impl BankService {
    /// The backend's capabilities, asked from the helper once per app run
    /// (callers arriving meanwhile share that answer).
    pub async fn capabilities(self: &Rc<Self>) -> Result<Capabilities, BankFailure> {
        let ask = || async {
            match self.run(Request::Capabilities).await? {
                Response::Capabilities(capabilities) => Ok(capabilities),
                _ => Err(BankFailure::Interrupted("unexpected response to a capabilities request".into())),
            }
        };
        self.capabilities.get(ask).await
    }

    /// The backend's capabilities if they are known already: no helper needed.
    pub fn known_capabilities(&self) -> Option<Capabilities> {
        self.capabilities.known()
    }

    /// Runs a login setup step (see [`SetupRequest`]).
    pub async fn setup(self: &Rc<Self>, request: SetupRequest) -> Result<SetupResponse, BankFailure> {
        setup_response(self.run(Request::Setup(request)).await)
    }

    /// Looks `bank_code` up in the backend's bank directory of `country` (an
    /// ISO 3166 alpha-2 code); `None` if the bank isn't in it. Each bank is
    /// looked up once per app run.
    pub async fn lookup_bank(
        self: &Rc<Self>,
        country: String,
        bank_code: String,
    ) -> Result<Option<BankDirectoryEntry>, BankFailure> {
        let key = (country.to_ascii_lowercase(), bank_code);
        if let Some(entry) = self.bank_lookups.borrow().get(&key) {
            return Ok(entry.clone());
        }
        let request = SetupRequest::LookupBank { country: key.0.clone(), bank_code: key.1.clone() };
        match self.setup(request).await? {
            SetupResponse::Bank(entry) => {
                self.bank_lookups.borrow_mut().insert(key, entry.clone());
                Ok(entry)
            }
            _ => Err(BankFailure::Interrupted("unexpected response to a bank lookup".into())),
        }
    }

    /// Runs a setup step for a login that has no bank connection yet, its
    /// PIN (or a plugin login's secret) handled with `storage` (the setup
    /// assistant's "Remember PIN") by the rules of the request's own kind of
    /// login ([`PinKeeper::for_setup`]); returns the storage with the step's
    /// changes. `name` is what the connection is going to be called, for the
    /// PIN dialog.
    pub async fn setup_with_pin(
        self: &Rc<Self>,
        request: SetupRequest,
        storage: PinStorage,
        name: Option<String>,
    ) -> (Result<SetupResponse, BankFailure>, PinStorage) {
        let request = Request::Setup(request);
        let keeper = self.app.with_database(|database| PinKeeper::for_setup(database, &request, storage.clone()));
        let Some(keeper) = keeper.flatten() else {
            // No login named, or locked (the request then fails as such).
            return (setup_response(self.run(request).await), storage);
        };
        let target = PinTarget { keeper, connection_id: None };
        let (result, target) = run_with_pin(self, request, Some((target, name)), Hooks::default()).await;
        // The keeper passed in always comes back; should it not, nothing is
        // remembered (fail closed).
        let storage = target.map_or(PinStorage::Off, |target| target.keeper.storage().clone());
        (setup_response(result), storage)
    }

    /// Runs `request` in a new helper process and returns its response. The
    /// PIN of the request's bank connection is handled as the user chose for
    /// it (see [`PinKeeper::for_request`]). An order is refused
    /// ([`BankFailure::UnrecordedOrder`]): only [`Self::run_recording`]
    /// sends one.
    ///
    /// Run the returned future to its end. Dropped before, it stops the
    /// operation at once: its helper is killed, its questions and progress
    /// close, and the service is free again; what the operation would still
    /// have stored is lost.
    pub async fn run(self: &Rc<Self>, request: Request) -> Result<Response, BankFailure> {
        run_with_pin(self, request, None, Hooks::default()).await.0
    }

    /// Runs `request` like [`Self::run`]; `recorder` records what its outcome
    /// means in the same change of the database as the backend's state and
    /// report (see [`OutcomeRecorder`]). It is not called if the request ends without
    /// a response (it never started, or the helper was lost).
    ///
    /// The only way to send an order: `_session` makes the end of the desktop
    /// session wait for it. Never drop the returned future before it ends
    /// (see [`Self::run`]): the order's helper would be killed, and its
    /// record would stay as stored before sending (`Sending`, the outcome
    /// unknown) until the next unlock turns that into an unknown outcome.
    pub async fn run_recording(
        self: &Rc<Self>,
        request: Request,
        recorder: &dyn OutcomeRecorder,
        _session: &OrderHold,
    ) -> Result<Response, BankFailure> {
        run_with_pin(self, request, None, Hooks { outcome: Some(recorder), ..Hooks::default() }).await.0
    }

    /// [`Self::run`] for a fetch: its progress names its steps as `steps`
    /// say, and the documents it hands over at its checkpoints go to
    /// `documents` (a request that brings documents needs it).
    pub async fn fetch(
        self: &Rc<Self>,
        request: Request,
        steps: &StepNames,
        documents: Option<&dyn DocumentStore>,
    ) -> Fetched {
        let user = Cell::new(UserPart::default());
        let hooks = Hooks { documents, steps: Some(steps), user: Some(&user), ..Hooks::default() };
        let response = run_with_pin(self, request, None, hooks).await.0;
        let UserPart { pin_declined, cancelled } = user.get();
        Fetched { response, pin_declined, cancelled }
    }
}

/// What [`BankService::fetch`] brought.
#[derive(Debug)]
pub struct Fetched {
    pub response: Result<Response, BankFailure>,
    /// The user declined a PIN prompt of the operation (cancelled it, or
    /// let it go unanswered), which ended the operation. Not a Cancel of
    /// another question, nor of the whole series.
    pub pin_declined: bool,
    /// The user cancelled, by the app's own record: a question other than
    /// the PIN, or the operation from its progress dialog. Whatever the
    /// helper reports, nothing more of a series should run.
    pub cancelled: bool,
}

/// What the user was asked in an operation and how they ended it, as the app
/// saw it.
#[derive(Debug, Clone, Copy, Default)]
struct UserPart {
    pin_declined: bool,
    cancelled: bool,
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
    ClientInfo { product_version: kontofux_core::fints::product_version(crate::VERSION) }
}

/// Where the documents a request hands over at its checkpoints go
/// (electronic statements): the app stores them durably before it
/// answers the checkpoint, and only then may the backend acknowledge them
/// to the bank.
pub trait DocumentStore {
    /// Stores `documents` (by the index of the request's account they
    /// belong to); `true` once every one is kept or was known already.
    fn store(&self, documents: Vec<(u32, Statement)>) -> Pin<Box<dyn Future<Output = bool> + '_>>;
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
    service: &Rc<BankService>,
    request: Request,
    setup: Option<(PinTarget, Option<String>)>,
    hooks: Hooks<'_>,
) -> (Result<Response, BankFailure>, Option<PinTarget>) {
    let (setup_pin, setup_name) = setup.map_or((None, None), |(target, name)| (Some(target), name));
    // Only `run_recording` sends an order: its outcome must be recorded with
    // the backend's state, and the end of the desktop session wait for it.
    if request.sends_order() && hooks.outcome.is_none() {
        log::error!("An order must be sent with its outcome recorder; it was not sent");
        return (Err(BankFailure::UnrecordedOrder), setup_pin);
    }
    // A request the protocol refuses never reaches a helper (its frame
    // can't be encoded), so no answer would ever come: fail at once,
    // before anything starts.
    if let Err(problem) = request.validate() {
        log::error!("A bank request that breaks the protocol was not sent: {problem}");
        return (Err(BankFailure::InvalidRequest(problem.to_string())), setup_pin);
    }
    let app = &service.app;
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
    // A plugin's request goes through the plugin gate to the plugin host,
    // never to the bank helper.
    let plugin = match PluginTarget::of_request(&request) {
        Some(target) => match prepare_plugin(service, &request, &target).await {
            Ok(run) => Some(run),
            Err(failure) => return (Err(failure), setup_pin),
        },
        None => None,
    };
    let mode = match &plugin {
        Some(run) => HelperMode::Plugin { backend: run.code.plugin.backend_id(), demo: run.dev_mode },
        None => {
            let ca = demo_bank_ca(std::env::var_os(DEMO_BANK_CA_ENV_VAR));
            let backend = request.connection().and_then(|connection| {
                let session = app.session();
                session.as_ref().and_then(|session| stored_backend(&session.database, connection).cloned())
            });
            match helper_mode(&request, backend.as_ref(), crate::dev_mode::is_dev_mode(), ca) {
                Ok(mode) => mode,
                Err(failure) => return (Err(failure), setup_pin),
            }
        }
    };

    let name = setup_name.or_else(|| {
        let connection = request.connection()?;
        app.session().as_ref().and_then(|session| connection_name(&session.database, connection))
    });
    // A plugin's session asks only in a plugin's words, whatever the
    // request names (a new login has no connection yet): never for an
    // online banking PIN.
    let pin_context = match &plugin {
        Some(run) => Some(PinContext::of_plugin(&run.code.plugin, name.as_deref())),
        None => request.connection_kind().map(|kind| PinContext::of_kind(kind, name.as_deref())),
    };
    // A website plugin's sign-in fills in the connection's user name.
    let sign_in_context = plugin
        .as_ref()
        .and(request.connection_kind())
        .and_then(|kind| kind.plugin())
        .map(|login| SignInContext { settings: login.settings.clone(), name: name.clone() });
    let plugin_name = plugin.as_ref().map(|run| run.launch.bundle.manifest.name.clone());
    let active = match Active::start(service, &request, pin_context, mode, plugin, sign_in_context) {
        Ok(active) => active,
        Err(detail) => return (Err(BankFailure::Unavailable(detail)), setup_pin),
    };
    active.pin.replace(setup_pin);
    service.active.replace(Some(Rc::clone(&active)));
    // Keeps the database unlocked while the operation runs, and ends it
    // also if this future is dropped first.
    let mut running = Running { service, active: Rc::clone(&active), hold: Some(app.hold_unlocked()), over: false };
    let result = drive(service, &active, request, hooks).await;
    // Switched off while it ran: whatever ended it, that is why.
    let result = match (result, active.switched_off.borrow().clone()) {
        (Err(_), Some(failure)) => Err(failure),
        (result, _) => result,
    };
    active.close_dialogs();
    if let Some(user) = hooks.user {
        let cancelled = active.user_cancelled.get() || (active.cancel_requested.get() && !active.timed_out.get());
        user.set(UserPart { pin_declined: active.pin_declined.get(), cancelled });
    }
    // The series' progress, which stays open, must not cover these notices.
    let series = active.display.as_ref().filter(|_| active.shares_progress());
    let pin = active.pin.take();
    if pin.as_ref().is_some_and(|pin| pin.keeper.rejection_untold()) {
        show_stored_pin_rejected(service, series);
    }
    show_bank_messages(service, &active.bank_messages.take(), series);
    if let Some(plugin) = plugin_name.filter(|_| active.page_changed.get()) {
        show_notice(service, BankNotice::SignInPageChanged { plugin }, series);
    }
    active.shut_down().await;
    running.over = true;
    drop(running);
    if let Err(failure) = &result {
        log::warn!("Bank operation failed: {failure}");
    }
    (result, pin)
}

/// Whether the gate's verdict without any bundle (`verdict`) leaves only
/// the bundle to look for: every other reason stops the request before a
/// file is read, so a plugin that is off is fully off.
fn only_the_bundle_left(verdict: Result<PluginLaunch, BankFailure>) -> Result<(), BankFailure> {
    match verdict {
        Err(BankFailure::PluginMissing) => Ok(()),
        Err(failure) => Err(failure),
        // Without bundles the gate can't pass; should it, nothing runs.
        Ok(_) => Err(BankFailure::PluginMissing),
    }
}

/// A plugin's operation the gate let run: what its host is sent, and what
/// the approval lets it ask.
struct PluginRun {
    code: PluginCode,
    /// What the gate let run: the approval's permissions (never the
    /// bundle's or the plugin's) bound its prompts ([`prompt_permitted`]).
    launch: PluginLaunch,
    dev_mode: bool,
}

/// The plugin gate for `request` of the plugin `target` (see
/// [`crate::plugins::gate()`]), and the approved plugin's code. Fails
/// before any process starts. Every check that needs no file runs first,
/// so a plugin that is off (or "Allow Plugins") isn't even looked for on
/// disk; the bundles are read on a worker thread, and the gate runs again
/// on the database as it is once they are, so an approval changed in the
/// meantime counts.
async fn prepare_plugin(
    service: &BankService,
    request: &Request,
    target: &PluginTarget,
) -> Result<PluginRun, BankFailure> {
    let app = &service.app;
    let dev_mode = crate::dev_mode::is_dev_mode();
    let roots = TrustRoots::built_in();
    let host = service.plugin_host.as_ref().map(|(host, _)| host.clone());
    let gate_with = |installed: &[VerifiedPlugin]| -> Result<PluginLaunch, BankFailure> {
        let session = app.session();
        let session = session.as_ref().ok_or(BankFailure::Locked)?;
        let context =
            GateContext { host: host.as_deref(), dev_mode, database: &session.database, installed, roots: &roots };
        gate(request, target, &context)
    };
    only_the_bundle_left(gate_with(&[]))?;
    let registry =
        app.session().as_ref().map(|session| session.database.plugins().clone()).ok_or(BankFailure::Locked)?;
    let directories = app.dirs().plugin_dirs();
    let listed = worker::run("plugin-catalog", move || {
        let context = ReadContext { roots: &TrustRoots::built_in(), registry: &registry, dev_mode };
        discover(&directories.list(), &context)
    })
    .await
    .map_err(|_| BankFailure::PluginMissing)?;
    let installed: Vec<VerifiedPlugin> = listed
        .into_iter()
        .filter_map(|listed| match listed {
            Listed::Plugin(plugin) => Some(*plugin),
            _ => None,
        })
        .collect();
    let launch = gate_with(&installed)?;
    let (bundle, approved) = (launch.bundle.clone(), launch.approval.bundle_hash);
    let code = worker::run("plugin-code", move || load_code(&bundle, &approved))
        .await
        .map_err(|_| BankFailure::PluginMissing)?;
    let code = code.map_err(|error| match error {
        CodeError::NotApproved => BankFailure::PluginNeedsApproval,
        CodeError::Unreadable(problem) => {
            log::warn!("Can't read the approved plugin {}: {problem:?}", launch.approval.plugin);
            BankFailure::PluginMissing
        }
    })?;
    // The database may have changed while the code was read.
    let again = gate_with(&installed)?;
    if again.approval != launch.approval || again.bundle != launch.bundle {
        return Err(BankFailure::PluginNeedsApproval);
    }
    Ok(PluginRun { code: plugin_code(&launch, code), launch, dev_mode })
}

/// The running operation, from the start of its helper to the end of
/// [`run_with_pin`]: when dropped, the service is free again and the
/// database may lock. If the operation's future was dropped before the
/// operation was over, its helper is killed and its questions and progress
/// are closed first; nothing more of it is stored. An order's record then
/// stays as it was stored before the order was sent (`Sending`: the outcome
/// is unknown); its outcome recorder belongs to the dropped caller, and the
/// database is changed only from the UI thread's loop, never from a
/// destructor.
struct Running<'s> {
    service: &'s BankService,
    active: Rc<Active>,
    hold: Option<UnlockHold>,
    /// The operation ended normally: its helper has exited.
    over: bool,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if !self.over {
            log::warn!("A bank operation was dropped before it ended; stopping its helper");
            self.active.close_dialogs();
            self.active.kill();
        }
        let service = self.service;
        service.active.take();
        // A lock that waited for the operation is tried once this returned.
        drop(self.hold.take());
        service.notify_idle();
        service.shell.operation_finished();
    }
}

/// Tells the user, without alarm, that online banking runs with reduced
/// protection on this system (see the troubleshooting information).
fn tell_reduced_protection(service: &BankService) {
    // A passing message: nothing waits for it.
    drop(service.shell.tell(BankNotice::ReducedProtection));
}

/// Shows the bank's messages of an operation, if it sent any; `series` is
/// the progress of the series it belongs to, kept from covering them.
fn show_bank_messages(service: &BankService, messages: &[BankMessage], series: Option<&Rc<ProgressDisplay>>) {
    if messages.is_empty() {
        return;
    }
    show_notice(service, BankNotice::BankMessages(messages.to_vec()), series);
}

/// Tells the user that the bank rejected a stored PIN, which is deleted
/// (see [`show_bank_messages`] for `series`).
fn show_stored_pin_rejected(service: &BankService, series: Option<&Rc<ProgressDisplay>>) {
    show_notice(service, BankNotice::StoredPinRejected, series);
}

/// Shows `notice` once an operation is over; the progress of its series
/// (`series`), if any, waits until it is closed.
fn show_notice(service: &BankService, notice: BankNotice, series: Option<&Rc<ProgressDisplay>>) {
    let hold = series.map(|series| series.hold());
    let closed = service.shell.tell(notice);
    if let Some(hold) = hold {
        service.app.host().spawn(Box::pin(async move {
            closed.await;
            drop(hold);
        }));
    }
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

/// One running helper process and the operation in it.
struct Active {
    process: Box<dyn HelperProcess>,
    /// How the helper was started.
    mode: HelperMode,
    stdout: Output,
    stdin: Input,
    session: RefCell<ClientSession>,
    /// The operation may be stopped without asking the user.
    stop_silently: bool,
    /// The operation sends an order (see [`Request::sends_order`]).
    sends_order: bool,
    /// The order it sends, as the app built the request: what the TAN,
    /// approval and payee dialogs restate.
    order: Option<OrderContext>,
    /// The list the backend reads before it sends the order
    /// ([`kontofux_banking::OrderRequest::compared_list`]): only of this one
    /// does it count that it says it is reading it.
    compared_list: Option<Progress>,
    /// Where an operation that sends an order is ([`order_step`]); `None`
    /// before its first step.
    order_step: Cell<Option<Progress>>,
    /// Whose PIN its PIN dialogs ask for: its connection, as the app knows
    /// it.
    pin_context: Option<PinContext>,
    /// What the approved plugin it runs may do, if it runs one: a prompt of
    /// a kind it may not ask ends the session ([`prompt_permitted`]).
    plugin: Option<PluginPermissions>,
    /// The plugin to send the plugin host after the handshake, until sent.
    plugin_code: RefCell<Option<PluginCode>>,
    /// What the gate let run, checked again right before the plugin and its
    /// request are sent ([`still_approved`]).
    plugin_launch: Option<PluginLaunch>,
    /// Its plugin was switched off while it ran: how it fails (see
    /// [`BankService::stop_plugin_operation`]).
    switched_off: RefCell<Option<BankFailure>>,
    cancel_requested: Cell<bool>,
    /// It was a quick local query and was stopped for taking far too long.
    timed_out: Cell<bool>,
    /// The operation is over; no more dialogs.
    finished: Cell<bool>,
    /// The questions the shell asks now, to withdraw them when they
    /// become moot.
    asking: RefCell<HashSet<PromptId>>,
    /// The remembered-PIN handling of the operation's login, if any.
    pin: RefCell<Option<PinTarget>>,
    /// The bank's messages to the user, shown when the operation is over.
    bank_messages: RefCell<Vec<BankMessage>>,
    /// What the steps the operation reports are called.
    steps: RefCell<StepNames>,
    /// What the operation is doing now, as the last step it reported is
    /// called: what its questions are for.
    step: RefCell<Option<String>>,
    /// The user declined a PIN prompt (see [`Fetched::pin_declined`]).
    pin_declined: Cell<bool>,
    /// The user cancelled a question other than the PIN.
    user_cancelled: Cell<bool>,
    /// What a website plugin's sign-in needs of the connection; `None`
    /// for other operations.
    sign_in_context: Option<SignInContext>,
    /// The sign-in window, while it is open.
    sign_in_window: RefCell<Option<OpenWindow>>,
    /// Starts it.
    window_launcher: Rc<dyn WindowLauncher>,
    /// The sign-in page lacked a field the plugin declares (told once the
    /// operation is over).
    page_changed: Cell<bool>,
    /// The day the consent behind the login ends, as an account service's
    /// plugin last said in this operation.
    consent_until: Cell<Option<Date>>,
    /// Where its progress shows: its own dialog or its series' (see
    /// [`Active::shares_progress`]); `None` when the caller's own view
    /// shows it.
    display: Option<Rc<ProgressDisplay>>,
    /// The series this operation belongs to, if any: its dialog (not this
    /// operation's) or the caller's own view shows the progress.
    scope: Option<Rc<ScopeState>>,
    app: App,
    shell: Rc<dyn BankShell>,
    /// Keeps the application running until the helper is gone.
    _hold: KeepAlive,
}

/// Whether a quick local query reaching its deadline is stopped as hung:
/// not once it ended, and not when the user cancelled it already (it is
/// then reported as cancelled, not as "not responding").
fn stops_at_deadline(finished: bool, cancel_requested: bool) -> bool {
    !finished && !cancel_requested
}

impl Active {
    fn start(
        service: &Rc<BankService>,
        request: &Request,
        pin_context: Option<PinContext>,
        mode: HelperMode,
        plugin: Option<PluginRun>,
        sign_in_context: Option<SignInContext>,
    ) -> Result<Rc<Self>, String> {
        let args = helper_arguments(request, &mode);
        let (started, session) = match &plugin {
            None => (service.launcher.start(args, helper_environment(std::env::vars_os()))?, ClientSession::new()),
            Some(run) => {
                let (_, launcher) = service.plugin_host.as_ref().ok_or("this build has no plugin host")?;
                let environment = plugin_host_environment(std::env::vars_os(), run.dev_mode);
                (launcher.start(args, environment)?, ClientSession::for_plugin(run.code.loaded()))
            }
        };
        let (plugin, plugin_code, plugin_launch) = match plugin {
            Some(run) => (Some(run.launch.approval.permissions.clone()), Some(run.code), Some(run.launch)),
            None => (None, None, None),
        };
        forward_log(service.app.host_rc(), started.log, "kontofux::bank_helper");

        // An order shows its own dialog, with its own cancel warning, and
        // its outcome never depends on another operation's Cancel.
        let scope = if request.sends_order() { None } else { service.scope.borrow().clone() };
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
                let cancel = ProgressCancel { service: Rc::downgrade(service), series: None };
                Some(ProgressDisplay::new(&*service.shell, warning, cancel))
            }
        };
        if let (Some(display), Some((status, reason))) = (&display, instant_transfer_status(request)) {
            display.set_status(Some(status));
            display.set_subtitle(Some(reason));
        }
        let active = Rc::new(Self {
            process: started.process,
            mode,
            stdout: started.output,
            stdin: started.input,
            session: RefCell::new(session),
            stop_silently: request.is_interruptible_without_asking(),
            sends_order: request.sends_order(),
            order: OrderContext::of(request, |id| {
                service.app.with_database(|database| database.payment_order(id).cloned()).flatten()
            }),
            compared_list: match request {
                Request::SubmitOrder { order, .. } => order.compared_list(),
                _ => None,
            },
            order_step: Cell::new(None),
            pin_context,
            plugin,
            plugin_code: RefCell::new(plugin_code),
            plugin_launch,
            switched_off: RefCell::default(),
            cancel_requested: Cell::new(false),
            timed_out: Cell::new(false),
            finished: Cell::new(false),
            asking: RefCell::default(),
            pin: RefCell::default(),
            bank_messages: RefCell::default(),
            steps: RefCell::new(match request {
                Request::SubmitOrder { order, .. } => StepNames::of_order(order),
                _ => StepNames::default(),
            }),
            step: RefCell::default(),
            pin_declined: Cell::new(false),
            user_cancelled: Cell::new(false),
            sign_in_context,
            sign_in_window: RefCell::default(),
            window_launcher: Rc::clone(&service.window_launcher.borrow()),
            page_changed: Cell::new(false),
            consent_until: Cell::new(None),
            display,
            scope,
            app: service.app.clone(),
            shell: Rc::clone(&service.shell),
            _hold: service.app.host().keep_alive(),
        });
        let delay = if active.stop_silently { SILENT_PROGRESS_DELAY } else { PROGRESS_DELAY };
        let weak = Rc::downgrade(&active);
        service.app.host().call_later(
            delay,
            Box::new(move || {
                if let Some(active) = weak.upgrade() {
                    active.make_progress_due();
                }
            }),
        );
        if active.stop_silently {
            // Nothing sent to the bank, so nothing whose outcome stopping
            // could leave unknown.
            let weak = Rc::downgrade(&active);
            service.app.host().call_later(
                SILENT_DEADLINE,
                Box::new(move || {
                    let stop =
                        |active: &Rc<Active>| stops_at_deadline(active.finished.get(), active.cancel_requested.get());
                    if let Some(active) = weak.upgrade().filter(stop) {
                        log::warn!("The bank helper did not answer a quick query in time; stopping it");
                        active.timed_out.set(true);
                        active.cancel();
                    }
                }),
            );
        }
        Ok(active)
    }

    fn send(&self, message: &ClientMessage) {
        match framing::encode_message(message) {
            Ok(frame) => self.stdin.send(frame),
            Err(e) => log::error!("Can't send a message to the bank helper: {e}"),
        }
    }

    fn cancel(self: &Rc<Self>) {
        if self.cancel_requested.replace(true) {
            return;
        }
        log::info!("Cancelling the bank operation");
        if let Some(display) = &self.display {
            display.set_cancelling();
        }
        let message = self.session.borrow().cancel();
        match message {
            Some(message) => self.send(&message),
            // Not running a request (yet): nothing to wait for.
            None => self.kill(),
        }
        let weak = Rc::downgrade(self);
        self.app.host().call_later(
            CANCEL_GRACE,
            Box::new(move || {
                if let Some(active) = weak.upgrade() {
                    if !active.process.has_ended() {
                        log::warn!("The bank helper did not stop in time; terminating it");
                        active.kill();
                    }
                }
            }),
        );
    }

    /// Its plugin was switched off: the host is killed at once (nothing
    /// more reaches it), no further request is admitted, and the operation
    /// fails with `failure`.
    fn switch_off(&self, failure: BankFailure) {
        self.switched_off.replace(Some(failure));
        self.cancel_requested.set(true);
        self.kill();
    }

    fn kill(&self) {
        if let Err(e) = self.process.kill() {
            log::warn!("Could not stop the bank helper: {e}");
        }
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
        if let Event::ConsentExpires { until } = event {
            self.consent_until.set(Some(*until));
            return;
        }
        if let Event::BankMessage { subject, text } = event {
            let message = BankMessage { subject: subject.clone(), text: text.clone() };
            keep_bank_message(&mut self.bank_messages.borrow_mut(), message);
            return;
        }
        if let Event::Progress(step) = event {
            let mut step = *step;
            if self.sends_order {
                step = order_step(self.order_step.get(), step, self.compared_list);
                self.order_step.set(Some(step));
            }
            // A step the request doesn't have leaves the last one shown.
            let Some(name) = self.steps.borrow().of(step).map(str::to_owned) else { return };
            if let Some(display) = &self.display {
                display.set_status(Some(name.clone()));
            }
            self.step.replace(Some(name));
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
            display.apply(event);
        }
        if let Some(Presenter::Inline(inline)) = self.scope.as_ref().map(|scope| &scope.presenter) {
            inline.apply(event);
        }
    }

    /// For a plugin's operation whose approval no longer keeps the secret
    /// it started with (an approved update changed it, which deleted the
    /// remembered ones; or it was forgotten): drops the operation's secret
    /// handling, so nothing is answered from it or stored any more.
    fn drop_stale_secret(&self) {
        let Some(launch) = &self.plugin_launch else { return };
        let started = &launch.approval;
        let fits = self.app.with_database(|database| {
            database.plugins().approval(&started.plugin).is_some_and(|approval| {
                approval.signer == started.signer && approval.permissions.credentials == started.permissions.credentials
            })
        });
        if fits != Some(true) && self.pin.borrow_mut().take().is_some() {
            log::info!("The plugin's approval changed during its operation: its secret is neither used nor stored");
        }
    }

    /// Stores the PIN keeper's changes in the connection and saves.
    fn apply_pin_changes(&self) {
        self.drop_stale_secret();
        let mut pin = self.pin.borrow_mut();
        let Some(pin) = pin.as_mut() else { return };
        let Some(connection_id) = pin.connection_id else {
            // A login being set up: the keeper's own storage is the state.
            pin.keeper.take_changes();
            return;
        };
        // Saved only if it changed something.
        self.app.try_mutate(Change::Hidden, |database| {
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
        self.drop_stale_secret();
        if let Prompt::SignIn(asked) = &prompt {
            self.sign_in(id, asked.login.clone());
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
        // The user's turn from now on, before the question is shown: no
        // progress may be presented on top of it meanwhile.
        if let Some(display) = &self.display {
            display.begin_turn(UserTurn::Prompt(id));
        }
        let weak = Rc::downgrade(self);
        let before_order = BeforeOrder::asked_by(&prompt, self.order_step.get());
        let order = self.order.clone().filter(|_| before_order.is_none());
        let pin_context = self.pin_context.clone();
        let step = self.step.borrow().clone();
        // The address is the approval's: the plugin only names which page.
        let link = match &prompt {
            Prompt::OpenLink(asked) => {
                let address = self.plugin.as_ref().and_then(|permissions| link_address(permissions, asked.link));
                let Some(address) = address else {
                    self.end_turn(id);
                    self.answer(id, Answer::Cancel);
                    return;
                };
                Some(address.to_owned())
            }
            _ => None,
        };
        let shell = Rc::clone(&self.shell);
        self.app.host().spawn(Box::pin(async move {
            // The operation may have ended (or the prompt expired) before
            // this first ran; then there is nothing to ask. From here to
            // the question being shown nothing else can run.
            let Some(active) = weak.upgrade() else {
                return;
            };
            // A helper that ended right after asking never closed the prompt.
            let open = active.session.borrow().is_prompt_open(id);
            if !open || active.finished.get() {
                active.end_turn(id);
                return;
            }
            active.asking.borrow_mut().insert(id);
            drop(active);
            // "Remember PIN" goes with a PIN prompt only.
            let remember = offer.filter(|_| matches!(prompt, Prompt::Secret(_)));
            let question =
                Question { prompt: prompt.clone(), order, before_order, pin: pin_context, remember, step, link };
            let reply = shell.ask(id, question).await;
            if let Some(active) = weak.upgrade() {
                if remember.is_some() {
                    if let Some(pin) = active.pin.borrow_mut().as_mut() {
                        pin.keeper.on_answer(&prompt, &reply.answer, reply.remember);
                    }
                    active.apply_pin_changes();
                }
                let declined = matches!(reply.answer, Answer::Cancel);
                // Not withdrawn first: the user's own answer.
                let asked = active.asking.borrow_mut().remove(&id);
                match prompt {
                    Prompt::Secret(_) if declined => active.pin_declined.set(true),
                    _ if declined && asked => active.user_cancelled.set(true),
                    _ => {}
                }
                // Answered: waiting on the bank again.
                active.end_turn(id);
                active.answer(id, reply.answer);
            }
        }));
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
        self.close_sign_in(Some(id));
        let asked = self.asking.borrow_mut().remove(&id);
        if asked {
            self.shell.withdraw(id);
        }
        self.end_turn(id);
    }

    /// Ends the operation's questions and progress; only the first call
    /// does anything.
    fn close_dialogs(&self) {
        if self.finished.replace(true) {
            return;
        }
        self.close_sign_in(None);
        let asked: Vec<_> = self.asking.borrow_mut().drain().collect();
        for id in asked {
            self.shell.withdraw(id);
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
        self.stdin.close();
        if with_timeout(self.app.host(), EXIT_TIMEOUT, self.process.wait()).await.is_err() {
            log::warn!("The bank helper did not exit; terminating it");
            self.kill();
            self.process.wait().await;
        }
        // Not when killed (no exit code then).
        if let Some(code) = self.process.exit_code().filter(|&code| code != 0) {
            log::warn!("The bank helper exited with status {code}");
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
    service: &BankService,
    active: &Rc<Active>,
    request: Request,
    hooks: Hooks<'_>,
) -> Result<Response, BankFailure> {
    let app = &service.app;
    let backend = handshake(service, active).await?;
    if !runs_expected_backend(&active.mode, &backend) {
        return Err(BankFailure::Unavailable(format!(
            "the bank helper runs backend {backend}, not the one it was started for"
        )));
    }
    admit(app, active, &backend, &request)?;
    if let Some(steps) = hooks.steps {
        active.steps.replace(steps.clone());
    }
    let (state, settled) = login_data(app, &backend, &request)?;
    let context = RequestContext::of(backend, &request).for_plugin(active.plugin.as_ref(), &request);
    if active.pin.borrow().is_none() {
        let session = app.session();
        let found =
            session.as_ref().and_then(|session| PinKeeper::for_request(&session.database, &context.backend, &request));
        if let Some((connection_id, keeper)) = found {
            active.pin.replace(Some(PinTarget { keeper, connection_id: Some(connection_id) }));
        }
    }
    // The handshake may have taken a while: the plugin must still be
    // allowed, approved as it was and switched on.
    check_still_approved(app, active)?;
    let start = active.session.borrow_mut().start(request, state, settled, client_info()).map_err(|e| match e {
        ClientError::WrongBackend | ClientError::WrongLogin => BankFailure::StateMismatch(e.to_string()),
        e => BankFailure::Interrupted(e.to_string()),
    })?;
    // Checked like the request above, with its state: a request that
    // can't be sent fails now instead of waiting for an answer.
    let frame = framing::encode_message(&start).map_err(|e| BankFailure::InvalidRequest(e.to_string()))?;
    active.stdin.send(frame);
    serve(service, active, &context, hooks).await
}

/// What a caller adds to a request: where the documents it hands over go,
/// what its steps are called, and what its outcome changes in the database.
/// That change is made with
/// the backend's state and report, in one change of the database, so one
/// save holds them all (docs/architecture.md, "Payments").
#[derive(Clone, Copy, Default)]
struct Hooks<'a> {
    documents: Option<&'a dyn DocumentStore>,
    outcome: Option<&'a dyn OutcomeRecorder>,
    /// What the steps the request reports are called.
    steps: Option<&'a StepNames>,
    /// Set when the operation is over: how the user ended it, if they did.
    user: Option<&'a Cell<UserPart>>,
}

/// Records what a request's outcome means in the database: in the same
/// change as the backend's state and report, so one save holds them all
/// (see [`BankService::run_recording`]).
pub trait OutcomeRecorder {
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
    /// It fetches the linked accounts of an existing login of an account
    /// service's plugin, which says when their consent ends soon (see
    /// [`consent_report`]). Refreshing the accounts doesn't count: it lists
    /// every account, linked or not.
    reads_consent: bool,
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
        Self { backend, login, new_login: request.state_login() == StateLogin::New, in_flight, reads_consent: false }
    }

    /// The same for a request run by a plugin with `permissions`.
    fn for_plugin(mut self, permissions: Option<&PluginPermissions>, request: &Request) -> Self {
        let reads = matches!(request, Request::FetchAccountData { .. });
        self.reads_consent =
            reads && self.login.is_some() && permissions.is_some_and(|p| p.kind == PluginKind::Aggregator);
        self
    }
}

/// What a finished request says about the consent behind its login: what
/// the plugin said (or that it said nothing), if it read the login of an
/// account service and succeeded.
fn consent_report(reads_consent: bool, succeeded: bool, said: Option<Date>) -> ConsentReport {
    if reads_consent && succeeded {
        ConsentReport::Read(said)
    } else {
        ConsentReport::Unsaid
    }
}

/// The handshake with the helper up to its `Ready`: the backend it runs,
/// once its sandbox is good enough.
async fn handshake(service: &BankService, active: &Rc<Active>) -> Result<BackendId, BankFailure> {
    let unavailable = |detail: String| BankFailure::Unavailable(detail);
    active.stdin.send(framing::frame_bytes(&ClientSession::handshake()).map_err(|e| unavailable(e.to_string()))?);
    let host = service.app.host();
    let reply = with_timeout(host, STARTUP_TIMEOUT, read_frame(&active.stdout))
        .await
        .map_err(|_| unavailable("no handshake from the bank helper".into()))?
        .map_err(|e| unavailable(format!("no handshake from the bank helper: {e}")))?;
    active.session.borrow_mut().receive_handshake(&reply).map_err(|e| unavailable(e.to_string()))?;
    // A plugin host gets its plugin first, if its approval still holds.
    let code = active.plugin_code.borrow_mut().take();
    if let Some(code) = code {
        check_still_approved(&service.app, active)?;
        let load = active.session.borrow_mut().load_plugin(code).map_err(|e| unavailable(e.to_string()))?;
        active.send(&load);
    }
    let ready = with_timeout(host, STARTUP_TIMEOUT, read_message(&active.stdout))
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
    match service.note_sandbox(&sandbox) {
        SandboxVerdict::Run => {}
        SandboxVerdict::RunAndTell => tell_reduced_protection(service),
        SandboxVerdict::Refuse => return Err(BankFailure::NoSandbox),
    }
    Ok(backend)
}

/// For a plugin's operation: whether its approval still holds
/// ([`still_approved`]); nothing for the bank helper's.
fn check_still_approved(app: &App, active: &Active) -> Result<(), BankFailure> {
    let Some(launch) = &active.plugin_launch else { return Ok(()) };
    let session = app.session();
    let session = session.as_ref().ok_or(BankFailure::Locked)?;
    still_approved(&session.database, launch, &TrustRoots::built_in())
}

/// Whether `request` may go to the helper of `backend`: not once the user
/// cancelled, and only for a connection of that backend.
fn admit(app: &App, active: &Active, backend: &BackendId, request: &Request) -> Result<(), BankFailure> {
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
    app: &App,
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
    service: &BankService,
    active: &Rc<Active>,
    context: &RequestContext,
    hooks: Hooks<'_>,
) -> Result<Response, BankFailure> {
    let app = &service.app;
    loop {
        let message = read_message(&active.stdout).await.map_err(|e| active.failure(e.to_string()))?;
        let event = active.session.borrow_mut().receive(message);
        match event.map_err(|e| active.failure(e.to_string()))? {
            ClientEvent::Event(event) => active.on_event(&event),
            ClientEvent::Prompt { id, prompt } => {
                // A plugin asks only what its approved kind and secret allow
                // (the plugin host refuses the rest too).
                if active.plugin.as_ref().is_some_and(|permissions| !prompt_permitted(permissions, &prompt)) {
                    return Err(active.failure("a prompt the plugin may not ask".into()));
                }
                active.on_prompt(id, prompt)
            }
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
                let consent = consent_report(context.reads_consent, outcome.is_ok(), active.consent_until.get());
                let outcome = finish(service, context, outcome, (state, report, consent), hooks.outcome);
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
    app: &App,
    state: Option<BackendState>,
    statements: Vec<(u32, Statement)>,
    new_login: bool,
    documents: Option<&dyn DocumentStore>,
) -> bool {
    let kept = match (statements.is_empty(), documents) {
        (true, _) => true,
        (false, Some(documents)) => documents.store(statements).await,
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
    let saved = app.flush().await;
    if !saved {
        log::warn!("A bank operation's checkpoint could not be saved; the backend does not go on");
    }
    saved && kept
}

/// Applies what a request returned, with what `recorder` makes of its
/// outcome, in one change of the database; the outcome as it stands then.
fn finish(
    service: &BankService,
    context: &RequestContext,
    outcome: Result<Response, BankError>,
    (state, report, consent): (Option<BackendState>, Option<LoginReport>, ConsentReport),
    recorder: Option<&dyn OutcomeRecorder>,
) -> Result<Response, BankError> {
    if state.is_none() && report.is_none() && consent == ConsentReport::Unsaid && recorder.is_none() {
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
        consent,
    };
    let app = &service.app;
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
    app.hurry_save();
    if applied.state == Some(StateStored::LoginInUse) {
        log::error!("The backend state of a new login would replace a login in use; it is not stored");
    }
    if let Some(reconciled) = &applied.reconciled {
        tell_reconciled(service, reconciled);
    }
    outcome
}

/// Tells the user about payment orders the backend's record settled: one
/// recorded as not executed that the bank accepted (the user may have sent
/// it again), or one whose outcome was unknown.
fn tell_reconciled(service: &BankService, reconciled: &kontofux_banking_app::orders::Reconciled) {
    let count = |orders: &[u64]| u32::try_from(orders.len()).unwrap_or(u32::MAX);
    let notice = BankNotice::PaymentsReconciled {
        executed_despite: count(&reconciled.executed_despite),
        accepted: count(&reconciled.accepted),
    };
    // Nothing waits for it.
    drop(service.shell.tell(notice));
}

/// Why [`with_timeout`] gave up.
struct TimedOut;

/// `future`'s output, or [`TimedOut`] once `delay` has passed first (a
/// timer of `host`, removed when `future` ends in time).
async fn with_timeout<T>(host: &dyn Host, delay: Duration, future: impl Future<Output = T>) -> Result<T, TimedOut> {
    let (elapse, mut elapsed) = oneshot::channel::<()>();
    let timer = host.call_later(
        delay,
        Box::new(move || {
            let _ = elapse.send(());
        }),
    );
    let mut future = std::pin::pin!(future);
    let result = poll_fn(|context| {
        if let Poll::Ready(output) = future.as_mut().poll(context) {
            return Poll::Ready(Ok(output));
        }
        // A timer the host dropped unfired counts as elapsed.
        Pin::new(&mut elapsed).poll(context).map(|_| Err(TimedOut))
    })
    .await;
    host.cancel(timer);
    result
}

/// Resolves once `host` has nothing more urgent to do.
async fn when_idle(host: &dyn Host) {
    let (idle, became_idle) = oneshot::channel::<()>();
    host.call_when_idle(Box::new(move || {
        let _ = idle.send(());
    }));
    let _ = became_idle.await;
}

// ---------------------------------------------------------------------------
// Frames over the helper's pipes
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ReadError {
    Closed,
    Io(io::Error),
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

fn truncated() -> ReadError {
    ReadError::Frame(FrameError::Io(io::ErrorKind::UnexpectedEof.into()))
}

/// Fills `buffer`; `Ok(false)` at a clean end of stream before the first
/// byte.
async fn read_exact(stream: &Output, buffer: &mut [u8]) -> Result<bool, ReadError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match stream.read(&mut buffer[filled..]).await.map_err(ReadError::Io)? {
            0 if filled == 0 => return Ok(false),
            0 => return Err(truncated()),
            read => filled += read,
        }
    }
    Ok(true)
}

/// Largest piece of a frame read at once.
const READ_CHUNK: usize = 64 << 10;

/// Reads one frame. The payload buffer grows with the data that arrives
/// (see [`framing::PayloadBuffer`]), so a helper announcing a large frame
/// can't make the app allocate it up front.
async fn read_frame(stream: &Output) -> Result<Zeroizing<Vec<u8>>, ReadError> {
    let mut header = [0u8; framing::HEADER_LEN];
    if !read_exact(stream, &mut header).await? {
        return Err(ReadError::Closed);
    }
    let mut payload = framing::PayloadBuffer::new(framing::payload_len(header).map_err(ReadError::Frame)?);
    let mut chunk = Zeroizing::new(vec![0u8; payload.remaining().min(READ_CHUNK)]);
    while !payload.is_complete() {
        let wanted = payload.remaining().min(chunk.len());
        let read = stream.read(&mut chunk[..wanted]).await.map_err(ReadError::Io)?;
        if read == 0 {
            return Err(truncated());
        }
        payload.extend(&chunk[..read]).map_err(ReadError::Frame)?;
    }
    payload.finish().ok_or_else(truncated)
}

async fn read_message(stream: &Output) -> Result<ServiceMessage, ReadError> {
    let payload = read_frame(stream).await?;
    framing::decode_message(&payload).map_err(ReadError::Frame)
}

// ---------------------------------------------------------------------------
// The helper's log
// ---------------------------------------------------------------------------

/// Passes the helper's log records (one per line on its standard error) to
/// the app's logger, under their original targets, so the app's log filter
/// applies; a record claiming one of the app's own targets is no record
/// (`parse_record`). Anything else on that channel (e.g. a dynamic loader
/// error before the helper's logger runs) is logged as a warning,
/// sanitised. At most `LineBudget` lines a second are forwarded. What
/// arrives is handled when the UI thread is idle: the log never delays the
/// protocol or the UI.
fn forward_log(host: Rc<dyn Host>, stderr: Output, source: &'static str) {
    let runs_on = Rc::clone(&host);
    runs_on.spawn(Box::pin(async move {
        let mut pending: Vec<u8> = Vec::new();
        let mut budget = LineBudget::default();
        let mut forward = |bytes: &[u8]| match budget.admit(host.now()) {
            Admission::Forward => forward_line(bytes, source),
            Admission::ForwardAfterDropping { dropped } => {
                log::warn!(target: source, "{dropped} log lines were dropped");
                forward_line(bytes, source);
            }
            Admission::Drop => {}
        };
        let mut buffer = vec![0u8; 4096];
        loop {
            let read = stderr.read(&mut buffer).await;
            when_idle(&*host).await;
            match read {
                Ok(0) | Err(_) => break,
                Ok(read) => {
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
    }));
}

fn forward_line(bytes: &[u8], source: &'static str) {
    let line = String::from_utf8_lossy(bytes);
    match parse_record(&line) {
        Some(record) => log::log!(target: &record.target, record.level, "{}", record.message),
        None if line.trim().is_empty() => {}
        None => log::warn!(target: source, "{}", sanitize_line(&line)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plugin that is off, not allowed, not approved or of another
    /// signer is never looked for on disk: only a missing bundle lets the
    /// gate go on to the files.
    #[test]
    fn only_a_missing_bundle_leads_to_reading_the_bundles() {
        assert_eq!(only_the_bundle_left(Err(BankFailure::PluginMissing)), Ok(()));
        for failure in [
            BankFailure::PluginOff,
            BankFailure::PluginsOff,
            BankFailure::PluginNeedsApproval,
            BankFailure::PluginSignerChanged,
            BankFailure::NoPluginHost,
            BankFailure::NotForPlugins,
            BankFailure::DemoOnly,
            BankFailure::Locked,
            BankFailure::StateMismatch("x".into()),
        ] {
            assert_eq!(only_the_bundle_left(Err(failure.clone())), Err(failure));
        }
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
}
