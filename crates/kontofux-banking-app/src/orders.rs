/* orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend's tracked orders, reconciled with the app's payment orders
//! (docs/architecture.md, "Tracked orders").
//!
//! A backend records every order before it leaves and keeps it until the
//! app has taken note: an order the bank accepted, and one whose outcome is
//! in doubt. It reports them with every request on the login
//! ([`kontofux_banking::LoginReport::tracked_orders`]); the app keeps the
//! list with the connection and decides per entry ([`decide`]):
//!
//! | Backend says | App's order | Then |
//! |---|---|---|
//! | accepted | sending, unknown | the order becomes accepted, the entry is settled |
//! | accepted | accepted | settled |
//! | accepted | rejected, not sent, cancelled | accepted after all (the user is warned), settled |
//! | in doubt | sending | the order's outcome becomes unknown |
//! | in doubt | unknown | kept until the user checked the account, or a booking showed it |
//! | in doubt | any final state | settled |
//! | either | none | an unrecognised bank order, kept until the user dismisses it |
//!
//! Settled entries go to the backend with the next request on the login
//! ([`settled_orders`]), which removes them from its record; they leave
//! the app's list once a report no longer has them. The order a request is
//! sending is left to that request's own result ([`apply_report`]'s
//! `in_flight`): its answer is recorded first, then reconciled.
//!
//! Nothing here sends anything.

use kontofux_core::{BackendId, Database, PaymentOrderState, Timestamp, TrackedOrder, TrackedStatus};

/// What to do with one tracked order (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The bank accepted the app's order, which says otherwise: record it
    /// as accepted, then settle the entry.
    Accept,
    /// The app is sending the order; its outcome is in doubt.
    Doubt,
    /// The app has taken note: the backend may forget the entry.
    Settle,
    /// Nothing to do yet.
    Keep,
    /// No order of the app: shown to the user until dismissed.
    Unrecognised,
}

/// What to do with a tracked order of status `status` whose app order is
/// in state `order` (`None`: the app has no such order).
pub fn decide(status: TrackedStatus, order: Option<&PaymentOrderState>) -> Decision {
    use PaymentOrderState as S;
    let Some(state) = order else { return Decision::Unrecognised };
    match (status, state) {
        (_, S::Draft | S::Validated) => Decision::Keep,
        (TrackedStatus::Accepted, S::Accepted) => Decision::Settle,
        (TrackedStatus::Accepted, _) => Decision::Accept,
        (TrackedStatus::InDoubt(_), S::Sending) => Decision::Doubt,
        (TrackedStatus::InDoubt(_), S::Unknown) => Decision::Keep,
        (TrackedStatus::InDoubt(_), _) => Decision::Settle,
    }
}

/// What reconciling found, for telling the user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Orders recorded as accepted now, because the bank accepted them.
    pub accepted: Vec<u64>,
    /// Those of them that had been recorded as not executed: the user may
    /// have sent them again.
    pub executed_despite: Vec<u64>,
    /// Orders whose outcome became unknown now.
    pub in_doubt: Vec<u64>,
    /// How many bank orders the app has no order for.
    pub unrecognised: usize,
}

/// Keeps `tracked`, what the backend reported for the login of connection
/// `connection_id`, and reconciles it with the payment orders, leaving the
/// order `in_flight` (the one the request sends, if any) to the request's
/// own result.
pub fn apply_report(
    database: &mut Database,
    connection_id: u64,
    tracked: Vec<TrackedOrder>,
    in_flight: Option<u64>,
    at: Timestamp,
) -> Reconciled {
    let Some(connection) = database.bank_connections.iter_mut().find(|c| c.id == connection_id) else {
        return Reconciled::default();
    };
    // Entries the report no longer has were settled.
    connection.settled_orders.retain(|entry| tracked.iter().any(|order| order.entry == *entry));
    connection.tracked_orders = tracked;
    reconcile(database, connection_id, in_flight, at)
}

/// Reconciles the tracked orders kept for connection `connection_id` with
/// the payment orders, but the order `in_flight`.
pub fn reconcile(database: &mut Database, connection_id: u64, in_flight: Option<u64>, at: Timestamp) -> Reconciled {
    let mut reconciled = Reconciled::default();
    let Some(connection) = database.bank_connection(connection_id) else { return reconciled };
    let tracked = connection.tracked_orders.clone();
    let mut settled = Vec::new();
    for order in tracked {
        let own = order.order_ref.filter(|id| Some(*id) != in_flight);
        if order.order_ref.is_some() && own.is_none() {
            continue;
        }
        let state = own.and_then(|id| database.payment_order(id)).map(|stored| stored.state().clone());
        match (decide(order.status, state.as_ref()), own) {
            (Decision::Accept, Some(id)) => {
                if database.confirm_payment_accepted(id, at) == Ok(true) {
                    reconciled.accepted.push(id);
                    if database.payment_order(id).is_some_and(|stored| stored.executed_despite().is_some()) {
                        reconciled.executed_despite.push(id);
                    }
                }
                settled.push(order.entry);
            }
            (Decision::Doubt, Some(id)) => {
                if database.record_payment_in_doubt(id, at).is_ok() {
                    reconciled.in_doubt.push(id);
                }
            }
            (Decision::Settle, _) => settled.push(order.entry),
            (Decision::Unrecognised, _) => reconciled.unrecognised += 1,
            (Decision::Keep | Decision::Accept | Decision::Doubt, _) => {}
        }
    }
    if let Some(connection) = database.bank_connections.iter_mut().find(|c| c.id == connection_id) {
        for entry in settled {
            if !connection.settled_orders.contains(&entry) {
                connection.settled_orders.push(entry);
            }
        }
    }
    reconciled
}

/// Reconciles the tracked orders of every connection, e.g. after the user
/// resolved an order whose outcome was unknown.
pub fn reconcile_all(database: &mut Database, at: Timestamp) -> Reconciled {
    let ids: Vec<u64> = database.bank_connections.iter().map(|connection| connection.id).collect();
    let mut all = Reconciled::default();
    for id in ids {
        let found = reconcile(database, id, None, at);
        all.accepted.extend(found.accepted);
        all.executed_despite.extend(found.executed_despite);
        all.in_doubt.extend(found.in_doubt);
        all.unrecognised += found.unrecognised;
    }
    all
}

/// The entries to settle with the next request on the login `login` of
/// `backend`.
pub fn settled_orders(database: &Database, backend: &BackendId, login: &str) -> Vec<String> {
    database
        .bank_connections
        .iter()
        .find(|connection| connection.backend == *backend && connection.backend_ref.as_deref() == Some(login))
        .map(|connection| connection.settled_orders.clone())
        .unwrap_or_default()
}

/// A bank order the app has no order for, as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrecognisedOrder {
    pub connection_id: u64,
    pub order: TrackedOrder,
    /// Dismissed already: settled with the next request on the login.
    pub dismissed: bool,
}

/// Every tracked order the app has no payment order for.
pub fn unrecognised(database: &Database) -> Vec<UnrecognisedOrder> {
    let known = |order: &TrackedOrder| order.order_ref.is_some_and(|id| database.payment_order(id).is_some());
    database
        .bank_connections
        .iter()
        .flat_map(|connection| {
            connection.tracked_orders.iter().filter(|order| !known(order)).map(|order| UnrecognisedOrder {
                connection_id: connection.id,
                order: order.clone(),
                dismissed: connection.settled_orders.contains(&order.entry),
            })
        })
        .collect()
}

/// The user dismissed the unrecognised bank order `entry` of connection
/// `connection_id` (after checking the account): it is settled with the
/// next request. Returns whether there was such an entry.
pub fn dismiss(database: &mut Database, connection_id: u64, entry: &str) -> bool {
    let unrecognised =
        unrecognised(database).iter().any(|found| found.connection_id == connection_id && found.order.entry == entry);
    let connection = database.bank_connections.iter_mut().find(|connection| connection.id == connection_id);
    match connection {
        Some(connection) if unrecognised => {
            if !connection.settled_orders.iter().any(|settled| settled == entry) {
                connection.settled_orders.push(entry.to_owned());
            }
            true
        }
        _ => false,
    }
}

/// How many orders are open for the user to check: payment orders whose
/// outcome is unknown, and unrecognised bank orders not dismissed yet.
pub fn open_for_the_user(database: &Database) -> usize {
    let unknown = database.payment_orders().filter(|order| *order.state() == PaymentOrderState::Unknown).count();
    unknown + unrecognised(database).iter().filter(|found| !found.dismissed).count()
}

#[cfg(test)]
mod tests;
