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
    // Nor does it matter if it is entered too late, behind another one.
    enter(&mut database, etf, day(2026, 12, 11), buy(1, 9_600));
    enter(&mut database, etf, day(2026, 12, 14), buy(10, 9_400));
    statement(&mut database, day(2026, 12, 18), &[(etf, 17, None, 9_600)]);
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

// Units from before the known purchases, entered with another day.

/// The purchase day the bank reports for the security in its newest
/// statement.
fn report_purchase_day(database: &mut Database, date: Date) {
    database.depot_snapshots.last_mut().unwrap().positions[0].bank_purchase_date = Some(date);
}

/// A movement of a corporate action, as the bank sends it.
fn corporate_action(database: &mut Database, security_id: u64, date: Date, kind: EntryKind) -> u64 {
    let id = from_bank(database, security_id, date, kind);
    let entry = database.security_entries.iter_mut().find(|entry| entry.id == id).unwrap();
    let mut said = crate::extras::Record::builder();
    said.put(keys::MOVEMENT_KIND, 2);
    let mut extras = BankExtras::default().edit();
    extras.values(said);
    entry.extras = extras.build();
    id
}

fn received(count: i64) -> EntryKind {
    EntryKind::TransferIn { quantity: units(count), cost: None }
}

fn stock(count: i64, cost: i64) -> EntryKind {
    EntryKind::TransferIn { quantity: units(count), cost: Some(eur(cost)) }
}

#[test]
fn missing_units_go_before_the_known_purchases_whatever_day_the_bank_reports() {
    // Before, among and after the purchases of 5 October to 5 December.
    for (reported, expected) in [
        (day(2024, 1, 5), day(2024, 1, 5)),
        (day(2026, 11, 10), day(2026, 10, 4)),
        (day(2026, 12, 8), day(2026, 10, 4)),
    ] {
        let (mut database, etf) = plan_from_the_bank();
        report_purchase_day(&mut database, reported);
        let estimate = database.bank_average_estimate(DEPOT, etf).unwrap();
        assert_eq!(estimate.date, expected, "{reported:?}");
        database.add_security_entry(DEPOT, estimate).unwrap();
        // 1.920 € - 20 × 78,50 €, not +50 €.
        assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(35_000)), "{reported:?}");
    }
    // On the day an earlier version proposed, it explains nothing.
    for entered in [day(2026, 11, 10), day(2026, 12, 8)] {
        let (mut database, etf) = plan_from_the_bank();
        enter(&mut database, etf, entered, stock(330, 2_590_500));
        assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
        assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "{entered:?}");
    }
}

#[test]
fn units_missing_since_the_entries_agreed_go_after_the_known_purchases() {
    for (reported, expected) in [
        (None, day(2026, 12, 9)),
        (Some(day(2026, 11, 20)), day(2026, 11, 20)),
        (Some(day(2026, 10, 5)), day(2026, 12, 9)),
        (Some(day(2026, 11, 9)), day(2026, 12, 9)),
        (Some(day(2026, 12, 15)), day(2026, 12, 9)),
    ] {
        let (mut database, etf) = depot();
        from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
        statement(&mut database, day(2026, 11, 9), &[(etf, 10, Some(9_300), 9_600)]);
        // A purchase the bank didn't send.
        statement(&mut database, day(2026, 12, 10), &[(etf, 20, Some(9_350), 9_600)]);
        from_bank(&mut database, etf, day(2026, 12, 14), sell(10, 9_600));
        statement(&mut database, day(2026, 12, 17), &[(etf, 10, Some(9_400), 9_600)]);
        if let Some(reported) = reported {
            report_purchase_day(&mut database, reported);
        }
        let estimate = database.bank_average_estimate(DEPOT, etf).unwrap();
        assert_eq!(estimate.date, expected, "{reported:?}");
        database.add_security_entry(DEPOT, estimate).unwrap();
        // The ones at 93 € were sold.
        assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(3_000)), "{reported:?}");
    }
}

