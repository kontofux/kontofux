/* orders/held.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders on what the bank holds: changing, suspending or deleting a
//! standing order, changing or deleting a transfer on a later date.
//!
//! The held order is the one the listing handed to the app in its
//! reference ([`crate::held_ref`]), so the library prepares every one of
//! them offline, with what the bank wants named (the order's data where it
//! asks for them) and the app's reference for its record. The library
//! checks what the bank's parameters say: lead days, whether a change or
//! deletion may apply from a later execution, which schedule parts a change
//! may touch, the rhythms and days the bank allows. What it leaves to the
//! application is checked here: the payment parts of a standing order the
//! bank doesn't let a change touch.

use kontofux_banking::{BankError, RequestProblem, StandingOrderRequest};
use kontofux_fints_banking::blocking::{Bank, Store, Transport};
use kontofux_fints_banking::ops::{
    DeleteScheduledTransfer, DeleteStandingOrder, ModifyScheduledTransfer, ModifyStandingOrder, SuspendStandingOrder,
    Suspension,
};
use kontofux_fints_banking::{Account, AccountRef, Capabilities, Effective, PreparedOrder};
use kontofux_model::{
    Date, HeldPayment, HeldStandingOrder, HeldTransfer, StandingOrderChangeRules, StandingOrderSuspension,
};

use super::convert::{bank_schedule, invalid, order_ref, transfer_of, Payee};
use crate::errors::bank_error;
use crate::{held_ref, mapping, services};

/// Prepares the change of the standing order `held` of `account` to
/// `changed`, from its next execution or from `effective` on.
pub fn change_standing_order<T: Transport, S: Store>(
    bank: &mut Bank<T, S>,
    account: &Account,
    held: &HeldStandingOrder,
    changed: &StandingOrderRequest,
    effective: Option<Date>,
) -> Result<PreparedOrder<ModifyStandingOrder>, BankError> {
    let rules = change_rules(&bank.capabilities(), account)?;
    if let Some(part) = rules.refused_payment_part(&held.payment, &payment_of(changed)) {
        return Err(BankError::invalid_request(
            RequestProblem::NotChangeable(part),
            "the bank doesn't let this part of the standing order change",
        ));
    }
    let standing = held_ref::standing_order(AccountRef::from(account), &held.backend_ref)?;
    let transfer = transfer_of(&Payee::of_standing_order(changed))?;
    let schedule = bank_schedule(&changed.schedule)?;
    bank.prepare_change_standing_order(&standing, &transfer, schedule, bank_effective(effective)?)
        .map_err(|error| bank_error(&error))
}

/// Prepares the suspension of the standing order `held` of `account`.
pub fn suspend_standing_order<T: Transport, S: Store>(
    bank: &mut Bank<T, S>,
    account: &Account,
    held: &HeldStandingOrder,
    suspension: StandingOrderSuspension,
    reference: u64,
) -> Result<PreparedOrder<SuspendStandingOrder>, BankError> {
    let standing = held_ref::standing_order(AccountRef::from(account), &held.backend_ref)?;
    bank.prepare_suspend_standing_order(&standing, bank_suspension(suspension)?, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the deletion of the standing order `held` of `account`, at
/// once or from `effective` on.
pub fn delete_standing_order<T: Transport, S: Store>(
    bank: &mut Bank<T, S>,
    account: &Account,
    held: &HeldStandingOrder,
    effective: Option<Date>,
    reference: u64,
) -> Result<PreparedOrder<DeleteStandingOrder>, BankError> {
    let standing = held_ref::standing_order(AccountRef::from(account), &held.backend_ref)?;
    bank.prepare_delete_standing_order(&standing, bank_effective(effective)?, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the change of the transfer on a later date `held` of `account`
/// to `changed` on `date`.
pub fn change_scheduled<T: Transport, S: Store>(
    bank: &mut Bank<T, S>,
    account: &Account,
    held: &HeldTransfer,
    changed: &Payee<'_>,
    date: Date,
) -> Result<PreparedOrder<ModifyScheduledTransfer>, BankError> {
    let pending = held_ref::scheduled_transfer(AccountRef::from(account), &held.backend_ref)?;
    let transfer = transfer_of(changed)?;
    let date = mapping::bank_date(date).ok_or_else(|| invalid("the execution date"))?;
    bank.prepare_change_scheduled(&pending, &transfer, date).map_err(|error| bank_error(&error))
}

/// Prepares the deletion of the transfer on a later date `held` of
/// `account`.
pub fn delete_scheduled<T: Transport, S: Store>(
    bank: &mut Bank<T, S>,
    account: &Account,
    held: &HeldTransfer,
    reference: u64,
) -> Result<PreparedOrder<DeleteScheduledTransfer>, BankError> {
    let pending = held_ref::scheduled_transfer(AccountRef::from(account), &held.backend_ref)?;
    bank.prepare_delete_scheduled(&pending, Some(order_ref(reference)?)).map_err(|error| bank_error(&error))
}

/// What the bank lets a change of a standing order of `account` touch.
fn change_rules(capabilities: &Capabilities<'_>, account: &Account) -> Result<StandingOrderChangeRules, BankError> {
    services::of_account(capabilities, account)
        .standing_order_change_rules
        .ok_or_else(|| BankError::unsupported("changing standing orders"))
}

/// What a changed standing order pays, to hold it to the bank's rules for
/// changes.
fn payment_of(order: &StandingOrderRequest) -> HeldPayment {
    HeldPayment {
        payee_name: order.payee_name.clone(),
        payee_iban: order.payee_iban.clone(),
        payee_bic: order.payee_bic.clone(),
        amount: order.amount,
        purpose: order.purpose.clone(),
        end_to_end_reference: Some(order.end_to_end_reference.clone()),
    }
}

fn bank_effective(effective: Option<Date>) -> Result<Effective, BankError> {
    match effective {
        None => Ok(Effective::Now),
        Some(date) => mapping::bank_date(date).map(Effective::From).ok_or_else(|| invalid("the date it applies from")),
    }
}

fn bank_suspension(suspension: StandingOrderSuspension) -> Result<Suspension, BankError> {
    let suspension = match suspension {
        StandingOrderSuspension::Executions(count) => Suspension::times(count).ok(),
        StandingOrderSuspension::Until(date) => mapping::bank_date(date).map(Suspension::up_to),
    };
    suspension.ok_or_else(|| invalid("the suspension"))
}

/// The app's form of the suspension the library prepared; `None` for one
/// the app can't ask for (a yearly one, another amount, a later start).
pub fn neutral_suspension(suspension: &Suspension) -> Option<StandingOrderSuspension> {
    if suspension.is_yearly() || suspension.amount().is_some() || suspension.from().is_some() {
        return None;
    }
    match (suspension.count(), suspension.until()) {
        (Some(count), None) => Some(StandingOrderSuspension::Executions(count)),
        (None, Some(until)) => mapping::date(until).map(StandingOrderSuspension::Until),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspensions_go_to_the_library_and_come_back_the_same() {
        for app in
            [StandingOrderSuspension::Executions(3), StandingOrderSuspension::Until(Date::new(2027, 2, 1).unwrap())]
        {
            assert_eq!(neutral_suspension(&bank_suspension(app).unwrap()), Some(app));
        }
        assert!(bank_suspension(StandingOrderSuspension::Executions(0)).is_err());
        let yearly = Suspension::times(1).unwrap().every_year();
        assert_eq!(neutral_suspension(&yearly), None, "the app never asks for a yearly suspension");
    }

    #[test]
    fn a_change_or_deletion_applies_now_or_from_its_date() {
        assert_eq!(bank_effective(None).unwrap(), Effective::Now);
        let date = Date::new(2027, 3, 1).unwrap();
        assert_eq!(bank_effective(Some(date)).unwrap(), Effective::From(mapping::bank_date(date).unwrap()));
    }
}
