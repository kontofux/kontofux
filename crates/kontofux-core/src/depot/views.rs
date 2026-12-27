/* depot/views.rs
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

// Read-only figures the depot views show besides a position's own
// (`Database::depot_position`): a position's value over time, the
// dividends attributed to it, and what its entries may lack compared with
// the bank's statement (the mismatch banner's suggestions, D.5).

use std::collections::{BTreeMap, HashSet};

use super::calc::{self, QuantityMatch};
use super::confirmed::Record;
use super::{ledger, EntryDraft, EntryKind, PaymentLink, SnapshotSource};
use crate::database::{period_key, period_start};
use crate::{BalancePeriod, BalancePoint, Database, Date, Money, MoneyError, Quantity, MAX_BALANCE_POINTS};

impl Database {
    /// The value of the security `security_id` in the depot `account_id`
    /// over time, from the depot's snapshots: one point per `period` from
    /// the first snapshot listing it to the newest snapshot, each the value
    /// in the newest snapshot of that period (carried over periods without
    /// one). A complete snapshot that no longer lists it counts as zero
    /// (sold); an incomplete one that doesn't list it, or one that lists it
    /// without a value in the depot's currency, is left out (nothing is
    /// converted or guessed). At most the newest
    /// [`MAX_BALANCE_POINTS`] periods; empty if the account isn't a depot.
    pub fn depot_position_history(
        &self,
        account_id: u64,
        security_id: u64,
        period: BalancePeriod,
    ) -> Vec<BalancePoint> {
        let Ok(currency) = self.depot_account(account_id).map(|account| account.currency()) else {
            return Vec::new();
        };
        // The newest known value per period, oldest period first.
        let mut values: BTreeMap<i64, i64> = BTreeMap::new();
        let mut listed_before = false;
        for snapshot in self.depot_snapshots(account_id) {
            let value = match snapshot.positions.iter().find(|position| position.security_id == security_id) {
                Some(position) => position.value.filter(|value| value.currency() == currency).map(Money::minor),
                None if listed_before && !snapshot.incomplete => Some(0),
                None => None,
            };
            listed_before |= snapshot.positions.iter().any(|position| position.security_id == security_id);
            if let Some(value) = value {
                values.insert(period_key(snapshot.as_of, period), value);
            }
        }
        let (Some((&first, _)), Some((&last, _))) = (values.first_key_value(), values.last_key_value()) else {
            return Vec::new();
        };
        let first = first.max(last.saturating_sub(MAX_BALANCE_POINTS as i64 - 1));
        let mut known = values.range(..=first).next_back().map(|(_, value)| *value);
        (first..=last)
            .filter_map(|key| {
                if let Some(value) = values.get(&key) {
                    known = Some(*value);
                }
                Some(BalancePoint {
                    period_start: period_start(key, period),
                    balance: Money::from_minor(known?, currency),
                    missing: 0,
                })
            })
            .collect()
    }

    /// The sum of the dividend payments attributed to the security
    /// `security_id` in the depot `account_id` (see
    /// [`crate::depot::DepotSettings`]), of those in the depot's currency;
    /// `None` if none is attributed to it.
    pub fn depot_dividends(&self, account_id: u64, security_id: u64) -> Result<Option<Money>, MoneyError> {
        let Ok(currency) = self.depot_account(account_id).map(|account| account.currency()) else {
            return Ok(None);
        };
        let Some(settings) = self.depot_settings(account_id) else {
            return Ok(None);
        };
        let linked: HashSet<u64> = settings
            .dividends
            .iter()
            .filter(|link| link.security_id == security_id)
            .map(|link| link.transaction_id)
            .collect();
        let mut total: Option<Money> = None;
        for amount in self.transactions_with_ids(&linked).map(|transaction| transaction.amount) {
            if amount.currency() == currency {
                total = Some(total.unwrap_or(Money::zero(currency)).checked_add(amount)?);
            }
        }
        Ok(total)
    }

    /// The day a purchase the entries of the security `security_id` lack
    /// (compared with the bank statement that tells about it, see
    /// [`Self::position_statement`]) most likely took place; never after the
    /// statement, `None` without a bank statement.
    ///
    /// Sales use the oldest purchases first, so it matters on which side of
    /// the known ones it is. If the entries never added up to what the bank
    /// held, it is from before them: the day before the oldest entry, or the
    /// purchase day the bank reports if that is earlier (some report the
    /// latest one). If they once did, it is newer than that statement: the
    /// day reported if it is after it and not after the next statement, else
    /// the day before that one.
    pub fn missing_entry_date(&self, account_id: u64, security_id: u64) -> Option<Date> {
        let statement = self.bank_statement(account_id, security_id)?;
        let reported = statement
            .positions
            .iter()
            .find(|position| position.security_id == security_id)
            .and_then(|position| position.bank_purchase_date);
        if let Some((agreed, lacking)) = Record::of(self, account_id, security_id).lacking_since() {
            let reported = reported.filter(|day| agreed < *day && *day <= lacking);
            return Some(reported.unwrap_or(lacking.add_days(-1).max(agreed.add_days(1))));
        }
        let oldest = self
            .security_entries(account_id)
            .filter(|entry| entry.security_id == security_id)
            .map(|entry| entry.date.add_days(-1))
            .min();
        let day = oldest.into_iter().chain(reported).min().unwrap_or(statement.as_of.add_days(-1));
        Some(day.min(statement.as_of))
    }

    /// The split (new, old) that would make the entries of the security
    /// `security_id` explain the bank's quantity, and its day: the first
    /// statement in which the bank's quantity changed without an entry,
    /// else the newest statement's day. `None` unless the quantities
    /// differ by a simple ratio (see [`calc::split_ratio`]).
    pub fn suggested_split(&self, account_id: u64, security_id: u64) -> Option<(u32, u32, Date)> {
        let figures = self.depot_position(account_id, security_id)?.ok()?;
        let Some(QuantityMatch::Fewer { split: Some((new, old)), .. }) = figures.quantity_match else {
            return None;
        };
        let snapshots = self.depot_snapshots(account_id);
        let history: Vec<(Date, crate::Decimal)> = snapshots
            .iter()
            .filter(|snapshot| snapshot.source == SnapshotSource::Bank)
            .filter_map(|snapshot| {
                let position = snapshot.positions.iter().find(|position| position.security_id == security_id)?;
                Some((snapshot.as_of, position.quantity.value))
            })
            .collect();
        let entries = self.security_entries(account_id).filter(|entry| entry.security_id == security_id);
        let movements: Vec<Date> = ledger::counted_in_order(entries).into_iter().map(calc::effective_date).collect();
        let day = calc::split_date(&history, &movements).or_else(|| history.last().map(|(day, _)| *day))?;
        Some((new, old, day))
    }

    /// An estimated transfer in of what the entries of the security
    /// `security_id` don't explain of the bank's quantity, at the bank's
    /// average purchase price (D.3, example 4), dated (and settled) on
    /// [`Self::missing_entry_date`]. `None` unless the entries explain
    /// fewer than the bank holds and the bank reports an average price in
    /// the depot's currency.
    pub fn bank_average_estimate(&self, account_id: u64, security_id: u64) -> Option<EntryDraft> {
        let currency = self.depot_account(account_id).ok()?.currency();
        let figures = self.depot_position(account_id, security_id)?.ok()?;
        let Some(QuantityMatch::Fewer { entries, bank, .. }) = figures.quantity_match else {
            return None;
        };
        let statement = self.bank_statement(account_id, security_id)?;
        let position = statement.positions.iter().find(|position| position.security_id == security_id)?;
        let quantity = Quantity { kind: position.quantity.kind, value: bank.checked_sub(entries).ok()? };
        if !quantity.value.is_positive() {
            return None;
        }
        let cost = quantity.value_at(position.bank_cost_price.as_ref()?, currency).ok()??;
        let date = self.missing_entry_date(account_id, security_id)?;
        Some(EntryDraft {
            security_id,
            date,
            settlement_date: Some(date),
            kind: EntryKind::TransferIn { quantity, cost: Some(cost) },
            payment: PaymentLink::Open,
            note: None,
        })
    }

    /// The snapshot that tells about the security `security_id` (see
    /// [`Self::position_statement`]) if the bank made it.
    fn bank_statement(&self, account_id: u64, security_id: u64) -> Option<&super::DepotSnapshot> {
        self.position_statement(account_id, security_id).filter(|snapshot| snapshot.source == SnapshotSource::Bank)
    }
}