#[test]
fn an_older_stock_entered_around_the_sale_never_gives_it_a_gain_nor_later_ones() {
    // Before the sale, on its day, between it and the statement that counts
    // it, and on that statement's day.
    for entered in [12, 14, 15, 17] {
        let (mut database, etf) = plan_from_the_bank();
        enter(&mut database, etf, day(2026, 12, entered), stock(330, 2_590_500));
        assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal), "{entered}");
        assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "{entered}");
        // The next sale would take the purchase at 95 € instead of 60 €.
        statement(&mut database, day(2027, 1, 4), &[(etf, 340, None, 9_600)]);
        from_bank(&mut database, etf, day(2027, 1, 5), sell(10, 9_600));
        statement(&mut database, day(2027, 1, 11), &[(etf, 330, None, 9_600)]);
        assert_eq!(realised(&database, etf, 2027).1, Realised::Unknown, "{entered}");
    }
}

#[test]
fn an_older_stock_entered_on_the_first_statement_s_day_gives_no_gain() {
    // Set up after the sale: no statement tells what was there before it.
    let (mut database, etf) = depot();
    for (date, kind) in plan().split_off(33) {
        from_bank(&mut database, etf, date, kind);
    }
    from_bank(&mut database, etf, day(2026, 12, 14), sell(20, 9_600));
    statement(&mut database, day(2026, 12, 17), &[(etf, 340, Some(7_850), 9_600)]);
    let mut dated = database.clone();
    enter(&mut database, etf, day(2026, 12, 17), stock(330, 2_590_500));
    assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown);
    // With its real day it does: 1.920 € - 20 × 78,50 €.
    enter(&mut dated, etf, day(2024, 1, 5), stock(330, 2_590_500));
    assert_eq!(realised(&dated, etf, 2026).0, Realised::Known(eur(35_000)));
}

#[test]
fn thinning_the_statements_makes_no_gain_known() {
    let with_statements_until = |mut database: Database, etf: u64, last: Date| {
        let mut date = day(2026, 12, 18);
        while date <= last {
            statement(&mut database, date, &[(etf, 340, Some(7_850), 9_600)]);
            date = date.add_days(1);
        }
        database
    };
    // Set up before the sale, and after it.
    let (before, etf) = plan_from_the_bank();
    let (mut after, _) = plan_from_the_bank();
    after.depot_snapshots.remove(0);
    for (mut database, first) in [(before, day(2026, 12, 10)), (after, day(2026, 12, 17))] {
        enter(&mut database, etf, day(2026, 12, 18), stock(330, 2_590_500));
        for last in [day(2026, 12, 20), day(2027, 4, 30), day(2029, 2, 28)] {
            let database = with_statements_until(database.clone(), etf, last);
            let kept: Vec<Date> = database.depot_snapshots(DEPOT).iter().map(|snapshot| snapshot.as_of).collect();
            assert_eq!(kept[0], first, "the first statement stays");
            assert_eq!(kept.contains(&day(2026, 12, 18)), last == day(2026, 12, 20), "{last:?}: thinned");
            assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "{last:?}");
        }
    }
}

#[test]
fn a_depot_kept_by_hand_after_its_bank_still_lacks_what_the_bank_held() {
    let (mut database, etf) = depot();
    for (date, kind) in plan().split_off(33) {
        from_bank(&mut database, etf, date, kind);
    }
    statement(&mut database, day(2026, 12, 10), &[(etf, 360, Some(7_750), 9_600)]);
    // The connection is gone; the user sells and updates the prices.
    enter(&mut database, etf, day(2026, 12, 14), sell(20, 9_600));
    let price = SecurityPrice { value: Decimal::new(96, 0).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) };
    database.record_manual_snapshot(DEPOT, day(2026, 12, 20), &[(etf, price)]).unwrap();
    assert_eq!(figures(&database, etf).quantity_match, None);
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));

    let mut late = database.clone();
    enter(&mut late, etf, day(2026, 12, 12), stock(330, 2_557_500));
    assert_eq!(realised(&late, etf, 2026).0, Realised::Unknown);
    // 1.920 € - 20 × 77,50 €.
    enter(&mut database, etf, day(2024, 1, 5), stock(330, 2_557_500));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(37_000)));
}

#[test]
fn a_split_that_only_fits_by_chance_gives_no_gain() {
    // 10 units by the entries after the sale, 340 by the bank: 34 for one.
    let (mut database, etf) = plan_from_the_bank();
    assert!(!figures(&database, etf).lacks_split, "the entries never agreed");
    enter(&mut database, etf, day(2026, 12, 17), EntryKind::Split { new: 34, old: 1 });
    statement(&mut database, day(2026, 12, 20), &[(etf, 340, None, 9_600)]);
    assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown);
}

