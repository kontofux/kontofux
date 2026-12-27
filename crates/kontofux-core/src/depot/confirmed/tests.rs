/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The worked example (a savings plan of 36 months of which the bank sends
// the last three purchases) and every rule of when a gain is known.

use super::*;
use crate::depot::calc::{self, CostSource};
use crate::depot::{DepotSnapshot, EntryDraft, EntryKind, PaymentLink, SecurityDraft, SnapshotPosition, Trade};
use crate::{AccountType, BankExtras, Currency, PriceUnit, Quantity, QuantityKind, SecurityPrice};

const DEPOT: u64 = 1;

fn day(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn units(count: i64) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: Decimal::new(count, 0).unwrap() }
}

fn trade(count: i64, price: i64) -> Trade {
    Trade { quantity: units(count), price: None, settlement: Some(eur(count * price)), fees: None, taxes: None }
}

fn buy(count: i64, price: i64) -> EntryKind {
    EntryKind::Buy(trade(count, price))
}

fn sell(count: i64, price: i64) -> EntryKind {
    EntryKind::Sell(trade(count, price))
}

/// A depot (1) and a security in it.
fn depot() -> (Database, u64) {
    let mut database = Database::empty();
    assert_eq!(database.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0)), DEPOT);
    let etf = security(&mut database, "World ETF");
    (database, etf)
}

fn security(database: &mut Database, name: &str) -> u64 {
    database
        .add_security(SecurityDraft {
            isin: None,
            wkn: None,
            name: name.into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::Units,
            kind: None,
        })
        .unwrap()
}

/// An entry the user makes, settled two days later.
fn enter(database: &mut Database, security_id: u64, date: Date, kind: EntryKind) -> u64 {
    let settlement_date = Some(date.add_days(2));
    let draft = EntryDraft { security_id, date, settlement_date, kind, payment: PaymentLink::Open, note: None };
    database.add_security_entry(DEPOT, draft).unwrap()
}

/// A movement the bank sent, settled two days later.
fn from_bank(database: &mut Database, security_id: u64, date: Date, kind: EntryKind) -> u64 {
    let id = enter(database, security_id, date, kind);
    let entry = database.security_entries.iter_mut().find(|entry| entry.id == id).unwrap();
    entry.source = EntrySource::Bank { key: [7; 16], occurrence: u32::try_from(id).unwrap() };
    id
}

/// The bank's statement of `as_of`: securities, how many units, and the
/// average purchase price and price in cents.
fn statement(database: &mut Database, as_of: Date, positions: &[(u64, i64, Option<i64>, i64)]) {
    let price =
        |cents| SecurityPrice { value: Decimal::new(cents, 2).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) };
    let positions = positions.iter().map(|&(security_id, count, average, current)| SnapshotPosition {
        security_id,
        quantity: units(count),
        price: Some(price(current)),
        price_date: None,
        value: Some(eur(count * current)),
        bank_cost_price: average.map(price),
        bank_purchase_date: None,
        extras: BankExtras::default(),
    });
    let snapshot = DepotSnapshot {
        account_id: DEPOT,
        as_of,
        as_of_minutes: None,
        source: SnapshotSource::Bank,
        total: None,
        incomplete: false,
        positions: positions.collect(),
        extras: BankExtras::default(),
    };
    database.add_depot_snapshot(snapshot).unwrap();
}

fn figures(database: &Database, security_id: u64) -> PositionFigures {
    database.depot_position(DEPOT, security_id).unwrap().unwrap()
}

/// What it realised in all and in `year`.
fn realised(database: &Database, security_id: u64, year: i32) -> (Realised, Realised) {
    database.position_realised(DEPOT, &figures(database, security_id), year)
}

/// The plan's purchases: 10 units on the 5th of each month from January
/// 2024 to December 2026, at 60 €, 61 €, … 95 €.
fn plan() -> Vec<(Date, EntryKind)> {
    (0..36)
        .map(|i| (day(2024 + i / 12, u32::try_from(i % 12 + 1).unwrap(), 5), buy(10, 6_000 + 100 * i64::from(i))))
        .collect()
}

