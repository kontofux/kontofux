/* model.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The persisted domain model — the types that make up the current database
// schema (see `schema` for the version number).
//
// **Every type in this file is part of the on-disk format.** The database is
// encoded with postcard, which is positional: adding, removing, reordering or
// retyping a field, or reordering enum variants, makes existing files
// undecodable. The format guard test in `storage` fails on any such change;
// what to do then (before and after the first release) is described in
// `docs/architecture.md`, "Schema versioning and migration policy".
// Categories, rules and report settings are persisted types too; they live
// in `crate::reports::model` under the same rule, as do the types of
// `crate::statement_schedule` and `crate::held_orders`.
//
// The model is independent of the banking backend that talks to banks:
// backend-specific identifiers and data are opaque strings/bytes tagged with
// a [`BackendId`], never backend types.

use std::fmt;

use serde::{Deserialize, Serialize};

// Value types the bank helper shares (kontofux-model); persisted here like
// the rest, so the rule above applies to them as well.
pub use kontofux_model::{
    AccountServices, AccountType, Availability, BackendId, BackendIdError, BackendState, ConnectionKind, Date,
    DoubtReason, FinTsPinTan, FinTsTanMethod, HeldPayment, HeldStandingOrder, HeldTransfer, InstantStatus, LeadDays,
    ListedStandingOrder, ListedSuspension, ListedTransfer, MoreServices, PayeeVerification, StandingOrderChangeRules,
    StandingOrderPart, StandingOrderPeriod, StandingOrderSchedule, StandingOrderSuspension, Timestamp, TrackedOrder,
    TrackedStatus,
};

use crate::crypto::BlobKey;
use crate::extras::{keys, Moment, TimeOfDay};
use crate::fingerprint::{FingerprintKey, TransactionFingerprint};
use crate::login_pin::PinStorage;
use crate::{BankExtras, BookingStatus, Currency, Money, StatementFetch};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: u64,
    pub name: String,
    pub account_type: AccountType,
    /// Booked balance — the settled total after all finally-booked
    /// transactions, same as a bank statement's closing booked balance.
    /// Its currency is the account's currency (see [`Self::currency`]).
    pub balance: Money,
    /// Balance including not-yet-booked holds (e.g. a pending card
    /// authorization), where the bank reports one distinctly from `balance`.
    /// `None` when no such distinction is known (manually entered accounts,
    /// or accounts/account types where banks don't normally report it).
    /// Always in the same currency as `balance`.
    pub available_balance: Option<Money>,

    /// Account holder name, where known (e.g. from a bank sync or import);
    /// `None` for accounts the user just typed a name and balance for.
    pub owner: Option<String>,
    pub iban: Option<String>,
    /// BIC/SWIFT code of the account-holding bank.
    pub bic: Option<String>,
    /// Legacy local account number ("Kontonummer"), distinct from the IBAN.
    /// Pre-SEPA German accounts and card numbers are the main source of
    /// this; anything opened after IBANs became mandatory has `iban`
    /// instead and leaves this `None`.
    pub account_number: Option<String>,
    /// Legacy bank sort code ("Bankleitzahl"/BLZ), distinct from the BIC.
    pub bank_code: Option<String>,
    /// Freeform user note about the account.
    pub comment: Option<String>,
    /// Date `balance` is known to be accurate as of. `None` until an
    /// import or bank sync establishes one.
    pub balance_date: Option<Date>,
    /// The account money moves to and from by default: a depot's clearing
    /// account ("Verrechnungskonto"), a savings account's reference
    /// account. Changed only through [`crate::Database::set_reference_account`];
    /// read through [`crate::Database::reference_account`], which ignores
    /// one a file may hold that is no longer valid.
    pub(crate) reference: ReferenceChoice,
    /// What else the bank said with the latest balance (credit line,
    /// pending balance, …), and what the app notes on the account
    /// (`keys::READ_EARLIER_THROUGH`): a later balance replaces only what the
    /// bank said.
    pub extras: BankExtras,
    /// The account this one is a separate copy of: the same account at the
    /// bank, kept twice because the user chose so when a second source found
    /// it. Changed only through [`crate::Database::set_same_as`]; read
    /// through [`crate::Database::original_of`], which ignores one that is no
    /// longer valid (a copy of a copy is none). Cleared when either account
    /// is deleted.
    pub(crate) same_as: Option<u64>,
    /// How a credit card's bill is paid, if the user said. Changed only
    /// through [`crate::Database::set_card_payment`]; read through
    /// [`Self::card_payment`]. Cleared when the account is no longer a
    /// credit card.
    pub(crate) card_payment: Option<CardPayment>,
}

/// How a credit card's bill is paid from its reference account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardPayment {
    /// The day of the month the bill is made up on, 1 to 31; a shorter
    /// month's last day where it has no such day.
    pub statement_day: u8,
    /// The day of the month the bill is debited on, likewise; `None`: the
    /// user didn't say.
    pub debit_day: Option<u8>,
    pub repayment: Repayment,
}

/// How much of a credit card's bill is debited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repayment {
    InFull,
    /// This amount.
    Fixed(Money),
    /// This share of what is owed, in thousandths, but at least this
    /// amount.
    Share {
        permille: u16,
        at_least: Option<Money>,
    },
}

impl CardPayment {
    /// The days the bill is made up and debited on, where both are known
    /// and days of a month: only then can a bill be foreseen.
    pub fn days(&self) -> Option<(u8, u8)> {
        let debit_day = self.debit_day?;
        (is_day_of_month(self.statement_day) && is_day_of_month(debit_day)).then_some((self.statement_day, debit_day))
    }

    /// Whether it holds a day no month has.
    pub(crate) fn has_invalid_day(&self) -> bool {
        !is_day_of_month(self.statement_day) || self.debit_day.is_some_and(|day| !is_day_of_month(day))
    }
}

fn is_day_of_month(day: u8) -> bool {
    (1..=31).contains(&day)
}

/// An account's reference account as stored (see
/// [`Account::reference_account_id`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ReferenceChoice {
    /// None chosen: setting up or syncing a bank connection may preset
    /// one.
    #[default]
    Unset,
    /// The user removed the one it had: nothing presets one again.
    Cleared,
    /// The account with this id.
    Account(u64),
}

impl Account {
    /// The account's currency, i.e. that of its balance.
    pub fn currency(&self) -> Currency {
        self.balance.currency()
    }

    /// Replaces the balance and its day by ones that don't come from its bank
    /// connection (a file's, or what the user typed). The day on which the
    /// bank dated its own balance ([`keys::BALANCE_AT`]) goes if it is later:
    /// it would say that the new balance has bookings up to that day.
    pub fn replace_balance(&mut self, balance: Money, day: Option<Date>) {
        let replaced = (self.balance, self.balance_date) != (balance, day);
        (self.balance, self.balance_date) = (balance, day);
        let later = |at: Moment| day.is_none_or(|day| at.date > day);
        if replaced && self.extras.get(keys::BALANCE_AT).is_some_and(later) {
            let mut extras = self.extras.edit();
            extras.remove(keys::BALANCE_AT.number());
            self.extras = extras.build();
        }
    }

    /// The id of its reference account as stored (see
    /// [`crate::Database::reference_account`] for the validated one).
    pub fn reference_account_id(&self) -> Option<u64> {
        match self.reference {
            ReferenceChoice::Account(id) => Some(id),
            ReferenceChoice::Unset | ReferenceChoice::Cleared => None,
        }
    }

    /// Whether no reference account was ever chosen for it, nor one the
    /// user removed: only then may one be preset.
    pub fn reference_unset(&self) -> bool {
        self.reference == ReferenceChoice::Unset
    }

    /// The id of the account it is a copy of, as stored (see
    /// [`crate::Database::original_of`] for the validated one).
    pub fn same_as_id(&self) -> Option<u64> {
        self.same_as
    }

    /// How its bill is paid, for a credit card whose user said so.
    pub fn card_payment(&self) -> Option<CardPayment> {
        self.card_payment.filter(|_| self.account_type == AccountType::CreditCard)
    }

    /// Makes it an account of another type, without what only its old type
    /// has.
    pub(crate) fn set_type(&mut self, account_type: AccountType) {
        self.account_type = account_type;
        if account_type != AccountType::CreditCard {
            self.card_payment = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountGroup {
    pub id: u64,
    pub name: String,
    pub accounts: Vec<Account>,
    /// Whether the account list shows the total of its accounts (see
    /// [`crate::Database::total_balances`]). Off unless the user wants it.
    pub show_total: bool,
}

/// One set of online-banking credentials — a FinTS login, for example —
/// which can grant access to several [`Account`]s at once (see
/// [`AccountLink`]).
///
/// Holds the login PIN only if the user asked for it to be remembered
/// ([`PinStorage`], off by default); TANs are never stored. Otherwise PINs
/// are only cached for the duration of one bank operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankConnection {
    pub id: u64,
    /// User-facing label, typically the bank's name.
    pub name: String,
    pub kind: ConnectionKind,
    /// The banking backend that set up this connection and serves it.
    pub backend: BackendId,
    /// The backend's own reference to its record of this login (e.g. its
    /// user id). Opaque to everything but that backend, and only meaningful
    /// together with the backend's [`BackendState`].
    pub backend_ref: Option<String>,
    /// When transactions/balances were last fetched successfully.
    pub last_sync: Option<Timestamp>,
    /// Whether the login PIN is remembered, and the PIN once the bank
    /// accepted it.
    pub pin: PinStorage,
    /// The orders the backend keeps track of for the login, as it last
    /// reported them: accepted by the bank, or in doubt (see
    /// `kontofux_banking_app::orders`).
    pub tracked_orders: Vec<TrackedOrder>,
    /// The entries of [`Self::tracked_orders`] the app has taken note of:
    /// sent with the next request on the login, so the backend settles
    /// them, until a report no longer lists them.
    pub settled_orders: Vec<String>,
    /// What the bank said about the login beyond the fields above.
    pub extras: BankExtras,
    /// What the bank offers for the login rather than for an account, as
    /// the backend last reported it; `None` until it did: not offered.
    pub services: Option<MoreServices>,
}

/// Links a Kontofux [`Account`] to an account reachable through a
/// [`BankConnection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountLink {
    pub account_id: u64,
    pub connection_id: u64,
    /// The connection backend's own reference to the bank account. Opaque
    /// and possibly only stable within the backend's [`BackendState`], so
    /// the identifying fields below are kept as a fallback.
    pub backend_ref: Option<String>,
    pub iban: Option<String>,
    pub account_number: Option<String>,
    pub sub_account_id: Option<String>,
    /// When balances or transactions of this account were last fetched
    /// successfully (see [`crate::Database::apply_sync_batch`]).
    pub last_sync: Option<Timestamp>,
    /// The last day covered by the most recent successful transaction
    /// fetch; the next sync continues from shortly before it.
    pub synced_through: Option<Date>,
    /// What the bank offers this account, as the backend last reported it;
    /// `None` until it did (everything is tried then).
    pub services: Option<AccountServices>,
    /// For a depot: the last day covered by the most recent complete fetch
    /// of its movements; the next one continues from shortly before it.
    pub depot_synced_through: Option<Date>,
    /// Its stored transactions (a depot's movements) come from a version
    /// that kept less of what the bank says, or the user let deleted ones come
    /// back: the next sync reads the first sync's range again to complete them.
    pub backfill_due: bool,
    /// When its electronic statements are fetched with a sync, and the last
    /// attempt.
    pub statement_fetch: StatementFetch,
    /// The day this connection took over the account from another source,
    /// if it did: the syncs around it look for bookings both sources have.
    /// `None` for a link that was the account's first.
    pub source_start: Option<Date>,
    /// What else the bank said about its services for the account (the most
    /// payments of one order, how far back it lists, …).
    pub extras: BankExtras,
}

/// File formats a transaction can have been imported from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImportFormat {
    /// ISO 20022 camt.052/053/054.
    Camt,
    /// SWIFT MT940/MT942.
    Mt940,
    /// A table of bookings in text (CSV), read with a mapping of its
    /// columns.
    Csv,
    /// Quicken Interchange Format.
    Qif,
    /// Open Financial Exchange (also QFX).
    Ofx,
    /// A spreadsheet's table of bookings (XLSX, XLS, ODS), read like CSV.
    Spreadsheet,
}

/// Where a [`Transaction`] came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransactionSource {
    /// Entered by hand (also demo data).
    #[default]
    Manual,
    FileImport(ImportFormat),
    /// Fetched through the [`BankConnection`] with this id.
    BankSync {
        connection_id: u64,
    },
}

/// Bookkeeping about a transaction's origin, used to recognise it when it
/// is imported or synced again. Not shown as transaction data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionProvenance {
    pub source: TransactionSource,
    /// The source's own stable reference for this booking, and the primary
    /// duplicate-detection key: for CAMT the `AcctSvcrRef`, falling back to
    /// `NtryRef`; entries split out of a batch booking get `#<index>`
    /// appended. For bank sync, the bank's booking reference.
    pub bank_ref: Option<String>,
    /// An additional identifier assigned by the source system that is not
    /// the bank's booking reference (e.g. a FinTS institute-assigned id).
    pub external_id: Option<String>,
    /// Content fingerprint, the duplicate-detection key when `bank_ref` is
    /// missing. Set for every imported or synced transaction.
    pub fingerprint: Option<TransactionFingerprint>,
    /// The account whose statement or sync brought this transaction in.
    /// Stays when the user moves the transaction to another account, so the
    /// source's next data for that account still recognises it.
    pub origin_account_id: Option<u64>,
    /// The import ([`crate::ImportBatch`]) that brought it in, if it came
    /// from a file imported since Kontofux 0.0.8. Stays when that import's
    /// record is pruned.
    pub import_batch: Option<ImportedIn>,
}

/// The import that brought a transaction in, and what since makes it more
/// than that import's: "Remove Import" (`Database::remove_import`) keeps a
/// transaction that is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedIn {
    /// The [`crate::ImportBatch`]'s id.
    pub batch: u64,
    /// The user edited it since (`Database::update_transaction`). Edits that
    /// only add the user's own marks (a category, a transfer mark, the
    /// reviewed mark, also for many transactions at once) don't set it:
    /// "Remove Import" sees those on the transaction itself.
    pub edited: bool,
    /// A bank sync reported the same booking since: it stands for the
    /// bank's booking now, which the next sync wouldn't bring back.
    pub reported_by_bank: bool,
    /// Later imports whose files hold the same booking (it was recognised,
    /// or a possible duplicate the user skipped as it), oldest first, at
    /// most [`ImportedIn::MAX_HOLDERS`]: removing `batch` hands the
    /// transaction over to the first one whose record is still there, with
    /// the rest. Empty for most transactions (no allocation).
    pub also_in: Box<[std::num::NonZeroU64]>,
}

impl ImportedIn {
    /// How many later imports [`ImportedIn::also_in`] names at most: a
    /// further one takes the place of one whose record is gone, else it
    /// isn't noted (the booking then goes once all of those are removed).
    pub const MAX_HOLDERS: usize = 4;

    /// A transaction the import `batch` brings in now.
    pub fn new(batch: u64) -> Self {
        ImportedIn { batch, edited: false, reported_by_bank: false, also_in: Box::default() }
    }

    /// `batch`'s transaction now, held also by `also_in`.
    pub fn handed_over(batch: u64, also_in: Vec<std::num::NonZeroU64>) -> Self {
        ImportedIn { also_in: also_in.into_boxed_slice(), ..ImportedIn::new(batch) }
    }
}

/// A booking from a bank sync or statement file that the user deleted.
/// Remembered so that the next overlapping sync or re-import doesn't bring
/// it back (see `crate::sync`); matched like a stored booking: by bank
/// reference or fingerprint, only against entries of the same status, and
/// (if booked) by its cross-source keys against bookings from the other
/// source (a deleted bank booking doesn't come back from a statement file,
/// nor the other way round).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissedBooking {
    /// The account whose data brought the booking in (its
    /// `origin_account_id`).
    pub account_id: u64,
    pub booking_date: Date,
    pub amount: Money,
    pub booked: bool,
    pub bank_ref: Option<String>,
    pub fingerprint: Option<TransactionFingerprint>,
    /// Where the booking came from (a bank sync or a file).
    pub source: TransactionSource,
    /// What identifies it across sources besides its date and amount (see
    /// `crate::sync`): end-to-end reference, purpose text, counterparty
    /// IBAN, mandate; and how another source reports it, if an entry of
    /// that one was taken for it (`crate::sync::also_reported`).
    pub cross_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    pub id: u64,
    /// The [`Account`] this transaction happened on.
    pub account_id: u64,

    pub counterparty: String,
    pub purpose: String,
    /// Signed amount (negative = money leaving the account). Normally in
    /// the owning account's currency; can differ for a foreign-currency
    /// transaction on an account that settles in a different one.
    pub amount: Money,

    pub booking_date: Date,
    /// Value date ("Wertstellungsdatum"), if the source reported one
    /// separately from the booking date.
    pub value_date: Option<Date>,
    /// Whether the bank has finally booked this transaction, or still shows
    /// it as a provisional (pending or future) entry.
    pub status: BookingStatus,

    /// IBAN of the counterparty, where known.
    pub counterparty_iban: Option<String>,
    /// BIC of the counterparty's bank, where known.
    pub counterparty_bic: Option<String>,

    /// The [`crate::Category`] the user chose for this transaction; `None`
    /// leaves it to the rules (see `crate::reports`). Rule results are
    /// never stored here.
    pub category_id: Option<u64>,
    /// The user's decision whether this moved money between their own
    /// accounts; `None` leaves it to detection (see `crate::reports`).
    pub transfer: Option<crate::reports::TransferMark>,
    /// Freeform user note, distinct from `purpose` (which is bank-supplied
    /// remittance text).
    pub comment: Option<String>,
    /// User-toggled "reviewed/reconciled" marker.
    pub checkmark: bool,

    /// SEPA mandate reference ("Mandatsreferenz"), for direct debits.
    pub mandate_reference: Option<String>,
    /// SEPA creditor identifier ("Gläubiger-ID"), for direct debits.
    pub creditor_id: Option<String>,
    /// SEPA end-to-end reference.
    pub end_to_end_reference: Option<String>,
    /// The ordering party's own reference ("Kundenreferenz"), where the
    /// bank reports one apart from the end-to-end reference.
    pub customer_reference: Option<String>,
    /// SEPA purpose code ("Verwendungszweckschlüssel"), e.g. "SALA", "GDDS".
    pub purpose_code: Option<String>,
    /// Bank transaction type code ("Geschäftsvorfallcode"/GVC).
    pub transaction_code: Option<String>,
    /// SWIFT booking key ("Buchungsschlüssel").
    pub booking_key: Option<String>,
    /// Human-readable booking type, e.g. "Überweisung", "Lastschrift",
    /// "Kartenzahlung".
    pub booking_text: Option<String>,
    /// "Textschlüsselergänzung" — a further qualifier on `booking_key`.
    pub text_key_extension: Option<String>,
    /// "Primanota" reference number some German banks attach.
    pub primanota_number: Option<String>,
    /// Reference grouping this transaction with others from the same
    /// batch booking (e.g. a collective SEPA direct debit run).
    pub batch_reference: Option<String>,
    /// Reason a direct debit or transfer was returned/reversed, if any.
    pub return_reason: Option<String>,

    /// What else the bank said about it (original amount, fees, the parts
    /// of a batch, …): shown, never used to recognise or categorise it (only
    /// to mark a possible duplicate, `crate::sync`).
    /// Also what the app learned since and keeps apart from the fields
    /// (`keys::LEARNED_IBAN`, `ORDER_PAYEE_IBAN`, …).
    pub extras: BankExtras,

    pub provenance: TransactionProvenance,
}

impl Transaction {
    /// The current fingerprint scheme's key for this transaction's content.
    pub fn fingerprint_key(&self) -> FingerprintKey {
        FingerprintKey::compute(self.booking_date, self.amount, &self.counterparty, &self.purpose)
    }

    /// The purpose to show: in full where an earlier version of Kontofux
    /// lost a part of it, unless the transaction was edited since (then the
    /// text may be the user's own).
    pub fn whole_purpose(&self) -> &str {
        let unchanged = || self.provenance.fingerprint.is_some_and(|stored| stored.key == self.fingerprint_key());
        self.extras.text(keys::LEARNED_PURPOSE).filter(|_| unchanged()).unwrap_or(&self.purpose)
    }

    /// Whether the booking takes back or returns another payment: then it
    /// names the parties of that payment ("In the case of R-transactions,
    /// these statements always refer to the original transaction", DFÜ
    /// agreement, appendix 3, 8.2.4), and the other side may be the one the
    /// money first went to. Known by the bank's reversal mark, a return
    /// reason, text or originator, or a code: the German business
    /// transaction codes of returns and recalls (8.2.7.1) or an ISO
    /// sub-family "Reversal due to …" or "Unpaid cheque" (7.1.8.5), of the
    /// payment or of the whole booking. The same rule as the banking
    /// library's.
    pub fn is_return_or_reversal(&self) -> bool {
        const RETURN_CODES: [&str; 9] = ["108", "109", "110", "111", "159", "160", "181", "183", "184"];
        const RETURN_SUB_FAMILIES: [&str; 7] = ["RRTN", "RPCR", "RCDD", "UPDD", "PRDD", "URCQ", "UPCQ"];
        let says = |text: Option<&str>| text.is_some_and(|text| !text.trim().is_empty());
        let return_code = |code: Option<&str>| {
            code.and_then(|code| code.split('/').nth(2)).is_some_and(|sub| RETURN_SUB_FAMILIES.contains(&sub.trim()))
        };
        let extras = &self.extras;
        extras.has(keys::REVERSAL)
            || says(self.return_reason.as_deref())
            || says(extras.text(keys::RETURN_TEXT))
            || says(extras.text(keys::RETURN_ORIGINATOR))
            || self.transaction_code.as_deref().is_some_and(|code| RETURN_CODES.contains(&code.trim()))
            || return_code(extras.text(keys::ISO_CODE))
            || return_code(extras.text(keys::BOOKING_ISO_CODE))
    }
}

impl Default for Transaction {
    /// All identity/amount/date fields are placeholders — every real
    /// caller overrides them explicitly. This exists so callers can use
    /// `..Transaction::default()` to fill in the many optional bank/SEPA
    /// fields that most transactions simply don't have.
    fn default() -> Self {
        Transaction {
            id: 0,
            account_id: 0,
            counterparty: String::new(),
            purpose: String::new(),
            amount: Money::zero(Currency::EUR),
            booking_date: Date::new(1970, 1, 1).unwrap(),
            value_date: None,
            status: BookingStatus::Booked,
            counterparty_iban: None,
            counterparty_bic: None,
            category_id: None,
            transfer: None,
            comment: None,
            checkmark: false,
            mandate_reference: None,
            creditor_id: None,
            end_to_end_reference: None,
            customer_reference: None,
            purpose_code: None,
            transaction_code: None,
            booking_key: None,
            booking_text: None,
            text_key_extension: None,
            primanota_number: None,
            batch_reference: None,
            return_reason: None,
            extras: BankExtras::default(),
            provenance: TransactionProvenance::default(),
        }
    }
}

/// What kind of order a [`PaymentOrder`] is.
///
/// Whatever depends on the kind names every one of them, without `_`: a new
/// kind must not be taken for a transfer because nobody thought of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentOrderKind {
    /// A single SEPA credit transfer.
    Transfer,
    /// A single SEPA instant credit transfer.
    InstantTransfer,
    /// A new SEPA standing order.
    StandingOrder(StandingOrderSchedule),
    /// A change of the standing order the bank listed as `held`: the
    /// order's payee, amount and texts are the new ones, executed on
    /// `schedule`, from the next execution or from the one on `effective`
    /// on.
    StandingOrderChange { held: HeldStandingOrder, schedule: StandingOrderSchedule, effective: Option<Date> },
    /// Skipping executions of the standing order the bank listed as
    /// `held`; the order's payee, amount and texts are the listed ones.
    StandingOrderSuspension { held: HeldStandingOrder, suspension: StandingOrderSuspension },
    /// Deleting the standing order the bank listed as `held`, at once or
    /// from the execution on `effective` on; the order's payee, amount and
    /// texts are the listed ones.
    StandingOrderDeletion { held: HeldStandingOrder, effective: Option<Date> },
    /// A change of the transfer on a later date the bank listed as `held`:
    /// the order's payee, amount, texts and execution date are the new
    /// ones.
    ScheduledTransferChange { held: HeldTransfer },
    /// Deleting the transfer on a later date the bank listed as `held`;
    /// the order's payee, amount, texts and execution date are the listed
    /// ones.
    ScheduledTransferDeletion { held: HeldTransfer },
    /// A transfer to an account the bank lists as the user's own.
    InternalTransfer,
    /// One order with several transfers. The order's amount is their total,
    /// its payee, IBAN, purpose and reference are empty; its matched
    /// transaction is the one booking of the total, if the bank books that.
    CollectiveTransfer {
        instant: bool,
        /// The user asked for a booking of each payment.
        single_bookings: bool,
        payments: Vec<CollectivePayment>,
    },
    /// Returning a direct debit. The order's payee is the creditor, its
    /// amount the debit's (positive); an empty IBAN or reference means that
    /// the bank gave none.
    DirectDebitReturn(ReturnedDebit),
    /// An order that moves no money.
    Other(OtherOrder),
}

/// One transfer of a [`PaymentOrderKind::CollectiveTransfer`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectivePayment {
    pub payment: HeldPayment,
    pub payee_verification: Option<PayeeVerification>,
    /// Its own booking, once a sync or import found it.
    pub matched_transaction_id: Option<u64>,
    pub extras: BankExtras,
}

/// The direct debit a [`PaymentOrderKind::DirectDebitReturn`] returns.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnedDebit {
    /// Its booking in Kontofux, where it is known and still there.
    pub transaction: Option<u64>,
    pub booked_on: Date,
    pub booked_time: Option<TimeOfDay>,
    /// The bank's identification of it.
    pub bank_id: Option<String>,
    pub transaction_code: Option<String>,
    pub mandate_reference: Option<String>,
    pub creditor_id: Option<String>,
    /// Why, as an ISO 20022 code: `MD01` (no mandate), `MD06` (the user
    /// objects).
    pub reason: Option<String>,
    /// What else the bank said about it (its value date, the price of
    /// returning it, …).
    pub details: BankExtras,
}

/// An order that moves no money ([`PaymentOrderKind::Other`]), by number,
/// so that a later version can add one without a new format. **An order that
/// pays must never become one of these**: an older version would take it for
/// one that doesn't pay. It gets a kind of its own, and a new schema
/// version.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherOrder {
    /// See [`OtherOrderKind`]; one it doesn't know was made by a newer
    /// version: shown and kept as it is, never sent.
    pub number: u16,
    /// The login it was given to. `None` once that is removed.
    pub connection_id: Option<u64>,
    /// What the bank calls the entry it changes or deletes.
    pub target: Option<String>,
    pub details: BankExtras,
}

/// The orders without a payment this version knows. The number is part of
/// the on-disk format: never change or reuse one, only add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum OtherOrderKind {
    TrustedPayeeAddition = 1,
    TrustedPayeeChange = 2,
    TrustedPayeeRemoval = 3,
    /// Exempting capital gains from tax ("Freistellungsauftrag"). The
    /// order's amount is the exempted one.
    ExemptionOrderCreation = 4,
    ExemptionOrderChange = 5,
    ExemptionOrderRemoval = 6,
}

impl OtherOrderKind {
    pub const ALL: [OtherOrderKind; 6] = [
        OtherOrderKind::TrustedPayeeAddition,
        OtherOrderKind::TrustedPayeeChange,
        OtherOrderKind::TrustedPayeeRemoval,
        OtherOrderKind::ExemptionOrderCreation,
        OtherOrderKind::ExemptionOrderChange,
        OtherOrderKind::ExemptionOrderRemoval,
    ];

    pub const fn number(self) -> u16 {
        self as u16
    }
}

impl OtherOrder {
    /// Which order it is; `None` for one of a newer version.
    pub fn kind(&self) -> Option<OtherOrderKind> {
        OtherOrderKind::ALL.into_iter().find(|kind| kind.number() == self.number)
    }
}

// `Debug` of these is printed in logs and panics: never whom an order pays,
// what for, or what a bank calls it.

impl fmt::Debug for CollectivePayment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectivePayment")
            .field("matched_transaction_id", &self.matched_transaction_id)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ReturnedDebit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReturnedDebit")
            .field("transaction", &self.transaction)
            .field("booked_on", &self.booked_on)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for OtherOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtherOrder")
            .field("number", &self.number)
            .field("connection_id", &self.connection_id)
            .finish_non_exhaustive()
    }
}

/// Lifecycle of a [`PaymentOrder`] (see `payments` for the allowed
/// transitions). An order is stored as `Sending` *before* it is sent, so
/// that a crash mid-send leaves a visible record that must be reconciled
/// instead of being retried blindly. Every state but `Unknown` (and the
/// transient `Sending`) is a statement of fact; whenever Kontofux can't
/// tell, the state is `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentOrderState {
    /// Being entered; not checked yet.
    Draft,
    /// Passed Kontofux's and the bank's checks; ready to be reviewed and
    /// sent.
    Validated,
    /// Handed to the bank; the outcome isn't known yet.
    Sending,
    /// The bank accepted the order (or a booking showed it was executed).
    Accepted,
    /// The bank refused it; nothing was executed. `reason` is the bank's
    /// message, if it gave one.
    Rejected { reason: Option<String> },
    /// It never reached the bank (see [`NotSentReason`]); nothing was
    /// executed. `bank_message` is what the bank said, if anything (e.g.
    /// about a refused login).
    NotSent { reason: NotSentReason, bank_message: Option<String> },
    /// The outcome is not known (e.g. the connection dropped after
    /// sending). Never retried automatically; resolved by a later sync
    /// showing the booking, or by the user.
    Unknown,
    /// The user stopped it before authorizing it, or found after an
    /// unknown outcome that it wasn't executed; nothing was executed.
    Cancelled,
}

/// Why a [`PaymentOrder`] never reached the bank
/// ([`PaymentOrderState::NotSent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotSentReason {
    /// Kontofux couldn't hand it to the banking backend: another bank
    /// operation was running, online banking wasn't available, or the
    /// database couldn't be saved first.
    NotStarted,
    /// The bank couldn't be reached.
    Network,
    /// The connection to the bank wasn't secure (e.g. its certificate was
    /// refused).
    Security,
    /// The bank refused the login: wrong PIN or login name.
    BadCredentials,
    /// The bank has blocked the login (e.g. after too many wrong PINs).
    AccessBlocked,
    /// The bank, or its rules for the account checked before sending,
    /// refused it (e.g. a purpose too long, a service not offered).
    Refused,
    /// The user stopped it before it was sent.
    Cancelled,
    /// The bank's parameters changed since the order was reviewed: it was
    /// not sent, and has to be reviewed again.
    Stale,
    /// The banking backend keeps track of as many unsettled orders as it
    /// can; orders in doubt have to be checked first.
    OrdersUnsettled,
    /// Any other failure before anything was sent.
    Other,
}

/// One step in a [`PaymentOrder`]'s history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentOrderEvent {
    pub at: Timestamp,
    pub state: PaymentOrderState,
}

pub use crate::payments::PaymentOrder;

/// Random identifier of an encrypted attachment blob stored outside the
/// database file (see `attachments::BlobStore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlobId(pub [u8; 16]);

impl BlobId {
    /// The id as 32 lowercase hex digits (the blob's file name stem).
    pub fn to_hex(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Parses [`Self::to_hex`]'s form; `None` for anything else.
    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 32 || !bytes.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
            return None;
        }
        let mut id = [0u8; 16];
        for (i, pair) in bytes.chunks(2).enumerate() {
            let pair = std::str::from_utf8(pair).ok()?;
            id[i] = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Self(id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttachmentKind {
    /// A bank statement document (e.g. a FinTS electronic statement PDF).
    BankStatement,
    Receipt,
    Other,
}

/// Metadata of an electronic bank statement attachment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementInfo {
    pub year: Option<i32>,
    pub number: Option<u32>,
    pub period_start: Option<Date>,
    pub period_end: Option<Date>,
    /// Whether the user has opened or exported it (new statements are
    /// highlighted until then).
    pub viewed: bool,
    /// What else the bank said about the document (its notes on the closing
    /// of the account, …).
    pub extras: BankExtras,
}

/// What the bank said in one statement (or report) of an account beyond its
/// transactions: its balances, number, notes, and entries that are no
/// transactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementRecord {
    pub account_id: u64,
    /// The day of the closing balance, else of the last booking, else the
    /// day the statement was read.
    pub day: Date,
    pub extras: BankExtras,
}

/// A document attached to an account or transaction. The content lives in
/// an encrypted blob identified by `blob_id`; only metadata and the blob's
/// key are stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: u64,
    pub kind: AttachmentKind,
    pub account_id: Option<u64>,
    pub transaction_id: Option<u64>,
    /// Display file name. Untrusted when bank-supplied: never used as a
    /// filesystem path.
    pub file_name: String,
    pub media_type: String,
    /// Plaintext size in bytes.
    pub size: u64,
    /// BLAKE2s-256 of the plaintext: checked when the blob is read, and
    /// recognises a document that is already stored.
    pub content_hash: [u8; 32],
    pub blob_id: BlobId,
    /// The blob's own encryption key: kept only here, inside the
    /// encrypted database, so a blob is readable exactly as long as the
    /// database refers to it, whatever the database's password.
    pub blob_key: BlobKey,
    pub statement: Option<StatementInfo>,
    pub created_at: Timestamp,
}
