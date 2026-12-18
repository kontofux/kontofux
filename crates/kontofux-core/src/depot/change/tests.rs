/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::depot::{EntrySource, PaymentLink, Trade};
use crate::{BankExtras, Quantity, QuantityKind};

const FUND: u64 = 10;
const SHARE: u64 = 11;

/// The period of the worked example: since 28 November.
fn start() -> Date {
    Date::new(2026, 11, 28).unwrap()
}

fn end() -> Date {
    Date::new(2026, 12, 18).unwrap()
}

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn statement(as_of: Date, total: Option<i64>, held: &[(u64, &str)]) -> Statement {
    Statement {
        as_of,
        total: total.map(eur),
        incomplete: false,
        quantities: held.iter().map(|&(security, quantity)| (security, dec(quantity))).collect(),
    }
}

fn entry(id: u64, security_id: u64, date: Date, kind: EntryKind) -> SecurityEntry {
    SecurityEntry {
        id,
        account_id: 2,
        security_id,
        date,
        settlement_date: Some(date),
        kind,
        payment: PaymentLink::Open,
        source: EntrySource::Manual,
        state: EntryState::Counted,
        note: None,
        extras: BankExtras::default(),
    }
}

fn units(quantity: &str) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: dec(quantity) }
}

fn trade(quantity: &str, settlement: Option<i64>) -> Trade {
    Trade { quantity: units(quantity), price: None, settlement: settlement.map(eur), fees: None, taxes: None }
}

fn buy(id: u64, security_id: u64, date: Date, quantity: &str, settlement: Option<i64>) -> SecurityEntry {
    entry(id, security_id, date, EntryKind::Buy(trade(quantity, settlement)))
}

fn sell(id: u64, security_id: u64, date: Date, quantity: &str, settlement: Option<i64>) -> SecurityEntry {
    entry(id, security_id, date, EntryKind::Sell(trade(quantity, settlement)))
}

fn no_payment(_: u64) -> Option<Money> {
    None
}

fn change(statements: &[Statement], entries: &[SecurityEntry]) -> DepotChange {
    securities_change(statements, entries, &no_payment, start(), end())
}

/// The depot of the concept's example: worth 21.027,70 € before the
/// period, 22.140,00 € now, fund units for 500,00 € bought in it.
fn example() -> (Vec<Statement>, Vec<SecurityEntry>) {
    let statements = vec![
        statement(day(11, 20), Some(2_090_000), &[(FUND, "200")]),
        statement(day(11, 27), Some(2_102_770), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_214_000), &[(FUND, "205")]),
    ];
    (statements, vec![buy(1, FUND, day(12, 1), "5", Some(50_000))])
}

#[test]
fn the_example_gains_612_30_euros_to_the_cent() {
    let (statements, entries) = example();

    let change = change(&statements, &entries);

    let values = Values {
        start: eur(2_102_770),
        start_day: Some(day(11, 27)),
        end: eur(2_214_000),
        end_day: Some(day(12, 16)),
        before: eur(0),
    };
    assert_eq!(change.values, Ok(values));
    assert_eq!(change.trades, Ok(Trades { bought: eur(50_000), sold: eur(0), gain: eur(61_230) }));
}

#[test]
fn without_a_total_in_the_14_days_before_nothing_is_known() {
    let statements = vec![
        statement(day(11, 13), Some(2_000_000), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_214_000), &[(FUND, "205")]),
    ];
    let entries = [buy(1, FUND, day(12, 1), "5", Some(50_000))];

    let change = change(&statements, &entries);

    assert_eq!(change.values, Err(Unknown::NoEarlierValue));
    assert_eq!(change.trades, Err(Unknown::NoEarlierValue));
}

#[test]
fn a_statement_14_days_before_still_counts_with_its_day() {
    let statements = vec![
        statement(day(11, 14), Some(2_000_000), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_214_000), &[(FUND, "205")]),
    ];
    let entries = [buy(1, FUND, day(12, 1), "5", Some(50_000))];

    let change = change(&statements, &entries);

    assert_eq!(change.values.map(|values| values.start_day), Ok(Some(day(11, 14))));
    assert_eq!(change.trades.map(|trades| trades.gain), Ok(eur(164_000)));
}

#[test]
fn a_new_depot_whose_entries_explain_all_it_holds_started_from_nothing() {
    let statements = vec![statement(day(12, 16), Some(51_000), &[(FUND, "5")])];
    let entries = [buy(1, FUND, day(12, 1), "5", Some(50_000))];

    let change = change(&statements, &entries);

    let values =
        Values { start: eur(0), start_day: None, end: eur(51_000), end_day: Some(day(12, 16)), before: eur(0) };
    assert_eq!(change.values, Ok(values));
    assert_eq!(change.trades.map(|trades| trades.gain), Ok(eur(1_000)));
}