#[test]
fn a_sale_entered_too_late_doesn_t_confirm_an_earlier_one() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 5_000));
    from_bank(&mut database, etf, day(2026, 11, 5), buy(10, 9_000));
    // The units at 50 € were sold; the bank didn't send it.
    statement(&mut database, day(2026, 12, 1), &[(etf, 10, None, 9_600)]);
    from_bank(&mut database, etf, day(2026, 12, 7), sell(5, 9_600));
    statement(&mut database, day(2026, 12, 11), &[(etf, 5, None, 9_600)]);
    let mut dated = database.clone();
    let gain_of = |database: &Database| {
        let figures = figures(database, etf);
        figures.ledger.disposals.iter().find(|sale| sale.date == day(2026, 12, 7)).unwrap().gain
    };
    enter(&mut database, etf, day(2026, 12, 11), sell(10, 9_600));
    assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(gain_of(&database), None, "not 5 × 46 €");
    enter(&mut dated, etf, day(2026, 11, 20), sell(10, 9_600));
    assert_eq!(gain_of(&dated), Some(eur(3_000)), "5 × 6 €");
}

// Corporate actions sent as movements.

#[test]
fn a_split_sent_as_a_delivery_leaves_later_sales_without_a_gain() {
    let (mut database, share) = depot();
    from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
    statement(&mut database, day(2026, 11, 2), &[(share, 10, None, 10_400)]);
    let delivery = corporate_action(&mut database, share, day(2026, 11, 5), received(30));
    from_bank(&mut database, share, day(2026, 11, 20), sell(10, 2_600));
    statement(&mut database, day(2026, 12, 1), &[(share, 30, None, 2_600)]);

    // The lots alone: 260 € - 1.000 €.
    let alone = calc::fifo(database.security_entries(DEPOT), share, Currency::EUR).unwrap();
    assert_eq!(alone.disposals[0].gain, Some(eur(-74_000)));
    assert_eq!(realised(&database, share, 2026), (Realised::Unknown, Realised::Unknown));

    // As the split it is: 260 € - 250 €.
    database.set_security_entry_counted(delivery, false).unwrap();
    enter(&mut database, share, day(2026, 11, 5), EntryKind::Split { new: 4, old: 1 });
    assert_eq!(realised(&database, share, 2026).0, Realised::Known(eur(1_000)));
}

#[test]
fn a_reverse_split_sent_as_a_delivery_leaves_no_wrong_cost() {
    // 40 units for 1.000 €, four to one: 30 delivered; or all 40 delivered
    // and 10 received, in either order.
    let net: &[EntryKind] = &[EntryKind::TransferOut { quantity: units(30) }];
    let out_in: &[EntryKind] = &[EntryKind::TransferOut { quantity: units(40) }, received(10)];
    let in_out: &[EntryKind] = &[received(10), EntryKind::TransferOut { quantity: units(40) }];
    for movements in [net, out_in, in_out] {
        let (mut database, share) = depot();
        from_bank(&mut database, share, day(2026, 10, 5), buy(40, 2_500));
        for kind in movements {
            corporate_action(&mut database, share, day(2026, 11, 5), kind.clone());
        }
        statement(&mut database, day(2026, 11, 16), &[(share, 10, None, 10_400)]);
        let held = figures(&database, share);
        assert_eq!(held.quantity_match, Some(QuantityMatch::Equal));
        assert_eq!((held.cost_basis.cost, held.unrealised), (None, None), "not 250 €: {movements:?}");
        from_bank(&mut database, share, day(2026, 11, 20), sell(5, 10_400));
        statement(&mut database, day(2026, 12, 1), &[(share, 5, None, 10_400)]);
        assert_eq!(realised(&database, share, 2026).0, Realised::Unknown, "{movements:?}");
    }
}

#[test]
fn a_corporate_action_doesn_t_matter_before_it_nor_once_everything_was_sold() {
    let (mut database, share) = depot();
    from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
    from_bank(&mut database, share, day(2026, 10, 12), sell(5, 10_400));
    corporate_action(&mut database, share, day(2026, 11, 5), received(15));
    from_bank(&mut database, share, day(2026, 11, 10), sell(20, 2_600));
    from_bank(&mut database, share, day(2026, 11, 16), buy(10, 2_000));
    from_bank(&mut database, share, day(2026, 11, 20), sell(10, 2_600));
    statement(&mut database, day(2026, 12, 1), &[]);
    let gains: Vec<_> = figures(&database, share).ledger.disposals.iter().map(|sale| sale.gain).collect();
    assert_eq!(gains, [Some(eur(2_000)), None, Some(eur(6_000))]);
}

