/* depot/model.rs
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

// The persisted types of securities accounts (depots): the securities,
// each depot's settings, its holdings over time (snapshots) and its
// movements (entries).
//
// **Every type in this file is part of the on-disk format**, exactly like
// those in `crate::model` (see its header): postcard is positional, so
// adding, removing, reordering or retyping a field or enum variant makes
// existing files undecodable. The format guard in `storage` covers every
// type and variant here through `schema::tests::sample_database`.
//
// Values are changed only through the validating `Database` mutators in
// `crate::depot`; everything reading them still copes with anything a file
// may hold (dangling ids, unsorted snapshots), because decoding doesn't
// validate.

use serde::{Deserialize, Serialize};

use crate::{BankExtras, Currency, Date, Isin, Money, Quantity, QuantityKind, SecurityPrice, Wkn};

/// A security (share, fund, bond) held in any of the user's depots. Shared
/// by every depot; unique per database by ISIN, by WKN, and (for those with
/// neither) by normalised name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Security {
    pub id: u64,
    pub isin: Option<Isin>,
    pub wkn: Option<Wkn>,
    /// The bank's or the user's name for it.
    pub name: String,
    /// The currency it is traded in, where known (informative only:
    /// values are never converted).
    pub currency: Option<Currency>,
    /// Whether it is held in units or as a nominal amount; every quantity
    /// of it has this kind.
    pub quantity_kind: QuantityKind,
    /// What kind of security it is, for grouping it in reports.
    pub kind: SecurityKind,
    /// Who decided `kind`: a choice of the user's is never replaced.
    pub kind_source: KindSource,
    /// The bank's own code for the type of security, if it gave one (in a
    /// statement of holdings, the "Wertpapierart" of the WM data service),
    /// kept as reported; it isn't mapped to `kind`.
    pub bank_type_code: Option<String>,
    /// What else the bank said about it (maturity, interest rate, the terms
    /// of a contract, …).
    pub extras: BankExtras,
}

/// What kind of security a [`Security`] is.
///
/// Part of the on-disk format: new kinds are only ever appended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SecurityKind {
    /// Not known (yet).
    #[default]
    Unknown,
    /// A share of a company.
    Stock,
    /// An exchange-traded fund.
    Etf,
    /// An actively managed (mutual) fund.
    Fund,
    /// A bond or other debt security.
    Bond,
    /// A certificate (structured product).
    Certificate,
    /// A warrant, option or other leverage product.
    Warrant,
    /// An exchange-traded commodity or note (ETC, ETN).
    Etc,
    /// Anything else.
    Other,
}

/// Who decided a [`Security`]'s kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KindSource {
    /// Guessed from its name (see `depot::guess_kind`); guessed again when
    /// the name changes.
    Guessed,
    /// Reported by the bank.
    Bank,
    /// Chosen by the user; never replaced by a guess or a sync.
    User,
}

/// The settings of one depot account; at most one per account (none means
/// the defaults: no dividends attributed, no payments rejected). Its
/// clearing account is the account's reference account
/// (`crate::Account::reference_account_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepotSettings {
    pub account_id: u64,
    /// Dividend payments (cash transactions) attributed to a security, for
    /// display; they stay income on their cash account. Found by automatic
    /// matching (`depot::cash`), which replaces them whenever it runs.
    pub dividends: Vec<DividendLink>,
    /// Transactions the user said pay for nothing in this depot (a
    /// suggestion answered "No"): never linked or suggested again.
    pub rejected_payments: Vec<u64>,
}

/// A dividend payment attributed to a security (see [`DepotSettings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DividendLink {
    pub transaction_id: u64,
    pub security_id: u64,
}

/// Where a [`DepotSnapshot`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotSource {
    /// A statement of holdings from the bank.
    Bank,
    /// Prices the user entered; the quantities come from the depot's
    /// entries (see `crate::depot`).
    Manual,
}

/// A depot's holdings on one day. The newest one is the depot's current
/// holdings; older ones are its history (thinned, see `depot::retention`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepotSnapshot {
    pub account_id: u64,
    pub as_of: Date,
    /// The time of day of `as_of` in minutes after midnight, if the bank
    /// said.
    pub as_of_minutes: Option<u16>,
    pub source: SnapshotSource,
    /// The total value: the bank's, or the sum of the positions' values;
    /// `None` when it isn't known.
    pub total: Option<Money>,
    /// The bank's statement didn't arrive complete.
    pub incomplete: bool,
    pub positions: Vec<SnapshotPosition>,
    /// What else the bank said in the statement of holdings (positions not
    /// counted, its number, …).
    pub extras: BankExtras,
}

/// One security in a [`DepotSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPosition {
    pub security_id: u64,
    pub quantity: Quantity,
    pub price: Option<SecurityPrice>,
    /// The day of `price`, only where it differs from the snapshot's
    /// `as_of`.
    pub price_date: Option<Date>,
    /// The position's value in the depot account's currency, where known.
    pub value: Option<Money>,
    /// The bank's average purchase price, if it reported one.
    pub bank_cost_price: Option<SecurityPrice>,
    /// The day the bank says the position was bought, if it reported one
    /// (for an estimated entry of what the entries don't explain).
    pub bank_purchase_date: Option<Date>,
    /// What else the bank said about it (accrued interest, what is blocked,
    /// where the price is from, …).
    pub extras: BankExtras,
}

/// A movement of a security in a depot: a purchase, sale, transfer or
/// split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityEntry {
    pub id: u64,
    /// The depot account.
    pub account_id: u64,
    pub security_id: u64,
    /// The trade date.
    pub date: Date,
    pub settlement_date: Option<Date>,
    pub kind: EntryKind,
    /// The cash transaction that paid for it or received its proceeds.
    pub payment: PaymentLink,
    pub source: EntrySource,
    pub state: EntryState,
    /// The user's note, or for a bank movement the bank's narrative.
    pub note: Option<String>,
    /// What else the bank said about it (accrued interest, the settlement in
    /// another currency, …).
    pub extras: BankExtras,
}

/// How a [`SecurityEntry`] is linked to the cash transaction that paid for
/// it or received its proceeds. A transaction is linked to at most one
/// entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PaymentLink {
    /// Not linked: automatic matching may link one.
    #[default]
    Open,
    /// Linked by automatic matching, which drops or replaces the link as
    /// soon as it no longer fits.
    Matched(u64),
    /// Linked by the user: automatic matching never changes it.
    Chosen(u64),
    /// The user removed the link: automatic matching leaves the entry
    /// without one.
    Removed,
}

impl PaymentLink {
    /// The linked transaction, if any.
    pub fn transaction(self) -> Option<u64> {
        match self {
            PaymentLink::Matched(id) | PaymentLink::Chosen(id) => Some(id),
            PaymentLink::Open | PaymentLink::Removed => None,
        }
    }

    /// Whether automatic matching decides it (the user didn't).
    pub fn is_automatic(self) -> bool {
        matches!(self, PaymentLink::Open | PaymentLink::Matched(_))
    }

    /// The same kind of link, to `transaction` instead.
    pub(crate) fn moved_to(self, transaction: u64) -> PaymentLink {
        match self {
            PaymentLink::Matched(_) => PaymentLink::Matched(transaction),
            PaymentLink::Chosen(_) => PaymentLink::Chosen(transaction),
            other => other,
        }
    }
}

/// What a [`SecurityEntry`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Buy(Trade),
    Sell(Trade),
    /// Received without a purchase (e.g. from another depot); `cost` is
    /// what it cost originally, if known.
    TransferIn {
        quantity: Quantity,
        cost: Option<Money>,
    },
    /// Delivered without a sale.
    TransferOut {
        quantity: Quantity,
    },
    /// A stock split: `old` units became `new` units.
    Split {
        new: u32,
        old: u32,
    },
}

/// A purchase or sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trade {
    pub quantity: Quantity,
    pub price: Option<SecurityPrice>,
    /// The cash that moved: paid for a purchase (fees included), received
    /// for a sale (after fees and taxes). The one authoritative amount.
    pub settlement: Option<Money>,
    pub fees: Option<Money>,
    /// Taxes withheld on a sale (negative: refunded).
    pub taxes: Option<Money>,
}

/// Where a [`SecurityEntry`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntrySource {
    /// Entered by the user.
    Manual,
    /// A movement the bank reported: `key` identifies its content (a keyed
    /// hash), `occurrence` counts identical ones in one statement.
    Bank { key: [u8; 16], occurrence: u32 },
}

/// Whether a [`SecurityEntry`] counts towards the depot's holdings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryState {
    Counted,
    /// The user chose not to count it (a bank entry can't be deleted:
    /// it would come back).
    Excluded,
    /// The bank reversed it.
    Reversed,
}

impl EntryKind {
    /// The quantity it moves, if it moves one (a split doesn't).
    pub fn quantity(&self) -> Option<&Quantity> {
        match self {
            EntryKind::Buy(trade) | EntryKind::Sell(trade) => Some(&trade.quantity),
            EntryKind::TransferIn { quantity, .. } | EntryKind::TransferOut { quantity } => Some(quantity),
            EntryKind::Split { .. } => None,
        }
    }
}
