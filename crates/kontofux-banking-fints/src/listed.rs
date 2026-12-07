/* listed.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders the bank holds for an account, as it lists them: standing
//! orders and transfers on a later date not executed yet. Changing,
//! suspending or deleting one is an order ([`crate::orders`]).
//!
//! What each pays is what the library read from the pain.001 document the
//! bank lists it with. An order Kontofux can't read (an unknown schedule, a
//! document the library couldn't read, an amount not in euro cents) is
//! left out with a warning rather than shown wrong; so are orders beyond
//! what one answer may carry. Each order comes with its reference
//! ([`crate::held_ref`]), which names it in a later change, suspension or
//! deletion; one the bank listed without an id has none and can't be acted
//! on. Where the bank doesn't say whether an order may be changed,
//! suspended or deleted, it decides when asked.

use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::validate::MAX_HELD_ORDERS;
use kontofux_banking::{BankError, Event, LeftOut, Operation, ScheduledTransfer, StandingOrder};
use kontofux_fints_banking::ops::{PendingTransfer, StandingOrder as BankStanding};
use kontofux_fints_banking::{Account, Error, Listed, Payment};
use kontofux_model::{Availability, HeldPayment};

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::LoginOperation;
use crate::orders::listed_schedule;
use crate::store::Checkpoints;
use crate::{held_ref, identity, mapping};

/// The standing orders the bank holds for `account`.
///
/// # Errors
///
/// Why they couldn't be listed: the login can't be opened, the bank
/// refused the login, doesn't offer the listing
/// ([`kontofux_banking::BankErrorKind::Unsupported`]) or refused it.
pub fn standing_orders<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    account: &AccountRef,
) -> Result<Vec<StandingOrder>, BankError> {
    list(connector, op, connection, account, |login, account| {
        let listed = login.session().run(|bank, credentials| bank.standing_orders(credentials, account));
        Ok(partial(login.op(), listed)?
            .iter()
            .map(|order| standing_order(order, &identity::account_ref(account)))
            .collect())
    })
}

/// The transfers on a later date the bank holds for `account`, not
/// executed yet.
///
/// # Errors
///
/// As [`standing_orders`].
pub fn scheduled_transfers<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    account: &AccountRef,
) -> Result<Vec<ScheduledTransfer>, BankError> {
    list(connector, op, connection, account, |login, account| {
        let listed = login.session().run(|bank, credentials| bank.scheduled_transfers(credentials, account));
        let account = identity::account_ref(account);
        Ok(partial(login.op(), listed)?.iter().map(|pending| scheduled_transfer(pending, &account)).collect())
    })
}

/// Lists with `read` what the bank holds for `wanted`, in one operation;
/// leaves out what can't be read, with a warning.
fn list<C: Connector, T>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    wanted: &AccountRef,
    read: impl FnOnce(&mut LoginOperation<'_, C>, &Account) -> Result<Vec<Option<T>>, Failure>,
) -> Result<Vec<T>, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let listed = list_in(&mut login, wanted, read);
    login.finish();
    let listed = listed?;
    let read_count = listed.iter().filter(|order| order.is_some()).count();
    let unreadable = listed.len() - read_count;
    let mut orders: Vec<T> = listed.into_iter().flatten().collect();
    if orders.len() > MAX_HELD_ORDERS {
        let count = u32::try_from(orders.len() - MAX_HELD_ORDERS).unwrap_or(u32::MAX);
        orders.truncate(MAX_HELD_ORDERS);
        op.emit(Event::LeftOut(LeftOut::OrdersBeyondLimit { count }));
    }
    if unreadable > 0 {
        let count = u32::try_from(unreadable).unwrap_or(u32::MAX);
        op.emit(Event::LeftOut(LeftOut::UnreadableOrders { count }));
    }
    Ok(orders)
}

fn list_in<C: Connector, T>(
    login: &mut LoginOperation<'_, C>,
    wanted: &AccountRef,
    read: impl FnOnce(&mut LoginOperation<'_, C>, &Account) -> Result<Vec<Option<T>>, Failure>,
) -> Result<Vec<Option<T>>, BankError> {
    login.log_in()?;
    let accounts = login.accounts()?;
    let account = identity::resolve_account(&accounts, wanted)?.clone();
    Ok(read(login, &account)?)
}

/// The orders of a listing, or those of a listing cut short (with a
/// warning).
fn partial<V: 'static>(
    op: &Operation,
    listed: Result<kontofux_fints_banking::Reply<Vec<V>>, Failure>,
) -> Result<Vec<V>, Failure> {
    match listed {
        Ok(reply) => Ok(reply.into_value()),
        Err(Failure::Bank(Error::Incomplete(incomplete))) => match incomplete.into_partial::<Vec<V>>() {
            Ok(partial) => {
                op.emit(Event::LeftOut(LeftOut::OrdersCutShort));
                Ok(partial.into_value())
            }
            Err(incomplete) => Err(Failure::Bank(Error::Incomplete(incomplete))),
        },
        Err(failure) => Err(failure),
    }
}

/// Whether the bank lets an order be acted on, as it listed it.
fn availability(allowed: Option<bool>) -> Availability {
    match allowed {
        Some(true) => Availability::Offered,
        Some(false) => Availability::NotOffered,
        None => Availability::BankDecides,
    }
}

/// The app's form of a listed standing order; `None` if it can't be read.
fn standing_order(listed: &Listed<BankStanding>, account: &AccountRef) -> Option<StandingOrder> {
    let order = listed.order();
    let schedule = listed_schedule(order.schedule())?;
    let payment = held_payment(listed)?;
    let backend_ref = held_ref::of_standing_order(order);
    let named = |allowed| if backend_ref.is_some() { availability(allowed) } else { Availability::NotOffered };
    Some(StandingOrder {
        account: account.clone(),
        payment,
        schedule: schedule.schedule,
        suspended: order.suspension().is_some(),
        // A change names a new schedule in the app's terms: one Kontofux can
        // only approximate (31 April) can't be changed.
        change: if schedule.exact { named(order.changeable()) } else { Availability::NotOffered },
        suspend: named(order.suspendable()),
        delete: named(order.deletable()),
        backend_ref,
    })
}

/// The app's form of a listed transfer on a later date; `None` if it can't
/// be read or names no date.
fn scheduled_transfer(listed: &Listed<PendingTransfer>, account: &AccountRef) -> Option<ScheduledTransfer> {
    let order = listed.order();
    let execution_date = listed.execution_date().and_then(mapping::date)?;
    let payment = held_payment(listed)?;
    let backend_ref = held_ref::of_scheduled_transfer(order);
    let named = |allowed| if backend_ref.is_some() { availability(allowed) } else { Availability::NotOffered };
    Some(ScheduledTransfer {
        account: account.clone(),
        payment,
        execution_date,
        change: named(order.changeable()),
        delete: named(order.deletable()),
        backend_ref,
    })
}

/// What a listed order pays, as the app keeps it; `None` where the
/// library couldn't read its document.
fn held_payment<O>(listed: &Listed<O>) -> Option<HeldPayment> {
    let Some(payment) = listed.payment() else {
        if let Some(problem) = listed.problem() {
            log::info!("a listed order's document can't be read: {problem:?}");
        }
        return None;
    };
    paid(payment)
}

/// `payment` as the app keeps a held order's; `None` for an amount the app
/// can't represent exactly or that isn't positive.
fn paid(payment: &Payment) -> Option<HeldPayment> {
    let amount = mapping::money(payment.amount()).filter(|amount| amount.minor() > 0)?;
    Some(HeldPayment {
        payee_name: payment.name().to_owned(),
        payee_iban: payment.iban().as_str().to_owned(),
        payee_bic: payment.bic().map(|bic| bic.as_str().to_owned()),
        amount,
        purpose: payment.purpose().unwrap_or_default().to_owned(),
        end_to_end_reference: payment.end_to_end_id().map(str::to_owned),
    })
}
