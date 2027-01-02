/* protocol.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The messages between the app (client) and the bank service (helper).
//!
//! A session starts with a fixed-layout handshake ([`Handshake`]) that is
//! independent of the message encoding, so two builds speaking different
//! protocol versions still understand each other's refusal. After it the
//! service announces itself ([`ServiceMessage::Ready`]) and the client sends
//! one [`Request`] at a time; while it runs, the service sends events and
//! prompts, and finally a [`ServiceMessage::Response`].
//!
//! Every message is checked with [`Validate`] after decoding and before
//! sending. The `Debug` output of requests and responses contains account
//! data: don't log it.

use kontofux_model::{
    BackendId, BackendState, ConnectionKind, ListedExemptionOrder, ListedStandingOrder, ListedTransfer, ReturnableDebit,
};
use serde::{Deserialize, Serialize};

use crate::error::BankError;
use crate::held::{HeldListing, HeldOrdersBatch, TrustedPayees};
use crate::import::{FileContent, ImportFileKind, TableRow};
use crate::orders::{OrderRequest, OrderResult, PreparedOrder, MAX_SETTLED_ORDERS};
use crate::plugin::{LoadedPlugin, PluginCode};
use crate::prompt::{Answer, Event, Prompt};
use crate::sandbox::SandboxReport;
use crate::types::{
    validate_new_fints_login, validate_tan_medium, AccountRef, AccountStatementsResult, BankDirectoryEntry,
    Capabilities, ClientInfo, ConnectionProtocol, ConnectionRef, FetchRequest, FetchedData, ImportFileRequest,
    LoginInfo, LoginReport, RemoteAccount, RemoteSecurityMovement, RemoteTransaction, Statement, StatementsRequest,
    TanMediumInfo,
};
use crate::validate::{self, ensure, Validate};

/// Version of this protocol. Client and service must speak the same one;
/// both are built from the same source, so any change to a message type
/// bumps it.
pub const PROTOCOL_VERSION: u32 = 54;

/// The handshake both sides send first (client) and in reply (service):
/// [`Handshake::MAGIC`], then the protocol version as `u32` little-endian,
/// then (reply only) one byte, 1 if the service accepts the version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handshake {
    pub version: u32,
}

/// The service's reply to a [`Handshake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeReply {
    pub version: u32,
    pub accepted: bool,
}

impl Handshake {
    pub const MAGIC: [u8; 8] = *b"KFXBANK\0";
    const LEN: usize = 12;

    pub fn current() -> Self {
        Self { version: PROTOCOL_VERSION }
    }

    pub fn encode(self) -> Vec<u8> {
        let mut bytes = Self::MAGIC.to_vec();
        bytes.extend_from_slice(&self.version.to_le_bytes());
        bytes
    }

    /// `None` if `bytes` is not a handshake at all.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::LEN || bytes[..8] != Self::MAGIC {
            return None;
        }
        Some(Self { version: u32::from_le_bytes(bytes[8..12].try_into().ok()?) })
    }
}

impl HandshakeReply {
    pub fn encode(self) -> Vec<u8> {
        let mut bytes = Handshake { version: self.version }.encode();
        bytes.push(u8::from(self.accepted));
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&flag, handshake) = bytes.split_last()?;
        let accepted = match flag {
            0 => false,
            1 => true,
            _ => return None,
        };
        Handshake::decode(handshake).map(|h| Self { version: h.version, accepted })
    }
}

/// Identifies a request within a session. Strictly increasing, starting
/// at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RequestId(pub u64);

/// Identifies a prompt within a session. Strictly increasing, starting
/// at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PromptId(pub u64);

/// Identifies a checkpoint within a request ([`ServiceMessage::Checkpoint`]).
/// Strictly increasing, starting at 1, at most [`MAX_CHECKPOINTS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CheckpointId(pub u32);

/// The most checkpoints one request may ask for: a few per order or
/// statement document, so this leaves ample room while bounding how often a
/// helper can make the app save the database.
pub const MAX_CHECKPOINTS: u32 = 256;

/// Which login's backend state a request carries and may return
/// ([`Request::state_login`]). A request only ever gets the state of its own
/// login, so a helper never sees another login's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateLogin<'a> {
    /// No state: the request neither reads nor changes one.
    None,
    /// The state of this login (the connection's `backend_ref`), if there is
    /// one; the request may return it updated.
    Existing(&'a str),
    /// The request creates a login and may return its first state: of
    /// the login the request names ([`Request::new_login_ref`]) if it
    /// names one, else of the one the backend makes.
    New,
}

/// Holds the states a running request returns to its [`StateLogin`]: all of
/// them name the request's login (for a new login, the same one each time).
/// Used by both sides: the service refuses a backend's stray state before
/// sending it, the client a helper's before storing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateGuard {
    rule: GuardRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GuardRule {
    None,
    Login(String),
    /// A new login, once its first state named it.
    New(Option<String>),
}

impl StateGuard {
    /// The guard for `request`.
    pub fn for_request(request: &Request) -> Self {
        let rule = match request.state_login() {
            StateLogin::None => GuardRule::None,
            StateLogin::Existing(login) => GuardRule::Login(login.to_owned()),
            StateLogin::New => GuardRule::New(request.new_login_ref().map(str::to_owned)),
        };
        Self { rule }
    }

    /// Admits a state of the login `login`, or says why it can't be the
    /// request's.
    pub fn admit(&mut self, login: &str) -> Result<(), &'static str> {
        match &mut self.rule {
            GuardRule::None => Err("a backend state from a request that has none"),
            GuardRule::Login(expected) if expected != login => Err("the backend state of another login"),
            GuardRule::Login(_) => Ok(()),
            GuardRule::New(Some(bound)) if bound != login => Err("backend states of two new logins"),
            GuardRule::New(Some(_)) => Ok(()),
            GuardRule::New(bound @ None) => {
                *bound = Some(login.to_owned());
                Ok(())
            }
        }
    }
}

/// Setting up and maintaining logins, each step its own request. A setup
/// runs [`LookupBank`](Self::LookupBank), [`CreateLogin`](Self::CreateLogin)
/// and [`ActivateLogin`](Self::ActivateLogin), then follows the login's
/// [`LoginStatus`](crate::types::LoginStatus): a TAN method and, where it
/// needs one, a TAN medium ([`SelectTanMethod`](Self::SelectTanMethod),
/// [`ListTanMedia`](Self::ListTanMedia)), and finally
/// [`RefreshAccounts`](Self::RefreshAccounts).
///
/// A login lives in its backend state, which the app keeps: removing a
/// login is deleting its state, no request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupRequest {
    /// Looks up a bank in the backend's bank directory. `country` is an
    /// ISO 3166 alpha-2 code. Offline, needs no backend state; `None` if the
    /// bank is unknown.
    LookupBank { country: String, bank_code: String },
    /// Creates a new login and returns its first backend state. `name` is
    /// a label for the login (e.g. the bank's name). A FinTS login's
    /// settings must follow the FinTS input rules
    /// ([`kontofux_model::fints`]); it is created offline, and its backend
    /// chooses its reference (`login` is `None`). A plugin login's
    /// reference is the app's choice, `login`
    /// ([`kontofux_model::is_plugin_login_ref`]): the answer and its state
    /// must name exactly it, so a plugin can never pick the login of
    /// another connection. Setting up a plugin login reaches its service.
    CreateLogin { name: String, kind: ConnectionKind, login: Option<String> },
    /// Synchronises the login with the bank: bank parameters, system id,
    /// the TAN methods the login may use. May prompt for PIN and TAN.
    ActivateLogin { connection: ConnectionRef },
    /// The login as its backend state has it: TAN methods and what its
    /// setup needs next. Offline.
    ReadLogin { connection: ConnectionRef },
    /// Selects the TAN method (FinTS security function, one of the login's
    /// [`LoginInfo::tan_methods`]) and, where it needs one, the TAN medium.
    /// Offline.
    SelectTanMethod { connection: ConnectionRef, method: u32, medium: Option<String> },
    /// Asks the bank for the user's TAN media, to choose one for the
    /// selected TAN method. May prompt for PIN and TAN.
    ListTanMedia { connection: ConnectionRef },
    /// Fetches the login's account list from the bank, synchronising the
    /// login first where it needs it. May prompt for PIN and TAN.
    RefreshAccounts { connection: ConnectionRef },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupResponse {
    Bank(Option<BankDirectoryEntry>),
    /// The login after `CreateLogin`, `ActivateLogin`, `ReadLogin` or
    /// `SelectTanMethod`.
    Login(LoginInfo),
    TanMedia(Vec<TanMediumInfo>),
    Accounts(Vec<RemoteAccount>),
}

/// An operation for the bank service.
// Messages are built once and moved, never stored in bulk: boxing the
// large variants would only add allocations.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// What the backend can do. Needs no backend state.
    Capabilities,
    Setup(SetupRequest),
    /// Fetches balances and transactions, and then the lists of held orders
    /// and the new electronic statements of some accounts if asked to. May
    /// prompt for PIN and TAN; a TAN for the statements the user may skip
    /// ([`Request::may_skip`]).
    FetchAccountData {
        connection: ConnectionRef,
        fetch: FetchRequest,
    },
    /// Fetches new electronic statements. May prompt for PIN and TAN.
    FetchStatements {
        connection: ConnectionRef,
        request: StatementsRequest,
    },
    /// Reads a file the user imports: a statement file (see
    /// [`crate::FileFormat`]) in the format it names or recognised from its
    /// content, a table file's cells, or a profile file
    /// ([`crate::ImportFileKind`]). Offline, needs no backend state: the
    /// untrusted file is read in the helper process, never in the app.
    ImportFile(ImportFileRequest),
    /// Checks an order against the backend's and the bank's rules for the
    /// account and writes it as it would be sent, for the user to review
    /// ([`PreparedOrder`]). Offline: sends nothing, asks nothing.
    PrepareOrder {
        connection: ConnectionRef,
        order: OrderRequest,
    },
    /// Sends the order the user reviewed: `prepared` as
    /// [`Request::PrepareOrder`] returned it for `order`. May prompt for PIN,
    /// TAN and the payee warning. The backend answers with an
    /// [`OrderResult`] whenever it knows what happened, so an error response
    /// means the outcome is unknown.
    SubmitOrder {
        connection: ConnectionRef,
        order: OrderRequest,
        prepared: PreparedOrder,
    },
    /// The account's standing orders. May prompt for PIN and TAN.
    ListStandingOrders {
        connection: ConnectionRef,
        account: AccountRef,
    },
    /// The account's transfers on a later date not executed yet. May
    /// prompt for PIN and TAN.
    ListScheduledTransfers {
        connection: ConnectionRef,
        account: AccountRef,
    },
    /// The account's direct debits that can be returned. May prompt for PIN
    /// and TAN.
    ListReturnableDebits {
        connection: ConnectionRef,
        account: AccountRef,
    },
    /// The payees the login trusts. May prompt for PIN and TAN.
    ListTrustedPayees {
        connection: ConnectionRef,
    },
    /// The exemption orders the bank holds for the login, of all years it
    /// lists. May prompt for PIN and TAN.
    ListExemptionOrders {
        connection: ConnectionRef,
    },
}

impl Request {
    /// Whether the request reads or changes backend state, which lives in
    /// the database: it needs the database unlocked.
    pub fn uses_backend_state(&self) -> bool {
        self.state_login() != StateLogin::None
    }

    /// Which login's backend state the request carries and may return.
    pub fn state_login(&self) -> StateLogin<'_> {
        if self.is_local_query() {
            return StateLogin::None;
        }
        match self {
            Request::Setup(SetupRequest::CreateLogin { .. }) => StateLogin::New,
            other => match other.connection().and_then(|connection| connection.backend_ref.as_deref()) {
                Some(login) => StateLogin::Existing(login),
                None => StateLogin::None,
            },
        }
    }

    /// Whether the backend may ask the app to store what it received so far
    /// durably before it goes on ([`ServiceMessage::Checkpoint`]): before an
    /// order leaves (the backend's write-ahead record of it) and before
    /// statement documents are acknowledged to the bank. Other requests
    /// never wait for the database.
    pub fn may_checkpoint(&self) -> bool {
        self.sends_order() || self.statement_accounts() > 0
    }

    /// Whether the backend may offer to skip a TAN or approval
    /// ([`Prompt::is_skippable`]): only for what comes along with a sync and
    /// another day's sync fetches again, the statements and the lists of held
    /// orders that may ask for one ([`crate::HeldOrdersFetch::ask_for_tan`]).
    /// Whatever else a request asks a TAN for is what the user started it for.
    pub fn may_skip(&self) -> bool {
        let Request::FetchAccountData { fetch, .. } = self else { return false };
        !fetch.statements.is_empty() || fetch.held_orders.iter().any(|lists| lists.ask_for_tan)
    }

    /// For how many accounts the request fetches electronic statements: a
    /// document names its account by its index among them. 0 for a request
    /// that brings no documents.
    pub fn statement_accounts(&self) -> usize {
        match self {
            Request::FetchStatements { request, .. } => request.accounts.len(),
            Request::FetchAccountData { fetch, .. } => fetch.statements.len(),
            _ => 0,
        }
    }

    /// Whether this request can be stopped half-way without leaving
    /// anything undone the user cares about: it neither talks to the bank
    /// nor changes the backend state. The UI stops it without asking and
    /// shows no progress for it unless it takes unusually long.
    pub fn is_interruptible_without_asking(&self) -> bool {
        self.is_local_query()
    }

    /// Requests that only read what the backend has installed or what the
    /// request carries: no bank contact, no backend state.
    fn is_local_query(&self) -> bool {
        matches!(self, Request::Capabilities | Request::ImportFile(_) | Request::Setup(SetupRequest::LookupBank { .. }))
    }

    /// Whether this request talks to the bank. The app starts the helper of
    /// a request that doesn't with no network access at all (`--offline`:
    /// no TCP port, no socket), so a helper taken over e.g. by an imported
    /// file can't reach anyone.
    pub fn contacts_bank(&self) -> bool {
        match self {
            Request::Capabilities | Request::ImportFile(_) | Request::PrepareOrder { .. } => false,
            Request::Setup(setup) => match setup {
                SetupRequest::CreateLogin { kind, .. } => kind.plugin().is_some(),
                SetupRequest::LookupBank { .. }
                | SetupRequest::ReadLogin { .. }
                | SetupRequest::SelectTanMethod { .. } => false,
                SetupRequest::ActivateLogin { .. }
                | SetupRequest::ListTanMedia { .. }
                | SetupRequest::RefreshAccounts { .. } => true,
            },
            Request::FetchAccountData { .. }
            | Request::FetchStatements { .. }
            | Request::SubmitOrder { .. }
            | Request::ListStandingOrders { .. }
            | Request::ListScheduledTransfers { .. }
            | Request::ListReturnableDebits { .. }
            | Request::ListTrustedPayees { .. }
            | Request::ListExemptionOrders { .. } => true,
        }
    }

    /// Whether the backend may ask the user anything during this request:
    /// only while it talks to the bank ([`Self::contacts_bank`]), which is
    /// what PIN, TAN and payee check are for. The client refuses a prompt
    /// during any other request ([`crate::client::ClientSession`]), so a
    /// helper taken over e.g. by an imported file can't ask for a PIN or
    /// TAN.
    pub fn may_prompt(&self) -> bool {
        self.contacts_bank()
    }

    /// Whether this request sends an order the bank may execute (a
    /// payment, a standing order, a change of an order the bank holds, the
    /// return of a direct debit, a change of the trusted payees, an exemption
    /// order).
    /// Stopping it half-way leaves its outcome unknown, so the UI warns
    /// about exactly that before cancelling.
    pub fn sends_order(&self) -> bool {
        matches!(self, Request::SubmitOrder { .. })
    }

    /// The reference the request chose for the login it creates: a new
    /// plugin login's ([`SetupRequest::CreateLogin`]); `None` for any other
    /// request.
    pub fn new_login_ref(&self) -> Option<&str> {
        match self {
            Request::Setup(SetupRequest::CreateLogin { login, .. }) => login.as_deref(),
            _ => None,
        }
    }

    /// The reference of the login the request runs on: the connection's, or
    /// the one chosen for a new plugin login ([`Self::new_login_ref`]).
    pub fn login_ref(&self) -> Option<&str> {
        self.new_login_ref().or_else(|| self.connection().and_then(|connection| connection.backend_ref.as_deref()))
    }

    /// The login a plugin's answer must name exactly, if the request is
    /// a plugin's and may answer with a login: its own kind (plugin, signer
    /// and settings: a plugin can't change them) and reference. `None` for
    /// every other request, and for a plugin request without a reference
    /// (no answer of it can be a login then).
    pub fn expected_plugin_login(&self) -> Option<ExpectedLogin> {
        let kind = self.connection_kind().filter(|kind| kind.plugin().is_some())?;
        Some(ExpectedLogin { kind: kind.clone(), backend_ref: self.login_ref()?.to_owned() })
    }

    /// The kind of login this request is for: the connection's, or the new
    /// login's.
    pub fn connection_kind(&self) -> Option<&ConnectionKind> {
        match self {
            Request::Setup(SetupRequest::CreateLogin { kind, .. }) => Some(kind),
            other => other.connection().map(|connection| &connection.kind),
        }
    }

    /// The bank servers (URLs) this request names: the connection's, or
    /// the new login's.
    pub fn server_urls(&self) -> Vec<&str> {
        // A plugin's hosts are its manifest's, not the request's.
        let settings = self.connection_kind().and_then(ConnectionKind::fints);
        settings.map(|settings| settings.server_url.as_str()).into_iter().collect()
    }

    /// The TCP ports of the bank servers this request names
    /// ([`Self::server_urls`]), for the helper's network restriction.
    /// Sorted, without duplicates.
    pub fn server_ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .server_urls()
            .into_iter()
            .filter_map(kontofux_model::fints::server_port)
            .filter(|&port| port != 0)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Which response answers this request. The client holds the service
    /// to it ([`crate::client::ClientSession`]): the rules of
    /// [`crate::BankBackend`]'s dispatch run on the untrusted side.
    pub fn expected_response(&self) -> ExpectedResponse {
        use ResponseKind as K;
        let kind = match self {
            Request::Capabilities => K::Capabilities,
            Request::Setup(setup) => match setup {
                SetupRequest::LookupBank { .. } => K::SetupBank,
                SetupRequest::CreateLogin { .. }
                | SetupRequest::ActivateLogin { .. }
                | SetupRequest::ReadLogin { .. }
                | SetupRequest::SelectTanMethod { .. } => K::SetupLogin,
                SetupRequest::ListTanMedia { .. } => K::SetupTanMedia,
                SetupRequest::RefreshAccounts { .. } => K::SetupAccounts,
            },
            Request::FetchAccountData { .. } => K::AccountData,
            Request::FetchStatements { .. } => K::Statements,
            Request::ImportFile(file) => match file.kind {
                ImportFileKind::Statement => K::Imported,
                ImportFileKind::Profile => K::ImportedProfile,
            },
            Request::PrepareOrder { .. } => K::Prepared,
            Request::SubmitOrder { order, .. } => {
                return ExpectedResponse { kind: K::Order, order_ref: Some(order.order_ref()), protocol: None }
            }
            Request::ListStandingOrders { .. } => K::StandingOrders,
            Request::ListScheduledTransfers { .. } => K::ScheduledTransfers,
            Request::ListReturnableDebits { .. } => K::ReturnableDebits,
            Request::ListTrustedPayees { .. } => K::TrustedPayees,
            Request::ListExemptionOrders { .. } => K::ExemptionOrders,
        };
        ExpectedResponse { kind, order_ref: None, protocol: self.connection_kind().map(ConnectionProtocol::of) }
    }

    /// Whether `response` answers this request (see
    /// [`Self::expected_response`] and [`Self::expected_plugin_login`]).
    pub fn accepts(&self, response: &Response) -> bool {
        self.expected_response().accepts(response)
            && ExpectedLogin::fits(self.expected_plugin_login().as_ref(), response)
    }

    /// The bank connection this request is about, if any.
    pub fn connection(&self) -> Option<&ConnectionRef> {
        match self {
            Request::Capabilities | Request::ImportFile(_) => None,
            Request::Setup(setup) => match setup {
                SetupRequest::LookupBank { .. } | SetupRequest::CreateLogin { .. } => None,
                SetupRequest::ActivateLogin { connection }
                | SetupRequest::ReadLogin { connection }
                | SetupRequest::SelectTanMethod { connection, .. }
                | SetupRequest::ListTanMedia { connection }
                | SetupRequest::RefreshAccounts { connection } => Some(connection),
            },
            Request::FetchAccountData { connection, .. }
            | Request::FetchStatements { connection, .. }
            | Request::PrepareOrder { connection, .. }
            | Request::SubmitOrder { connection, .. }
            | Request::ListStandingOrders { connection, .. }
            | Request::ListScheduledTransfers { connection, .. }
            | Request::ListReturnableDebits { connection, .. }
            | Request::ListTrustedPayees { connection }
            | Request::ListExemptionOrders { connection } => Some(connection),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Capabilities(Capabilities),
    Setup(SetupResponse),
    AccountData(FetchedData),
    /// One result per requested account, in the request's order.
    Statements(Vec<AccountStatementsResult>),
    /// What an imported file holds.
    Imported(FileContent),
    /// The order as it would be sent, for review.
    Prepared(PreparedOrder),
    /// What became of a submitted order.
    Order(OrderResult),
    StandingOrders(HeldListing<ListedStandingOrder>),
    ScheduledTransfers(HeldListing<ListedTransfer>),
    ReturnableDebits(HeldListing<ReturnableDebit>),
    TrustedPayees(TrustedPayees),
    ExemptionOrders(HeldListing<ListedExemptionOrder>),
}

/// What answers a request: the [`Response`] variant, for a submitted order
/// the order it is about, and for a login the protocol of the request's.
/// Small and `Copy`, so the client can keep it while the request runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedResponse {
    kind: ResponseKind,
    /// [`OrderResult::order_ref`], for [`Request::SubmitOrder`].
    order_ref: Option<u64>,
    /// The protocol of the request's login ([`Request::connection_kind`]):
    /// a login in the answer must be of it, so a service never turns a
    /// FinTS login into a plugin's (or the other way round).
    protocol: Option<ConnectionProtocol>,
}

/// The login a plugin request's answer must name
/// ([`Request::expected_plugin_login`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedLogin {
    kind: ConnectionKind,
    backend_ref: String,
}

impl ExpectedLogin {
    /// Whether `response` names no other login than `expected` (where a
    /// plugin request expects one): a login in it must be exactly that
    /// one. Every response that holds no login fits.
    pub fn fits(expected: Option<&ExpectedLogin>, response: &Response) -> bool {
        match (expected, response) {
            (Some(expected), Response::Setup(SetupResponse::Login(login))) => {
                login.kind == expected.kind && login.backend_ref == expected.backend_ref
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponseKind {
    Capabilities,
    SetupBank,
    SetupLogin,
    SetupTanMedia,
    SetupAccounts,
    AccountData,
    Statements,
    /// Statements or a table.
    Imported,
    ImportedProfile,
    Prepared,
    Order,
    StandingOrders,
    ScheduledTransfers,
    ReturnableDebits,
    TrustedPayees,
    ExemptionOrders,
}

impl ExpectedResponse {
    /// Whether `response` is the expected one.
    pub fn accepts(&self, response: &Response) -> bool {
        use ResponseKind as K;
        match (self.kind, response) {
            (K::Order, Response::Order(result)) => self.order_ref == Some(result.order_ref),
            (K::SetupLogin, Response::Setup(SetupResponse::Login(login))) => {
                self.protocol == Some(ConnectionProtocol::of(&login.kind))
            }
            (K::Capabilities, Response::Capabilities(_))
            | (K::SetupBank, Response::Setup(SetupResponse::Bank(_)))
            | (K::SetupTanMedia, Response::Setup(SetupResponse::TanMedia(_)))
            | (K::SetupAccounts, Response::Setup(SetupResponse::Accounts(_)))
            | (K::AccountData, Response::AccountData(_))
            | (K::Statements, Response::Statements(_))
            | (K::Imported, Response::Imported(FileContent::Statements(_) | FileContent::Table(_)))
            | (K::ImportedProfile, Response::Imported(FileContent::Profile(_)))
            | (K::Prepared, Response::Prepared(_))
            | (K::StandingOrders, Response::StandingOrders(_))
            | (K::ScheduledTransfers, Response::ScheduledTransfers(_))
            | (K::ReturnableDebits, Response::ReturnableDebits(_))
            | (K::TrustedPayees, Response::TrustedPayees(_))
            | (K::ExemptionOrders, Response::ExemptionOrders(_)) => true,
            _ => false,
        }
    }
}

/// Client → service.
// Messages are built once and moved, never stored in bulk: boxing the
// large variants would only add allocations.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Starts an operation. `state` is the backend's persistent state as
    /// stored in the database (only for requests that
    /// [use it](Request::uses_backend_state)); `settled` names the entries
    /// of the backend's tracked orders the app has taken note of, for the
    /// backend to settle first (only with an existing login's state; see
    /// [`crate::LoginReport::tracked_orders`]).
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
    /// Asks the running operation `request` to stop as soon as possible.
    Cancel {
        request: RequestId,
    },
    /// Ends the session; the service exits after the current operation.
    Shutdown,
    /// Answers [`ServiceMessage::Checkpoint`]: `stored` is whether everything
    /// the request returned so far is in the database on disk.
    CheckpointDone {
        request: RequestId,
        id: CheckpointId,
        stored: bool,
    },
    /// The plugin a plugin host is to run: sent once, right after the
    /// handshake, before the host is ready (only to a plugin host; the bank
    /// helper refuses it). A frame of its own: the code may be large.
    LoadPlugin(PluginCode),
}

/// Service → client.
// Messages are built once and moved, never stored in bulk: boxing the
// large variants would only add allocations.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceMessage {
    /// Sent once after the handshake.
    Ready {
        backend: BackendId,
        /// What the helper's sandbox enforces.
        sandbox: SandboxReport,
        /// The plugin it runs, if it is a plugin host (which gets it in
        /// [`ClientMessage::LoadPlugin`]); `None` from the bank helper.
        plugin: Option<LoadedPlugin>,
    },
    Event {
        request: RequestId,
        event: Event,
    },
    Prompt {
        request: RequestId,
        prompt: PromptId,
        body: Prompt,
    },
    /// The prompt no longer accepts an answer: nobody answered it in time,
    /// or the backend closed it (e.g. the bank got the approval it asked
    /// for). The client closes its dialog.
    PromptClosed {
        request: RequestId,
        prompt: PromptId,
    },
    /// One statement document of the running request, for the app to store
    /// at the next [`ServiceMessage::Checkpoint`], which follows the
    /// documents it covers (the backend acknowledges them to the bank only
    /// after that). A frame of its own: documents may be large. Only for
    /// a request with [`Request::statement_accounts`], of which `account`
    /// is the index.
    Statement {
        request: RequestId,
        account: u32,
        statement: Statement,
    },
    /// The operation finished. The backend's updated state, if it changed
    /// since it was last sent (also when the operation failed), arrived just
    /// before as [`ServiceMessage::State`]; the client must store it.
    Response {
        request: RequestId,
        outcome: Result<Response, BankError>,
    },
    /// The running request's updated backend state, in a frame of its own
    /// (the state may be large; see [`crate::framing`]): ahead of a
    /// [`ServiceMessage::Checkpoint`] or the [`ServiceMessage::Response`].
    /// Each one replaces the previous one; only for requests that [use the
    /// state](Request::uses_backend_state), and only of the request's login
    /// ([`StateGuard`]).
    State {
        request: RequestId,
        state: BackendState,
    },
    /// Transactions of one account of the running request's response, sent
    /// ahead of the response in batches (at most
    /// [`validate::MAX_TRANSACTIONS_PER_FRAME`] each), because all of them
    /// together may not fit in one frame: a first sync of a busy account
    /// can bring tens of thousands. Only for [`Request::FetchAccountData`]
    /// and [`Request::ImportFile`] with a successful response: `account`
    /// indexes the response's results (imported accounts), whose transaction
    /// lists arrive empty; the client appends each batch, in order.
    Transactions {
        request: RequestId,
        account: u32,
        transactions: Vec<RemoteTransaction>,
    },
    /// Depot movements of one account of the running request's response,
    /// sent ahead of it in batches (at most
    /// [`validate::MAX_MOVEMENTS_PER_FRAME`] each) like
    /// [`ServiceMessage::Transactions`]. Only for
    /// [`Request::FetchAccountData`] with a successful response: `account`
    /// indexes its results, whose movement lists arrive empty.
    DepotMovements {
        request: RequestId,
        account: u32,
        movements: Vec<RemoteSecurityMovement>,
    },
    /// The backend waits until the client has stored everything the
    /// request returned so far (the latest state) durably, and answered
    /// with [`ClientMessage::CheckpointDone`]. Only for requests that [may
    /// checkpoint](Request::may_checkpoint), never while a prompt is open.
    Checkpoint {
        request: RequestId,
        id: CheckpointId,
    },
    /// What the backend knows about the running request's login, sent at
    /// most once, before the [`ServiceMessage::Response`]: only for
    /// requests that carry an existing login's state
    /// ([`StateLogin::Existing`]). The client hands it over with the
    /// response; the app keeps it with the login's connection.
    LoginReport {
        request: RequestId,
        report: LoginReport,
    },
    /// Rows of the running request's table ([`FileContent::Table`]), sent
    /// ahead of the response in batches (at most
    /// [`validate::MAX_TABLE_ROWS_PER_FRAME`] each) like
    /// [`ServiceMessage::Transactions`]: the table's rows arrive empty in
    /// it, and the client appends each batch, in order. Only for
    /// [`Request::ImportFile`] with a successful response.
    TableRows {
        request: RequestId,
        rows: Vec<TableRow>,
    },
    /// Held orders of one list of the running request's response, sent ahead
    /// of it in batches like [`ServiceMessage::Transactions`]: the lists
    /// arrive empty in it. Only for [`Request::FetchAccountData`], where
    /// `account` indexes the response's held orders, and for
    /// [`Request::ListStandingOrders`] and
    /// [`Request::ListScheduledTransfers`], where it is 0; each with a
    /// successful response.
    HeldOrders {
        request: RequestId,
        account: u32,
        orders: HeldOrdersBatch,
    },
}

impl crate::framing::Message for ClientMessage {
    /// [`ClientMessage::Request`], which carries the backend state or a
    /// file to import, and [`ClientMessage::LoadPlugin`], a plugin's code.
    const LARGE_VARIANTS: &'static [u32] = &[0, 5];
}

impl crate::framing::Message for ServiceMessage {
    /// [`ServiceMessage::Statement`] and [`ServiceMessage::State`].
    const LARGE_VARIANTS: &'static [u32] = &[4, 6];

    /// A [`ServiceMessage::Statement`] holds what the bank says about the
    /// document besides it: the document's length is read from the fields
    /// in front of it.
    fn byte_string_len(variant: u32, payload: &[u8]) -> Option<usize> {
        /// The fields of a document's message up to its data.
        type Head<'a> = (u32, RequestId, u32, Option<&'a str>, &'a str, &'a [u8]);
        match variant {
            4 => postcard::take_from_bytes::<Head<'_>>(payload).ok().map(|((.., data), _)| data.len()),
            _ => Some(payload.len()),
        }
    }
}

impl Validate for SetupRequest {
    fn validate(&self) -> validate::Result {
        match self {
            SetupRequest::LookupBank { country, bank_code } => {
                ensure(
                    country.len() == 2 && country.bytes().all(|b| b.is_ascii_alphabetic()),
                    "setup.country",
                    "not an ISO 3166 alpha-2 code",
                )?;
                validate::short("setup.bank_code", bank_code)
            }
            SetupRequest::CreateLogin { name, kind, login } => {
                ensure(!name.trim().is_empty(), "setup.name", "empty")?;
                validate::short("setup.name", name)?;
                kind.validate()?;
                match kind {
                    ConnectionKind::FinTsPinTan(settings) => {
                        ensure(login.is_none(), "setup.login", "a FinTS backend chooses its login's reference")?;
                        validate_new_fints_login(settings)
                    }
                    // The settings are checked when decoded, like every
                    // plugin login's.
                    ConnectionKind::Plugin(_) => ensure(
                        login.as_deref().is_some_and(kontofux_model::is_plugin_login_ref),
                        "setup.login",
                        "a new plugin login needs the reference the app chose",
                    ),
                }
            }
            SetupRequest::ActivateLogin { connection }
            | SetupRequest::ReadLogin { connection }
            | SetupRequest::ListTanMedia { connection }
            | SetupRequest::RefreshAccounts { connection } => connection.validate(),
            SetupRequest::SelectTanMethod { connection, method, medium } => {
                connection.validate()?;
                ensure((900..=999).contains(method), "setup.method", "not a FinTS security function")?;
                validate_tan_medium(medium)
            }
        }
    }
}

impl Validate for SetupResponse {
    fn validate(&self) -> validate::Result {
        match self {
            SetupResponse::Bank(entry) => entry.as_ref().map_or(Ok(()), Validate::validate),
            SetupResponse::Login(login) => login.validate(),
            SetupResponse::TanMedia(media) => validate::items("setup.tan_media", media, validate::MAX_CHOICES),
            SetupResponse::Accounts(accounts) => validate::items("setup.accounts", accounts, validate::MAX_CHOICES),
        }
    }
}

impl Validate for Request {
    fn validate(&self) -> validate::Result {
        match self {
            Request::Capabilities => Ok(()),
            Request::Setup(setup) => setup.validate(),
            Request::FetchAccountData { connection, fetch } => {
                connection.validate()?;
                fetch.validate()
            }
            Request::FetchStatements { connection, request } => {
                connection.validate()?;
                request.validate()
            }
            Request::ImportFile(file) => file.validate(),
            Request::ListStandingOrders { connection, account }
            | Request::ListScheduledTransfers { connection, account }
            | Request::ListReturnableDebits { connection, account } => {
                connection.validate()?;
                account.validate()
            }
            Request::ListTrustedPayees { connection } | Request::ListExemptionOrders { connection } => {
                connection.validate()
            }
            Request::PrepareOrder { connection, order } => {
                connection.validate()?;
                order.validate()
            }
            Request::SubmitOrder { connection, order, prepared } => {
                connection.validate()?;
                order.validate()?;
                prepared.validate()
            }
        }
    }
}

impl Validate for Response {
    fn validate(&self) -> validate::Result {
        match self {
            Response::Capabilities(capabilities) => capabilities.validate(),
            Response::Setup(setup) => setup.validate(),
            Response::AccountData(data) => data.validate(),
            Response::Statements(results) => results.as_slice().validate(),
            Response::Imported(file) => file.validate(),
            Response::Prepared(prepared) => prepared.validate(),
            Response::Order(result) => result.validate(),
            Response::StandingOrders(listing) => listing.validate(),
            Response::ScheduledTransfers(listing) => listing.validate(),
            Response::ReturnableDebits(listing) => listing.validate(),
            Response::TrustedPayees(payees) => payees.validate(),
            Response::ExemptionOrders(listing) => listing.validate(),
        }
    }
}

impl Validate for ClientMessage {
    fn validate(&self) -> validate::Result {
        match self {
            ClientMessage::Request { id, state, settled, client, request } => {
                ensure(id.0 > 0, "request.id", "must be positive")?;
                validate::opt_state("request.state", state)?;
                if let Some(state) = state {
                    let own = request.state_login() == StateLogin::Existing(state.login.as_str());
                    ensure(own, "request.state", "not the state of the request's login")?;
                }
                ensure(settled.len() <= MAX_SETTLED_ORDERS, "request.settled", "too many entries")?;
                settled.iter().try_for_each(|entry| validate::reference("request.settled", entry))?;
                ensure(
                    settled.is_empty() || matches!(request.state_login(), StateLogin::Existing(_)),
                    "request.settled",
                    "for a request on no existing login",
                )?;
                client.validate()?;
                request.validate()
            }
            ClientMessage::Answer { prompt, answer } => {
                ensure(prompt.0 > 0, "answer.prompt", "must be positive")?;
                answer.validate()
            }
            ClientMessage::Cancel { request } => ensure(request.0 > 0, "cancel.request", "must be positive"),
            ClientMessage::Shutdown => Ok(()),
            ClientMessage::CheckpointDone { request, id, .. } => {
                ensure(request.0 > 0, "checkpoint_done.request", "must be positive")?;
                checkpoint_id("checkpoint_done.id", *id)
            }
            ClientMessage::LoadPlugin(code) => code.validate(),
        }
    }
}

impl Validate for ServiceMessage {
    fn validate(&self) -> validate::Result {
        match self {
            ServiceMessage::Ready { sandbox, plugin, .. } => {
                sandbox.validate()?;
                plugin.as_ref().map_or(Ok(()), Validate::validate)
            }
            ServiceMessage::Event { event, .. } => event.validate(),
            ServiceMessage::Prompt { prompt, body, .. } => {
                ensure(prompt.0 > 0, "prompt.id", "must be positive")?;
                body.validate()
            }
            ServiceMessage::PromptClosed { .. } => Ok(()),
            ServiceMessage::Statement { account, statement, .. } => {
                ensure((*account as usize) < validate::MAX_CHOICES, "statement.account", "out of range")?;
                statement.validate()
            }
            ServiceMessage::Response { outcome, .. } => match outcome {
                Ok(response) => response.validate(),
                Err(error) => error.validate(),
            },
            ServiceMessage::State { state, .. } => validate::state("state", state),
            ServiceMessage::Transactions { account, transactions, .. } => {
                let accounts = validate::MAX_IMPORTED_STATEMENTS;
                ensure((*account as usize) < accounts, "transactions.account", "out of range")?;
                ensure(!transactions.is_empty(), "transactions", "empty")?;
                validate::items("transactions", transactions, validate::MAX_TRANSACTIONS_PER_FRAME)
            }
            ServiceMessage::DepotMovements { account, movements, .. } => {
                ensure((*account as usize) < validate::MAX_CHOICES, "depot_movements.account", "out of range")?;
                ensure(!movements.is_empty(), "depot_movements", "empty")?;
                validate::items("depot_movements", movements, validate::MAX_MOVEMENTS_PER_FRAME)
            }
            ServiceMessage::Checkpoint { id, .. } => checkpoint_id("checkpoint.id", *id),
            ServiceMessage::LoginReport { report, .. } => report.validate(),
            ServiceMessage::TableRows { rows, .. } => {
                ensure(!rows.is_empty(), "table_rows", "empty")?;
                validate::items("table_rows", rows, validate::MAX_TABLE_ROWS_PER_FRAME)
            }
            ServiceMessage::HeldOrders { account, orders, .. } => {
                ensure((*account as usize) < validate::MAX_CHOICES, "held_orders.account", "out of range")?;
                orders.validate()
            }
        }
    }
}

fn checkpoint_id(field: &'static str, id: CheckpointId) -> validate::Result {
    ensure((1..=MAX_CHECKPOINTS).contains(&id.0), field, "out of range")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_round_trip() {
        let bytes = Handshake::current().encode();
        assert_eq!(bytes.len(), 12);
        assert_eq!(Handshake::decode(&bytes), Some(Handshake { version: PROTOCOL_VERSION }));

        let reply = HandshakeReply { version: 7, accepted: false };
        assert_eq!(HandshakeReply::decode(&reply.encode()), Some(reply));
    }

    #[test]
    fn garbage_is_not_a_handshake() {
        assert_eq!(Handshake::decode(b""), None);
        assert_eq!(Handshake::decode(b"KFXBANK\0\x01\0\0"), None);
        assert_eq!(Handshake::decode(b"XFXBANK\0\x01\0\0\0"), None);
        assert_eq!(Handshake::decode(b"KFXBANK\0\x01\0\0\0\0"), None);
        let mut reply = HandshakeReply { version: 1, accepted: true }.encode();
        *reply.last_mut().unwrap() = 2;
        assert_eq!(HandshakeReply::decode(&reply), None);
    }

    #[test]
    fn files_are_parsed_without_backend_state_and_within_limits() {
        use crate::types::FileFormat;
        let file = |len| Request::ImportFile(ImportFileRequest::statement(Some(FileFormat::Mt940), vec![b':'; len]));
        assert!(!file(1).uses_backend_state());
        assert!(file(1).is_interruptible_without_asking());
        assert!(file(validate::MAX_IMPORT_FILE_LEN).validate().is_ok());
        assert!(file(validate::MAX_IMPORT_FILE_LEN + 1).validate().is_err());
        let unnamed = Request::ImportFile(ImportFileRequest::statement(None, vec![b'<']));
        assert!(unnamed.validate().is_ok(), "the backend recognises the format");
    }

    #[test]
    fn statement_documents_are_bounded_and_never_empty() {
        let document = |len| ServiceMessage::Statement {
            request: RequestId(1),
            account: 0,
            statement: crate::types::Statement {
                backend_ref: None,
                media_type: "application/pdf".into(),
                data: vec![1; len],
                year: None,
                number: None,
                period_start: None,
                period_end: None,
                extras: kontofux_model::BankExtras::default(),
            },
        };
        assert!(document(validate::MAX_DOCUMENT_LEN).validate().is_ok());
        assert!(document(validate::MAX_DOCUMENT_LEN + 1).validate().is_err());
        assert!(document(0).validate().is_err(), "empty document");
    }

    #[test]
    fn server_ports_come_from_the_named_servers() {
        let settings = |url: &str| kontofux_model::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: url.into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        };
        let connection =
            |url: &str| ConnectionRef { kind: ConnectionKind::FinTsPinTan(settings(url)), backend_ref: None };
        let sync = |url: &str| Request::Setup(SetupRequest::RefreshAccounts { connection: connection(url) });
        assert_eq!(sync("https://fints.example/").server_ports(), [443]);
        assert_eq!(sync("https://fints.example:8443/").server_ports(), [8443]);
        let new_login = Request::Setup(SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: ConnectionKind::FinTsPinTan(settings("https://fints.example:3000/")),
            login: None,
        });
        assert_eq!(new_login.server_ports(), [3000]);
        assert!(Request::Capabilities.server_ports().is_empty());
        assert!(sync("not a url").server_ports().is_empty());
        assert_eq!(sync("https://fints.example/").server_urls(), ["https://fints.example/"]);
        assert!(Request::Capabilities.server_urls().is_empty());
    }

    /// A login in an answer is of the request's protocol: the bank helper
    /// can't hand back a plugin's login for a FinTS request (which the app
    /// would then store), nor a plugin host a FinTS one.
    #[test]
    fn a_login_answer_is_of_the_requests_protocol() {
        let fints = ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let plugin = ConnectionKind::Plugin(kontofux_model::PluginLogin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([7; 32]),
            settings: kontofux_model::PluginSettings::default(),
        });
        let login = |kind: &ConnectionKind| {
            Response::Setup(SetupResponse::Login(LoginInfo {
                backend_ref: "login".into(),
                kind: kind.clone(),
                tan_methods: vec![],
                status: crate::types::LoginStatus::Ready,
            }))
        };
        for (asked, other) in [(&fints, &plugin), (&plugin, &fints)] {
            let connection = ConnectionRef { kind: asked.clone(), backend_ref: Some("login".into()) };
            let chosen = asked.plugin().map(|_| "login".to_owned());
            let requests = [
                Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: asked.clone(), login: chosen }),
                Request::Setup(SetupRequest::ReadLogin { connection: connection.clone() }),
                Request::Setup(SetupRequest::ActivateLogin { connection: connection.clone() }),
                Request::Setup(SetupRequest::SelectTanMethod { connection, method: 942, medium: None }),
            ];
            for request in requests {
                assert!(request.accepts(&login(asked)), "{request:?}");
                assert!(!request.accepts(&login(other)), "{request:?}");
            }
        }
        let lookup = Request::Setup(SetupRequest::LookupBank { country: "DE".into(), bank_code: "12030000".into() });
        assert!(!lookup.accepts(&login(&fints)));
    }

    /// A plugin login names no server the bank helper could be let reach.
    #[test]
    fn a_plugin_login_names_no_server() {
        let kind = ConnectionKind::Plugin(kontofux_model::PluginLogin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([7; 32]),
            settings: kontofux_model::PluginSettings::default(),
        });
        let new_login = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: kind.clone(),
            login: Some(NEW_PLUGIN_LOGIN.into()),
        });
        assert!(new_login.validate().is_ok());
        assert!(new_login.server_urls().is_empty() && new_login.server_ports().is_empty());
        let connection = ConnectionRef { kind, backend_ref: Some("p1.x".into()) };
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection });
        assert!(refresh.server_urls().is_empty());
        assert!(refresh.connection_kind().is_some_and(|kind| kind.plugin().is_some()));
        assert!(new_login.connection_kind().is_some_and(|kind| kind.plugin().is_some()));
        assert_eq!(Request::Capabilities.connection_kind(), None);
    }

    /// A reference of a new plugin login, as the app makes one.
    const NEW_PLUGIN_LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

    fn plugin_kind(signer: u8, user: &str) -> ConnectionKind {
        use kontofux_model::plugin::PluginSetting;
        ConnectionKind::Plugin(kontofux_model::PluginLogin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([signer; 32]),
            settings: kontofux_model::PluginSettings::new([PluginSetting { key: "user".into(), value: user.into() }])
                .unwrap(),
        })
    }

    fn login_answer(kind: &ConnectionKind, backend_ref: &str) -> Response {
        Response::Setup(SetupResponse::Login(LoginInfo {
            backend_ref: backend_ref.into(),
            kind: kind.clone(),
            tan_methods: vec![],
            status: crate::types::LoginStatus::Ready,
        }))
    }

    /// The app chooses a new plugin login's reference; a FinTS backend
    /// chooses its own.
    #[test]
    fn a_new_plugin_login_carries_the_reference_the_app_chose() {
        let create = |kind: ConnectionKind, login: Option<&str>| {
            Request::Setup(SetupRequest::CreateLogin { name: "Card".into(), kind, login: login.map(str::to_owned) })
        };
        assert!(create(plugin_kind(1, "erika"), Some(NEW_PLUGIN_LOGIN)).validate().is_ok());
        assert!(create(plugin_kind(1, "erika"), None).validate().is_err(), "a plugin may not choose it");
        assert!(create(plugin_kind(1, "erika"), Some("login")).validate().is_err(), "not the app's form");
        let fints = connection_of(None).kind;
        assert!(create(fints.clone(), None).validate().is_ok());
        assert!(create(fints, Some(NEW_PLUGIN_LOGIN)).validate().is_err());

        let new_login = create(plugin_kind(1, "erika"), Some(NEW_PLUGIN_LOGIN));
        assert_eq!(new_login.new_login_ref(), Some(NEW_PLUGIN_LOGIN));
        assert_eq!(new_login.login_ref(), Some(NEW_PLUGIN_LOGIN));
        assert_eq!(new_login.state_login(), StateLogin::New);
        assert!(new_login.contacts_bank() && new_login.may_prompt(), "a plugin's setup reaches its service");
        let fints_login = create(connection_of(None).kind, None);
        assert!(!fints_login.contacts_bank(), "a FinTS login is created offline");
        assert_eq!(fints_login.new_login_ref(), None);
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: connection_of(Some("7")) });
        assert_eq!(refresh.new_login_ref(), None);
        assert_eq!(refresh.login_ref(), Some("7"));
    }

    /// A plugin's answer names exactly the request's login: its reference,
    /// plugin, signer and settings. A plugin can't hand back another
    /// connection's login, nor change who signed it or its settings.
    #[test]
    fn a_plugin_login_answer_is_exactly_the_requests_login() {
        let kind = plugin_kind(1, "erika");
        let create = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: kind.clone(),
            login: Some(NEW_PLUGIN_LOGIN.into()),
        });
        assert!(create.accepts(&login_answer(&kind, NEW_PLUGIN_LOGIN)));
        for (other_kind, other_ref) in [
            (&kind, "p1.BBECAwQFBgcICQoLDA0ODw"),
            (&kind, "7"),
            (&plugin_kind(2, "erika"), NEW_PLUGIN_LOGIN),
            (&plugin_kind(1, "max"), NEW_PLUGIN_LOGIN),
        ] {
            assert!(!create.accepts(&login_answer(other_kind, other_ref)), "{other_kind:?} {other_ref}");
        }
        let connection = ConnectionRef { kind: kind.clone(), backend_ref: Some(NEW_PLUGIN_LOGIN.into()) };
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: connection.clone() });
        assert!(refresh.accepts(&Response::Setup(SetupResponse::Accounts(vec![]))));
        let read = Request::Setup(SetupRequest::ReadLogin { connection });
        assert!(read.accepts(&login_answer(&kind, NEW_PLUGIN_LOGIN)));
        assert!(!read.accepts(&login_answer(&kind, "p1.BBECAwQFBgcICQoLDA0ODw")));
        assert!(!read.accepts(&login_answer(&plugin_kind(2, "erika"), NEW_PLUGIN_LOGIN)));

        // FinTS logins stay as they were: the backend names them.
        let fints = connection_of(None).kind;
        let fints_create =
            Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: fints.clone(), login: None });
        assert_eq!(fints_create.expected_plugin_login(), None);
        assert!(fints_create.accepts(&login_answer(&fints, "whatever")));
    }

    /// A new plugin login's states name the chosen reference from the
    /// first one on.
    #[test]
    fn the_state_guard_of_a_new_plugin_login_admits_only_its_reference() {
        let create = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: plugin_kind(1, "erika"),
            login: Some(NEW_PLUGIN_LOGIN.into()),
        });
        let mut guard = StateGuard::for_request(&create);
        assert!(guard.admit("p1.BBECAwQFBgcICQoLDA0ODw").is_err());
        assert!(guard.admit("7").is_err());
        assert_eq!(guard.admit(NEW_PLUGIN_LOGIN), Ok(()));
        assert_eq!(guard.admit(NEW_PLUGIN_LOGIN), Ok(()));
    }

    #[test]
    fn the_sandbox_report_travels_with_ready() {
        use crate::sandbox::{LandlockReport, SandboxReport, SeccompReport, UnixSocketNeed};
        let ready = |sandbox| ServiceMessage::Ready {
            backend: BackendId::new("kontofux-fints").unwrap(),
            sandbox,
            plugin: None,
        };
        let report = SandboxReport::Applied {
            landlock: Some(LandlockReport { abi: 6, network: true, scoped: true }),
            seccomp: Some(SeccompReport { unix_sockets_for: vec![UnixSocketNeed::NameResolution] }),
        };
        let frame = crate::framing::encode_message(&ready(report.clone())).unwrap();
        let decoded: ServiceMessage = crate::framing::read_message(&mut &frame[..]).unwrap();
        assert_eq!(decoded, ready(report));
        let implausible = SandboxReport::Applied {
            landlock: Some(LandlockReport { abi: 0, network: false, scoped: false }),
            seccomp: None,
        };
        assert!(ready(implausible).validate().is_err());
    }

    #[test]
    fn only_local_queries_run_without_backend_state() {
        let lookup = Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() });
        for request in [Request::Capabilities, lookup] {
            assert!(!request.uses_backend_state());
            assert!(request.is_interruptible_without_asking());
        }
        let read = Request::Setup(SetupRequest::ReadLogin { connection: connection_of(Some("1")) });
        assert!(read.uses_backend_state() && !read.is_interruptible_without_asking());
    }

    fn connection_of(login: Option<&str>) -> ConnectionRef {
        ConnectionRef {
            kind: ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.invalid/".into(),
                user_id: "user".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: login.map(str::to_owned),
        }
    }

    #[test]
    fn a_request_carries_the_state_of_its_own_login_only() {
        let sync = |login| Request::Setup(SetupRequest::RefreshAccounts { connection: connection_of(login) });
        assert_eq!(sync(Some("7")).state_login(), StateLogin::Existing("7"));
        assert_eq!(sync(None).state_login(), StateLogin::None, "no login yet, so no state");
        let create = Request::Setup(SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: connection_of(None).kind,
            login: None,
        });
        assert_eq!(create.state_login(), StateLogin::New);
        let read = Request::Setup(SetupRequest::ReadLogin { connection: connection_of(Some("7")) });
        assert_eq!(read.state_login(), StateLogin::Existing("7"));
        assert_eq!(Request::Capabilities.state_login(), StateLogin::None);

        let state = |login: &str| BackendState {
            backend: BackendId::new("fake").unwrap(),
            login: login.into(),
            format: 1,
            data: vec![],
            captured_at: kontofux_model::Timestamp(0),
        };
        let message = |login: &str, request| ClientMessage::Request {
            id: RequestId(1),
            state: Some(state(login)),
            settled: vec![],
            client: ClientInfo::default(),
            request,
        };
        assert!(message("7", sync(Some("7"))).validate().is_ok());
        assert!(message("8", sync(Some("7"))).validate().is_err());
        assert!(message("7", create).validate().is_err(), "a new login has no state yet");
        assert!(message("", sync(Some(""))).validate().is_err(), "a state names its login");
    }

    #[test]
    fn the_state_guard_holds_a_request_to_one_login() {
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: connection_of(Some("7")) });
        let mut existing = StateGuard::for_request(&refresh);
        assert_eq!(existing.admit("7"), Ok(()));
        assert!(existing.admit("8").is_err());

        let create = Request::Setup(SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: connection_of(None).kind,
            login: None,
        });
        let mut new = StateGuard::for_request(&create);
        assert_eq!(new.admit("9"), Ok(()));
        assert_eq!(new.admit("9"), Ok(()));
        assert!(new.admit("7").is_err());

        assert!(StateGuard::for_request(&Request::Capabilities).admit("7").is_err());
    }

    #[test]
    fn only_orders_and_statements_may_checkpoint() {
        let connection = || connection_of(Some("1"));
        let statements = crate::types::StatementsRequest { accounts: vec![AccountRef::default()] };
        assert!(Request::FetchStatements { connection: connection(), request: statements }.may_checkpoint());
        let sync = |statements| Request::FetchAccountData {
            connection: connection(),
            fetch: FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![],
                statements,
                movements_without_tan: true,
            },
        };
        assert!(sync(vec![AccountRef::default()]).may_checkpoint());
        assert!(!sync(vec![]).may_checkpoint(), "a sync that brings no documents never waits for the database");
        assert!(
            !Request::Setup(SetupRequest::RefreshAccounts { connection: connection_of(Some("1")) }).may_checkpoint()
        );
        assert!(!Request::Capabilities.may_checkpoint());
        let done = |id| ClientMessage::CheckpointDone { request: RequestId(1), id: CheckpointId(id), stored: true };
        assert!(done(1).validate().is_ok());
        assert!(done(MAX_CHECKPOINTS).validate().is_ok());
        assert!(done(0).validate().is_err());
        assert!(done(MAX_CHECKPOINTS + 1).validate().is_err());
        let checkpoint = |id| ServiceMessage::Checkpoint { request: RequestId(1), id: CheckpointId(id) };
        assert!(checkpoint(MAX_CHECKPOINTS + 1).validate().is_err());
    }

    /// Which requests talk to the bank decides how the app starts the
    /// helper (`--offline`: no network at all) and whether the user may be
    /// asked anything: every request kind, decided in one place.
    #[test]
    fn only_requests_that_talk_to_the_bank_go_online_or_prompt() {
        let connection = || ConnectionRef {
            kind: ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.invalid/".into(),
                user_id: "user".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: Some("1".into()),
        };
        let offline = [
            Request::Capabilities,
            Request::ImportFile(ImportFileRequest::statement(Some(crate::FileFormat::Mt940), vec![b'x'])),
            Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() }),
            Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: connection().kind, login: None }),
            Request::Setup(SetupRequest::ReadLogin { connection: connection() }),
            Request::Setup(SetupRequest::SelectTanMethod { connection: connection(), method: 942, medium: None }),
            Request::PrepareOrder { connection: connection(), order: transfer(1) },
        ];
        for request in offline {
            assert!(!request.contacts_bank(), "{request:?}");
            assert!(!request.may_prompt(), "{request:?}");
        }
        let account = AccountRef::default();
        let online = [
            Request::Setup(SetupRequest::ActivateLogin { connection: connection() }),
            Request::Setup(SetupRequest::ListTanMedia { connection: connection() }),
            Request::Setup(SetupRequest::RefreshAccounts { connection: connection() }),
            Request::FetchAccountData {
                connection: connection(),
                fetch: crate::types::FetchRequest {
                    held_orders: vec![],
                    instant_orders: vec![],
                    accounts: vec![],
                    movements_without_tan: false,
                    statements: vec![],
                },
            },
            Request::FetchStatements {
                connection: connection(),
                request: crate::types::StatementsRequest { accounts: vec![] },
            },
            Request::SubmitOrder { connection: connection(), order: transfer(1), prepared: prepared() },
            Request::ListStandingOrders { connection: connection(), account: account.clone() },
            Request::ListScheduledTransfers { connection: connection(), account: account.clone() },
            Request::ListReturnableDebits { connection: connection(), account },
            Request::ListTrustedPayees { connection: connection() },
            Request::ListExemptionOrders { connection: connection() },
        ];
        for request in online {
            assert!(request.contacts_bank(), "{request:?}");
            assert!(request.may_prompt(), "{request:?}");
        }
    }

    #[test]
    fn only_submitted_orders_send_orders() {
        let connection = connection_of(Some("1"));
        assert!(!Request::Capabilities.sends_order());
        let account = AccountRef::default();
        for listing in [
            Request::ListStandingOrders { connection: connection.clone(), account: account.clone() },
            Request::ListScheduledTransfers { connection: connection.clone(), account: account.clone() },
            Request::ListReturnableDebits { connection: connection.clone(), account },
            Request::ListTrustedPayees { connection: connection.clone() },
            Request::ListExemptionOrders { connection: connection.clone() },
        ] {
            assert!(!listing.sends_order() && !listing.may_checkpoint(), "{listing:?}");
            assert!(listing.may_prompt(), "listing may need a TAN");
        }
        assert!(Request::SubmitOrder { connection, order: transfer(1), prepared: prepared() }.sends_order());
    }

    fn transfer(order_ref: u64) -> OrderRequest {
        OrderRequest::Transfer(crate::orders::PaymentRequest {
            order_ref,
            account: AccountRef::default(),
            kind: crate::orders::PaymentKind::Standard,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: kontofux_model::Money::from_minor(100, kontofux_model::Currency::EUR),
            purpose: "Rent".into(),
            end_to_end_reference: "E2E".into(),
        })
    }

    fn prepared() -> PreparedOrder {
        PreparedOrder {
            summary: crate::orders::OrderSummary {
                kind: crate::orders::OrderKind::Transfer(crate::orders::PaymentKind::Standard),
                account_iban: None,
                ordering_name: "Max".into(),
                payee_name: "Erika Mustermann".into(),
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

    #[test]
    fn preparing_is_offline_and_submitting_sends_the_order() {
        let prepare = Request::PrepareOrder { connection: connection_of(Some("1")), order: transfer(5) };
        assert!(!prepare.may_prompt() && !prepare.sends_order() && !prepare.may_checkpoint());
        assert_eq!(prepare.state_login(), StateLogin::Existing("1"), "preparing needs the login's state");
        assert!(prepare.accepts(&Response::Prepared(prepared())));

        let submit =
            Request::SubmitOrder { connection: connection_of(Some("1")), order: transfer(5), prepared: prepared() };
        assert!(submit.may_prompt() && submit.sends_order() && submit.may_checkpoint());
        assert!(!submit.is_interruptible_without_asking());
        let result = |order_ref| {
            Response::Order(crate::orders::OrderResult {
                order_ref,
                outcome: crate::orders::PaymentOutcome::Accepted,
                payee_verification: None,
                payee_warning_accepted: false,
                instant_status: None,
                extras: kontofux_model::BankExtras::default(),
            })
        };
        assert!(submit.accepts(&result(5)));
        assert!(!submit.accepts(&result(6)), "the result of another order");
        assert!(!submit.accepts(&Response::Prepared(prepared())));
    }

    #[test]
    fn settled_entries_go_only_with_an_existing_logins_request() {
        let message = |settled: Vec<u64>, request| ClientMessage::Request {
            id: RequestId(1),
            state: None,
            settled: settled.iter().map(u64::to_string).collect(),
            client: ClientInfo::default(),
            request,
        };
        let sync = |login| Request::Setup(SetupRequest::RefreshAccounts { connection: connection_of(login) });
        assert!(message(vec![1, 2], sync(Some("7"))).validate().is_ok());
        assert!(message(vec![1], sync(None)).validate().is_err());
        assert!(message(vec![1], Request::Capabilities).validate().is_err());
        let too_many = (0..=MAX_SETTLED_ORDERS as u64).collect();
        assert!(message(too_many, sync(Some("7"))).validate().is_err());
    }

    #[test]
    fn country_codes_are_checked() {
        let lookup = |country: &str| {
            SetupRequest::LookupBank { country: country.into(), bank_code: "12345678".into() }.validate()
        };
        assert!(lookup("de").is_ok());
        assert!(lookup("DE").is_ok());
        assert!(lookup("deu").is_err());
        assert!(lookup("d1").is_err());
    }

    #[test]
    fn tan_methods_are_fints_security_functions() {
        let select = |method| SetupRequest::SelectTanMethod {
            connection: ConnectionRef {
                kind: ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
                    bank_code: "12030000".into(),
                    bic: None,
                    server_url: "https://fints.example.com/".into(),
                    user_id: "login".into(),
                    customer_id: None,
                    tan_method: None,
                    tan_medium: None,
                }),
                backend_ref: Some("1".into()),
            },
            method,
            medium: None,
        };
        assert!(select(942).validate().is_ok());
        assert!(select(899).validate().is_err());
        assert!(select(1000).validate().is_err());
    }

    #[test]
    fn ids_must_be_positive() {
        let request = ClientMessage::Request {
            id: RequestId(0),
            state: None,
            settled: vec![],
            client: ClientInfo::default(),
            request: Request::Capabilities,
        };
        assert!(request.validate().is_err());
        assert!(ClientMessage::Cancel { request: RequestId(0) }.validate().is_err());
        assert!(ClientMessage::Answer { prompt: PromptId(0), answer: Answer::Cancel }.validate().is_err());
    }
}
