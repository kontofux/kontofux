/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The lists of the orders banks hold (standing orders, transfers on a later
//! date) that come along with a sync: which a sync asks for ([`planned`]),
//! and what is kept of them ([`apply`]). What replaces a kept list, and how
//! long one that fails is left alone, are the database's rules
//! ([`Database::store_held_orders`], [`Database::asks_for_held_orders`]).

use kontofux_banking::types::SupportedOperations;
use kontofux_banking::{AccountHeldOrders, HeldOrdersFetch, SyncHeldOrders};
use kontofux_core::{
    AccountLink, AccountServices, Availability, BankConnection, Database, Date, HeldAttempt, HeldItems, HeldKind,
    HeldOutcome, HeldStored, ReadHeldOrders, Timestamp,
};

use crate::sync::account_ref;

/// The lists to fetch for one account, see [`crate::sync::ConnectionPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedHeldOrders {
    pub account_id: u64,
    pub fetch: HeldOrdersFetch,
}

impl PlannedHeldOrders {
    fn kinds(&self) -> impl Iterator<Item = HeldKind> {
        let standing_orders = self.fetch.standing_orders.then_some(HeldKind::StandingOrders);
        let scheduled_transfers = self.fetch.scheduled_transfers.then_some(HeldKind::ScheduledTransfers);
        standing_orders.into_iter().chain(scheduled_transfers)
    }
}

/// The lists a sync on `today` brings along for the account of `link`, if
/// any: those `operations` allows and the bank offers (everything is tried
/// while its services are unknown), unless they are left alone for now.
/// Plugins have none.
pub fn planned(
    database: &Database,
    connection: &BankConnection,
    link: &AccountLink,
    today: Date,
    operations: SupportedOperations,
) -> Option<PlannedHeldOrders> {
    if connection.kind.plugin().is_some() {
        return None;
    }
    let offered = |service: fn(&AccountServices) -> Availability| {
        link.services.as_ref().is_none_or(|services| service(services).is_usable())
    };
    let asks = |kind| database.asks_for_held_orders(link.account_id, kind, today);
    let fetch = HeldOrdersFetch {
        account: account_ref(connection, link),
        standing_orders: operations.standing_orders
            && offered(|services| services.standing_orders)
            && asks(HeldKind::StandingOrders),
        scheduled_transfers: operations.dated_transfers
            && offered(|services| services.scheduled_transfers)
            && asks(HeldKind::ScheduledTransfers),
    };
    (fetch.standing_orders || fetch.scheduled_transfers)
        .then_some(PlannedHeldOrders { account_id: link.account_id, fetch })
}

/// Keeps what a sync through `connection_id` that started on `today` brought
/// of the lists `planned`, read until `at`; `results` are one per plan, in
/// order. Returns the accounts with a list that failed, each once.
pub fn apply(
    database: &mut Database,
    connection_id: u64,
    planned: &[PlannedHeldOrders],
    results: Vec<AccountHeldOrders>,
    today: Date,
    at: Timestamp,
) -> Vec<u64> {
    let mut keeper = Keeper { database, connection_id, today, at, one_failed: false };
    let mut failed = Vec::new();
    for (plan, result) in planned.iter().zip(results).filter(|(plan, result)| result.answers(&plan.fetch)) {
        let AccountHeldOrders { standing_orders, scheduled_transfers, .. } = result;
        let account_id = plan.account_id;
        let standing_failed =
            standing_orders.is_some_and(|list| keeper.failed(account_id, list, HeldItems::StandingOrders));
        let scheduled_failed =
            scheduled_transfers.is_some_and(|list| keeper.failed(account_id, list, HeldItems::ScheduledTransfers));
        if standing_failed || scheduled_failed {
            failed.push(account_id);
        }
    }
    failed
}

/// Counts the lists of `planned` as failed: the backend broke down, perhaps
/// over them. The next sync of the day goes without them.
pub fn record_breakdown(database: &mut Database, connection_id: u64, planned: &[PlannedHeldOrders], today: Date) {
    let attempt = HeldAttempt { day: today, outcome: HeldOutcome::Failed };
    for plan in planned {
        for kind in plan.kinds() {
            database.record_held_attempt(plan.account_id, connection_id, kind, attempt);
        }
    }
}

/// Keeps the lists of one sync, in the order they were asked for.
struct Keeper<'a> {
    database: &'a mut Database,
    connection_id: u64,
    today: Date,
    at: Timestamp,
    /// One of them failed.
    one_failed: bool,
}

impl Keeper<'_> {
    /// Keeps what became of a `list` of the account; whether it failed.
    fn failed<T>(&mut self, account_id: u64, list: SyncHeldOrders<T>, items: fn(Vec<T>) -> HeldItems) -> bool {
        let outcome = match list {
            SyncHeldOrders::Read(listing) => {
                let read = ReadHeldOrders {
                    connection_id: self.connection_id,
                    items: items(listing.orders),
                    at: self.at,
                    day: self.today,
                    cut_short: listing.cut_short,
                    left_out: listing.left_out,
                    needed_tan: false,
                };
                return self.database.store_held_orders(account_id, read) == HeldStored::LastKept;
            }
            SyncHeldOrders::NotOffered => HeldOutcome::NotOffered,
            SyncHeldOrders::NeedsTan => HeldOutcome::NeedsTan,
            SyncHeldOrders::Skipped => HeldOutcome::Declined,
            SyncHeldOrders::Failed(_) => HeldOutcome::Failed,
            // One before it ended the dialog, and with it what came after,
            // also the statements. If only that one counted, the next one
            // would do the same on the next days: they pause together.
            SyncHeldOrders::NotTried if self.one_failed => HeldOutcome::Failed,
            // No attempt: the next sync asks.
            SyncHeldOrders::NotTried => return false,
        };
        self.one_failed |= outcome == HeldOutcome::Failed;
        let kind = items(Vec::new()).kind();
        let attempt = HeldAttempt { day: self.today, outcome };
        self.database.record_held_attempt(account_id, self.connection_id, kind, attempt);
        outcome == HeldOutcome::Failed
    }
}

#[cfg(test)]
mod tests;
