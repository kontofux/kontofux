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

use kontofux_model::fints::{self, FinTsProductId};
use kontofux_model::sepa;
use kontofux_model::{
    AccountServices, AccountType, BackendId, BankAccount, BookingStatus, ConnectionKind, Currency, Date, FinTsPinTan,
    Money, PayeeVerification, StandingOrderPeriod, StandingOrderSchedule, TrackedOrder,
};
use serde::{Deserialize, Serialize};

use crate::error::BankError;
use crate::validate::{self, ensure, Validate};

/// A connection protocol, i.e. a [`ConnectionKind`] without its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionProtocol {
    FinTsPinTan,
}

impl ConnectionProtocol {
    pub fn of(kind: &ConnectionKind) -> Self {
        match kind {
            ConnectionKind::FinTsPinTan(_) => Self::FinTsPinTan,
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
/// it on where the bank protocol requires it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// The FinTS product registration id (see
    /// [`kontofux_model::fints::FinTsProductId`]). `None` sends none (a
    /// backend may send an unregistered placeholder), which most banks
    /// refuse ([`crate::BankErrorKind::ProductNotRegistered`]).
    pub fints_product_id: Option<String>,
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
}

/// What to fetch for one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountFetch {
    pub account: AccountRef,
    /// Fetch the booked and available balances.
    pub balances: bool,
    /// Fetch the booked and pending transactions in this range.
    pub transactions: Option<DateRange>,
}

/// What [`crate::Request::FetchAccountData`] fetches: for some accounts of
/// one login, in one bank dialog where the backend can.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRequest {
    pub accounts: Vec<AccountFetch>,
}

/// Balances and transactions of one account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountData {
    pub booked_balance: Option<Balance>,
    /// The balance including pending entries (FinTS "noted" balance), if
    /// the bank reports one.
    pub available_balance: Option<Balance>,
    /// Booked and pending entries, if transactions were requested and the
    /// bank provides them for this account; `None` otherwise.
    pub transactions: Option<Vec<RemoteTransaction>>,
    /// The range the transactions cover, with them: the requested one, or a
    /// part of it where the bank keeps transactions for a limited time only
    /// (a later start) or reports no end.
    pub read_range: Option<DateRange>,
    /// The transactions are not all the bank holds for the range: entries
    /// it sent couldn't be read, or it cut its answer short. The app then
    /// takes the booked entries only and syncs the range again next time.
    pub incomplete: bool,
    /// Entries (and balances) the backend received but couldn't represent
    /// exactly — e.g. an amount with more decimals than its currency has —
    /// and therefore left out.
    pub skipped_entries: u32,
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
}

/// A statement file for the backend to read. The content is untrusted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFileRequest {
    /// The file's format, if the user said; `None`: the backend recognises
    /// it from the content, or fails with
    /// [`crate::RequestProblem::UnknownFormat`].
    pub format: Option<FileFormat>,
    pub data: Vec<u8>,
}

impl fmt::Debug for ImportFileRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportFileRequest").field("format", &self.format).field("len", &self.data.len()).finish()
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
        if let Some(id) = &self.fints_product_id {
            ensure(
                FinTsProductId::new(id).is_ok_and(|valid| valid.as_str() == id),
                "client.fints_product_id",
                "invalid",
            )?;
        }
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
        Ok(())
    }
}

impl Validate for AccountFetch {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        ensure(self.balances || self.transactions.is_some(), "fetch.account", "nothing to fetch")?;
        self.transactions.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl Validate for FetchRequest {
    fn validate(&self) -> validate::Result {
        ensure(!self.accounts.is_empty(), "fetch.accounts", "empty")?;
        validate::items("fetch.accounts", &self.accounts, validate::MAX_CHOICES)
    }
}

impl Validate for AccountData {
    fn validate(&self) -> validate::Result {
        self.booked_balance.as_ref().map_or(Ok(()), Validate::validate)?;
        self.available_balance.as_ref().map_or(Ok(()), Validate::validate)?;
        self.read_range.as_ref().map_or(Ok(()), Validate::validate)?;
        self.transactions
            .as_ref()
            .map_or(Ok(()), |t| validate::items("account_data.transactions", t, validate::MAX_ITEMS))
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
    /// only what was asked for, and transactions of the requested range
    /// (or a part of it) together with that range.
    pub fn answers(&self, fetch: &AccountFetch) -> bool {
        self.account == fetch.account
            && self.outcome.as_ref().map_or(true, |data| {
                (fetch.balances || (data.booked_balance.is_none() && data.available_balance.is_none()))
                    && match (&fetch.transactions, &data.transactions, &data.read_range) {
                        (Some(asked), Some(_), Some(read)) => read.lies_within(asked),
                        (_, None, None) => !data.incomplete,
                        _ => false,
                    }
            })
    }
}

impl Validate for Statement {
    fn validate(&self) -> validate::Result {
        validate::opt_short("statement.backend_ref", &self.backend_ref)?;
        validate::short("statement.media_type", &self.media_type)?;
        ensure(!self.data.is_empty(), "statement.data", "empty")?;
        ensure(self.data.len() <= validate::MAX_DOCUMENT_LEN, "statement.data", "document too large")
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
        ensure(self.data.len() <= validate::MAX_IMPORT_FILE_LEN, "import.data", "file too large")
    }
}

impl Validate for ImportedFile {
    fn validate(&self) -> validate::Result {
        validate::items("imported", &self.accounts, validate::MAX_CHOICES)
    }
}

impl Validate for ImportedAccount {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        validate::opt_short("imported.bic", &self.bic)?;
        validate::opt_short("imported.owner", &self.owner)?;
        self.currency.as_ref().map_or(Ok(()), |c| validate::currency("imported.currency", c))?;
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
        let fetch =
            AccountFetch { account: AccountRef::default(), balances: false, transactions: Some(range(1, Some(20))) };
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

        let balances_only = AccountFetch { transactions: None, balances: true, ..fetch };
        assert!(!result(Some(vec![]), Some(range(1, None)), false).answers(&balances_only), "not asked for");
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
        };
        let report = |min, max| LoginReport {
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
        let info = |id: Option<&str>, version: Option<&str>| ClientInfo {
            fints_product_id: id.map(Into::into),
            product_version: version.map(Into::into),
        };
        assert!(info(None, None).validate().is_ok());
        assert!(info(Some("ABC123"), Some("0.1.0")).validate().is_ok());
        assert!(info(Some("ABC-123"), None).validate().is_err());
        assert!(info(Some(" ABC"), None).validate().is_err());
        assert!(info(None, Some("0.10.10")).validate().is_err());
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
        };
        let debug = format!("{statement:?}");
        assert!(!debug.contains("secret") && debug.contains("len: 11"), "{debug}");
    }
}
