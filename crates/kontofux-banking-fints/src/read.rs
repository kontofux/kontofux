/* read.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Balances and transactions of a login's accounts, in one dialog
//! (docs/architecture.md, "Sync and duplicate detection").
//!
//! Each account gets its own outcome: the bank may refuse one account and
//! serve the others. A failure that ends the dialog (a refused PIN, a lost
//! connection, a cancelled challenge) ends the operation: the accounts not
//! read yet get that failure, the ones read keep their data.
//!
//! Transactions are read for the requested range as far as the bank keeps
//! them (the range read goes back with them), and only what the bank
//! offers is asked for. A result that isn't all the bank holds (entries the
//! library couldn't read, an answer cut short) is reported with what was
//! read and marked incomplete, never as complete.

use kontofux_banking::types::{
    AccountData, AccountFetch, AccountFetchResult, Balance, ConnectionRef, DateRange, FetchRequest,
};
use kontofux_banking::{BankError, Operation};
use kontofux_fints_banking::ops::Balances;
use kontofux_fints_banking::{Account, Error, Period, Transactions};

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::LoginOperation;
use crate::mapping::{self, bank_date, money};
use crate::services;
use crate::store::Checkpoints;

/// Fetches what `fetch` asks for, one result per requested account in its
/// order.
///
/// # Errors
///
/// Why the operation couldn't start: the login can't be opened or the
/// bank refused the login.
pub fn fetch_account_data<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    fetch: &FetchRequest,
) -> Result<Vec<AccountFetchResult>, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let result = fetch_all(&mut login, fetch);
    login.finish();
    result
}

fn fetch_all<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    fetch: &FetchRequest,
) -> Result<Vec<AccountFetchResult>, BankError> {
    let outcomes = login.per_account(
        &fetch.accounts,
        |wanted| &wanted.account,
        |login, _, wanted, account| fetch_account(login, account, wanted),
    )?;
    Ok(fetch
        .accounts
        .iter()
        .zip(outcomes)
        .map(|(wanted, outcome)| AccountFetchResult { account: wanted.account.clone(), outcome })
        .collect())
}

/// The balances and transactions of `account` that `wanted` asks for and
/// the bank offers.
fn fetch_account<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
    wanted: &AccountFetch,
) -> Result<AccountData, Failure> {
    let offered = services::of_account(&login.bank.capabilities(), account);
    let mut data = AccountData::default();
    if wanted.balances && offered.balance.is_usable() {
        let balances = login.session().run(|bank, credentials| bank.balance(credentials, account));
        match balances {
            Ok(reply) => add_balances(&mut data, reply.value()),
            Err(Failure::Bank(Error::NotOffered(_))) => {}
            Err(failure) => return Err(failure),
        }
    }
    if let Some(range) = wanted.transactions.filter(|_| offered.transactions.is_usable()) {
        add_transactions(login, account, range, &mut data)?;
    }
    Ok(data)
}

/// The booked balance and the amount available, as of the booked
/// balance's date.
fn add_balances(data: &mut AccountData, balances: &Balances) {
    let booked = balances.booked();
    let date = mapping::date(booked.date());
    let mut balance = |amount| match money(amount) {
        Some(amount) => Some(Balance { amount, date }),
        None => {
            data.skipped_entries = data.skipped_entries.saturating_add(1);
            None
        }
    };
    let booked_balance = balance(booked.amount());
    let available_balance = balances.available().and_then(&mut balance);
    data.booked_balance = booked_balance;
    data.available_balance = available_balance;
}

/// The transactions of `account` in `range`: as far as the bank keeps
/// them, and marked incomplete if they aren't all it holds. A bank that
/// doesn't offer them for the account gives none.
fn add_transactions<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
    range: DateRange,
    data: &mut AccountData,
) -> Result<(), Failure> {
    let Some(period) = period(range) else {
        return Ok(());
    };
    let (read, incomplete) =
        match login.session().run(|bank, credentials| bank.transactions(credentials, account, period)) {
            Ok(reply) => (reply.into_value(), false),
            Err(Failure::Bank(Error::NotOffered(_))) => return Ok(()),
            Err(Failure::Bank(Error::Incomplete(incomplete))) => match incomplete.into_partial::<Transactions>() {
                Ok(partial) => {
                    log::warn!("the bank's transactions are incomplete; the part read is kept");
                    (partial.into_value(), true)
                }
                Err(incomplete) => return Err(Failure::Bank(Error::Incomplete(incomplete))),
            },
            Err(failure) => return Err(failure),
        };
    let mapped = mapping::transactions::transactions(&read);
    data.skipped_entries = data.skipped_entries.saturating_add(mapped.skipped);
    data.transactions = Some(mapped.entries);
    data.read_range = Some(read_range(&read.period(), range));
    data.incomplete = incomplete;
    Ok(())
}

/// The library's period for `range`; `None` for dates FinTS can't name.
fn period(range: DateRange) -> Option<Period> {
    let from = bank_date(range.from)?;
    match range.to {
        Some(to) => Some(Period::between(from, bank_date(to)?)),
        None => Some(Period::since(from)),
    }
}

/// The range the bank's answer covers, within the requested `range`: the
/// library starts later where the bank keeps transactions for a shorter
/// time, and leaves the end open (the bank's today).
fn read_range(period: &Period, range: DateRange) -> DateRange {
    let from = period.from().and_then(mapping::date).map_or(range.from, |from| from.max(range.from));
    let to = period.to().and_then(mapping::date).map(|to| range.to.map_or(to, |end| to.min(end)));
    DateRange { from, to: to.filter(|to| *to >= from) }
}

#[cfg(test)]
mod tests {
    use kontofux_model::Date;

    use super::*;

    fn day(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn bank(month: u32, day: u32) -> kontofux_fints_banking::Date {
        bank_date(self::day(month, day)).unwrap()
    }

    #[test]
    fn the_range_read_lies_within_the_one_asked_for() {
        let asked = DateRange { from: day(1, 1), to: Some(day(5, 20)) };
        let shortened = read_range(&Period::since(bank(3, 1)), asked);
        assert_eq!(shortened, DateRange { from: day(3, 1), to: None });
        assert!(shortened.lies_within(&asked));
        let closed = read_range(&Period::between(bank(1, 1), bank(5, 19)), asked);
        assert_eq!(closed, DateRange { from: day(1, 1), to: Some(day(5, 19)) });
        let beyond = read_range(&Period::between(bank(1, 1), bank(6, 1)), asked);
        assert_eq!(beyond.to, Some(day(5, 20)), "never beyond the end asked for");
        assert_eq!(read_range(&Period::all(), asked), DateRange { from: day(1, 1), to: None });
    }

    #[test]
    fn a_range_becomes_the_librarys_period() {
        assert_eq!(period(DateRange { from: day(1, 1), to: None }), Some(Period::since(bank(1, 1))));
        let closed = period(DateRange { from: day(1, 1), to: Some(day(5, 20)) });
        assert_eq!(closed, Some(Period::between(bank(1, 1), bank(5, 20))));
    }
}
