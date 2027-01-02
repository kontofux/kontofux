/* client.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The client's side of the protocol, without I/O.
//!
//! [`ClientSession`] checks that the service's messages arrive in a valid
//! order and refer to the running request and to prompts that were
//! actually asked, and that the response is the kind the request expects
//! ([`Request::expected_response`]); the app only does the I/O
//! (asynchronously, on its main loop) and the UI. Every violation ends the
//! session: the app then stops the helper.
//!
//! Backend states are held to the request's login ([`StateGuard`]): a
//! helper can't replace another login's state. Checkpoints come only during
//! requests that [may checkpoint](Request::may_checkpoint), with increasing
//! ids, and never while a prompt is open.
//!
//! What the app knows itself it doesn't take from the helper: whether the
//! user accepted the bank's payee warning during a payment is what the user
//! answered here ([`ClientSession::answer`]), whatever the result says.
//!
//! Prompts are held to what an honest service does: one at a time (the
//! service waits for each answer), only during requests that may ask the
//! user ([`Request::may_prompt`]), a payee warning only while an order is
//! sent, and a PIN prompt naming a login only for the request's own
//! connection (likewise the bank's verdict on a PIN). So a helper taken over
//! e.g. by an imported file can't put a PIN dialog in front of the user
//! during an offline request or stack dialogs.
//!
//! A plugin host's session ([`ClientSession::for_plugin`]) gets the plugin
//! the app approved right after the handshake
//! ([`ClientSession::load_plugin`]), must name exactly it in its `Ready`,
//! serves only requests of that plugin, and may ask each request at most
//! what a [`PromptBudget`] allows. A bank helper's session refuses plugin
//! requests.

use std::fmt;

use kontofux_model::{BackendId, BackendState};

use crate::error::BankError;
use crate::held::HeldOrdersBatch;
use crate::import::{FileContent, TableRow, TableSize};
use crate::plugin::{LoadedPlugin, PluginCode, PromptBudget, PromptClass};
use crate::prompt::{Answer, DecoupledPrompt, Event, Prompt, TanPrompt};
use crate::protocol::{
    CheckpointId, ClientMessage, ExpectedLogin, ExpectedResponse, Handshake, HandshakeReply, PromptId, Request,
    RequestId, Response, ServiceMessage, StateGuard, StateLogin, PROTOCOL_VERSION,
};
use crate::sandbox::SandboxReport;
use crate::types::{ClientInfo, LoginReport, RemoteSecurityMovement, RemoteTransaction, Statement};
use crate::validate::{self, Validate};

/// Why the client gave up on a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The service's handshake reply was malformed.
    BadHandshake,
    /// The service speaks another protocol version (the installation is
    /// inconsistent: app and helper come from different builds).
    VersionMismatch { service: u32 },
    /// The service broke the protocol.
    Protocol(&'static str),
    /// A request can't be started now (not ready, or one is running).
    NotReady,
    /// The request needs backend state of another backend.
    WrongBackend,
    /// The state given for the request is not the state of its login.
    WrongLogin,
    /// The request is for another plugin than the session's (or for a
    /// plugin, in a bank helper's session, or the other way round).
    WrongPlugin,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::BadHandshake => f.write_str("malformed handshake reply from the bank helper"),
            ClientError::VersionMismatch { service } => {
                write!(f, "the bank helper speaks protocol version {service}, the app {PROTOCOL_VERSION}")
            }
            ClientError::Protocol(problem) => write!(f, "protocol violation by the bank helper: {problem}"),
            ClientError::NotReady => f.write_str("the bank helper session can't take a request now"),
            ClientError::WrongBackend => f.write_str("the backend state belongs to another backend"),
            ClientError::WrongLogin => f.write_str("the backend state belongs to another login"),
            ClientError::WrongPlugin => f.write_str("the request is not for the plugin the session runs"),
        }
    }
}

impl std::error::Error for ClientError {}

/// What a valid service message means for the app.
// Messages are built once and moved, never stored in bulk: boxing the
// large variants would only add allocations.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq)]
pub enum ClientEvent {
    /// The service is ready; requests can be sent.
    Ready(BackendId),
    Event(Event),
    /// Ask the user, then pass the answer to [`ClientSession::answer`].
    Prompt {
        id: PromptId,
        prompt: Prompt,
    },
    /// Stop asking: the prompt no longer accepts an answer (it expired or
    /// the backend closed it).
    PromptClosed(PromptId),
    /// Part of the response (a document, transactions, the backend state)
    /// arrived and is kept until the response is complete; nothing to do.
    Received,
    /// Store `state` (if any; the latest the request returned),
    /// `statements` (documents of the request's accounts, by index) and
    /// everything else the request returned so far durably, then answer
    /// with [`ClientSession::checkpoint_done`]. The backend waits for it:
    /// it acknowledges the documents to the bank only once they are stored.
    Checkpoint {
        id: CheckpointId,
        state: Option<BackendState>,
        statements: Vec<(u32, Statement)>,
    },
    /// The request finished. Store `state` (if any) before anything else,
    /// and keep the backend's `report` on the request's login (if any).
    Finished {
        outcome: Result<Response, BankError>,
        state: Option<BackendState>,
        report: Option<LoginReport>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Handshake,
    AwaitingReady,
    Idle,
    Running(Running),
    Failed,
}

/// The running request and what it may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Running {
    id: RequestId,
    /// The response that answers it.
    expects: ExpectedResponse,
    /// Whether it may ask the user ([`Request::may_prompt`]).
    may_prompt: bool,
    /// Whether it sends an order ([`Request::sends_order`]), the only
    /// time the bank's payee warning can come up.
    sends_order: bool,
    /// Whether it may checkpoint ([`Request::may_checkpoint`]).
    may_checkpoint: bool,
    /// Whether a prompt may be skippable ([`Request::may_skip`]).
    may_skip: bool,
    /// Whether it carries an existing login's state, the only requests
    /// with a login report ([`ServiceMessage::LoginReport`]).
    may_report: bool,
    /// Whether it reads a file, the only request whose response may be a
    /// table ([`ServiceMessage::TableRows`]).
    reads_file: bool,
    /// Whether it is a plugin login's, the only requests that may ask for a
    /// credential bundle ([`Prompt::Credential`]).
    plugin: bool,
}

/// The request a service message belongs to (`None` for `Ready`).
fn request_of(message: &ServiceMessage) -> Option<RequestId> {
    match message {
        ServiceMessage::Ready { .. } => None,
        ServiceMessage::Event { request, .. }
        | ServiceMessage::Prompt { request, .. }
        | ServiceMessage::PromptClosed { request, .. }
        | ServiceMessage::Statement { request, .. }
        | ServiceMessage::Transactions { request, .. }
        | ServiceMessage::DepotMovements { request, .. }
        | ServiceMessage::TableRows { request, .. }
        | ServiceMessage::HeldOrders { request, .. }
        | ServiceMessage::State { request, .. }
        | ServiceMessage::LoginReport { request, .. }
        | ServiceMessage::Checkpoint { request, .. }
        | ServiceMessage::Response { request, .. } => Some(*request),
    }
}

/// Statement documents received for the running request's next checkpoint
/// (see [`ServiceMessage::Statement`]).
#[derive(Debug, Default)]
struct Documents {
    /// How many accounts the request fetches statements for; 0 for other
    /// requests, which get none.
    accounts: usize,
    received: Vec<(u32, Statement)>,
    /// The size of `received`.
    bytes: usize,
    /// The size of every document of the request so far.
    total: usize,
}

impl Documents {
    fn for_request(request: &Request) -> Self {
        Self { accounts: request.statement_accounts(), ..Self::default() }
    }

    /// Keeps `statement` for the next checkpoint, unless it belongs to no
    /// account of the request or would exceed what one checkpoint or one
    /// request stores.
    fn add(&mut self, account: u32, statement: Statement) -> Result<(), ClientError> {
        if account as usize >= self.accounts {
            return Err(ClientError::Protocol("a statement document for no account"));
        }
        let bytes = self.bytes.saturating_add(statement.stored_len());
        let total = self.total.saturating_add(statement.stored_len());
        if bytes > validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT
            || total > validate::MAX_STATEMENT_BYTES_PER_REQUEST
            || self.received.len() >= validate::MAX_STATEMENTS_PER_CHECKPOINT
        {
            return Err(ClientError::Protocol("too many statement documents"));
        }
        self.bytes = bytes;
        self.total = total;
        self.received.push((account, statement));
        Ok(())
    }

    /// The documents for the checkpoint that came.
    fn take(&mut self) -> Vec<(u32, Statement)> {
        self.bytes = 0;
        std::mem::take(&mut self.received)
    }
}

/// Lists received ahead of the running request's response, by the index
/// of the result they belong to, with a bound on their total.
#[derive(Debug)]
struct Batches<T> {
    received: Vec<(u32, Vec<T>)>,
    count: usize,
}

impl<T> Default for Batches<T> {
    fn default() -> Self {
        Self { received: Vec::new(), count: 0 }
    }
}

impl<T> Batches<T> {
    /// Keeps `batch`, unless that would make more than `max_total`.
    fn add(&mut self, account: u32, batch: Vec<T>, max_total: usize, problem: &'static str) -> Result<(), ClientError> {
        let count = self.count.saturating_add(batch.len());
        if count > max_total {
            return Err(ClientError::Protocol(problem));
        }
        self.count = count;
        self.received.push((account, batch));
        Ok(())
    }
}

/// Transactions, depot movements and held orders received ahead of the
/// running request's response (see [`ServiceMessage::Transactions`],
/// [`ServiceMessage::DepotMovements`], [`ServiceMessage::HeldOrders`]).
#[derive(Debug, Default)]
struct Ahead {
    transactions: Batches<RemoteTransaction>,
    movements: Batches<RemoteSecurityMovement>,
    /// The size of the extras of all of them.
    extras: usize,
    /// A table's rows ([`ServiceMessage::TableRows`]), with their size.
    rows: Vec<TableRow>,
    table: TableSize,
    /// Held orders by the index of their result, how many they are and the
    /// size of their references.
    held_orders: Vec<(u32, HeldOrdersBatch)>,
    held_count: usize,
    held_references: usize,
}

impl Ahead {
    fn add_transactions(&mut self, account: u32, batch: Vec<RemoteTransaction>) -> Result<(), ClientError> {
        self.add_extras(batch.iter().map(RemoteTransaction::extras_size).sum())?;
        self.transactions.add(account, batch, validate::MAX_TRANSACTIONS_TOTAL, "too many transactions")
    }

    fn add_movements(&mut self, account: u32, batch: Vec<RemoteSecurityMovement>) -> Result<(), ClientError> {
        self.add_extras(batch.iter().map(RemoteSecurityMovement::extras_size).sum())?;
        self.movements.add(account, batch, validate::MAX_DEPOT_MOVEMENTS, "too many depot movements")
    }

    /// Bounded as they arrive, like the extras.
    fn add_rows(&mut self, rows: Vec<TableRow>) -> Result<(), ClientError> {
        for row in &rows {
            self.table.add(row).map_err(ClientError::Protocol)?;
        }
        self.rows.extend(rows);
        Ok(())
    }

    /// Bounded as they arrive, like the extras.
    fn add_held_orders(&mut self, account: u32, orders: HeldOrdersBatch) -> Result<(), ClientError> {
        self.held_count = self.held_count.saturating_add(orders.len());
        self.held_references = self.held_references.saturating_add(orders.references_size());
        if self.held_count > validate::MAX_HELD_ORDERS_TOTAL || self.held_references > validate::MAX_HELD_REFS_TOTAL {
            return Err(ClientError::Protocol("too many held orders"));
        }
        self.held_orders.push((account, orders));
        Ok(())
    }

    /// Checked as they arrive, not only with the response: a helper taken
    /// over could fill the app's memory before it ever sends one.
    fn add_extras(&mut self, size: usize) -> Result<(), ClientError> {
        self.extras = self.extras.saturating_add(size);
        if self.extras > validate::MAX_EXTRAS_TOTAL {
            return Err(ClientError::Protocol("too much said about transactions"));
        }
        Ok(())
    }

    /// Puts the lists back into the response they belong to. An error
    /// response drops them: the service sends one in place of a response
    /// it couldn't send.
    fn merge_into(mut self, outcome: &mut Result<Response, BankError>) -> Result<(), ClientError> {
        if let Ok(Response::Imported(FileContent::Table(table))) = &mut *outcome {
            // Its rows travel ahead of it, only there are they bounded as
            // they arrive.
            if !table.rows.is_empty() {
                return Err(ClientError::Protocol("table rows in the response itself"));
            }
            table.rows = std::mem::take(&mut self.rows);
            table.validate().map_err(|_| ClientError::Protocol("invalid table with its rows"))?;
            table.check_runs().map_err(|_| ClientError::Protocol("a table whose runs lie beyond its rows"))?;
        }
        if self.transactions.received.is_empty()
            && self.movements.received.is_empty()
            && self.rows.is_empty()
            && self.held_orders.is_empty()
        {
            return Ok(());
        }
        let Ok(response) = outcome else {
            return Ok(());
        };
        if !self.rows.is_empty() {
            return Err(ClientError::Protocol("table rows without a table"));
        }
        for (account, batch) in self.transactions.received {
            let list = match &mut *response {
                Response::AccountData(data) => data
                    .accounts
                    .get_mut(account as usize)
                    .and_then(|result| result.outcome.as_mut().ok())
                    .and_then(|data| data.transactions.as_mut()),
                Response::Imported(FileContent::Statements(file)) => {
                    file.accounts.get_mut(account as usize).and_then(|account| account.data.transactions.as_mut())
                }
                _ => return Err(ClientError::Protocol("transactions without an account data or import response")),
            };
            match list {
                Some(list) => list.extend(batch),
                None => return Err(ClientError::Protocol("transactions for no account")),
            }
        }
        for (account, batch) in self.movements.received {
            let Response::AccountData(data) = &mut *response else {
                return Err(ClientError::Protocol("depot movements without an account data response"));
            };
            let list = data
                .accounts
                .get_mut(account as usize)
                .and_then(|result| result.outcome.as_mut().ok())
                .and_then(|data| data.depot_movements.as_mut());
            match list {
                Some(movements) => movements.entries.extend(batch),
                None => return Err(ClientError::Protocol("depot movements for no account")),
            }
        }
        for (account, batch) in self.held_orders {
            merge_held_orders(response, account as usize, batch)?;
        }
        response.validate().map_err(|_| ClientError::Protocol("invalid response with its transactions"))
    }
}

/// Puts a batch of held orders back into the list of `response` it belongs
/// to: that of result `account` of a sync, or the one list asked for.
fn merge_held_orders(response: &mut Response, account: usize, batch: HeldOrdersBatch) -> Result<(), ClientError> {
    let merged = match (response, batch) {
        (Response::AccountData(data), batch) => data.held_orders.get_mut(account).and_then(|held| match batch {
            HeldOrdersBatch::StandingOrders(orders) => {
                held.standing_orders.as_mut()?.listing_mut().map(|listing| listing.orders.extend(orders))
            }
            HeldOrdersBatch::ScheduledTransfers(transfers) => {
                held.scheduled_transfers.as_mut()?.listing_mut().map(|listing| listing.orders.extend(transfers))
            }
        }),
        (Response::StandingOrders(listing), HeldOrdersBatch::StandingOrders(orders)) if account == 0 => {
            listing.orders.extend(orders);
            Some(())
        }
        (Response::ScheduledTransfers(listing), HeldOrdersBatch::ScheduledTransfers(transfers)) if account == 0 => {
            listing.orders.extend(transfers);
            Some(())
        }
        _ => None,
    };
    merged.ok_or(ClientError::Protocol("held orders for no list"))
}

/// The state of one connection to the bank service.
#[derive(Debug)]
pub struct ClientSession {
    phase: Phase,
    backend: Option<BackendId>,
    sandbox: Option<SandboxReport>,
    last_request: u64,
    last_prompt: u64,
    /// The prompt waiting for an answer, if any (never more than one).
    open_prompt: Option<PromptId>,
    /// The open prompt is a payee warning (not a match the bank wants
    /// confirmed).
    payee_warning_open: bool,
    /// The user answered a payee warning of the running request with
    /// "send anyway".
    payee_warning_approved: bool,
    /// The running request's login (its backend reference, see
    /// [`Request::login_ref`]), the only one a PIN or credential prompt or
    /// a verdict may name.
    login: Option<String>,
    /// The login a plugin request's answer must name, if it may answer
    /// with one ([`Request::expected_plugin_login`]).
    plugin_login: Option<ExpectedLogin>,
    documents: Documents,
    ahead: Ahead,
    /// Which login's states the running request may return.
    state_guard: StateGuard,
    /// The running request's latest backend state not yet handed to the
    /// app.
    state: Option<BackendState>,
    /// The running request's login report, once received.
    report: Option<LoginReport>,
    /// The running request's last checkpoint (0 before the first).
    last_checkpoint: u32,
    /// The checkpoint waiting for the app's answer, if any.
    open_checkpoint: Option<CheckpointId>,
    /// The plugin a plugin host's session runs ([`Self::for_plugin`]);
    /// `None` for the bank helper.
    plugin: Option<LoadedPlugin>,
    /// Whether the plugin was sent ([`Self::load_plugin`]).
    plugin_sent: bool,
    /// What the running request of a plugin may still ask.
    budget: PromptBudget,
}

impl Default for ClientSession {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientSession {
    pub fn new() -> Self {
        Self {
            phase: Phase::Handshake,
            backend: None,
            sandbox: None,
            last_request: 0,
            last_prompt: 0,
            open_prompt: None,
            payee_warning_open: false,
            payee_warning_approved: false,
            login: None,
            plugin_login: None,
            documents: Documents::default(),
            ahead: Ahead::default(),
            state_guard: StateGuard::for_request(&Request::Capabilities),
            state: None,
            report: None,
            last_checkpoint: 0,
            open_checkpoint: None,
            plugin: None,
            plugin_sent: false,
            budget: PromptBudget::default(),
        }
    }

    /// A session with a plugin host that is to run `plugin` (see the module
    /// documentation).
    pub fn for_plugin(plugin: LoadedPlugin) -> Self {
        Self { plugin: Some(plugin), ..Self::new() }
    }

    /// The message sending the plugin host its plugin, once, after the
    /// handshake: only `code` of exactly the session's plugin.
    pub fn load_plugin(&mut self, code: PluginCode) -> Result<ClientMessage, ClientError> {
        if self.phase != Phase::AwaitingReady || self.plugin_sent {
            return Err(ClientError::NotReady);
        }
        if self.plugin.as_ref() != Some(&code.loaded()) {
            return Err(ClientError::WrongPlugin);
        }
        self.plugin_sent = true;
        Ok(ClientMessage::LoadPlugin(code))
    }

    /// Whether `request` may run in this session: in a plugin host's only
    /// its plugin's (or its capabilities), in the bank helper's none of a
    /// plugin.
    fn serves(&self, request: &Request) -> bool {
        let login = request.connection_kind().and_then(|kind| kind.plugin());
        match (&self.plugin, login) {
            (None, login) => login.is_none(),
            (Some(_), None) => matches!(request, Request::Capabilities),
            (Some(plugin), Some(login)) => login.plugin == plugin.plugin && login.signer == plugin.signer,
        }
    }

    /// The payload of the first frame to send.
    pub fn handshake() -> Vec<u8> {
        Handshake::current().encode()
    }

    /// The backend announced by the service, once ready.
    pub fn backend(&self) -> Option<&BackendId> {
        self.backend.as_ref()
    }

    /// The sandbox the service reported, once ready.
    pub fn sandbox(&self) -> Option<&SandboxReport> {
        self.sandbox.as_ref()
    }

    /// Whether a request is running.
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    /// Whether `prompt` still waits for an answer.
    pub fn is_prompt_open(&self, prompt: PromptId) -> bool {
        self.open_prompt == Some(prompt)
    }

    fn close_prompt(&mut self) {
        self.open_prompt = None;
        self.payee_warning_open = false;
    }

    /// Forgets everything about the running request.
    fn end_request(&mut self) {
        self.close_prompt();
        self.login = None;
        self.plugin_login = None;
        self.documents = Documents::default();
        self.ahead = Ahead::default();
        self.state_guard = StateGuard::for_request(&Request::Capabilities);
        self.state = None;
        self.report = None;
        self.last_checkpoint = 0;
        self.open_checkpoint = None;
    }

    fn fail<T>(&mut self, error: ClientError) -> Result<T, ClientError> {
        self.phase = Phase::Failed;
        self.end_request();
        Err(error)
    }

    /// Why `prompt` can't be asked now, if it can't (see the module
    /// documentation).
    fn refuse_prompt(&self, prompt: &Prompt, running: &Running) -> Option<&'static str> {
        if !running.may_prompt {
            return Some("a prompt during a request that never asks the user");
        }
        if self.open_prompt.is_some() {
            return Some("a prompt while another one is open");
        }
        if prompt.is_skippable() && !running.may_skip {
            return Some("a prompt to skip during a request that has nothing to skip");
        }
        let sends_order = running.sends_order;
        match prompt {
            Prompt::PayeeVerification(_) if !sends_order => Some("a payee warning during a request sending no order"),
            Prompt::Tan(TanPrompt { payee_check: Some(_), .. })
            | Prompt::Decoupled(DecoupledPrompt { payee_check: Some(_), .. })
                if !sends_order =>
            {
                Some("a payee check during a request sending no order")
            }
            Prompt::Secret(secret) => match &secret.login {
                Some(login) if Some(login) != self.login.as_ref() => Some("a PIN prompt for another login"),
                _ => None,
            },
            Prompt::Credential(_) if !running.plugin => Some("a credential prompt during a request of no plugin"),
            Prompt::OpenLink(_) if !running.plugin => Some("a link prompt during a request of no plugin"),
            Prompt::SignIn(_) if !running.plugin => Some("a sign-in during a request of no plugin"),
            Prompt::Credential(credential) if Some(&credential.login) != self.login.as_ref() => {
                Some("a credential prompt for another login")
            }
            _ => None,
        }
    }

    /// Checks the service's handshake reply (the payload of its first
    /// frame).
    pub fn receive_handshake(&mut self, payload: &[u8]) -> Result<(), ClientError> {
        if self.phase != Phase::Handshake {
            return self.fail(ClientError::Protocol("second handshake"));
        }
        match HandshakeReply::decode(payload) {
            None => self.fail(ClientError::BadHandshake),
            Some(reply) if !reply.accepted || reply.version != PROTOCOL_VERSION => {
                self.fail(ClientError::VersionMismatch { service: reply.version })
            }
            Some(_) => {
                self.phase = Phase::AwaitingReady;
                Ok(())
            }
        }
    }

    /// Checks a (decoded, validated) service message against the session.
    pub fn receive(&mut self, message: ServiceMessage) -> Result<ClientEvent, ClientError> {
        let handled = match (self.phase, message) {
            (Phase::AwaitingReady, ServiceMessage::Ready { backend, sandbox, plugin }) => {
                let expected = match &self.plugin {
                    None => plugin.is_none(),
                    Some(expected) => {
                        self.plugin_sent && plugin.as_ref() == Some(expected) && backend == expected.plugin.backend_id()
                    }
                };
                if !expected {
                    return self.fail(ClientError::Protocol("the service runs another plugin than it was sent"));
                }
                self.backend = Some(backend.clone());
                self.sandbox = Some(sandbox);
                self.phase = Phase::Idle;
                Ok(ClientEvent::Ready(backend))
            }
            (Phase::Failed, _) => return Err(ClientError::NotReady),
            (Phase::Running(running), message) if request_of(&message) == Some(running.id) => {
                self.receive_running(running, message)
            }
            _ => Err(ClientError::Protocol("unexpected message")),
        };
        handled.or_else(|error| self.fail(error))
    }

    /// A message for the running request (see [`ClientSession::receive`]).
    fn receive_running(&mut self, running: Running, message: ServiceMessage) -> Result<ClientEvent, ClientError> {
        match message {
            ServiceMessage::Event { event, .. } => self.event(running, event),
            ServiceMessage::Prompt { prompt, body, .. } => self.prompt(running, prompt, body),
            ServiceMessage::PromptClosed { prompt, .. } => self.prompt_closed(prompt),
            ServiceMessage::Statement { account, statement, .. } => {
                self.documents.add(account, statement).map(|()| ClientEvent::Received)
            }
            ServiceMessage::Transactions { account, transactions, .. } => {
                self.ahead.add_transactions(account, transactions).map(|()| ClientEvent::Received)
            }
            ServiceMessage::DepotMovements { account, movements, .. } => {
                self.ahead.add_movements(account, movements).map(|()| ClientEvent::Received)
            }
            ServiceMessage::HeldOrders { account, orders, .. } => {
                self.ahead.add_held_orders(account, orders).map(|()| ClientEvent::Received)
            }
            ServiceMessage::TableRows { rows, .. } if running.reads_file => {
                self.ahead.add_rows(rows).map(|()| ClientEvent::Received)
            }
            ServiceMessage::TableRows { .. } => {
                Err(ClientError::Protocol("table rows for a request that reads no file"))
            }
            ServiceMessage::State { state, .. } => self.state(state),
            ServiceMessage::LoginReport { report, .. } => self.login_report(running, report),
            ServiceMessage::Checkpoint { id, .. } => self.checkpoint(running, id),
            ServiceMessage::Response { outcome, .. } => self.response(running, outcome),
            ServiceMessage::Ready { .. } => Err(ClientError::Protocol("unexpected message")),
        }
    }

    fn event(&self, running: Running, event: Event) -> Result<ClientEvent, ClientError> {
        if let Event::PinChecked { login, .. } = &event {
            if Some(login) != self.login.as_ref() {
                return Err(ClientError::Protocol("a PIN verdict for another login"));
            }
        }
        if matches!(event, Event::ConsentExpires { .. }) && !running.plugin {
            return Err(ClientError::Protocol("a consent's end during a request of no plugin"));
        }
        Ok(ClientEvent::Event(event))
    }

    fn prompt(&mut self, running: Running, prompt: PromptId, body: Prompt) -> Result<ClientEvent, ClientError> {
        if prompt.0 <= self.last_prompt {
            return Err(ClientError::Protocol("prompt ids must increase"));
        }
        if let Some(problem) = self.refuse_prompt(&body, &running) {
            return Err(ClientError::Protocol(problem));
        }
        if self.plugin.is_some() && !PromptClass::of(&body).is_some_and(|class| self.budget.admit(class)) {
            return Err(ClientError::Protocol("more prompts than a plugin may ask in one operation"));
        }
        self.last_prompt = prompt.0;
        self.open_prompt = Some(prompt);
        self.payee_warning_open = matches!(&body, Prompt::PayeeVerification(prompt) if prompt.is_warning());
        Ok(ClientEvent::Prompt { id: prompt, prompt: body })
    }

    fn prompt_closed(&mut self, prompt: PromptId) -> Result<ClientEvent, ClientError> {
        if prompt.0 > self.last_prompt {
            return Err(ClientError::Protocol("closing of an unknown prompt"));
        }
        // It may have been answered meanwhile; that's fine.
        if self.open_prompt == Some(prompt) {
            self.close_prompt();
        }
        Ok(ClientEvent::PromptClosed(prompt))
    }

    fn state(&mut self, state: BackendState) -> Result<ClientEvent, ClientError> {
        // A request can only return the state of its own login: storing
        // another would let e.g. a helper taken over by an imported file
        // replace a real login's state.
        self.state_guard.admit(&state.login).map_err(ClientError::Protocol)?;
        if Some(&state.backend) != self.backend.as_ref() {
            return Err(ClientError::Protocol("state of another backend"));
        }
        // The latest replaces the earlier ones.
        self.state = Some(state);
        Ok(ClientEvent::Received)
    }

    fn login_report(&mut self, running: Running, report: LoginReport) -> Result<ClientEvent, ClientError> {
        if !running.may_report {
            return Err(ClientError::Protocol("a login report from a request without a login"));
        }
        if self.report.is_some() {
            return Err(ClientError::Protocol("a second login report"));
        }
        self.report = Some(report);
        Ok(ClientEvent::Received)
    }

    fn checkpoint(&mut self, running: Running, id: CheckpointId) -> Result<ClientEvent, ClientError> {
        if !running.may_checkpoint {
            return Err(ClientError::Protocol("a checkpoint during a request that never checkpoints"));
        }
        if self.open_prompt.is_some() {
            return Err(ClientError::Protocol("a checkpoint while a prompt is open"));
        }
        if id.0 <= self.last_checkpoint {
            return Err(ClientError::Protocol("checkpoint ids must increase"));
        }
        self.last_checkpoint = id.0;
        self.open_checkpoint = Some(id);
        Ok(ClientEvent::Checkpoint { id, state: self.state.take(), statements: self.documents.take() })
    }

    fn response(
        &mut self,
        running: Running,
        mut outcome: Result<Response, BankError>,
    ) -> Result<ClientEvent, ClientError> {
        if outcome.as_ref().is_ok_and(|response| !running.expects.accepts(response)) {
            return Err(ClientError::Protocol("a response that doesn't answer the request"));
        }
        if outcome.as_ref().is_ok_and(|response| !ExpectedLogin::fits(self.plugin_login.as_ref(), response)) {
            return Err(ClientError::Protocol("a plugin login other than the request's"));
        }
        if !self.documents.received.is_empty() {
            return Err(ClientError::Protocol("statement documents no checkpoint stored"));
        }
        std::mem::take(&mut self.ahead).merge_into(&mut outcome)?;
        if let Ok(response) = &mut outcome {
            self.record_payee_decision(response);
        }
        let (state, report) = (self.state.take(), self.report.take());
        self.phase = Phase::Idle;
        self.end_request();
        Ok(ClientEvent::Finished { outcome, state, report })
    }

    /// Starts `request` with the backend's `state` on behalf of `client`;
    /// returns the message to send.
    pub fn start(
        &mut self,
        request: Request,
        state: Option<BackendState>,
        settled: Vec<String>,
        client: ClientInfo,
    ) -> Result<ClientMessage, ClientError> {
        if self.phase != Phase::Idle {
            return Err(ClientError::NotReady);
        }
        if !self.serves(&request) {
            return Err(ClientError::WrongPlugin);
        }
        if let Some(state) = &state {
            if Some(&state.backend) != self.backend.as_ref() {
                return Err(ClientError::WrongBackend);
            }
            if request.state_login() != StateLogin::Existing(state.login.as_str()) {
                return Err(ClientError::WrongLogin);
            }
        }
        self.last_request += 1;
        let id = RequestId(self.last_request);
        self.phase = Phase::Running(Running {
            id,
            expects: request.expected_response(),
            may_prompt: request.may_prompt(),
            sends_order: request.sends_order(),
            may_checkpoint: request.may_checkpoint(),
            may_skip: request.may_skip(),
            may_report: matches!(request.state_login(), StateLogin::Existing(_)),
            reads_file: matches!(request, Request::ImportFile(_)),
            plugin: request.connection_kind().is_some_and(|kind| kind.plugin().is_some()),
        });
        self.end_request();
        self.state_guard = StateGuard::for_request(&request);
        self.documents = Documents::for_request(&request);
        self.login = request.login_ref().map(str::to_owned);
        self.plugin_login = request.expected_plugin_login();
        self.payee_warning_approved = false;
        self.budget = PromptBudget::default();
        Ok(ClientMessage::Request { id, state, settled, client, request })
    }

    /// The message carrying the answer to an open prompt; `None` if the
    /// prompt is no longer open (expired, or the request finished), in
    /// which case nothing must be sent.
    pub fn answer(&mut self, prompt: PromptId, answer: Answer) -> Option<ClientMessage> {
        if self.open_prompt != Some(prompt) {
            return None;
        }
        if self.payee_warning_open && matches!(answer, Answer::Approved) {
            self.payee_warning_approved = true;
        }
        self.close_prompt();
        Some(ClientMessage::Answer { prompt, answer })
    }

    /// The message answering checkpoint `id`: `stored` says whether the
    /// app stored everything it got so far durably. `None` if the
    /// checkpoint is no longer open (the request finished, or a later one
    /// replaced it after the service gave up waiting), in which case nothing
    /// must be sent.
    pub fn checkpoint_done(&mut self, id: CheckpointId, stored: bool) -> Option<ClientMessage> {
        let Phase::Running(Running { id: request, .. }) = self.phase else {
            return None;
        };
        if self.open_checkpoint != Some(id) {
            return None;
        }
        self.open_checkpoint = None;
        Some(ClientMessage::CheckpointDone { request, id, stored })
    }

    /// Puts into an order's result whether the user accepted the bank's
    /// payee warning, as they answered it here: the app's evidence of that
    /// decision never comes from the helper.
    fn record_payee_decision(&self, response: &mut Response) {
        let reported = match response {
            Response::Order(result) => &mut result.payee_warning_accepted,
            _ => return,
        };
        if *reported != self.payee_warning_approved {
            log::warn!(
                "the bank helper reported the payee warning as {}accepted, but the user's answer says otherwise",
                if *reported { "" } else { "not " }
            );
        }
        *reported = self.payee_warning_approved;
    }

    /// The message cancelling the running request, if one is running.
    pub fn cancel(&self) -> Option<ClientMessage> {
        match self.phase {
            Phase::Running(Running { id, .. }) => Some(ClientMessage::Cancel { request: id }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use kontofux_model::{PayeeVerification, Timestamp};

    use super::*;
    use crate::error::BankErrorKind;
    use crate::held::{AccountHeldOrders, HeldListing, HeldOrdersFetch, SyncHeldOrders};
    use crate::prompt::Severity;
    use crate::protocol::{SetupRequest, SetupResponse};
    use crate::types::{AccountStatements, AccountStatementsResult};
    use kontofux_model::BookingStatus;

    fn backend() -> BackendId {
        BackendId::new("fake").unwrap()
    }

    fn ready() -> ClientSession {
        let mut session = ClientSession::new();
        let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
        session.receive_handshake(&reply).unwrap();
        assert_eq!(session.sandbox(), None);
        let ready = ServiceMessage::Ready { backend: backend(), sandbox: SandboxReport::TurnedOff, plugin: None };
        assert_eq!(session.receive(ready), Ok(ClientEvent::Ready(backend())));
        assert_eq!(session.sandbox(), Some(&SandboxReport::TurnedOff));
        session
    }

    fn prompt() -> Prompt {
        Prompt::Decoupled(decoupled_prompt())
    }

    /// A request that may prompt and uses the backend state.
    fn running() -> (ClientSession, RequestId) {
        running_request(refresh_accounts())
    }

    /// A request with the connection's login.
    fn refresh_accounts() -> Request {
        Request::Setup(SetupRequest::RefreshAccounts { connection: connection() })
    }

    fn running_request(request: Request) -> (ClientSession, RequestId) {
        let login = request.connection_kind().and_then(|kind| kind.plugin());
        let mut session = match login {
            Some(login) => ready_plugin(loaded(login.signer.as_bytes()[0])),
            None => ready(),
        };
        let ClientMessage::Request { id, .. } = session.start(request, None, vec![], ClientInfo::default()).unwrap()
        else {
            panic!("not a request")
        };
        (session, id)
    }

    fn connection() -> crate::types::ConnectionRef {
        crate::types::ConnectionRef {
            kind: kontofux_model::ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "login".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: Some("1".into()),
        }
    }

    /// A statements request for two accounts.
    fn fetching_statements() -> (ClientSession, RequestId) {
        let accounts = vec![crate::types::AccountRef::default(); 2];
        let request = crate::types::StatementsRequest { accounts };
        running_request(Request::FetchStatements { connection: connection(), request })
    }

    fn payment(order_ref: u64) -> crate::orders::OrderRequest {
        crate::orders::OrderRequest::Transfer(crate::orders::PaymentRequest {
            order_ref,
            account: crate::types::AccountRef::default(),
            kind: crate::orders::PaymentKind::Standard,
            payee_name: "Erika".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: kontofux_model::Money::from_minor(100, kontofux_model::Currency::EUR),
            purpose: "Rent".into(),
            end_to_end_reference: "KFX1".into(),
        })
    }

    fn prepared() -> crate::orders::PreparedOrder {
        crate::orders::PreparedOrder {
            summary: crate::orders::OrderSummary {
                kind: crate::orders::OrderKind::Transfer(crate::orders::PaymentKind::Standard),
                account_iban: None,
                ordering_name: "Max".into(),
                payee_name: "Erika".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: kontofux_model::Money::from_minor(100, kontofux_model::Currency::EUR),
                purpose: "Rent".into(),
                end_to_end_reference: None,
                price: None,
            },
            conversions: vec![],
            recipe: vec![1],
        }
    }

    fn submitting(order_ref: u64) -> Request {
        Request::SubmitOrder { connection: connection(), order: payment(order_ref), prepared: prepared() }
    }

    fn payment_result(order_ref: u64, payee_warning_accepted: bool) -> Result<Response, BankError> {
        Ok(Response::Order(crate::orders::OrderResult {
            order_ref,
            outcome: crate::orders::PaymentOutcome::Accepted,
            payee_verification: None,
            payee_warning_accepted,
            instant_status: None,
            extras: kontofux_model::BankExtras::default(),
        }))
    }

    fn payee_prompt() -> Prompt {
        Prompt::PayeeVerification(crate::prompt::PayeeVerificationPrompt {
            bank_message: String::new(),
            check: crate::prompt::PayeeCheck { result: None, detail: String::new() },
        })
    }

    #[test]
    fn a_response_must_answer_its_request() {
        let (mut session, id) = running();
        let wrong =
            ServiceMessage::Response { request: id, outcome: Ok(Response::StandingOrders(HeldListing::all(vec![]))) };
        assert_eq!(session.receive(wrong), Err(ClientError::Protocol("a response that doesn't answer the request")));

        let sending = || running_request(submitting(5));
        let (mut session, id) = sending();
        let other_order = ServiceMessage::Response { request: id, outcome: payment_result(6, false) };
        assert!(matches!(session.receive(other_order), Err(ClientError::Protocol(_))));
        let (mut session, id) = sending();
        let ours = ServiceMessage::Response { request: id, outcome: payment_result(5, false) };
        assert!(matches!(session.receive(ours), Ok(ClientEvent::Finished { outcome: Ok(_), .. })));
        // Errors answer any request.
        let (mut session, id) = sending();
        let error = ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) };
        assert!(matches!(session.receive(error), Ok(ClientEvent::Finished { outcome: Err(_), .. })));
    }

    #[test]
    fn every_request_expects_its_own_response() {
        let setup = |request| Request::Setup(request);
        assert!(setup(SetupRequest::ListTanMedia { connection: connection() })
            .accepts(&Response::Setup(crate::SetupResponse::TanMedia(vec![]))));
        assert!(!setup(SetupRequest::ActivateLogin { connection: connection() })
            .accepts(&Response::Setup(crate::SetupResponse::TanMedia(vec![]))));
        assert!(Request::Capabilities.accepts(&Response::Capabilities(crate::types::Capabilities {
            backend: backend(),
            backend_name: String::new(),
            components: vec![],
            protocols: vec![],
            verification_of_payee: false,
            operations: crate::types::SupportedOperations::default(),
            tan_kinds: crate::types::SupportedTanKinds::default(),
        })));
        let prepare = Request::PrepareOrder { connection: connection(), order: payment(1) };
        assert!(prepare.accepts(&Response::Prepared(prepared())));
        assert!(!prepare.accepts(&payment_result(1, false).unwrap()));
    }

    /// Runs a payment whose single prompt (a payee warning, if `warned`)
    /// gets `answer`; returns whether the result says the warning was
    /// accepted, given what the helper claimed.
    fn recorded_payee_decision(warned: bool, answer: Answer, claimed: bool) -> bool {
        let (mut session, id) = running_request(submitting(5));
        if warned {
            session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: payee_prompt() }).unwrap();
            session.answer(PromptId(1), answer).unwrap();
        }
        let response = ServiceMessage::Response { request: id, outcome: payment_result(5, claimed) };
        let Ok(ClientEvent::Finished { outcome: Ok(Response::Order(result)), .. }) = session.receive(response) else {
            panic!("not finished")
        };
        result.payee_warning_accepted
    }

    #[test]
    fn whether_the_payee_warning_was_accepted_is_what_the_user_answered() {
        assert!(recorded_payee_decision(true, Answer::Approved, true));
        assert!(recorded_payee_decision(true, Answer::Approved, false), "the user did accept it");
        assert!(!recorded_payee_decision(true, Answer::Cancel, true));
        assert!(!recorded_payee_decision(false, Answer::Cancel, true), "no warning was shown");
        // Nor does confirming a match: there was nothing to be warned of.
        let (mut session, id) = running_request(submitting(5));
        let Prompt::PayeeVerification(mut matched) = payee_prompt() else { unreachable!() };
        matched.check.result = Some(PayeeVerification::Match);
        let body = Prompt::PayeeVerification(matched);
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body }).unwrap();
        session.answer(PromptId(1), Answer::Approved).unwrap();
        let response = ServiceMessage::Response { request: id, outcome: payment_result(5, true) };
        let Ok(ClientEvent::Finished { outcome: Ok(Response::Order(result)), .. }) = session.receive(response) else {
            panic!("not finished")
        };
        assert!(!result.payee_warning_accepted, "a match is no warning");
        // Approving another kind of prompt doesn't count.
        let (mut session, id) = running_request(submitting(5));
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: prompt() }).unwrap();
        session.answer(PromptId(1), Answer::CheckNow).unwrap();
        let response = ServiceMessage::Response { request: id, outcome: payment_result(5, true) };
        let Ok(ClientEvent::Finished { outcome: Ok(Response::Order(result)), .. }) = session.receive(response) else {
            panic!("not finished")
        };
        assert!(!result.payee_warning_accepted);
    }

    #[test]
    fn handshake_mismatches_are_reported() {
        let mut session = ClientSession::new();
        let reply = HandshakeReply { version: PROTOCOL_VERSION + 1, accepted: false }.encode();
        assert_eq!(
            session.receive_handshake(&reply),
            Err(ClientError::VersionMismatch { service: PROTOCOL_VERSION + 1 })
        );
        assert_eq!(ClientSession::new().receive_handshake(b"nonsense"), Err(ClientError::BadHandshake));
    }

    #[test]
    fn messages_before_ready_are_violations() {
        let mut session = ClientSession::new();
        let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
        session.receive_handshake(&reply).unwrap();
        let event = ServiceMessage::Event {
            request: RequestId(1),
            event: Event::Log { severity: Severity::Info, text: "x".into() },
        };
        assert!(matches!(session.receive(event), Err(ClientError::Protocol(_))));
        assert_eq!(
            session.receive(ServiceMessage::Ready {
                backend: backend(),
                sandbox: SandboxReport::TurnedOff,
                plugin: None
            }),
            Err(ClientError::NotReady)
        );
    }

    #[test]
    fn a_request_runs_until_its_response() {
        let (mut session, id) = running();
        assert!(session.is_running());
        assert_eq!(
            session.start(Request::Capabilities, None, vec![], ClientInfo::default()),
            Err(ClientError::NotReady)
        );
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) });
        assert!(
            matches!(finished, Ok(ClientEvent::Finished { outcome: Err(e), .. }) if e.kind == BankErrorKind::Cancelled)
        );
        assert!(!session.is_running());
        assert!(session.start(Request::Capabilities, None, vec![], ClientInfo::default()).is_ok());
    }

    #[test]
    fn messages_for_other_requests_are_violations() {
        let (mut session, id) = running();
        let stray = ServiceMessage::Response { request: RequestId(id.0 + 1), outcome: Err(BankError::cancelled()) };
        assert!(matches!(session.receive(stray), Err(ClientError::Protocol(_))));
        // The session is dead now.
        assert_eq!(
            session.start(Request::Capabilities, None, vec![], ClientInfo::default()),
            Err(ClientError::NotReady)
        );
    }

    #[test]
    fn prompts_are_answered_once_and_not_after_expiry() {
        let (mut session, id) = running();
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: prompt() }).unwrap();

        assert!(session.is_prompt_open(PromptId(1)));
        assert!(session.answer(PromptId(1), Answer::CheckNow).is_some());
        assert!(!session.is_prompt_open(PromptId(1)));
        assert!(session.answer(PromptId(1), Answer::CheckNow).is_none(), "only once");

        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(2), body: prompt() }).unwrap();
        session.receive(ServiceMessage::PromptClosed { request: id, prompt: PromptId(2) }).unwrap();
        assert!(session.answer(PromptId(2), Answer::CheckNow).is_none(), "expired");
        assert!(session.answer(PromptId(7), Answer::CheckNow).is_none(), "never asked");
    }

    /// Regression: any request accepted prompts, any number at once.
    #[test]
    fn only_one_prompt_is_open_at_a_time() {
        let (mut session, id) = running();
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: prompt() }).unwrap();
        let second = ServiceMessage::Prompt { request: id, prompt: PromptId(2), body: prompt() };
        assert_eq!(session.receive(second), Err(ClientError::Protocol("a prompt while another one is open")));
        assert!(session.answer(PromptId(1), Answer::CheckNow).is_none(), "the session is dead");
    }

    /// Regression: a helper parsing an imported file (or answering any
    /// other offline request) could ask for a PIN or TAN.
    #[test]
    fn offline_requests_get_no_prompts() {
        let import = Request::ImportFile(crate::types::ImportFileRequest::statement(
            Some(crate::types::FileFormat::Mt940),
            b":20:x".to_vec(),
        ));
        let read = Request::Setup(SetupRequest::ReadLogin { connection: connection() });
        for request in [import, Request::Capabilities, read] {
            let (mut session, id) = running_request(request);
            let pin = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: pin_prompt(Some("1")) };
            assert!(matches!(session.receive(pin), Err(ClientError::Protocol(_))));
        }
    }

    fn pin_prompt(login: Option<&str>) -> Prompt {
        Prompt::Secret(crate::prompt::SecretPrompt {
            text: String::new(),
            min_len: 0,
            max_len: 8,
            numeric: false,
            login: login.map(str::to_owned),
        })
    }

    /// Regression: a PIN prompt (or the bank's verdict on a PIN) could name
    /// any login, not just the one of the request's connection.
    #[test]
    fn pins_belong_to_the_requests_own_login() {
        for (login, accepted) in [(Some("1"), true), (None, true), (Some("2"), false)] {
            let (mut session, id) = running();
            let prompt = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: pin_prompt(login) };
            assert_eq!(session.receive(prompt).is_ok(), accepted, "{login:?}");
        }
        let verdict = |login: &str| ServiceMessage::Event {
            request: RequestId(1),
            event: Event::PinChecked { login: login.into(), accepted: true },
        };
        assert!(running().0.receive(verdict("1")).is_ok());
        assert!(matches!(running().0.receive(verdict("2")), Err(ClientError::Protocol(_))));
        // A request without a connection has no login at all.
        let (mut session, _) = running_request(Request::Capabilities);
        assert!(matches!(session.receive(verdict("1")), Err(ClientError::Protocol(_))));
    }

    #[test]
    fn payee_warnings_come_only_with_orders() {
        let (mut session, id) = running();
        let warning = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: payee_prompt() };
        assert!(matches!(session.receive(warning), Err(ClientError::Protocol(_))));
    }

    fn decoupled_prompt() -> DecoupledPrompt {
        DecoupledPrompt {
            text: "In your app".into(),
            polls_left: None,
            automatic: true,
            retry: false,
            payee_check: None,
            skippable: false,
        }
    }

    #[test]
    fn payee_checks_beside_a_challenge_come_only_with_orders() {
        let check =
            || Some(crate::prompt::PayeeCheck { result: Some(PayeeVerification::Match), detail: String::new() });
        let tan = Prompt::Tan(TanPrompt {
            text: "Bitte TAN".into(),
            challenge: crate::prompt::TanChallenge::Text,
            medium: None,
            payee_check: check(),
            min_len: 1,
            max_len: 6,
            numeric: true,
            skippable: false,
        });
        let approval = Prompt::Decoupled(DecoupledPrompt { payee_check: check(), ..decoupled_prompt() });
        for body in [tan, approval] {
            let (mut session, id) = running();
            let prompt = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: body.clone() };
            assert!(matches!(session.receive(prompt), Err(ClientError::Protocol(_))), "{body:?}");
            let (mut session, id) = sending();
            let prompt = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body };
            assert!(session.receive(prompt).is_ok());
        }
    }

    /// Only what comes along with a sync may be skipped, the statements and the
    /// lists of held orders that may ask for a TAN: a helper offering it
    /// elsewhere (a payment's TAN) breaks the protocol.
    #[test]
    fn only_what_comes_along_with_a_sync_may_be_skipped() {
        let skippable = Prompt::Decoupled(DecoupledPrompt { skippable: true, ..decoupled_prompt() });
        let sync = |statements, lists: Option<bool>| Request::FetchAccountData {
            connection: connection(),
            fetch: crate::types::FetchRequest {
                held_orders: lists
                    .map(|ask_for_tan| HeldOrdersFetch {
                        account: crate::types::AccountRef::default(),
                        standing_orders: true,
                        scheduled_transfers: false,
                        ask_for_tan,
                    })
                    .into_iter()
                    .collect(),
                instant_orders: vec![],
                accounts: vec![],
                statements: vec![crate::types::AccountRef::default(); statements],
                movements_without_tan: false,
            },
        };
        let statements = Request::FetchStatements {
            connection: connection(),
            request: crate::types::StatementsRequest { accounts: vec![crate::types::AccountRef::default()] },
        };
        let cases = [
            (sync(1, None), true),
            (sync(0, None), false),
            (sync(0, Some(true)), true),
            (sync(0, Some(false)), false),
            (statements, false),
            (refresh_accounts(), false),
        ];
        for (request, allowed) in cases {
            assert_eq!(request.may_skip(), allowed, "{request:?}");
            let (mut session, id) = running_request(request);
            let prompt = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: skippable.clone() };
            assert_eq!(session.receive(prompt).is_ok(), allowed);
        }
    }

    #[test]
    fn the_backend_may_close_an_open_prompt() {
        let (mut session, id) = running();
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: prompt() }).unwrap();
        assert_eq!(
            session.receive(ServiceMessage::PromptClosed { request: id, prompt: PromptId(1) }),
            Ok(ClientEvent::PromptClosed(PromptId(1)))
        );
        assert!(session.answer(PromptId(1), Answer::CheckNow).is_none(), "closed");
        let unknown = ServiceMessage::PromptClosed { request: id, prompt: PromptId(5) };
        assert!(matches!(session.receive(unknown), Err(ClientError::Protocol(_))));
    }

    #[test]
    fn prompts_close_when_the_request_finishes() {
        let (mut session, id) = running();
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: prompt() }).unwrap();
        session.receive(ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) }).unwrap();
        assert!(session.answer(PromptId(1), Answer::CheckNow).is_none());
    }

    #[test]
    fn prompt_ids_must_increase() {
        let (mut session, id) = running();
        session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(2), body: prompt() }).unwrap();
        let repeated = ServiceMessage::Prompt { request: id, prompt: PromptId(2), body: prompt() };
        assert!(matches!(session.receive(repeated), Err(ClientError::Protocol(_))));
    }

    /// A state of the login `login` ("1" is the login of [`running`]).
    fn login_state(login: &str, data: &[u8]) -> BackendState {
        BackendState {
            backend: backend(),
            login: login.into(),
            format: 1,
            data: data.to_vec(),
            captured_at: Timestamp(0),
        }
    }

    #[test]
    fn state_must_belong_to_the_announced_backend() {
        let other = BackendState { backend: BackendId::new("other").unwrap(), ..login_state("1", &[]) };
        let mut session = ready();
        let request = refresh_accounts();
        assert_eq!(
            session.start(request, Some(other.clone()), vec![], ClientInfo::default()),
            Err(ClientError::WrongBackend)
        );

        let (mut session, id) = running();
        let state = ServiceMessage::State { request: id, state: other };
        assert!(matches!(session.receive(state), Err(ClientError::Protocol(_))));
    }

    #[test]
    fn a_request_gets_only_the_state_of_its_own_login() {
        let mut session = ready();
        let own = refresh_accounts();
        assert_eq!(
            session.start(own, Some(login_state("2", &[])), vec![], ClientInfo::default()),
            Err(ClientError::WrongLogin)
        );
        assert_eq!(
            session.start(Request::Capabilities, Some(login_state("1", &[])), vec![], ClientInfo::default()),
            Err(ClientError::WrongLogin)
        );
        let message =
            session.start(refresh_accounts(), Some(login_state("1", &[1])), vec![], ClientInfo::default()).unwrap();
        assert!(matches!(message, ClientMessage::Request { state: Some(state), .. } if state.login == "1"));
    }

    #[test]
    fn stateless_requests_must_not_return_state() {
        let mut session = ready();
        let ClientMessage::Request { id, .. } =
            session.start(Request::Capabilities, None, vec![], ClientInfo::default()).unwrap()
        else {
            panic!("not a request")
        };

        let state = ServiceMessage::State { request: id, state: login_state("1", &[1]) };
        assert!(matches!(session.receive(state), Err(ClientError::Protocol(_))));
        // The session is dead now.
        assert_eq!(
            session.start(Request::Capabilities, None, vec![], ClientInfo::default()),
            Err(ClientError::NotReady)
        );
    }

    #[test]
    fn a_request_returns_only_states_of_its_own_login() {
        let (mut session, id) = running();
        let foreign = ServiceMessage::State { request: id, state: login_state("2", &[1]) };
        assert_eq!(session.receive(foreign), Err(ClientError::Protocol("the backend state of another login")));

        // A new login: whichever it is, but always the same one.
        let create =
            Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: connection().kind, login: None });
        let (mut session, id) = running_request(create);
        session.receive(ServiceMessage::State { request: id, state: login_state("9", &[1]) }).unwrap();
        session.receive(ServiceMessage::State { request: id, state: login_state("9", &[2]) }).unwrap();
        let second = ServiceMessage::State { request: id, state: login_state("8", &[1]) };
        assert_eq!(session.receive(second), Err(ClientError::Protocol("backend states of two new logins")));
    }

    #[test]
    fn the_latest_state_of_a_request_is_the_one_kept() {
        let (mut session, id) = running();
        for data in [[1], [2]] {
            let state = ServiceMessage::State { request: id, state: login_state("1", &data) };
            assert_eq!(session.receive(state), Ok(ClientEvent::Received));
        }
        let response = ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) };

        assert!(matches!(
            session.receive(response),
            Ok(ClientEvent::Finished { state: Some(received), .. }) if received == login_state("1", &[2])
        ));
    }

    fn report() -> crate::types::LoginReport {
        crate::types::LoginReport::default()
    }

    #[test]
    fn the_login_report_comes_with_the_response() {
        let (mut session, id) = running();
        let message = ServiceMessage::LoginReport { request: id, report: report() };
        assert_eq!(session.receive(message), Ok(ClientEvent::Received));
        let response = ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) };

        let finished = session.receive(response);

        assert!(matches!(finished, Ok(ClientEvent::Finished { report: Some(received), .. }) if received == report()));
    }

    #[test]
    fn a_login_report_is_refused_without_a_login_and_twice() {
        let lookup = Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() });
        let create =
            Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: connection().kind, login: None });
        for request in [lookup, create] {
            let (mut session, id) = running_request(request);
            let message = ServiceMessage::LoginReport { request: id, report: report() };
            assert!(matches!(session.receive(message), Err(ClientError::Protocol(_))));
        }
        let (mut session, id) = running();
        session.receive(ServiceMessage::LoginReport { request: id, report: report() }).unwrap();
        let second = session.receive(ServiceMessage::LoginReport { request: id, report: report() });
        assert_eq!(second, Err(ClientError::Protocol("a second login report")));
    }

    /// A request that may checkpoint (it sends an order).
    fn sending() -> (ClientSession, RequestId) {
        running_request(submitting(5))
    }

    fn checkpoint(request: RequestId, id: u32) -> ServiceMessage {
        ServiceMessage::Checkpoint { request, id: CheckpointId(id) }
    }

    #[test]
    fn a_checkpoint_hands_over_the_state_received_so_far() {
        let (mut session, id) = sending();
        session.receive(ServiceMessage::State { request: id, state: login_state("1", &[1]) }).unwrap();

        let event = session.receive(checkpoint(id, 1)).unwrap();

        let state = Some(login_state("1", &[1]));
        assert_eq!(event, ClientEvent::Checkpoint { id: CheckpointId(1), state, statements: vec![] });
        assert_eq!(
            session.checkpoint_done(CheckpointId(1), true),
            Some(ClientMessage::CheckpointDone { request: id, id: CheckpointId(1), stored: true })
        );
        assert_eq!(session.checkpoint_done(CheckpointId(1), true), None, "answered once");
        // Nothing new since: the next checkpoint and the response carry no state.
        assert_eq!(
            session.receive(checkpoint(id, 2)),
            Ok(ClientEvent::Checkpoint { id: CheckpointId(2), state: None, statements: vec![] })
        );
        let response = ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) };
        assert!(matches!(session.receive(response), Ok(ClientEvent::Finished { state: None, .. })));
        assert_eq!(session.checkpoint_done(CheckpointId(2), true), None, "the request is over");
    }

    #[test]
    fn only_requests_that_may_checkpoint_do() {
        let (mut session, id) = running();
        assert_eq!(
            session.receive(checkpoint(id, 1)),
            Err(ClientError::Protocol("a checkpoint during a request that never checkpoints"))
        );
        let (mut session, id) = fetching_statements();
        assert!(matches!(session.receive(checkpoint(id, 1)), Ok(ClientEvent::Checkpoint { .. })));
    }

    #[test]
    fn checkpoint_ids_must_increase() {
        let (mut session, id) = sending();
        session.receive(checkpoint(id, 2)).unwrap();
        assert_eq!(session.receive(checkpoint(id, 2)), Err(ClientError::Protocol("checkpoint ids must increase")));
        let (mut session, id) = sending();
        session.receive(checkpoint(id, 2)).unwrap();
        assert!(session.receive(checkpoint(id, 1)).is_err());
    }

    #[test]
    fn no_checkpoint_while_a_prompt_is_open() {
        // The status requests of an approval need no checkpoint either: the
        // backend's record holds the approval until they are answered.
        for body in [payee_prompt(), prompt()] {
            let (mut session, id) = sending();
            session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(1), body }).unwrap();
            assert_eq!(
                session.receive(checkpoint(id, 1)),
                Err(ClientError::Protocol("a checkpoint while a prompt is open"))
            );
        }
    }

    #[test]
    fn a_later_checkpoint_replaces_one_the_service_gave_up_on() {
        let (mut session, id) = sending();
        session.receive(checkpoint(id, 1)).unwrap();
        session.receive(checkpoint(id, 2)).unwrap();
        assert_eq!(session.checkpoint_done(CheckpointId(1), true), None);
        assert!(session.checkpoint_done(CheckpointId(2), false).is_some());
    }

    fn statement(byte: u8) -> Statement {
        Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: vec![byte; 4],
            year: None,
            number: None,
            period_start: None,
            period_end: None,
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn statements_response(accounts: usize) -> Result<Response, BankError> {
        let result = AccountStatementsResult {
            account: crate::types::AccountRef::default(),
            outcome: Ok(AccountStatements::default()),
        };
        Ok(Response::Statements(vec![result; accounts]))
    }

    fn document(id: RequestId, account: u32, byte: u8) -> ServiceMessage {
        ServiceMessage::Statement { request: id, account, statement: statement(byte) }
    }

    #[test]
    fn statement_documents_go_to_the_app_with_the_checkpoint_that_stores_them() {
        let (mut session, id) = fetching_statements();
        for (account, byte) in [(1, 1), (0, 2)] {
            assert_eq!(session.receive(document(id, account, byte)), Ok(ClientEvent::Received));
        }
        let Ok(ClientEvent::Checkpoint { statements, .. }) = session.receive(checkpoint(id, 1)) else {
            panic!("no checkpoint");
        };
        assert_eq!(statements, [(1, statement(1)), (0, statement(2))]);
        session.checkpoint_done(CheckpointId(1), true).unwrap();

        session.receive(document(id, 1, 3)).unwrap();
        let Ok(ClientEvent::Checkpoint { statements, .. }) = session.receive(checkpoint(id, 2)) else {
            panic!("no checkpoint");
        };
        assert_eq!(statements, [(1, statement(3))], "each document once");
        session.checkpoint_done(CheckpointId(2), true).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: statements_response(2) });
        assert!(matches!(finished, Ok(ClientEvent::Finished { outcome: Ok(Response::Statements(_)), .. })));
    }

    #[test]
    fn statement_documents_belong_to_an_account_of_a_statements_request_and_a_checkpoint() {
        let (mut session, id) = fetching_statements();
        assert!(matches!(session.receive(document(id, 2, 1)), Err(ClientError::Protocol(_))), "no third account");

        let (mut session, id) = sending();
        assert!(
            matches!(session.receive(document(id, 0, 1)), Err(ClientError::Protocol(_))),
            "not a statements request"
        );

        let (mut session, id) = fetching_statements();
        session.receive(document(id, 0, 1)).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: statements_response(2) });
        assert!(matches!(finished, Err(ClientError::Protocol(_))), "never stored by a checkpoint");
    }

    #[test]
    fn statement_documents_of_one_checkpoint_are_bounded() {
        let (mut session, id) = fetching_statements();
        let big = Statement { data: vec![0; validate::MAX_DOCUMENT_LEN], ..statement(0) };
        let fits = validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT / validate::MAX_DOCUMENT_LEN;
        let message = || ServiceMessage::Statement { request: id, account: 0, statement: big.clone() };
        for _ in 0..fits {
            assert_eq!(session.receive(message()), Ok(ClientEvent::Received));
        }
        assert!(matches!(session.receive(message()), Err(ClientError::Protocol(_))));
    }

    /// A document's size counts what the bank says about it, which the app
    /// stores in its database: tiny documents with long texts fill a
    /// checkpoint too.
    #[test]
    fn what_is_said_about_documents_counts_toward_their_bound() {
        use kontofux_model::extras::keys;
        let (mut session, id) = fetching_statements();
        let mut said = kontofux_model::BankExtras::builder();
        for key in [keys::CLOSING_INFORMATION, keys::TERMS, keys::ADVERTISEMENT] {
            said.text(key, &*"x".repeat(128 << 10));
        }
        let wordy = Statement { extras: said.build(), ..statement(0) };
        let fits = validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT / wordy.stored_len();
        assert!(fits < validate::MAX_STATEMENTS_PER_CHECKPOINT);
        let message = || ServiceMessage::Statement { request: id, account: 0, statement: wordy.clone() };
        for _ in 0..fits {
            assert_eq!(session.receive(message()), Ok(ClientEvent::Received));
        }
        assert!(matches!(session.receive(message()), Err(ClientError::Protocol(_))));
    }

    /// Regression: only one checkpoint's documents were bounded, so a helper
    /// taken over could have the app store 64 GiB in one request.
    #[test]
    fn statement_documents_of_one_request_are_bounded_in_total() {
        let (mut session, id) = fetching_statements();
        let big = Statement { data: vec![0; validate::MAX_DOCUMENT_LEN], ..statement(0) };
        let message = || ServiceMessage::Statement { request: id, account: 0, statement: big.clone() };
        let fits = validate::MAX_STATEMENT_BYTES_PER_REQUEST / validate::MAX_DOCUMENT_LEN;
        for checkpoint_id in 1..=u32::try_from(fits).unwrap() {
            assert_eq!(session.receive(message()), Ok(ClientEvent::Received));
            session.receive(checkpoint(id, checkpoint_id)).unwrap();
            session.checkpoint_done(CheckpointId(checkpoint_id), true).unwrap();
        }
        assert_eq!(session.receive(message()), Err(ClientError::Protocol("too many statement documents")));
    }

    fn remote_transaction(bank_ref: &str) -> RemoteTransaction {
        let day = kontofux_model::Date::new(2026, 5, 4).unwrap();
        RemoteTransaction {
            booking_date: day,
            value_date: None,
            amount: kontofux_model::Money::from_minor(-100, kontofux_model::Currency::EUR),
            status: BookingStatus::Booked,
            counterparty_name: None,
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: "Miete".into(),
            end_to_end_reference: None,
            customer_reference: None,
            mandate_reference: None,
            creditor_id: None,
            purpose_code: None,
            transaction_code: None,
            booking_key: None,
            booking_text: None,
            text_key_extension: None,
            primanota_number: None,
            batch_reference: None,
            return_reason: None,
            bank_ref: Some(bank_ref.into()),
            external_id: None,
            extras: kontofux_model::BankExtras::default(),
        }
    }

    /// A running fetch, and its response: account 0 with an (empty)
    /// transaction list, account 1 failed, account 2 without a list.
    fn fetching_account_data() -> (ClientSession, RequestId, Result<Response, BankError>) {
        let account = crate::types::AccountRef::default();
        let fetch = crate::types::AccountFetch {
            account: account.clone(),
            balances: true,
            transactions: None,
            holdings: false,
            pending_list: true,
            depot_movements: None,
        };
        let request = Request::FetchAccountData {
            connection: connection(),
            fetch: crate::types::FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![fetch],
                movements_without_tan: false,
                statements: vec![],
            },
        };
        let (session, id) = running_request(request);
        let data = |transactions| crate::types::AccountData {
            booked_balance: None,
            available_balance: None,
            transactions,
            read_range: None,
            incomplete: false,
            pending: kontofux_model::PendingReport::Listed,
            pending_list_failure: None,
            skipped_entries: 0,
            holdings: None,
            depot_movements: None,
            balance_details: kontofux_model::BankExtras::default(),
            statements: Vec::new(),
            movements_need_tan: false,
        };
        let result = |outcome| crate::types::AccountFetchResult { account: account.clone(), outcome };
        let results =
            vec![result(Ok(data(Some(Vec::new())))), result(Err(BankError::cancelled())), result(Ok(data(None)))];
        let response = Response::AccountData(results.into());
        (session, id, Ok(response))
    }

    #[test]
    fn transactions_are_put_back_into_their_account_in_order() {
        let (mut session, id, response) = fetching_account_data();
        for batch in [vec![remote_transaction("1"), remote_transaction("2")], vec![remote_transaction("3")]] {
            let message = ServiceMessage::Transactions { request: id, account: 0, transactions: batch };
            assert_eq!(session.receive(message), Ok(ClientEvent::Received));
        }
        let Ok(ClientEvent::Finished { outcome: Ok(Response::AccountData(results)), .. }) =
            session.receive(ServiceMessage::Response { request: id, outcome: response })
        else {
            panic!("not finished")
        };
        let refs: Vec<_> = results.accounts[0]
            .outcome
            .as_ref()
            .unwrap()
            .transactions
            .as_ref()
            .unwrap()
            .iter()
            .map(|t| t.bank_ref.clone().unwrap())
            .collect();
        assert_eq!(refs, ["1", "2", "3"]);
    }

    #[test]
    fn transactions_must_belong_to_an_account_with_a_list() {
        for account in [1, 2, 3] {
            let (mut session, id, response) = fetching_account_data();
            let batch = vec![remote_transaction("1")];
            session.receive(ServiceMessage::Transactions { request: id, account, transactions: batch }).unwrap();
            let finished = session.receive(ServiceMessage::Response { request: id, outcome: response });
            assert_eq!(finished, Err(ClientError::Protocol("transactions for no account")), "{account}");
        }
        // Nor to a response without accounts.
        let (mut session, id) = running();
        let batch = vec![remote_transaction("1")];
        session.receive(ServiceMessage::Transactions { request: id, account: 0, transactions: batch }).unwrap();
        let finished = session.receive(ServiceMessage::Response {
            request: id,
            outcome: Ok(Response::Setup(SetupResponse::Accounts(vec![]))),
        });
        assert!(matches!(finished, Err(ClientError::Protocol(_))));
    }

    /// The service sends an error in place of a response it couldn't send,
    /// after the transactions: they are dropped with it.
    #[test]
    fn transactions_ahead_of_an_error_are_dropped() {
        let (mut session, id, _) = fetching_account_data();
        let batch = vec![remote_transaction("1")];
        session.receive(ServiceMessage::Transactions { request: id, account: 0, transactions: batch }).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) });
        assert!(matches!(finished, Ok(ClientEvent::Finished { outcome: Err(_), .. })));
    }

    #[test]
    fn transactions_are_bounded_in_total() {
        let mut ahead = Ahead::default();
        ahead.transactions.count = validate::MAX_TRANSACTIONS_TOTAL - 1;
        assert!(ahead.add_transactions(0, vec![remote_transaction("1"); 2]).is_err());
        assert!(ahead.add_transactions(0, vec![remote_transaction("1")]).is_ok());
        assert!(ahead.add_transactions(0, vec![remote_transaction("2")]).is_err());
    }

    /// Counted as they arrive, over transactions and movements: a helper
    /// can't fill the memory before its response is checked.
    #[test]
    fn what_is_said_about_transactions_is_bounded_in_total() {
        use kontofux_model::extras::keys;
        let mut ahead = Ahead::default();
        let mut extras = kontofux_model::BankExtras::builder();
        extras.text(keys::ULTIMATE_PARTY, "Shop");
        let extras = extras.build();
        let transaction = RemoteTransaction { extras: extras.clone(), ..remote_transaction("1") };
        ahead.extras = validate::MAX_EXTRAS_TOTAL - extras.size();
        assert!(ahead.add_transactions(0, vec![transaction.clone()]).is_ok());
        assert!(ahead.add_transactions(0, vec![remote_transaction("2")]).is_ok(), "nothing is said about it");
        assert!(ahead.add_transactions(0, vec![transaction]).is_err());
        let security = crate::types::RemoteSecurity { extras, ..movement("").security };
        let movement = RemoteSecurityMovement { security, ..movement("") };
        assert!(ahead.add_movements(0, vec![movement]).is_err());
    }

    fn movement(narrative: &str) -> RemoteSecurityMovement {
        RemoteSecurityMovement {
            security: crate::types::RemoteSecurity {
                isin: None,
                wkn: Some(kontofux_model::Wkn::new("A0B1C2").unwrap()),
                name: "Example Fund".into(),
                type_code: None,
                extras: kontofux_model::BankExtras::default(),
            },
            direction: crate::types::MovementDirection::Receipt,
            indicator: crate::types::MovementIndicator::Settlement,
            quantity: kontofux_model::Quantity {
                kind: kontofux_model::QuantityKind::Units,
                value: kontofux_model::Decimal::new(15, 1).unwrap(),
            },
            settlement: None,
            price: None,
            trade_date: Some(kontofux_model::Date::new(2026, 5, 4).unwrap()),
            settlement_date: None,
            reversal: false,
            narrative: narrative.into(),
            extras: kontofux_model::BankExtras::default(),
        }
    }

    /// A running fetch whose account 0 brought (empty) depot movements,
    /// account 2 none.
    fn fetching_depot_movements() -> (ClientSession, RequestId, Result<Response, BankError>) {
        let (session, id, response) = fetching_account_data();
        let Ok(Response::AccountData(mut results)) = response else { unreachable!() };
        let read_range = crate::types::DateRange { from: kontofux_model::Date::new(2026, 5, 1).unwrap(), to: None };
        if let Ok(data) = &mut results.accounts[0].outcome {
            data.depot_movements = Some(crate::types::RemoteDepotMovements {
                read_range,
                entries: vec![],
                incomplete: false,
                skipped: 0,
                statements: Vec::new(),
            });
        }
        (session, id, Ok(Response::AccountData(results)))
    }

    #[test]
    fn depot_movements_are_put_back_into_their_account_in_order() {
        let (mut session, id, response) = fetching_depot_movements();
        for batch in [vec![movement("1"), movement("2")], vec![movement("3")]] {
            let message = ServiceMessage::DepotMovements { request: id, account: 0, movements: batch };
            assert_eq!(session.receive(message), Ok(ClientEvent::Received));
        }
        let Ok(ClientEvent::Finished { outcome: Ok(Response::AccountData(results)), .. }) =
            session.receive(ServiceMessage::Response { request: id, outcome: response })
        else {
            panic!("not finished")
        };
        let movements = results.accounts[0].outcome.as_ref().unwrap().depot_movements.as_ref().unwrap();
        let narratives: Vec<_> = movements.entries.iter().map(|m| m.narrative.as_str()).collect();
        assert_eq!(narratives, ["1", "2", "3"]);
    }

    #[test]
    fn depot_movements_must_belong_to_an_account_with_a_list() {
        for account in [1, 2, 3] {
            let (mut session, id, response) = fetching_depot_movements();
            let batch = vec![movement("1")];
            session.receive(ServiceMessage::DepotMovements { request: id, account, movements: batch }).unwrap();
            let finished = session.receive(ServiceMessage::Response { request: id, outcome: response });
            assert_eq!(finished, Err(ClientError::Protocol("depot movements for no account")), "{account}");
        }
    }

    #[test]
    fn depot_movements_are_bounded_in_total() {
        let mut ahead = Ahead::default();
        ahead.movements.count = validate::MAX_DEPOT_MOVEMENTS - 1;
        assert!(ahead.add_movements(0, vec![movement("1"); 2]).is_err());
        assert!(ahead.add_movements(0, vec![movement("1")]).is_ok());
        assert!(ahead.add_movements(0, vec![movement("2")]).is_err());
    }

    fn listed_order(reference: Option<&str>) -> kontofux_model::ListedStandingOrder {
        kontofux_model::ListedStandingOrder {
            payment: kontofux_model::HeldPayment {
                payee_name: "Erika Mustermann".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: kontofux_model::Money::from_minor(100, kontofux_model::Currency::EUR),
                purpose: "Miete".into(),
                end_to_end_reference: None,
            },
            schedule: kontofux_model::StandingOrderSchedule {
                period: kontofux_model::StandingOrderPeriod::Monthly,
                cycle: 1,
                execution_day: 1,
                first_execution: None,
                last_execution: None,
            },
            suspension: None,
            change: kontofux_model::Availability::Offered,
            suspend: kontofux_model::Availability::Offered,
            delete: kontofux_model::Availability::Offered,
            backend_ref: reference.map(str::to_owned),
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn held(count: usize, reference: Option<&str>) -> HeldOrdersBatch {
        HeldOrdersBatch::StandingOrders(vec![listed_order(reference); count])
    }

    /// A running sync that asks for the standing orders of two accounts, and
    /// its response with an (empty) list for the second one only.
    fn fetching_held_orders() -> (ClientSession, RequestId, Result<Response, BankError>) {
        let (_, _, mut response) = fetching_account_data();
        let account = crate::types::AccountRef::default();
        let fetch = crate::types::FetchRequest {
            accounts: vec![crate::types::AccountFetch {
                account: account.clone(),
                balances: true,
                transactions: None,
                pending_list: false,
                holdings: false,
                depot_movements: None,
            }],
            instant_orders: vec![],
            held_orders: vec![
                HeldOrdersFetch {
                    account: account.clone(),
                    standing_orders: true,
                    scheduled_transfers: false,
                    ask_for_tan: false
                };
                2
            ],
            statements: vec![],
            movements_without_tan: false,
        };
        let (session, id) = running_request(Request::FetchAccountData { connection: connection(), fetch });
        if let Ok(Response::AccountData(data)) = &mut response {
            data.held_orders = [SyncHeldOrders::NeedsTan, SyncHeldOrders::Read(HeldListing::all(vec![]))]
                .map(|outcome| AccountHeldOrders {
                    account: account.clone(),
                    standing_orders: Some(outcome),
                    scheduled_transfers: None,
                })
                .into();
        }
        (session, id, response)
    }

    #[test]
    fn held_orders_are_put_back_into_their_list() {
        let (mut session, id, response) = fetching_held_orders();
        for count in [2, 1] {
            let message = ServiceMessage::HeldOrders { request: id, account: 1, orders: held(count, None) };
            assert_eq!(session.receive(message), Ok(ClientEvent::Received));
        }
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: response }).unwrap();
        let ClientEvent::Finished { outcome: Ok(Response::AccountData(data)), .. } = finished else {
            panic!("not finished")
        };
        assert_eq!(data.held_orders[0].standing_orders, Some(SyncHeldOrders::NeedsTan));
        let listing = data.held_orders[1].standing_orders.as_ref().and_then(SyncHeldOrders::listing).unwrap();
        assert_eq!(listing.orders, vec![listed_order(None); 3]);
    }

    #[test]
    fn held_orders_must_belong_to_a_list_of_the_response() {
        let transfers = HeldOrdersBatch::ScheduledTransfers(vec![]);
        for (account, orders) in [(0, held(1, None)), (2, held(1, None)), (1, transfers)] {
            let (mut session, id, response) = fetching_held_orders();
            session.receive(ServiceMessage::HeldOrders { request: id, account, orders }).unwrap();
            let finished = session.receive(ServiceMessage::Response { request: id, outcome: response });
            assert_eq!(finished, Err(ClientError::Protocol("held orders for no list")), "{account}");
        }
        let request = || Request::ListStandingOrders { connection: connection(), account: Default::default() };
        for (account, fits) in [(0, true), (1, false)] {
            let (mut session, id) = running_request(request());
            session
                .receive(ServiceMessage::HeldOrders { request: id, account, orders: held(1, Some("STO-1")) })
                .unwrap();
            let outcome = Ok(Response::StandingOrders(HeldListing::all(vec![])));
            assert_eq!(session.receive(ServiceMessage::Response { request: id, outcome }).is_ok(), fits, "{account}");
        }
    }

    /// A reference names an order to change or delete: a sync's list is for
    /// looking at.
    #[test]
    fn a_sync_brings_no_references_of_held_orders() {
        let (mut session, id, response) = fetching_held_orders();
        session
            .receive(ServiceMessage::HeldOrders { request: id, account: 1, orders: held(1, Some("STO-1")) })
            .unwrap();
        assert!(session.receive(ServiceMessage::Response { request: id, outcome: response }).is_err());
    }

    #[test]
    fn held_orders_are_bounded_as_they_arrive() {
        let mut ahead = Ahead { held_count: validate::MAX_HELD_ORDERS_TOTAL - 1, ..Ahead::default() };
        assert!(ahead.add_held_orders(0, held(1, None)).is_ok());
        assert!(ahead.add_held_orders(0, held(1, None)).is_err());

        let mut ahead = Ahead { held_references: validate::MAX_HELD_REFS_TOTAL - 5, ..Ahead::default() };
        assert!(ahead.add_held_orders(0, held(1, Some("STO-1"))).is_ok());
        assert!(ahead.add_held_orders(0, held(1, Some("1"))).is_err());
    }

    #[test]
    fn cancel_names_the_running_request() {
        let (session, id) = running();
        assert_eq!(session.cancel(), Some(ClientMessage::Cancel { request: id }));
        assert_eq!(ready().cancel(), None);
    }

    fn table(rows: Vec<crate::TableRow>) -> crate::TableRead {
        let dialect = crate::Dialect { delimiter: kontofux_model::import_profile::Delimiter::Comma, quoted: true };
        crate::TableRead {
            encoding: kontofux_model::import_profile::TextEncoding::Utf8,
            encoding_source: crate::EncodingSource::ValidUtf8,
            dialect,
            delimiter_requested: false,
            candidates: vec![],
            rows,
        }
    }

    fn reading_a_file() -> (ClientSession, RequestId) {
        running_request(Request::ImportFile(crate::ImportFileRequest::statement(None, b"a,b".to_vec())))
    }

    fn rows(cells: &[&str]) -> Vec<crate::TableRow> {
        cells.iter().map(|cell| crate::TableRow::from_cells([*cell, "x"])).collect()
    }

    #[test]
    fn table_rows_are_put_back_into_the_table_in_order() {
        let (mut session, id) = reading_a_file();
        for batch in [rows(&["1", "2"]), rows(&["3"])] {
            assert_eq!(
                session.receive(ServiceMessage::TableRows { request: id, rows: batch }),
                Ok(ClientEvent::Received)
            );
        }
        let response = Ok(Response::Imported(crate::FileContent::Table(table(vec![]))));
        let Ok(ClientEvent::Finished { outcome: Ok(Response::Imported(crate::FileContent::Table(table))), .. }) =
            session.receive(ServiceMessage::Response { request: id, outcome: response })
        else {
            panic!("not finished")
        };
        let first: Vec<_> = table.rows.iter().map(|row| row.cell(0).unwrap()).collect();
        assert_eq!(first, ["1", "2", "3"]);
    }

    #[test]
    fn table_rows_come_only_with_a_file_read_into_a_table() {
        // Not with another request.
        let (mut session, id) = running();
        let refused = session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1"]) });
        assert_eq!(refused, Err(ClientError::Protocol("table rows for a request that reads no file")));

        // Not with statements.
        let (mut session, id) = reading_a_file();
        session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1"]) }).unwrap();
        let statements = crate::types::ImportedFile { format: crate::FileFormat::Camt, accounts: vec![] };
        let response = Ok(Response::Imported(crate::FileContent::Statements(statements)));
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: response });
        assert_eq!(finished, Err(ClientError::Protocol("table rows without a table")));

        // An error in place of the response drops them.
        let (mut session, id) = reading_a_file();
        session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1"]) }).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: Err(BankError::cancelled()) });
        assert!(matches!(finished, Ok(ClientEvent::Finished { outcome: Err(_), .. })));
    }

    /// Counted as they arrive: a helper can't fill the memory with rows
    /// before its response is checked.
    #[test]
    fn table_rows_are_bounded_as_they_arrive() {
        let mut ahead = Ahead::default();
        ahead.table.rows = validate::MAX_TABLE_ROWS - 1;
        assert!(ahead.add_rows(rows(&["1"])).is_ok());
        assert!(ahead.add_rows(rows(&["2"])).is_err());

        let (mut session, id) = reading_a_file();
        session.ahead.table.text = validate::MAX_TABLE_TEXT;
        let refused = session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1"]) });
        assert_eq!(refused, Err(ClientError::Protocol("the table holds too much text")));
    }

    #[test]
    fn a_table_s_rows_come_only_ahead_of_it_and_its_runs_lie_within_them() {
        // Rows in the response itself are refused, ahead of it or not.
        let (mut session, id) = reading_a_file();
        let response = Ok(Response::Imported(crate::FileContent::Table(table(rows(&["1"])))));
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: response });
        assert_eq!(finished, Err(ClientError::Protocol("table rows in the response itself")));

        let run = |run_len| {
            let mut read = table(vec![]);
            read.candidates =
                vec![crate::DialectCandidate { dialect: read.dialect, score: 1000, columns: 2, run_start: 0, run_len }];
            Ok(Response::Imported(crate::FileContent::Table(read)))
        };
        let (mut session, id) = reading_a_file();
        session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1", "2"]) }).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: run(3) });
        assert_eq!(finished, Err(ClientError::Protocol("a table whose runs lie beyond its rows")));
        let (mut session, id) = reading_a_file();
        session.receive(ServiceMessage::TableRows { request: id, rows: rows(&["1", "2"]) }).unwrap();
        let finished = session.receive(ServiceMessage::Response { request: id, outcome: run(2) });
        assert!(matches!(finished, Ok(ClientEvent::Finished { outcome: Ok(_), .. })), "{finished:?}");
    }

    #[test]
    fn a_profile_file_gets_a_profile_and_a_statement_file_anything_else() {
        let profile = kontofux_model::ImportProfile {
            name: "Musterbank".into(),
            header: vec!["Datum".into()],
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: kontofux_model::import_profile::DateFormat::IsoTimestamp,
            number_format: kontofux_model::import_profile::NumberFormat::DecimalPoint,
            sign: kontofux_model::import_profile::SignRule::Signed,
            columns: vec![kontofux_model::import_profile::ColumnRole::BookingDate],
            status_values: vec![],
            metadata: vec![],
        };
        let profile = Response::Imported(crate::FileContent::Profile(profile));
        let table = Response::Imported(crate::FileContent::Table(table(vec![])));
        let statements = Response::Imported(crate::FileContent::Statements(crate::types::ImportedFile {
            format: crate::FileFormat::Qif,
            accounts: vec![],
        }));
        let profile_file = Request::ImportFile(crate::ImportFileRequest::profile(b"name = 'x'".to_vec()));
        let statement_file = Request::ImportFile(crate::ImportFileRequest::statement(None, b"x".to_vec()));
        assert!(profile_file.accepts(&profile));
        assert!(!profile_file.accepts(&table) && !profile_file.accepts(&statements));
        assert!(statement_file.accepts(&table) && statement_file.accepts(&statements));
        assert!(!statement_file.accepts(&profile));
    }

    /// A reference of a new plugin login, as the app makes one.
    const PLUGIN_LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

    fn plugin_kind(signer: u8) -> kontofux_model::ConnectionKind {
        kontofux_model::ConnectionKind::Plugin(kontofux_model::PluginLogin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([signer; 32]),
            settings: kontofux_model::PluginSettings::default(),
        })
    }

    fn plugin_connection() -> crate::types::ConnectionRef {
        crate::types::ConnectionRef { kind: plugin_kind(1), backend_ref: Some(PLUGIN_LOGIN.into()) }
    }

    fn credential_prompt(login: &str) -> Prompt {
        Prompt::Credential(crate::prompt::CredentialPrompt { message: String::new(), login: login.into() })
    }

    fn loaded(signer: u8) -> LoadedPlugin {
        LoadedPlugin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([signer; 32]),
            version: kontofux_model::PluginVersion { major: 1, minor: 2, patch: 3 },
            api: crate::plugin::PLUGIN_API,
        }
    }

    fn code(plugin: &LoadedPlugin) -> PluginCode {
        PluginCode {
            plugin: plugin.plugin.clone(),
            signer: plugin.signer,
            version: plugin.version,
            api: plugin.api,
            grant: crate::plugin::PluginGrant {
                kind: kontofux_model::PluginKind::Aggregator,
                hosts: vec!["api.example.com".into()],
                credentials: kontofux_model::PluginCredentials::CredentialBundle,
                logins: vec![],
                links: vec![],
            },
            code: vec![0, 0x61, 0x73, 0x6d],
        }
    }

    /// A plugin host's session after the handshake, before `Ready`.
    fn handshaken_plugin(plugin: LoadedPlugin) -> ClientSession {
        let mut session = ClientSession::for_plugin(plugin);
        let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
        session.receive_handshake(&reply).unwrap();
        session
    }

    fn plugin_ready(plugin: &LoadedPlugin) -> ServiceMessage {
        ServiceMessage::Ready {
            backend: plugin.plugin.backend_id(),
            sandbox: SandboxReport::TurnedOff,
            plugin: Some(plugin.clone()),
        }
    }

    fn ready_plugin(plugin: LoadedPlugin) -> ClientSession {
        let mut session = handshaken_plugin(plugin.clone());
        assert!(matches!(session.load_plugin(code(&plugin)), Ok(ClientMessage::LoadPlugin(_))));
        assert_eq!(session.receive(plugin_ready(&plugin)), Ok(ClientEvent::Ready(plugin.plugin.backend_id())));
        session
    }

    /// A plugin host gets its plugin once, only the session's own, and must
    /// name exactly it when ready.
    #[test]
    fn a_plugin_host_runs_exactly_the_plugin_it_was_sent() {
        let plugin = loaded(1);
        let mut session = handshaken_plugin(plugin.clone());
        assert_eq!(session.load_plugin(code(&loaded(2))), Err(ClientError::WrongPlugin), "another signer");
        let newer =
            LoadedPlugin { version: kontofux_model::PluginVersion { major: 9, minor: 0, patch: 0 }, ..loaded(1) };
        assert_eq!(session.load_plugin(code(&newer)), Err(ClientError::WrongPlugin), "another version");
        assert!(session.load_plugin(code(&plugin)).is_ok());
        assert_eq!(session.load_plugin(code(&plugin)), Err(ClientError::NotReady), "only once");

        let not_loaded = |ready: ServiceMessage| {
            let mut session = handshaken_plugin(plugin.clone());
            session.load_plugin(code(&plugin)).unwrap();
            session.receive(ready)
        };
        let ServiceMessage::Ready { backend, sandbox, .. } = plugin_ready(&plugin) else { unreachable!() };
        let wrong = [
            ServiceMessage::Ready { backend: backend.clone(), sandbox: sandbox.clone(), plugin: None },
            ServiceMessage::Ready { backend: backend.clone(), sandbox: sandbox.clone(), plugin: Some(loaded(2)) },
            ServiceMessage::Ready {
                backend: BackendId::new("plugin-other").unwrap(),
                sandbox,
                plugin: Some(plugin.clone()),
            },
        ];
        for ready in wrong {
            assert!(matches!(not_loaded(ready), Err(ClientError::Protocol(_))));
        }
        // Ready before the plugin was sent.
        let mut early = handshaken_plugin(plugin.clone());
        assert!(matches!(early.receive(plugin_ready(&plugin)), Err(ClientError::Protocol(_))));
        // A bank helper that claims a plugin.
        let mut bank = ClientSession::new();
        bank.receive_handshake(&HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode()).unwrap();
        assert_eq!(bank.load_plugin(code(&plugin)), Err(ClientError::WrongPlugin));
        assert!(matches!(bank.receive(plugin_ready(&plugin)), Err(ClientError::Protocol(_))));
    }

    /// A plugin host serves only its plugin's requests; the bank helper
    /// none of a plugin.
    #[test]
    fn requests_go_only_to_their_own_kind_of_service() {
        let start = |session: &mut ClientSession, request| session.start(request, None, vec![], ClientInfo::default());
        let mut plugin = ready_plugin(loaded(1));
        let other_signer = crate::types::ConnectionRef { kind: plugin_kind(2), backend_ref: Some(PLUGIN_LOGIN.into()) };
        let refresh = |connection| Request::Setup(SetupRequest::RefreshAccounts { connection });
        assert_eq!(start(&mut plugin, refresh(other_signer)), Err(ClientError::WrongPlugin));
        assert_eq!(start(&mut plugin, refresh(connection())), Err(ClientError::WrongPlugin), "a FinTS request");
        assert!(start(&mut plugin, Request::Capabilities).is_ok());

        let mut bank = ready();
        assert_eq!(start(&mut bank, refresh(plugin_connection())), Err(ClientError::WrongPlugin));
        assert_eq!(start(&mut bank, create_plugin_login()), Err(ClientError::WrongPlugin));
    }

    /// A plugin's operation may ask only so much: the fourth secret ask ends
    /// the session, and a fresh request starts with a fresh budget.
    #[test]
    fn a_plugin_asks_at_most_its_budget_per_operation() {
        let ask = |session: &mut ClientSession, id, prompt: u64, body: Prompt| {
            let result = session.receive(ServiceMessage::Prompt { request: id, prompt: PromptId(prompt), body });
            if result.is_ok() {
                session.answer(PromptId(prompt), Answer::Cancel).unwrap();
            }
            result
        };
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: plugin_connection() });
        let (mut session, id) = running_request(refresh.clone());
        for prompt in 1..=3 {
            assert!(ask(&mut session, id, prompt, credential_prompt(PLUGIN_LOGIN)).is_ok(), "{prompt}");
        }
        assert_eq!(
            ask(&mut session, id, 4, credential_prompt(PLUGIN_LOGIN)),
            Err(ClientError::Protocol("more prompts than a plugin may ask in one operation"))
        );

        let (mut session, id) = running_request(refresh.clone());
        for prompt in 1..=3 {
            assert!(ask(&mut session, id, prompt, Prompt::Decoupled(decoupled_prompt())).is_ok());
        }
        assert!(ask(&mut session, id, 4, Prompt::Decoupled(decoupled_prompt())).is_err());

        // The bank helper's requests count nothing.
        let (mut bank, id) = running();
        for prompt in 1..=8 {
            assert!(ask(&mut bank, id, prompt, Prompt::Decoupled(decoupled_prompt())).is_ok(), "{prompt}");
        }
    }

    fn create_plugin_login() -> Request {
        Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: plugin_kind(1),
            login: Some(PLUGIN_LOGIN.into()),
        })
    }

    /// Only a plugin's request may ask for a credential bundle, and only for
    /// its own login: a bank helper can never ask for one, and a plugin
    /// never for another connection's.
    #[test]
    fn a_credential_prompt_comes_only_from_a_plugin_for_its_own_login() {
        let fetch = |connection| Request::FetchAccountData {
            connection,
            fetch: crate::types::FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![],
                statements: vec![],
                movements_without_tan: false,
            },
        };
        for request in [fetch(plugin_connection()), create_plugin_login()] {
            let (mut session, id) = running_request(request.clone());
            let asked =
                ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: credential_prompt(PLUGIN_LOGIN) };
            assert!(matches!(session.receive(asked), Ok(ClientEvent::Prompt { .. })), "{request:?}");

            let (mut session, id) = running_request(request);
            let other = credential_prompt("p1.BBECAwQFBgcICQoLDA0ODw");
            let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: other };
            assert_eq!(session.receive(asked), Err(ClientError::Protocol("a credential prompt for another login")));
        }
        let (mut session, id) = running_request(fetch(connection()));
        let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: credential_prompt("1") };
        assert_eq!(
            session.receive(asked),
            Err(ClientError::Protocol("a credential prompt during a request of no plugin"))
        );
    }

    /// Only a plugin's request may ask to open a page: never the bank
    /// helper's.
    #[test]
    fn a_link_prompt_comes_only_from_a_plugin() {
        let link = || Prompt::OpenLink(crate::prompt::LinkPrompt { link: crate::plugin::PluginLink::Renew });
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: plugin_connection() });
        let (mut session, id) = running_request(refresh);
        let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: link() };
        assert!(matches!(session.receive(asked), Ok(ClientEvent::Prompt { .. })));

        let (mut bank, id) = running();
        let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: link() };
        assert_eq!(bank.receive(asked), Err(ClientError::Protocol("a link prompt during a request of no plugin")));
    }

    /// Only a plugin's request may say when a consent ends: never the bank
    /// helper's.
    #[test]
    fn a_consent_s_end_comes_only_from_a_plugin() {
        let until = kontofux_model::Date::new(2026, 12, 30).unwrap();
        let said = |id| ServiceMessage::Event { request: id, event: Event::ConsentExpires { until } };
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: plugin_connection() });
        let (mut session, id) = running_request(refresh);
        assert_eq!(session.receive(said(id)), Ok(ClientEvent::Event(Event::ConsentExpires { until })));

        let (mut bank, id) = running();
        assert_eq!(bank.receive(said(id)), Err(ClientError::Protocol("a consent's end during a request of no plugin")));
    }

    /// Only a plugin's request may open the sign-in window.
    #[test]
    fn a_sign_in_comes_only_from_a_plugin() {
        let sign_in = || Prompt::SignIn(crate::prompt::SignInPrompt { login: "main".into() });
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: plugin_connection() });
        let (mut session, id) = running_request(refresh);
        let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: sign_in() };
        assert!(matches!(session.receive(asked), Ok(ClientEvent::Prompt { .. })));

        let (mut bank, id) = running();
        let asked = ServiceMessage::Prompt { request: id, prompt: PromptId(1), body: sign_in() };
        assert_eq!(bank.receive(asked), Err(ClientError::Protocol("a sign-in during a request of no plugin")));
    }

    /// The answer to a plugin's setup names exactly the login the app chose
    /// and asked for; anything else is a protocol violation, so the app
    /// never stores it.
    #[test]
    fn a_plugin_login_other_than_the_requests_is_refused() {
        let login = |kind, backend_ref: &str| {
            Ok(Response::Setup(SetupResponse::Login(crate::types::LoginInfo {
                backend_ref: backend_ref.into(),
                kind,
                tan_methods: vec![],
                status: crate::types::LoginStatus::Ready,
            })))
        };
        let (mut session, id) = running_request(create_plugin_login());
        let answer = ServiceMessage::Response { request: id, outcome: login(plugin_kind(1), PLUGIN_LOGIN) };
        assert!(matches!(session.receive(answer), Ok(ClientEvent::Finished { outcome: Ok(_), .. })));

        for (kind, backend_ref) in [
            (plugin_kind(1), "p1.BBECAwQFBgcICQoLDA0ODw"),
            (plugin_kind(2), PLUGIN_LOGIN),
            (connection().kind, PLUGIN_LOGIN),
        ] {
            let (mut session, id) = running_request(create_plugin_login());
            let answer = ServiceMessage::Response { request: id, outcome: login(kind.clone(), backend_ref) };
            assert!(matches!(session.receive(answer), Err(ClientError::Protocol(_))), "{kind:?} {backend_ref}");
        }
        // The state of a new plugin login is the chosen one's from the start.
        let (mut session, id) = running_request(create_plugin_login());
        let plugin_state =
            |login: &str| BackendState { backend: loaded(1).plugin.backend_id(), ..login_state(login, &[1]) };
        let stray = ServiceMessage::State { request: id, state: plugin_state("p1.BBECAwQFBgcICQoLDA0ODw") };
        assert!(matches!(session.receive(stray), Err(ClientError::Protocol(_))));
        let (mut session, id) = running_request(create_plugin_login());
        let own = ServiceMessage::State { request: id, state: plugin_state(PLUGIN_LOGIN) };
        assert_eq!(session.receive(own), Ok(ClientEvent::Received));
    }

    /// A bank helper can't answer a FinTS request with a plugin's login,
    /// which the app would then store as a plugin connection.
    #[test]
    fn a_bank_helper_returning_a_plugin_login_is_refused() {
        let (mut session, id) = running_request(Request::Setup(SetupRequest::ReadLogin { connection: connection() }));
        let answer = ServiceMessage::Response {
            request: id,
            outcome: Ok(Response::Setup(SetupResponse::Login(crate::types::LoginInfo {
                backend_ref: "1".into(),
                kind: plugin_kind(1),
                tan_methods: vec![],
                status: crate::types::LoginStatus::Ready,
            }))),
        };
        assert!(matches!(session.receive(answer), Err(ClientError::Protocol(_))));
    }
}
