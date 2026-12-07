/* tracked.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's order record as the app's tracked orders
//! (docs/architecture.md, "Tracked orders").
//!
//! The record keeps every order the bank accepted until the app
//! acknowledges it, and every order whose outcome is in doubt until the
//! user has checked it. Each operation on a login first settles the
//! entries the app names ([`settle`]: acknowledged or resolved, whichever
//! list holds them), then reports the remaining ones ([`report`]) with the
//! login report. An entry the app names that is no longer there was settled
//! before; nothing else is ever removed.

use kontofux_banking::BankError;
use kontofux_fints_banking::blocking::{Bank, Store, Transport};
use kontofux_fints_banking::{DoubtReason as BankDoubt, Intent};
use kontofux_model::{DoubtReason, Timestamp, TrackedOrder, TrackedStatus};

use crate::errors::bank_error;
use crate::mapping;

/// Removes the record's entries `entries` names (the references
/// [`report`] gave them); a reference this backend didn't write names none.
///
/// # Errors
///
/// [`kontofux_banking::BankErrorKind::NotSaved`] if the record couldn't be
/// written: nothing more is settled.
pub fn settle<T: Transport, S: Store>(bank: &mut Bank<T, S>, entries: &[String]) -> Result<(), BankError> {
    for entry in entries.iter().filter_map(|entry| entry_number(entry)) {
        let named = |intent: &&Intent| intent.id().get() == entry;
        if let Some(id) = bank.accepted_orders().iter().find(named).map(Intent::id) {
            bank.acknowledge(id).map_err(|error| bank_error(&error))?;
        } else if let Some(id) = bank.orders_in_doubt().iter().find(named).map(Intent::id) {
            bank.resolve(id).map_err(|error| bank_error(&error))?;
        }
    }
    Ok(())
}

/// The record's entries: accepted orders, then orders in doubt.
pub fn report<T, S>(bank: &Bank<T, S>) -> Vec<TrackedOrder> {
    let accepted = bank.accepted_orders().iter().map(|intent| tracked(intent, TrackedStatus::Accepted));
    let in_doubt = bank
        .orders_in_doubt()
        .iter()
        .map(|intent| tracked(intent, TrackedStatus::InDoubt(intent.doubt().map_or(DoubtReason::Other, reason))));
    accepted.chain(in_doubt).collect()
}

/// The status of the order `order_ref` in the record, if it is there.
pub fn status_of<T, S>(bank: &Bank<T, S>, order_ref: u64) -> Option<TrackedStatus> {
    report(bank).into_iter().find(|order| order.order_ref == Some(order_ref)).map(|order| order.status)
}

/// The record entry a reference of [`report`] names: its number in
/// decimal, written exactly so.
fn entry_number(entry: &str) -> Option<u64> {
    let number: u64 = entry.parse().ok()?;
    (number.to_string() == entry).then_some(number)
}

fn tracked(intent: &Intent, status: TrackedStatus) -> TrackedOrder {
    TrackedOrder {
        entry: intent.id().get().to_string(),
        // Kontofux names its orders by their decimal id; any other
        // reference isn't one of its orders.
        order_ref: intent.reference().and_then(|reference| {
            let id: u64 = reference.as_str().parse().ok()?;
            (id.to_string() == reference.as_str()).then_some(id)
        }),
        status,
        recorded_at: unix_time(intent.recorded_at()),
    }
}

/// `at` (UTC, the library's clock) as seconds since 1970; the epoch if its
/// date can't be represented.
fn unix_time(at: kontofux_fints_banking::Timestamp) -> Timestamp {
    let Some(day) = mapping::date(at.date()) else { return Timestamp(0) };
    let time = at.time();
    let seconds = i64::from(time.hour()) * 3600 + i64::from(time.minute()) * 60 + i64::from(time.second());
    Timestamp(day.day_number() * 86_400 + seconds)
}

fn reason(doubt: BankDoubt) -> DoubtReason {
    match doubt {
        BankDoubt::NoAnswer => DoubtReason::NoAnswer,
        BankDoubt::UnreadableAnswer => DoubtReason::UnreadableAnswer,
        BankDoubt::AnswerOpen => DoubtReason::AnswerOpen,
        BankDoubt::StatusUnknown => DoubtReason::StatusUnknown,
        BankDoubt::ChallengeDropped => DoubtReason::ChallengeDropped,
        BankDoubt::Interrupted => DoubtReason::Interrupted,
        _ => DoubtReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_references_this_backend_wrote_name_an_entry() {
        assert_eq!(entry_number("7"), Some(7));
        for foreign in ["", "07", "+7", " 7", "7.0", "x", "18446744073709551616"] {
            assert_eq!(entry_number(foreign), None, "{foreign:?}");
        }
    }
}
