/* instant_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Asking the bank along with a sync whether instant transfers sent before
//! arrived: those it hadn't settled when Kontofux last asked. Which ones are
//! still asked about, and that a status only goes forward, are the database's
//! rules ([`kontofux_core::PaymentOrder::open_instant_status`]).

use std::collections::HashMap;

use kontofux_banking::validate::MAX_INSTANT_ORDERS;
use kontofux_banking::{InstantAnswer, InstantOrder, InstantOutcome};
use kontofux_core::{Database, Date, InstantStatus, PaymentOrder, Timestamp};

use crate::sync::PlannedAccount;

/// The instant transfers sent from `accounts` to ask about on `today`, the
/// one asked about longest ago first, as many as one request takes: so each
/// has its turn.
pub fn planned(database: &Database, accounts: &[&PlannedAccount], today: Date) -> Vec<InstantOrder> {
    let accounts: HashMap<u64, &PlannedAccount> =
        accounts.iter().map(|planned| (planned.account_id, *planned)).collect();
    let mut orders: Vec<&PaymentOrder> =
        database.payment_orders().filter(|order| order.open_instant_status(today).is_some()).collect();
    orders.sort_by_key(|order| (order.instant_status_asked_at(), order.id()));
    orders
        .into_iter()
        .filter_map(|order| {
            let account = accounts.get(&order.account_id())?;
            let order_id = order.open_instant_status(today)?;
            Some(InstantOrder {
                order_ref: order.id(),
                account: account.fetch.account.clone(),
                order_id: order_id.to_owned(),
            })
        })
        .take(MAX_INSTANT_ORDERS)
        .collect()
}

/// Records what the bank answered `at`, on the local day `today`, about the
/// transfers `asked`; `answers` are one per transfer, in order. Where a
/// question ended the dialog, it cost the sync its statements: that counts
/// against all of them
/// ([`Database::instant_status_cost_something`]), as none of them is worth
/// another sync's. Returns the orders that turned out to have failed.
pub fn apply(
    database: &mut Database,
    asked: &[InstantOrder],
    answers: Vec<InstantAnswer>,
    today: Date,
    at: Timestamp,
) -> Vec<u64> {
    let mut failed = Vec::new();
    let ended = answers.iter().any(|answer| answer.outcome == InstantOutcome::EndedDialog);
    for (order, answer) in asked.iter().zip(answers).filter(|(order, answer)| answer.answers(order)) {
        database.note_instant_status_asked(order.order_ref, at);
        match answer.outcome {
            InstantOutcome::Reported { status, code } => {
                let settled = database.record_instant_status(order.order_ref, status, code.map(i64::from), at);
                if settled && status == InstantStatus::Failed {
                    failed.push(order.order_ref);
                }
            }
            InstantOutcome::WantsTan => database.give_up_instant_status(order.order_ref),
            InstantOutcome::EndedDialog | InstantOutcome::NotAnswered => {}
        }
    }
    if ended {
        for order in asked {
            database.instant_status_cost_something(order.order_ref, today);
        }
    }
    failed
}

/// How a sync that was to ask about instant transfers failed as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakdown {
    /// The helper was lost or stopped responding, perhaps over a question.
    HelperLost,
    /// The backend reported an error: most likely the login failed and
    /// nothing was asked, but it may also have broken down over a question.
    Reported,
}

/// The sync that was to ask about the transfers `asked` broke down on
/// `today`: the next one that day goes without them, so that they can't cost
/// it its data, too. An error the backend reported never gives them up.
pub fn record_breakdown(database: &mut Database, asked: &[InstantOrder], breakdown: Breakdown, today: Date) {
    for order in asked {
        match breakdown {
            Breakdown::HelperLost => database.instant_status_cost_something(order.order_ref, today),
            Breakdown::Reported => database.pause_instant_status(order.order_ref, today),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