// The year.

#[test]
fn in_the_year_of_setup_the_bank_alone_doesn_t_tell_that_nothing_was_sold() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    statement(&mut database, day(2026, 12, 10), &[(etf, 10, None, 9_600)]);
    // It may have been held, and sold, in spring.
    assert_eq!(realised(&database, etf, 2026).1, Realised::Unknown);
    assert_eq!(realised(&database, etf, 2027).1, Realised::NoSales);

    // The user's own entries that add up say so.
    let (mut database, etf) = depot();
    enter(&mut database, etf, day(2025, 10, 6), buy(10, 9_300));
    statement(&mut database, day(2026, 12, 10), &[(etf, 10, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026).1, Realised::NoSales);
}

#[test]
fn a_depot_s_past_is_known_from_its_first_statement() {
    let (mut database, etf) = depot();
    assert_eq!(database.depot_known_since(DEPOT, 2026), None, "a new depot kept by hand");
    // Empty when it was set up: what was there before is gone.
    statement(&mut database, day(2026, 3, 3), &[]);
    statement(&mut database, day(2026, 12, 10), &[]);
    assert_eq!(database.depot_known_since(DEPOT, 2026), Some(day(2026, 3, 3)));
    assert_eq!(database.depot_known_since(DEPOT, 2027), None);

    // Kept by hand before its bank.
    let (mut by_hand, _) = depot();
    enter(&mut by_hand, etf, day(2026, 2, 2), buy(1, 9_300));
    let price = SecurityPrice { value: Decimal::new(96, 0).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) };
    by_hand.record_manual_snapshot(DEPOT, day(2026, 2, 9), &[(etf, price)]).unwrap();
    statement(&mut by_hand, day(2026, 3, 3), &[(etf, 1, None, 9_600)]);
    assert_eq!(by_hand.depot_known_since(DEPOT, 2026), None);
}

#[test]
fn a_sale_missing_after_a_known_one_makes_the_year_unknown() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 1, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 2, 5), sell(4, 9_600));
    statement(&mut database, day(2026, 2, 9), &[(etf, 6, None, 9_600)]);
    // A purchase and then a sale without a movement: more than by the
    // entries all the time.
    statement(&mut database, day(2026, 6, 1), &[(etf, 16, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026).1, Realised::Known(eur(1_200)));
    statement(&mut database, day(2026, 7, 1), &[(etf, 12, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026), (Realised::Unknown, Realised::Unknown));
}

#[test]
fn a_split_missing_since_the_entries_agreed_needs_attention() {
    let (mut database, share) = depot();
    from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
    statement(&mut database, day(2026, 11, 2), &[(share, 10, None, 10_400)]);
    assert!(!figures(&database, share).needs_attention());
    statement(&mut database, day(2026, 11, 9), &[(share, 40, None, 2_600)]);
    let split = figures(&database, share);
    assert!(split.lacks_split && split.needs_attention());

    // What isn't a simple split may be a purchase; and so may anything
    // where the entries never agreed.
    statement(&mut database, day(2026, 11, 9), &[(share, 13, None, 10_400)]);
    assert!(!figures(&database, share).needs_attention());
    let (mut database, share) = depot();
    from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
    statement(&mut database, day(2026, 11, 9), &[(share, 40, None, 10_400)]);
    assert!(!figures(&database, share).needs_attention());
}

#[test]
fn a_savings_plan_known_from_its_start_keeps_every_gain() {
    // A purchase on the 5th of each month, a statement a day later that
    // doesn't hold it yet and one a week later; 20 units sold in August.
    let (mut database, etf) = depot();
    statement(&mut database, day(2025, 12, 10), &[]);
    let mut held = 0;
    for month in 1..=12u32 {
        from_bank(&mut database, etf, day(2026, month, 5), buy(10, 6_000 + 100 * i64::from(month)));
        statement(&mut database, day(2026, month, 6), &[(etf, held, None, 9_600)]);
        held += 10;
        statement(&mut database, day(2026, month, 13), &[(etf, held, None, 9_600)]);
        if month == 8 {
            from_bank(&mut database, etf, day(2026, month, 14), sell(20, 9_600));
            held -= 20;
            statement(&mut database, day(2026, month, 18), &[(etf, held, None, 9_600)]);
        }
    }
    // 1.920 € - 610 € - 620 €.
    let gain = Realised::Known(eur(69_000));
    assert_eq!(realised(&database, etf, 2026), (gain, gain));
    assert_eq!(database.depot_known_since(DEPOT, 2026), None);
    assert_eq!(realised(&database, etf, 2027), (gain, Realised::NoSales));
}

// What the statements may show late, and what they don't leave open.

#[test]
fn trades_the_statement_before_a_sale_shows_early_or_late_are_no_missing_ones() {
    // The purchase of the 1st: by its trade date, or days later than it was
    // settled; the sale of the 1st likewise.
    let cases = [
        (buy(10, 9_000), 2, 20, 15),
        (buy(10, 9_000), 4, 10, 15),
        (sell(4, 9_600), 2, 6, 1),
        (sell(4, 9_600), 4, 10, 1),
    ];
    for (trade, shown_on, shown, after) in cases {
        let (mut database, etf) = depot();
        from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_000));
        from_bank(&mut database, etf, day(2026, 12, 1), trade.clone());
        statement(&mut database, day(2026, 12, shown_on), &[(etf, shown, None, 9_600)]);
        let sale = from_bank(&mut database, etf, day(2026, 12, 5), sell(5, 9_600));
        statement(&mut database, day(2026, 12, 11), &[(etf, after, None, 9_600)]);
        let figures = figures(&database, etf);
        let disposal = figures.ledger.disposals.iter().find(|disposal| disposal.entry_id == sale).unwrap();
        assert_eq!(disposal.gain, Some(eur(3_000)), "{trade:?}, {shown} shown");
    }
}