/// The plan as a bank delivers it when it is set up in December 2026: the
/// last three purchases, the holdings of 10 December, a sale of 20 units at
/// 96 € on the 14th and the holdings after it. Before it 360 units cost
/// 27.900 € (on average 77,50 €), afterwards 340 cost 26.690 € (78,50 €).
fn plan_from_the_bank() -> (Database, u64) {
    let (mut database, etf) = depot();
    for (date, kind) in plan().split_off(33) {
        from_bank(&mut database, etf, date, kind);
    }
    statement(&mut database, day(2026, 12, 10), &[(etf, 360, Some(7_750), 9_600)]);
    from_bank(&mut database, etf, day(2026, 12, 14), sell(20, 9_600));
    statement(&mut database, day(2026, 12, 17), &[(etf, 340, Some(7_850), 9_600)]);
    (database, etf)
}

#[test]
fn a_sale_from_a_plan_older_than_the_bank_s_movements_has_no_gain() {
    let (database, etf) = plan_from_the_bank();

    // First in, first out over the three known purchases alone: 1.920 € -
    // 930 € - 940 € (the purchases at 93 € and 94 €).
    let alone = calc::fifo(database.security_entries(DEPOT), etf, Currency::EUR).unwrap();
    assert_eq!(alone.realised_gain(), Ok(Some(eur(5_000))));

    let figures = figures(&database, etf);
    assert_eq!((figures.ledger.disposals[0].cost, figures.ledger.disposals[0].gain), (None, None));
    assert_eq!(figures.ledger.disposals[0].proceeds, Some(eur(192_000)));
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
    // The bank's average price tells what is held cost: 32.640 € - 26.690 €.
    assert_eq!((figures.cost_basis.source, figures.cost_basis.cost), (CostSource::Bank, Some(eur(2_669_000))));
    assert_eq!(figures.unrealised.unwrap().amount, eur(595_000));
    assert!(figures.only_from_bank && !figures.needs_attention());
}

#[test]
fn with_every_purchase_the_sale_of_the_plan_has_its_gain() {
    let (mut database, etf) = plan_from_the_bank();
    for (date, kind) in plan().into_iter().take(33) {
        enter(&mut database, etf, date, kind);
    }

    // 1.920 € - 600 € - 610 €: the oldest purchases.
    let gain = Realised::Known(eur(71_000));
    assert_eq!(realised(&database, etf, 2026), (gain, gain));
    assert_eq!(realised(&database, etf, 2025), (gain, Realised::NoSales));
    // Now one missing in the middle is a difference the user can clear up.
    let missing = database.security_entries(DEPOT).find(|entry| entry.date == day(2025, 6, 5)).unwrap().id;
    database.remove_security_entry(missing).unwrap();
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
    assert!(figures(&database, etf).needs_attention());
}

#[test]
fn what_the_bank_s_average_price_adds_counts_for_the_sale() {
    let (mut database, etf) = plan_from_the_bank();
    let estimate = database.bank_average_estimate(DEPOT, etf).unwrap();
    assert_eq!(estimate.date, day(2026, 10, 4), "before the oldest purchase known");
    database.add_security_entry(DEPOT, estimate).unwrap();

    // 1.920 € - 20 × 78,50 €.
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(35_000)));
}

#[test]
fn a_missing_older_stock_entered_as_of_today_doesn_t_explain_an_earlier_sale() {
    // Entered before the next statement, or on its day.
    for entered in [day(2026, 12, 20), day(2026, 12, 28)] {
        let (mut database, etf) = plan_from_the_bank();
        let older = EntryKind::TransferIn { quantity: units(330), cost: Some(eur(2_500_000)) };
        enter(&mut database, etf, entered, older);
        statement(&mut database, day(2026, 12, 28), &[(etf, 340, Some(7_850), 9_600)]);

        assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal), "{entered:?}");
        let unknown = (Realised::Unknown, Realised::Unknown);
        assert_eq!(realised(&database, etf, 2026), unknown, "not +50 €: {entered:?}");
    }
}