#[test]
fn a_depot_with_older_entries_or_holdings_did_not_start_from_nothing() {
    let statements = vec![statement(day(12, 16), Some(51_000), &[(FUND, "5")])];
    let older = [buy(1, FUND, day(10, 1), "2", Some(20_000)), buy(2, FUND, day(12, 1), "3", Some(30_000))];
    assert_eq!(change(&statements, &older).values, Err(Unknown::NoEarlierValue), "an entry before");

    let listed =
        vec![statement(day(10, 1), Some(0), &[(FUND, "2")]), statement(day(12, 16), Some(51_000), &[(FUND, "5")])];
    let since = [buy(1, FUND, day(12, 1), "5", Some(50_000))];
    assert_eq!(change(&listed, &since).values, Err(Unknown::NoEarlierValue), "a statement listed some");

    let unexplained = [buy(1, FUND, day(12, 1), "4", Some(40_000))];
    assert_eq!(change(&statements, &unexplained).values.map(|values| values.start), Ok(eur(0)));
    assert_eq!(change(&statements, &unexplained).trades, Err(Unknown::Unexplained));
}

#[test]
fn without_a_newer_total_the_day_of_the_last_prices_is_named() {
    let statements = vec![statement(day(11, 20), Some(2_090_000), &[(FUND, "200")])];

    assert_eq!(change(&statements, &[]), DepotChange::unknown(Unknown::NoNewPrices(Some(day(11, 20)))));
    assert_eq!(change(&[], &[buy(1, FUND, day(12, 1), "5", None)]), DepotChange::unknown(Unknown::NoNewPrices(None)));
    let without_total = vec![statement(day(12, 1), None, &[(FUND, "200")])];
    assert_eq!(change(&without_total, &[]), DepotChange::unknown(Unknown::NoNewPrices(None)));
}

#[test]
fn a_statement_after_the_period_is_not_the_end() {
    let (mut statements, entries) = example();
    statements.push(statement(day(12, 20), Some(9_999_900), &[(FUND, "205")]));

    let change = change(&statements, &entries);

    assert_eq!(change.values.map(|values| values.end), Ok(eur(2_214_000)));
}

#[test]
fn an_incomplete_statement_at_either_end_leaves_everything_unknown() {
    let (statements, entries) = example();
    for incomplete in [1, 2] {
        let mut statements = statements.clone();
        statements[incomplete].incomplete = true;

        assert_eq!(change(&statements, &entries), DepotChange::unknown(Unknown::Incomplete), "{incomplete}");
    }
}

#[test]
fn quantities_the_entries_do_not_explain_leave_only_the_gain_unknown() {
    let (statements, _) = example();

    let change = change(&statements, &[]);

    assert_eq!(change.values.map(|values| values.end), Ok(eur(2_214_000)));
    assert_eq!(change.trades, Err(Unknown::Unexplained));
}

#[test]
fn purchases_missing_from_long_ago_do_not_matter() {
    // The entries hold only the 5 units bought in the period; the 200
    // before came without entries.
    let (statements, entries) = example();

    assert!(change(&statements, &entries).trades.is_ok());
}

#[test]
fn securities_transferred_in_or_out_leave_the_gain_unknown() {
    let (statements, mut entries) = example();
    let mut statements = statements;
    statements[2].quantities.insert(SHARE, dec("3"));
    entries.push(entry(2, SHARE, day(12, 2), EntryKind::TransferIn { quantity: units("3"), cost: Some(eur(9_000)) }));

    let change = change(&statements, &entries);

    assert!(change.values.is_ok());
    assert_eq!(change.trades, Err(Unknown::Transferred));
}

#[test]
fn a_trade_without_its_amount_takes_the_linked_payment_or_is_unknown() {
    let (statements, _) = example();
    let mut purchase = buy(1, FUND, day(12, 1), "5", None);

    assert_eq!(change(&statements, std::slice::from_ref(&purchase)).trades, Err(Unknown::AmountMissing));
    purchase.payment = PaymentLink::Matched(77);
    let paid = |transaction: u64| (transaction == 77).then_some(eur(50_000));
    let change = securities_change(&statements, &[purchase], &paid, start(), end());
    assert_eq!(change.trades.map(|trades| trades.gain), Ok(eur(61_230)));
}

#[test]
fn sales_count_with_what_they_brought() {
    let statements = vec![
        statement(day(11, 27), Some(2_102_770), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_000_000), &[(FUND, "190")]),
    ];
    let entries = [sell(1, FUND, day(12, 3), "10", Some(105_000))];

    let trades = change(&statements, &entries).trades.unwrap();

    assert_eq!((trades.bought, trades.sold, trades.gain), (eur(0), eur(105_000), eur(2_230)));
}

