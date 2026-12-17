/* depot_rows/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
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
    use AccountType::{Checking, Depot};
    let one = |types: &[(u64, AccountType)], single| Pages::of(scope_content(types, single));
    type Case<'a> = (&'a [(u64, AccountType)], bool, ScopeContent, Pages);
    let cases: [Case; 6] = [
        (&[(7, Depot)], true, ScopeContent::OneDepot(7), Pages { holdings: true, transactions: false, reports: false }),
        (&[(7, Depot)], false, ScopeContent::OnlyDepots, Pages { holdings: false, transactions: true, reports: false }),
        (&[(7, Depot), (8, Depot)], false, ScopeContent::OnlyDepots, one(&[(1, Depot), (2, Depot)], false)),
        (
            &[(7, Depot), (1, Checking)],
            false,
            ScopeContent::Mixed,
            Pages { holdings: false, transactions: true, reports: true },
        ),
        (&[(1, Checking)], true, ScopeContent::Mixed, Pages { holdings: false, transactions: true, reports: true }),
        (&[], false, ScopeContent::NoAccounts, Pages { holdings: false, transactions: true, reports: true }),
    ];
    for (accounts, single, content, pages) in cases {
        assert_eq!(scope_content(accounts, single), content, "{accounts:?}");
        assert_eq!(Pages::of(content), pages, "{accounts:?}");
        let shown = [OVERVIEW_PAGE, HOLDINGS_PAGE, TRANSACTIONS_PAGE, REPORTS_PAGE, STATEMENTS_PAGE];
        assert_eq!(pages.count(), shown.iter().filter(|page| pages.shows(page)).count(), "{accounts:?}");
    }
}

#[test]
fn a_page_that_disappears_falls_back_to_the_overview() {
    let depot = Pages::of(ScopeContent::OneDepot(1));
    let cash = Pages::of(ScopeContent::Mixed);
    let only_depots = Pages::of(ScopeContent::OnlyDepots);
    for (pages, shown, fallback) in [
        (depot, TRANSACTIONS_PAGE, Some(OVERVIEW_PAGE)),
        (depot, REPORTS_PAGE, Some(OVERVIEW_PAGE)),
        (depot, HOLDINGS_PAGE, None),
        (depot, OVERVIEW_PAGE, None),
        (depot, STATEMENTS_PAGE, None),
        (cash, HOLDINGS_PAGE, Some(OVERVIEW_PAGE)),
        (cash, REPORTS_PAGE, None),
        (only_depots, REPORTS_PAGE, Some(OVERVIEW_PAGE)),
        (only_depots, TRANSACTIONS_PAGE, None),
        (only_depots, STATEMENTS_PAGE, None),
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
    assert_eq!(stock.realised, Some(eur(4_000)));
    assert_eq!(stock.realised_this_year, YearGain::Known(eur(4_000)));
    let bond = row(&rows, bond);
    assert!(!bond.cost_known && bond.gain.is_none());
    assert_eq!(bond.value, Some(eur(29_850)));
}

#[test]
fn a_rows_texts_say_value_gain_and_what_is_unknown_also_in_words() {
    let (database, etf, stock, bond) = depot();
    let rows = position_rows(&database, DEPOT, 2026);
    let statement = Some(day(6, 1));

    let texts = position_texts(row(&rows, etf), statement, settings());
    assert_eq!(texts.subtitle, "IE00B4L5Y983 · 15 × 110,00 €");
    assert_eq!((texts.value.as_str(), texts.gain.as_str(), texts.loss), ("1.650,00 €", "+50,00 € · +3,1 %", false));
    assert_eq!(texts.accessible, "World ETF, value 1.650,00 €, gain 50,00 € (3,1 %)");

    let texts = position_texts(row(&rows, bond), statement, settings());
    assert_eq!(texts.gain, "cost unknown");
    assert_eq!(texts.accessible, "Bund 2030, value 298,50 €, cost unknown");

    let texts = position_texts(row(&rows, stock), statement, settings());
    assert_eq!((texts.subtitle.as_str(), texts.value.as_str()), ("DE0005140008", ""));
    assert_eq!(texts.gain, "Realised +40,00 €");
    assert_eq!(texts.accessible, "Example AG, Realised +40,00 €, closed");
}

#[test]
fn a_loss_is_marked_and_read_as_a_loss_and_an_older_price_is_named() {
    let mut row = PositionRow::bare(1, &depot().0).unwrap();
    row.quantity = Some(units("2"));
    row.price = Some(per_unit("10"));
    row.price_date = Some(day(12, 2));
    row.value = Some(eur(2_000));
    row.gain = Some(Gain { amount: eur(-500), percent: Some(dec("-20")) });
    row.cost_known = true;
    row.mismatch = true;

    let texts = position_texts(&row, Some(day(12, 9)), settings());

    assert_eq!(texts.subtitle, "IE00B4L5Y983 · 2 × 10,00 € · price from 2 Dec");
    assert_eq!((texts.gain.as_str(), texts.loss), ("-5,00 € · -20,0 %", true));
    assert!(texts.warning.is_some());
    assert!(texts.accessible.contains("loss 5,00 € (20,0 %)"), "{}", texts.accessible);
    assert!(texts.accessible.ends_with("quantity your bank reports."), "{}", texts.accessible);
}

#[test]
fn positions_sort_by_value_name_or_gain_with_unknown_figures_last() {
    let base = PositionRow::bare(1, &depot().0).unwrap();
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
                HoldingsItem::ClosedHeading { .. } => None,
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
fn each_header_gain_is_marked_as_a_loss_by_its_own_sign() {
    let (database, ..) = depot();
    let rows = position_rows(&database, DEPOT, 2026);
    let summary = depot_summary(&database, DEPOT, &rows);
    let gain = |minor: i64| Gain { amount: eur(minor), ..summary.unrealised.unwrap() };
    let cases = [
        // (unrealised, realised this year, unrealised a loss, realised a loss)
        (Some(gain(5_000)), Some(eur(-4_000)), false, true),
        (Some(gain(-5_000)), Some(eur(4_000)), true, false),
        (Some(gain(-5_000)), Some(eur(-4_000)), true, true),
        (None, None, false, false),
    ];
    for (unrealised, realised, unrealised_loss, realised_loss) in cases {
        let summary = DepotSummary { unrealised, realised_this_year: realised, ..summary.clone() };
        assert_eq!(unrealised_text(&summary, settings()).1, unrealised_loss, "{unrealised:?}");
        assert_eq!(realised_text(&summary, Currency::EUR, settings()).1, realised_loss, "{realised:?}");
    }
}

#[test]
fn the_header_adds_up_the_known_gains_and_says_what_it_leaves_out() {
    let (database, ..) = depot();
    let rows = position_rows(&database, DEPOT, 2026);

    let summary = depot_summary(&database, DEPOT, &rows);

    assert_eq!(summary.value, Some(eur(194_850)));
    assert_eq!(summary.prices, Some((day(6, 1), None, SnapshotSource::Manual)));
    assert_eq!(summary.unrealised.map(|gain| gain.amount), Some(eur(5_000)));
    assert_eq!((summary.unrealised_left_out, summary.realised_left_out), (1, 0));
    assert_eq!(summary.realised_this_year, Some(eur(4_000)));
    assert_eq!(unrealised_text(&summary, settings()), ("+50,00 € · +3,1 %".to_string(), false));
    assert_eq!(realised_heading(2026), "Realised in 2026");
    assert_eq!(realised_text(&summary, Currency::EUR, settings()), ("+40,00 €".to_string(), false));
    assert_eq!(left_out_text(&summary).as_deref(), Some("Without 1 position whose gain isn’t known."));
    assert_eq!(prices_text(&summary), "Prices as of 1 June 2026 · entered by you");
    assert_eq!(stale_prices_text(&summary, day(6, 6)), None);
    assert_eq!(stale_prices_text(&summary, day(6, 8)).as_deref(), Some("The prices are 7 days old."));
    let nothing = DepotSummary { realised_this_year: None, realised_left_out: 0, ..summary.clone() };
    assert_eq!(realised_text(&nothing, Currency::EUR, settings()), ("0,00 €".to_string(), false));
    let unknown = DepotSummary { realised_this_year: None, realised_left_out: 1, ..summary };
    assert_eq!(realised_text(&unknown, Currency::EUR, settings()), (UNKNOWN.to_string(), false));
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

    let buy = entry_texts(find(etf, 2), true, settings());
    assert_eq!(buy.title, "World ETF");
    assert_eq!(buy.subtitle, "2026-02-04 · Buy 5 × 120,00 € · entered by you");
    assert_eq!(buy.amount, Some(eur(-60_000)));
    assert_eq!(buy.accessible, "World ETF, 2026-02-04 · Buy 5 × 120,00 € · entered by you, -600,00 €");

    let transfer = entry_texts(find(bond, 1), false, settings());
    assert_eq!(transfer.title, "Transfer In 3 · cost unknown");
    assert_eq!((transfer.subtitle.as_str(), transfer.amount), ("2026-01-10 · entered by you", None));

    let mut excluded = find(etf, 1).clone();
    excluded.entry.state = EntryState::Excluded;
    excluded.entry.payment = kontofux_core::depot::PaymentLink::Chosen(1);
    excluded.entry.kind = EntryKind::Split { new: 4, old: 1 };
    let texts = entry_texts(&excluded, false, settings());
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
    assert!(detail.after_taxes.is_some(), "the sale's taxes aren't known");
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