#[test]
fn a_difference_older_than_a_booking_takes_is_no_late_one() {
    // Eight days after the purchase the statement still lacks it.
    for (shown_on, known) in [(11, true), (12, false)] {
        let (mut database, etf) = depot();
        from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_000));
        from_bank(&mut database, etf, day(2026, 12, 5), sell(4, 9_600));
        statement(&mut database, day(2026, 12, shown_on), &[(etf, 10, None, 9_600)]);
        statement(&mut database, day(2026, 12, 21), &[(etf, 6, None, 9_600)]);
        assert_eq!(matches!(realised(&database, etf, 2026).0, Realised::Known(_)), known, "{shown_on}");
    }
}

#[test]
fn units_that_were_there_and_went_away_unseen_leave_the_gain_open() {
    // The old 330 units are gone in January, without a movement.
    let (mut database, etf) = plan_from_the_bank();
    database.depot_snapshots.remove(0);
    statement(&mut database, day(2027, 1, 4), &[(etf, 10, None, 9_600)]);
    assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(realised(&database, etf, 2027).0, Realised::Unknown, "not +50 €: they were sold first");
}

#[test]
fn a_sale_of_units_the_newest_statement_no_longer_shows_has_no_gain() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 5_000));
    from_bank(&mut database, etf, day(2026, 11, 5), buy(10, 9_000));
    statement(&mut database, day(2026, 12, 1), &[(etf, 10, None, 9_600)]);
    from_bank(&mut database, etf, day(2026, 12, 7), sell(5, 9_600));
    assert_eq!(figures(&database, etf).ledger.disposals[0].gain, None, "not 5 × 46 €");
}

#[test]
fn a_sale_entered_too_late_keeps_its_own_gain() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_000));
    statement(&mut database, day(2026, 12, 1), &[(etf, 5, None, 9_600)]);
    enter(&mut database, etf, day(2026, 12, 3), sell(5, 9_600));
    statement(&mut database, day(2026, 12, 8), &[(etf, 5, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(3_000)));
    // One made after it doesn't change it, nor does it change that one.
    from_bank(&mut database, etf, day(2026, 12, 9), sell(5, 9_700));
    statement(&mut database, day(2026, 12, 14), &[]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(6_500)));
}

