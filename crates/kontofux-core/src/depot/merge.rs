/* depot/merge.rs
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

//! What a bank sync reports about a depot, and how it joins the depot's
//! data (applied by `Database::apply_sync_batch`).
//!
//! - **Securities** are found by ISIN, by WKN, or (where the bank gives
//!   neither, or no security has them) by a unique name among those
//!   without either; else added. A stored name and a kind the user chose
//!   stay; missing identifiers are filled in.
//! - **Holdings** become a bank snapshot of the depot (see `crate::depot`
//!   for retention and the balance).
//! - **Movements** become entries keyed by their content
//!   ([`movement_key`]) and an occurrence index counting identical ones
//!   within one statement, so a statement read again never duplicates
//!   one. A stored bank entry keeps what the user changed on it, including
//!   "don't count" (`Excluded`). A reversal marks the entry it reverses
//!   `Reversed`; one whose original isn't stored (yet) is stored as that
//!   movement, already reversed, so the original stays away when it
//!   arrives later. (It is never counted: counting it would count a
//!   movement the bank took back.)
//! - **Manual entries meet bank entries.** A new bank entry that matches
//!   exactly one counted manual entry, which matches no other new bank
//!   entry, takes its place (and id): the user's fees, taxes, note,
//!   payment, and a price or settlement the bank didn't report move over.
//!   Ambiguous matches keep both ([`possible_duplicates`]).
//! - **What the bank says beyond the fields** (`extras`) is kept with the
//!   snapshot, the position, the security or the entry it is about; what an
//!   entry has no field for (cash in another currency, the reason of a
//!   transfer) joins it. An entry the bank sends again learns what it lacks,
//!   its own values stay.
//! - **What doesn't count** is kept as records of its statement
//!   (`depot/uncounted.rs`), and so is the movement that reverses an entry.
//!
//! Bank data is untrusted: what doesn't fit (no positive quantity, a
//! quantity kind that differs from the security's, no date, no usable
//! name, beyond the limits) doesn't count, texts are cleaned and
//! capped. Merging runs on the main thread, so it never scans all stored
//! securities or entries per item the bank sent (`SecurityIndex`), and a
//! merge that would make the holdings uncomputable is undone completely.

use std::collections::{HashMap, HashSet};

use blake2::{Blake2s256, Digest};

use super::uncounted::{kind_number, with_market_values, Uncounted};
use super::{
    calc, guess_kind, ledger, DepotSnapshot, EntryKind, EntrySource, EntryState, KindSource, PaymentLink, Security,
    SecurityEntry, SnapshotPosition, SnapshotSource, Trade, MAX_ENTRY_NOTE_CHARS, MAX_SECURITIES, MAX_SECURITY_ENTRIES,
    MAX_SECURITY_NAME_CHARS, MAX_SNAPSHOT_POSITIONS,
};
use crate::database::next_free_id;
use crate::extras::{keys, ExactAmount, Moment, Record};
use crate::reports::normalize_text;
use crate::{
    AccountType, BalanceUpdate, BankExtras, BankStatement, Currency, Database, Date, Isin, Money, PriceUnit, Quantity,
    QuantityKind, SecurityPrice, Wkn,
};

/// Longest bank code for a type of security kept, in characters.
pub const MAX_BANK_TYPE_CODE_CHARS: usize = 35;
/// Most days a manual entry's trade date may lie from a bank entry's for
/// the bank entry to take its place.
pub const ABSORB_MAX_DAYS: i64 = 3;

/// A security as the bank describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncSecurity {
    pub isin: Option<Isin>,
    pub wkn: Option<Wkn>,
    pub name: String,
    /// The bank's own code for the type of security, if it gave one.
    pub type_code: Option<String>,
    /// What else the bank says about it.
    pub extras: BankExtras,
}

/// A statement of a depot's holdings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncHoldings {
    /// The day it is of, if the bank said (else the day of the fetch).
    pub as_of: Option<Date>,
    pub as_of_minutes: Option<u16>,
    /// The depot's total value, if the bank reported one (in any
    /// currency).
    pub total_value: Option<Money>,
    pub positions: Vec<SyncPosition>,
    /// Whether the bank reported all of it.
    pub complete: bool,
    /// What else the bank says in the statement.
    pub extras: BankExtras,
}

/// One position of [`SyncHoldings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPosition {
    pub security: SyncSecurity,
    pub quantity: Quantity,
    pub price: Option<SecurityPrice>,
    /// The day of the price, if the bank said.
    pub price_date: Option<Date>,
    /// The position's value, in one or more currencies.
    pub market_values: Vec<Money>,
    /// The bank's average purchase price.
    pub cost_price: Option<SecurityPrice>,
    pub purchase_date: Option<Date>,
    /// What else the bank says about it.
    pub extras: BankExtras,
}

/// The movements of a depot the bank reported for a date range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedMovements {
    pub from: Date,
    pub to: Date,
    /// In the bank's order.
    pub entries: Vec<SyncMovement>,
    /// Whether the bank reported everything for the range; only then does
    /// the next sync start after it.
    pub complete: bool,
    /// What the statements they come from say beyond them.
    pub statements: Vec<BankStatement>,
}

/// Whether securities came into the depot or left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovementDirection {
    Receipt,
    Delivery,
}

/// Why securities moved, as the bank tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovementIndicator {
    /// A trade (or a transfer, without an amount).
    Settlement,
    CorporateAction,
    Collateral,
    Lending,
    Other,
}

/// One movement of [`SyncedMovements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncMovement {
    pub security: SyncSecurity,
    pub direction: MovementDirection,
    pub indicator: MovementIndicator,
    pub quantity: Quantity,
    /// The cash that moved, if any (its sign is ignored: `direction` says
    /// which way).
    pub settlement: Option<Money>,
    pub price: Option<SecurityPrice>,
    pub trade_date: Option<Date>,
    pub settlement_date: Option<Date>,
    /// The bank reverses an earlier movement with the same content.
    pub reversal: bool,
    /// The bank's text about it.
    pub narrative: String,
    /// What else the bank says about it.
    pub extras: BankExtras,
}

/// What happened to a statement of holdings in
/// [`Database::apply_sync_batch`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HoldingsUpdate {
    /// None was fetched.
    #[default]
    NotFetched,
    /// It is the depot's snapshot of its day.
    Recorded,
    /// Recorded, but the bank didn't report all of it, or positions had
    /// to be skipped.
    Incomplete,
    /// The account isn't a depot and has transactions, so it wasn't made
    /// one: the depot data was left out.
    NotADepot,
}

/// What merging movements did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MovementOutcome {
    pub(crate) inserted: usize,
    pub(crate) absorbed: usize,
    pub(crate) reversed: usize,
    pub(crate) duplicates: usize,
    pub(crate) skipped: usize,
    /// Of the duplicates, entries that learned something the bank says about
    /// them.
    pub(crate) completed: usize,
}

/// Domain separation tag of [`movement_key`]'s scheme.
const KEY_DOMAIN: &[u8] = b"kontofux depot movement v1\0";

/// The content key of a movement: BLAKE2s-256, truncated to 128 bits, over
/// a length-prefixed, domain-separated encoding of the security's
/// identity (ISIN, else WKN, else the name with whitespace collapsed), the
/// direction and indicator, the quantity (kind and normalised value), the
/// settlement amount as reported (minor units and currency), and the trade
/// and settlement dates. The reversal flag is left out, so a reversal has
/// the key of what it reverses.
///
/// Stored with every bank entry, so this encoding is frozen: any change
/// needs a new scheme (and a migration of the stored keys).
pub fn movement_key(movement: &SyncMovement) -> [u8; 16] {
    let mut hasher = Blake2s256::new();
    hasher.update(KEY_DOMAIN);
    let field = |hasher: &mut Blake2s256, bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    let security = &movement.security;
    let identity = match (&security.isin, &security.wkn) {
        (Some(isin), _) => format!("isin:{isin}"),
        (None, Some(wkn)) => format!("wkn:{wkn}"),
        (None, None) => format!("name:{}", security.name.split_whitespace().collect::<Vec<_>>().join(" ")),
    };
    field(&mut hasher, identity.as_bytes());
    let direction = match movement.direction {
        MovementDirection::Receipt => b'R',
        MovementDirection::Delivery => b'D',
    };
    let indicator = match movement.indicator {
        MovementIndicator::Settlement => b'S',
        MovementIndicator::CorporateAction => b'C',
        MovementIndicator::Collateral => b'K',
        MovementIndicator::Lending => b'L',
        MovementIndicator::Other => b'O',
    };
    field(&mut hasher, &[direction, indicator]);
    let kind = match movement.quantity.kind {
        QuantityKind::Units => "units".to_string(),
        QuantityKind::FaceAmount(currency) => format!("face:{currency}"),
    };
    field(&mut hasher, kind.as_bytes());
    let quantity = movement.quantity.value.normalized();
    field(&mut hasher, &quantity.mantissa().to_le_bytes());
    field(&mut hasher, &[quantity.scale()]);
    match movement.settlement {
        Some(amount) => {
            field(&mut hasher, &amount.minor().to_le_bytes());
            field(&mut hasher, amount.currency().as_str().as_bytes());
        }
        None => field(&mut hasher, b"none"),
    }
    for date in [movement.trade_date, movement.settlement_date] {
        field(&mut hasher, date.map(|date| date.to_string()).unwrap_or_default().as_bytes());
    }
    let hash = hasher.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&hash[..16]);
    key
}

/// Whether the manual entry `manual` and the bank entry `bank` describe the
/// same movement: the same security and kind of movement, the same
/// quantity, trade dates at most [`ABSORB_MAX_DAYS`] apart, and the same
/// settlement amount where both know one.
pub fn same_movement(manual: &SecurityEntry, bank: &SecurityEntry) -> bool {
    let settlements_agree = |a: Option<Money>, b: Option<Money>| a.is_none() || b.is_none() || a == b;
    let kinds_agree = match (&manual.kind, &bank.kind) {
        (EntryKind::Buy(a), EntryKind::Buy(b)) | (EntryKind::Sell(a), EntryKind::Sell(b)) => {
            a.quantity == b.quantity && settlements_agree(a.settlement, b.settlement)
        }
        (EntryKind::TransferIn { quantity: a, .. }, EntryKind::TransferIn { quantity: b, .. })
        | (EntryKind::TransferOut { quantity: a }, EntryKind::TransferOut { quantity: b }) => a == b,
        _ => false,
    };
    kinds_agree && manual.security_id == bank.security_id && manual.date.days_until(bank.date).abs() <= ABSORB_MAX_DAYS
}

/// Pairs of a counted manual entry and a counted bank entry among
/// `entries` that may describe the same movement (see [`same_movement`]):
/// "Two entries may describe the same purchase."
pub fn possible_duplicates(entries: &[&SecurityEntry]) -> Vec<(u64, u64)> {
    let counted = |source_is_bank: bool| {
        entries.iter().filter(move |entry| {
            entry.state == EntryState::Counted && matches!(entry.source, EntrySource::Bank { .. }) == source_is_bank
        })
    };
    let mut pairs = Vec::new();
    for manual in counted(false) {
        for bank in counted(true).filter(|bank| same_movement(manual, bank)) {
            pairs.push((manual.id, bank.id));
        }
    }
    pairs
}

impl Database {
    /// Makes the account `account_id` a depot if it has no transactions
    /// (for a bank account the bank reports as a depot); whether it is one
    /// now that wasn't before.
    pub fn convert_to_depot(&mut self, account_id: u64) -> bool {
        let has_transactions = self.transactions.iter().any(|tx| tx.account_id == account_id);
        match self.account_mut(account_id) {
            Some(account) if account.account_type != AccountType::Depot && !has_transactions => {
                account.account_type = AccountType::Depot;
                account.available_balance = None;
                true
            }
            _ => false,
        }
    }

    /// The pairs of the depot's entries that may describe the same
    /// movement (see [`possible_duplicates`]).
    pub fn possible_duplicate_entries(&self, account_id: u64) -> Vec<(u64, u64)> {
        possible_duplicates(&self.security_entries(account_id).collect::<Vec<_>>())
    }

    /// The id of the security the bank describes, added if it is new
    /// (with the rules of [`Database::add_security`], `index` telling
    /// what is taken); `None` if it can't be stored (no usable name, a name
    /// several stored securities share, too many securities) or is held as
    /// another kind of quantity.
    fn bank_security(
        &mut self,
        index: &mut SecurityIndex,
        bank: &SyncSecurity,
        quantity_kind: QuantityKind,
    ) -> Option<u64> {
        let name = clean_text(&bank.name, MAX_SECURITY_NAME_CHARS, false);
        let type_code = bank.type_code.as_deref().map(|code| clean_text(code, MAX_BANK_TYPE_CODE_CHARS, false));
        let type_code = type_code.filter(|code| !code.is_empty());
        let normalized = normalize_text(&name);
        let Some(id) = index.find(bank, &normalized) else {
            let identified = bank.isin.is_some() || bank.wkn.is_some();
            // Without an identifier, a name stored securities share can't
            // tell them apart; a new one may not share it either.
            if self.securities.len() >= MAX_SECURITIES || (!identified && index.named(&normalized) > 0) {
                return None;
            }
            let fallback = bank.isin.as_ref().map(Isin::to_string).or_else(|| bank.wkn.as_ref().map(Wkn::to_string));
            // Cleaned: no control characters, within the length.
            let name = if name.is_empty() { fallback? } else { name };
            let security = Security {
                id: index.take_id(),
                isin: bank.isin.clone(),
                wkn: bank.wkn.clone(),
                kind: guess_kind(&name),
                name,
                currency: None,
                quantity_kind,
                kind_source: KindSource::Guessed,
                bank_type_code: type_code,
                extras: bank.extras.clone(),
            };
            let id = security.id;
            index.insert(&security, self.securities.len());
            self.securities.push(security);
            self.next_ids.security = index.next_id;
            return Some(id);
        };
        let isin_free = bank.isin.as_ref().is_some_and(|isin| !index.by_isin.contains_key(isin));
        let wkn_free = bank.wkn.as_ref().is_some_and(|wkn| !index.by_wkn.contains_key(wkn));
        let at = *index.at.get(&id)?;
        let security = self.securities.get_mut(at)?;
        if security.quantity_kind != quantity_kind {
            return None;
        }
        let unidentified = security.isin.is_none() && security.wkn.is_none();
        if security.isin.is_none() && isin_free {
            security.isin = bank.isin.clone();
        }
        if security.wkn.is_none() && wkn_free {
            security.wkn = bank.wkn.clone();
        }
        if unidentified && (security.isin.is_some() || security.wkn.is_some()) {
            index.identified(security);
        }
        if type_code.is_some() {
            security.bank_type_code = type_code;
        }
        if !bank.extras.is_empty() {
            // The bank's last word; what it doesn't say (a movement, another
            // depot's bank) stays.
            let mut latest = bank.extras.clone();
            latest.fill_from(&security.extras);
            security.extras = latest;
        }
        if security.kind_source == KindSource::Guessed && security.kind == super::SecurityKind::Unknown {
            security.kind = guess_kind(&name);
        }
        Some(id)
    }

    /// Records the bank's statement of the holdings of the depot
    /// `account_id` as its snapshot of the statement's day (not after
    /// `fetched_on`), and reports what became of it and of the balance.
    pub(crate) fn record_bank_holdings(
        &mut self,
        account_id: u64,
        holdings: SyncHoldings,
        fetched_on: Date,
    ) -> (HoldingsUpdate, BalanceUpdate) {
        let Some(currency) = self.account(account_id).map(|account| account.currency()) else {
            return (HoldingsUpdate::NotADepot, BalanceUpdate::NotReported);
        };
        let as_of = holdings.as_of.filter(|date| *date <= fetched_on).unwrap_or(fetched_on);
        let mut positions: Vec<SnapshotPosition> = Vec::new();
        let mut index: HashMap<u64, usize> = HashMap::new();
        let mut uncounted = Uncounted::default();
        let mut securities = SecurityIndex::new(self);
        for position in &holdings.positions {
            let counted = match self.bank_position(&mut securities, position, as_of, fetched_on, currency) {
                Some(new) => match index.get(&new.security_id) {
                    // Listed twice (e.g. in two places of custody): added up.
                    Some(&at) => merge_position(&mut positions[at], &new).is_some(),
                    None if positions.len() >= MAX_SNAPSHOT_POSITIONS => false,
                    None => {
                        index.insert(new.security_id, positions.len());
                        positions.push(new);
                        true
                    }
                },
                None => false,
            };
            if !counted {
                uncounted.position(position);
            }
        }
        let complete = holdings.complete && uncounted.is_empty();
        let total = holdings.total_value.or_else(|| {
            let mut total = Money::zero(currency);
            for position in &positions {
                total = total.checked_add(position.value?).ok()?;
            }
            complete.then_some(total)
        });
        let snapshot = DepotSnapshot {
            account_id,
            as_of,
            as_of_minutes: holdings.as_of_minutes.filter(|minutes| *minutes < 24 * 60),
            source: SnapshotSource::Bank,
            total,
            incomplete: !complete,
            positions,
            extras: uncounted.added_to(&holdings.extras, keys::UNCOUNTED_POSITIONS),
        };
        if self.add_depot_snapshot(snapshot).is_err() {
            return (HoldingsUpdate::NotADepot, BalanceUpdate::NotReported);
        }
        let update = if complete { HoldingsUpdate::Recorded } else { HoldingsUpdate::Incomplete };
        let balance = match total {
            None => BalanceUpdate::NotReported,
            Some(total) if total.currency() != currency => BalanceUpdate::CurrencyMismatch,
            Some(_) if self.depot_valuation(account_id).is_some_and(|valuation| valuation.as_of != as_of) => {
                BalanceUpdate::Outdated
            }
            Some(_) => BalanceUpdate::Updated,
        };
        (update, balance)
    }

    /// The snapshot position of the bank's `position`, its security found
    /// or added; `None` if it can't be used.
    fn bank_position(
        &mut self,
        securities: &mut SecurityIndex,
        position: &SyncPosition,
        as_of: Date,
        fetched_on: Date,
        currency: Currency,
    ) -> Option<SnapshotPosition> {
        if !position.quantity.value.is_positive() {
            return None;
        }
        let security_id = self.bank_security(securities, &position.security, position.quantity.kind)?;
        let fitting = |price: Option<SecurityPrice>| {
            price.filter(|price| price.fits(position.quantity.kind) && !price.value.is_negative())
        };
        let price = fitting(position.price);
        let value = calc::position_value(&position.market_values, &position.quantity, price.as_ref(), currency);
        let in_field = position.market_values.iter().position(|value| value.currency() == currency);
        let others = position.market_values.iter().enumerate().filter(|(index, _)| Some(*index) != in_field);
        Some(SnapshotPosition {
            security_id,
            quantity: position.quantity,
            price,
            price_date: position.price_date.filter(|date| *date != as_of && *date <= fetched_on),
            value,
            bank_cost_price: fitting(position.cost_price),
            bank_purchase_date: position.purchase_date.filter(|date| *date <= fetched_on),
            extras: with_market_values(&position.extras, others.map(|(_, value)| *value)),
        })
    }

    /// Merges the bank's `movements` into the ledger of the depot
    /// `account_id` (see the module documentation). If the result would
    /// make the holdings uncomputable, nothing of it stays: every entry
    /// changed is restored and everything the bank sent counts as skipped.
    /// Returns what it did, and the movements that are no entries.
    pub(crate) fn merge_security_movements(
        &mut self,
        account_id: u64,
        movements: &[SyncMovement],
    ) -> (MovementOutcome, Uncounted) {
        let mut outcome = MovementOutcome::default();
        let mut uncounted = Uncounted::default();
        let Some(currency) = self.account(account_id).map(|account| account.currency()) else {
            return (outcome, uncounted);
        };
        let securities_before = self.securities.len();
        let next_security_id = self.next_ids.security;
        let mut securities = SecurityIndex::new(self);
        let mut originals = Vec::new();
        let mut reversals = Vec::new();
        // What each original came from, by its entry's key.
        let mut sent: HashMap<([u8; 16], u32), &SyncMovement> = HashMap::new();
        let mut occurrences: HashMap<([u8; 16], bool), u32> = HashMap::new();
        for movement in movements {
            let key = movement_key(movement);
            let count = occurrences.entry((key, movement.reversal)).or_insert(0);
            let occurrence = *count;
            *count = count.saturating_add(1);
            match self.bank_entry(&mut securities, account_id, movement, currency, key, occurrence) {
                Some(entry) if movement.reversal => reversals.push((entry, movement)),
                Some(entry) => {
                    sent.insert((key, occurrence), movement);
                    originals.push(entry);
                }
                None => {
                    outcome.skipped += 1;
                    uncounted.movement(movement);
                }
            }
        }

        // The depot's bank entries by their key, as indices.
        let mut stored: HashMap<([u8; 16], u32), usize> = HashMap::new();
        for (index, entry) in self.security_entries.iter().enumerate() {
            if entry.account_id == account_id && matches!(entry.source, EntrySource::Bank { .. }) {
                stored.entry(bank_key(entry)).or_insert(index);
            }
        }
        let (known, new): (Vec<SecurityEntry>, Vec<SecurityEntry>) =
            originals.into_iter().partition(|entry| stored.contains_key(&bank_key(entry)));
        outcome.duplicates += known.len();

        let mut ids = next_free_id(self.next_ids.security_entry, self.security_entries.iter().map(|entry| entry.id));
        let entries_before = self.security_entries.len();
        let next_entry_id = self.next_ids.security_entry;
        let absorbed = self.absorb_manual_entries(account_id, new);
        for (index, _) in &absorbed.replaced {
            stored.entry(bank_key(&self.security_entries[*index])).or_insert(*index);
        }
        let mut undo = Undo {
            entries: entries_before,
            next_entry_id,
            next_security_id,
            replaced: absorbed.replaced,
            reversed: Vec::new(),
        };
        for entry in absorbed.remaining {
            if self.security_entries.len() >= MAX_SECURITY_ENTRIES {
                outcome.skipped += 1;
                if let Some(movement) = sent.get(&bank_key(&entry)) {
                    uncounted.movement(movement);
                }
                continue;
            }
            stored.entry(bank_key(&entry)).or_insert(self.security_entries.len());
            self.push_bank_entry(entry, &mut ids);
            outcome.inserted += 1;
        }
        outcome.absorbed = undo.replaced.len();

        for (reversal, movement) in reversals {
            let reversed = stored.get(&bank_key(&reversal)).copied();
            if reversed.is_some() || self.security_entries.len() >= MAX_SECURITY_ENTRIES {
                uncounted.movement(movement);
            }
            match reversed {
                Some(index) if self.security_entries[index].state == EntryState::Reversed => outcome.duplicates += 1,
                Some(index) => {
                    undo.reversed.push((index, self.security_entries[index].state));
                    self.security_entries[index].state = EntryState::Reversed;
                    outcome.reversed += 1;
                }
                None if self.security_entries.len() >= MAX_SECURITY_ENTRIES => outcome.skipped += 1,
                None => {
                    stored.insert(bank_key(&reversal), self.security_entries.len());
                    self.push_bank_entry(SecurityEntry { state: EntryState::Reversed, ..reversal }, &mut ids);
                    outcome.reversed += 1;
                }
            }
        }

        // Only absurd quantities make the holdings uncomputable: then
        // nothing of this statement is kept.
        let entries = ledger::counted_in_order(self.security_entries(account_id));
        if ledger::holdings(&entries, None).is_err() {
            self.undo_merge(undo, securities_before);
            outcome.skipped += outcome.inserted + outcome.absorbed + outcome.reversed;
            (outcome.inserted, outcome.absorbed, outcome.reversed) = (0, 0, 0);
            uncounted = Uncounted::default();
            movements.iter().for_each(|movement| uncounted.movement(movement));
        }
        for entry in &known {
            let Some(index) = stored.get(&bank_key(entry)) else { continue };
            if let Some(extras) = completed(&self.security_entries[*index], entry) {
                self.security_entries[*index].extras = extras;
                outcome.completed += 1;
            }
        }
        if outcome != MovementOutcome::default() {
            self.revalue_manual_snapshots(account_id);
        }
        (outcome, uncounted)
    }

    /// Restores the entries as `undo` recorded them before a merge, and
    /// drops the securities from `securities_before` on, which only the
    /// merge's entries used.
    fn undo_merge(&mut self, undo: Undo, securities_before: usize) {
        self.security_entries.truncate(undo.entries);
        for (index, entry) in undo.replaced {
            if let Some(slot) = self.security_entries.get_mut(index) {
                *slot = entry;
            }
        }
        for (index, state) in undo.reversed {
            if let Some(entry) = self.security_entries.get_mut(index) {
                entry.state = state;
            }
        }
        self.next_ids.security_entry = undo.next_entry_id;
        let used: HashSet<u64> = self
            .security_entries
            .iter()
            .map(|entry| entry.security_id)
            .chain(self.depot_snapshots.iter().flat_map(|s| s.positions.iter().map(|p| p.security_id)))
            .chain(self.depot_settings.iter().flat_map(|s| s.dividends.iter().map(|d| d.security_id)))
            .collect();
        let mut index = 0;
        self.securities.retain(|security| {
            index += 1;
            index <= securities_before || used.contains(&security.id)
        });
        if self.securities.len() == securities_before {
            self.next_ids.security = undo.next_security_id;
        }
    }

    /// The bank's `movement` as an entry of the depot (id not yet
    /// allocated: 0); `None` if it can't be used.
    fn bank_entry(
        &mut self,
        securities: &mut SecurityIndex,
        account_id: u64,
        movement: &SyncMovement,
        currency: Currency,
        key: [u8; 16],
        occurrence: u32,
    ) -> Option<SecurityEntry> {
        let quantity = movement.quantity;
        if !quantity.value.is_positive() {
            return None;
        }
        let date = movement.trade_date.or(movement.settlement_date)?;
        let security_id = self.bank_security(securities, &movement.security, quantity.kind)?;
        // No cash moved: a transfer (as payment matching sees it too).
        let amount =
            movement.settlement.and_then(|amount| amount.checked_abs().ok()).filter(|amount| !amount.is_zero());
        let receipt = movement.direction == MovementDirection::Receipt;
        let traded = matches!(movement.indicator, MovementIndicator::Settlement | MovementIndicator::Other);
        let kind = if traded && amount.is_some() {
            let trade = Trade {
                quantity,
                price: movement.price.filter(|price| price.fits(quantity.kind) && !price.value.is_negative()),
                settlement: amount.filter(|amount| amount.currency() == currency),
                fees: None,
                taxes: None,
            };
            if receipt {
                EntryKind::Buy(trade)
            } else {
                EntryKind::Sell(trade)
            }
        } else if receipt {
            EntryKind::TransferIn { quantity, cost: None }
        } else {
            EntryKind::TransferOut { quantity }
        };
        let note = clean_text(&movement.narrative, MAX_ENTRY_NOTE_CHARS, true);
        let settlement_date = movement.settlement_date.filter(|settled| *settled >= date);
        let extras = entry_extras(movement, &kind, settlement_date);
        Some(SecurityEntry {
            id: 0,
            account_id,
            security_id,
            date,
            settlement_date,
            kind,
            payment: PaymentLink::Open,
            source: EntrySource::Bank { key, occurrence },
            state: EntryState::Counted,
            note: (!note.is_empty()).then_some(note),
            extras,
        })
    }

    /// Stores `entry` with the id `next_id` (the counter's next free id,
    /// see `database::next_free_id`), which moves on.
    fn push_bank_entry(&mut self, entry: SecurityEntry, next_id: &mut u64) {
        let id = *next_id;
        *next_id = id.saturating_add(1);
        self.next_ids.security_entry = *next_id;
        self.security_entries.push(SecurityEntry { id, ..entry });
    }

    /// Lets each of the `new` bank entries that matches exactly one counted
    /// manual entry of the depot, which matches no other of them, take its
    /// place; returns the others and the manual entries replaced.
    fn absorb_manual_entries(&mut self, account_id: u64, new: Vec<SecurityEntry>) -> Absorbed {
        let manual: Vec<usize> = (0..self.security_entries.len())
            .filter(|&index| {
                let entry = &self.security_entries[index];
                entry.account_id == account_id
                    && entry.source == EntrySource::Manual
                    && entry.state == EntryState::Counted
            })
            .collect();
        let mut by_security: HashMap<u64, Vec<usize>> = HashMap::new();
        for &index in &manual {
            by_security.entry(self.security_entries[index].security_id).or_default().push(index);
        }
        let candidates: Vec<Vec<usize>> = new
            .iter()
            .map(|bank| {
                by_security.get(&bank.security_id).map_or_else(Vec::new, |indices| {
                    indices
                        .iter()
                        .copied()
                        .filter(|&index| same_movement(&self.security_entries[index], bank))
                        .collect()
                })
            })
            .collect();
        let mut claims: HashMap<usize, usize> = HashMap::new();
        for matches in &candidates {
            for &index in matches {
                *claims.entry(index).or_insert(0) += 1;
            }
        }
        let mut remaining = Vec::new();
        let mut replaced = Vec::new();
        for (bank, matches) in new.into_iter().zip(candidates) {
            match matches.as_slice() {
                [index] if claims.get(index) == Some(&1) => {
                    let manual = &mut self.security_entries[*index];
                    let merged = absorbed(manual, bank);
                    replaced.push((*index, std::mem::replace(manual, merged)));
                }
                _ => remaining.push(bank),
            }
        }
        Absorbed { remaining, replaced }
    }
}

struct Absorbed {
    remaining: Vec<SecurityEntry>,
    /// The manual entries bank entries took the place of: their index and
    /// what they were.
    replaced: Vec<(usize, SecurityEntry)>,
}

/// What a merge changed of the stored entries, to undo it.
struct Undo {
    /// How many entries there were: the merge only appends.
    entries: usize,
    next_entry_id: u64,
    next_security_id: u64,
    replaced: Vec<(usize, SecurityEntry)>,
    /// Entries marked reversed: their index and earlier state.
    reversed: Vec<(usize, EntryState)>,
}

/// The stored securities by identifier and normalised name (the lookups of
/// [`Database::add_security`]'s uniqueness rules), built once per merge and
/// kept up to date by it, so that each of the bank's securities is found or
/// added without scanning them all.
pub(crate) struct SecurityIndex {
    /// The first security with each ISIN.
    by_isin: HashMap<Isin, u64>,
    /// The first security with each WKN.
    by_wkn: HashMap<Wkn, u64>,
    /// The securities with neither, by normalised name.
    by_name: HashMap<String, Vec<u64>>,
    /// Index into `Database::securities` by id.
    at: HashMap<u64, usize>,
    /// The id the next security added gets.
    next_id: u64,
}

impl SecurityIndex {
    pub(crate) fn new(database: &Database) -> Self {
        let mut index = SecurityIndex {
            by_isin: HashMap::new(),
            by_wkn: HashMap::new(),
            by_name: HashMap::new(),
            at: HashMap::new(),
            next_id: next_free_id(database.next_ids.security, database.securities.iter().map(|s| s.id)),
        };
        for (at, security) in database.securities.iter().enumerate() {
            index.insert(security, at);
        }
        index
    }

    fn insert(&mut self, security: &Security, at: usize) {
        self.at.entry(security.id).or_insert(at);
        if let Some(isin) = &security.isin {
            self.by_isin.entry(isin.clone()).or_insert(security.id);
        }
        if let Some(wkn) = &security.wkn {
            self.by_wkn.entry(wkn.clone()).or_insert(security.id);
        }
        if security.isin.is_none() && security.wkn.is_none() {
            let name = normalize_text(&security.name);
            if !name.is_empty() {
                self.by_name.entry(name).or_default().push(security.id);
            }
        }
    }

    /// `security`, found by its name so far, got an identifier.
    fn identified(&mut self, security: &Security) {
        if let Some(named) = self.by_name.get_mut(&normalize_text(&security.name)) {
            named.retain(|id| *id != security.id);
        }
        if let Some(isin) = &security.isin {
            self.by_isin.entry(isin.clone()).or_insert(security.id);
        }
        if let Some(wkn) = &security.wkn {
            self.by_wkn.entry(wkn.clone()).or_insert(security.id);
        }
    }

    /// The stored security the bank describes, its name normalised
    /// `normalized`: by ISIN, by WKN, else the only one of that name
    /// without either.
    fn find(&self, bank: &SyncSecurity, normalized: &str) -> Option<u64> {
        let by_isin = bank.isin.as_ref().and_then(|isin| self.by_isin.get(isin));
        let by_wkn = || bank.wkn.as_ref().and_then(|wkn| self.by_wkn.get(wkn));
        if let Some(&id) = by_isin.or_else(by_wkn) {
            return Some(id);
        }
        match self.by_name.get(normalized).map(Vec::as_slice) {
            Some([only]) => Some(*only),
            _ => None,
        }
    }

    /// How many securities without an identifier have the normalised name.
    fn named(&self, normalized: &str) -> usize {
        self.by_name.get(normalized).map_or(0, Vec::len)
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = id.saturating_add(1);
        id
    }
}

fn bank_key(entry: &SecurityEntry) -> ([u8; 16], u32) {
    match entry.source {
        EntrySource::Bank { key, occurrence } => (key, occurrence),
        EntrySource::Manual => ([0; 16], u32::MAX),
    }
}

/// The bank entry `bank` in place of the manual entry `manual` (with its
/// id): the bank's movement with the user's additions.
fn absorbed(manual: &SecurityEntry, bank: SecurityEntry) -> SecurityEntry {
    let kind = match (&manual.kind, bank.kind) {
        (EntryKind::Buy(user), EntryKind::Buy(trade)) => EntryKind::Buy(with_user_fields(trade, user)),
        (EntryKind::Sell(user), EntryKind::Sell(trade)) => EntryKind::Sell(with_user_fields(trade, user)),
        (EntryKind::TransferIn { cost: user_cost, .. }, EntryKind::TransferIn { quantity, cost }) => {
            EntryKind::TransferIn { quantity, cost: cost.or(*user_cost) }
        }
        (_, kind) => kind,
    };
    let note = manual.note.clone().or_else(|| bank.note.clone());
    let extras = with_bank_note(&bank.extras, &note, &bank.note);
    SecurityEntry { id: manual.id, kind, payment: manual.payment, note, extras, ..bank }
}

/// What the bank says about a movement that becomes an entry of `kind`,
/// settled on `settlement_date`: with what those have no field for.
fn entry_extras(movement: &SyncMovement, kind: &EntryKind, settlement_date: Option<Date>) -> BankExtras {
    let trade = trade_of(kind);
    let settlement = movement.settlement.filter(|amount| !amount.is_zero());
    let mut values = Record::builder();
    values
        .put(keys::MOVEMENT_KIND, kind_number(movement.indicator))
        .put(
            keys::SETTLEMENT,
            settlement.filter(|_| trade.is_none_or(|t| t.settlement.is_none())).and_then(ExactAmount::of),
        )
        .price((keys::PRICE, keys::PRICE_PERCENT), movement.price.filter(|_| trade.is_none_or(|t| t.price.is_none())));
    if settlement_date.is_none() && movement.extras.get(keys::SETTLED_AT).is_none() {
        values.put(keys::SETTLED_AT, movement.settlement_date.map(|date| Moment { date, time: None }));
    }
    let mut extras = movement.extras.edit();
    extras.values(values);
    extras.build()
}

fn trade_of(kind: &EntryKind) -> Option<&Trade> {
    match kind {
        EntryKind::Buy(trade) | EntryKind::Sell(trade) => Some(trade),
        _ => None,
    }
}

/// `extras` with the bank's note, where the entry's `note` is another one.
fn with_bank_note(extras: &BankExtras, note: &Option<String>, bank: &Option<String>) -> BankExtras {
    if bank.is_none() || note == bank {
        return extras.clone();
    }
    let mut extras = extras.edit();
    extras.text(keys::NOTES, bank.as_deref());
    extras.build()
}

/// The extras of `stored` with what it lacks and `again`, the same movement,
/// has; `None` if that is nothing. What the user can change stays as it is:
/// another note of the bank is kept beside it. Not another price: a
/// statement gives the security's price of its own day, which moves from
/// one read to the next (the bank's price beside the user's is kept when
/// the user changes it, [`with_bank_price`]).
fn completed(stored: &SecurityEntry, again: &SecurityEntry) -> Option<BankExtras> {
    let more = with_bank_note(&again.extras, &stored.note, &again.note);
    let mut extras = stored.extras.clone();
    extras.fill_from(&more).then_some(extras)
}

/// The extras of the bank entry `entry` once its type and figures become
/// `kind`: with the price the bank gave beside the entry's where that is
/// another one now, else without.
pub(super) fn with_bank_price(entry: &SecurityEntry, kind: &EntryKind) -> BankExtras {
    let price = |kind| trade_of(kind).and_then(|trade| trade.price);
    let extras = &entry.extras;
    let kept = extras
        .get(keys::PRICE)
        .map(|price| SecurityPrice { value: price.value, unit: PriceUnit::PerUnit(price.currency) });
    let kept = kept.or_else(|| {
        extras.get(keys::PRICE_PERCENT).map(|value| SecurityPrice { value, unit: PriceUnit::PercentOfFace })
    });
    let banks = kept.or(price(&entry.kind));
    let mut edited = extras.edit();
    [keys::PRICE.number(), keys::PRICE_PERCENT.number()].into_iter().for_each(|key| edited.remove(key));
    if banks != price(kind) {
        let mut values = Record::builder();
        values.price((keys::PRICE, keys::PRICE_PERCENT), banks);
        edited.values(values);
    }
    edited.build()
}

fn with_user_fields(bank: Trade, user: &Trade) -> Trade {
    Trade {
        quantity: bank.quantity,
        price: bank.price.or(user.price),
        settlement: bank.settlement.or(user.settlement),
        fees: user.fees,
        taxes: user.taxes,
    }
}

/// `existing` plus another listing `more` of the same security; `None`
/// (unchanged) if the quantities can't be added.
fn merge_position(existing: &mut SnapshotPosition, more: &SnapshotPosition) -> Option<()> {
    let quantity = existing.quantity.value.checked_add(more.quantity.value).ok()?;
    let existing_quantity = existing.quantity;
    existing.quantity.value = quantity;
    existing.value = match (existing.value, more.value) {
        (Some(a), Some(b)) => a.checked_add(b).ok(),
        _ => None,
    };
    existing.price = existing.price.or(more.price);
    existing.bank_cost_price = existing.bank_cost_price.or(more.bank_cost_price);
    existing.bank_purchase_date = existing.bank_purchase_date.or(more.bank_purchase_date);
    existing.extras = merged_extras(existing, existing_quantity, more);
    Some(())
}

/// What is said about a position listed twice: the interest and the values
/// in other currencies added up, the parts of both, else what either says.
fn merged_extras(first: &SnapshotPosition, first_quantity: Quantity, second: &SnapshotPosition) -> BankExtras {
    if first.extras.is_empty() && second.extras.is_empty() {
        return BankExtras::default();
    }
    let lists = [&first.extras, &second.extras];
    let mut merged = first.extras.edit();
    for key in [keys::ACCRUED_INTEREST, keys::MARKET_VALUES] {
        merged.records(key, added_up(lists.iter().flat_map(|extras| extras.records(key))));
    }
    if lists.iter().any(|extras| !extras.records(keys::SUB_BALANCES).is_empty()) {
        let first = parts(&first.extras, &first_quantity);
        merged.records(keys::SUB_BALANCES, first.into_iter().chain(parts(&second.extras, &second.quantity)).collect());
    }
    let mut merged = merged.build();
    merged.fill_from(&second.extras);
    merged
}

/// The amounts of `records`, one per currency.
fn added_up<'a>(records: impl Iterator<Item = &'a Record>) -> Vec<Record> {
    let mut amounts: Vec<ExactAmount> = Vec::new();
    for amount in records.filter_map(|record| record.get(keys::AMOUNT)) {
        match amounts.iter_mut().find(|sum| sum.currency == amount.currency) {
            Some(sum) => match sum.value.checked_add(amount.value) {
                Ok(value) => sum.value = value,
                Err(_) => amounts.push(amount),
            },
            None => amounts.push(amount),
        }
    }
    let record = |amount| {
        let mut record = Record::builder();
        record.put(keys::AMOUNT, amount);
        record.build()
    };
    amounts.into_iter().filter_map(record).collect()
}

/// The parts of a position of `quantity`: without any it is all available.
fn parts(extras: &BankExtras, quantity: &Quantity) -> Vec<Record> {
    let parts = extras.records(keys::SUB_BALANCES);
    if !parts.is_empty() {
        return parts.to_vec();
    }
    let mut whole = Record::builder();
    whole.put(keys::SUB_BALANCE_KIND, AVAILABLE_IN_TOTAL).mark(keys::AVAILABLE, true).quantity(quantity);
    whole.build().into_iter().collect()
}

/// The [`keys::SUB_BALANCE_KIND`] of what can be disposed of.
const AVAILABLE_IN_TOTAL: i64 = 13;

/// `text` without control characters (line breaks and tabs kept if
/// `multiline`, else spaces), trimmed, and cut to `max_chars` characters.
fn clean_text(text: &str, max_chars: usize, multiline: bool) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\t' if multiline => c,
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cleaned =
        if multiline { cleaned.trim().to_string() } else { cleaned.split_whitespace().collect::<Vec<_>>().join(" ") };
    match cleaned.char_indices().nth(max_chars) {
        Some((cut, _)) => cleaned[..cut].trim_end().to_string(),
        None => cleaned,
    }
}

#[cfg(test)]
mod tests;
