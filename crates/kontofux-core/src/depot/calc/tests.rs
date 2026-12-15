/* depot/calc/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::depot::{EntrySource, EntryState, PaymentLink, Trade};
use crate::BankExtras;

const SHARE: u64 = 1;

fn date(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn usd(minor: i64) -> Money {
    Money::from_minor(minor, Currency::new("USD").unwrap())
}

fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn units(text: &str) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: dec(text) }
}

fn face(text: &str) -> Quantity {
    Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec(text) }
}

fn per_unit(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) }
}

fn percent(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PercentOfFace }
}

/// A counted manual entry of the share.
fn entry(id: u64, date: Date, kind: EntryKind) -> SecurityEntry {
    SecurityEntry {
        id,
        account_id: 2,
        security_id: SHARE,
        date,
        settlement_date: None,
        kind,
        payment: PaymentLink::Open,
        source: EntrySource::Manual,
        state: EntryState::Counted,
        note: None,
        extras: BankExtras::default(),
    }
}

fn trade(quantity: Quantity, settlement: Option<Money>, fees: Option<Money>, taxes: Option<Money>) -> Trade {
    Trade { quantity, price: None, settlement, fees, taxes }
}

fn buy(id: u64, date: Date, quantity: &str, settlement: i64) -> SecurityEntry {
    entry(id, date, EntryKind::Buy(trade(units(quantity), Some(eur(settlement)), None, None)))
}

fn sell(id: u64, date: Date, quantity: &str, settlement: i64, taxes: Option<i64>) -> SecurityEntry {
    entry(id, date, EntryKind::Sell(trade(units(quantity), Some(eur(settlement)), None, taxes.map(eur))))
}

fn book(entries: &[SecurityEntry]) -> PositionLedger {
    fifo(entries, SHARE, Currency::EUR).unwrap()
}

fn lots(ledger: &PositionLedger) -> Vec<(Decimal, Option<Money>)> {
    ledger.lots.iter().map(|lot| (lot.quantity, lot.cost)).collect()
}

/// D.3, example 1: FIFO with fees and taxes.
#[test]
fn a_sale_uses_the_oldest_lots_and_adds_back_the_taxes() {
    let entries = [
        entry(
            1,
            date(1, 10),
            EntryKind::Buy(Trade {
                quantity: units("10"),
                price: Some(per_unit("100.00")),
                settlement: Some(eur(100_500)),
                fees: Some(eur(500)),
                taxes: None,
            }),
        ),
        entry(
            2,
            date(3, 5),
            EntryKind::Buy(Trade {
                quantity: units("5"),
                price: Some(per_unit("120.00")),
                settlement: Some(eur(60_500)),
                fees: Some(eur(500)),
                taxes: None,
            }),
        ),
        entry(
            3,
            date(6, 1),
            EntryKind::Sell(Trade {
                quantity: units("12"),
                price: Some(per_unit("130.00")),
                settlement: Some(eur(150_250)),
                fees: Some(eur(750)),
                taxes: Some(eur(5_000)),
            }),
        ),
    ];
    let ledger = book(&entries);

    let sale = &ledger.disposals[0];
    assert_eq!(sale.proceeds, Some(eur(155_250)), "before taxes");
    assert_eq!(sale.cost, Some(eur(124_700)), "all of A and 2/5 of B");
    assert_eq!(sale.gain, Some(eur(30_550)));
    assert!(!sale.proceeds_after_taxes());
    assert_eq!(ledger.realised_gain().unwrap(), Some(eur(30_550)));
    assert_eq!(ledger.taxes_withheld().unwrap(), eur(5_000));

    assert_eq!(lots(&ledger), [(dec("3"), Some(eur(36_300)))]);
    assert_eq!(ledger.quantity().unwrap(), dec("3"));
    let cost = ledger.remaining_cost().unwrap().unwrap();
    assert_eq!(cost, eur(36_300));
    assert_eq!(average_price(cost, units("3")), Some(per_unit("121.0000")));

    let value = position_value(&[], &units("3"), Some(&per_unit("125.40")), Currency::EUR).unwrap();
    assert_eq!(value, eur(37_620));
    let gain = unrealised_gain(value, cost).unwrap().unwrap();
    assert_eq!(gain, Gain { amount: eur(1_320), percent: Some(dec("3.64")) });
}

/// D.3, example 2: a fractional savings plan; no cent is lost.
#[test]
fn a_part_of_a_lot_costs_its_share_rounded_and_the_lot_keeps_the_rest() {
    let entries = [
        buy(1, date(1, 4), "0.412345", 5_000),
        buy(2, date(2, 4), "0.398765", 5_000),
        sell(3, date(3, 10), "0.5", 6_500, Some(0)),
    ];
    let ledger = book(&entries);

    assert_eq!(ledger.disposals[0].cost, Some(eur(6_099)), "50,00 + 10,99");
    assert_eq!(lots(&ledger), [(dec("0.311110"), Some(eur(3_901)))]);
    let used = ledger.disposals[0].cost.unwrap();
    assert_eq!(used.checked_add(ledger.remaining_cost().unwrap().unwrap()).unwrap(), eur(10_000));
}

/// D.3, example 3: a split multiplies the lots and keeps their cost.
#[test]
fn a_split_multiplies_the_open_lots_and_keeps_their_cost() {
    let entries = [buy(1, date(3, 1), "10", 300_000), entry(2, date(8, 1), EntryKind::Split { new: 4, old: 1 })];
    let ledger = book(&entries);

    assert_eq!(lots(&ledger), [(dec("40"), Some(eur(300_000)))]);
    assert_eq!(average_price(eur(300_000), units("40")), Some(per_unit("75.0000")));
}

#[test]
fn without_the_split_entry_the_difference_suggests_it() {
    let entries = [buy(1, date(3, 1), "10", 300_000)];
    let on = date(8, 3);
    let quantities = ledger_quantities(&entries, SHARE, on).unwrap();

    assert_eq!(
        quantity_match(quantities, Some(dec("40"))),
        QuantityMatch::Fewer { entries: dec("10"), bank: dec("40"), split: Some((4, 1)) }
    );
    let history = [(date(7, 30), dec("10")), (date(7, 31), dec("10")), (date(8, 1), dec("40")), (on, dec("40"))];
    assert_eq!(split_date(&history, &[effective_date(&entries[0])]), Some(date(8, 1)));
}

#[test]
fn only_simple_ratios_that_increase_the_units_are_suggested_as_splits() {
    let cases = [
        ("10", "40", Some((4, 1))),
        ("10", "15", Some((3, 2))),
        ("0.5", "5", Some((10, 1))),
        ("4", "5", Some((5, 4))),
        ("5", "6", None),
        ("2", "2000", Some((1_000, 1))),
        ("2", "2002", None),
        ("11", "12", None),
        ("10", "10", None),
        ("40", "10", None),
        ("0", "10", None),
        ("-5", "10", None),
    ];
    for (entries, bank, expected) in cases {
        assert_eq!(split_ratio(dec(entries), dec(bank)), expected, "{entries} → {bank}");
    }
}

#[test]
fn a_change_with_movements_in_between_is_no_split() {
    let history = [(date(7, 1), dec("10")), (date(7, 8), dec("15")), (date(7, 15), dec("60"))];
    assert_eq!(split_date(&history, &[date(7, 6)]), Some(date(7, 15)));
    assert_eq!(split_date(&history, &[date(7, 6), date(7, 15)]), None);
    assert_eq!(split_date(&history[..1], &[]), None);
}

/// D.3, example 4: the entries explain only part of the bank's units, so
/// the bank's average price gives the cost basis.
#[test]
fn the_bank_s_average_price_is_used_where_the_entries_do_not_explain_its_quantity() {
    let entries = [buy(1, date(3, 2), "15", 72_300)];
    let quantities = ledger_quantities(&entries, SHARE, date(6, 30)).unwrap();
    let matched = quantity_match(quantities, Some(dec("25")));
    assert!(matches!(matched, QuantityMatch::Fewer { entries, bank, .. } if entries == dec("15") && bank == dec("25")));

    let ledger = book(&entries);
    let bank = BankPosition {
        quantity: units("25"),
        cost_price: Some(per_unit("48.20")),
        matches_entries: matched == QuantityMatch::Equal,
    };
    let basis = cost_basis(ledger.remaining_cost().unwrap(), Some(&bank), Currency::EUR);
    assert_eq!(basis, CostBasis { source: CostSource::Bank, cost: Some(eur(120_500)), bank_unused: None });

    // "Use Bank's Average Price": a transfer in of the 10 missing units at
    // the bank's average (482,00); then the entries explain everything.
    let mut completed = entries.to_vec();
    completed.push(entry(2, date(1, 2), EntryKind::TransferIn { quantity: units("10"), cost: Some(eur(48_200)) }));
    let quantities = ledger_quantities(&completed, SHARE, date(6, 30)).unwrap();
    assert_eq!(quantity_match(quantities, Some(dec("25"))), QuantityMatch::Equal);
    let ledger = book(&completed);
    let bank = BankPosition { matches_entries: true, ..bank };
    let basis = cost_basis(ledger.remaining_cost().unwrap(), Some(&bank), Currency::EUR);
    assert_eq!(
        basis,
        CostBasis { source: CostSource::Entries, cost: Some(eur(120_500)), bank_unused: None },
        "the same figure: nothing to show as unused"
    );
}

/// D.3, example 5: a foreign stock in a EUR depot; the gain includes the
/// exchange rate's effect.
#[test]
fn a_foreign_stock_is_valued_by_the_bank_s_value_in_the_depot_s_currency() {
    let entries = [buy(1, date(2, 2), "10", 185_000)];
    let ledger = book(&entries);
    let usd_price = SecurityPrice { value: dec("210.5"), unit: PriceUnit::PerUnit(Currency::new("USD").unwrap()) };

    let value = position_value(&[usd(210_500), eur(201_034)], &units("10"), Some(&usd_price), Currency::EUR);
    assert_eq!(value, Some(eur(201_034)));
    let gain = unrealised_gain(value.unwrap(), ledger.remaining_cost().unwrap().unwrap()).unwrap().unwrap();
    assert_eq!(gain.amount, eur(16_034));

    assert_eq!(position_value(&[usd(210_500)], &units("10"), Some(&usd_price), Currency::EUR), None, "never converted");
}

#[test]
fn amounts_in_another_currency_count_as_unknown() {
    let entries = [entry(1, date(2, 2), EntryKind::Buy(trade(units("10"), Some(usd(185_000)), None, None)))];
    let ledger = book(&entries);
    assert_eq!(ledger.remaining_cost().unwrap(), None);
    assert_eq!(ledger.unknown_cost_quantity().unwrap(), dec("10"));
}

#[test]
fn lots_are_used_in_the_order_the_entries_took_effect() {
    // Added out of order; same trade date: by settlement date, then id.
    let mut later_settled = buy(1, date(2, 2), "1", 1_000);
    later_settled.settlement_date = Some(date(2, 6));
    let mut first_settled = buy(3, date(2, 2), "1", 2_000);
    first_settled.settlement_date = Some(date(2, 4));
    let same_day_lower_id = buy(2, date(2, 2), "1", 3_000);
    let mut same_day_higher_id = buy(4, date(2, 2), "1", 4_000);
    same_day_higher_id.settlement_date = Some(date(2, 2));
    let entries =
        [sell(9, date(3, 1), "3", 20_000, None), later_settled, first_settled, same_day_lower_id, same_day_higher_id];
    let ledger = book(&entries);

    // Effect order: 2 and 4 (settled 2 Feb; 2 first), 3 (4 Feb), 1 (6 Feb).
    assert_eq!(ledger.disposals[0].cost, Some(eur(9_000)), "3 + 4 + 2");
    assert_eq!(lots(&ledger), [(dec("1"), Some(eur(1_000)))]);
}

#[test]
fn a_sale_beyond_the_holdings_has_no_gain_and_later_purchases_cover_it() {
    let entries = [
        buy(1, date(1, 5), "5", 50_000),
        sell(2, date(2, 5), "8", 96_000, Some(0)),
        buy(3, date(3, 5), "4", 48_000),
        buy(4, date(4, 5), "2", 26_000),
    ];
    let ledger = book(&entries);

    let sale = &ledger.disposals[0];
    assert_eq!((sale.cost, sale.gain, sale.beyond_holdings), (None, None, dec("3")));
    assert_eq!(ledger.realised_gain().unwrap(), None, "a partial figure would mislead");
    // The 3 units owed take 3 of the 4 bought on 5 March.
    assert_eq!(lots(&ledger), [(dec("1"), Some(eur(12_000))), (dec("2"), Some(eur(26_000)))]);
    assert_eq!(ledger.quantity().unwrap(), dec("3"));
    assert!(ledger.short.is_zero());

    let only_short = book(&entries[..2]);
    assert_eq!(only_short.quantity().unwrap(), dec("-3"), "as the entries add up");
    assert!(only_short.lots.is_empty());
}

#[test]
fn a_sale_of_units_without_a_known_cost_has_no_gain() {
    let entries = [
        entry(1, date(1, 5), EntryKind::TransferIn { quantity: units("4"), cost: None }),
        buy(2, date(2, 5), "4", 40_000),
        sell(3, date(3, 5), "2", 30_000, Some(0)),
        sell(4, date(4, 5), "4", 60_000, Some(0)),
    ];
    let ledger = book(&entries);

    assert_eq!(ledger.disposals[0].gain, None);
    assert_eq!(ledger.disposals[1].cost, None, "2 unknown and 2 known units");
    assert_eq!(lots(&ledger), [(dec("2"), Some(eur(20_000)))]);
    assert_eq!(ledger.remaining_cost().unwrap(), Some(eur(20_000)), "only known lots left");

    let open = book(&entries[..2]);
    assert_eq!(open.remaining_cost().unwrap(), None);
    assert_eq!(open.unknown_cost_quantity().unwrap(), dec("4"));
}

#[test]
fn a_transfer_out_takes_cost_without_a_gain() {
    let entries =
        [buy(1, date(1, 5), "4", 40_000), entry(2, date(2, 5), EntryKind::TransferOut { quantity: units("1") })];
    let ledger = book(&entries);

    let transfer = &ledger.disposals[0];
    assert_eq!(
        (transfer.sale, transfer.cost, transfer.proceeds, transfer.gain),
        (false, Some(eur(10_000)), None, None)
    );
    assert_eq!(ledger.realised_gain().unwrap(), Some(eur(0)), "no sales");
    assert_eq!(ledger.remaining_cost().unwrap(), Some(eur(30_000)));
}

#[test]
fn without_taxes_the_proceeds_are_after_taxes_withheld() {
    let entries = [buy(1, date(1, 5), "1", 10_000), sell(2, date(2, 5), "1", 12_000, None)];
    let sale = &book(&entries).disposals[0];
    assert!(sale.proceeds_after_taxes());
    assert_eq!(sale.gain, Some(eur(2_000)));

    let unknown_settlement = [
        buy(1, date(1, 5), "1", 10_000),
        entry(2, date(2, 5), EntryKind::Sell(trade(units("1"), None, None, Some(eur(100))))),
    ];
    let sale = &book(&unknown_settlement).disposals[0];
    assert_eq!((sale.proceeds, sale.gain, sale.cost), (None, None, Some(eur(10_000))));
}

#[test]
fn realised_gains_are_summed_per_year_of_the_sale() {
    let entries = [
        entry(1, Date::new(2024, 3, 1).unwrap(), EntryKind::TransferIn { quantity: units("1"), cost: None }),
        buy(2, Date::new(2024, 3, 2).unwrap(), "10", 100_000),
        sell(3, Date::new(2025, 1, 10).unwrap(), "1", 12_000, Some(0)),
        sell(4, Date::new(2025, 5, 10).unwrap(), "2", 30_000, Some(1_000)),
        sell(5, Date::new(2026, 2, 10).unwrap(), "3", 27_000, Some(0)),
    ];
    let by_year = book(&entries).realised_gain_by_year().unwrap();

    // 2025: the first sale used the lot of unknown cost.
    assert_eq!(by_year, BTreeMap::from([(2025, None), (2026, Some(eur(-3_000)))]));
    let known = book(&entries[1..]).realised_gain_by_year().unwrap();
    assert_eq!(known, BTreeMap::from([(2025, Some(eur(2_000 + 11_000))), (2026, Some(eur(-3_000)))]));
}

#[test]
fn a_split_with_an_inexact_result_or_absurd_amounts_fail_without_a_panic() {
    let inexact =
        [buy(1, date(1, 5), "0.000000000000000001", 100), entry(2, date(2, 5), EntryKind::Split { new: 1, old: 3 })];
    assert_eq!(fifo(&inexact, SHARE, Currency::EUR), Err(CalcError::InexactSplit));

    let overflowing = [buy(1, date(1, 5), "1", i64::MAX), buy(2, date(1, 6), "1", 1)];
    assert_eq!(book(&overflowing).remaining_cost(), Err(CalcError::Overflow));

    let huge_split =
        [buy(1, date(1, 5), "9000000000000000000", 100), entry(2, date(2, 5), EntryKind::Split { new: 2, old: 1 })];
    assert_eq!(fifo(&huge_split, SHARE, Currency::EUR), Err(CalcError::Overflow));

    let zero = [buy(1, date(1, 5), "0", 100)];
    assert_eq!(fifo(&zero, SHARE, Currency::EUR), Err(CalcError::InvalidQuantity));
}

#[test]
fn only_counted_entries_of_the_security_count() {
    let mut excluded = buy(2, date(1, 6), "5", 5_000);
    excluded.state = EntryState::Excluded;
    let mut reversed = buy(3, date(1, 7), "5", 5_000);
    reversed.state = EntryState::Reversed;
    let other = SecurityEntry { security_id: 9, ..buy(4, date(1, 8), "5", 5_000) };
    let ledger = book(&[buy(1, date(1, 5), "1", 1_000), excluded, reversed, other]);
    assert_eq!(lots(&ledger), [(dec("1"), Some(eur(1_000)))]);
}

#[test]
fn nominal_amounts_are_valued_and_averaged_in_percent() {
    let entries = [entry(1, date(1, 5), EntryKind::Buy(trade(face("10000"), Some(eur(987_650)), None, None)))];
    let cost = book(&entries).remaining_cost().unwrap().unwrap();
    assert_eq!(average_price(cost, face("10000")), Some(percent("98.7650")));
    assert_eq!(position_value(&[], &face("10000"), Some(&percent("101.25")), Currency::EUR), Some(eur(1_012_500)));
    let in_usd = Quantity { kind: QuantityKind::FaceAmount(Currency::new("USD").unwrap()), value: dec("10000") };
    assert_eq!(average_price(cost, in_usd), None);
    assert_eq!(average_price(cost, units("0")), None);
}

#[test]
fn a_loss_has_a_negative_percentage_and_a_zero_cost_none() {
    assert_eq!(
        unrealised_gain(eur(9_000), eur(12_000)).unwrap(),
        Some(Gain { amount: eur(-3_000), percent: Some(dec("-25.00")) })
    );
    assert_eq!(unrealised_gain(eur(100), eur(0)).unwrap(), Some(Gain { amount: eur(100), percent: None }));
    assert_eq!(unrealised_gain(usd(100), eur(100)).unwrap(), None);
}

#[test]
fn the_cost_basis_comes_from_the_entries_the_bank_or_nowhere() {
    let bank = |cost_price, matches_entries| BankPosition { quantity: units("10"), cost_price, matches_entries };
    let usd_price = SecurityPrice { value: dec("50"), unit: PriceUnit::PerUnit(Currency::new("USD").unwrap()) };
    let cases = [
        // A manual depot: the entries, known or not.
        (Some(eur(48_000)), None, CostSource::Entries, Some(eur(48_000)), None),
        (None, None, CostSource::Unknown, None, None),
        // Explained by the entries: they win over the bank's figure.
        (
            Some(eur(48_000)),
            Some(bank(Some(per_unit("50")), true)),
            CostSource::Entries,
            Some(eur(48_000)),
            Some(eur(50_000)),
        ),
        (Some(eur(48_000)), Some(bank(None, true)), CostSource::Entries, Some(eur(48_000)), None),
        // Not explained, or a lot without cost: the bank's figure.
        (Some(eur(48_000)), Some(bank(Some(per_unit("50")), false)), CostSource::Bank, Some(eur(50_000)), None),
        (None, Some(bank(Some(per_unit("50")), true)), CostSource::Bank, Some(eur(50_000)), None),
        // Neither.
        (Some(eur(48_000)), Some(bank(None, false)), CostSource::Unknown, None, None),
        (None, Some(bank(Some(usd_price), true)), CostSource::Unknown, None, None),
    ];
    for (entries_cost, bank, source, cost, bank_unused) in cases {
        assert_eq!(
            cost_basis(entries_cost, bank.as_ref(), Currency::EUR),
            CostBasis { source, cost, bank_unused },
            "{entries_cost:?} {bank:?}"
        );
    }
}

#[test]
fn entries_count_in_a_statement_from_their_settlement_date() {
    // Thursday 4 June 2026: T+2 is Monday 8 June.
    let traded = buy(1, date(6, 4), "10", 10_000);
    assert_eq!(effective_date(&traded), date(6, 8));
    // Thursday 2 April 2026: Good Friday and Easter Monday are closed.
    assert_eq!(effective_date(&buy(1, date(4, 2), "1", 1)), date(4, 8));
    let settled = SecurityEntry { settlement_date: Some(date(6, 5)), ..traded.clone() };
    assert_eq!(effective_date(&settled), date(6, 5));
    let split = entry(2, date(6, 6), EntryKind::Split { new: 2, old: 1 });
    assert_eq!(effective_date(&split), date(6, 6));

    let entries = [buy(1, date(5, 4), "5", 5_000), traded];
    let on = |day| ledger_quantities(&entries, SHARE, date(6, day)).unwrap();
    assert_eq!(on(5), LedgerQuantities { settled: dec("5"), traded: dec("15") });
    assert_eq!(on(8), LedgerQuantities { settled: dec("15"), traded: dec("15") });
}

#[test]
fn quantities_are_compared_with_tolerance_for_the_statement_s_kind() {
    let quantities = |settled, traded| LedgerQuantities { settled: dec(settled), traded: dec(traded) };
    let cases = [
        // Settlement-based and trade-based statements both match.
        (quantities("5", "15"), Some("5"), QuantityMatch::Equal),
        (quantities("5", "15"), Some("15"), QuantityMatch::Equal),
        (quantities("10", "10"), Some("10.000"), QuantityMatch::Equal),
        (quantities("0", "0"), None, QuantityMatch::Equal),
        (
            quantities("15", "15"),
            Some("25"),
            QuantityMatch::Fewer { entries: dec("15"), bank: dec("25"), split: Some((5, 3)) },
        ),
        (quantities("7", "7"), Some("25"), QuantityMatch::Fewer { entries: dec("7"), bank: dec("25"), split: None }),
        (quantities("30", "30"), Some("25"), QuantityMatch::More { entries: dec("30"), bank: dec("25") }),
        (quantities("3", "3"), None, QuantityMatch::NotListed { entries: dec("3") }),
        (quantities("3", "3"), Some("0"), QuantityMatch::NotListed { entries: dec("3") }),
        (quantities("-2", "-2"), None, QuantityMatch::Fewer { entries: dec("-2"), bank: dec("0"), split: None }),
    ];
    for (ledger, bank, expected) in cases {
        assert_eq!(quantity_match(ledger, bank.map(dec)), expected, "{ledger:?} {bank:?}");
    }
}

#[test]
fn a_trade_s_settlement_is_quantity_times_price_with_fees_and_taxes() {
    let price = |text: &str| SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) };
    let percent = SecurityPrice { value: dec("109.91"), unit: PriceUnit::PercentOfFace };
    let nominal = Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("2000") };
    let cases = [
        // D.3, example 1: a purchase includes its fees, a sale is paid out
        // after fees and taxes.
        (false, units("10"), price("100"), Some(eur(500)), None, Some(eur(100_500))),
        (true, units("12"), price("130"), Some(eur(750)), Some(eur(5_000)), Some(eur(150_250))),
        // Taxes count for sales only; a refund adds to the payout.
        (false, units("1"), price("10"), None, Some(eur(100)), Some(eur(1_000))),
        (true, units("1"), price("10"), None, Some(eur(-100)), Some(eur(1_100))),
        // Rounded half away from zero to the cent: 121.25 × 0.412345 = 49.9968...
        (false, units("0.412345"), price("121.25"), None, None, Some(eur(5_000))),
        (false, units("0.5"), price("0.01"), None, None, Some(eur(1))),
        (false, nominal, percent, None, None, Some(eur(219_820))),
        // Nothing is converted.
        (
            false,
            units("1"),
            SecurityPrice { value: dec("10"), unit: PriceUnit::PerUnit(Currency::new("USD").unwrap()) },
            None,
            None,
            None,
        ),
        (false, units("1"), price("10"), Some(usd(100)), None, None),
        (false, units("1"), percent, None, None, None),
    ];
    for (sale, quantity, price, fees, taxes, expected) in cases {
        assert_eq!(
            trade_settlement(sale, &quantity, &price, fees, taxes, Currency::EUR),
            Ok(expected),
            "{sale} {quantity:?} {price:?}"
        );
    }
    let huge = Quantity { kind: QuantityKind::Units, value: Decimal::new(i64::MAX, 0).unwrap() };
    assert_eq!(trade_settlement(false, &huge, &price("1000"), None, None, Currency::EUR), Err(CalcError::Overflow));
}