#[test]
fn a_purchase_entered_some_days_late_is_no_older_one() {
    // The statement of the 6th shows it, the user names the 8th.
    let (mut database, etf) = depot();
    enter(&mut database, etf, day(2026, 10, 5), buy(10, 9_000));
    statement(&mut database, day(2026, 11, 2), &[(etf, 10, None, 9_600)]);
    statement(&mut database, day(2026, 11, 6), &[(etf, 20, None, 9_600)]);
    enter(&mut database, etf, day(2026, 11, 8), buy(10, 9_300));
    statement(&mut database, day(2026, 11, 16), &[(etf, 20, None, 9_600)]);
    enter(&mut database, etf, day(2026, 12, 1), sell(15, 9_600));
    statement(&mut database, day(2026, 12, 7), &[(etf, 5, None, 9_600)]);
    // 10 × 6 € and 5 × 3 €.
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(7_500)));

    // With another purchase in between, nobody knows which came first.
    from_bank(&mut database, etf, day(2026, 11, 4), buy(5, 9_500));
    for snapshot in database.depot_snapshots.iter_mut().skip(1) {
        let quantity = &mut snapshot.positions[0].quantity.value;
        *quantity = quantity.checked_add(Decimal::new(5, 0).unwrap()).unwrap();
    }
    assert_eq!(figures(&database, etf).quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown);
}

#[test]
fn an_older_stock_entered_late_leaves_no_doubt_about_the_year_s_sales() {
    let (mut database, etf) = plan_from_the_bank();
    enter(&mut database, etf, day(2027, 1, 2), stock(330, 2_590_500));
    statement(&mut database, day(2027, 1, 11), &[(etf, 340, None, 9_600)]);
    assert_eq!(realised(&database, etf, 2027).1, Realised::NoSales, "the entries add up and nothing fell");
}

#[test]
fn two_sales_of_the_user_s_between_statements_both_have_their_gain() {
    let (mut database, etf) = depot();
    enter(&mut database, etf, day(2026, 10, 5), buy(10, 9_000));
    statement(&mut database, day(2026, 12, 1), &[(etf, 10, None, 9_600)]);
    enter(&mut database, etf, day(2026, 12, 3), sell(5, 9_600));
    enter(&mut database, etf, day(2026, 12, 4), sell(5, 9_700));
    statement(&mut database, day(2026, 12, 11), &[]);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Known(eur(6_500)));
}

#[test]
fn securities_a_corporate_action_brought_anew_have_the_cost_the_user_adds() {
    // A spin-off: nothing of it was held before.
    let (mut database, share) = depot();
    corporate_action(&mut database, share, day(2026, 11, 5), stock(10, 20_000));
    from_bank(&mut database, share, day(2026, 11, 20), sell(10, 2_600));
    statement(&mut database, day(2026, 12, 1), &[]);
    assert_eq!(realised(&database, share, 2026).0, Realised::Known(eur(6_000)));
}

// Units missing for long that equal the newest trade by chance.

/// The gains of the sales, in their order.
fn gains(database: &Database, security_id: u64) -> Vec<Option<Money>> {
    figures(database, security_id).ledger.disposals.iter().map(|disposal| disposal.gain).collect()
}

/// 10 units at 93 € and 10 at 94 € from the bank, which holds 10 older ones
/// (at 60 €) too; 10 sold on 14 December. The user enters the older ones on
/// the 18th.
fn older_units_like_the_newest_trade(set_up_before: bool) -> (Database, u64) {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), buy(10, 9_400));
    if set_up_before {
        statement(&mut database, day(2026, 12, 10), &[(etf, 30, None, 9_600)]);
    }
    from_bank(&mut database, etf, day(2026, 12, 14), sell(10, 9_600));
    statement(&mut database, day(2026, 12, 17), &[(etf, 20, None, 9_600)]);
    enter(&mut database, etf, day(2026, 12, 18), stock(10, 60_000));
    statement(&mut database, day(2026, 12, 22), &[(etf, 20, None, 9_600)]);
    (database, etf)
}

#[test]
fn older_units_that_equal_a_sale_aren_t_taken_for_it_booked_late() {
    let (database, etf) = older_units_like_the_newest_trade(false);
    assert_eq!(realised(&database, etf, 2026).0, Realised::Unknown, "+360 €, not +30 €");
}

