/* payments/instant.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Asking the bank again whether an instant transfer it accepted arrived.
//!
//! A bank usually knows within seconds, and is asked for that long right
//! after sending. Where it had no final answer by then, a synchronization
//! asks once more ([`PaymentOrder::open_instant_status`]), for
//! [`ASK_AGAIN_DAYS`] days. A status only ever goes forward: from "in
//! process" to "executed" or "failed", and never from one of these
//! anywhere else ([`Database::record_instant_status`]).
//!
//! A booking of the transfer says nothing about this: it shows that the
//! money left the account, not that the payee has it.

use super::*;
use crate::extras::ExtrasBuilder;

/// For how many days after an instant transfer was sent its bank is asked
/// again: one it can't decide in that time it hardly will.
const ASK_AGAIN_DAYS: i64 = 14;

/// Where an instant transfer stood, and when the bank last said so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstantReport {
    pub status: InstantStatus,
    pub at: Option<Timestamp>,
}

/// [`InstantStatus`] as a number, for [`keys::INSTANT_STATUS`].
fn number_of(status: InstantStatus) -> i64 {
    match status {
        InstantStatus::Executed => 1,
        InstantStatus::InProcess => 2,
        InstantStatus::Failed => 3,
    }
}

fn status_of(number: i64) -> Option<InstantStatus> {
    match number {
        1 => Some(InstantStatus::Executed),
        2 => Some(InstantStatus::InProcess),
        3 => Some(InstantStatus::Failed),
        _ => None,
    }
}

impl PaymentOrder {
    /// The bank's id of this instant transfer if its bank is still to be
    /// asked on `today` where it stands: it accepted the transfer, said last
    /// that it is in process and gave an id to ask by, all that not long ago;
    /// and asking was neither given up ([`Database::give_up_instant_status`])
    /// nor paused ([`Database::pause_instant_status`]).
    pub fn open_instant_status(&self, today: Date) -> Option<&str> {
        let sent = self.created_at.0.div_euclid(24 * 60 * 60);
        let recent = today.day_number() - sent <= ASK_AGAIN_DAYS;
        // Not longer than it was meant to be if the clock was ahead.
        let paused = |until: Date| (1..=1).contains(&(until.day_number() - today.day_number()));
        let paused = self.extras.get(keys::INSTANT_STATUS_PAUSED_UNTIL).is_some_and(paused);
        let open = recent && !paused && self.awaits_instant_status();
        self.extras.text(keys::ORDER_ID).filter(|id| open && !id.is_empty())
    }

    /// When the bank was last asked where this instant transfer stands: by a
    /// synchronization, or before that when it was sent.
    pub fn instant_status_asked_at(&self) -> Timestamp {
        self.extras.get(keys::INSTANT_STATUS_ASKED).map_or(self.created_at, Timestamp)
    }

    /// Whether the bank's last word on this instant transfer wasn't final and
    /// a later one counts.
    fn awaits_instant_status(&self) -> bool {
        self.kind == PaymentOrderKind::InstantTransfer
            && *self.state() == PaymentOrderState::Accepted
            && self.instant_status == Some(InstantStatus::InProcess)
            && !self.extras.has(keys::INSTANT_STATUS_GIVEN_UP)
    }

    /// Where this instant transfer stood when its bank last said; `None` if
    /// it never did, and for any other order.
    pub fn instant_report(&self) -> Option<InstantReport> {
        let asked = self.extras.get(keys::INSTANT_STATUS_AT).map(Timestamp);
        // Until it was asked again: right after sending.
        let at = asked.or_else(|| self.history.last().map(|event| event.at));
        self.instant_status.map(|status| InstantReport { status, at })
    }
}

impl Transaction {
    /// Where the instant transfer stood that this transaction booked, kept
    /// when its order was removed; `None` while the order is there
    /// ([`PaymentOrder::instant_report`]), and for any other transaction.
    pub fn kept_instant_report(&self) -> Option<InstantReport> {
        let status = self.extras.get(keys::INSTANT_STATUS).and_then(status_of)?;
        Some(InstantReport { status, at: self.extras.get(keys::INSTANT_STATUS_AT).map(Timestamp) })
    }
}

impl Database {
    /// Records that the bank, asked again, said `at` that the instant transfer
    /// `id` stands at `status`, in the bank's own words `code`
    /// ([`keys::PAYMENT_STATUS`]). Returns whether that settled it. Changes
    /// nothing if it was settled before, if asking was given up meanwhile, and
    /// for an order that isn't there (any more).
    pub fn record_instant_status(&mut self, id: u64, status: InstantStatus, code: Option<i64>, at: Timestamp) -> bool {
        let Ok(order) = self.payment_order_mut(id) else { return false };
        if !order.awaits_instant_status() {
            return false;
        }
        order.instant_status = Some(status);
        let mut extras = order.extras.edit();
        extras.remove(keys::PAYMENT_STATUS.number());
        extras.remove(keys::INSTANT_STATUS_AT.number());
        // Asking works (again): the next failure is the first one.
        extras.remove(keys::INSTANT_STATUS_PAUSED_UNTIL.number());
        extras.put(keys::PAYMENT_STATUS, code).put(keys::INSTANT_STATUS_AT, at.0);
        order.extras = extras.build();
        status != InstantStatus::InProcess
    }

    /// Notes that a synchronization asked `at` where the instant transfer `id`
    /// stands, whatever came of it. Nothing for one that is settled.
    pub fn note_instant_status_asked(&mut self, id: u64, at: Timestamp) {
        self.edit_open_instant_status(id, |extras| {
            extras.remove(keys::INSTANT_STATUS_ASKED.number());
            extras.put(keys::INSTANT_STATUS_ASKED, at.0);
        });
    }

    /// Notes that asking where instant transfers stand, `id` among them, cost a
    /// synchronization something on `today`: the statements, or everything if
    /// the helper was lost. The first time, that may have been anything, so it
    /// is only paused ([`Self::pause_instant_status`]); the next time without an
    /// answer in between it is given up ([`Self::give_up_instant_status`]).
    /// Nothing for one that is settled.
    pub fn instant_status_cost_something(&mut self, id: u64, today: Date) {
        let paused_before =
            self.payment_order(id).is_some_and(|order| order.extras.get(keys::INSTANT_STATUS_PAUSED_UNTIL).is_some());
        if paused_before {
            self.give_up_instant_status(id);
        } else {
            self.pause_instant_status(id, today);
        }
    }

    /// Asks the bank where the instant transfer `id` stands no more on `today`.
    /// That it was paused stays noted until the bank answers. Nothing for one
    /// that is settled.
    pub fn pause_instant_status(&mut self, id: u64, today: Date) {
        self.edit_open_instant_status(id, |extras| {
            extras.remove(keys::INSTANT_STATUS_PAUSED_UNTIL.number());
            extras.put(keys::INSTANT_STATUS_PAUSED_UNTIL, today.add_days(1));
        });
    }

    fn edit_open_instant_status(&mut self, id: u64, edit: impl FnOnce(&mut ExtrasBuilder)) {
        if let Some(order) = self.payment_order_mut(id).ok().filter(|order| order.awaits_instant_status()) {
            let mut extras = order.extras.edit();
            edit(&mut extras);
            order.extras = extras.build();
        }
    }

    /// Asks the bank no more where the instant transfer `id` stands: it wants
    /// a TAN for that, or asking cost a synchronization something again
    /// ([`Self::instant_status_cost_something`]). Nothing for one that is
    /// settled.
    pub fn give_up_instant_status(&mut self, id: u64) {
        if let Ok(order) = self.payment_order_mut(id) {
            order.give_up_instant_status();
        }
    }

    /// As [`Self::give_up_instant_status`], for every transfer from the
    /// account: its link to a bank ends, and the next one may be to another.
    pub(crate) fn give_up_instant_statuses_of(&mut self, account_id: u64) {
        self.payment_orders
            .iter_mut()
            .filter(|order| order.account_id == account_id)
            .for_each(PaymentOrder::give_up_instant_status);
    }

    /// Keeps where each matched instant transfer that `select` accepts stood
    /// with its transaction, as the order can go.
    pub(super) fn keep_instant_statuses(&mut self, select: impl Fn(&PaymentOrder) -> bool) {
        let matched = self.payment_orders.iter().filter(|order| select(order));
        let reports: std::collections::HashMap<u64, InstantReport> = matched
            .filter(|order| order.kind == PaymentOrderKind::InstantTransfer)
            .filter_map(|order| Some((order.matched_transaction_id?, order.instant_report()?)))
            .collect();
        if reports.is_empty() {
            return;
        }
        for tx in self.transactions.filter_mut(|tx| reports.contains_key(&tx.id)) {
            if let Some(report) = reports.get(&tx.id) {
                let mut extras = tx.extras.edit();
                extras.put(keys::INSTANT_STATUS, number_of(report.status));
                extras.put(keys::INSTANT_STATUS_AT, report.at.map(|at| at.0));
                tx.extras = extras.build();
            }
        }
    }
}

impl PaymentOrder {
    fn give_up_instant_status(&mut self) {
        if self.awaits_instant_status() {
            let mut extras = self.extras.edit();
            extras.mark(keys::INSTANT_STATUS_GIVEN_UP, true);
            self.extras = extras.build();
        }
    }
}
