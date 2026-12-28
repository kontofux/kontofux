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
/// question ended the dialog, it cost the sync its statements: if by the
/// bank's answer, that transfer isn't asked about again, and none of them on
/// the same day. Returns the orders that turned out to have failed.
pub fn apply(
    database: &mut Database,
    asked: &[InstantOrder],
    answers: Vec<InstantAnswer>,
    today: Date,
    at: Timestamp,
) -> Vec<u64> {
    let mut failed = Vec::new();
    let ended = answers.iter().any(|answer| matches!(answer.outcome, InstantOutcome::EndedDialog { .. }));
    for (order, answer) in asked.iter().zip(answers).filter(|(order, answer)| answer.answers(order)) {
        database.note_instant_status_asked(order.order_ref, at);
        match answer.outcome {
            InstantOutcome::Reported { status, code } => {
                let settled = database.record_instant_status(order.order_ref, status, code.map(i64::from), at);
                if settled && status == InstantStatus::Failed {
                    failed.push(order.order_ref);
                }
            }
            InstantOutcome::WantsTan | InstantOutcome::EndedDialog { by_bank: true } => {
                database.give_up_instant_status(order.order_ref);
            }
            InstantOutcome::EndedDialog { by_bank: false } | InstantOutcome::NotAnswered => {}
        }
        if ended {
            database.pause_instant_status(order.order_ref, today);
        }
    }
    failed
}

/// The banking backend broke down, perhaps over the transfers `asked`: they
/// aren't asked about again, so that they can't cost the next sync its data.
pub fn record_breakdown(database: &mut Database, asked: &[InstantOrder]) {
    for order in asked {
        database.give_up_instant_status(order.order_ref);
    }
}

#[cfg(test)]
pub(crate) mod tests;
