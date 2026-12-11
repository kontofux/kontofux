/* mapping/balance.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says about an account with its balance (`HISAL`) and in the
//! user parameter data, beyond the booked and the available balance.
//!
//! An amount of zero says nothing and is left out, and so is a pending
//! balance that is the booked one: some banks send the balance including the
//! pending transactions in its place, which without any is the same.

use kontofux_fints_banking::ops::Balances;
use kontofux_fints_banking::{Account, AccountLimit, AccountLimitKind, Amount, Date as BankDate, SegmentId, Time};
use kontofux_model::extras::{keys, ExactAmount, Moment, Record, TimeOfDay};
use kontofux_model::BankExtras;

use super::{date, exact};

/// The orders whose limits are kept, with their numbers in
/// [`keys::LIMITED_ORDERS`]: SEPA transfers and instant ones.
const LIMITED_ORDERS: [(SegmentId, i64); 2] =
    [(SegmentId::from_static("HKCCS"), 1), (SegmentId::from_static("HKIPZ"), 2)];

/// What the bank says about `account`, whose balances are `balances`.
pub fn balance_details(balances: &Balances, account: &Account) -> BankExtras {
    let booked = balances.booked();
    let pending = balances.pending().filter(|pending| pending.amount() != booked.amount());
    let product = Some(balances.product_name()).filter(|name| !name.trim().is_empty()).or(account.product_name());
    let mut extras = BankExtras::builder();
    extras
        .put(keys::BALANCE_AT, moment(booked.date(), booked.time()))
        .put(keys::PENDING_BALANCE, pending.and_then(|pending| not_zero(Some(pending.amount()))))
        .put(keys::CREDIT_LINE, not_zero(balances.credit_line()))
        .put(keys::USED_AMOUNT, not_zero(balances.used()))
        .put(keys::OVERDRAFT, not_zero(balances.overdraft()))
        .put(keys::BOOKED_AT, balances.booked_at().and_then(|(day, time)| moment(day, time)))
        .put(keys::DUE_DATE, balances.due_date().and_then(date))
        .put(keys::SEIZABLE_AMOUNT, not_zero(balances.seizable()))
        .text(keys::PRODUCT_NAME, product);
    if let Some(pending) = pending.filter(|pending| not_zero(Some(pending.amount())).is_some()) {
        extras.put(keys::PENDING_AT, moment(pending.date(), pending.time()));
    }
    let of_account = account.limit().map(|limit| (limit, None));
    let of_orders = LIMITED_ORDERS
        .iter()
        .filter_map(|(segment, number)| account.transaction_limit(*segment).map(|limit| (limit, Some(*number))));
    extras.records(
        keys::ACCOUNT_LIMITS,
        of_account.into_iter().chain(of_orders).filter_map(|(limit, orders)| limit_record(limit, orders)).collect(),
    );
    extras.build()
}

/// `limit` for `orders`; `None` if the bank states neither an amount nor
/// the days.
fn limit_record(limit: AccountLimit, orders: Option<i64>) -> Option<Record> {
    let amount = limit.amount().and_then(exact);
    if amount.is_none() && limit.days().is_none() {
        return None;
    }
    let kind = match limit.kind() {
        AccountLimitKind::Order => 1,
        AccountLimitKind::Day => 2,
        AccountLimitKind::Week => 3,
        AccountLimitKind::Month => 4,
        AccountLimitKind::Days => 5,
        _ => 0,
    };
    let mut record = Record::builder();
    record
        .put(keys::LIMIT_KIND, kind)
        .put(keys::AMOUNT, amount)
        .put(keys::LIMIT_DAYS, limit.days().map(i64::from))
        .put(keys::LIMITED_ORDERS, orders);
    record.build()
}

fn not_zero(amount: Option<Amount>) -> Option<ExactAmount> {
    amount.and_then(exact).filter(|amount| !amount.value.is_zero())
}

/// A day with its time, where the bank gives one; FinTS times are the
/// bank's local ones.
fn moment(day: BankDate, time: Option<Time>) -> Option<Moment> {
    let time = time.and_then(|time| {
        let seconds = (u32::from(time.hour()) * 60 + u32::from(time.minute())) * 60 + u32::from(time.second());
        TimeOfDay::new(seconds, None).ok()
    });
    Some(Moment { date: date(day)?, time })
}
