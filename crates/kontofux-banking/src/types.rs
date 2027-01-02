/* types.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Backend-neutral data exchanged with a banking backend.
//!
//! These types describe *what* a bank operation needs and returns, in
//! Kontofux's own terms: amounts are exact [`Money`], dates are core
//! [`Date`]s, and the backend's own identifiers only appear as opaque
//! `backend_ref` strings. Mapping them into the database (deduplication,
//! account linking) is the app's job.

use std::fmt;

use kontofux_model::extras::Scope;
use kontofux_model::fints;
use kontofux_model::sepa;
use kontofux_model::{
    AccountServices, AccountType, BackendId, BankAccount, BankExtras, BookingStatus, ConnectionKind, Currency, Date,
    FinTsPinTan, Isin, Money, MoreServices, PayeeVerification, PendingListFailure, PendingReport, Quantity,
    SecurityPrice, StandingOrderPeriod, StandingOrderSchedule, TrackedOrder, Wkn,
};
use serde::{Deserialize, Serialize};

use crate::error::BankError;
use crate::held::{AccountHeldOrders, HeldOrdersFetch};
use crate::import::{ImportFileKind, ReadHints};
use crate::instant::{InstantAnswer, InstantOrder};
use crate::validate::{self, ensure, Validate};

/// A connection protocol, i.e. a [`ConnectionKind`] without its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionProtocol {
    FinTsPinTan,
    /// A login through a plugin.
    Plugin,
}

impl ConnectionProtocol {
    pub fn of(kind: &ConnectionKind) -> Self {
        match kind {
            ConnectionKind::FinTsPinTan(_) => Self::FinTsPinTan,
            ConnectionKind::Plugin(_) => Self::Plugin,
        }
    }
}

/// A library or component behind the backend and its version, for display
/// (e.g. in Preferences and bug reports).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentVersion {
    pub name: String,
    pub version: String,
}

/// Which operations a backend implements. The UI offers only these.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportedOperations {
    /// Setting up and maintaining logins ([`crate::SetupRequest`]).
    pub setup: bool,
    pub balances: bool,
    pub transactions: bool,
    /// Electronic statements ([`crate::Request::FetchStatements`]).
    pub statements: bool,
    /// A depot's statement of holdings ([`AccountFetch::holdings`]).
    pub holdings: bool,
    /// A depot's movements ([`AccountFetch::depot_movements`]).
    pub depot_movements: bool,
    /// Reading statement files ([`crate::Request::ImportFile`]): camt,
    /// MT940 and MT942.
    pub import_files: bool,
    /// SEPA credit transfers ([`crate::Request::SubmitOrder`]). Never
    /// offered without Verification of Payee, which is mandatory for
    /// transfers in the euro area; the same holds for every other operation
    /// that sends money or sets up a standing order.
    pub transfers: bool,
    /// SEPA instant credit transfers.
    pub instant_transfers: bool,
    /// Transfers with a requested execution date in the future.
    pub dated_transfers: bool,
    /// Listing and deleting standing orders.
    pub standing_orders: bool,
    /// Creating and changing standing orders.
    pub standing_order_changes: bool,
    /// Listing direct debits that can be returned, and returning them.
    pub debit_returns: bool,
    /// Listing the payees the login trusts, and changing that list.
    pub trusted_payees: bool,
    /// Listing, submitting, changing and deleting exemption orders.
    pub exemption_orders: bool,
}

impl SupportedOperations {
    /// Whether any operation that sends money (or sets up payments) is
    /// offered.
    pub fn sends_payments(&self) -> bool {
        self.transfers || self.instant_transfers || self.dated_transfers || self.standing_order_changes
    }
}

/// Which kinds of TAN challenges a backend presents through its prompts
/// ([`crate::TanChallenge`], [`crate::Prompt::Decoupled`]), for display
/// and so the UI can warn about TAN methods it would have to refuse.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportedTanKinds {
    /// TAN by text message or app, typed in ([`crate::TanChallenge::Text`]).
    pub text: bool,
    /// chipTAN with manual entry ([`crate::TanChallenge::ChipTanManual`]).
    pub chiptan_manual: bool,
    /// chipTAN optical ([`crate::TanChallenge::Flicker`]).
    pub chiptan_flicker: bool,
    /// photoTAN / chipTAN QR ([`crate::TanChallenge::Image`]).
    pub image: bool,
    /// Approval in the bank's app ([`crate::Prompt::Decoupled`]).
    pub decoupled: bool,
}

/// What a backend can do, reported by [`crate::Request::Capabilities`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub backend: BackendId,
    /// Human-readable name of the backend, e.g. a library name.
    pub backend_name: String,
    pub components: Vec<ComponentVersion>,
    pub protocols: Vec<ConnectionProtocol>,
    /// Whether the backend checks payee names with the bank (Verification
    /// of Payee) before transfers.
    pub verification_of_payee: bool,
    pub operations: SupportedOperations,
    pub tan_kinds: SupportedTanKinds,
}

/// Who is connecting to the bank. Sent with every request; backends pass
/// it on where the bank protocol requires it. The FinTS product
/// registration isn't part of it: it is built into the backend, so the app
/// never holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// The application's version as FinTS transmits it (see
    /// [`kontofux_model::fints::product_version`]); `None` lets the backend
    /// send its own.
    pub product_version: Option<String>,
}

/// Identifies a login for an operation: its protocol settings plus the
/// backend's own reference to it (once the backend has created one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionRef {
    pub kind: ConnectionKind,
    pub backend_ref: Option<String>,
}

/// Identifies an account behind a login. `backend_ref` is the backend's
/// reference; the other fields identify the account if the reference is
/// missing or stale.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRef {
    pub backend_ref: Option<String>,
    pub iban: Option<String>,
    pub account_number: Option<String>,
    pub sub_account_id: Option<String>,
    pub bank_code: Option<String>,
}

/// An inclusive date range; `to: None` means "until today".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateRange {
    pub from: Date,
    pub to: Option<Date>,
}

/// A bank found by [`crate::SetupRequest::LookupBank`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankDirectoryEntry {
    pub name: Option<String>,
    pub bic: Option<String>,
    pub location: Option<String>,
    /// The bank's server for the requested protocol, if known.
    pub server_url: Option<String>,
}

/// A TAN method a login may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TanMethodInfo {
    /// FinTS security function code, e.g. 942.
    pub function: u32,
    /// The bank's name for it, if known.
    pub name: Option<String>,
    /// Whether the method needs a TAN medium chosen (the phone or TAN
    /// generator the bank sends the challenge to).
    pub medium_required: bool,
}

/// What a login's setup needs next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginStatus {
    /// The login has not been synchronised with the bank yet
    /// ([`crate::SetupRequest::ActivateLogin`]).
    Synchronize,
    /// Set up: the login can reach its accounts (the backend synchronises
    /// it again by itself where the bank asks for that).
    Ready,
    /// The user chooses a TAN method from [`LoginInfo::tan_methods`]
    /// ([`crate::SetupRequest::SelectTanMethod`]).
    ChooseTanMethod,
    /// The chosen TAN method needs a TAN medium: listed by
    /// [`crate::SetupRequest::ListTanMedia`] or typed in, then chosen with
    /// [`crate::SetupRequest::SelectTanMethod`].
    ChooseTanMedium,
}

/// A login as the backend knows it. The chosen TAN method and medium are
/// the `kind`'s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginInfo {
    pub backend_ref: String,
    pub kind: ConnectionKind,
    pub tan_methods: Vec<TanMethodInfo>,
    pub status: LoginStatus,
}

/// A TAN medium of the user: a phone or TAN generator registered with the
/// bank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TanMediumInfo {
    /// The name to choose it by.
    pub name: String,
    /// Whether the bank has it active (an inactive one is a new card not
    /// yet in use, or an old one).
    pub active: bool,
}

/// An account reported by the bank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccount {
    pub reference: AccountRef,
    /// The bank's name for the account or product.
    pub name: Option<String>,
    pub owner: Option<String>,
    pub bic: Option<String>,
    pub currency: Option<Currency>,
    pub account_type: Option<AccountType>,
}

impl RemoteAccount {
    /// The account in the terms the database links accounts by.
    pub fn to_bank_account(&self) -> BankAccount {
        BankAccount {
            backend_ref: self.reference.backend_ref.clone(),
            iban: self.reference.iban.clone(),
            bic: self.bic.clone(),
            account_number: self.reference.account_number.clone(),
            sub_account_id: self.reference.sub_account_id.clone(),
            bank_code: self.reference.bank_code.clone(),
            name: self.name.clone(),
            owner: self.owner.clone(),
            currency: self.currency,
            account_type: self.account_type,
        }
    }
}

/// A balance reported by the bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub amount: Money,
    pub date: Option<Date>,
}

/// A booking (or pending entry) reported by the bank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteTransaction {
    pub booking_date: Date,
    pub value_date: Option<Date>,
    /// Signed: negative = money leaving the account.
    pub amount: Money,
    /// Booked, or a provisional entry (pending, future).
    pub status: BookingStatus,
    pub counterparty_name: Option<String>,
    pub counterparty_iban: Option<String>,
    pub counterparty_bic: Option<String>,
    pub purpose: String,
    pub end_to_end_reference: Option<String>,
    /// The ordering party's reference ("Kundenreferenz").
    pub customer_reference: Option<String>,
    pub mandate_reference: Option<String>,
    pub creditor_id: Option<String>,
    pub purpose_code: Option<String>,
    pub transaction_code: Option<String>,
    pub booking_key: Option<String>,
    pub booking_text: Option<String>,
    pub text_key_extension: Option<String>,
    pub primanota_number: Option<String>,
    pub batch_reference: Option<String>,
    pub return_reason: Option<String>,
    /// The bank's booking reference, the primary duplicate-detection key.
    pub bank_ref: Option<String>,
    /// Another id assigned by the bank or backend.
    pub external_id: Option<String>,
    /// What else the bank said about it ([`Scope::Transaction`]).
    pub extras: BankExtras,
}

/// What to fetch for one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountFetch {
    pub account: AccountRef,
    /// Fetch the booked and available balances.
    pub balances: bool,
    /// Fetch the booked and pending transactions in this range.
    pub transactions: Option<DateRange>,
    /// Ask for the bank's own list of pending transactions with them, where the
    /// answer names none and the bank gives it without a TAN. The app doesn't
    /// want it for a while after it failed.
    pub pending_list: bool,
    /// Fetch the statement of holdings (of a depot).
    pub holdings: bool,
    /// Fetch the movements of securities (of a depot) in this range.
    pub depot_movements: Option<DateRange>,
}

/// What [`crate::Request::FetchAccountData`] fetches: for some accounts of
/// one login, in one bank dialog where the backend can.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRequest {
    pub accounts: Vec<AccountFetch>,
    /// Then, after all of `accounts`, the lists of the orders the bank holds
    /// for these; only along with account data. They never make the bank or
    /// the user be asked for a TAN ([`crate::SyncHeldOrders`]).
    pub held_orders: Vec<HeldOrdersFetch>,
    /// Then where these instant transfers stand, each asked once; as the lists
    /// only along with account data, and without a TAN
    /// ([`crate::InstantOutcome`]). At most [`validate::MAX_INSTANT_ORDERS`].
    pub instant_orders: Vec<InstantOrder>,
    /// Then the new electronic statements of these
    /// (as [`StatementsRequest`] does): they come along with a sync, by the
    /// accounts' schedules. A TAN or approval for them the user may skip
    /// ([`crate::Prompt::is_skippable`]). Their documents name an account by
    /// its index here.
    pub statements: Vec<AccountRef>,
    /// Leave out the movements of depots whose bank asks for a TAN for them
    /// ([`AccountData::movements_need_tan`]).
    pub movements_without_tan: bool,
}

/// What a [`FetchRequest`] brought.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedData {
    /// One result per account of [`FetchRequest::accounts`], in its order.
    pub accounts: Vec<AccountFetchResult>,
    /// One result per entry of [`FetchRequest::held_orders`], in its order.
    pub held_orders: Vec<AccountHeldOrders>,
    /// One answer per entry of [`FetchRequest::instant_orders`], in its order.
    pub instant_orders: Vec<InstantAnswer>,
    /// One result per account of [`FetchRequest::statements`], in its order.
    pub statements: Vec<SyncStatementsResult>,
}

impl From<Vec<AccountFetchResult>> for FetchedData {
    /// The data of a request for nothing else.
    fn from(accounts: Vec<AccountFetchResult>) -> Self {
        Self { accounts, ..Self::default() }
    }
}

impl FetchedData {
    /// Whether it answers `request`: one result per account it names, in
    /// its order, and only what was asked for.
    pub fn answers(&self, request: &FetchRequest) -> bool {
        self.accounts.len() == request.accounts.len()
            && self.accounts.iter().zip(&request.accounts).all(|(result, asked)| result.answers(asked))
            && self.held_orders.len() == request.held_orders.len()
            && self.held_orders.iter().zip(&request.held_orders).all(|(result, asked)| result.answers(asked))
            && self.instant_orders.len() == request.instant_orders.len()
            && self.instant_orders.iter().zip(&request.instant_orders).all(|(answer, asked)| answer.answers(asked))
            && self.statements.len() == request.statements.len()
            && self.statements.iter().zip(&request.statements).all(|(result, asked)| result.account == *asked)
    }
}

/// The outcome for one account of [`FetchRequest::statements`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatementsResult {
    pub account: AccountRef,
    pub outcome: SyncStatements,
}

/// How fetching an account's statements along with a sync went. Whatever it
/// is, the account data of the same request are in the response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncStatements {
    Fetched(AccountStatements),
    /// The bank asked for a TAN (or an approval), and the user skipped it.
    /// Documents stored before that are kept.
    Skipped,
    Failed(BankError),
    /// The operation ended before the account's turn; another account's
    /// result says why, unless the user cancelled it.
    NotTried,
}

/// What the bank said in one statement (or report) beyond its transactions
/// or movements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStatement {
    /// The day of its closing balance, else of its last booking; `None` if
    /// it names neither.
    pub day: Option<Date>,
    /// Never empty ([`Scope::Statement`]).
    pub extras: BankExtras,
}

/// Balances and transactions of one account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountData {
    pub booked_balance: Option<Balance>,
    /// The balance including pending entries (FinTS "noted" balance), if
    /// the bank reports one.
    pub available_balance: Option<Balance>,
    /// What else the bank said with the balances ([`Scope::Account`]); empty
    /// if none were requested.
    pub balance_details: BankExtras,
    /// Booked and pending entries, if transactions were requested and the
    /// bank provides them for this account; `None` otherwise.
    pub transactions: Option<Vec<RemoteTransaction>>,
    /// The range the transactions cover, with them: the requested one, or a
    /// part of it where the bank keeps transactions for a limited time only
    /// (a later start) or reports no end.
    pub read_range: Option<DateRange>,
    /// What the statements the transactions come from say beyond them, at
    /// most [`validate::MAX_STATEMENT_RECORDS`]; empty if none were requested.
    pub statements: Vec<RemoteStatement>,
    /// The transactions are not all the bank holds for the range: entries
    /// it sent couldn't be read, or it cut its answer short. The app then
    /// takes the booked entries only and syncs the range again next time.
    pub incomplete: bool,
    /// What is known of the pending entries: whether those in `transactions`
    /// are all there are. Only with transactions.
    pub pending: PendingReport,
    /// How asking for the bank's own list of pending transactions failed; the
    /// transactions are there all the same. Only where it was wanted
    /// ([`AccountFetch::pending_list`]).
    pub pending_list_failure: Option<PendingListFailure>,
    /// Entries the backend received but couldn't represent
    /// exactly — e.g. an amount with more decimals than its currency has —
    /// and therefore left out.
    pub skipped_entries: u32,
    /// A depot's statement of holdings, if it was requested and the bank
    /// provides one for this account; `None` otherwise.
    pub holdings: Option<RemoteHoldings>,
    /// A depot's movements, if they were requested and the bank provides
    /// them for this account; `None` otherwise.
    pub depot_movements: Option<RemoteDepotMovements>,
    /// The depot's movements were requested, and the bank asks for a TAN
    /// each time it sends them: they are only there if the request wants
    /// them all the same ([`FetchRequest::movements_without_tan`]).
    pub movements_need_tan: bool,
}

/// A security as the bank names it. At least one of ISIN, WKN and name is
/// given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSecurity {
    pub isin: Option<Isin>,
    pub wkn: Option<Wkn>,
    /// The bank's description of it (at most
    /// [`validate::MAX_SECURITY_NAME_LEN`] bytes).
    pub name: String,
    /// The bank's code for the type of security as it sent it (FinTS: the
    /// WM "Wertpapierart"); never interpreted by the protocol.
    pub type_code: Option<String>,
    /// What else the bank said about it ([`Scope::Security`]).
    pub extras: BankExtras,
}

/// A depot's statement of holdings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHoldings {
    /// The day the holdings are of, if the bank said.
    pub as_of: Option<Date>,
    /// The time of that day, in minutes after midnight, if the bank said.
    pub as_of_minutes: Option<u16>,
    /// The depot's total value, if the bank reported one the backend can
    /// represent exactly.
    pub total_value: Option<Money>,
    /// In the bank's order.
    pub positions: Vec<RemotePosition>,
    /// The positions are not all the bank holds: parts couldn't be read,
    /// or the bank cut its answer short.
    pub incomplete: bool,
    /// Positions the backend received but couldn't represent (or read),
    /// and therefore left out.
    pub skipped: u32,
    /// What else the bank said in the statement ([`Scope::Holdings`]).
    pub extras: BankExtras,
}

/// One position of [`RemoteHoldings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePosition {
    pub security: RemoteSecurity,
    /// As the bank reports it: negative for a pending delivery or a short
    /// position.
    pub quantity: Quantity,
    pub price: Option<SecurityPrice>,
    /// The day the price was quoted, if the bank said.
    pub price_date: Option<Date>,
    /// The position's value, in one or more currencies (at most
    /// [`validate::MAX_MARKET_VALUES`]).
    pub market_values: Vec<Money>,
    /// The bank's (average) purchase price.
    pub cost_price: Option<SecurityPrice>,
    pub purchase_date: Option<Date>,
    /// What else the bank said about it ([`Scope::Position`]).
    pub extras: BankExtras,
}

/// A depot's movements of securities in a date range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDepotMovements {
    /// The range the movements cover: the requested one, or a part of it
    /// where the bank reports a later start or no end.
    pub read_range: DateRange,
    /// In the bank's order.
    pub entries: Vec<RemoteSecurityMovement>,
    /// The movements are not all the bank holds for the range.
    pub incomplete: bool,
    /// Movements the backend received but couldn't represent (or read),
    /// and therefore left out.
    pub skipped: u32,
    /// What the statements the movements come from say beyond them, at most
    /// [`validate::MAX_STATEMENT_RECORDS`].
    pub statements: Vec<RemoteStatement>,
}

/// Whether securities came into a depot or left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MovementDirection {
    Receipt,
    Delivery,
}

/// Why securities moved, as the bank tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MovementIndicator {
    /// A trade (or a transfer, without an amount).
    Settlement,
    CorporateAction,
    Collateral,
    /// Securities lent or borrowed.
    Lending,
    Other,
}

/// One movement of [`RemoteDepotMovements`]. It has a trade date, a
/// settlement date or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSecurityMovement {
    pub security: RemoteSecurity,
    pub direction: MovementDirection,
    pub indicator: MovementIndicator,
    /// As the bank wrote it; `direction` says which way it moved.
    pub quantity: Quantity,
    /// The cash that moved, as the bank signs it, if any.
    pub settlement: Option<Money>,
    /// The bank's price of the security for the movements it reports.
    pub price: Option<SecurityPrice>,
    pub trade_date: Option<Date>,
    pub settlement_date: Option<Date>,
    /// It reverses an earlier movement with the same content.
    pub reversal: bool,
    /// The bank's text about it, lines joined by line breaks (at most
    /// [`validate::MAX_NARRATIVE_LEN`] bytes).
    pub narrative: String,
    /// What else the bank said about it ([`Scope::Movement`]).
    pub extras: BankExtras,
}

/// The outcome for one account of a [`FetchRequest`]: one account may
/// fail while the others succeed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountFetchResult {
    pub account: AccountRef,
    pub outcome: Result<AccountData, BankError>,
}

/// New electronic statements of some accounts of one login, in one bank
/// dialog where the backend can.
///
/// The backend hands each account's documents to the app with a
/// checkpoint ([`crate::Operation::store_statements`]) and acknowledges
/// them to a bank that wants that only once the app has stored them: a
/// document the app couldn't keep stays new at the bank and comes again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementsRequest {
    pub accounts: Vec<AccountRef>,
}

/// An electronic statement document. The bank may not say which
/// statement it is (number, period); the app then recognises it by its
/// content.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    pub backend_ref: Option<String>,
    /// Media type the backend recognised from the content, e.g.
    /// `application/pdf`.
    pub media_type: String,
    pub data: Vec<u8>,
    pub year: Option<i32>,
    pub number: Option<u32>,
    pub period_start: Option<Date>,
    pub period_end: Option<Date>,
    /// What else the bank said about the document ([`Scope::Document`]).
    pub extras: BankExtras,
}

impl Statement {
    /// How much of what the app stores at a checkpoint it is: the document
    /// and what the bank says about it, which is stored in the database.
    pub fn stored_len(&self) -> usize {
        self.data.len().saturating_add(self.extras.size())
    }
}

impl fmt::Debug for Statement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Statement")
            .field("media_type", &self.media_type)
            .field("len", &self.data.len())
            .field("year", &self.year)
            .field("number", &self.number)
            .finish_non_exhaustive()
    }
}

/// What became of one account's new statements. The documents went to
/// the app with checkpoints; this only says what didn't.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatements {
    /// Documents the bank sent that the backend couldn't hand over (not a
    /// PDF, too large). They were not acknowledged: the bank offers them
    /// again, and the user can download them in online banking.
    pub left_at_bank: u32,
}

/// The outcome for one account of a [`StatementsRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatementsResult {
    pub account: AccountRef,
    pub outcome: Result<AccountStatements, BankError>,
}

/// Statement file formats the backend reads ([`crate::Request::ImportFile`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileFormat {
    /// ISO 20022 camt.052 account report, camt.053 statement or camt.054
    /// debit/credit notification (XML).
    Camt,
    /// SWIFT MT940 account statement: booked entries, closing balance.
    Mt940,
    /// SWIFT MT942 interim report: pending entries.
    Mt942,
    /// Open Financial Exchange 1.x (SGML) or 2.x (XML), also QFX: bank and
    /// credit card statements.
    Ofx,
    /// Quicken Interchange Format: bank, cash and credit card lists.
    Qif,
}

/// A file for the backend to read. The content is untrusted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFileRequest {
    /// The file's format, if the user said; `None`: the backend recognises
    /// it from the content (a table file if it is text of no other
    /// format), or fails with [`crate::RequestProblem::UnknownFormat`].
    /// Always `None` for a profile file.
    pub format: Option<FileFormat>,
    pub kind: ImportFileKind,
    /// How to read what the content leaves open.
    pub hints: ReadHints,
    pub data: Vec<u8>,
}

impl ImportFileRequest {
    /// A file of bookings, as `format` or as recognised, read with no hints.
    pub fn statement(format: Option<FileFormat>, data: Vec<u8>) -> Self {
        Self { format, kind: ImportFileKind::Statement, hints: ReadHints::default(), data }
    }

    /// A profile file.
    pub fn profile(data: Vec<u8>) -> Self {
        Self { format: None, kind: ImportFileKind::Profile, hints: ReadHints::default(), data }
    }
}

impl fmt::Debug for ImportFileRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportFileRequest")
            .field("format", &self.format)
            .field("kind", &self.kind)
            .field("hints", &self.hints)
            .field("len", &self.data.len())
            .finish()
    }
}

/// What the backend read from a statement file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedFile {
    /// The format it read the file as.
    pub format: FileFormat,
    /// One entry per account statement or report in the file, in its
    /// order.
    pub accounts: Vec<ImportedAccount>,
}

/// One account's data read from a statement file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedAccount {
    /// The account as the file names it (no `backend_ref`).
    pub account: AccountRef,
    pub bic: Option<String>,
    pub currency: Option<Currency>,
    pub owner: Option<String>,
    /// The closing balance as `booked_balance`; the entries.
    pub data: AccountData,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

impl Validate for ConnectionKind {
    fn validate(&self) -> validate::Result {
        match self {
            ConnectionKind::FinTsPinTan(settings) => validate_fints(settings),
            // Its id and settings are checked when decoded (`PluginId`,
            // `PluginSettings`); the signer is any hash.
            ConnectionKind::Plugin(_) => Ok(()),
        }
    }
}

fn validate_fints(settings: &FinTsPinTan) -> validate::Result {
    validate::short("fints.bank_code", &settings.bank_code)?;
    validate::opt_short("fints.bic", &settings.bic)?;
    validate::short("fints.server_url", &settings.server_url)?;
    validate::short("fints.user_id", &settings.user_id)?;
    validate::opt_short("fints.customer_id", &settings.customer_id)?;
    if let Some(method) = &settings.tan_method {
        validate::opt_short("fints.tan_method.name", &method.name)?;
    }
    validate::opt_short("fints.tan_medium", &settings.tan_medium)
}

/// The settings of a new FinTS login must be exactly what the FinTS input
/// rules produce (see [`kontofux_model::fints`]), so no backend ever gets an
/// unchecked bank code or a non-https server.
pub(crate) fn validate_new_fints_login(settings: &FinTsPinTan) -> validate::Result {
    validate_fints(settings)?;
    let field = "fints";
    ensure(
        fints::normalize_bank_code(&settings.bank_code).as_ref() == Ok(&settings.bank_code),
        field,
        "invalid bank code",
    )?;
    ensure(
        fints::normalize_server_url(&settings.server_url).as_ref() == Ok(&settings.server_url),
        field,
        "server must be an https:// URL",
    )?;
    ensure(fints::normalize_login_id(&settings.user_id).as_ref() == Ok(&settings.user_id), field, "invalid user id")?;
    ensure(
        fints::normalize_optional_login_id(settings.customer_id.as_deref().unwrap_or_default())
            == Ok(settings.customer_id.clone()),
        field,
        "invalid customer id",
    )?;
    validate_tan_medium(&settings.tan_medium)
}

pub(crate) fn validate_tan_medium(medium: &Option<String>) -> validate::Result {
    ensure(
        fints::normalize_tan_medium(medium.as_deref().unwrap_or_default()) == Ok(medium.clone()),
        "fints.tan_medium",
        "invalid TAN medium",
    )
}

impl Validate for ClientInfo {
    fn validate(&self) -> validate::Result {
        if let Some(version) = &self.product_version {
            ensure(fints::product_version(version).as_ref() == Some(version), "client.product_version", "invalid")?;
        }
        Ok(())
    }
}

impl Validate for ComponentVersion {
    fn validate(&self) -> validate::Result {
        validate::short("component.name", &self.name)?;
        validate::short("component.version", &self.version)
    }
}

impl Validate for Capabilities {
    fn validate(&self) -> validate::Result {
        validate::short("capabilities.backend_name", &self.backend_name)?;
        validate::items("capabilities.components", &self.components, 64)?;
        ensure(self.protocols.len() <= 64, "capabilities.protocols", "too many entries")?;
        ensure(
            !self.operations.sends_payments() || self.verification_of_payee,
            "capabilities.transfers",
            "payments require Verification of Payee",
        )
    }
}

impl Validate for ConnectionRef {
    fn validate(&self) -> validate::Result {
        self.kind.validate()?;
        validate::opt_short("connection.backend_ref", &self.backend_ref)
    }
}

impl Validate for AccountRef {
    fn validate(&self) -> validate::Result {
        validate::opt_short("account.backend_ref", &self.backend_ref)?;
        validate::opt_short("account.iban", &self.iban)?;
        validate::opt_short("account.account_number", &self.account_number)?;
        validate::opt_short("account.sub_account_id", &self.sub_account_id)?;
        validate::opt_short("account.bank_code", &self.bank_code)
    }
}

impl Validate for DateRange {
    fn validate(&self) -> validate::Result {
        // Dates are valid by construction (checked when decoded).
        ensure(self.to.is_none_or(|to| to >= self.from), "range", "ends before it starts")
    }
}

impl DateRange {
    /// Whether this range is `outer` or a part of it. An open end lies
    /// within any end: it is the day the bank answered, at most the day
    /// asked for.
    pub fn lies_within(&self, outer: &DateRange) -> bool {
        self.from >= outer.from && outer.to.is_none_or(|end| self.to.is_none_or(|to| to <= end))
    }
}

impl Validate for BankDirectoryEntry {
    fn validate(&self) -> validate::Result {
        validate::opt_short("bank.name", &self.name)?;
        validate::opt_short("bank.bic", &self.bic)?;
        validate::opt_short("bank.location", &self.location)?;
        validate::opt_short("bank.server_url", &self.server_url)
    }
}

impl Validate for TanMethodInfo {
    fn validate(&self) -> validate::Result {
        validate::opt_short("tan_method.name", &self.name)
    }
}

impl Validate for LoginInfo {
    fn validate(&self) -> validate::Result {
        validate::short("login.backend_ref", &self.backend_ref)?;
        self.kind.validate()?;
        validate::items("login.tan_methods", &self.tan_methods, validate::MAX_CHOICES)
    }
}

impl Validate for TanMediumInfo {
    fn validate(&self) -> validate::Result {
        ensure(!self.name.is_empty(), "tan_medium.name", "empty")?;
        validate_tan_medium(&Some(self.name.clone()))
    }
}

/// What the backend reports about a login with the response of every
/// request that carries the login's state
/// ([`crate::protocol::ServiceMessage::LoginReport`]): what the bank offers
/// each of the login's accounts, and the orders the backend keeps track of
/// for the login (docs/architecture.md, "Tracked orders"), after it settled those the
/// request named ([`crate::Operation::settled_orders`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginReport {
    pub accounts: Vec<AccountServicesReport>,
    /// What the bank offers for the login itself
    /// ([`kontofux_model::BankService`] from 16 on).
    pub services: MoreServices,
    pub tracked_orders: Vec<TrackedOrder>,
}

/// The services of one account of a [`LoginReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountServicesReport {
    pub account: AccountRef,
    pub services: AccountServices,
}

impl Validate for LoginReport {
    fn validate(&self) -> validate::Result {
        validate::items("login_report.accounts", &self.accounts, validate::MAX_CHOICES)?;
        ensure(
            self.tracked_orders.len() <= crate::orders::MAX_TRACKED_ORDERS,
            "login_report.tracked_orders",
            "too many entries",
        )?;
        for order in &self.tracked_orders {
            validate::reference("login_report.tracked_orders.entry", &order.entry)?;
        }
        let mut entries: Vec<&str> = self.tracked_orders.iter().map(|order| order.entry.as_str()).collect();
        entries.sort_unstable();
        ensure(
            entries.windows(2).all(|pair| pair[0] != pair[1]),
            "login_report.tracked_orders",
            "an entry is listed twice",
        )
    }
}

impl Validate for AccountServicesReport {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        let leads = [self.services.scheduled_transfer_lead_days, self.services.standing_order_lead_days];
        ensure(
            leads.iter().flatten().all(|lead| lead.min <= lead.max),
            "login_report.lead_days",
            "the earliest day lies after the latest",
        )
    }
}

impl Validate for RemoteAccount {
    fn validate(&self) -> validate::Result {
        self.reference.validate()?;
        validate::opt_short("remote_account.name", &self.name)?;
        validate::opt_short("remote_account.owner", &self.owner)?;
        validate::opt_short("remote_account.bic", &self.bic)?;
        self.currency.as_ref().map_or(Ok(()), |c| validate::currency("remote_account.currency", c))
    }
}

impl Validate for Balance {
    fn validate(&self) -> validate::Result {
        validate::money("balance.amount", &self.amount)
    }
}

impl Validate for RemoteTransaction {
    fn validate(&self) -> validate::Result {
        validate::money("transaction.amount", &self.amount)?;
        validate::long("transaction.purpose", &self.purpose)?;
        for (field, value) in [
            ("transaction.counterparty_name", &self.counterparty_name),
            ("transaction.counterparty_iban", &self.counterparty_iban),
            ("transaction.counterparty_bic", &self.counterparty_bic),
            ("transaction.end_to_end_reference", &self.end_to_end_reference),
            ("transaction.customer_reference", &self.customer_reference),
            ("transaction.mandate_reference", &self.mandate_reference),
            ("transaction.creditor_id", &self.creditor_id),
            ("transaction.purpose_code", &self.purpose_code),
            ("transaction.transaction_code", &self.transaction_code),
            ("transaction.booking_key", &self.booking_key),
            ("transaction.booking_text", &self.booking_text),
            ("transaction.text_key_extension", &self.text_key_extension),
            ("transaction.primanota_number", &self.primanota_number),
            ("transaction.batch_reference", &self.batch_reference),
            ("transaction.return_reason", &self.return_reason),
            ("transaction.bank_ref", &self.bank_ref),
            ("transaction.external_id", &self.external_id),
        ] {
            validate::opt_short(field, value)?;
        }
        validate::extras("transaction.extras", &self.extras, Scope::Transaction)
    }
}

impl Validate for RemoteStatement {
    fn validate(&self) -> validate::Result {
        ensure(!self.extras.is_empty(), "statement_record", "says nothing")?;
        validate::extras("statement_record.extras", &self.extras, Scope::Statement)
    }
}

impl Validate for AccountFetch {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        ensure(
            self.balances || self.transactions.is_some() || self.holdings || self.depot_movements.is_some(),
            "fetch.account",
            "nothing to fetch",
        )?;
        self.transactions.as_ref().map_or(Ok(()), Validate::validate)?;
        self.depot_movements.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl Validate for FetchRequest {
    fn validate(&self) -> validate::Result {
        ensure(!self.accounts.is_empty() || !self.statements.is_empty(), "fetch.accounts", "empty")?;
        validate::items("fetch.accounts", &self.accounts, validate::MAX_CHOICES)?;
        let alone = self.accounts.is_empty();
        ensure(!alone || self.held_orders.is_empty(), "fetch.held_orders", "only along with account data")?;
        validate::items("fetch.held_orders", &self.held_orders, validate::MAX_CHOICES)?;
        ensure(!alone || self.instant_orders.is_empty(), "fetch.instant_orders", "only along with account data")?;
        validate::items("fetch.instant_orders", &self.instant_orders, validate::MAX_INSTANT_ORDERS)?;
        validate::items("fetch.statements", &self.statements, validate::MAX_CHOICES)
    }
}

impl Validate for FetchedData {
    fn validate(&self) -> validate::Result {
        validate::items("account_data", &self.accounts, validate::MAX_CHOICES)?;
        validate_account_data_totals(&self.accounts)?;
        validate::items("account_data.held_orders", &self.held_orders, validate::MAX_CHOICES)?;
        let held: usize = self.held_orders.iter().map(AccountHeldOrders::len).sum();
        ensure(held <= validate::MAX_HELD_ORDERS_TOTAL, "account_data.held_orders", "too many orders")?;
        let answers = self.instant_orders.len();
        ensure(answers <= validate::MAX_INSTANT_ORDERS, "account_data.instant_orders", "too many")?;
        validate::items("account_data.documents", &self.statements, validate::MAX_CHOICES)
    }
}

impl Validate for SyncStatementsResult {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        match &self.outcome {
            SyncStatements::Failed(error) => error.validate(),
            SyncStatements::Fetched(_) | SyncStatements::Skipped | SyncStatements::NotTried => Ok(()),
        }
    }
}

impl Validate for AccountData {
    fn validate(&self) -> validate::Result {
        self.booked_balance.as_ref().map_or(Ok(()), Validate::validate)?;
        self.available_balance.as_ref().map_or(Ok(()), Validate::validate)?;
        self.read_range.as_ref().map_or(Ok(()), Validate::validate)?;
        validate::extras("account_data.balance_details", &self.balance_details, Scope::Account)?;
        validate::items("account_data.statements", &self.statements, validate::MAX_STATEMENT_RECORDS)?;
        self.transactions
            .as_ref()
            .map_or(Ok(()), |t| validate::items("account_data.transactions", t, validate::MAX_ITEMS))?;
        self.holdings.as_ref().map_or(Ok(()), Validate::validate)?;
        self.depot_movements.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl Validate for RemoteSecurity {
    fn validate(&self) -> validate::Result {
        // ISIN and WKN are checked when decoded.
        validate::text("security.name", &self.name, validate::MAX_SECURITY_NAME_LEN)?;
        if let Some(code) = &self.type_code {
            validate::text("security.type_code", code, validate::MAX_SECURITY_TYPE_CODE_LEN)?;
        }
        ensure(
            self.isin.is_some() || self.wkn.is_some() || !self.name.trim().is_empty(),
            "security",
            "neither identified nor named",
        )?;
        validate::extras("security.extras", &self.extras, Scope::Security)
    }
}

impl Validate for RemotePosition {
    fn validate(&self) -> validate::Result {
        self.security.validate()?;
        validate::quantity("position.quantity", &self.quantity)?;
        validate::opt_price("position.price", &self.price)?;
        validate::opt_price("position.cost_price", &self.cost_price)?;
        ensure(self.market_values.len() <= validate::MAX_MARKET_VALUES, "position.market_values", "too many entries")?;
        self.market_values.iter().try_for_each(|value| validate::money("position.market_values", value))?;
        validate::extras("position.extras", &self.extras, Scope::Position)
    }
}

impl Validate for RemoteHoldings {
    fn validate(&self) -> validate::Result {
        ensure(self.as_of_minutes.is_none_or(|minutes| minutes < 24 * 60), "holdings.as_of_minutes", "not a time")?;
        self.total_value.as_ref().map_or(Ok(()), |total| validate::money("holdings.total_value", total))?;
        validate::extras("holdings.extras", &self.extras, Scope::Holdings)?;
        validate::items("holdings.positions", &self.positions, validate::MAX_DEPOT_POSITIONS)
    }
}

impl Validate for RemoteSecurityMovement {
    fn validate(&self) -> validate::Result {
        self.security.validate()?;
        validate::quantity("movement.quantity", &self.quantity)?;
        self.settlement.as_ref().map_or(Ok(()), |amount| validate::money("movement.settlement", amount))?;
        validate::opt_price("movement.price", &self.price)?;
        ensure(self.trade_date.is_some() || self.settlement_date.is_some(), "movement", "no date")?;
        validate::text("movement.narrative", &self.narrative, validate::MAX_NARRATIVE_LEN)?;
        validate::extras("movement.extras", &self.extras, Scope::Movement)
    }
}

impl Validate for RemoteDepotMovements {
    fn validate(&self) -> validate::Result {
        self.read_range.validate()?;
        validate::items("depot_movements.statements", &self.statements, validate::MAX_STATEMENT_RECORDS)?;
        validate::items("depot_movements.entries", &self.entries, validate::MAX_DEPOT_MOVEMENTS)
    }
}

/// The limits over all accounts of an account data response: positions
/// and depot movements (each account's are checked with it).
fn validate_account_data_totals(results: &[AccountFetchResult]) -> validate::Result {
    let data = || results.iter().filter_map(|result| result.outcome.as_ref().ok());
    let positions: usize = data().filter_map(|data| data.holdings.as_ref()).map(|h| h.positions.len()).sum();
    ensure(positions <= validate::MAX_POSITIONS_TOTAL, "account_data.holdings", "too many positions")?;
    let movements: usize = data().filter_map(|data| data.depot_movements.as_ref()).map(|m| m.entries.len()).sum();
    ensure(movements <= validate::MAX_DEPOT_MOVEMENTS, "account_data.depot_movements", "too many movements")?;
    validate_extras_totals(data())
}

/// The limits over the extras of a whole response with the accounts of
/// `data`.
fn validate_extras_totals<'a>(data: impl Iterator<Item = &'a AccountData> + Clone) -> validate::Result {
    let statements: usize = data.clone().flat_map(AccountData::all_statements).count();
    ensure(statements <= validate::MAX_STATEMENT_RECORDS_TOTAL, "account_data.statements", "too many entries")?;
    let in_response: usize = data.clone().map(AccountData::extras_in_response).sum();
    ensure(in_response <= validate::MAX_EXTRAS_IN_RESPONSE, "account_data", "extras too large for the response")?;
    let ahead: usize = data.map(AccountData::extras_ahead).sum();
    ensure(ahead <= validate::MAX_EXTRAS_TOTAL, "account_data", "extras too large")
}

impl AccountData {
    fn all_statements(&self) -> impl Iterator<Item = &RemoteStatement> {
        self.statements.iter().chain(self.depot_movements.iter().flat_map(|movements| &movements.statements))
    }

    /// The size of the extras that travel in the response itself.
    fn extras_in_response(&self) -> usize {
        let statements: usize = self.all_statements().map(|statement| statement.extras.size()).sum();
        let holdings = self.holdings.as_ref().map_or(0, |holdings| {
            let positions = holdings.positions.iter();
            let positions: usize = positions.map(|p| p.extras.size() + p.security.extras.size()).sum();
            holdings.extras.size() + positions
        });
        self.balance_details.size() + statements + holdings
    }

    /// The size of the extras that travel ahead of the response, with the
    /// transactions and movements.
    fn extras_ahead(&self) -> usize {
        let transactions = self.transactions.iter().flatten().map(RemoteTransaction::extras_size);
        let movements = self.depot_movements.iter().flat_map(|movements| &movements.entries);
        transactions.chain(movements.map(RemoteSecurityMovement::extras_size)).sum()
    }
}

impl RemoteTransaction {
    pub(crate) fn extras_size(&self) -> usize {
        self.extras.size()
    }
}

impl RemoteSecurityMovement {
    pub(crate) fn extras_size(&self) -> usize {
        self.extras.size() + self.security.extras.size()
    }
}

impl Validate for AccountFetchResult {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        match &self.outcome {
            Ok(data) => data.validate(),
            Err(error) => error.validate(),
        }
    }
}

impl AccountFetchResult {
    /// Whether this is a plausible result for `fetch`: the same account,
    /// only what was asked for, and transactions (depot movements) of the
    /// requested range (or a part of it) together with that range; what is
    /// known of pending entries only with transactions, and of the bank's list
    /// of them only if it was wanted.
    pub fn answers(&self, fetch: &AccountFetch) -> bool {
        self.account == fetch.account
            && self.outcome.as_ref().map_or(true, |data| {
                (fetch.balances
                    || (data.booked_balance.is_none()
                        && data.available_balance.is_none()
                        && data.balance_details.is_empty()))
                    && (fetch.transactions.is_some() || data.statements.is_empty())
                    && match (&fetch.transactions, &data.transactions, &data.read_range) {
                        (Some(asked), Some(_), Some(read)) => read.lies_within(asked),
                        (_, None, None) => {
                            !data.incomplete
                                && data.pending == PendingReport::WithBooked
                                && data.pending_list_failure.is_none()
                        }
                        _ => false,
                    }
                    && (fetch.pending_list
                        || (matches!(data.pending, PendingReport::WithBooked | PendingReport::Unknown)
                            && data.pending_list_failure.is_none()))
                    && !(data.pending == PendingReport::Listed && data.pending_list_failure.is_some())
                    && (fetch.holdings || data.holdings.is_none())
                    && match (&fetch.depot_movements, &data.depot_movements) {
                        (Some(asked), Some(movements)) => movements.read_range.lies_within(asked),
                        (_, None) => true,
                        (None, Some(_)) => false,
                    }
                    && (fetch.depot_movements.is_some() || !data.movements_need_tan)
            })
    }
}

impl Validate for Statement {
    fn validate(&self) -> validate::Result {
        validate::opt_short("statement.backend_ref", &self.backend_ref)?;
        validate::short("statement.media_type", &self.media_type)?;
        ensure(!self.data.is_empty(), "statement.data", "empty")?;
        ensure(self.data.len() <= validate::MAX_DOCUMENT_LEN, "statement.data", "document too large")?;
        validate::extras("statement.extras", &self.extras, Scope::Document)
    }
}

impl Validate for StatementsRequest {
    fn validate(&self) -> validate::Result {
        ensure(!self.accounts.is_empty(), "statements.accounts", "empty")?;
        validate::items("statements.accounts", &self.accounts, validate::MAX_CHOICES)
    }
}

impl Validate for AccountStatementsResult {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        match &self.outcome {
            Ok(_) => Ok(()),
            Err(error) => error.validate(),
        }
    }
}

impl Validate for [AccountStatementsResult] {
    fn validate(&self) -> validate::Result {
        validate::items("statements", self, validate::MAX_CHOICES)
    }
}

impl Validate for ImportFileRequest {
    fn validate(&self) -> validate::Result {
        ensure(self.data.len() <= validate::MAX_IMPORT_FILE_LEN, "import.data", "file too large")?;
        self.hints.validate()?;
        match self.kind {
            ImportFileKind::Statement => Ok(()),
            ImportFileKind::Profile => {
                ensure(self.data.len() <= validate::MAX_PROFILE_FILE_LEN, "import.data", "profile file too large")?;
                ensure(self.format.is_none(), "import.format", "a profile file has no statement format")?;
                ensure(self.hints == ReadHints::default(), "import.hints", "a profile file is read without hints")
            }
        }
    }
}

impl Validate for ImportedFile {
    fn validate(&self) -> validate::Result {
        validate::items("imported", &self.accounts, validate::MAX_IMPORTED_STATEMENTS)?;
        validate_extras_totals(self.accounts.iter().map(|account| &account.data))
    }
}

impl Validate for ImportedAccount {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        validate::opt_short("imported.bic", &self.bic)?;
        validate::opt_short("imported.owner", &self.owner)?;
        self.currency.as_ref().map_or(Ok(()), |c| validate::currency("imported.currency", c))?;
        ensure(
            self.data.holdings.is_none() && self.data.depot_movements.is_none(),
            "imported.data",
            "statement files hold no depot data",
        )?;
        ensure(self.data.balance_details.is_empty(), "imported.data", "statement files hold no balance details")?;
        self.data.validate()
    }
}

pub(crate) fn positive(field: &'static str, amount: &Money) -> validate::Result {
    validate::money(field, amount)?;
    ensure(amount.minor() > 0, field, "must be positive")
}

/// The SEPA rules for what Kontofux sends: refused here as well as in the
/// app, so a payment that breaks them never reaches a bank.
pub(crate) fn sepa_payee(field: &'static str, name: &str, iban: &str, bic: &Option<String>) -> validate::Result {
    ensure(sepa::validate_name(name).as_deref() == Ok(name), field, "invalid payee name")?;
    ensure(sepa::validate_iban(iban).as_deref() == Ok(iban), field, "invalid or unnormalized IBAN")?;
    ensure(bic.as_deref().is_none_or(|bic| sepa::validate_bic(bic).as_deref() == Ok(bic)), field, "invalid BIC")
}

pub(crate) fn sepa_details(field: &'static str, amount: &Money, purpose: &str) -> validate::Result {
    validate::money(field, amount)?;
    ensure(sepa::validate_amount(*amount).is_ok(), field, "invalid SEPA amount")?;
    ensure(sepa::validate_purpose(purpose).as_deref() == Ok(purpose), field, "invalid purpose")
}

pub(crate) fn payee_verification(field: &'static str, verification: &Option<PayeeVerification>) -> validate::Result {
    match verification {
        Some(PayeeVerification::CloseMatch { suggested_name }) => validate::opt_short(field, suggested_name),
        _ => Ok(()),
    }
}

impl Validate for StandingOrderSchedule {
    fn validate(&self) -> validate::Result {
        ensure((1..=99).contains(&self.cycle), "schedule.cycle", "out of range")?;
        let day_ok = match self.period {
            StandingOrderPeriod::Weekly => (1..=7).contains(&self.execution_day),
            StandingOrderPeriod::Monthly => {
                (1..=31).contains(&self.execution_day) || (97..=99).contains(&self.execution_day)
            }
        };
        ensure(day_ok, "schedule.execution_day", "out of range")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn range(from: u32, to: Option<u32>) -> DateRange {
        DateRange { from: d(2026, 5, from), to: to.map(|day| d(2026, 5, day)) }
    }

    #[test]
    fn transactions_answer_a_fetch_with_the_range_they_cover() {
        let fetch = AccountFetch {
            account: AccountRef::default(),
            balances: false,
            transactions: Some(range(1, Some(20))),
            holdings: false,
            pending_list: true,
            depot_movements: None,
        };
        let result = |transactions: Option<Vec<RemoteTransaction>>, read_range, incomplete| AccountFetchResult {
            account: AccountRef::default(),
            outcome: Ok(AccountData { transactions, read_range, incomplete, ..AccountData::default() }),
        };
        for read in [range(1, Some(20)), range(10, Some(20)), range(10, None), range(1, Some(19))] {
            assert!(result(Some(vec![]), Some(read), false).answers(&fetch), "{read:?}");
            assert!(result(Some(vec![]), Some(read), true).answers(&fetch), "incomplete {read:?}");
        }
        for beyond in [range(1, Some(21)), DateRange { from: d(2026, 4, 30), to: Some(d(2026, 5, 20)) }] {
            assert!(!result(Some(vec![]), Some(beyond), false).answers(&fetch), "{beyond:?}");
        }
        assert!(!result(Some(vec![]), None, false).answers(&fetch), "transactions name their range");
        assert!(!result(None, Some(range(1, None)), false).answers(&fetch), "a range without transactions");
        assert!(result(None, None, false).answers(&fetch), "the bank had none to give");
        assert!(!result(None, None, true).answers(&fetch), "incomplete without transactions");
        for pending in [PendingReport::Listed, PendingReport::Unknown, PendingReport::NeedsTan] {
            let with = |mut result: AccountFetchResult| {
                result.outcome.as_mut().unwrap().pending = pending;
                result
            };
            assert!(with(result(Some(vec![]), Some(range(1, None)), false)).answers(&fetch), "{pending:?}");
            assert!(!with(result(None, None, false)).answers(&fetch), "{pending:?} without transactions");
            let unasked = AccountFetch { pending_list: false, ..fetch.clone() };
            let read = with(result(Some(vec![]), Some(range(1, None)), false));
            assert_eq!(read.answers(&unasked), pending == PendingReport::Unknown, "{pending:?}: not asked for");
        }
        let failed = |mut result: AccountFetchResult, pending| {
            let data = result.outcome.as_mut().unwrap();
            (data.pending, data.pending_list_failure) = (pending, Some(PendingListFailure::Refused));
            result
        };
        let read = || result(Some(vec![]), Some(range(1, None)), false);
        assert!(failed(read(), PendingReport::Unknown).answers(&fetch));
        assert!(failed(read(), PendingReport::WithBooked).answers(&fetch), "beside a statement that says none");
        assert!(!failed(read(), PendingReport::Listed).answers(&fetch), "it came");
        assert!(!failed(read(), PendingReport::Unknown).answers(&AccountFetch { pending_list: false, ..fetch.clone() }));
        assert!(!failed(result(None, None, false), PendingReport::WithBooked).answers(&fetch));

        let balances_only = AccountFetch { transactions: None, balances: true, ..fetch };
        assert!(!result(Some(vec![]), Some(range(1, None)), false).answers(&balances_only), "not asked for");
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn decimal(mantissa: i64, scale: u8) -> kontofux_model::Decimal {
        kontofux_model::Decimal::new(mantissa, scale).unwrap()
    }

    fn units(mantissa: i64, scale: u8) -> Quantity {
        Quantity { kind: kontofux_model::QuantityKind::Units, value: decimal(mantissa, scale) }
    }

    fn security() -> RemoteSecurity {
        RemoteSecurity {
            isin: Some(Isin::new("DE0005140008").unwrap()),
            wkn: Some(Wkn::new("514000").unwrap()),
            name: "Deutsche Bank AG".into(),
            type_code: Some("STAMM".into()),
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn position() -> RemotePosition {
        RemotePosition {
            security: security(),
            quantity: units(125, 1),
            price: Some(SecurityPrice {
                value: decimal(1_250, 2),
                unit: kontofux_model::PriceUnit::PerUnit(Currency::EUR),
            }),
            price_date: Some(d(2026, 5, 4)),
            market_values: vec![eur(15_625)],
            cost_price: Some(SecurityPrice {
                value: decimal(10, 0),
                unit: kontofux_model::PriceUnit::PerUnit(Currency::EUR),
            }),
            purchase_date: Some(d(2025, 1, 2)),
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn holdings(positions: Vec<RemotePosition>) -> RemoteHoldings {
        RemoteHoldings {
            as_of: Some(d(2026, 5, 4)),
            as_of_minutes: Some(17 * 60),
            total_value: Some(eur(15_625)),
            positions,
            incomplete: false,
            skipped: 0,
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn movement() -> RemoteSecurityMovement {
        RemoteSecurityMovement {
            security: security(),
            direction: MovementDirection::Receipt,
            indicator: MovementIndicator::Settlement,
            quantity: units(10, 0),
            settlement: Some(eur(-100_000)),
            price: Some(SecurityPrice {
                value: decimal(100, 0),
                unit: kontofux_model::PriceUnit::PerUnit(Currency::EUR),
            }),
            trade_date: Some(d(2026, 5, 2)),
            settlement_date: Some(d(2026, 5, 4)),
            reversal: false,
            narrative: "Kauf\nXETRA".into(),
            extras: kontofux_model::BankExtras::default(),
        }
    }

    fn movements(entries: Vec<RemoteSecurityMovement>) -> RemoteDepotMovements {
        RemoteDepotMovements {
            read_range: range(1, Some(20)),
            entries,
            incomplete: false,
            skipped: 0,
            statements: Vec::new(),
        }
    }

    #[test]
    fn depot_data_within_the_limits_is_valid() {
        let data = AccountData {
            holdings: Some(holdings(vec![position()])),
            depot_movements: Some(movements(vec![movement()])),
            ..AccountData::default()
        };
        assert!(data.validate().is_ok());
        let percent = RemotePosition {
            quantity: Quantity {
                kind: kontofux_model::QuantityKind::FaceAmount(Currency::EUR),
                value: decimal(5_000, 0),
            },
            price: Some(SecurityPrice { value: decimal(9_875, 2), unit: kontofux_model::PriceUnit::PercentOfFace }),
            ..position()
        };
        assert!(percent.validate().is_ok());
        let named_only = RemoteSecurity { isin: None, wkn: None, ..security() };
        assert!(named_only.validate().is_ok());
    }

    #[test]
    fn depot_data_beyond_the_limits_is_refused() {
        let invalid_securities = [
            RemoteSecurity { isin: None, wkn: None, name: " ".into(), ..security() },
            RemoteSecurity { name: "N".repeat(validate::MAX_SECURITY_NAME_LEN + 1), ..security() },
            RemoteSecurity { name: "a\0b".into(), ..security() },
            RemoteSecurity { type_code: Some("1".repeat(validate::MAX_SECURITY_TYPE_CODE_LEN + 1)), ..security() },
        ];
        for security in invalid_securities {
            assert!(RemotePosition { security: security.clone(), ..position() }.validate().is_err(), "{security:?}");
            assert!(RemoteSecurityMovement { security, ..movement() }.validate().is_err());
        }

        let too_many_values =
            RemotePosition { market_values: vec![eur(1); validate::MAX_MARKET_VALUES + 1], ..position() };
        assert!(too_many_values.validate().is_err());
        assert!(holdings(vec![position(); validate::MAX_DEPOT_POSITIONS]).validate().is_ok());
        assert!(holdings(vec![position(); validate::MAX_DEPOT_POSITIONS + 1]).validate().is_err());
        assert!(RemoteHoldings { as_of_minutes: Some(24 * 60), ..holdings(vec![]) }.validate().is_err());

        let undated = RemoteSecurityMovement { trade_date: None, settlement_date: None, ..movement() };
        assert!(undated.validate().is_err());
        let settled_only = RemoteSecurityMovement { trade_date: None, ..movement() };
        assert!(settled_only.validate().is_ok());
        let long = RemoteSecurityMovement { narrative: "x".repeat(validate::MAX_NARRATIVE_LEN + 1), ..movement() };
        assert!(long.validate().is_err());
        assert!(movements(vec![movement(); validate::MAX_DEPOT_MOVEMENTS + 1]).validate().is_err());
        let backwards = RemoteDepotMovements { read_range: range(20, Some(1)), ..movements(vec![]) };
        assert!(backwards.validate().is_err());
    }

    fn text(key: kontofux_model::extras::Key<str>, text: &str) -> BankExtras {
        let mut extras = BankExtras::builder();
        extras.text(key, text);
        extras.build()
    }

    /// Every set of extras is checked for what it belongs to: a key of
    /// another place is refused wherever it is.
    #[test]
    fn extras_belong_where_they_are() {
        use kontofux_model::extras::keys;
        let of_account = text(keys::PRODUCT_NAME, "Giro");
        let of_security = text(keys::ISSUER_COUNTRY, "DE");
        let wrong = |extras: &BankExtras| extras.clone();
        let data = |data: AccountData| data.validate().is_ok();

        let balance = |extras| data(AccountData { balance_details: extras, ..AccountData::default() });
        assert!(balance(of_account.clone()) && !balance(wrong(&of_security)));
        let statement = |extras| {
            let statements = vec![RemoteStatement { day: None, extras }];
            data(AccountData { statements, ..AccountData::default() })
        };
        assert!(statement(text(keys::STATEMENT_ID, "1")) && !statement(wrong(&of_account)));
        assert!(!statement(BankExtras::default()), "a statement that says nothing");
        let security = |extras| RemoteSecurity { extras, ..security() }.validate().is_ok();
        assert!(security(of_security.clone()) && !security(wrong(&of_account)));
        let position = |extras| RemotePosition { extras, ..position() }.validate().is_ok();
        assert!(position(text(keys::PRICE_MARKET, "XETR")) && !position(wrong(&of_security)));
        let holdings = |extras| RemoteHoldings { extras, ..holdings(vec![]) }.validate().is_ok();
        assert!(holdings(text(keys::STATEMENT_NUMBER, "1")) && !holdings(wrong(&of_security)));
        let movement = |extras| RemoteSecurityMovement { extras, ..movement() }.validate().is_ok();
        assert!(movement(text(keys::PRICE_MARKET, "XETR")) && !movement(wrong(&of_security)));
        let of_movements = |extras| {
            let statements = vec![RemoteStatement { day: None, extras }];
            RemoteDepotMovements { statements, ..movements(vec![]) }.validate().is_ok()
        };
        assert!(of_movements(text(keys::STATEMENT_NUMBER, "1")) && !of_movements(wrong(&of_security)));
        let document = |extras| {
            let (media_type, data) = ("application/pdf".into(), vec![1]);
            let (year, number, period_start, period_end) = (None, None, None, None);
            let backend_ref = None;
            Statement { backend_ref, media_type, data, year, number, period_start, period_end, extras }
                .validate()
                .is_ok()
        };
        assert!(document(text(keys::DOCUMENT_ID, "1")) && !document(wrong(&of_account)));
    }

    #[test]
    fn extras_are_bounded_over_a_whole_response() {
        use kontofux_model::extras::{keys, MAX_NOTE};
        let note = RemoteStatement { day: None, extras: text(keys::NOTES, &"x".repeat(MAX_NOTE)) };
        let result = |statements: usize| AccountFetchResult {
            account: AccountRef::default(),
            outcome: Ok(AccountData { statements: vec![note.clone(); statements], ..AccountData::default() }),
        };
        let fitting = validate::MAX_EXTRAS_IN_RESPONSE / note.extras.size();
        let half = fitting / 2;
        assert!(validate_account_data_totals(&[result(half), result(half)]).is_ok());
        assert!(validate_account_data_totals(&[result(fitting), result(1)]).is_err());

        let short = RemoteStatement { day: None, extras: text(keys::STATEMENT_ID, "1") };
        let result = |statements: usize| AccountFetchResult {
            account: AccountRef::default(),
            outcome: Ok(AccountData { statements: vec![short.clone(); statements], ..AccountData::default() }),
        };
        let most = validate::MAX_STATEMENT_RECORDS;
        assert!(result(most).validate().is_ok() && result(most + 1).validate().is_err());
        assert!(validate_account_data_totals(&[result(most), result(most)]).is_ok());
        assert!(validate_account_data_totals(&[result(most), result(most), result(1)]).is_err());
    }

    #[test]
    fn what_is_said_beyond_balances_and_transactions_comes_only_if_those_were_asked_for() {
        use kontofux_model::extras::keys;
        let fetch = AccountFetch {
            account: AccountRef::default(),
            balances: false,
            transactions: None,
            holdings: true,
            pending_list: true,
            depot_movements: None,
        };
        let answers = |data| AccountFetchResult { account: AccountRef::default(), outcome: Ok(data) }.answers(&fetch);
        assert!(answers(AccountData::default()));
        let balance_details = text(keys::PRODUCT_NAME, "Giro");
        assert!(!answers(AccountData { balance_details, ..AccountData::default() }));
        let statements = vec![RemoteStatement { day: None, extras: text(keys::STATEMENT_ID, "1") }];
        assert!(!answers(AccountData { statements, ..AccountData::default() }));
    }

    #[test]
    fn depot_data_is_bounded_over_a_whole_response() {
        let depot = |positions: usize, entries: usize| AccountFetchResult {
            account: AccountRef::default(),
            outcome: Ok(AccountData {
                holdings: Some(holdings(vec![position(); positions])),
                depot_movements: Some(movements(vec![movement(); entries])),
                ..AccountData::default()
            }),
        };
        let half = validate::MAX_POSITIONS_TOTAL / 2;
        assert!(validate_account_data_totals(&[depot(half, 0), depot(half, 0)]).is_ok());
        assert!(validate_account_data_totals(&[depot(half, 0), depot(half, 0), depot(1, 0)]).is_err());
        let movements = validate::MAX_DEPOT_MOVEMENTS / 2;
        assert!(validate_account_data_totals(&[depot(0, movements), depot(0, movements)]).is_ok());
        assert!(validate_account_data_totals(&[depot(0, movements), depot(0, movements + 1)]).is_err());
    }

    #[test]
    fn a_fetch_asks_for_something() {
        let fetch = |balances, transactions, holdings, depot_movements| AccountFetch {
            account: AccountRef::default(),
            balances,
            transactions,
            holdings,
            pending_list: true,
            depot_movements,
        };
        assert!(fetch(false, None, false, None).validate().is_err());
        assert!(fetch(false, None, true, None).validate().is_ok());
        assert!(fetch(false, None, false, Some(range(1, None))).validate().is_ok());
        assert!(fetch(false, None, false, Some(range(2, Some(1)))).validate().is_err());
    }

    #[test]
    fn depot_data_answers_a_fetch_only_where_asked_for_and_within_its_range() {
        let fetch = AccountFetch {
            account: AccountRef::default(),
            balances: false,
            transactions: None,
            holdings: true,
            pending_list: true,
            depot_movements: Some(range(1, Some(20))),
        };
        let result = |holdings: Option<RemoteHoldings>, read: Option<DateRange>| AccountFetchResult {
            account: AccountRef::default(),
            outcome: Ok(AccountData {
                holdings,
                depot_movements: read.map(|read_range| RemoteDepotMovements { read_range, ..movements(vec![]) }),
                ..AccountData::default()
            }),
        };
        assert!(result(Some(holdings(vec![])), Some(range(1, Some(20)))).answers(&fetch));
        assert!(result(None, Some(range(5, None))).answers(&fetch), "a later start, no end");
        assert!(result(None, None).answers(&fetch), "the bank had none to give");
        assert!(!result(None, Some(range(1, Some(21)))).answers(&fetch), "beyond the range");

        let holdings_only = AccountFetch { depot_movements: None, ..fetch.clone() };
        assert!(!result(None, Some(range(1, Some(20)))).answers(&holdings_only), "movements not asked for");
        let mut needs_tan = result(None, None);
        needs_tan.outcome.as_mut().unwrap().movements_need_tan = true;
        assert!(needs_tan.answers(&fetch) && !needs_tan.answers(&holdings_only));
        let movements_only = AccountFetch { holdings: false, ..fetch };
        assert!(!result(Some(holdings(vec![])), None).answers(&movements_only), "holdings not asked for");
    }

    #[test]
    fn depot_data_survives_a_round_trip() {
        let data = AccountData {
            holdings: Some(holdings(vec![position()])),
            depot_movements: Some(movements(vec![movement()])),
            ..AccountData::default()
        };
        let bytes = postcard::to_stdvec(&data).unwrap();
        let decoded: AccountData = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, data);
        assert_eq!(decoded.holdings.unwrap().positions[0].quantity.value.scale(), 1, "scale kept");
    }

    #[test]
    fn an_invalid_isin_or_decimal_fails_to_decode() {
        let isin = |text: &str| postcard::from_bytes::<Isin>(&postcard::to_stdvec(text).unwrap());
        assert!(isin("DE0005140008").is_ok());
        assert!(isin("DE0005140009").is_err(), "check digit");
        assert!(postcard::from_bytes::<Wkn>(&postcard::to_stdvec("51400").unwrap()).is_err());
        #[derive(Serialize)]
        struct Parts {
            mantissa: i64,
            scale: u8,
        }
        for (mantissa, scale) in [(1, 19), (i64::MIN, 0)] {
            let bytes = postcard::to_stdvec(&Parts { mantissa, scale }).unwrap();
            assert!(postcard::from_bytes::<kontofux_model::Decimal>(&bytes).is_err(), "{mantissa} {scale}");
        }
    }

    #[test]
    fn imported_files_carry_no_depot_data() {
        let imported =
            |data| ImportedAccount { account: AccountRef::default(), bic: None, currency: None, owner: None, data };
        assert!(imported(AccountData::default()).validate().is_ok());
        let holdings = AccountData { holdings: Some(holdings(vec![])), ..AccountData::default() };
        assert!(imported(holdings).validate().is_err());
    }

    #[test]
    fn a_login_report_needs_plausible_lead_days() {
        let services = |min, max| AccountServices {
            balance: kontofux_model::Availability::Offered,
            transactions: kontofux_model::Availability::Offered,
            statements: kontofux_model::Availability::NotOffered,
            transfers: kontofux_model::Availability::BankDecides,
            instant_transfers: kontofux_model::Availability::NotOffered,
            scheduled_transfers: kontofux_model::Availability::Offered,
            standing_orders: kontofux_model::Availability::NotOffered,
            standing_order_changes: kontofux_model::Availability::NotOffered,
            standing_order_change_rules: None,
            payee_verification: kontofux_model::Availability::Offered,
            scheduled_transfer_lead_days: Some(kontofux_model::LeadDays { min, max }),
            standing_order_lead_days: None,
            standing_order_dated_changes: None,
            standing_order_dated_deletions: None,
            retention_days: Some(90),
            holdings: kontofux_model::Availability::NotOffered,
            holdings_tan_required: false,
            depot_movements: kontofux_model::Availability::NotOffered,
            statements_tan_required: false,
            more: Default::default(),
        };
        let report = |min, max| LoginReport {
            services: Default::default(),
            accounts: vec![AccountServicesReport { account: AccountRef::default(), services: services(min, max) }],
            tracked_orders: vec![],
        };
        assert!(report(1, 360).validate().is_ok());
        assert!(report(2, 2).validate().is_ok());
        assert!(report(3, 2).validate().is_err());
    }

    #[test]
    fn a_login_report_names_each_tracked_order_once_and_is_bounded() {
        let tracked = |entry: u64| TrackedOrder {
            entry: entry.to_string(),
            order_ref: Some(7),
            status: kontofux_model::TrackedStatus::Accepted,
            recorded_at: kontofux_model::Timestamp(0),
        };
        let report = |entries: Vec<u64>| LoginReport {
            services: Default::default(),
            accounts: vec![],
            tracked_orders: entries.into_iter().map(tracked).collect(),
        };
        assert!(report(vec![1, 2]).validate().is_ok());
        assert!(report(vec![2, 1, 2]).validate().is_err());
        let all = (0..=crate::orders::MAX_TRACKED_ORDERS as u64).collect();
        assert!(report(all).validate().is_err());
        let unnamed =
            LoginReport { tracked_orders: vec![TrackedOrder { entry: String::new(), ..tracked(1) }], ..report(vec![]) };
        assert!(unnamed.validate().is_err(), "an entry has a reference");
    }

    #[test]
    fn date_ranges_must_not_end_before_they_start() {
        assert!(DateRange { from: d(2026, 1, 1), to: Some(d(2026, 1, 1)) }.validate().is_ok());
        assert!(DateRange { from: d(2026, 1, 1), to: None }.validate().is_ok());
        assert!(DateRange { from: d(2026, 1, 2), to: Some(d(2026, 1, 1)) }.validate().is_err());
    }

    #[test]
    fn capabilities_never_offer_payments_without_payee_verification() {
        let caps = |vop, operations| Capabilities {
            backend: BackendId::new("example").unwrap(),
            backend_name: "Example".into(),
            components: vec![],
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            verification_of_payee: vop,
            operations,
            tan_kinds: SupportedTanKinds::default(),
        };
        let none = SupportedOperations::default();
        let reading = SupportedOperations { standing_orders: true, ..none };
        assert!(caps(false, none).validate().is_ok());
        assert!(caps(false, reading).validate().is_ok(), "listing and deleting standing orders moves no money");
        let returning = SupportedOperations { debit_returns: true, ..none };
        assert!(caps(false, returning).validate().is_ok(), "a returned debit pays nobody");
        let trusting = SupportedOperations { trusted_payees: true, ..none };
        assert!(caps(false, trusting).validate().is_ok(), "a trusted payee is paid nothing");
        let exempting = SupportedOperations { exemption_orders: true, ..none };
        assert!(caps(false, exempting).validate().is_ok(), "an exemption order pays nobody");
        for paying in [
            SupportedOperations { transfers: true, ..none },
            SupportedOperations { instant_transfers: true, ..none },
            SupportedOperations { dated_transfers: true, ..none },
            SupportedOperations { standing_order_changes: true, ..none },
        ] {
            assert!(caps(true, paying).validate().is_ok());
            assert!(caps(false, paying).validate().is_err(), "{paying:?}");
        }
    }

    #[test]
    fn standing_order_schedules_follow_fints_ranges() {
        let schedule = |period, cycle, execution_day| StandingOrderSchedule {
            period,
            cycle,
            execution_day,
            first_execution: None,
            last_execution: None,
        };
        assert!(schedule(StandingOrderPeriod::Monthly, 1, 31).validate().is_ok());
        assert!(schedule(StandingOrderPeriod::Monthly, 1, 99).validate().is_ok());
        assert!(schedule(StandingOrderPeriod::Monthly, 1, 50).validate().is_err());
        assert!(schedule(StandingOrderPeriod::Weekly, 2, 7).validate().is_ok());
        assert!(schedule(StandingOrderPeriod::Weekly, 1, 8).validate().is_err());
        assert!(schedule(StandingOrderPeriod::Monthly, 0, 1).validate().is_err());
        assert!(schedule(StandingOrderPeriod::Monthly, 1, 0).validate().is_err());
    }

    fn new_login(bank_code: &str, server_url: &str, customer_id: Option<&str>) -> FinTsPinTan {
        FinTsPinTan {
            bank_code: bank_code.into(),
            bic: None,
            server_url: server_url.into(),
            user_id: "login".into(),
            customer_id: customer_id.map(Into::into),
            tan_method: None,
            tan_medium: None,
        }
    }

    #[test]
    fn new_logins_follow_the_fints_input_rules() {
        let ok = |login: FinTsPinTan| validate_new_fints_login(&login).is_ok();
        assert!(ok(new_login("12030000", "https://fints.example.com/", None)));
        assert!(ok(new_login("12030000", "https://fints.example.com/", Some("4711"))));
        assert!(!ok(new_login("1203000", "https://fints.example.com/", None)));
        assert!(!ok(new_login("120 300 00", "https://fints.example.com/", None)), "must be normalized");
        assert!(!ok(new_login("12030000", "http://fints.example.com/", None)));
        assert!(!ok(new_login("12030000", "https://fints.example.com/", Some(""))));
        assert!(!ok(FinTsPinTan { user_id: " login".into(), ..new_login("12030000", "https://x.example/", None) }));
    }

    #[test]
    fn client_info_is_checked() {
        let info = |version: Option<&str>| ClientInfo { product_version: version.map(Into::into) };
        assert!(info(None).validate().is_ok());
        assert!(info(Some("0.0.1")).validate().is_ok());
        assert!(info(Some("0.10.10")).validate().is_err());
        assert!(info(Some("1 2")).validate().is_err());
    }

    #[test]
    fn remote_accounts_convert_for_linking() {
        let remote = RemoteAccount {
            reference: AccountRef {
                backend_ref: Some("3".into()),
                iban: Some("DE02120300000000202051".into()),
                account_number: Some("202051".into()),
                sub_account_id: Some("00".into()),
                bank_code: Some("12030000".into()),
            },
            name: Some("Girokonto".into()),
            owner: Some("Erika".into()),
            bic: Some("BYLADEM1001".into()),
            currency: Some(Currency::EUR),
            account_type: Some(AccountType::Checking),
        };
        let account = remote.to_bank_account();
        assert_eq!(account.backend_ref.as_deref(), Some("3"));
        assert_eq!(account.sub_account_id.as_deref(), Some("00"));
        assert_eq!(account.bank_code.as_deref(), Some("12030000"));
        assert_eq!(account.bic.as_deref(), Some("BYLADEM1001"));
        assert_eq!(account.currency, Some(Currency::EUR));
    }

    #[test]
    fn statement_debug_hides_the_document() {
        let statement = Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: b"%PDF secret".to_vec(),
            year: Some(2026),
            number: Some(3),
            period_start: None,
            period_end: None,
            extras: kontofux_model::BankExtras::default(),
        };
        let debug = format!("{statement:?}");
        assert!(!debug.contains("secret") && debug.contains("len: 11"), "{debug}");
    }
}
