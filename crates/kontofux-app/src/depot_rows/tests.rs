/* depot_rows/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::development::Development;
use kontofux_core::depot::{EntryDraft, SecurityDraft, Trade};
use kontofux_core::Isin;

const DEPOT: u64 = 2;

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn units(text: &str) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: dec(text) }
}

fn per_unit(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) }
}

fn settings() -> Settings {
    Settings::default()
}

fn security(database: &mut Database, isin: &str, name: &str, kind: SecurityKind) -> u64 {
    database
        .add_security(SecurityDraft {
            isin: Some(Isin::new(isin).unwrap()),
            wkn: None,
            name: name.into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::Units,
            kind: Some(kind),
        })
        .unwrap()
}

fn entry(security_id: u64, date: Date, kind: EntryKind) -> EntryDraft {
    EntryDraft {
        security_id,
        date,
        settlement_date: None,
        kind,
        payment: kontofux_core::depot::PaymentLink::Open,
        note: None,
    }
}

fn trade(quantity: &str, price: &str, settlement: i64) -> Trade {
    Trade {
        quantity: units(quantity),
        price: Some(per_unit(price)),
        settlement: Some(eur(settlement)),
        fees: None,
        taxes: None,
    }
}

/// A manual depot (2) with an ETF bought twice, a stock bought and sold
/// (closed) and a bond transferred in without a cost; prices on 1 June.
fn depot() -> (Database, u64, u64, u64) {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    assert_eq!(database.add_account("Investments", "Broker".into(), AccountType::Depot, eur(0)), DEPOT);
    let etf = security(&mut database, "IE00B4L5Y983", "World ETF", SecurityKind::Etf);
    let stock = security(&mut database, "DE0005140008", "Example AG", SecurityKind::Stock);
    let bond = security(&mut database, "DE0001102580", "Bund 2030", SecurityKind::Bond);
    for draft in [
        entry(etf, day(1, 4), EntryKind::Buy(trade("10", "100", 100_000))),
        entry(etf, day(2, 4), EntryKind::Buy(trade("5", "120", 60_000))),
        entry(stock, day(3, 2), EntryKind::Buy(trade("4", "50", 20_000))),
        entry(stock, day(4, 2), EntryKind::Sell(trade("4", "60", 24_000))),
        entry(bond, day(1, 10), EntryKind::TransferIn { quantity: units("3"), cost: None }),
    ] {
        database.add_security_entry(DEPOT, draft).unwrap();
    }
    database.record_manual_snapshot(DEPOT, day(6, 1), &[(etf, per_unit("110")), (bond, per_unit("99.5"))]).unwrap();
    (database, etf, stock, bond)
}

fn row(rows: &[PositionRow], id: u64) -> &PositionRow {
    rows.iter().find(|row| row.security_id == id).unwrap()
}

#[test]
fn each_selection_has_the_pages_its_content_needs() {
    use AccountType::{Checking, Depot, Savings};
    let pages = |holdings, ledger| Pages { holdings, transactions: ledger, reports: ledger };
    // Accounts in the sidebar's order, one account selected itself; the
    // depots, a cash account, the depot selected itself; the pages.
    type Case<'a> = (&'a [(u64, AccountType)], bool, &'a [u64], bool, Option<u64>, Pages);
    let cases: [Case; 8] = [
        (&[(7, Depot)], true, &[7], false, Some(7), pages(true, false)),
        // A group with one depot: its Holdings, no empty Transactions page.
        (&[(7, Depot)], false, &[7], false, None, pages(true, false)),
        (&[(7, Depot), (8, Depot)], false, &[7, 8], false, None, pages(true, false)),
        // A mixed group: everything.
        (&[(1, Savings), (7, Depot)], false, &[7], true, None, pages(true, true)),
        // All Accounts, depots in the sidebar's order.
        (&[(8, Depot), (1, Checking), (7, Depot)], false, &[8, 7], true, None, pages(true, true)),
        (&[(1, Checking)], true, &[], true, None, pages(false, true)),
        (&[(1, Checking), (2, Savings)], false, &[], true, None, pages(false, true)),
        // An empty group keeps the pages its first account will have.
        (&[], false, &[], false, None, pages(false, true)),
    ];
    for (accounts, single, depots, cash, selected, expected) in cases {
        let content = ScopeContent::of(accounts, single);
        assert_eq!(content, ScopeContent { depots: depots.to_vec(), cash, single }, "{accounts:?}");
        assert_eq!(content.selected_depot(), selected, "{accounts:?}");
        assert_eq!(content.is_empty(), accounts.is_empty(), "{accounts:?}");
        let pages = Pages::of(&content);
        assert_eq!(pages, expected, "{accounts:?}");
        let shown = [OVERVIEW_PAGE, HOLDINGS_PAGE, TRANSACTIONS_PAGE, REPORTS_PAGE, STATEMENTS_PAGE];
        assert_eq!(pages.count(), shown.iter().filter(|page| pages.shows(page)).count(), "{accounts:?}");
    }
}

#[test]
fn a_page_that_disappears_falls_back_to_the_overview() {
    use AccountType::{Checking, Depot};
    let depot = Pages::of(&ScopeContent::of(&[(1, Depot)], true));
    let cash = Pages::of(&ScopeContent::of(&[(1, Checking)], true));
    let mixed = Pages::of(&ScopeContent::of(&[(1, Checking), (2, Depot)], false));
    for (pages, shown, fallback) in [
        (depot, TRANSACTIONS_PAGE, Some(OVERVIEW_PAGE)),
        (depot, REPORTS_PAGE, Some(OVERVIEW_PAGE)),
        (depot, HOLDINGS_PAGE, None),
        (depot, OVERVIEW_PAGE, None),
        (depot, STATEMENTS_PAGE, None),
        (cash, HOLDINGS_PAGE, Some(OVERVIEW_PAGE)),
        (cash, REPORTS_PAGE, None),
        (mixed, HOLDINGS_PAGE, None),
        (mixed, TRANSACTIONS_PAGE, None),
        (mixed, REPORTS_PAGE, None),
    ] {
        assert_eq!(pages.fallback(shown), fallback, "{pages:?} {shown}");
    }
}

#[test]
fn prices_are_old_after_three_days_and_stale_after_five() {
    let today = day(12, 10);
    for (days, age) in [
        (0, PriceAge::Current),
        (3, PriceAge::Current),
        (4, PriceAge::Old),
        (5, PriceAge::Old),
        (6, PriceAge::Stale),
        (400, PriceAge::Stale),
    ] {
        assert_eq!(price_age(today.add_days(-days), today), age, "{days} days");
    }
    assert_eq!(sidebar_subtitle("1,00 €", Some(day(12, 7)), today), "1,00 €");
    assert_eq!(sidebar_subtitle("1,00 €", Some(day(12, 2)), today), "1,00 € · prices from 2 Dec");
    assert_eq!(sidebar_subtitle("1,00 €", None, today), "1,00 €");
}

#[test]
fn numbers_are_shown_exactly_in_the_users_format() {
    let s = settings();
    for (value, min_places, text) in
        [("152.3417", 0, "152,3417"), ("30.000", 0, "30"), ("119.5", 2, "119,50"), ("1234567.5", 0, "1.234.567,5")]
    {
        assert_eq!(decimal_text(dec(value), min_places, s), text, "{value}");
    }
    for (percent, text) in
        [("11.65", "+11,7 %"), ("-3.14", "-3,1 %"), ("-0.04", "0,0 %"), ("0.05", "+0,1 %"), ("12", "+12,0 %")]
    {
        assert_eq!(percent_text(dec(percent), s), text, "{percent}");
    }
    let bond = Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("2000") };
    assert_eq!(quantity_text(&bond, s), "2.000 €");
    assert_eq!(price_text(&SecurityPrice { value: dec("109.91"), unit: PriceUnit::PercentOfFace }, s), "109,91 %");
    assert_eq!(price_text(&per_unit("119.5"), s), "119,50 €");
    assert_eq!(signed_money_text(eur(190_240), s), "+1.902,40 €");
    assert_eq!(signed_money_text(eur(-5), s), "-0,05 €");
    assert_eq!(signed_money_text(eur(0), s), "0,00 €");
}

#[test]
fn a_manual_depots_positions_come_from_the_entries_and_the_prices_entered() {
    let (database, etf, stock, bond) = depot();

    let rows = position_rows(&database, DEPOT, 2026);

    let etf = row(&rows, etf);
    assert_eq!(etf.quantity, Some(units("15")));
    assert_eq!(etf.value, Some(eur(165_000)));
    assert_eq!(etf.gain.map(|gain| gain.amount), Some(eur(5_000)));
    assert!(!etf.closed && etf.cost_known && !etf.mismatch);
    let stock = row(&rows, stock);
    assert!(stock.closed);
    assert_eq!(stock.realised, Realised::Known(eur(4_000)));
    assert_eq!(stock.realised_this_year, Realised::Known(eur(4_000)));
    let bond = row(&rows, bond);
    assert!(!bond.cost_known && bond.gain.is_none());
    assert_eq!(bond.value, Some(eur(29_850)));
}

#[test]
fn a_rows_texts_say_value_gain_and_what_is_unknown_also_in_words() {
    let (database, etf, stock, bond) = depot();
    let rows = position_rows(&database, DEPOT, 2026);
    let statement = Some(day(6, 1));

    let texts = position_texts(row(&rows, etf), statement, None, settings());
    assert_eq!(texts.subtitle, "IE00B4L5Y983 · 15 × 110,00 €");
    assert_eq!(
        (texts.value.as_str(), texts.gain.as_str(), texts.development),
        ("1.650,00 €", "+50,00 € · +3,1 %", Development::Better)
    );
    assert_eq!(texts.accessible, "World ETF, value 1.650,00 €, gain 50,00 € (3,1 %)");

    let texts = position_texts(row(&rows, bond), statement, None, settings());
    assert_eq!(texts.gain, "cost unknown");
    assert_eq!(texts.accessible, "Bund 2030, value 298,50 €, cost unknown");

    let texts = position_texts(row(&rows, stock), statement, None, settings());
    assert_eq!((texts.subtitle.as_str(), texts.value.as_str()), ("DE0005140008", ""));
    assert_eq!(texts.gain, "Realised +40,00 €");
    assert_eq!(texts.accessible, "Example AG, realised gain 40,00 €, closed");
}

#[test]
fn a_loss_is_marked_and_read_as_a_loss_and_an_older_price_is_named() {
    let mut row = PositionRow::bare(DEPOT, 1, &depot().0).unwrap();
    row.quantity = Some(units("2"));
    row.price = Some(per_unit("10"));
    row.price_date = Some(day(12, 2));
    row.value = Some(eur(2_000));
    row.gain = Some(Gain { amount: eur(-500), percent: Some(dec("-20")) });
    row.cost_known = true;
    row.mismatch = true;

    let texts = position_texts(&row, Some(day(12, 9)), None, settings());

    assert_eq!(texts.subtitle, "IE00B4L5Y983 · 2 × 10,00 € · price from 2 Dec");
    assert_eq!((texts.gain.as_str(), texts.development), ("-5,00 € · -20,0 %", Development::Worse));
    assert!(texts.warning.is_some());
    assert!(texts.accessible.contains("loss 5,00 € (20,0 %)"), "{}", texts.accessible);
    assert!(texts.accessible.ends_with("quantity your bank reports."), "{}", texts.accessible);
}

#[test]
fn positions_sort_by_value_name_or_gain_with_unknown_figures_last() {
    let base = PositionRow::bare(DEPOT, 1, &depot().0).unwrap();
    let make = |id, name: &str, value: Option<i64>, gain: Option<i64>| PositionRow {
        security_id: id,
        name: name.into(),
        value: value.map(eur),
        gain: gain.map(|minor| Gain { amount: eur(minor), percent: None }),
        ..base.clone()
    };
    let rows = vec![
        make(1, "beta", Some(500), Some(-10)),
        make(2, "Alpha", None, None),
        make(3, "gamma", Some(900), Some(5)),
        make(4, "Delta", Some(500), None),
    ];
    for (sort, order) in
        [(PositionSort::Value, [3, 1, 4, 2]), (PositionSort::Name, [2, 1, 4, 3]), (PositionSort::Gain, [3, 1, 2, 4])]
    {
        let mut sorted = rows.clone();
        sort_positions(&mut sorted, sort);
        assert_eq!(sorted.iter().map(|row| row.security_id).collect::<Vec<_>>(), order, "{sort:?}");
        assert_eq!(PositionSort::from_name(sort.name()), Some(sort));
    }
}

#[test]
fn closed_positions_follow_under_their_heading_and_a_type_filter_keeps_them() {
    let (database, etf, stock, bond) = depot();
    let rows = position_rows(&database, DEPOT, 2026);
    let ids = |items: &[HoldingsItem]| -> Vec<Option<u64>> {
        items
            .iter()
            .map(|item| match item {
                HoldingsItem::Position(row) => Some(row.security_id),
                HoldingsItem::ClosedHeading { .. } | HoldingsItem::Depot(_) => None,
            })
            .collect()
    };

    let collapsed = holdings_items(rows.clone(), PositionSort::Value, None, false);
    assert_eq!(ids(&collapsed), [Some(etf), Some(bond), None]);
    assert_eq!(collapsed[2], HoldingsItem::ClosedHeading { count: 1, expanded: false });
    let expanded = holdings_items(rows.clone(), PositionSort::Value, None, true);
    assert_eq!(ids(&expanded), [Some(etf), Some(bond), None, Some(stock)]);
    let bonds = holdings_items(rows.clone(), PositionSort::Value, Some(SecurityKind::Bond), false);
    assert_eq!(ids(&bonds), [Some(bond), None]);
    assert_eq!(kinds_present(&rows), [SecurityKind::Etf, SecurityKind::Bond], "only open positions");
    assert_eq!(closed_heading_text(1), "Closed Positions (1)");
}

#[test]
fn the_distribution_shares_the_known_values_by_type() {
    let (database, ..) = depot();
    let mut rows = position_rows(&database, DEPOT, 2026);
    let mut unknown = rows[0].clone();
    unknown.value = None;
    unknown.security_id = 99;
    rows.push(unknown);

    let distribution = distribution(&rows, Currency::EUR);

    // 1.650,00 € and 298,50 € of 1.948,50 €.
    assert_eq!(
        distribution.shares,
        [
            KindShare { kind: SecurityKind::Etf, value: eur(165_000), per_mille: 847 },
            KindShare { kind: SecurityKind::Bond, value: eur(29_850), per_mille: 153 },
        ]
    );
    assert_eq!(distribution.unknown, 1);
    assert_eq!(share_text(847, settings()), "84,7 %");
    assert_eq!(share_accessible(&distribution.shares[1], settings()), "Bonds, 298,50 €, 15,3 %");
    for (part, total, per_mille) in [(1, 3, 333), (2, 3, 667), (1, 2_000, 1), (1, 2_001, 0), (5, 5, 1_000)] {
        assert_eq!(rounded_share(part, total), per_mille, "{part}/{total}");
    }
}

#[test]
fn each_header_gain_is_coloured_by_its_own_sign_and_read_with_its_word() {
    let (database, ..) = depot();
    let rows = position_rows(&database, DEPOT, 2026);
    let summary = depot_summary(&database, DEPOT, &rows, 2026);
    let gain = |minor: i64| Gain { amount: eur(minor), ..summary.unrealised.unwrap() };
    let cases = [
        // (unrealised, realised this year, their developments)
        (Some(gain(5_000)), Some(eur(-4_000)), Development::Better, Development::Worse),
        (Some(gain(-5_000)), Some(eur(4_000)), Development::Worse, Development::Better),
        (Some(gain(-5_000)), Some(eur(-4_000)), Development::Worse, Development::Worse),
        (Some(gain(0)), Some(eur(0)), Development::Same, Development::Same),
        (None, None, Development::Same, Development::Same),
    ];
    for (unrealised, realised, unrealised_development, realised_development) in cases {
        let summary = DepotSummary { unrealised, realised_this_year: realised, ..summary.clone() };
        assert_eq!(unrealised_text(&summary, settings()).development, unrealised_development, "{unrealised:?}");
        assert_eq!(
            realised_text(&summary, Currency::EUR, settings()).development,
            realised_development,
            "{realised:?}"
        );
    }
    let summary = DepotSummary { unrealised: Some(gain(-5_000)), realised_this_year: Some(eur(4_000)), ..summary };
    assert!(unrealised_text(&summary, settings()).spoken.starts_with("loss 50,00 €"));
    assert_eq!(realised_text(&summary, Currency::EUR, settings()).spoken, "gain 40,00 €");
}

#[test]
fn the_header_adds_up_the_known_gains_and_says_what_it_leaves_out() {
    let (database, ..) = depot();
    let rows = position_rows(&database, DEPOT, 2026);

    let summary = depot_summary(&database, DEPOT, &rows, 2026);

    assert_eq!(summary.value, Some(eur(194_850)));
    assert_eq!(summary.prices, Some((day(6, 1), None, SnapshotSource::Manual)));
    assert_eq!(summary.unrealised.map(|gain| gain.amount), Some(eur(5_000)));
    assert_eq!((summary.unrealised_left_out, summary.realised_left_out), (1, 0));
    assert_eq!(summary.realised_this_year, Some(eur(4_000)));
    assert_eq!(unrealised_text(&summary, settings()).text, "+50,00 € · +3,1 %");
    assert_eq!(realised_heading(2026), "Realised in 2026");
    assert_eq!(realised_text(&summary, Currency::EUR, settings()).text, "+40,00 €");
    assert_eq!(left_out_text(&summary).as_deref(), Some("Without 1 position whose gain isn’t known."));
    assert_eq!(prices_text(&summary), "Prices as of 1 June 2026 · entered by you");
    assert_eq!(stale_prices_text(&summary, day(6, 6)), None);
    assert_eq!(stale_prices_text(&summary, day(6, 8)).as_deref(), Some("The prices are 7 days old."));
    let nothing = DepotSummary { realised_this_year: None, realised_left_out: 0, ..summary.clone() };
    assert_eq!(realised_text(&nothing, Currency::EUR, settings()).text, "0,00 €");
    let unknown = DepotSummary { realised_this_year: None, realised_left_out: 1, ..summary };
    assert_eq!(realised_text(&unknown, Currency::EUR, settings()).text, UNKNOWN);
    let both = "Without 1 position whose gain isn’t known.\nRealised gains without 1 position: not all of its purchases and sales are known.";
    assert_eq!(left_out_text(&unknown).as_deref(), Some(both));
}

#[test]
fn movements_are_listed_newest_first_under_their_month() {
    let (database, etf, ..) = depot();

    let items = movement_items(movement_rows(&database, DEPOT, None));

    let shape: Vec<String> = items
        .iter()
        .map(|item| match item {
            MovementItem::Month(year, month) => format!("{year}-{month}"),
            MovementItem::Entry(row) => row.entry.date.day().to_string(),
        })
        .collect();
    assert_eq!(shape, ["2026-4", "2", "2026-3", "2", "2026-2", "4", "2026-1", "10", "4"]);
    let etf_only = movement_rows(&database, DEPOT, Some(etf));
    assert_eq!(etf_only.len(), 2);
    assert!(etf_only.iter().all(|row| row.entry.security_id == etf));
}

#[test]
fn an_entrys_row_says_what_happened_what_it_cost_and_where_it_came_from() {
    let (database, etf, _, bond) = depot();
    let rows = movement_rows(&database, DEPOT, None);
    let find = |security: u64, month: u32| {
        rows.iter().find(|r| r.entry.security_id == security && r.entry.date.month() == month).unwrap()
    };

    let buy = entry_texts(find(etf, 2), true, None, settings());
    assert_eq!(buy.title, "World ETF");
    assert_eq!(buy.subtitle, "2026-02-04 · Buy 5 × 120,00 € · entered by you");
    assert_eq!(buy.amount, Some(eur(-60_000)));
    assert_eq!(buy.accessible, "World ETF, 4 February 2026 · Buy 5 × 120,00 € · entered by you, -600,00 €");

    let transfer = entry_texts(find(bond, 1), false, None, settings());
    assert_eq!(transfer.title, "Transfer In 3 · cost unknown");
    assert_eq!((transfer.subtitle.as_str(), transfer.amount), ("2026-01-10 · entered by you", None));

    let mut excluded = find(etf, 1).clone();
    excluded.entry.state = EntryState::Excluded;
    excluded.entry.payment = kontofux_core::depot::PaymentLink::Chosen(1);
    excluded.entry.kind = EntryKind::Split { new: 4, old: 1 };
    let texts = entry_texts(&excluded, false, None, settings());
    assert_eq!(texts.title, "Split 1:4");
    assert_eq!(texts.status.as_deref(), Some("Not counted"));
    assert!(texts.linked && texts.accessible.ends_with("Not counted, Linked to its payment"), "{}", texts.accessible);
}

#[test]
fn the_mismatch_banner_says_how_entries_and_bank_differ() {
    let s = settings();
    let fewer = QuantityMatch::Fewer { entries: dec("10"), bank: dec("40"), split: Some((4, 1)) };
    let text = mismatch_text(fewer, QuantityKind::Units, s).unwrap();
    assert!(text.starts_with("Your entries explain 10 of the 40 your bank reports."), "{text}");
    assert!(text.ends_with("A 1:4 split would explain the difference."), "{text}");
    for bank in ["0", "10"] {
        let short = QuantityMatch::Fewer { entries: dec("-330"), bank: dec(bank), split: None };
        let text = "Your entries sell 330 more than they hold: older purchases or a transfer in may be missing.";
        assert_eq!(mismatch_text(short, QuantityKind::Units, s).as_deref(), Some(text), "{bank} at the bank");
    }
    let nothing = QuantityMatch::Fewer { entries: dec("0"), bank: dec("10"), split: None };
    assert!(mismatch_text(nothing, QuantityKind::Units, s).unwrap().starts_with("Your entries explain 0 of the 10"));
    let more = QuantityMatch::More { entries: dec("12.5"), bank: dec("10") };
    assert!(mismatch_text(more, QuantityKind::Units, s).unwrap().starts_with("Your entries hold 2,5 more"));
    let nominal = QuantityKind::FaceAmount(Currency::EUR);
    let gone = mismatch_text(QuantityMatch::NotListed { entries: dec("2000") }, nominal, s).unwrap();
    assert!(gone.contains("still hold 2.000 €"), "{gone}");
    assert_eq!(mismatch_text(QuantityMatch::Equal, QuantityKind::Units, s), None);
}

#[test]
fn a_positions_detail_names_the_source_of_each_figure() {
    let (database, etf, stock, bond) = depot();

    let detail = position_detail(&database, DEPOT, etf, 2026, settings()).unwrap();
    assert_eq!(detail.identifiers, "ISIN IE00B4L5Y983 · ETFs");
    assert_eq!((detail.value.as_str(), detail.holding.as_str()), ("1.650,00 €", "15 × 110,00 €"));
    assert_eq!(detail.price_as_of.as_deref(), Some("Price as of 1 June 2026"));
    assert_eq!(detail.cost, "Cost 1.600,00 € · average 106,6667 €");
    assert_eq!(detail.cost_source, "Cost basis from your entries");
    assert_eq!((detail.mismatch.as_ref(), detail.realised.as_ref()), (None, None));

    let detail = position_detail(&database, DEPOT, bond, 2026, settings()).unwrap();
    assert_eq!((detail.gain.as_str(), detail.cost.as_str()), (UNKNOWN, "Cost unknown"));
    assert_eq!(detail.cost_source, "Unknown: the cost of 3 isn’t known.");

    let detail = position_detail(&database, DEPOT, stock, 2026, settings()).unwrap();
    assert_eq!(detail.realised.as_deref(), Some("Realised +40,00 € (2026: +40,00 €)"));
    assert!(detail.realised_note.is_some(), "the sale's taxes aren't known");
    assert_eq!(position_detail(&database, DEPOT, 999, 2026, settings()), None);
}

#[test]
fn a_linked_depot_says_when_its_bank_sends_nothing_or_needs_a_tan() {
    let services = |holdings, tan| AccountServices {
        balance: Availability::NotOffered,
        transactions: Availability::NotOffered,
        statements: Availability::NotOffered,
        transfers: Availability::NotOffered,
        instant_transfers: Availability::NotOffered,
        scheduled_transfers: Availability::NotOffered,
        standing_orders: Availability::NotOffered,
        standing_order_changes: Availability::NotOffered,
        standing_order_change_rules: None,
        payee_verification: Availability::NotOffered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings,
        holdings_tan_required: tan,
        depot_movements: Availability::NotOffered,
        statements_tan_required: false,
        more: Default::default(),
    };
    let nothing = services(Availability::NotOffered, false);
    assert!(bank_note(true, Some(&nothing), false).unwrap().contains("doesn’t provide statements"));
    assert_eq!(bank_note(true, Some(&services(Availability::Offered, true)), false), Some(tan_note()));
    assert_eq!(bank_note(true, Some(&services(Availability::Offered, false)), false), None);
    assert_eq!(bank_note(false, Some(&nothing), false), None, "a manual depot");
    assert_eq!(bank_note(true, None, false), None, "not reported yet");
    assert_eq!(bank_note(true, Some(&nothing), true), bank_note(true, Some(&nothing), false));
    let both = AccountServices { depot_movements: Availability::Offered, ..services(Availability::Offered, false) };
    assert_eq!(bank_note(true, Some(&both), true), Some(movements_tan_note()), "only the movements");
    assert_eq!(bank_note(true, Some(&both), false), None);
    let all = AccountServices { holdings_tan_required: true, ..both };
    assert_eq!(bank_note(true, Some(&all), true), Some(tan_note()), "all of it is left out");
}

#[test]
fn a_long_list_of_entries_is_shown_in_full_on_the_movements_page() {
    assert_eq!(more_entries_text(DETAIL_ENTRIES), None);
    assert_eq!(more_entries_text(DETAIL_ENTRIES + 1).as_deref(), Some("Show All 101 Purchases and Sales"));
}

// ---------------------------------------------------------------------------
// Several depots
// ---------------------------------------------------------------------------

const SECOND: u64 = 3;

/// [`depot`] and a second depot (3) that holds the same ETF (2 units), a fund
/// (1 unit, at a loss) and the same stock, bought and sold; prices on 1 June.
/// Returns the database and the ETF, stock, bond and fund.
fn two_depots() -> (Database, u64, u64, u64, u64) {
    let (mut database, etf, stock, bond) = depot();
    let second = database.add_account("Investments", "Retirement".into(), AccountType::Depot, eur(0));
    assert_eq!(second, SECOND);
    let fund = database
        .add_security(SecurityDraft {
            isin: None,
            wkn: None,
            name: "Global Fund".into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::Units,
            kind: Some(SecurityKind::Fund),
        })
        .unwrap();
    for draft in [
        entry(etf, day(5, 5), EntryKind::Buy(trade("2", "100", 20_000))),
        entry(fund, day(5, 6), EntryKind::Buy(trade("1", "50", 5_000))),
        entry(stock, day(3, 3), EntryKind::Buy(trade("1", "50", 5_000))),
        entry(stock, day(4, 3), EntryKind::Sell(trade("1", "55", 5_500))),
    ] {
        database.add_security_entry(SECOND, draft).unwrap();
    }
    database.record_manual_snapshot(SECOND, day(6, 1), &[(etf, per_unit("110")), (fund, per_unit("40"))]).unwrap();
    (database, etf, stock, bond, fund)
}

fn pages_of(database: &Database, today: Date) -> Vec<DepotPage> {
    [DEPOT, SECOND].into_iter().map(|id| depot_page(database, id, today).unwrap()).collect()
}

/// Each item as (depot, security): a depot's heading has no security, the
/// closed positions' heading neither.
fn keys(items: &[HoldingsItem]) -> Vec<(Option<u64>, Option<u64>)> {
    items
        .iter()
        .map(|item| match item {
            HoldingsItem::Depot(heading) => (Some(heading.account_id), None),
            HoldingsItem::Position(row) => (Some(row.account_id), Some(row.security_id)),
            HoldingsItem::ClosedHeading { .. } => (None, None),
        })
        .collect()
}

fn heading_of(items: &[HoldingsItem], account_id: u64) -> &DepotHeading {
    items
        .iter()
        .find_map(|item| match item {
            HoldingsItem::Depot(heading) if heading.account_id == account_id => Some(&**heading),
            _ => None,
        })
        .unwrap()
}

#[test]
fn one_depots_page_is_what_its_holdings_tab_always_showed() {
    let (database, ..) = depot();
    let today = day(6, 2);

    let page = depot_page(&database, DEPOT, today).unwrap();

    let rows = position_rows(&database, DEPOT, 2026);
    assert_eq!(page.rows, rows);
    assert_eq!(page.summary, depot_summary(&database, DEPOT, &rows, 2026));
    assert_eq!((page.name.as_str(), page.currency), ("Broker", Currency::EUR));
    assert_eq!(page.statement_date, Some(day(6, 1)));
    assert_eq!(page.menu, depot_edit::holdings_menu(false, None, true, true));
    assert_eq!(page.note, None);
    assert_eq!(depot_page(&database, 99, today), None);
}

#[test]
fn several_depots_list_their_positions_under_a_heading_each_also_the_same_security() {
    let (database, etf, stock, bond, fund) = two_depots();
    let pages = pages_of(&database, day(6, 2));

    let items = holdings_items_by_depot(&pages, PositionSort::Value, None, true);

    let (first, second) = (Some(DEPOT), Some(SECOND));
    assert_eq!(
        keys(&items),
        [
            (first, None),
            (first, Some(etf)),
            (first, Some(bond)),
            (second, None),
            (second, Some(etf)),
            (second, Some(fund)),
            (None, None),
            // Closed ones by name; the same security in both depots order.
            (first, Some(stock)),
            (second, Some(stock)),
        ]
    );
    assert_eq!(items[6], HoldingsItem::ClosedHeading { count: 2, expanded: true });
    for page in &pages {
        let heading = heading_of(&items, page.account_id);
        assert_eq!((heading.value, heading.gain), (page.summary.value, page.summary.unrealised));
        assert_eq!((heading.name.as_str(), heading.menu), (page.name.as_str(), page.menu));
    }
    assert_eq!(heading_of(&items, SECOND).value, Some(eur(26_000)));

    let collapsed = holdings_items_by_depot(&pages, PositionSort::Value, None, false);
    assert_eq!(collapsed.len(), 7, "{collapsed:?}");
    let by_name = holdings_items_by_depot(&pages, PositionSort::Name, None, false);
    let order = [(first, None), (first, Some(bond)), (first, Some(etf)), (second, None), (second, Some(fund))];
    assert_eq!(keys(&by_name)[..5], order, "sorted inside each depot");
}

#[test]
fn a_type_filter_leaves_out_depots_without_a_match_and_their_headings_sum_what_is_shown() {
    let (mut database, etf, _, bond, fund) = two_depots();
    let pages = pages_of(&database, day(6, 2));

    let etfs = holdings_items_by_depot(&pages, PositionSort::Value, Some(SecurityKind::Etf), false);
    let (first, second) = (Some(DEPOT), Some(SECOND));
    assert_eq!(keys(&etfs), [(first, None), (first, Some(etf)), (second, None), (second, Some(etf)), (None, None)]);
    let heading = heading_of(&etfs, DEPOT);
    assert_eq!(heading.value, Some(eur(165_000)), "the ETF's value, not the depot's");
    assert_eq!(heading.gain.map(|gain| gain.amount), Some(eur(5_000)));
    assert_eq!(heading_of(&etfs, SECOND).gain.map(|gain| gain.amount), Some(eur(2_000)));

    let bonds = holdings_items_by_depot(&pages, PositionSort::Value, Some(SecurityKind::Bond), false);
    assert_eq!(keys(&bonds), [(first, None), (first, Some(bond)), (None, None)], "the second depot has none");
    assert_eq!(heading_of(&bonds, DEPOT).gain, None, "the bond's cost isn't known");
    let funds = holdings_items_by_depot(&pages, PositionSort::Value, Some(SecurityKind::Fund), false);
    assert_eq!(keys(&funds), [(second, None), (second, Some(fund)), (None, None)]);
    assert_eq!(kinds_present(&pages.iter().flat_map(|page| page.rows.clone()).collect::<Vec<_>>()).len(), 3);

    // A position without a price: the heading's sum isn't known.
    let unpriced = security(&mut database, "DE0007164600", "Unpriced AG", SecurityKind::Stock);
    database.add_security_entry(SECOND, entry(unpriced, day(5, 7), EntryKind::Buy(trade("1", "10", 1_000)))).unwrap();
    let mut pages = pages_of(&database, day(6, 2));
    let fund_row = pages[1].rows.iter_mut().find(|row| row.security_id == fund).unwrap();
    fund_row.kind = SecurityKind::Stock;
    let stocks = holdings_items_by_depot(&pages, PositionSort::Value, Some(SecurityKind::Stock), false);
    assert_eq!(keys(&stocks)[..3], [(second, None), (second, Some(fund)), (second, Some(unpriced))]);
    assert_eq!(heading_of(&stocks, SECOND).value, None);
    assert_eq!(heading_texts(heading_of(&stocks, SECOND), settings()).value, UNKNOWN);
}

#[test]
fn several_depots_add_up_their_figures_only_where_all_are_known_in_one_currency() {
    let (database, ..) = two_depots();
    let pages = pages_of(&database, day(6, 2));

    let summary = combined_summary(&pages);

    assert_eq!(summary.value, Some(eur(194_850 + 26_000)));
    assert_eq!(summary.prices, None);
    assert_eq!(summary.unrealised.map(|gain| gain.amount), Some(eur(5_000 + 2_000 - 1_000)));
    assert_eq!(summary.unrealised_left_out, 1, "the bond");
    assert_eq!(realised_text(&summary, Currency::EUR, settings()).text, "+45,00 €");
    assert_eq!(left_out_text(&summary).as_deref(), Some("Without 1 position whose gain isn’t known."));

    let mut unknown = pages.clone();
    unknown[1].summary.value = None;
    assert_eq!(combined_summary(&unknown).value, None);
    let mut dollars = pages.clone();
    let usd = Money::from_minor(500, Currency::new("USD").unwrap());
    dollars[1].summary.value = Some(Money::from_minor(26_000, Currency::new("USD").unwrap()));
    for row in &mut dollars[1].rows {
        if row.realised_this_year != Realised::NoSales {
            row.realised_this_year = Realised::Known(usd);
        }
        // Its open positions in dollars too, value and gain.
        row.value = row.value.map(|value| Money::from_minor(value.minor(), usd.currency()));
        if let Some(gain) = &mut row.gain {
            gain.amount = Money::from_minor(gain.amount.minor(), usd.currency());
        }
    }
    let summary = combined_summary(&dollars);
    assert_eq!(summary.value, None);
    assert_eq!(summary.unrealised, None, "gains in euros and dollars aren't added");
    assert_eq!(unrealised_text(&summary, settings()).text, UNKNOWN);
    assert_eq!(realised_text(&summary, Currency::EUR, settings()).text, UNKNOWN);
    assert_eq!(left_out_text(&summary), left_out_text(&combined_summary(&pages)), "no position left out");
}

#[test]
fn realised_gains_that_overflow_are_unknown_not_a_partial_sum() {
    let (database, ..) = depot();
    let mut rows = position_rows(&database, DEPOT, 2026);
    let huge = Money::from_minor(i64::MAX, Currency::EUR);
    let mut more = rows.clone();
    for row in rows.iter_mut().chain(&mut more) {
        if row.realised_this_year != Realised::NoSales {
            row.realised_this_year = Realised::Known(huge);
        }
    }
    rows.extend(more.clone());
    rows.extend(more);

    let summary = depot_summary(&database, DEPOT, &rows, 2026);

    assert_eq!(summary.realised_this_year, None);
    assert_eq!(realised_text(&summary, Currency::EUR, settings()).text, UNKNOWN);
}

#[test]
fn a_depots_heading_names_it_its_figures_and_old_prices_also_in_words() {
    let (database, ..) = two_depots();
    let items = holdings_items_by_depot(&pages_of(&database, day(6, 2)), PositionSort::Value, None, false);

    let texts = heading_texts(heading_of(&items, SECOND), settings());

    assert_eq!(texts.title, "Retirement");
    assert_eq!((texts.value.as_str(), texts.subtitle), ("260,00 €", None));
    assert_eq!((texts.gain.as_str(), texts.development), ("+10,00 € · +4,0 %", Development::Better));
    assert_eq!(texts.accessible, "Retirement, value 260,00 €, gain 10,00 € (4,0 %)");

    let items = holdings_items_by_depot(&pages_of(&database, day(6, 9)), PositionSort::Value, None, false);
    let texts = heading_texts(heading_of(&items, SECOND), settings());
    assert_eq!(texts.subtitle.as_deref(), Some("prices from 1 Jun"));
    assert!(texts.accessible.ends_with(", prices from 1 Jun"), "{}", texts.accessible);
}

#[test]
fn among_several_depots_closed_positions_and_movements_name_their_depot() {
    let (database, _, stock, ..) = two_depots();
    let pages = pages_of(&database, day(6, 2));
    let closed = pages[1].rows.iter().find(|row| row.security_id == stock).unwrap();

    let texts = position_texts(closed, pages[1].statement_date, Some("Retirement"), settings());
    assert!(texts.subtitle.starts_with("Retirement · "), "{}", texts.subtitle);
    assert!(texts.accessible.starts_with("Example AG, Retirement, "), "{}", texts.accessible);

    let rows = depots_movement_rows(&database, &[DEPOT, SECOND]);
    let order: Vec<(u64, u32, u32)> =
        rows.iter().map(|row| (row.entry.account_id, row.entry.date.month(), row.entry.date.day())).collect();
    assert_eq!(
        order,
        [(SECOND, 5, 6), (SECOND, 5, 5), (SECOND, 4, 3), (DEPOT, 4, 2), (SECOND, 3, 3), (DEPOT, 3, 2)]
            .into_iter()
            .chain([(DEPOT, 2, 4), (DEPOT, 1, 10), (DEPOT, 1, 4)])
            .collect::<Vec<_>>()
    );
    let texts = entry_texts(&rows[0], true, Some("Retirement"), settings());
    assert_eq!(texts.title, "Global Fund");
    assert!(texts.subtitle.starts_with("Retirement · "), "{}", texts.subtitle);
    assert_eq!(only_security_text("World ETF", None), "Only “World ETF”");
    assert_eq!(only_security_text("World ETF", Some("Retirement")), "Only “World ETF” in “Retirement”");
}

#[test]
fn several_depots_bank_notes_are_named_by_depot() {
    let (database, ..) = two_depots();
    let mut pages = pages_of(&database, day(6, 2));
    assert_eq!(depots_note(&pages), None);

    pages[1].note = Some(tan_note());

    let note = depots_note(&pages).unwrap();
    assert!(note.starts_with("Retirement: Your bank asks for a TAN"), "{note}");
    assert!(!note.contains('\n'), "one line per note");
}

#[test]
fn the_depots_of_a_selection_follow_the_sidebars_order_after_a_move() {
    use crate::accounts::AccountFilter;
    let mut database = Database::default();
    let broker = database.add_account("Retirement", "Broker".into(), AccountType::Depot, eur(0));
    let savings = database.add_account("Retirement", "Savings".into(), AccountType::Savings, eur(0));
    let fund = database.add_account("Retirement", "Fund".into(), AccountType::Depot, eur(0));
    let other = database.add_account("Other", "Other Depot".into(), AccountType::Depot, eur(0));
    let group = database.group_of(fund).unwrap().id;
    let content = |database: &Database, filter| ScopeContent::of_filter(database, filter);
    assert_eq!(content(&database, AccountFilter::Group(group)).depots, [broker, fund]);
    assert!(content(&database, AccountFilter::Group(group)).cash);

    assert!(database.place_account(fund, group, Some(broker)).unwrap());

    assert_eq!(content(&database, AccountFilter::Group(group)).depots, [fund, broker], "the group's new order");
    assert_eq!(content(&database, AccountFilter::All).depots, [fund, broker, other]);
    let other_group = database.group_of(other).unwrap().id;
    assert!(database.place_group(other_group, Some(group)).unwrap());
    assert_eq!(content(&database, AccountFilter::All).depots, [other, fund, broker], "groups in their order");
    let single = content(&database, AccountFilter::Account(savings));
    assert_eq!((single.depots.len(), single.cash, single.single), (0, true, true));
    assert_eq!(content(&database, AccountFilter::Account(broker)).selected_depot(), Some(broker));
}

#[test]
fn a_new_empty_depot_is_worth_nothing_and_keeps_the_sums_known() {
    let (mut database, ..) = two_depots();
    let new = database.add_account("Bank", "New Depot".into(), AccountType::Depot, eur(0));
    let today = day(6, 2);
    let mut pages = pages_of(&database, today);
    let empty = depot_page(&database, new, today).unwrap();
    assert_eq!(empty.summary.value, Some(eur(0)));
    pages.push(empty);

    assert_eq!(combined_summary(&pages).value, Some(eur(194_850 + 26_000)));
    let items = holdings_items_by_depot(&pages, PositionSort::Value, None, true);
    assert_eq!(heading_texts(heading_of(&items, new), settings()).value, "0,00 €");

    // One with an entry but no prices yet is unknown, not nothing.
    let security = database.securities()[0].id;
    let entry = EntryDraft {
        security_id: security,
        date: day(6, 1),
        settlement_date: None,
        kind: EntryKind::TransferIn {
            quantity: kontofux_core::Quantity { kind: kontofux_core::QuantityKind::Units, value: "1".parse().unwrap() },
            cost: None,
        },
        payment: kontofux_core::depot::PaymentLink::Open,
        note: None,
    };
    database.add_security_entry(new, entry).unwrap();
    assert_eq!(depot_page(&database, new, today).unwrap().summary.value, None);
}

#[test]
fn among_several_depots_an_open_row_names_its_depot_to_screen_readers_only() {
    let (database, ..) = two_depots();
    let pages = pages_of(&database, day(6, 2));
    let open = pages[0].rows.iter().find(|row| !row.closed).unwrap();

    let alone = position_texts(open, pages[0].statement_date, None, settings());
    let among = position_texts_among(open, pages[0].statement_date, Some("Broker"), settings());

    assert_eq!(among.subtitle, alone.subtitle, "the heading above says whose");
    assert_eq!(among.accessible, alone.accessible.replacen(&open.name, &format!("{}, Broker", open.name), 1));
    assert_eq!(position_texts_among(open, None, None, settings()), position_texts(open, None, None, settings()));
    let closed = pages.iter().flat_map(|page| &page.rows).find(|row| row.closed).unwrap();
    let texts = position_texts_among(closed, None, Some("Broker"), settings());
    assert!(texts.subtitle.starts_with("Broker"), "{}", texts.subtitle);
}

// A depot with only what its bank sends (the worked example of the savings
// plan: `kontofux_core::depot`'s tests of what is confirmed).

const FUND_ISIN: &str = "IE00B4L5Y983";
const SHARE_ISIN: &str = "DE0005140008";

/// Synchronizes the depot: the `movements` as (ISIN, sold, units, day,
/// amount) and the `positions` of `as_of` as (ISIN, units, average purchase
/// price, value).
fn sync(
    database: &mut Database,
    account_id: u64,
    movements: &[(&str, bool, &str, Date, i64)],
    as_of: Date,
    positions: &[(&str, &str, Option<&str>, i64)],
) {
    use kontofux_core::depot::merge::{
        MovementDirection, MovementIndicator, SyncHoldings, SyncMovement, SyncPosition, SyncSecurity, SyncedMovements,
    };
    use kontofux_core::BankExtras;
    let security = |isin: &str| SyncSecurity {
        isin: Some(Isin::new(isin).unwrap()),
        wkn: None,
        name: if isin == FUND_ISIN { "World ETF".into() } else { "Example AG".into() },
        type_code: None,
        extras: BankExtras::default(),
    };
    let entries = movements.iter().map(|&(isin, sold, quantity, date, amount)| SyncMovement {
        security: security(isin),
        direction: if sold { MovementDirection::Delivery } else { MovementDirection::Receipt },
        indicator: MovementIndicator::Settlement,
        quantity: units(quantity),
        settlement: Some(eur(amount)),
        price: None,
        trade_date: Some(date),
        settlement_date: Some(date.add_days(2)),
        reversal: false,
        narrative: String::new(),
        extras: BankExtras::default(),
    });
    let positions = positions.iter().map(|&(isin, quantity, average, value)| SyncPosition {
        security: security(isin),
        quantity: units(quantity),
        price: None,
        price_date: None,
        market_values: vec![eur(value)],
        cost_price: average.map(per_unit),
        purchase_date: None,
        extras: BankExtras::default(),
    });
    let batch = kontofux_core::SyncBatch {
        connection_id: 1,
        account_id,
        fetched_at: kontofux_core::Timestamp(1_000),
        fetched_on: as_of,
        booked_balance: None,
        available_balance: None,
        balance_details: BankExtras::default(),
        statements: Vec::new(),
        transactions: None,
        holdings: Some(SyncHoldings {
            as_of: Some(as_of),
            as_of_minutes: None,
            total_value: None,
            positions: positions.collect(),
            complete: true,
            extras: BankExtras::default(),
        }),
        security_movements: Some(SyncedMovements {
            from: as_of.add_days(-90),
            to: as_of,
            entries: entries.collect(),
            complete: true,
            statements: Vec::new(),
        }),
        movements_need_tan: None,
    };
    database.apply_sync_batch(batch).unwrap();
}

/// A depot (1) linked to its bank, not synchronized yet.
fn bank_depot_without_history() -> Database {
    use kontofux_core::{BackendId, BankAccount, ConnectionKind, FinTsPinTan, LinkDecision};
    let mut database = Database::empty();
    let login = FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    };
    let backend = BackendId::new("fake").unwrap();
    let connection = database.add_bank_connection("Bank".into(), ConnectionKind::FinTsPinTan(login), backend, None);
    let depot = database.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0));
    let remote =
        BankAccount { backend_ref: Some("depot".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    database.link_bank_accounts(connection, &[(remote, LinkDecision::Link(depot))]).unwrap();
    assert_eq!((connection, depot), (1, 1));
    database
}

/// A depot (1) linked to its bank, which sent: a savings plan of 360 units
/// with its last three purchases, then a sale of 20 at 96 €; and 5 shares
/// from before.
fn bank_depot() -> Database {
    let mut database = bank_depot_without_history();
    let depot = 1;
    let purchases = [
        (FUND_ISIN, false, "10", day(10, 5), 93_000),
        (FUND_ISIN, false, "10", day(11, 5), 94_000),
        (FUND_ISIN, false, "10", day(12, 4), 95_000),
    ];
    let share = (SHARE_ISIN, "5", Some("100"), 55_000);
    sync(&mut database, depot, &purchases, day(12, 10), &[(FUND_ISIN, "360", Some("77.50"), 3_456_000), share]);
    let sale = [(FUND_ISIN, true, "20", day(12, 14), 192_000)];
    sync(&mut database, depot, &sale, day(12, 17), &[(FUND_ISIN, "340", Some("78.50"), 3_264_000), share]);
    database
}

#[test]
fn a_depot_with_only_the_bank_s_data_shows_what_is_known_and_no_warning() {
    let database = bank_depot();
    let page = depot_page(&database, 1, day(12, 17)).unwrap();
    let fund = page.rows.iter().find(|row| row.name == "World ETF").unwrap();

    let texts = position_texts(fund, page.statement_date, None, settings());
    assert_eq!(texts.warning, None);
    assert_eq!(texts.gain, "+5.950,00 € · +22,3 %", "the bank's average price tells the cost");
    assert_eq!(texts.accessible, "World ETF, value 32.640,00 €, gain 5.950,00 € (22,3 %)");

    let detail = position_detail(&database, 1, fund.security_id, 2026, settings()).unwrap();
    assert_eq!(detail.realised.as_deref(), Some("Realised — (2026: —)"));
    assert_eq!(detail.realised_development, Development::Same);
    let note = "The gain of a sale isn’t known: its amount, or an earlier purchase with its day and cost, is missing.";
    assert_eq!(detail.realised_note.as_deref(), Some(note));
    assert!(!detail.mismatch_warning);
    let banner = "Your bank didn’t send all purchases of this position. They are only needed for realised gains.";
    assert_eq!(detail.mismatch.as_deref(), Some(banner));

    // The header: the gains held are known, those realised aren't.
    let summary = &page.summary;
    assert_eq!(unrealised_text(summary, settings()).text, "+6.000,00 € · +22,1 %");
    let realised = realised_text(summary, Currency::EUR, settings());
    assert_eq!((realised.text.as_str(), realised.spoken.as_str()), (UNKNOWN, "unknown"));
    let left_out = "Realised gains without 2 positions: not all of their purchases and sales are known.\n\
                    Sales from before 10 December 2026 may be missing.";
    assert_eq!(left_out_text(summary).as_deref(), Some(left_out));
    assert_eq!(combined_summary(std::slice::from_ref(&page)).realised_left_out, 2);
}

#[test]
fn without_a_cost_from_the_bank_the_detail_says_what_the_purchases_are_for() {
    let mut database = bank_depot();
    sync(&mut database, 1, &[], day(12, 18), &[(FUND_ISIN, "340", None, 3_264_000)]);
    let fund = position_rows(&database, 1, 2026).into_iter().find(|row| row.name == "World ETF").unwrap();
    assert!(!fund.mismatch && !fund.cost_known);
    let detail = position_detail(&database, 1, fund.security_id, 2026, settings()).unwrap();
    let banner = "Your bank didn’t send all purchases of this position. With them, Kontofux can work out its gain.";
    assert_eq!((detail.mismatch.as_deref(), detail.mismatch_warning), (Some(banner), false));

    // The shares are gone without a sale: nobody knows what they brought.
    let page = depot_page(&database, 1, day(12, 18)).unwrap();
    assert_eq!((page.rows.len(), page.summary.realised_left_out), (1, 2));
}

#[test]
fn a_position_sold_in_full_says_that_its_gain_is_unknown() {
    let mut database = bank_depot();
    sync(&mut database, 1, &[(FUND_ISIN, true, "340", day(12, 18), 3_264_000)], day(12, 22), &[]);
    let rows = position_rows(&database, 1, 2026);
    let fund = rows.iter().find(|row| row.name == "World ETF").unwrap();
    assert!(fund.closed && !fund.mismatch);
    let texts = position_texts(fund, Some(day(12, 22)), None, settings());
    assert_eq!((texts.gain.as_str(), texts.development, texts.warning), ("Realised —", Development::Same, None));
    assert_eq!(texts.accessible, "World ETF, realised gain unknown, closed");
}

#[test]
fn the_user_s_own_entries_keep_the_warning_until_they_explain_the_position() {
    let mut database = bank_depot();
    let fund = position_rows(&database, 1, 2026).into_iter().find(|row| row.name == "World ETF").unwrap().security_id;
    let older = |quantity: &str, amount| entry(fund, day(1, 5), EntryKind::Buy(trade(quantity, "75", amount)));

    database.add_security_entry(1, older("30", 225_000)).unwrap();
    let rows = position_rows(&database, 1, 2026);
    let texts = position_texts(row(&rows, fund), Some(day(12, 17)), None, settings());
    assert!(texts.warning.is_some() && texts.accessible.ends_with("quantity your bank reports."));
    let detail = position_detail(&database, 1, fund, 2026, settings()).unwrap();
    assert!(detail.mismatch_warning && detail.mismatch.unwrap().starts_with("Your entries explain 40 of the 340"));

    database.add_security_entry(1, older("300", 2_250_000)).unwrap();
    let detail = position_detail(&database, 1, fund, 2026, settings()).unwrap();
    // 1.920 € - 20 × 75 €.
    assert_eq!(detail.realised.as_deref(), Some("Realised +420,00 € (2026: +420,00 €)"));
    assert_eq!((detail.mismatch, detail.mismatch_warning), (None, false));

    // The sum is of what is known, and names what it lacks.
    let page = depot_page(&database, 1, day(12, 17)).unwrap();
    assert_eq!(realised_text(&page.summary, Currency::EUR, settings()).text, "+420,00 €");
    let left_out = "Realised gains without 1 position: not all of its purchases and sales are known.\n\
                    Sales from before 10 December 2026 may be missing.";
    assert_eq!(left_out_text(&page.summary).as_deref(), Some(left_out));
}

#[test]
fn a_bank_s_entries_holding_more_than_the_bank_keep_the_warning() {
    let mut database = bank_depot();
    sync(&mut database, 1, &[], day(12, 18), &[(FUND_ISIN, "4", Some("78.50"), 38_400)]);
    let rows = position_rows(&database, 1, 2026);
    let fund = rows.iter().find(|row| row.name == "World ETF").unwrap();
    assert!(fund.mismatch, "a sale is missing: 10 by the entries, 4 by the bank");
}

#[test]
fn the_banner_s_actions_lead_to_the_realised_gain() {
    use crate::depot_edit::{mismatch_actions, mismatch_entry, EntryChoice, MismatchAction};
    let database = bank_depot();
    let fund = position_rows(&database, 1, 2026).into_iter().find(|row| row.name == "World ETF").unwrap().security_id;
    let matched = database.depot_position(1, fund).unwrap().unwrap().quantity_match;
    assert!(matches!(matched, Some(QuantityMatch::Fewer { split: Some((34, 1)), .. })), "by chance: {matched:?}");
    let detail = position_detail(&database, 1, fund, 2026, settings()).unwrap();
    let actions = mismatch_actions(matched, detail.mismatch_warning, true);
    assert_eq!(actions, [MismatchAction::AddPurchase, MismatchAction::UseBankAverage]);

    // The missing 330 units, bought at 75 € or at the bank's average price.
    for (action, expected) in
        [(MismatchAction::AddPurchase, "+420,00 €"), (MismatchAction::UseBankAverage, "+350,00 €")]
    {
        let mut database = database.clone();
        let (choice, prefill) = mismatch_entry(&database, 1, fund, action).unwrap();
        let (quantity, date) = (prefill.quantity.unwrap(), prefill.date.unwrap());
        assert_eq!((quantity, date), (dec("330"), day(10, 4)), "{action:?}");
        let kind = match choice {
            EntryChoice::Buy => EntryKind::Buy(trade("330", "75", 2_475_000)),
            _ => EntryKind::TransferIn { quantity: units("330"), cost: prefill.cost },
        };
        database.add_security_entry(1, entry(fund, date, kind)).unwrap();
        let detail = position_detail(&database, 1, fund, 2026, settings()).unwrap();
        assert_eq!(detail.realised, Some(format!("Realised {expected} (2026: {expected})")), "{action:?}");
        assert_eq!((detail.mismatch, detail.realised_note.is_some()), (None, true), "only the note about taxes");
    }
}

#[test]
fn a_split_missing_since_the_entries_agreed_keeps_the_sign_and_its_explanation() {
    let mut database = bank_depot_without_history();
    let bought = [(SHARE_ISIN, false, "10", day(12, 18), 110_000)];
    sync(&mut database, 1, &bought, day(12, 22), &[(SHARE_ISIN, "10", None, 110_000)]);
    sync(&mut database, 1, &[], day(12, 23), &[(SHARE_ISIN, "40", None, 110_000)]);
    let rows = position_rows(&database, 1, 2026);
    let texts = position_texts(&rows[0], Some(day(12, 23)), None, settings());
    assert!(texts.warning.is_some());
    let detail = position_detail(&database, 1, rows[0].security_id, 2026, settings()).unwrap();
    assert!(detail.mismatch_warning);
    let text = detail.mismatch.unwrap();
    assert!(text.starts_with("Your entries explain 10 of the 40 your bank reports."), "{text}");
    assert!(text.ends_with("A 1:4 split would explain the difference."), "{text}");
}

#[test]
fn an_account_set_up_this_year_doesn_t_claim_that_nothing_was_sold() {
    let mut database = bank_depot_without_history();
    let page = |database: &Database, today| depot_page(database, 1, today).unwrap();
    let texts =
        |page: &DepotPage| (realised_text(&page.summary, Currency::EUR, settings()).text, left_out_text(&page.summary));
    assert_eq!(texts(&page(&database, day(12, 10))), ("0,00 €".into(), None), "not synchronized yet");

    // Empty since a sale in spring, for all Kontofux knows.
    sync(&mut database, 1, &[], day(12, 10), &[]);
    let empty = page(&database, day(12, 10));
    let note = Some("Sales from before 10 December 2026 may be missing.".to_string());
    assert_eq!(texts(&empty), (UNKNOWN.to_string(), note.clone()));
    let combined = combined_summary(&[empty.clone(), empty]);
    assert_eq!(
        (realised_text(&combined, Currency::EUR, settings()).text, left_out_text(&combined)),
        (UNKNOWN.into(), note.clone())
    );

    // A purchase and a sale since then: the known gain, with the note.
    let trades = [(FUND_ISIN, false, "10", day(12, 11), 93_000), (FUND_ISIN, true, "10", day(12, 15), 96_000)];
    sync(&mut database, 1, &trades, day(12, 21), &[]);
    assert_eq!(texts(&page(&database, day(12, 21))), ("+30,00 €".into(), note));
    // From the next year on it is known.
    let next_year = Date::new(2027, 1, 11).unwrap();
    assert_eq!(texts(&page(&database, next_year)), ("0,00 €".into(), None));
}
