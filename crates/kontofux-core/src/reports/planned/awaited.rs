/* awaited.rs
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

// The transfers on a later date a bank's new list no longer has although
// they may still be to come.

use super::{bookings, doubt, listed_transfer, settle, Candidate, Certainty, Dated, Entry, PlannedSource, EARLY_DAYS};
use crate::reports::analysis::Counterpart;
use crate::reports::recurring::MAX_LATE_DAYS;
use crate::{Database, Date, ListedTransfer, PaymentOrderKind};

/// The transfers of `old`, the last list of the account `account_id`, that
/// `new`, the one read on `day`, lacks but that are still to be waited for:
/// banks drop a transfer from the list on its day or the evening before,
/// before its booking arrives. Not those booked, too late, or changed or deleted with Kontofux.
pub(crate) fn awaited_transfers(
    database: &Database,
    account_id: u64,
    old: &[ListedTransfer],
    new: &[ListedTransfer],
    day: Date,
) -> Vec<ListedTransfer> {
    let mut shown: Vec<Dated> = new.iter().map(|transfer| listed_transfer(transfer, None)).collect();
    let mut gone: Vec<Dated> = database
        .payment_orders
        .iter()
        .filter(|order| order.account_id() == account_id && doubt(order) == Some(false))
        .filter_map(|order| match order.kind() {
            PaymentOrderKind::ScheduledTransferChange { held }
            | PaymentOrderKind::ScheduledTransferDeletion { held } => {
                Some(Dated::new(&held.payment, held.execution_date, Certainty::Expected))
            }
            _ => None,
        })
        .collect();
    let mut take = |transfer: &Dated| {
        for others in [&mut shown, &mut gone] {
            if let Some(index) = others.iter().position(|other| other.is(transfer)) {
                others.swap_remove(index);
                return true;
            }
        }
        false
    };
    let (first, last) = (day.add_days(-MAX_LATE_DAYS), day.add_days(EARLY_DAYS));
    let missing: Vec<(&ListedTransfer, Dated)> = old
        .iter()
        .map(|transfer| (transfer, listed_transfer(transfer, None)))
        .filter(|(_, dated)| !take(dated) && (first..=last).contains(&dated.date))
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let mut candidates: Vec<Candidate> = missing
        .iter()
        .map(|(_, dated)| dated.candidate(0, Counterpart::None, PlannedSource::ScheduledTransfer))
        .collect();
    let bookings = bookings(database);
    let entries: Vec<Entry> = database
        .transactions
        .iter()
        .filter(|tx| tx.account_id == account_id && tx.booking_date >= first.add_days(-EARLY_DAYS))
        .filter(|tx| tx.amount.minor() < 0)
        // One matched to an order may still be the listed transfer.
        .map(|tx| Entry { ordered: false, ..Entry::new(tx, bookings.get(&tx.id)) })
        .collect();
    settle(&mut candidates, &entries);
    let awaited = missing.into_iter().zip(candidates).filter(|(_, candidate)| !candidate.settled);
    awaited.map(|((transfer, _), _)| transfer.clone()).collect()
}

#[cfg(test)]
mod tests;