#[test]
fn a_position_bought_and_sold_within_the_bank_s_movements_keeps_its_gain() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    statement(&mut database, day(2026, 12, 10), &[(etf, 6, None, 9_600)]);
    let gain = Realised::Known(eur(1_200));
    assert_eq!(realised(&database, etf, 2026), (gain, gain));

    // Another sale the statement doesn't count yet: the newest agrees.
    from_bank(&mut database, etf, day(2026, 12, 10), sell(6, 9_600));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(3_000)));

    // The bank lists it no longer, as the entries say.
    statement(&mut database, day(2026, 12, 14), &[]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(3_000)));
}

#[test]
fn a_sale_no_statement_counts_yet_is_as_unknown_as_what_was_held() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 12, 5), buy(10, 9_500));
    statement(&mut database, day(2026, 12, 10), &[(etf, 360, None, 9_600)]);
    from_bank(&mut database, etf, day(2026, 12, 14), sell(10, 9_600));
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
}

#[test]
fn a_purchase_missing_since_a_sale_leaves_the_sale_its_gain() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    statement(&mut database, day(2026, 11, 9), &[(etf, 6, None, 9_600)]);
    // The holdings show a purchase whose movement hasn't come yet.
    statement(&mut database, day(2026, 12, 9), &[(etf, 16, None, 9_600)]);

    assert!(matches!(figures(&database, etf).quantity_match, Some(QuantityMatch::Fewer { .. })));
    let gain = Realised::Known(eur(1_200));
    assert_eq!(realised(&database, etf, 2026), (gain, gain));
}

#[test]
fn a_statement_that_counts_a_sale_on_another_day_doesn_t_hide_its_gain() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    // Traded and settled by now, but still listed.
    statement(&mut database, day(2026, 11, 7), &[(etf, 10, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "a sale more than the bank knows");

    let mut agreeing = database.clone();
    statement(&mut agreeing, day(2026, 11, 9), &[(etf, 6, None, 9_600)]);
    assert_eq!(realised(&agreeing, etf, 2026).0, Realised::Known(eur(1_200)));
    // Later trades and differences don't matter for it.
    from_bank(&mut agreeing, etf, day(2026, 11, 10), buy(1, 9_600));
    statement(&mut agreeing, day(2026, 12, 9), &[(etf, 20, None, 9_600)]);
    assert_eq!(realised(&agreeing, etf, 2026).0, Realised::Known(eur(1_200)));

    // No later statement agrees: a split may be missing.
    statement(&mut database, day(2026, 11, 9), &[(etf, 36, None, 2_400)]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown);
}

#[test]
fn an_incomplete_statement_says_nothing_about_what_it_leaves_out() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    statement(&mut database, day(2026, 11, 9), &[]);
    database.depot_snapshots.last_mut().unwrap().incomplete = true;
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "nothing tells what was held");
    statement(&mut database, day(2026, 12, 9), &[(etf, 6, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(1_200)), "not zero units on 9 November");
}

#[test]
fn a_bank_that_sends_only_holdings_leaves_it_open_whether_there_were_sales() {
    let (mut database, etf) = depot();
    statement(&mut database, day(2026, 12, 10), &[(etf, 360, Some(7_750), 9_600)]);
    assert_eq!(realised(&database, etf, 2026), (Realised::NoSales, Realised::Unknown));
    statement(&mut database, day(2026, 12, 17), &[(etf, 340, Some(7_850), 9_600)]);
    assert_eq!(realised(&database, etf, 2026), (Realised::NoSales, Realised::Unknown));
    assert!(!figures(&database, etf).needs_attention());
}

