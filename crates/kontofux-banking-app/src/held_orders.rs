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
use kontofux_banking::{AccountHeldOrders, BankErrorKind, HeldOrdersFetch, SyncHeldOrders};
use kontofux_core::{
    AccountLink, AccountServices, Availability, BankConnection, Database, Date, HeldAttempt, HeldFetching, HeldItems,
    HeldKind, HeldOutcome, HeldStored, ReadHeldOrders, Timestamp,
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
/// while its services are unknown), unless the user fetches them by hand or
/// they are left alone for now. A TAN may be asked for only if the user chose
/// that ([`HeldFetching::Always`]). Plugins have none.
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
        ask_for_tan: database.held_fetching(link.account_id) == HeldFetching::Always,
    };
    (fetch.standing_orders || fetch.scheduled_transfers)
        .then_some(PlannedHeldOrders { account_id: link.account_id, fetch })
}

/// The accounts with a list a sync didn't bring, each once.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NotBrought {
    /// Reading a list failed.
    pub failed: Vec<u64>,
    /// The user skipped the TAN for a list.
    pub skipped: Vec<u64>,
    /// The bank refused the TAN or approval for a list, and nothing was asked
    /// for after it.
    pub tan_refused: Option<u64>,
}

/// Keeps what a sync through `connection_id` that started on `today` brought
/// of the lists `planned`, read until `at`; `results` are one per plan, in
/// order.
pub fn apply(
    database: &mut Database,
    connection_id: u64,
    planned: &[PlannedHeldOrders],
    results: Vec<AccountHeldOrders>,
    today: Date,
    at: Timestamp,
) -> NotBrought {
    let mut keeper = Keeper { database, connection_id, today, at, ended: false, one_skipped: false };
    let mut not_brought = NotBrought::default();
    let mut answers: Vec<_> =
        planned.iter().zip(results).filter(|(plan, result)| result.answers(&plan.fetch)).collect();
    // In the order they were read: those that may ask for a TAN come last.
    answers.sort_by_key(|(plan, _)| plan.fetch.ask_for_tan);
    for (plan, AccountHeldOrders { standing_orders, scheduled_transfers, .. }) in answers {
        let account_id = plan.account_id;
        if refused_tan(&standing_orders) || refused_tan(&scheduled_transfers) {
            not_brought.tan_refused = Some(account_id);
        }
        let became = [
            standing_orders.and_then(|list| keeper.keep(plan, list, HeldItems::StandingOrders)),
            scheduled_transfers.and_then(|list| keeper.keep(plan, list, HeldItems::ScheduledTransfers)),
        ];
        if became.contains(&Some(HeldOutcome::Failed)) {
            not_brought.failed.push(account_id);
        }
        if became.contains(&Some(HeldOutcome::Declined)) {
            not_brought.skipped.push(account_id);
        }
    }
    not_brought
}

fn refused_tan<T>(list: &Option<SyncHeldOrders<T>>) -> bool {
    matches!(list, Some(SyncHeldOrders::Ended(error)) if error.kind == BankErrorKind::TanRefused)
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
    /// One of them ended the dialog, or what was asked for in it.
    ended: bool,
    /// The user skipped the TAN for one of them.
    one_skipped: bool,
}

impl Keeper<'_> {
    /// Keeps what became of a `list` of the account `plan` is for; how the
    /// attempt counts, if it does.
    fn keep<T>(
        &mut self,
        plan: &PlannedHeldOrders,
        list: SyncHeldOrders<T>,
        items: fn(Vec<T>) -> HeldItems,
    ) -> Option<HeldOutcome> {
        let (account_id, kind) = (plan.account_id, items(Vec::new()).kind());
        let wanted_tan = match &list {
            SyncHeldOrders::Read(_) if !plan.fetch.ask_for_tan => Some(false),
            // A refusal that only follows a skipped TAN says nothing of its own
            // list.
            SyncHeldOrders::NeedsTan | SyncHeldOrders::Skipped => Some(true),
            SyncHeldOrders::Ended(error) if error.kind == BankErrorKind::TanRefused => Some(true),
            _ => None,
        };
        if let Some(wanted) = wanted_tan {
            self.database.note_held_orders_want_tan(account_id, self.connection_id, kind, wanted);
        }
        let outcome = match list {
            SyncHeldOrders::Read(listing) => {
                let read = ReadHeldOrders {
                    connection_id: self.connection_id,
                    items: items(listing.orders),
                    at: self.at,
                    day: self.today,
                    cut_short: listing.cut_short,
                    left_out: listing.left_out,
                };
                return Some(match self.database.store_held_orders(account_id, read) {
                    HeldStored::LastKept => HeldOutcome::Failed,
                    HeldStored::Stored | HeldStored::NotLinked => HeldOutcome::Done,
                });
            }
            SyncHeldOrders::NotOffered => HeldOutcome::NotOffered,
            SyncHeldOrders::NeedsTan => HeldOutcome::NeedsTan,
            SyncHeldOrders::Skipped => HeldOutcome::Declined,
            // The bank may refuse the next list while the skipped challenge
            // is open: skipping one must not pause another.
            SyncHeldOrders::Failed(error) if self.one_skipped && error.kind == BankErrorKind::Rejected => {
                HeldOutcome::Declined
            }
            SyncHeldOrders::Failed(_) => HeldOutcome::Failed,
            // Whatever was skipped before: what comes after it, such as the
            // statements, would never have its turn if this didn't count.
            SyncHeldOrders::Ended(_) => {
                self.ended = true;
                HeldOutcome::Failed
            }
            // One before it ended the dialog, and with it what came after,
            // also the statements. If only that one counted, the next one
            // would do the same on the next days: they pause together.
            SyncHeldOrders::NotTried if self.ended => HeldOutcome::Failed,
            // The user cancelled, or something else ended the dialog: no
            // attempt, the next sync asks.
            SyncHeldOrders::NotTried => return None,
        };
        self.one_skipped |= outcome == HeldOutcome::Declined;
        let attempt = HeldAttempt { day: self.today, outcome };
        self.database.record_held_attempt(account_id, self.connection_id, kind, attempt);
        Some(outcome)
    }
}

#[cfg(test)]
mod tests;
