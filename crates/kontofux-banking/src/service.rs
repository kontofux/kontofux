/* service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank service: runs a [`BankBackend`] behind the protocol.
//!
//! The service is transport-agnostic: it reads client messages from any
//! [`Read`] and writes service messages to any [`Write`]. The bank helper
//! process connects them to its standard input and output; tests connect
//! them to in-memory socket pairs.
//!
//! Threads: the calling thread owns the backend and runs one operation at a
//! time. A reader thread decodes and validates incoming frames; it records
//! cancellation directly (so a blocked operation sees it at its next
//! progress callback), answers requests arriving while an operation runs
//! with [`BankErrorKind::Busy`], calls the running operation's
//! cancellation hooks ([`Operation::on_cancel`]), and forwards everything
//! else to the calling thread. Prompts and checkpoints wait for their
//! answer with a timeout.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use kontofux_model::BackendState;

use crate::backend::{dispatch, BankBackend};
use crate::error::{BankError, BankErrorKind};
use crate::framing::{self, FrameError};
use crate::held::{HeldListing, HeldOrdersBatch, SyncHeldOrders};
use crate::import::{FileContent, TableRow};
use crate::operation::{Interaction, Interrupted, Operation};
use crate::plugin::{LoadedPlugin, PluginCode};
use crate::prompt::{Answer, Event, Prompt};
use crate::protocol::{
    CheckpointId, ClientMessage, Handshake, HandshakeReply, PromptId, Request, RequestId, Response, ServiceMessage,
    StateGuard, StateLogin, MAX_CHECKPOINTS, PROTOCOL_VERSION,
};
use crate::sandbox::SandboxReport;
use crate::types::{AccountData, ClientInfo, LoginReport, RemoteSecurityMovement, RemoteTransaction, Statement};
use crate::validate::{self, Validate};

/// Settings of the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    /// How long to wait for the client's handshake.
    pub handshake_timeout: Duration,
    /// How long a prompt waits for its answer. Generous: the user may have
    /// to find their TAN generator.
    pub prompt_timeout: Duration,
    /// How long a checkpoint waits for the client to store the data. A
    /// database save takes a second or two; one that hangs counts as failed.
    pub checkpoint_timeout: Duration,
    /// The sandbox the service runs in, reported to the client in
    /// [`ServiceMessage::Ready`].
    pub sandbox: SandboxReport,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(30),
            prompt_timeout: Duration::from_secs(15 * 60),
            checkpoint_timeout: Duration::from_secs(60),
            sandbox: SandboxReport::Applied { landlock: None, seccomp: None },
        }
    }
}

/// Why the handshake failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeFailure {
    /// No handshake arrived in time.
    TimedOut,
    /// The client closed the connection first.
    Closed,
    /// The first frame wasn't a handshake.
    Malformed,
    /// The client speaks another protocol version.
    VersionMismatch { client: u32 },
}

/// Why the service stopped with an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    Handshake(HandshakeFailure),
    /// The client violated the protocol; the service stopped talking to it.
    Protocol(String),
    /// Writing to the client failed.
    Io(String),
    /// The plugin the client sent couldn't be loaded ([`serve_plugin`]).
    Load(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::Handshake(HandshakeFailure::TimedOut) => f.write_str("no handshake from the client"),
            ServiceError::Handshake(HandshakeFailure::Closed) => f.write_str("the client closed the connection"),
            ServiceError::Handshake(HandshakeFailure::Malformed) => f.write_str("malformed handshake"),
            ServiceError::Handshake(HandshakeFailure::VersionMismatch { client }) => {
                write!(f, "the client speaks protocol version {client}, this service {PROTOCOL_VERSION}")
            }
            ServiceError::Protocol(problem) => write!(f, "protocol violation: {problem}"),
            ServiceError::Io(problem) => write!(f, "I/O error: {problem}"),
            ServiceError::Load(problem) => write!(f, "can't load the plugin: {problem}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// Runs the service until the client shuts it down or disconnects.
///
/// Returns `Ok` after [`ClientMessage::Shutdown`] or when the client closes
/// its end. The reader thread is not joined: it ends when `input` reaches
/// its end (in the helper process, at exit at the latest).
pub fn serve<B, R, W>(backend: B, input: R, output: W, config: ServiceConfig) -> Result<(), ServiceError>
where
    B: BankBackend,
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let link = connect(input, output, &config)?;
    run_session(backend, None, link, config)
}

/// Runs a plugin host's service: like [`serve`], except that the backend
/// is made by `load` from the plugin the client sends right after the
/// handshake ([`ClientMessage::LoadPlugin`]), and `Ready` names the plugin
/// it runs. If `load` fails, the service stops before it is ready.
pub fn serve_plugin<B, L, R, W>(load: L, input: R, output: W, config: ServiceConfig) -> Result<(), ServiceError>
where
    B: BankBackend,
    L: FnOnce(PluginCode) -> Result<B, String>,
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let link = connect(input, output, &config)?;
    let code = match link.rx.recv_timeout(config.handshake_timeout) {
        Ok(Incoming::LoadPlugin(code)) => code,
        Ok(Incoming::Closed | Incoming::Shutdown) => return Ok(()),
        Ok(Incoming::Violation(problem)) => return Err(ServiceError::Protocol(problem)),
        Ok(_) => return Err(ServiceError::Protocol("a message before the plugin to run".into())),
        Err(_) => return Err(ServiceError::Protocol("no plugin to run arrived".into())),
    };
    let loaded = code.loaded();
    let backend = load(*code).map_err(ServiceError::Load)?;
    run_session(backend, Some(loaded), link, config)
}

/// A session past its handshake.
struct Link<W> {
    rx: Receiver<Incoming>,
    outbox: Arc<Mutex<Outbox<W>>>,
    cancel: Arc<CancelState>,
}

/// Starts the reader thread and answers the client's handshake.
fn connect<R, W>(input: R, output: W, config: &ServiceConfig) -> Result<Link<W>, ServiceError>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let outbox = Arc::new(Mutex::new(Outbox { writer: output, busy: None }));
    let cancel = Arc::new(CancelState::default());
    {
        let (outbox, cancel) = (Arc::clone(&outbox), Arc::clone(&cancel));
        thread::Builder::new()
            .name("bank-service-reader".into())
            .spawn(move || read_loop(input, &tx, &outbox, &cancel))
            .map_err(|e| ServiceError::Io(format!("can't start the reader thread: {e}")))?;
    }

    let handshake = match rx.recv_timeout(config.handshake_timeout) {
        Ok(Incoming::Handshake(handshake)) => handshake.map_err(ServiceError::Handshake)?,
        Ok(_) => return Err(ServiceError::Protocol("message before the handshake".into())),
        Err(_) => return Err(ServiceError::Handshake(HandshakeFailure::TimedOut)),
    };
    let accepted = handshake.version == PROTOCOL_VERSION;
    let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted }.encode();
    let frame = framing::frame_bytes(&reply).map_err(|e| ServiceError::Io(e.to_string()))?;
    lock(&outbox).write_frame(&frame).map_err(|e| ServiceError::Io(e.to_string()))?;
    if !accepted {
        return Err(ServiceError::Handshake(HandshakeFailure::VersionMismatch { client: handshake.version }));
    }
    Ok(Link { rx, outbox, cancel })
}

/// Announces `backend` (and the plugin it runs) and serves requests until
/// the session ends.
fn run_session<B: BankBackend, W: Write + Send + 'static>(
    mut backend: B,
    plugin: Option<LoadedPlugin>,
    link: Link<W>,
    config: ServiceConfig,
) -> Result<(), ServiceError> {
    let Link { rx, outbox, cancel } = link;
    lock(&outbox)
        .send(&ServiceMessage::Ready { backend: backend.id(), sandbox: config.sandbox.clone(), plugin })
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    log::debug!("bank service ready (protocol {PROTOCOL_VERSION})");

    let session = Rc::new(Session {
        rx,
        outbox,
        cancel,
        config,
        request: Cell::new(RequestId(0)),
        may_prompt: Cell::new(false),
        may_checkpoint: Cell::new(false),
        statement_accounts: Cell::new(0),
        statement_bytes: Cell::new(0),
        last_prompt: Cell::new(0),
        last_checkpoint: Cell::new(0),
        state_guard: RefCell::new(StateGuard::for_request(&Request::Capabilities)),
        end: RefCell::new(None),
    });
    loop {
        match session.rx.recv() {
            Ok(Incoming::Request { id, state, settled, client, request }) => {
                run_request(&mut backend, &session, id, (state, settled), client, &request)
            }
            Ok(Incoming::Answer { prompt, .. }) => {
                // An answer that crossed the prompt's expiry is harmless;
                // one to a prompt never sent is not.
                if prompt.0 > session.last_prompt.get() {
                    session.end_with(SessionEnd::Violation("answer to an unknown prompt".into()));
                }
            }
            // Cancellation of an operation that already finished.
            Ok(Incoming::Cancel) => {}
            Ok(Incoming::CheckpointDone { request, id, .. }) => {
                // Late, after the checkpoint gave up waiting; one never
                // asked for is a violation.
                if !session.checkpoint_was_asked(request, id) {
                    session.end_with(SessionEnd::Violation("an answer to an unknown checkpoint".into()));
                }
            }
            Ok(Incoming::Shutdown) => session.end_with(SessionEnd::Shutdown),
            Ok(Incoming::Closed) | Err(_) => session.end_with(SessionEnd::Closed),
            Ok(Incoming::Violation(problem)) => session.end_with(SessionEnd::Violation(problem)),
            Ok(Incoming::Handshake(_)) => session.end_with(SessionEnd::Violation("second handshake".into())),
            Ok(Incoming::LoadPlugin(_)) => session.end_with(SessionEnd::Violation("a plugin to load now".into())),
        }
        if let Some(end) = session.end.borrow_mut().take() {
            return match end {
                SessionEnd::Shutdown | SessionEnd::Closed => {
                    log::debug!("bank service session ended");
                    Ok(())
                }
                SessionEnd::Violation(problem) => Err(ServiceError::Protocol(problem)),
                SessionEnd::WriteFailed(problem) => Err(ServiceError::Io(problem)),
            };
        }
    }
}

// ---------------------------------------------------------------------------
// Reader thread
// ---------------------------------------------------------------------------

/// What the reader thread passes to the service thread.
// Messages are built once and moved, never stored in bulk: boxing the
// large variants would only add allocations.
#[allow(clippy::large_enum_variant)]
enum Incoming {
    Handshake(Result<Handshake, HandshakeFailure>),
    Request {
        id: RequestId,
        state: Option<BackendState>,
        settled: Vec<String>,
        client: ClientInfo,
        request: Request,
    },
    Answer {
        prompt: PromptId,
        answer: Answer,
    },
    /// A cancellation was recorded (wakes up a waiting prompt).
    Cancel,
    CheckpointDone {
        request: RequestId,
        id: CheckpointId,
        stored: bool,
    },
    Shutdown,
    Closed,
    Violation(String),
    /// The plugin to run ([`serve_plugin`]); anywhere else a violation.
    LoadPlugin(Box<PluginCode>),
}

/// A running operation's cancellation hook ([`Operation::on_cancel`]).
type CancelHook = Box<dyn Fn() + Send>;

/// Cancellation requests, shared with the reader thread.
#[derive(Default)]
struct CancelState {
    /// Requests with ids up to this one are cancelled (ids increase and
    /// only one request runs at a time).
    up_to: AtomicU64,
    /// The client shut down or disappeared: everything is cancelled.
    all: AtomicBool,
    /// The running request's hooks, called once when it is cancelled.
    /// (Its id and the hooks.)
    hooks: Mutex<(u64, Vec<CancelHook>)>,
}

impl CancelState {
    fn is_cancelled(&self, request: RequestId) -> bool {
        self.all.load(Ordering::Acquire) || self.up_to.load(Ordering::Acquire) >= request.0
    }

    /// Starts collecting the hooks of `request` (dropping any earlier ones).
    fn begin(&self, request: RequestId) {
        *lock(&self.hooks) = (request.0, Vec::new());
    }

    /// Adds a hook of `request`, or calls it if the request is cancelled
    /// already. Checked under the lock the reader takes after recording a
    /// cancellation, so no hook is missed.
    fn add_hook(&self, request: RequestId, hook: CancelHook) {
        let mut hooks = lock(&self.hooks);
        if self.is_cancelled(request) {
            drop(hooks);
            hook();
        } else if hooks.0 == request.0 {
            hooks.1.push(hook);
        }
    }

    /// Calls (and forgets) the hooks of the running request if it is
    /// cancelled now. Called by the reader after recording a cancellation.
    fn notify(&self) {
        let hooks = {
            let mut hooks = lock(&self.hooks);
            if !self.is_cancelled(RequestId(hooks.0)) {
                return;
            }
            std::mem::take(&mut hooks.1)
        };
        for hook in hooks {
            hook();
        }
    }
}

/// The writing end, shared with the reader thread (which answers requests
/// arriving during an operation itself).
struct Outbox<W> {
    writer: W,
    /// The running request, set by the reader when it forwards a request
    /// and cleared by the service thread right before sending its response.
    busy: Option<RequestId>,
}

impl<W: Write> Outbox<W> {
    fn write_frame(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        framing::write_frame(&mut self.writer, frame)
    }

    fn send(&mut self, message: &ServiceMessage) -> Result<(), FrameError> {
        framing::write_message(&mut self.writer, message)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_loop<R: Read, W: Write>(mut input: R, tx: &Sender<Incoming>, outbox: &Mutex<Outbox<W>>, cancel: &CancelState) {
    let handshake = match framing::read_frame(&mut input) {
        Ok(payload) => Handshake::decode(&payload).ok_or(HandshakeFailure::Malformed),
        Err(FrameError::Closed) => Err(HandshakeFailure::Closed),
        Err(_) => Err(HandshakeFailure::Malformed),
    };
    let proceed = matches!(handshake, Ok(h) if h.version == PROTOCOL_VERSION);
    if tx.send(Incoming::Handshake(handshake)).is_err() || !proceed {
        return;
    }

    let mut last_request = 0;
    loop {
        let incoming = match framing::read_message::<ClientMessage>(&mut input) {
            Ok(ClientMessage::Request { id, state, settled, client, request }) => {
                if id.0 <= last_request {
                    Incoming::Violation("request ids must increase".into())
                } else {
                    last_request = id.0;
                    let mut out = lock(outbox);
                    if out.busy.is_some() {
                        let busy = BankError::new(BankErrorKind::Busy, "another operation is running");
                        let response = ServiceMessage::Response { request: id, outcome: Err(busy) };
                        if out.send(&response).is_err() {
                            Incoming::Closed
                        } else {
                            continue;
                        }
                    } else {
                        out.busy = Some(id);
                        Incoming::Request { id, state, settled, client, request }
                    }
                }
            }
            Ok(ClientMessage::Cancel { request }) => {
                if request.0 > last_request {
                    Incoming::Violation("cancel of an unknown request".into())
                } else {
                    cancel.up_to.fetch_max(request.0, Ordering::AcqRel);
                    cancel.notify();
                    Incoming::Cancel
                }
            }
            Ok(ClientMessage::Answer { prompt, answer }) => Incoming::Answer { prompt, answer },
            Ok(ClientMessage::CheckpointDone { request, id, stored }) => {
                if request.0 > last_request {
                    Incoming::Violation("a checkpoint answer for an unknown request".into())
                } else {
                    Incoming::CheckpointDone { request, id, stored }
                }
            }
            Ok(ClientMessage::Shutdown) => Incoming::Shutdown,
            Ok(ClientMessage::LoadPlugin(code)) => Incoming::LoadPlugin(Box::new(code)),
            Err(FrameError::Closed) => Incoming::Closed,
            Err(e) => Incoming::Violation(e.to_string()),
        };
        let last = matches!(incoming, Incoming::Shutdown | Incoming::Closed | Incoming::Violation(_));
        if last {
            // Whatever runs now can't be answered anyway.
            cancel.all.store(true, Ordering::Release);
            cancel.notify();
        }
        if tx.send(incoming).is_err() || last {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Service thread
// ---------------------------------------------------------------------------

enum SessionEnd {
    Shutdown,
    Closed,
    Violation(String),
    WriteFailed(String),
}

struct Session<W> {
    rx: Receiver<Incoming>,
    outbox: Arc<Mutex<Outbox<W>>>,
    cancel: Arc<CancelState>,
    config: ServiceConfig,
    /// The running (or last) request.
    request: Cell<RequestId>,
    /// Whether the running request may ask the user
    /// ([`Request::may_prompt`]).
    may_prompt: Cell<bool>,
    /// Whether the running request may checkpoint
    /// ([`Request::may_checkpoint`]).
    may_checkpoint: Cell<bool>,
    /// How many accounts the running request fetches statements for: the
    /// documents a checkpoint may hand over belong to one of them.
    statement_accounts: Cell<usize>,
    /// The size of the documents the running request handed over so far.
    statement_bytes: Cell<usize>,
    last_prompt: Cell<u64>,
    /// The running (or last) request's last checkpoint; 0 before its first.
    last_checkpoint: Cell<u32>,
    /// Which login's states the running request may return.
    state_guard: RefCell<StateGuard>,
    end: RefCell<Option<SessionEnd>>,
}

impl<W: Write> Session<W> {
    fn end_with(&self, end: SessionEnd) {
        let mut slot = self.end.borrow_mut();
        if slot.is_none() {
            *slot = Some(end);
        }
    }

    fn send(&self, message: &ServiceMessage) -> Result<(), ()> {
        lock(&self.outbox).send(message).map_err(|e| self.end_with(SessionEnd::WriteFailed(e.to_string())))
    }

    /// Whether checkpoint `id` of `request` was asked for (it may have
    /// expired since).
    fn checkpoint_was_asked(&self, request: RequestId, id: CheckpointId) -> bool {
        let current = self.request.get();
        request < current || (request == current && id.0 <= self.last_checkpoint.get())
    }

    /// Whether the backend's `state` may go to the client as the running
    /// request's; logs why not.
    fn admit_state(&self, state: &BackendState) -> bool {
        match self.state_guard.borrow_mut().admit(&state.login) {
            Ok(()) => true,
            Err(problem) => {
                log::error!("the banking backend's state is not sent: {problem}");
                false
            }
        }
    }
}

fn run_request<B: BankBackend, W: Write + 'static>(
    backend: &mut B,
    session: &Rc<Session<W>>,
    id: RequestId,
    (state, settled): (Option<BackendState>, Vec<String>),
    client: ClientInfo,
    request: &Request,
) {
    session.request.set(id);
    session.may_prompt.set(request.may_prompt());
    session.may_checkpoint.set(request.may_checkpoint());
    session.statement_accounts.set(request.statement_accounts());
    session.statement_bytes.set(0);
    session.last_checkpoint.set(0);
    session.state_guard.replace(StateGuard::for_request(request));
    session.cancel.begin(id);
    let outcome = if state.as_ref().is_some_and(|state| state.backend != backend.id()) {
        Err(BankError::new(BankErrorKind::InvalidRequest, "the backend state belongs to another backend"))
    } else {
        let interaction = ChannelInteraction { session: Rc::clone(session), open: None };
        let op = Operation::for_client(backend.id(), Box::new(interaction), state, client).with_settled_orders(settled);
        let result = catch_unwind(AssertUnwindSafe(|| dispatch(backend, &op, request))).unwrap_or_else(|_| {
            log::error!("the banking backend panicked");
            Err(BankError::new(BankErrorKind::Backend, "the backend failed unexpectedly"))
        });
        let result = finish_outcome(result, &op, session.cancel.is_cancelled(id));
        let updated_state = op.take_unsent_state().filter(|state| session.admit_state(state));
        let report = op.take_login_report().filter(|_| admit_report(request));
        op.finish();
        session.cancel.begin(RequestId(0));
        respond(session, id, result, Finish { state: updated_state, report });
        return;
    };
    respond(session, id, outcome, Finish::default());
}

/// Whether a login report of `request` may go to the client: only for a
/// request with an existing login's state.
fn admit_report(request: &Request) -> bool {
    let admitted = matches!(request.state_login(), StateLogin::Existing(_));
    if !admitted {
        log::error!("the banking backend's login report is not sent: the request has no login");
    }
    admitted
}

/// What goes to the client with a response, before it.
#[derive(Default)]
struct Finish {
    state: Option<BackendState>,
    report: Option<LoginReport>,
}

/// Turns a backend result into what the client gets: why the operation was
/// interrupted wins over the backend's own error, and responses are checked.
fn finish_outcome(result: Result<Response, BankError>, op: &Operation, cancelled: bool) -> Result<Response, BankError> {
    match result {
        Ok(response) => response.validate().map(|()| response).map_err(|e| {
            log::error!("the banking backend produced an invalid response: {e}");
            BankError::new(BankErrorKind::Backend, format!("invalid response from the backend: {e}"))
        }),
        Err(error) => match op.interruption() {
            Some(reason) => Err(reason.into()),
            None if cancelled => Err(BankError::cancelled()),
            None => Err(error),
        },
    }
}

/// Encoded size up to which transactions (depot movements) are put into
/// one [`ServiceMessage::Transactions`] ([`ServiceMessage::DepotMovements`])
/// frame: half the limit of such a frame, so a batch, or a single item that
/// is larger (at most about 600 KiB, with its extras), always fits.
const TRANSACTION_BATCH_LEN: usize = framing::MAX_MESSAGE_LEN / 2;

/// The lists of a successful account data or import response that are
/// sent ahead of it in batches, as `(result index, batch)`.
#[derive(Debug, Default)]
struct Ahead {
    transactions: Vec<(u32, Vec<RemoteTransaction>)>,
    movements: Vec<(u32, Vec<RemoteSecurityMovement>)>,
    /// Of a sync, or the one list asked for ([`ServiceMessage::HeldOrders`]).
    held_orders: Vec<(u32, HeldOrdersBatch)>,
    /// A table's rows ([`ServiceMessage::TableRows`]).
    rows: Vec<Vec<TableRow>>,
}

/// Takes the transactions, depot movements and held orders out of a
/// successful response: they are sent ahead of it in batches (see
/// [`ServiceMessage::Transactions`], [`ServiceMessage::DepotMovements`],
/// [`ServiceMessage::HeldOrders`]). An account's lists stay in the response,
/// empty, so the client knows where they belong (and `None` stays `None`).
fn take_ahead(outcome: &mut Result<Response, BankError>) -> Ahead {
    let held_orders = take_held_orders(outcome);
    // By the index of the result (imported account) they belong to.
    let data: Vec<(usize, &mut AccountData)> = match outcome {
        Ok(Response::AccountData(data)) => data
            .accounts
            .iter_mut()
            .enumerate()
            .filter_map(|(index, result)| result.outcome.as_mut().ok().map(|data| (index, data)))
            .collect(),
        Ok(Response::Imported(FileContent::Statements(file))) => {
            file.accounts.iter_mut().map(|account| &mut account.data).enumerate().collect()
        }
        Ok(Response::Imported(FileContent::Table(table))) => {
            let rows = batch(std::mem::take(&mut table.rows), validate::MAX_TABLE_ROWS_PER_FRAME);
            return Ahead { rows, ..Ahead::default() };
        }
        _ => return Ahead { held_orders, ..Ahead::default() },
    };
    let mut ahead = Ahead { held_orders, ..Ahead::default() };
    for (index, data) in data {
        // At most MAX_CHOICES accounts (validated), so the index fits.
        let index = u32::try_from(index).expect("validated account count");
        if let Some(transactions) = data.transactions.as_mut() {
            let batches = batch(std::mem::take(transactions), validate::MAX_TRANSACTIONS_PER_FRAME);
            ahead.transactions.extend(batches.into_iter().map(|batch| (index, batch)));
        }
        if let Some(movements) = data.depot_movements.as_mut() {
            let batches = batch(std::mem::take(&mut movements.entries), validate::MAX_MOVEMENTS_PER_FRAME);
            ahead.movements.extend(batches.into_iter().map(|batch| (index, batch)));
        }
    }
    ahead
}

/// Takes the held orders out of a successful response, for [`take_ahead`].
fn take_held_orders(outcome: &mut Result<Response, BankError>) -> Vec<(u32, HeldOrdersBatch)> {
    fn split<T: serde::Serialize>(
        index: u32,
        listing: &mut HeldListing<T>,
        of: fn(Vec<T>) -> HeldOrdersBatch,
    ) -> impl Iterator<Item = (u32, HeldOrdersBatch)> {
        let batches = batch(std::mem::take(&mut listing.orders), validate::MAX_HELD_ORDERS);
        batches.into_iter().map(move |orders| (index, of(orders)))
    }
    let mut ahead = Vec::new();
    match outcome {
        Ok(Response::StandingOrders(listing)) => ahead.extend(split(0, listing, HeldOrdersBatch::StandingOrders)),
        Ok(Response::ScheduledTransfers(listing)) => {
            ahead.extend(split(0, listing, HeldOrdersBatch::ScheduledTransfers));
        }
        Ok(Response::AccountData(data)) => {
            for (index, held) in (0..).zip(&mut data.held_orders) {
                if let Some(listing) = held.standing_orders.as_mut().and_then(SyncHeldOrders::listing_mut) {
                    ahead.extend(split(index, listing, HeldOrdersBatch::StandingOrders));
                }
                if let Some(listing) = held.scheduled_transfers.as_mut().and_then(SyncHeldOrders::listing_mut) {
                    ahead.extend(split(index, listing, HeldOrdersBatch::ScheduledTransfers));
                }
            }
        }
        _ => {}
    }
    ahead
}

/// Splits `items` (in order) into batches of at most `max_items` and,
/// unless a single one is larger, [`TRANSACTION_BATCH_LEN`] encoded bytes.
fn batch<T: serde::Serialize>(items: Vec<T>, max_items: usize) -> Vec<Vec<T>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut batch_len = 0;
    for item in items {
        // Validated items always encode; should one not, its frame fails
        // to encode and the session ends, as for any such frame.
        let len = postcard::serialize_with_flavor(&item, postcard::ser_flavors::Size::default()).unwrap_or(0);
        if !batch.is_empty() && (batch.len() >= max_items || batch_len + len > TRANSACTION_BATCH_LEN) {
            batches.push(std::mem::take(&mut batch));
            batch_len = 0;
        }
        batch_len += len;
        batch.push(item);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// Sends the response (and the transactions and backend state travelling
/// ahead of it) and frees the service for the next request. The state goes
/// in a frame of its own, before the response, so a response that can't be
/// encoded (too large) never takes it along: losing it could lose bank
/// registrations. Such a response is replaced by an error response.
fn respond<W: Write>(session: &Session<W>, id: RequestId, mut outcome: Result<Response, BankError>, finish: Finish) {
    let Finish { state, report } = finish;
    let Ahead { transactions, movements, held_orders, rows } = take_ahead(&mut outcome);
    let mut out = lock(&session.outbox);
    out.busy = None;
    // Each item was validated with the response, so it fits a frame;
    // failing to write one means the connection is gone.
    let transactions = transactions.into_iter().map(|(account, transactions)| ServiceMessage::Transactions {
        request: id,
        account,
        transactions,
    });
    let movements = movements.into_iter().map(|(account, movements)| ServiceMessage::DepotMovements {
        request: id,
        account,
        movements,
    });
    let rows = rows.into_iter().map(|rows| ServiceMessage::TableRows { request: id, rows });
    let held_orders =
        held_orders.into_iter().map(|(account, orders)| ServiceMessage::HeldOrders { request: id, account, orders });
    let parts = transactions.chain(movements).chain(held_orders).chain(rows);
    for part in parts {
        if let Err(e) = out.send(&part) {
            drop(out);
            session.end_with(SessionEnd::WriteFailed(e.to_string()));
            return;
        }
    }
    if let Some(state) = state {
        match out.send(&ServiceMessage::State { request: id, state }) {
            Ok(()) => {}
            Err(FrameError::Invalid(_) | FrameError::Encode) => {
                log::error!("the backend state can't be sent (too large); it is lost");
            }
            Err(e) => {
                drop(out);
                session.end_with(SessionEnd::WriteFailed(e.to_string()));
                return;
            }
        }
    }
    if let Some(report) = report {
        match out.send(&ServiceMessage::LoginReport { request: id, report }) {
            Ok(()) => {}
            Err(FrameError::Invalid(_) | FrameError::Encode) => {
                log::error!("the backend's login report is invalid; it is not sent");
            }
            Err(e) => {
                drop(out);
                session.end_with(SessionEnd::WriteFailed(e.to_string()));
                return;
            }
        }
    }
    let result = match out.send(&ServiceMessage::Response { request: id, outcome }) {
        Err(FrameError::Invalid(_) | FrameError::Encode) => {
            log::error!("the response to request {} can't be sent; reporting an error instead", id.0);
            let error = BankError::new(BankErrorKind::Backend, "the backend's response is too large");
            out.send(&ServiceMessage::Response { request: id, outcome: Err(error) })
        }
        other => other,
    };
    drop(out);
    if let Err(e) = result {
        session.end_with(SessionEnd::WriteFailed(e.to_string()));
    }
}

/// The service's [`Interaction`]: prompts and events over the protocol.
struct ChannelInteraction<W> {
    session: Rc<Session<W>>,
    /// The open prompt and when it expires.
    open: Option<(PromptId, Prompt, Instant)>,
}

/// What a wait for the client got that only the waiting side can judge.
enum Awaited {
    Answer(PromptId, Answer),
    CheckpointDone(RequestId, CheckpointId, bool),
}

impl<W: Write> Session<W> {
    /// The next message for the running `request` that a waiting operation
    /// must judge, or `None` once `until` passed. Handles everything else:
    /// cancellation (ends the wait if it cancels `request`), the end of the
    /// session and violations.
    fn next_awaited(&self, request: RequestId, until: Instant) -> Result<Option<Awaited>, Interrupted> {
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(remaining) {
                Ok(Incoming::Answer { prompt, answer }) => return Ok(Some(Awaited::Answer(prompt, answer))),
                Ok(Incoming::CheckpointDone { request: answered, id, stored }) => {
                    return Ok(Some(Awaited::CheckpointDone(answered, id, stored)))
                }
                Ok(Incoming::Cancel) => {
                    if self.cancel.is_cancelled(request) {
                        return Err(Interrupted::Cancelled);
                    }
                }
                Ok(Incoming::Shutdown) => {
                    self.end_with(SessionEnd::Shutdown);
                    return Err(Interrupted::Cancelled);
                }
                Ok(Incoming::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    self.end_with(SessionEnd::Closed);
                    return Err(Interrupted::Disconnected);
                }
                Ok(Incoming::Violation(problem)) => {
                    self.end_with(SessionEnd::Violation(problem));
                    return Err(Interrupted::Disconnected);
                }
                Ok(Incoming::Request { .. } | Incoming::Handshake(_) | Incoming::LoadPlugin(_)) => {
                    // The reader never forwards the first two during an
                    // operation; a plugin to load comes only first.
                    self.end_with(SessionEnd::Violation("unexpected message during an operation".into()));
                    return Err(Interrupted::Disconnected);
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
            }
        }
    }

    /// Lets through what may arrive late while an operation waits for
    /// something else: an answer to a prompt that expired or was closed, a
    /// checkpoint answer after the service gave up on it. Anything else
    /// ends the session.
    fn tolerate(&self, awaited: Awaited) -> Result<(), Interrupted> {
        let late = match awaited {
            Awaited::Answer(prompt, _) => prompt.0 <= self.last_prompt.get(),
            Awaited::CheckpointDone(request, id, _) => self.checkpoint_was_asked(request, id),
        };
        if late {
            Ok(())
        } else {
            self.end_with(SessionEnd::Violation("an answer to something never asked".into()));
            Err(Interrupted::Disconnected)
        }
    }
}

impl<W: Write> ChannelInteraction<W> {
    /// Closes the open prompt for the client, if one is open.
    fn send_closed(&mut self) {
        if let Some((id, _, _)) = self.open.take() {
            let request = self.session.request.get();
            let _ = self.session.send(&ServiceMessage::PromptClosed { request, prompt: id });
        }
    }
}

impl<W: Write> Interaction for ChannelInteraction<W> {
    fn open_prompt(&mut self, prompt: &Prompt) -> Result<(), Interrupted> {
        let session = &self.session;
        let request = session.request.get();
        if session.cancel.is_cancelled(request) {
            return Err(Interrupted::Cancelled);
        }
        if !session.may_prompt.get() {
            // The client would end the session over it.
            log::error!("the backend asked the user something during a request that never asks");
            return Err(Interrupted::NotAllowed);
        }
        if self.open.is_some() {
            log::error!("the backend opened a prompt while another one is open");
            return Err(Interrupted::NotAllowed);
        }
        let id = PromptId(session.last_prompt.get() + 1);
        session.last_prompt.set(id.0);
        session
            .send(&ServiceMessage::Prompt { request, prompt: id, body: prompt.clone() })
            .map_err(|()| Interrupted::Disconnected)?;
        let expires = Instant::now() + session.config.prompt_timeout;
        self.open = Some((id, prompt.clone(), expires));
        Ok(())
    }

    fn wait_answer(&mut self, timeout: Duration) -> Result<Option<Answer>, Interrupted> {
        let Some((id, prompt, expires)) = self.open.clone() else {
            log::error!("the backend waited for the answer to no prompt");
            return Err(Interrupted::NotAllowed);
        };
        let session = Rc::clone(&self.session);
        let request = session.request.get();
        let until = Instant::now().checked_add(timeout).map_or(expires, |until| until.min(expires));
        loop {
            let awaited = match session.next_awaited(request, until) {
                Ok(awaited) => awaited,
                Err(reason) => {
                    self.open = None;
                    return Err(reason);
                }
            };
            match awaited {
                Some(Awaited::Answer(answered, answer)) if answered == id => {
                    self.open = None;
                    if prompt.accepts(&answer) {
                        return Ok(Some(answer));
                    }
                    session.end_with(SessionEnd::Violation("the answer doesn't fit the prompt".into()));
                    return Err(Interrupted::Disconnected);
                }
                Some(other) => {
                    if let Err(reason) = session.tolerate(other) {
                        self.open = None;
                        return Err(reason);
                    }
                }
                None if Instant::now() >= expires => {
                    log::info!("prompt {} was not answered in time", id.0);
                    self.send_closed();
                    return Err(Interrupted::TimedOut);
                }
                None => return Ok(None),
            }
        }
    }

    fn close_prompt(&mut self) {
        self.send_closed();
    }

    fn pause(&mut self, duration: Duration) -> Result<(), Interrupted> {
        let session = Rc::clone(&self.session);
        let request = session.request.get();
        if session.cancel.is_cancelled(request) {
            return Err(Interrupted::Cancelled);
        }
        let until =
            Instant::now().checked_add(duration).unwrap_or_else(|| Instant::now() + session.config.prompt_timeout);
        while let Some(awaited) = session.next_awaited(request, until)? {
            session.tolerate(awaited)?;
        }
        Ok(())
    }

    fn event(&mut self, event: Event) {
        let request = self.session.request.get();
        let _ = self.session.send(&ServiceMessage::Event { request, event });
    }

    fn is_cancelled(&self) -> bool {
        self.session.cancel.is_cancelled(self.session.request.get()) || self.session.end.borrow().is_some()
    }

    fn on_cancel(&mut self, notify: Box<dyn Fn() + Send>) {
        self.session.cancel.add_hook(self.session.request.get(), notify);
    }

    fn checkpoint(
        &mut self,
        state: Option<&BackendState>,
        statements: Vec<(u32, Statement)>,
    ) -> Result<bool, Interrupted> {
        let session = &self.session;
        let request = session.request.get();
        if session.cancel.is_cancelled(request) {
            return Err(Interrupted::Cancelled);
        }
        if !session.may_checkpoint.get() {
            // The client would end the session over it.
            log::error!("the backend asked for a checkpoint during a request that never checkpoints");
            return Err(Interrupted::NotAllowed);
        }
        if self.open.is_some() {
            // The client would end the session over it: what a checkpoint
            // stores never waits for the user.
            log::error!("the backend asked for a checkpoint while a prompt is open");
            return Err(Interrupted::NotAllowed);
        }
        if session.last_checkpoint.get() >= MAX_CHECKPOINTS {
            log::error!("the backend asked for more checkpoints than one request may have");
            return Ok(false);
        }
        if let Err(problem) = admit_statements(&statements, session.statement_accounts.get()) {
            log::error!("the backend's statement documents are not stored: {problem}");
            return Ok(false);
        }
        let bytes: usize = statements.iter().map(|(_, statement)| statement.stored_len()).sum();
        let total = session.statement_bytes.get().saturating_add(bytes);
        if total > validate::MAX_STATEMENT_BYTES_PER_REQUEST {
            log::error!("the backend's statement documents are not stored: too many for one request");
            return Ok(false);
        }
        session.statement_bytes.set(total);
        for (account, statement) in statements {
            // Validated, so the frame encodes; failing to write it means
            // the connection is gone.
            session
                .send(&ServiceMessage::Statement { request, account, statement })
                .map_err(|()| Interrupted::Disconnected)?;
        }
        if let Some(state) = state {
            if !session.admit_state(state) {
                return Ok(false);
            }
            let message = ServiceMessage::State { request, state: state.clone() };
            match lock(&session.outbox).send(&message) {
                Ok(()) => {}
                Err(FrameError::Invalid(_) | FrameError::Encode) => {
                    log::error!("the backend state can't be sent (too large); nothing is stored");
                    return Ok(false);
                }
                Err(e) => {
                    session.end_with(SessionEnd::WriteFailed(e.to_string()));
                    return Err(Interrupted::Disconnected);
                }
            }
        }
        let id = CheckpointId(session.last_checkpoint.get() + 1);
        session.last_checkpoint.set(id.0);
        session.send(&ServiceMessage::Checkpoint { request, id }).map_err(|()| Interrupted::Disconnected)?;
        self.wait_for_checkpoint(request, id)
    }
}

/// Whether `statements` may go to the client at one checkpoint of a request
/// that fetches statements for `accounts` accounts: each valid and of one
/// of them, within the limits of a checkpoint.
fn admit_statements(statements: &[(u32, Statement)], accounts: usize) -> Result<(), String> {
    ensure_admitted(statements.len() <= validate::MAX_STATEMENTS_PER_CHECKPOINT, "too many documents")?;
    let bytes: usize = statements.iter().map(|(_, statement)| statement.stored_len()).sum();
    ensure_admitted(bytes <= validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT, "too large in total")?;
    for (account, statement) in statements {
        ensure_admitted((*account as usize) < accounts, "a document of no account the request names")?;
        statement.validate().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn ensure_admitted(admitted: bool, problem: &str) -> Result<(), String> {
    if admitted {
        Ok(())
    } else {
        Err(problem.to_owned())
    }
}

impl<W: Write> ChannelInteraction<W> {
    /// Waits for the client's answer to checkpoint `id` of `request`.
    fn wait_for_checkpoint(&mut self, request: RequestId, id: CheckpointId) -> Result<bool, Interrupted> {
        let session = Rc::clone(&self.session);
        let until = Instant::now() + session.config.checkpoint_timeout;
        loop {
            match session.next_awaited(request, until)? {
                Some(Awaited::CheckpointDone(answered, done, stored)) if (answered, done) == (request, id) => {
                    return Ok(stored);
                }
                Some(other) => session.tolerate(other)?,
                None => {
                    log::warn!("checkpoint {} was not answered in time; counted as not stored", id.0);
                    return Ok(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