#[test]
fn a_whole_year_of_movements_shows_that_there_were_no_sales() {
    let (mut database, etf) = plan_from_the_bank();
    // January 2027: nothing new, then the plan's next purchase.
    assert_eq!(realised(&database, etf, 2027).1, Realised::NoSales, "nothing since the last statement");
    statement(&mut database, day(2027, 1, 4), &[(etf, 340, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2027).1, Realised::NoSales);
    from_bank(&mut database, etf, day(2027, 1, 5), buy(10, 9_600));
    statement(&mut database, day(2027, 1, 11), &[(etf, 350, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2027).1, Realised::NoSales, "340 and the purchase");
    assert_eq!(realised(&database, etf, 2026).1, Realised::Unknown, "the sale of December");

    // 10 units more or fewer that no movement explains.
    for held in [360, 340] {
        let mut database = database.clone();
        statement(&mut database, day(2027, 2, 1), &[(etf, held, None, 9_600)]);
        assert_eq!(realised(&database, etf, 2027).1, Realised::Unknown, "{held}");
    }
    // Sold and bought back without a movement.
    statement(&mut database, day(2027, 2, 1), &[(etf, 300, None, 9_600)]);
    statement(&mut database, day(2027, 3, 1), &[(etf, 350, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2027).1, Realised::Unknown);
}

#[test]
fn a_sale_that_is_missing_makes_what_was_realised_unknown_and_needs_attention() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    statement(&mut database, day(2026, 11, 9), &[(etf, 6, None, 9_600)]);
    let (mut fewer, mut gone) = (database.clone(), database);
    statement(&mut fewer, day(2026, 12, 9), &[(etf, 2, None, 9_600)]);
    statement(&mut gone, day(2026, 12, 9), &[]);

    for database in [fewer, gone] {
        assert!(figures(&database, etf).needs_attention(), "also with the bank's entries only");
        assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
    }
}

#[test]
fn a_depot_kept_by_hand_goes_by_its_entries() {
    let (mut database, etf) = depot();
    enter(&mut database, etf, day(2026, 1, 5), buy(10, 9_300));
    assert_eq!(realised(&database, etf, 2026), (Realised::NoSales, Realised::NoSales));
    enter(&mut database, etf, day(2026, 2, 5), sell(4, 9_600));
    let gain = Realised::Known(eur(1_200));
    assert_eq!(realised(&database, etf, 2026), (gain, gain));
    assert!(!figures(&database, etf).needs_attention());

    // Movements of a bank that never sends its holdings: nothing tells
    // what was held before them.
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    assert_eq!(realised(&database, etf, 2026), (Realised::NoSales, Realised::Unknown));
    from_bank(&mut database, etf, day(2026, 11, 5), sell(4, 9_600));
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
    // The user adds what was before.
    enter(&mut database, etf, day(2026, 3, 5), buy(4, 9_000));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(2_400)));
}

#[test]
fn leaving_a_bank_s_entry_out_is_the_user_s_doing() {
    let (mut database, etf) = plan_from_the_bank();
    let purchase = database.security_entries(DEPOT).next().unwrap().id;
    database.set_security_entry_counted(purchase, false).unwrap();
    assert!(figures(&database, etf).needs_attention());
}

#[test]
fn securities_the_statements_no_longer_list_are_counted_unless_an_entry_tells_about_them() {
    let (mut database, etf) = depot();
    let share = security(&mut database, "Example Share");
    let sold = security(&mut database, "Sold Share");
    from_bank(&mut database, sold, day(2026, 10, 5), buy(1, 5_000));
    statement(
        &mut database,
        day(2026, 11, 9),
        &[(etf, 6, None, 9_600), (share, 3, None, 5_000), (sold, 1, None, 5_000)],
    );
    assert_eq!(database.securities_gone(DEPOT, 2026), 0);
    statement(&mut database, day(2026, 12, 9), &[(etf, 6, None, 9_600)]);
    assert_eq!(database.securities_gone(DEPOT, 2026), 1, "the share; the other one has an entry");
    // The next year starts with the last statement of this one.
    let mut sold_since = database.clone();
    statement(&mut sold_since, day(2027, 1, 11), &[]);
    assert_eq!(sold_since.securities_gone(DEPOT, 2027), 1, "the fund, last listed in December");
    statement(&mut database, day(2027, 1, 11), &[(etf, 6, None, 9_600)]);
    assert_eq!(database.securities_gone(DEPOT, 2027), 0);
    assert_eq!(database.securities_gone(DEPOT, 2026), 1);
}
