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
// (`Database::depot_position`): a position's value over time and the
// dividends attributed to it.

use std::collections::BTreeMap;

use crate::database::{period_key, period_start};
use crate::{BalancePeriod, BalancePoint, Database, Money, MoneyError, MAX_BALANCE_POINTS};

impl Database {
    /// The value of the security `security_id` in the depot `account_id`
    /// over time, from the depot's snapshots: one point per `period` from
    /// the first snapshot listing it to the newest snapshot, each the value
    /// in the newest snapshot of that period (carried over periods without
    /// one). A snapshot that no longer lists it counts as zero (sold); one
    /// that lists it without a value in the depot's currency is left out
    /// (nothing is converted or guessed). At most the newest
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
                None if listed_before => Some(0),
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
        let mut total: Option<Money> = None;
        for link in settings.dividends.iter().filter(|link| link.security_id == security_id) {
            let Some(amount) = self.transaction(link.transaction_id).map(|transaction| transaction.amount) else {
                continue;
            };
            if amount.currency() == currency {
                total = Some(total.unwrap_or(Money::zero(currency)).checked_add(amount)?);
            }
        }
        Ok(total)
    }
}
