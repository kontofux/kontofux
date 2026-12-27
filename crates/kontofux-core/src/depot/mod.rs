/* depot/mod.rs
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

// Securities accounts (depots, design: docs/architecture.md, section 2).
//
// A depot is an account of type `AccountType::Depot`. It has no
// transactions, so reports, budgets and the forecast never see its price
// changes. Its value lives in snapshots of its holdings, its movements in
// a separate ledger of entries. The persisted types are in `model`; their
// only mutators are the `Database` methods here, which validate everything
// and keep these invariants:
//
// - A depot's balance and balance date are those of its valuation (its
//   newest snapshot with a total) whenever that total is in the account's
//   currency.
// - Snapshots are kept sorted by account and day, one per day and account,
//   thinned by `retention`.
// - A manual snapshot holds the prices the user entered; its quantities are
//   what the depot's entries add up to on its day (`ledger`), re-derived
//   whenever the entries change.
// - Securities are unique by ISIN, by WKN and (without either) by
//   normalised name; entries match their security's quantity kind and their
//   amounts the depot's currency.
//
// Depot data stays with its account if the account's type changes, but is
// only used while the account is a depot.

pub mod calc;
mod cash;
pub mod change;
mod confirmed;
mod kind;
mod ledger;
pub mod merge;
mod model;
mod retention;
#[cfg(test)]
mod tests;
mod trade_text;
mod uncounted;
mod views;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

pub use calc::CalcError;
pub use cash::{
    DepotPaymentSuggestion, PaymentDirection, MAX_PAYMENT_CANDIDATES, MAX_PAYMENT_SUGGESTIONS, MAX_REJECTED_PAYMENTS,
    PAYMENT_WINDOW_DAYS, PICKER_WINDOW_DAYS,
};
pub use confirmed::Realised;
pub use kind::guess_kind;
pub use model::{
    DepotSettings, DepotSnapshot, DividendLink, EntryKind, EntrySource, EntryState, KindSource, PaymentLink, Security,
    SecurityEntry, SecurityKind, SnapshotPosition, SnapshotSource, Trade,
};
pub use retention::{DAILY_DAYS, MAX_SNAPSHOTS_PER_ACCOUNT};
pub(crate) use trade_text::SecuritiesTrades;

use crate::database::allocate_id;
use crate::reports::normalize_text;
use crate::{
    Account, AccountType, BankExtras, Currency, Database, Date, Decimal, DecimalError, Isin, Money, Quantity,
    QuantityKind, SecurityPrice, Wkn,
};

/// Most securities a database may hold.
pub const MAX_SECURITIES: usize = 10_000;
/// Longest security name, in characters (four lines of a bank statement).
pub const MAX_SECURITY_NAME_CHARS: usize = 140;
/// Most entries all depots of a database may hold.
pub const MAX_SECURITY_ENTRIES: usize = 100_000;
/// Longest note of an entry, in characters.
pub const MAX_ENTRY_NOTE_CHARS: usize = 1_000;
/// Most positions one snapshot may hold.
pub const MAX_SNAPSHOT_POSITIONS: usize = 1_000;
/// Most dividend payments all depots of a database may attribute.
pub const MAX_DIVIDEND_LINKS: usize = 10_000;

/// Why a change of depot data was refused; nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepotError {
    UnknownAccount,
    /// The account isn't a securities account.
    NotADepot,
    UnknownSecurity,
    UnknownEntry,
    UnknownTransaction,
    /// Empty or only white space.
    NameEmpty,
    NameTooLong,
    /// Holds control characters.
    NameInvalid,
    /// Another security has this ISIN or WKN or, without either, this
    /// name.
    SecurityTaken,
    TooManySecurities,
    /// The security has entries or snapshots: its quantity kind can't
    /// change and it can't be removed.
    SecurityInUse,
    /// A quantity of another kind than its security's.
    QuantityKindMismatch,
    /// A quantity must be above zero.
    QuantityNotPositive,
    /// A price that doesn't fit the quantity kind (a percent price for
    /// units, or the other way round), or below zero.
    InvalidPrice,
    /// An amount in another currency than the depot's.
    CurrencyMismatch,
    /// A settlement amount, fee or cost below zero.
    NegativeAmount,
    /// A split needs two different ratios of at least 1, of units.
    InvalidSplit,
    SettlementBeforeTrade,
    NoteTooLong,
    /// Holds control characters other than line breaks and tabs.
    NoteInvalid,
    TooManyEntries,
    /// The change would make the holdings uncomputable: a quantity out of
    /// range.
    HoldingsUncomputable,
    /// A split whose result isn't exact within 18 decimal places (for the
    /// holdings or one of their purchases).
    InexactSplit,
    /// A bank entry's kind, dates, security, quantity and reported
    /// settlement can't change.
    BankEntryLocked,
    /// A bank entry can't be removed (it would come back with the next
    /// sync); it can be excluded instead.
    BankEntryNotRemovable,
    /// A reversed entry stays reversed.
    EntryReversed,
    TooManyPositions,
    /// A security is listed twice.
    DuplicatePosition,
    /// The dividend payment is already attributed to a security.
    DividendTaken,
    TooManyDividendLinks,
    /// The user linked the payment to another entry already.
    PaymentTaken,
    TooManyRejectedPayments,
    /// Prices recorded for this day wouldn't be kept: the history keeps
    /// only the newest record of each week or month that far back (see
    /// `retention`).
    SnapshotNotKept,
    /// The linked payment's money goes the other way than the entry's
    /// (see [`PaymentDirection`]), or a split has a payment.
    PaymentDirectionMismatch,
    /// A security the bank reports keeps what syncs find it by (see
    /// [`IdentityLocks`]).
    BankIdentifierLocked,
}

impl fmt::Display for DepotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DepotError::UnknownAccount => "no such account",
            DepotError::NotADepot => "the account is not a securities account",
            DepotError::UnknownSecurity => "no such security",
            DepotError::UnknownEntry => "no such entry",
            DepotError::UnknownTransaction => "no such transaction",
            DepotError::NameEmpty => "the name is empty",
            DepotError::NameTooLong => "the name is too long",
            DepotError::NameInvalid => "the name holds control characters",
            DepotError::SecurityTaken => "another security has this identifier or name",
            DepotError::TooManySecurities => "too many securities",
            DepotError::SecurityInUse => "the security is in use",
            DepotError::QuantityKindMismatch => "the quantity is of another kind than the security's",
            DepotError::QuantityNotPositive => "the quantity must be above zero",
            DepotError::InvalidPrice => "the price doesn't fit the quantity",
            DepotError::CurrencyMismatch => "the amount is in another currency than the account",
            DepotError::NegativeAmount => "the amount must not be negative",
            DepotError::InvalidSplit => "not a valid split",
            DepotError::SettlementBeforeTrade => "the settlement date lies before the trade date",
            DepotError::NoteTooLong => "the note is too long",
            DepotError::NoteInvalid => "the note holds control characters",
            DepotError::TooManyEntries => "too many entries",
            DepotError::HoldingsUncomputable => "the holdings would be out of range",
            DepotError::InexactSplit => "the split's result isn't exact",
            DepotError::BankEntryLocked => "this part of a bank entry can't change",
            DepotError::BankEntryNotRemovable => "a bank entry can't be removed",
            DepotError::EntryReversed => "the entry was reversed",
            DepotError::TooManyPositions => "too many positions",
            DepotError::DuplicatePosition => "a security is listed twice",
            DepotError::DividendTaken => "the payment is already attributed to a security",
            DepotError::TooManyDividendLinks => "too many dividend payments attributed",
            DepotError::PaymentTaken => "the payment is linked to another entry",
            DepotError::TooManyRejectedPayments => "too many payments rejected",
            DepotError::SnapshotNotKept => "a later record of the same week or month replaces one of this day",
            DepotError::PaymentDirectionMismatch => "the payment goes the other way than the entry",
            DepotError::BankIdentifierLocked => "the bank finds the security by this",
        })
    }
}

impl std::error::Error for DepotError {}

/// Why an account's type can't change to or from a securities account;
/// nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountTypeError {
    UnknownAccount,
    /// Only an account without transactions can become a securities
    /// account: their amounts would no longer count.
    HasTransactions,
    /// A securities account with entries can't become another type: they
    /// would no longer count.
    HasEntries,
}

impl fmt::Display for AccountTypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AccountTypeError::UnknownAccount => "no such account",
            AccountTypeError::HasTransactions => "an account with transactions can't become a securities account",
            AccountTypeError::HasEntries => "a securities account with entries can't become another type",
        })
    }
}

impl std::error::Error for AccountTypeError {}

/// Whether an account of type `current` may become one of type `target`:
/// a securities account only without transactions, and a securities
/// account another type only without entries (its snapshots go with the
/// change, see [`Database::set_account_type`]).
pub fn account_type_change(
    current: AccountType,
    target: AccountType,
    has_transactions: bool,
    has_entries: bool,
) -> Result<(), AccountTypeError> {
    if current == target {
        Ok(())
    } else if target == AccountType::Depot && has_transactions {
        Err(AccountTypeError::HasTransactions)
    } else if current == AccountType::Depot && has_entries {
        Err(AccountTypeError::HasEntries)
    } else {
        Ok(())
    }
}

/// A security as the user or a bank describes it, for
/// [`Database::add_security`] and [`Database::update_security`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityDraft {
    pub isin: Option<Isin>,
    pub wkn: Option<Wkn>,
    pub name: String,
    pub currency: Option<Currency>,
    pub quantity_kind: QuantityKind,
    /// The kind the user chose; `None` leaves it to a guess from the name
    /// (or keeps an earlier choice of the user's).
    pub kind: Option<SecurityKind>,
}

/// What of a security can't change because syncs find it again by it
/// ([`Database::security_locks`]): changed, the next sync would add the
/// bank's security anew, next to this one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdentityLocks {
    pub isin: bool,
    pub wkn: bool,
    /// Its name, as compared (case, spaces and punctuation may change).
    pub name: bool,
}

impl IdentityLocks {
    /// The locks of `security` as a bank reports it. Syncs find it by its
    /// ISIN, else by its WKN, and fill in either one it lacks when the
    /// bank sends it: so the ones it has stay, and one it lacks may be
    /// added. Without either, syncs find it by its name among the
    /// securities without identifiers: then all three stay.
    pub fn of_bank_security(security: &Security) -> Self {
        let unidentified = security.isin.is_none() && security.wkn.is_none();
        IdentityLocks {
            isin: unidentified || security.isin.is_some(),
            wkn: unidentified || security.wkn.is_some(),
            name: unidentified,
        }
    }

    /// Whether `draft` keeps what these locks hold of `current`.
    pub fn kept(self, current: &Security, draft: &SecurityDraft) -> bool {
        (!self.isin || draft.isin == current.isin)
            && (!self.wkn || draft.wkn == current.wkn)
            && (!self.name || normalize_text(draft.name.trim()) == normalize_text(&current.name))
    }
}

/// What another security already has of a [`SecurityDraft`]
/// ([`Database::security_taken_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenBy {
    Isin,
    Wkn,
    /// Neither has an ISIN or WKN, and their names compare equal.
    Name,
}

/// The figures of one security in a depot ([`Database::depot_position`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionFigures {
    pub security_id: u64,
    /// The FIFO bookkeeping of its entries: lots, sales, realised gains. A
    /// sale whose purchases the entries may lack, going by the bank's
    /// statements, has no cost and no gain (see `depot/confirmed.rs`).
    pub ledger: calc::PositionLedger,
    /// How the entries compare with the newest statement of the bank, if
    /// the newest snapshot is one.
    pub quantity_match: Option<calc::QuantityMatch>,
    pub cost_basis: calc::CostBasis,
    /// What it is worth now, where known.
    pub value: Option<Money>,
    /// Value minus cost basis, where both are known.
    pub unrealised: Option<calc::Gain>,
    /// The user has neither made an entry for it nor left one of the bank's
    /// out: only the bank keeps it up to date.
    pub only_from_bank: bool,
    /// The entries explained the bank's quantity once, but since then lack
    /// what a simple split would explain.
    pub lacks_split: bool,
}

impl PositionFigures {
    /// Whether the difference between the entries and the bank's quantity
    /// needs the user's attention. A bank sends the movements of the last
    /// months only, so entries that are all from it explaining less than it
    /// holds is how it should be; not where they explained it before and a
    /// split seems to be missing, nor holding more than it does.
    pub fn needs_attention(&self) -> bool {
        match self.quantity_match {
            None | Some(calc::QuantityMatch::Equal) => false,
            Some(calc::QuantityMatch::Fewer { .. }) => !self.only_from_bank || self.lacks_split,
            Some(calc::QuantityMatch::More { .. } | calc::QuantityMatch::NotListed { .. }) => true,
        }
    }
}

/// An entry as the user describes it, for [`Database::add_security_entry`]
/// and [`Database::update_security_entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryDraft {
    pub security_id: u64,
    pub date: Date,
    pub settlement_date: Option<Date>,
    pub kind: EntryKind,
    /// [`PaymentLink::Matched`] only keeps what automatic matching found
    /// for the entry being changed; anything else counts as
    /// [`PaymentLink::Open`].
    pub payment: PaymentLink,
    pub note: Option<String>,
}

impl Database {
    /// Every security, in the order added.
    pub fn securities(&self) -> &[Security] {
        &self.securities
    }

    pub fn security(&self, id: u64) -> Option<&Security> {
        self.securities.iter().find(|security| security.id == id)
    }

    /// Adds a security and returns its id.
    pub fn add_security(&mut self, draft: SecurityDraft) -> Result<u64, DepotError> {
        if self.securities.len() >= MAX_SECURITIES {
            return Err(DepotError::TooManySecurities);
        }
        let name = self.checked_security(&draft, None)?;
        let id = allocate_id(&mut self.next_ids.security, self.securities.iter().map(|security| security.id));
        let (kind, kind_source) = match draft.kind {
            Some(kind) => (kind, KindSource::User),
            None => (guess_kind(&name), KindSource::Guessed),
        };
        self.securities.push(Security {
            id,
            isin: draft.isin,
            wkn: draft.wkn,
            name,
            currency: draft.currency,
            quantity_kind: draft.quantity_kind,
            kind,
            kind_source,
            bank_type_code: None,
            extras: BankExtras::default(),
        });
        Ok(id)
    }

    /// Changes the security with `id`. Its quantity kind and currency can
    /// only change while nothing uses it, and what syncs find it by not
    /// while a bank reports it ([`Self::security_locks`]). Without a kind
    /// in `draft`, a kind the user or the bank set stays and a guessed one
    /// is guessed again.
    pub fn update_security(&mut self, id: u64, draft: SecurityDraft) -> Result<(), DepotError> {
        let current = self.security(id).ok_or(DepotError::UnknownSecurity)?;
        let held_as_before = current.quantity_kind == draft.quantity_kind && current.currency == draft.currency;
        if !held_as_before && self.security_in_use(id) {
            return Err(DepotError::SecurityInUse);
        }
        if !self.security_locks(id).kept(current, &draft) {
            return Err(DepotError::BankIdentifierLocked);
        }
        let name = self.checked_security(&draft, Some(id))?;
        let security =
            self.securities.iter_mut().find(|security| security.id == id).ok_or(DepotError::UnknownSecurity)?;
        let (kind, kind_source) = match (draft.kind, security.kind_source) {
            (Some(kind), _) => (kind, KindSource::User),
            (None, KindSource::Guessed) => (guess_kind(&name), KindSource::Guessed),
            (None, source) => (security.kind, source),
        };
        *security = Security {
            id,
            isin: draft.isin,
            wkn: draft.wkn,
            name,
            currency: draft.currency,
            quantity_kind: draft.quantity_kind,
            kind,
            kind_source,
            bank_type_code: security.bank_type_code.take(),
            extras: std::mem::take(&mut security.extras),
        };
        Ok(())
    }

    /// Sets the kind of the security with `id` as the user chose it
    /// (never replaced by a guess or a sync), or with `None` leaves it to
    /// a guess from the name again.
    pub fn set_security_kind(&mut self, id: u64, kind: Option<SecurityKind>) -> Result<(), DepotError> {
        let security =
            self.securities.iter_mut().find(|security| security.id == id).ok_or(DepotError::UnknownSecurity)?;
        (security.kind, security.kind_source) = match kind {
            Some(kind) => (kind, KindSource::User),
            None => (guess_kind(&security.name), KindSource::Guessed),
        };
        Ok(())
    }

    /// Removes the security with `id`, which no entry or snapshot may use.
    pub fn remove_security(&mut self, id: u64) -> Result<(), DepotError> {
        self.security(id).ok_or(DepotError::UnknownSecurity)?;
        if self.security_in_use(id) {
            return Err(DepotError::SecurityInUse);
        }
        self.securities.retain(|security| security.id != id);
        Ok(())
    }

    /// Whether an entry, a snapshot or an attributed dividend uses the
    /// security with `id` (it can't be removed then, nor its quantity kind
    /// or currency change).
    pub fn security_in_use(&self, id: u64) -> bool {
        self.security_entries.iter().any(|entry| entry.security_id == id)
            || self.depot_snapshots.iter().flat_map(|snapshot| &snapshot.positions).any(|p| p.security_id == id)
            || self.depot_settings.iter().flat_map(|settings| &settings.dividends).any(|d| d.security_id == id)
    }

    /// Whether a bank reports the security `id`: a statement of holdings or
    /// an entry from the bank refers to it.
    pub fn security_from_bank(&self, id: u64) -> bool {
        self.security_entries
            .iter()
            .any(|entry| entry.security_id == id && matches!(entry.source, EntrySource::Bank { .. }))
            || self
                .depot_snapshots
                .iter()
                .filter(|snapshot| snapshot.source == SnapshotSource::Bank)
                .flat_map(|snapshot| &snapshot.positions)
                .any(|position| position.security_id == id)
    }

    /// What of the security `id` can't change because syncs find it again
    /// by it: nothing unless a bank reports it
    /// ([`IdentityLocks::of_bank_security`]).
    pub fn security_locks(&self, id: u64) -> IdentityLocks {
        match self.security(id) {
            Some(security) if self.security_from_bank(id) => IdentityLocks::of_bank_security(security),
            _ => IdentityLocks::default(),
        }
    }

    /// A security other than `own_id` that already has the draft's ISIN,
    /// WKN or (neither having one) name, and which of them; `None` if the
    /// draft is free to be stored.
    pub fn security_taken_by(&self, draft: &SecurityDraft, own_id: Option<u64>) -> Option<(TakenBy, &Security)> {
        let identified = draft.isin.is_some() || draft.wkn.is_some();
        let normalized = normalize_text(draft.name.trim());
        self.securities.iter().filter(|other| Some(other.id) != own_id).find_map(|other| {
            let taken = if draft.isin.is_some() && other.isin == draft.isin {
                TakenBy::Isin
            } else if draft.wkn.is_some() && other.wkn == draft.wkn {
                TakenBy::Wkn
            } else if !identified
                && other.isin.is_none()
                && other.wkn.is_none()
                && normalize_text(&other.name) == normalized
            {
                TakenBy::Name
            } else {
                return None;
            };
            Some((taken, other))
        })
    }

    /// The draft's checked name; refuses a name, ISIN or WKN another
    /// security than `own_id` has.
    fn checked_security(&self, draft: &SecurityDraft, own_id: Option<u64>) -> Result<String, DepotError> {
        let name = draft.name.trim();
        if name.is_empty() {
            return Err(DepotError::NameEmpty);
        }
        if name.chars().count() > MAX_SECURITY_NAME_CHARS {
            return Err(DepotError::NameTooLong);
        }
        if name.chars().any(char::is_control) {
            return Err(DepotError::NameInvalid);
        }
        if self.security_taken_by(draft, own_id).is_some() {
            return Err(DepotError::SecurityTaken);
        }
        Ok(name.to_string())
    }

    /// Whether the account `account_id` holds depot data: entries,
    /// snapshots or attributed dividends.
    pub fn has_depot_data(&self, account_id: u64) -> bool {
        self.security_entries(account_id).next().is_some()
            || self.depot_snapshots.iter().any(|snapshot| snapshot.account_id == account_id)
            || self.depot_settings(account_id).is_some_and(|settings| !settings.dividends.is_empty())
    }

    /// Changes the type of the account `account_id` to `target`, if
    /// [`account_type_change`] allows it. A new securities account loses
    /// its available balance; an account that is no longer one, its
    /// snapshots (see [`Self::depot_snapshots`]: the user confirms that
    /// first) and depot settings.
    pub fn set_account_type(&mut self, account_id: u64, target: AccountType) -> Result<(), AccountTypeError> {
        let current = self.account(account_id).ok_or(AccountTypeError::UnknownAccount)?.account_type;
        let has_transactions = self.transactions.iter().any(|tx| tx.account_id == account_id);
        let has_entries = self.security_entries(account_id).next().is_some();
        account_type_change(current, target, has_transactions, has_entries)?;
        if current == target {
            return Ok(());
        }
        if target == AccountType::Depot {
            self.convert_to_depot(account_id);
            return Ok(());
        }
        if let Some(account) = self.account_mut(account_id) {
            account.account_type = target;
        }
        self.depot_snapshots.retain(|snapshot| snapshot.account_id != account_id);
        self.depot_settings.retain(|settings| settings.account_id != account_id);
        self.match_depot_payments();
        Ok(())
    }

    /// The settings of the depot `account_id`, if any differ from the
    /// defaults.
    pub fn depot_settings(&self, account_id: u64) -> Option<&DepotSettings> {
        self.depot_settings.iter().find(|settings| settings.account_id == account_id)
    }

    /// Attributes the dividend payment `transaction_id` to the security
    /// `security_id` of the depot `account_id`, for its "dividends
    /// received" (the payment stays income on its cash account); with
    /// `None`, drops the payment's attribution. A payment is attributed to
    /// at most one security. Outside tests only automatic matching
    /// attributes dividends (`depot::cash`), and replaces these links
    /// whenever it runs.
    #[cfg(test)]
    pub(crate) fn set_dividend_link(
        &mut self,
        account_id: u64,
        transaction_id: u64,
        security_id: Option<u64>,
    ) -> Result<(), DepotError> {
        self.depot_account(account_id)?;
        self.transaction(transaction_id).ok_or(DepotError::UnknownTransaction)?;
        let Some(security_id) = security_id else {
            for settings in &mut self.depot_settings {
                settings.dividends.retain(|dividend| dividend.transaction_id != transaction_id);
            }
            return Ok(());
        };
        self.security(security_id).ok_or(DepotError::UnknownSecurity)?;
        let links = self.depot_settings.iter().flat_map(|settings| &settings.dividends);
        if links.clone().any(|d| d.transaction_id == transaction_id && d.security_id != security_id) {
            return Err(DepotError::DividendTaken);
        }
        if links.clone().any(|d| d.transaction_id == transaction_id) {
            return Ok(());
        }
        if links.count() >= MAX_DIVIDEND_LINKS {
            return Err(DepotError::TooManyDividendLinks);
        }
        let link = DividendLink { transaction_id, security_id };
        match self.depot_settings.iter_mut().find(|settings| settings.account_id == account_id) {
            Some(settings) => settings.dividends.push(link),
            None => self.depot_settings.push(DepotSettings {
                account_id,
                dividends: vec![link],
                rejected_payments: Vec::new(),
            }),
        }
        Ok(())
    }

    /// The entries of the depot `account_id`, in the order added.
    pub fn security_entries(&self, account_id: u64) -> impl Iterator<Item = &SecurityEntry> {
        self.security_entries.iter().filter(move |entry| entry.account_id == account_id)
    }

    pub fn security_entry(&self, id: u64) -> Option<&SecurityEntry> {
        self.security_entries.iter().find(|entry| entry.id == id)
    }

    /// Adds an entry the user made to the depot `account_id` and returns
    /// its id. The depot's manual snapshots are revalued.
    pub fn add_security_entry(&mut self, account_id: u64, draft: EntryDraft) -> Result<u64, DepotError> {
        if self.security_entries.len() >= MAX_SECURITY_ENTRIES {
            return Err(DepotError::TooManyEntries);
        }
        let note = self.checked_entry(account_id, &draft, None)?;
        let payment = self.kept_payment(draft.payment, None);
        let id = allocate_id(&mut self.next_ids.security_entry, self.security_entries.iter().map(|entry| entry.id));
        let entry = SecurityEntry {
            id,
            account_id,
            security_id: draft.security_id,
            date: draft.date,
            settlement_date: draft.settlement_date,
            kind: draft.kind,
            payment,
            source: EntrySource::Manual,
            state: EntryState::Counted,
            note,
            extras: BankExtras::default(),
        };
        self.check_holdings(account_id, Some(&entry), None)?;
        self.release_payment(payment, id);
        self.security_entries.push(entry);
        self.revalue_manual_snapshots(account_id);
        self.match_depot_payments();
        Ok(id)
    }

    /// Changes the entry with `id`. Of a bank entry only the price, fees,
    /// taxes, payment and note, a settlement or cost the bank didn't
    /// report, may change ([`DepotError::BankEntryLocked`]).
    pub fn update_security_entry(&mut self, id: u64, draft: EntryDraft) -> Result<(), DepotError> {
        self.change_security_entry(id, draft, None)
    }

    /// [`Self::update_security_entry`] that also counts the entry again or
    /// no longer (see [`Self::set_security_entry_counted`]): both in one
    /// step, or nothing.
    pub fn update_security_entry_counted(
        &mut self,
        id: u64,
        draft: EntryDraft,
        counted: bool,
    ) -> Result<(), DepotError> {
        self.change_security_entry(id, draft, Some(counted))
    }

    fn change_security_entry(&mut self, id: u64, draft: EntryDraft, counted: Option<bool>) -> Result<(), DepotError> {
        let current = self.security_entry(id).ok_or(DepotError::UnknownEntry)?;
        let account_id = current.account_id;
        if matches!(current.source, EntrySource::Bank { .. }) && !bank_fields_kept(current, &draft) {
            return Err(DepotError::BankEntryLocked);
        }
        let state = match counted {
            Some(_) if current.state == EntryState::Reversed => return Err(DepotError::EntryReversed),
            Some(true) => EntryState::Counted,
            Some(false) => EntryState::Excluded,
            None => current.state,
        };
        let note = self.checked_entry(account_id, &draft, Some(id))?;
        let payment = self.kept_payment(draft.payment, Some(current));
        let extras = match current.source {
            EntrySource::Bank { .. } => merge::with_bank_price(current, &draft.kind),
            EntrySource::Manual => current.extras.clone(),
        };
        let updated = SecurityEntry {
            security_id: draft.security_id,
            date: draft.date,
            settlement_date: draft.settlement_date,
            kind: draft.kind,
            payment,
            note,
            state,
            extras,
            ..current.clone()
        };
        self.check_holdings(account_id, Some(&updated), Some(id))?;
        self.release_payment(payment, id);
        if let Some(entry) = self.security_entries.iter_mut().find(|entry| entry.id == id) {
            *entry = updated;
        }
        self.revalue_manual_snapshots(account_id);
        self.match_depot_payments();
        Ok(())
    }

    /// Counts the entry with `id` again, or no longer ("Don't Count This
    /// Entry"); a reversed entry stays as it is.
    pub fn set_security_entry_counted(&mut self, id: u64, counted: bool) -> Result<(), DepotError> {
        let current = self.security_entry(id).ok_or(DepotError::UnknownEntry)?;
        if current.state == EntryState::Reversed {
            return Err(DepotError::EntryReversed);
        }
        let account_id = current.account_id;
        let updated = SecurityEntry {
            state: if counted { EntryState::Counted } else { EntryState::Excluded },
            ..current.clone()
        };
        self.check_holdings(account_id, Some(&updated), Some(id))?;
        if let Some(entry) = self.security_entries.iter_mut().find(|entry| entry.id == id) {
            *entry = updated;
        }
        self.revalue_manual_snapshots(account_id);
        self.match_depot_payments();
        Ok(())
    }

    /// Removes the entry with `id`, which the user made (a bank entry can
    /// only be excluded).
    pub fn remove_security_entry(&mut self, id: u64) -> Result<(), DepotError> {
        let current = self.security_entry(id).ok_or(DepotError::UnknownEntry)?;
        if matches!(current.source, EntrySource::Bank { .. }) {
            return Err(DepotError::BankEntryNotRemovable);
        }
        let account_id = current.account_id;
        self.check_holdings(account_id, None, Some(id))?;
        self.security_entries.retain(|entry| entry.id != id);
        self.revalue_manual_snapshots(account_id);
        self.match_depot_payments();
        Ok(())
    }

    /// What the counted entries of the depot `account_id` add up to per
    /// security id, of those traded on or before `through` (`None`: all).
    /// A security sold beyond its holdings has a negative quantity.
    pub fn depot_holdings(
        &self,
        account_id: u64,
        through: Option<Date>,
    ) -> Result<BTreeMap<u64, Decimal>, DecimalError> {
        ledger::holdings(&ledger::counted_in_order(self.security_entries(account_id)), through)
    }

    /// The securities of the depot `account_id` that have figures: those
    /// of its entries and those its statements list (see
    /// [`Self::position_statement`]), by id.
    pub fn depot_position_ids(&self, account_id: u64) -> Vec<u64> {
        let snapshots = self.depot_snapshots(account_id);
        // The newest snapshot, and before it the incomplete ones back to
        // the newest complete one: what they leave out may still be held.
        let complete = snapshots.iter().rposition(|snapshot| !snapshot.incomplete).unwrap_or(0);
        let listed = snapshots.get(complete..).unwrap_or_default().iter().flat_map(|snapshot| &snapshot.positions);
        let ids: BTreeSet<u64> = self
            .security_entries(account_id)
            .map(|entry| entry.security_id)
            .chain(listed.map(|position| position.security_id))
            .collect();
        ids.into_iter().collect()
    }

    /// The snapshot that tells about the security `security_id` in the
    /// depot `account_id`: the newest that lists it or is complete. An
    /// incomplete statement (positions skipped, an answer cut short) that
    /// doesn't list it says nothing about it: never that it was sold.
    pub fn position_statement(&self, account_id: u64, security_id: u64) -> Option<&DepotSnapshot> {
        self.depot_snapshots(account_id).into_iter().rev().find(|snapshot| {
            !snapshot.incomplete || snapshot.positions.iter().any(|position| position.security_id == security_id)
        })
    }

    /// The figures of the security `security_id` in the depot `account_id`
    /// (see [`calc`]); `None` if the account isn't a depot.
    ///
    /// The value: for a bank statement, the bank's; for a manual depot,
    /// what the entries hold now at the newest price entered. The
    /// entries are compared with the statement that tells about the
    /// security ([`Self::position_statement`]) only if the bank made it,
    /// and its cost is that of the entries the statement counts: entries
    /// after its day aren't in its value.
    pub fn depot_position(&self, account_id: u64, security_id: u64) -> Option<Result<PositionFigures, CalcError>> {
        let currency = self.depot_account(account_id).ok()?.currency();
        Some(self.position_figures(account_id, security_id, currency))
    }

    fn position_figures(
        &self,
        account_id: u64,
        security_id: u64,
        currency: Currency,
    ) -> Result<PositionFigures, CalcError> {
        let entries: Vec<&SecurityEntry> =
            self.security_entries(account_id).filter(|entry| entry.security_id == security_id).collect();
        let mut ledger = calc::fifo(entries.iter().copied(), security_id, currency)?;
        let quantity_kind = self.security(security_id).map_or(QuantityKind::Units, |security| security.quantity_kind);
        let snapshots = self.depot_snapshots(account_id);
        let statement = self.position_statement(account_id, security_id);
        let listed = statement.and_then(|snapshot| snapshot.positions.iter().find(|p| p.security_id == security_id));
        let (quantity_match, bank, value, entries_cost) = match statement {
            Some(snapshot) if snapshot.source == SnapshotSource::Bank => {
                let quantities = calc::ledger_quantities(entries.iter().copied(), security_id, snapshot.as_of)?;
                let bank_quantity = listed.map(|position| position.quantity.value);
                let matched = calc::quantity_match(quantities, bank_quantity);
                let cut = calc::StatementCut::of(quantities, bank_quantity.unwrap_or(Decimal::ZERO));
                let counted = entries.iter().copied().filter(|entry| cut.counts(entry, snapshot.as_of));
                let entries_cost = calc::fifo(counted.clone(), security_id, currency)?.remaining_cost()?;
                // Units a corporate action took out left their cost to the
                // others; the lots took it along.
                let delivered = |kind: &EntryKind| matches!(kind, EntryKind::TransferOut { .. });
                let reshaped = confirmed::reshaped(ledger::counted_in_order(counted), delivered);
                let entries_cost = entries_cost.filter(|_| !reshaped);
                let bank = listed.map(|position| calc::BankPosition {
                    quantity: position.quantity,
                    cost_price: position.bank_cost_price,
                    matches_entries: matched == calc::QuantityMatch::Equal,
                });
                // Not listed: the bank holds none, so nothing it has costs.
                let bank = bank.or(Some(calc::BankPosition {
                    quantity: Quantity { kind: quantity_kind, value: Decimal::ZERO },
                    cost_price: None,
                    matches_entries: matched == calc::QuantityMatch::Equal,
                }));
                (Some(matched), bank, listed.and_then(|position| position.value), entries_cost)
            }
            _ => {
                let quantity = Quantity { kind: quantity_kind, value: ledger.quantity()? };
                let price = snapshots
                    .iter()
                    .rev()
                    .find_map(|snapshot| snapshot.positions.iter().find(|p| p.security_id == security_id)?.price);
                let value = if quantity.value.is_zero() {
                    Some(Money::zero(currency))
                } else {
                    calc::position_value(&[], &quantity, price.as_ref(), currency)
                };
                (None, None, value, ledger.remaining_cost()?)
            }
        };
        let cost_basis = calc::cost_basis(entries_cost, bank.as_ref(), currency);
        let unrealised = match (value, cost_basis.cost) {
            (Some(value), Some(cost)) => calc::unrealised_gain(value, cost)?,
            _ => None,
        };
        if ledger.disposals.iter().any(|disposal| disposal.sale) {
            confirmed::Record::of(self, account_id, security_id).clear_unconfirmed(&mut ledger.disposals);
        }
        let only_from_bank = confirmed::only_from_bank(entries.iter().copied());
        let lacks_split = matches!(quantity_match, Some(calc::QuantityMatch::Fewer { split: Some(_), .. }))
            && confirmed::Record::of(self, account_id, security_id).agreed_once();
        Ok(PositionFigures {
            security_id,
            ledger,
            quantity_match,
            cost_basis,
            value,
            unrealised,
            only_from_bank,
            lacks_split,
        })
    }

    /// The account with `id` if it is a depot.
    fn depot_account(&self, id: u64) -> Result<&Account, DepotError> {
        let account = self.account(id).ok_or(DepotError::UnknownAccount)?;
        if account.account_type == AccountType::Depot {
            Ok(account)
        } else {
            Err(DepotError::NotADepot)
        }
    }

    /// Checks `draft` for the depot `account_id`, in place of the entry
    /// `replaced` if any; returns its tidied note.
    fn checked_entry(
        &self,
        account_id: u64,
        draft: &EntryDraft,
        replaced: Option<u64>,
    ) -> Result<Option<String>, DepotError> {
        let currency = self.depot_account(account_id)?.currency();
        let security = self.security(draft.security_id).ok_or(DepotError::UnknownSecurity)?;
        if let Some(quantity) = draft.kind.quantity() {
            if quantity.kind != security.quantity_kind {
                return Err(DepotError::QuantityKindMismatch);
            }
            if !quantity.value.is_positive() {
                return Err(DepotError::QuantityNotPositive);
            }
        }
        let in_currency = |amount: Option<Money>, may_be_negative: bool| match amount {
            Some(amount) if amount.currency() != currency => Err(DepotError::CurrencyMismatch),
            Some(amount) if amount.is_negative() && !may_be_negative => Err(DepotError::NegativeAmount),
            _ => Ok(()),
        };
        match &draft.kind {
            EntryKind::Buy(trade) | EntryKind::Sell(trade) => {
                if trade.price.is_some_and(|price| !price.fits(security.quantity_kind) || price.value.is_negative()) {
                    return Err(DepotError::InvalidPrice);
                }
                in_currency(trade.settlement, false)?;
                in_currency(trade.fees, false)?;
                in_currency(trade.taxes, true)?;
            }
            EntryKind::TransferIn { cost, .. } => in_currency(*cost, false)?,
            EntryKind::TransferOut { .. } => {}
            EntryKind::Split { new, old } => {
                if *new == 0 || *old == 0 || new == old || security.quantity_kind != QuantityKind::Units {
                    return Err(DepotError::InvalidSplit);
                }
            }
        }
        if draft.settlement_date.is_some_and(|settled| settled < draft.date) {
            return Err(DepotError::SettlementBeforeTrade);
        }
        if let PaymentLink::Chosen(payment) = draft.payment {
            self.transaction(payment).ok_or(DepotError::UnknownTransaction)?;
            let taken = self
                .security_entries
                .iter()
                .any(|entry| Some(entry.id) != replaced && entry.payment == PaymentLink::Chosen(payment));
            if taken {
                return Err(DepotError::PaymentTaken);
            }
        }
        self.check_payment_direction(&draft.kind, draft.payment)?;
        checked_note(draft.note.as_deref())
    }

    /// The link a draft's `payment` stores for the entry `current` (`None`
    /// for a new one): what automatic matching found stays only on the
    /// entry it found it for.
    fn kept_payment(&self, payment: PaymentLink, current: Option<&SecurityEntry>) -> PaymentLink {
        match payment {
            PaymentLink::Matched(_) if current.map(|entry| entry.payment) != Some(payment) => PaymentLink::Open,
            other => other,
        }
    }

    /// Takes the transaction the user chose in `payment` away from any
    /// other entry automatic matching linked it to: a transaction pays for
    /// one entry.
    fn release_payment(&mut self, payment: PaymentLink, entry_id: u64) {
        let PaymentLink::Chosen(transaction) = payment else { return };
        for entry in &mut self.security_entries {
            if entry.id != entry_id && entry.payment == PaymentLink::Matched(transaction) {
                entry.payment = PaymentLink::Open;
            }
        }
    }

    /// Refuses a change of the depot's entries — `changed` added or in
    /// place of `replaced`, or `replaced` removed — after which its
    /// holdings couldn't be computed.
    fn check_holdings(
        &self,
        account_id: u64,
        changed: Option<&SecurityEntry>,
        replaced: Option<u64>,
    ) -> Result<(), DepotError> {
        let entries: Vec<&SecurityEntry> =
            self.security_entries(account_id).filter(|entry| Some(entry.id) != replaced).chain(changed).collect();
        ledger::holdings(&ledger::counted_in_order(entries.iter().copied()), None).map_err(|error| match error {
            DecimalError::Inexact => DepotError::InexactSplit,
            DecimalError::OutOfRange | DecimalError::Invalid => DepotError::HoldingsUncomputable,
        })?;
        // A split must also divide each purchase exactly, which the sum
        // alone doesn't show (0.1 and 0.2 split 1:3).
        let currency = self.depot_account(account_id)?.currency();
        let touched: BTreeSet<u64> = changed
            .map(|entry| entry.security_id)
            .into_iter()
            .chain(replaced.and_then(|id| self.security_entry(id)).map(|entry| entry.security_id))
            .collect();
        for security_id in touched {
            calc::fifo(entries.iter().copied(), security_id, currency).map_err(|error| match error {
                CalcError::InexactSplit => DepotError::InexactSplit,
                CalcError::Overflow | CalcError::InvalidQuantity => DepotError::HoldingsUncomputable,
            })?;
        }
        Ok(())
    }

    /// The snapshots of the depot `account_id`, oldest first.
    pub fn depot_snapshots(&self, account_id: u64) -> Vec<&DepotSnapshot> {
        let mut snapshots: Vec<&DepotSnapshot> =
            self.depot_snapshots.iter().filter(|snapshot| snapshot.account_id == account_id).collect();
        snapshots.sort_by_key(|snapshot| snapshot.as_of);
        snapshots
    }

    /// The depot's valuation: its newest snapshot with a total, if the
    /// account is a depot.
    pub fn depot_valuation(&self, account_id: u64) -> Option<&DepotSnapshot> {
        self.depot_account(account_id).ok()?;
        self.depot_snapshots
            .iter()
            .filter(|snapshot| snapshot.account_id == account_id && snapshot.total.is_some())
            .max_by_key(|snapshot| snapshot.as_of)
    }

    /// Records the prices the user entered for the depot `account_id` on
    /// `as_of` (replacing a snapshot of that day). The quantities are what
    /// the depot's entries add up to on that day; a held security without
    /// a price here keeps the newest earlier one (with its date). Each
    /// position is worth quantity × price, rounded to the cent, where the
    /// price is in the depot's currency; the total is known if every held
    /// position's value is. Refused for a day the history wouldn't keep
    /// ([`DepotError::SnapshotNotKept`]): the prices would be gone at once.
    pub fn record_manual_snapshot(
        &mut self,
        account_id: u64,
        as_of: Date,
        prices: &[(u64, SecurityPrice)],
    ) -> Result<(), DepotError> {
        let mut seen = HashSet::new();
        for (security_id, price) in prices {
            let security = self.security(*security_id).ok_or(DepotError::UnknownSecurity)?;
            if !price.fits(security.quantity_kind) || price.value.is_negative() {
                return Err(DepotError::InvalidPrice);
            }
            if !seen.insert(*security_id) {
                return Err(DepotError::DuplicatePosition);
            }
        }
        self.depot_account(account_id)?;
        if !self.snapshot_day_kept(account_id, as_of) {
            return Err(DepotError::SnapshotNotKept);
        }
        let positions = prices
            .iter()
            .filter_map(|(security_id, price)| {
                let kind = self.security(*security_id)?.quantity_kind;
                Some(SnapshotPosition {
                    security_id: *security_id,
                    // Filled in from the entries by `add_depot_snapshot`.
                    quantity: Quantity { kind, value: Decimal::ZERO },
                    price: Some(*price),
                    price_date: None,
                    value: None,
                    bank_cost_price: None,
                    bank_purchase_date: None,
                    extras: BankExtras::default(),
                })
            })
            .collect();
        self.add_depot_snapshot(DepotSnapshot {
            account_id,
            as_of,
            as_of_minutes: None,
            source: SnapshotSource::Manual,
            total: None,
            incomplete: false,
            positions,
            extras: BankExtras::default(),
        })
    }

    /// Adds `snapshot` to its depot, replacing one of the same day, thins
    /// the depot's history (see [`retention`]), revalues its manual
    /// snapshots and makes its valuation the account's balance.
    pub(crate) fn add_depot_snapshot(&mut self, snapshot: DepotSnapshot) -> Result<(), DepotError> {
        let account_id = snapshot.account_id;
        self.depot_account(account_id)?;
        if snapshot.positions.len() > MAX_SNAPSHOT_POSITIONS {
            return Err(DepotError::TooManyPositions);
        }
        let mut securities = HashSet::new();
        for position in &snapshot.positions {
            self.security(position.security_id).ok_or(DepotError::UnknownSecurity)?;
            if !securities.insert(position.security_id) {
                return Err(DepotError::DuplicatePosition);
            }
        }
        let as_of = snapshot.as_of;
        self.depot_snapshots.retain(|other| other.account_id != account_id || other.as_of != as_of);
        self.depot_snapshots.push(snapshot);
        self.depot_snapshots.sort_by_key(|snapshot| (snapshot.account_id, snapshot.as_of));
        self.thin_depot_snapshots(account_id);
        self.revalue_manual_snapshots(account_id);
        Ok(())
    }

    /// Whether a snapshot of the depot `account_id` on `as_of` (replacing
    /// one of that day) would survive [`retention`].
    fn snapshot_day_kept(&self, account_id: u64, as_of: Date) -> bool {
        let mut dates: Vec<Date> = self
            .depot_snapshots
            .iter()
            .filter(|snapshot| snapshot.account_id == account_id && snapshot.as_of != as_of)
            .map(|snapshot| snapshot.as_of)
            .chain([as_of])
            .collect();
        dates.sort_unstable();
        dates.dedup();
        let kept = retention::kept(&dates);
        dates.binary_search(&as_of).ok().and_then(|index| kept.get(index).copied()).unwrap_or(false)
    }

    /// Applies [`retention`] to the snapshots of `account_id` (one per
    /// day; should a file hold several, the last of a day is kept). A bank's
    /// first statement stays: what the depot held when it was set up tells
    /// for good which purchases are missing ([`confirmed`]).
    fn thin_depot_snapshots(&mut self, account_id: u64) {
        let mut order: Vec<usize> = (0..self.depot_snapshots.len())
            .filter(|&index| self.depot_snapshots[index].account_id == account_id)
            .collect();
        order.sort_by_key(|&index| self.depot_snapshots[index].as_of);
        let dates: Vec<Date> = order.iter().map(|&index| self.depot_snapshots[index].as_of).collect();
        let first_of_bank =
            order.iter().copied().find(|&index| self.depot_snapshots[index].source == SnapshotSource::Bank);
        let dropped: HashSet<usize> = order
            .iter()
            .zip(retention::kept(&dates))
            .filter(|(index, keep)| !keep && Some(**index) != first_of_bank)
            .map(|(&index, _)| index)
            .collect();
        if !dropped.is_empty() {
            let mut index = 0;
            self.depot_snapshots.retain(|_| {
                index += 1;
                !dropped.contains(&(index - 1))
            });
        }
    }

    /// Re-derives the quantities, values and totals of the manual
    /// snapshots of `account_id` from its entries and prices, oldest first
    /// (a missing price is carried forward from an earlier snapshot, or
    /// kept as carried before if the snapshot it came from was thinned
    /// away), and then the account's balance from its valuation.
    fn revalue_manual_snapshots(&mut self, account_id: u64) {
        let Ok(account) = self.depot_account(account_id) else {
            return;
        };
        let currency = account.currency();
        let kinds: BTreeMap<u64, QuantityKind> =
            self.securities.iter().map(|security| (security.id, security.quantity_kind)).collect();
        let entries = ledger::counted_in_order(self.security_entries(account_id));
        let mut order: Vec<usize> = (0..self.depot_snapshots.len())
            .filter(|&index| self.depot_snapshots[index].account_id == account_id)
            .collect();
        order.sort_by_key(|&index| self.depot_snapshots[index].as_of);
        let days: HashSet<Date> = order.iter().map(|&index| self.depot_snapshots[index].as_of).collect();

        let mut revalued = Vec::new();
        let mut holdings = ledger::Holdings::new();
        // Securities whose quantity can't be computed from here on.
        let mut uncomputable = BTreeSet::new();
        let mut next_entry = entries.iter().peekable();
        let mut last_prices: BTreeMap<u64, (SecurityPrice, Date)> = BTreeMap::new();
        for index in order {
            let snapshot = &self.depot_snapshots[index];
            while let Some(entry) = next_entry.next_if(|entry| entry.date <= snapshot.as_of) {
                if ledger::apply(&mut holdings, entry).is_err() {
                    uncomputable.insert(entry.security_id);
                }
            }
            let as_of = snapshot.as_of;
            if snapshot.source == SnapshotSource::Manual {
                let prices = PriceHistory { last: &last_prices, days: &days };
                let (positions, total) = manual_positions(snapshot, &holdings, &uncomputable, prices, &kinds, currency);
                for position in &positions {
                    if let Some(price) = position.price {
                        remember_price(
                            &mut last_prices,
                            position.security_id,
                            price,
                            position.price_date.unwrap_or(as_of),
                        );
                    }
                }
                revalued.push((index, (positions, total)));
            } else {
                for position in &snapshot.positions {
                    if let (Some(price), None) = (position.price, position.price_date) {
                        last_prices.insert(position.security_id, (price, as_of));
                    }
                }
            }
        }
        for (index, (positions, total)) in revalued {
            let snapshot = &mut self.depot_snapshots[index];
            snapshot.positions = positions;
            snapshot.total = total;
        }
        self.refresh_depot_balance(account_id);
    }

    /// Makes the depot's valuation its balance, if it is in the account's
    /// currency.
    fn refresh_depot_balance(&mut self, account_id: u64) {
        let Some((total, as_of)) = self.depot_valuation(account_id).and_then(|v| Some((v.total?, v.as_of))) else {
            return;
        };
        if let Some(account) = self.account_mut(account_id) {
            if account.currency() == total.currency() {
                account.balance = total;
                account.balance_date = Some(as_of);
                account.available_balance = None;
            }
        }
    }

    /// What the account `account` is worth now: a depot's valuation (in
    /// whatever currency the bank gave it), else its balance.
    pub(crate) fn current_value(&self, account: &Account) -> Money {
        if account.account_type == AccountType::Depot {
            if let Some(total) = self.depot_valuation(account.id).and_then(|valuation| valuation.total) {
                return total;
            }
        }
        account.balance
    }

    /// Removes the depot data of the account `account_id`, which is being
    /// removed together with the transactions `removed`: its entries,
    /// snapshots and settings, the securities only it used, and every link
    /// to it or to those transactions.
    pub(crate) fn remove_depot_data_of(&mut self, account_id: u64, removed: &HashSet<u64>) {
        let used_before: BTreeSet<u64> = self
            .security_entries(account_id)
            .map(|entry| entry.security_id)
            .chain(
                self.depot_snapshots
                    .iter()
                    .filter(|snapshot| snapshot.account_id == account_id)
                    .flat_map(|snapshot| snapshot.positions.iter().map(|position| position.security_id)),
            )
            .collect();
        self.security_entries.retain(|entry| entry.account_id != account_id);
        self.depot_snapshots.retain(|snapshot| snapshot.account_id != account_id);
        self.depot_settings.retain(|settings| settings.account_id != account_id);
        self.unlink_depot_payments(|id| removed.contains(&id));
        let orphaned: Vec<u64> = used_before.into_iter().filter(|&id| !self.security_in_use(id)).collect();
        self.securities.retain(|security| !orphaned.contains(&security.id));
    }

    /// Drops every link from depot entries and dividends to the
    /// transactions `removed` says are gone, and what the user rejected of
    /// them.
    pub(crate) fn unlink_depot_payments(&mut self, removed: impl Fn(u64) -> bool) {
        for entry in &mut self.security_entries {
            if entry.payment.transaction().is_some_and(&removed) {
                entry.payment = PaymentLink::Open;
            }
        }
        for settings in &mut self.depot_settings {
            settings.dividends.retain(|dividend| !removed(dividend.transaction_id));
            settings.rejected_payments.retain(|&id| !removed(id));
        }
    }

    /// Moves every link to and decision about the transaction `old` to
    /// `new`, which takes its place (a booking succeeding a pending entry).
    pub(crate) fn move_depot_payment(&mut self, old: u64, new: u64) {
        for entry in &mut self.security_entries {
            if entry.payment.transaction() == Some(old) {
                entry.payment = entry.payment.moved_to(new);
            }
        }
        for settings in &mut self.depot_settings {
            for dividend in &mut settings.dividends {
                if dividend.transaction_id == old {
                    dividend.transaction_id = new;
                }
            }
            for rejected in &mut settings.rejected_payments {
                if *rejected == old {
                    *rejected = new;
                }
            }
        }
    }

    /// Whether the user linked the transaction `id` to an entry or rejected
    /// it as a depot's payment.
    pub(crate) fn has_depot_decision(&self, id: u64) -> bool {
        self.security_entries.iter().any(|entry| entry.payment == PaymentLink::Chosen(id))
            || self.depot_settings.iter().any(|settings| settings.rejected_payments.contains(&id))
    }
}

/// Whether `draft` keeps what of the bank entry `current` is locked: its
/// security, kind, dates and quantity, a split's ratio and a settlement
/// the bank reported.
fn bank_fields_kept(current: &SecurityEntry, draft: &EntryDraft) -> bool {
    let kind_kept = match (&current.kind, &draft.kind) {
        (EntryKind::Buy(old), EntryKind::Buy(new)) | (EntryKind::Sell(old), EntryKind::Sell(new)) => {
            old.quantity == new.quantity && (old.settlement.is_none() || old.settlement == new.settlement)
        }
        (EntryKind::TransferIn { quantity: old, .. }, EntryKind::TransferIn { quantity: new, .. })
        | (EntryKind::TransferOut { quantity: old }, EntryKind::TransferOut { quantity: new }) => old == new,
        (EntryKind::Split { .. }, EntryKind::Split { .. }) => current.kind == draft.kind,
        _ => false,
    };
    kind_kept
        && current.security_id == draft.security_id
        && current.date == draft.date
        && current.settlement_date == draft.settlement_date
}

/// A note trimmed, `None` if empty; refused if too long or holding control
/// characters other than line breaks and tabs.
fn checked_note(note: Option<&str>) -> Result<Option<String>, DepotError> {
    let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) else {
        return Ok(None);
    };
    if note.chars().count() > MAX_ENTRY_NOTE_CHARS {
        return Err(DepotError::NoteTooLong);
    }
    if note.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(DepotError::NoteInvalid);
    }
    Ok(Some(note.to_string()))
}

/// The prices a manual snapshot may carry forward.
#[derive(Clone, Copy)]
struct PriceHistory<'a> {
    /// The newest earlier price of each security, with its day.
    last: &'a BTreeMap<u64, (SecurityPrice, Date)>,
    /// The days of the depot's snapshots: a carried price whose day isn't
    /// among them came from a snapshot thinned away since.
    days: &'a HashSet<Date>,
}

impl PriceHistory<'_> {
    /// The price `snapshot` carries for `security_id`: the newer of the
    /// newest earlier one and the one it carried before, where the
    /// snapshot that one came from is gone.
    fn carried(&self, snapshot: &DepotSnapshot, security_id: u64) -> Option<(SecurityPrice, Date)> {
        let kept = snapshot
            .positions
            .iter()
            .find(|position| position.security_id == security_id)
            .and_then(|position| Some((position.price?, position.price_date?)))
            .filter(|(_, day)| !self.days.contains(day));
        match (self.last.get(&security_id).copied(), kept) {
            (Some(last), Some(kept)) if kept.1 > last.1 => Some(kept),
            (Some(last), _) => Some(last),
            (None, kept) => kept,
        }
    }
}

/// Remembers `price` of `day` as the newest price of `security_id` unless
/// a newer one is known.
fn remember_price(
    prices: &mut BTreeMap<u64, (SecurityPrice, Date)>,
    security_id: u64,
    price: SecurityPrice,
    day: Date,
) {
    if prices.get(&security_id).is_none_or(|(_, known)| *known <= day) {
        prices.insert(security_id, (price, day));
    }
}

/// The positions and total of the manual `snapshot`, given the `holdings`
/// on its day and the `prices` it may carry: every security held (or not
/// computable) and every one the user priced, by id.
fn manual_positions(
    snapshot: &DepotSnapshot,
    holdings: &ledger::Holdings,
    uncomputable: &BTreeSet<u64>,
    prices: PriceHistory<'_>,
    kinds: &BTreeMap<u64, QuantityKind>,
    currency: Currency,
) -> (Vec<SnapshotPosition>, Option<Money>) {
    let own_prices: BTreeMap<u64, SecurityPrice> = snapshot
        .positions
        .iter()
        .filter(|position| position.price_date.is_none())
        .filter_map(|position| Some((position.security_id, position.price?)))
        .collect();
    let securities: BTreeSet<u64> = holdings
        .iter()
        .filter(|(id, quantity)| !quantity.is_zero() && !uncomputable.contains(id))
        .map(|(id, _)| *id)
        .chain(own_prices.keys().copied())
        .collect();

    let mut positions = Vec::with_capacity(securities.len());
    let mut total = Some(Money::zero(currency));
    if !uncomputable.is_empty() {
        total = None;
    }
    for security_id in securities {
        let Some(&kind) = kinds.get(&security_id) else {
            continue;
        };
        let quantity = Quantity { kind, value: holdings.get(&security_id).copied().unwrap_or(Decimal::ZERO) };
        let (price, price_date) = match own_prices.get(&security_id) {
            Some(price) => (Some(*price), None),
            None => match prices.carried(snapshot, security_id) {
                Some((price, date)) => (Some(price), (date != snapshot.as_of).then_some(date)),
                None => (None, None),
            },
        };
        let value = if quantity.value.is_zero() {
            Some(Money::zero(currency))
        } else {
            price.and_then(|price| quantity.value_at(&price, currency).ok().flatten())
        };
        total = match (total, value) {
            (Some(total), Some(value)) => total.checked_add(value).ok(),
            _ => None,
        };
        positions.push(SnapshotPosition {
            security_id,
            quantity,
            price,
            price_date,
            value,
            bank_cost_price: None,
            bank_purchase_date: None,
            extras: BankExtras::default(),
        });
    }
    (positions, total)
}
