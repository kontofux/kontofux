/* mapping/extras/statement.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a statement says as a whole: its number, period, balances and
//! credit lines, the totals of its entries, the interest conditions, and whom
//! and which bank it names (the app leaves out what the account says itself).

use kontofux_fints_banking::statement::{Balance, BalanceKind, Statement, Totals};
use kontofux_model::extras::{keys, ExtrasBuilder, RecordBuilder};
use kontofux_model::Currency;

use super::super::{date, decimal, exact};
use super::details::{address, has_time, interest, moment, with, List};
use super::{put_lists, some_of};

/// Adds what `statement` says to `extras`; how many records there wasn't
/// room for.
pub(super) fn about(extras: &mut ExtrasBuilder, statement: &Statement) -> usize {
    let party = statement.account();
    let period = statement.period();
    extras
        .text(keys::STATEMENT_ID, statement.id())
        .text(keys::STATEMENT_NUMBER, statement.sequence())
        .text(keys::NOTES, statement.additional_information())
        .put(keys::PREPARED_AT, statement.created_at().and_then(moment))
        .put(keys::PERIOD_START, period.and_then(|period| moment(period.from())))
        .put(keys::PERIOD_END, period.and_then(|period| moment(period.to())))
        .put(keys::CURRENCY, statement.currency().and_then(|currency| Currency::new(currency.as_str()).ok()))
        .text(keys::NAME, party.name())
        .text(keys::IBAN, party.iban().map(|iban| iban.as_str()))
        .text(keys::BIC, party.bic().map(|bic| bic.as_str()))
        .text(keys::ACCOUNT_NUMBER, party.account_number())
        .text(keys::BANK_CODE, party.bank_code())
        .text(keys::ADDRESS, party.address().map(address).as_deref())
        .text(keys::BANK_NAME, party.bank_name())
        .text(keys::BANK_ADDRESS, party.bank_address().map(address).as_deref());

    let summary = statement.summary();
    extras.put(keys::NET_TOTAL, summary.and_then(|summary| summary.net()).and_then(decimal));
    let totals = summary.map(|summary| {
        let each = [(summary.all(), None), (summary.credits(), Some(1)), (summary.debits(), Some(2))];
        each.into_iter().filter_map(|(totals, side)| entry_totals(totals?, side)).collect()
    });
    let (balances, credit_lines) = balances(statement.balances());
    let (interest, interest_rates) = interest(statement.interest());
    let lists: [List; 5] = [
        (keys::BALANCES, balances),
        (keys::CREDIT_LINES, credit_lines),
        (keys::ENTRY_TOTALS, totals.unwrap_or_default()),
        (keys::INTEREST, interest),
        (keys::INTEREST_RATES, interest_rates),
    ];
    put_lists(extras, lists.into())
}

/// `totals` of the entries of a `side`; `None` if they say nothing.
fn entry_totals(totals: Totals, side: Option<i64>) -> Option<RecordBuilder> {
    let mut record = with(|record| {
        record
            .put(keys::COUNT, totals.count().and_then(|count| i64::try_from(count).ok()))
            .put(keys::SUM, totals.sum().and_then(decimal));
    });
    if record.is_empty() {
        return None;
    }
    record.put(keys::SIDE, side);
    Some(record)
}

/// The balances, and their credit lines with the number of theirs.
fn balances(balances: &[Balance]) -> (Vec<RecordBuilder>, Vec<RecordBuilder>) {
    let mut lines = Vec::new();
    let records = balances.iter().zip(1..).map(|(balance, number)| {
        lines.extend(balance.credit_lines().iter().map(|line| {
            with(|record| {
                record
                    .put(keys::BALANCE_NUMBER, some_of(number))
                    .put(keys::AMOUNT, line.amount().and_then(exact))
                    .text(keys::LABEL, line.kind())
                    .put(keys::DAY, line.date().and_then(date))
                    .mark(keys::IN_BALANCE, line.is_included());
            })
        }));
        with(|record| {
            record
                .put(keys::BALANCE_KIND, kind_number(balance.kind()))
                .put(keys::AMOUNT, exact(balance.amount()))
                .put(keys::DAY, balance.date().and_then(date))
                .put(keys::AS_OF, balance.date_time().filter(has_time).and_then(moment));
        })
    });
    (records.collect(), lines)
}

/// The number of `kind` in [`keys::BALANCE_KIND`].
fn kind_number(kind: BalanceKind) -> i64 {
    match kind {
        BalanceKind::Opening => 1,
        BalanceKind::Closing => 2,
        BalanceKind::InterimOpening => 3,
        BalanceKind::InterimClosing => 4,
        BalanceKind::Interim => 5,
        BalanceKind::Available => 6,
        BalanceKind::ForwardAvailable => 7,
        BalanceKind::Expected => 8,
        _ => 9,
    }
}
