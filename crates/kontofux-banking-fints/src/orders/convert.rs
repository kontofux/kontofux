/* orders/convert.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The app's orders in the library's terms: transfers, amounts and
//! standing order schedules, and back.

use kontofux_banking::{BankError, BankErrorKind, PaymentRequest, StandingOrderRequest};
use kontofux_fints_banking::ops::{ScheduleUnit, StandingOrderSchedule as BankSchedule};
use kontofux_fints_banking::{Amount, Bic, Currency, Decimal, Iban, OrderRef, Transfer, VirtualDate};
use kontofux_model::{Date, Money, StandingOrderPeriod, StandingOrderSchedule};

use crate::mapping;

/// What a transfer pays, whatever kind of order sends it.
pub struct Payee<'a> {
    pub order_ref: u64,
    pub name: &'a str,
    pub iban: &'a str,
    pub bic: Option<&'a str>,
    pub amount: Money,
    pub purpose: &'a str,
    pub end_to_end_reference: &'a str,
}

impl<'a> Payee<'a> {
    pub fn of_payment(payment: &'a PaymentRequest) -> Self {
        Self {
            order_ref: payment.order_ref,
            name: &payment.payee_name,
            iban: &payment.payee_iban,
            bic: payment.payee_bic.as_deref(),
            amount: payment.amount,
            purpose: &payment.purpose,
            end_to_end_reference: &payment.end_to_end_reference,
        }
    }

    pub fn of_standing_order(order: &'a StandingOrderRequest) -> Self {
        Self {
            order_ref: order.order_ref,
            name: &order.payee_name,
            iban: &order.payee_iban,
            bic: order.payee_bic.as_deref(),
            amount: order.amount,
            purpose: &order.purpose,
            end_to_end_reference: &order.end_to_end_reference,
        }
    }
}

/// The library's transfer for `payee`, named by the app's reference.
pub fn transfer_of(payee: &Payee<'_>) -> Result<Transfer, BankError> {
    let iban = Iban::parse(payee.iban).map_err(|_| invalid("the payee's IBAN"))?;
    let mut transfer = Transfer::new(payee.name.to_owned(), iban, amount_of(payee.amount)?)
        .purpose(payee.purpose.to_owned())
        .end_to_end_id(payee.end_to_end_reference.to_owned())
        .reference(order_ref(payee.order_ref)?);
    if let Some(bic) = payee.bic {
        transfer = transfer.bic(Bic::parse(bic).map_err(|_| invalid("the payee's BIC"))?);
    }
    Ok(transfer)
}

/// The app's reference of an order as the library's.
pub fn order_ref(order_ref: u64) -> Result<OrderRef, BankError> {
    OrderRef::new(&order_ref.to_string()).map_err(|_| invalid("the order's reference"))
}

/// The app's money as the library's amount.
pub fn amount_of(money: Money) -> Result<Amount, BankError> {
    let currency = money.currency();
    let scale = u8::try_from(currency.exponent()).map_err(|_| invalid("the amount"))?;
    let value = Decimal::new(money.minor(), scale).map_err(|_| invalid("the amount"))?;
    Ok(Amount::new(value, Currency::new(currency.as_str()).map_err(|_| invalid("the amount"))?))
}

/// The app's schedule as the library's. A schedule without its first
/// execution can't be sent.
pub fn bank_schedule(schedule: &StandingOrderSchedule) -> Result<BankSchedule, BankError> {
    let first = schedule.first_execution.and_then(mapping::bank_date).ok_or_else(|| invalid("the first execution"))?;
    let bank = match schedule.period {
        StandingOrderPeriod::Monthly => BankSchedule::monthly(first, schedule.cycle, schedule.execution_day),
        StandingOrderPeriod::Weekly => BankSchedule::weekly(first, schedule.cycle, schedule.execution_day),
    }
    .map_err(|_| invalid("the schedule"))?;
    match schedule.last_execution {
        Some(last) => Ok(bank.until(mapping::bank_date(last).ok_or_else(|| invalid("the last execution"))?)),
        None => Ok(bank),
    }
}

/// A schedule the bank listed, as the app's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSchedule {
    pub schedule: StandingOrderSchedule,
    /// Whether the app's schedule says exactly what the bank's does: a
    /// virtual date such as 31 April is the month's last day for the app.
    pub exact: bool,
}

/// The library's `schedule` as the app's; `None` for a unit this adapter
/// doesn't know.
pub fn listed_schedule(schedule: &BankSchedule) -> Option<ListedSchedule> {
    let period = match schedule.unit() {
        ScheduleUnit::Monthly => StandingOrderPeriod::Monthly,
        ScheduleUnit::Weekly => StandingOrderPeriod::Weekly,
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    let (first, first_exact) = real_date(schedule.first())?;
    let (last, last_exact) = match schedule.last() {
        Some(last) => real_date(last).map(|(date, exact)| (Some(date), exact))?,
        None => (None, true),
    };
    Some(ListedSchedule {
        schedule: StandingOrderSchedule {
            period,
            cycle: schedule.every(),
            execution_day: schedule.day(),
            first_execution: Some(first),
            last_execution: last,
        },
        exact: first_exact && last_exact,
    })
}

/// A virtual date as a real one: itself where the day exists, else the
/// month's last day; and whether it was exact.
fn real_date(date: VirtualDate) -> Option<(Date, bool)> {
    if let Some(real) = date.to_date() {
        return mapping::date(real).map(|date| (date, true));
    }
    let first = Date::new(i32::from(date.year()), u32::from(date.month()), 1)?;
    let last = Date::new(first.year(), first.month(), first.days_in_month())?;
    Some((last, false))
}

pub fn invalid(what: &str) -> BankError {
    BankError::new(BankErrorKind::InvalidRequest, format!("{what} is invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(period: StandingOrderPeriod, day: u8, last: Option<Date>) -> StandingOrderSchedule {
        StandingOrderSchedule {
            period,
            cycle: 2,
            execution_day: day,
            first_execution: Date::new(2027, 1, 4),
            last_execution: last,
        }
    }

    #[test]
    fn schedules_go_to_the_library_and_come_back_the_same() {
        for app in [
            schedule(StandingOrderPeriod::Monthly, 99, None),
            schedule(StandingOrderPeriod::Monthly, 4, Date::new(2028, 3, 4)),
            schedule(StandingOrderPeriod::Weekly, 1, None),
        ] {
            let listed = listed_schedule(&bank_schedule(&app).unwrap()).unwrap();
            assert_eq!(listed, ListedSchedule { schedule: app.clone(), exact: true }, "{app:?}");
        }
    }

    #[test]
    fn a_schedule_without_start_or_outside_the_rules_is_refused() {
        let unstarted =
            StandingOrderSchedule { first_execution: None, ..schedule(StandingOrderPeriod::Monthly, 1, None) };
        assert_eq!(bank_schedule(&unstarted).unwrap_err().kind, BankErrorKind::InvalidRequest);
        let eighth_weekday = schedule(StandingOrderPeriod::Weekly, 8, None);
        assert!(bank_schedule(&eighth_weekday).is_err());
    }

    #[test]
    fn a_virtual_date_that_doesnt_exist_is_the_months_last_day_and_not_exact() {
        let april = BankSchedule::monthly(VirtualDate::new(2027, 4, 31).unwrap(), 1, 99).unwrap();
        let listed = listed_schedule(&april).unwrap();
        assert_eq!(listed.schedule.first_execution, Date::new(2027, 4, 30));
        assert!(!listed.exact);
    }
}