#[test]
fn trades_around_both_statement_days_count_by_the_cut_the_bank_uses() {
    // Bought on 26 Nov, settled on 30 Nov: the settlement-based statement
    // of 27 Nov doesn't hold it yet; a trade-based one does.
    let mut early = buy(1, FUND, day(11, 26), "5", Some(50_000));
    early.settlement_date = Some(day(11, 30));
    // Bought on 15 Dec, settled on 17 Dec.
    let mut late = buy(2, FUND, day(12, 15), "1", Some(10_000));
    late.settlement_date = Some(day(12, 17));
    let entries = [early, late];
    let statements = |before: &str, after: &str| {
        vec![
            statement(day(11, 27), Some(2_102_770), &[(FUND, before)]),
            statement(day(12, 16), Some(2_214_000), &[(FUND, after)]),
        ]
    };

    let settled = change(&statements("200", "205"), &entries).trades.unwrap();
    assert_eq!(settled.bought, eur(50_000), "settlement-based: the early one in, the late one not yet");
    let traded = change(&statements("205", "206"), &entries).trades.unwrap();
    assert_eq!(traded.bought, eur(10_000), "trade-based: the early one before, the late one in");
    assert_eq!(change(&statements("200", "207"), &entries).trades, Err(Unknown::Unexplained));
}

#[test]
fn a_split_between_the_statements_is_explained() {
    let statements = vec![
        statement(day(11, 27), Some(100_000), &[(SHARE, "10")]),
        statement(day(12, 16), Some(110_000), &[(SHARE, "41")]),
    ];
    let entries =
        [entry(1, SHARE, day(12, 2), EntryKind::Split { new: 4, old: 1 }), buy(2, SHARE, day(12, 5), "1", Some(2_500))];

    let trades = change(&statements, &entries).trades.unwrap();

    assert_eq!((trades.bought, trades.gain), (eur(2_500), eur(7_500)));
}

#[test]
fn excluded_entries_do_not_count() {
    let (statements, mut entries) = example();
    let mut wrong = buy(2, FUND, day(12, 2), "100", Some(1_000_000));
    wrong.state = EntryState::Excluded;
    entries.push(wrong);

    assert_eq!(change(&statements, &entries).trades.map(|trades| trades.gain), Ok(eur(61_230)));
}

#[test]
fn a_depot_that_never_held_anything_changed_by_nothing() {
    let change = change(&[], &[]);

    assert_eq!(change.values.map(|values| (values.start, values.end)), Ok((eur(0), eur(0))));
    assert_eq!(change.trades.map(|trades| trades.gain), Ok(eur(0)));
}

#[test]
fn values_in_different_currencies_are_not_compared() {
    let (mut statements, entries) = example();
    statements[2].total = Some(Money::from_minor(2_214_000, Currency::new("USD").unwrap()));

    assert_eq!(change(&statements, &entries), DepotChange::unknown(Unknown::Currencies));
}

#[test]
fn trades_between_the_earlier_statement_and_the_periods_start_are_not_part_of_its_change() {
    // The statement of 24 November; 5 units bought on 25 November, before
    // the period of 28 November; 1 more in it.
    let statements = vec![
        statement(day(11, 24), Some(2_000_000), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_224_000), &[(FUND, "206")]),
    ];
    let entries = [buy(1, FUND, day(11, 25), "5", Some(50_000)), buy(2, FUND, day(12, 3), "1", Some(10_000))];

    let change = change(&statements, &entries);

    let values = change.values.unwrap();
    assert_eq!(values.start_day, Some(day(11, 24)));
    assert_eq!(values.before, eur(50_000), "bought before the period");
    assert_eq!(change.trades.unwrap().gain, eur(2_224_000 - 2_000_000 - 60_000), "since 24 November");
    assert_eq!(values.change(), Ok(eur(2_224_000 - 2_000_000 - 50_000)), "the period's part");
}

#[test]
fn unknown_trades_before_the_period_leave_its_change_unknown() {
    let statements = vec![
        statement(day(11, 24), Some(2_000_000), &[(FUND, "200")]),
        statement(day(12, 16), Some(2_224_000), &[(FUND, "205")]),
    ];
    let without_amount = [buy(1, FUND, day(11, 25), "5", None)];
    assert_eq!(change(&statements, &without_amount).values, Err(Unknown::AmountMissing));

    // Nothing between the statement and the period: nothing to know.
    let later = [buy(1, FUND, day(12, 1), "5", None)];
    assert_eq!(change(&statements, &later).values.map(|values| values.before), Ok(eur(0)));
}