#[test]
fn older_units_that_equal_a_sale_leave_later_sales_open_too() {
    let (mut database, etf) = older_units_like_the_newest_trade(true);
    from_bank(&mut database, etf, day(2027, 1, 5), sell(10, 9_600));
    statement(&mut database, day(2027, 1, 11), &[(etf, 10, None, 9_600)]);
    assert_eq!(gains(&database, etf), [None, None], "the second is +30 €, not +20 €");
}

#[test]
fn older_units_a_statement_showed_by_chance_were_there_all_along() {
    // The statement of the 17th lacks what the sale took, that of the 22nd
    // is too late for it.
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 9_300));
    from_bank(&mut database, etf, day(2026, 11, 5), buy(10, 9_400));
    from_bank(&mut database, etf, day(2026, 12, 14), sell(10, 9_600));
    statement(&mut database, day(2026, 12, 17), &[(etf, 20, None, 9_600)]);
    statement(&mut database, day(2026, 12, 22), &[(etf, 20, None, 9_600)]);
    enter(&mut database, etf, day(2026, 12, 23), stock(10, 60_000));
    statement(&mut database, day(2026, 12, 28), &[(etf, 20, None, 9_600)]);
    from_bank(&mut database, etf, day(2027, 1, 5), sell(10, 9_600));
    statement(&mut database, day(2027, 1, 11), &[(etf, 10, None, 9_600)]);
    assert_eq!(gains(&database, etf), [None, None], "the second is +30 €, not +20 €");
}

#[test]
fn a_sale_entered_too_late_isn_t_taken_for_a_purchase_booked_late() {
    let (mut database, etf) = depot();
    from_bank(&mut database, etf, day(2026, 10, 5), buy(10, 5_000));
    from_bank(&mut database, etf, day(2026, 12, 1), buy(10, 9_000));
    statement(&mut database, day(2026, 12, 3), &[(etf, 10, None, 9_600)]);
    from_bank(&mut database, etf, day(2026, 12, 7), sell(5, 9_600));
    enter(&mut database, etf, day(2026, 12, 11), sell(10, 9_600));
    statement(&mut database, day(2026, 12, 11), &[(etf, 5, None, 9_600)]);
    assert_eq!(gains(&database, etf)[0], None, "+30 €, not +230 €");
}

#[test]
fn a_split_entered_for_the_bank_s_delivery_counts_without_an_earlier_statement() {
    // Set up after the split of 5 November: 260 € - 250 € for the sale.
    let split_on = |entered: Date, left_out: bool| {
        let (mut database, share) = depot();
        from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
        let kind = received(30);
        let delivery = if left_out {
            corporate_action(&mut database, share, day(2026, 11, 5), kind)
        } else {
            from_bank(&mut database, share, day(2026, 11, 5), kind)
        };
        from_bank(&mut database, share, day(2026, 11, 20), sell(10, 2_600));
        statement(&mut database, day(2026, 12, 1), &[(share, 30, None, 2_600)]);
        database.set_security_entry_counted(delivery, false).unwrap();
        enter(&mut database, share, entered, EntryKind::Split { new: 4, old: 1 });
        assert_eq!(figures(&database, share).quantity_match, Some(QuantityMatch::Equal));
        realised(&database, share, 2026).0
    };
    let gain = Realised::Known(eur(1_000));
    assert_eq!(split_on(day(2026, 11, 5), true), gain);
    assert_eq!((split_on(day(2026, 10, 29), true), split_on(day(2026, 11, 12), true)), (gain, gain), "7 days");
    assert_eq!(split_on(day(2026, 11, 13), true), Realised::Unknown, "8 days: another one");
    assert_eq!(split_on(day(2026, 11, 5), false), Realised::Unknown, "the bank told of no corporate action");
}

#[test]
fn an_older_stock_beside_a_left_out_corporate_action_still_explains_nothing() {
    let (mut database, share) = depot();
    from_bank(&mut database, share, day(2026, 10, 5), buy(10, 10_000));
    let delivery = corporate_action(&mut database, share, day(2026, 11, 5), received(30));
    database.set_security_entry_counted(delivery, false).unwrap();
    enter(&mut database, share, day(2026, 11, 5), stock(30, 30_000));
    from_bank(&mut database, share, day(2026, 11, 20), sell(10, 10_400));
    statement(&mut database, day(2026, 12, 1), &[(share, 30, None, 10_400)]);
    assert_eq!(realised(&database, share, 2026).0, Realised::Unknown, "only a split replaces one");
}
