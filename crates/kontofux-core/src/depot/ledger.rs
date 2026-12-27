/* depot/ledger.rs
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

// The quantities a depot's entries add up to (pure). Only counted entries
// count, in the order they took effect: by trade date, then settlement
// date, then id. Quantities are exact; a sale beyond the holdings gives a
// negative quantity (shown as a mismatch, never refused here).

use std::collections::BTreeMap;

use super::{EntryKind, EntryState, SecurityEntry};
use crate::{Date, Decimal, DecimalError};

/// Quantities per security id.
pub(crate) type Holdings = BTreeMap<u64, Decimal>;

/// The counted entries among `entries`, in the order they took effect.
pub(crate) fn counted_in_order<'a>(entries: impl Iterator<Item = &'a SecurityEntry>) -> Vec<&'a SecurityEntry> {
    let mut counted: Vec<&SecurityEntry> = entries.filter(|entry| entry.state == EntryState::Counted).collect();
    counted.sort_by_key(|entry| (entry.date, entry.settlement_date.unwrap_or(entry.date), entry.id));
    counted
}

/// Applies `entry` to `holdings`.
pub(crate) fn apply(holdings: &mut Holdings, entry: &SecurityEntry) -> Result<(), DecimalError> {
    let held = holdings.entry(entry.security_id).or_insert(Decimal::ZERO);
    *held = moved(*held, &entry.kind)?;
    Ok(())
}

/// The quantity after an entry of `kind`, with `held` before it.
pub(crate) fn moved(held: Decimal, kind: &EntryKind) -> Result<Decimal, DecimalError> {
    match kind {
        EntryKind::Buy(trade) => held.checked_add(trade.quantity.value),
        EntryKind::Sell(trade) => held.checked_sub(trade.quantity.value),
        EntryKind::TransferIn { quantity, .. } => held.checked_add(quantity.value),
        EntryKind::TransferOut { quantity } => held.checked_sub(quantity.value),
        EntryKind::Split { new, old } => held.checked_mul_ratio(*new, *old),
    }
}

/// The holdings after the counted `entries` (in effect order, see
/// [`counted_in_order`]) traded on or before `through` (`None`: all).
pub(crate) fn holdings(entries: &[&SecurityEntry], through: Option<Date>) -> Result<Holdings, DecimalError> {
    let mut holdings = Holdings::new();
    for entry in entries.iter().take_while(|entry| through.is_none_or(|through| entry.date <= through)) {
        apply(&mut holdings, entry)?;
    }
    Ok(holdings)
}
