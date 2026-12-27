/* depot_edit/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use kontofux_core::{AccountType, DecimalSeparator};

const DEPOT: u64 = 2;

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

const TODAY: (u32, u32) = (6, 15);

fn today() -> Date {
    day(TODAY.0, TODAY.1)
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

fn comma() -> NumberFormat {
    NumberFormat::new(DecimalSeparator::Comma, true)
}

fn settings() -> Settings {
    Settings::default()
}

fn context(kind: QuantityKind) -> EntryContext {
    EntryContext::new(Currency::EUR, kind, None, comma(), today())
}

fn units_context() -> EntryContext {
    context(QuantityKind::Units)
}

fn form(quantity: &str, price: &str, fees: &str) -> EntryForm {
    EntryForm {
        security_id: Some(7),
        date: Entered::read("01.06.2026"),
        quantity: quantity.into(),
        price: price.into(),
        fees: fees.into(),
        ..EntryForm::default()
    }
}

fn trade_of(draft: &EntryDraft) -> &Trade {
    match &draft.kind {
        EntryKind::Buy(trade) | EntryKind::Sell(trade) => trade,
        other => panic!("not a trade: {other:?}"),
    }
}

fn bank_entry(kind: EntryKind, state: EntryState) -> SecurityEntry {
    SecurityEntry {
        id: 5,
        account_id: DEPOT,
        security_id: 7,
        date: day(5, 4),
        settlement_date: Some(day(5, 6)),
        kind,
        payment: PaymentLink::Matched(40),
        source: EntrySource::Bank { key: [1; 16], occurrence: 0 },
        state,
        note: None,
        extras: kontofux_core::BankExtras::default(),
    }
}

fn bank_buy(settlement: Option<Money>) -> SecurityEntry {
    let trade = Trade { quantity: units("1.2345"), price: None, settlement, fees: None, taxes: None };
    bank_entry(EntryKind::Buy(trade), EntryState::Counted)
}

#[test]
fn each_kind_of_entry_shows_its_rows() {
    let cases = [
        (EntryChoice::Buy, (true, true, true, false, true, false, false)),
        (EntryChoice::Sell, (true, true, true, true, true, false, false)),
        (EntryChoice::TransferIn, (true, false, false, false, false, true, false)),
        (EntryChoice::TransferOut, (true, false, false, false, false, false, false)),
        (EntryChoice::Split, (false, false, false, false, false, false, true)),
    ];
    for (choice, (quantity, price, fees, taxes, settlement, cost, split)) in cases {
        assert_eq!(
            entry_rows(choice),
            EntryRows { quantity, price, fees, taxes, settlement, cost, split },
            "{choice:?}"
        );
        assert_eq!(EntryChoice::from_index(choice.index()), choice);
        assert_eq!(EntryChoice::from_name(choice.name()), Some(choice));
    }
    assert_eq!(EntryChoice::from_name("dividend"), None);
}

#[test]
fn of_a_bank_entry_its_security_kind_dates_quantity_and_reported_amount_are_locked() {
    let all = Locks { security: true, kind: true, dates: true, quantity: true, settlement: true };
    let manual = SecurityEntry { source: EntrySource::Manual, ..bank_buy(Some(eur(15_000))) };
    let transfer = bank_entry(EntryKind::TransferIn { quantity: units("1"), cost: None }, EntryState::Counted);
    let cases = [
        (None, Locks::default()),
        (Some(&manual), Locks::default()),
        (Some(&bank_buy(Some(eur(15_000)))), all),
        (Some(&bank_buy(None)), Locks { settlement: false, ..all }),
        (Some(&transfer), Locks { settlement: false, ..all }),
    ];
    for (entry, expected) in cases {
        assert_eq!(locks(entry), expected, "{entry:?}");
    }
    assert_eq!(lock_note(Locks::default()), None);
    assert!(lock_note(all).unwrap().contains("amount"));
    assert!(!lock_note(Locks { settlement: false, ..all }).unwrap().contains("amount"));
}

#[test]
fn a_bank_entry_can_be_left_uncounted_and_a_manual_one_deleted() {
    let manual = SecurityEntry { source: EntrySource::Manual, ..bank_buy(None) };
    let state = |state| SecurityEntry { state, ..bank_buy(None) };
    let cases = [
        (None, EntryExtra::None),
        (Some(manual), EntryExtra::Delete),
        (Some(state(EntryState::Counted)), EntryExtra::Count { counted: true }),
        (Some(state(EntryState::Excluded)), EntryExtra::Count { counted: false }),
        (Some(state(EntryState::Reversed)), EntryExtra::Reversed),
    ];
    for (entry, expected) in cases {
        assert_eq!(entry_extra(entry.as_ref()), expected, "{entry:?}");
    }
}

#[test]
fn whether_an_entry_counts_changes_with_save_only_where_the_switch_changed() {
    let counted = EntryExtra::Count { counted: true };
    let excluded = EntryExtra::Count { counted: false };
    let cases = [
        // (extra, switch on, change saved)
        (counted, true, None),
        (counted, false, Some(false)),
        (excluded, false, None),
        (excluded, true, Some(true)),
        (EntryExtra::Delete, false, None),
        (EntryExtra::Reversed, true, None),
        (EntryExtra::None, true, None),
    ];
    for (extra, switch, expected) in cases {
        assert_eq!(counted_change(extra, switch), expected, "{extra:?} {switch}");
    }
}

#[test]
fn an_amount_s_error_is_one_sentence_for_its_row() {
    let context = units_context();
    let message =
        |choice, form: EntryForm| entry_draft(choice, &form, &context, None, PaymentLink::Open).unwrap_err().message;
    let (buy, sell) = (EntryChoice::Buy, EntryChoice::Sell);
    let cases = [
        (buy, form("1", "1", "-1"), "The fees can’t be below zero."),
        (buy, form("1", "1", "abc"), "Enter the fees like 1.234,56."),
        (buy, EntryForm { settlement: "-3".into(), ..form("1", "1", "") }, "The amount paid can’t be below zero."),
        (buy, EntryForm { settlement: "x".into(), ..form("1", "1", "") }, "Enter the amount paid like 1.234,56."),
        (sell, EntryForm { settlement: "-3".into(), ..form("1", "1", "") }, "The amount received can’t be below zero."),
        (sell, EntryForm { taxes: "x".into(), ..form("1", "1", "") }, "Enter the taxes withheld like 1.234,56."),
        (
            EntryChoice::TransferIn,
            EntryForm { cost: "-1".into(), ..form("1", "", "") },
            "The original cost can’t be below zero.",
        ),
        (
            EntryChoice::TransferIn,
            EntryForm { cost: "x".into(), ..form("1", "", "") },
            "Enter the original cost like 1.234,56.",
        ),
    ];
    for (choice, form, expected) in cases {
        assert_eq!(message(choice, form.clone()), expected, "{choice:?} {form:?}");
    }
    // Taxes refunded on a sale are fine.
    let refunded = EntryForm { taxes: "-2".into(), ..form("1", "10", "") };
    assert!(entry_draft(sell, &refunded, &context, None, PaymentLink::Open).is_ok());
}

#[test]
fn the_settlement_is_computed_from_quantity_price_fees_and_taxes() {
    let context = units_context();
    let sale = EntryForm { taxes: "50".into(), ..form("12", "130", "7,50") };
    let cases = [
        (EntryChoice::Buy, form("10", "100", "5"), Some(eur(100_500))),
        (EntryChoice::Buy, form("1,2345", "121,50 €", ""), Some(eur(14_999))),
        (EntryChoice::Sell, sale, Some(eur(150_250))),
        // Incomplete or unreadable: nothing computed.
        (EntryChoice::Buy, form("10", "", ""), None),
        (EntryChoice::Buy, form("ten", "100", ""), None),
        (EntryChoice::Buy, form("10", "100", "x"), None),
        (EntryChoice::TransferIn, form("10", "100", ""), None),
    ];
    for (choice, form, expected) in cases {
        assert_eq!(computed_settlement(choice, &form, &context), expected, "{form:?}");
    }
    assert_eq!(computed_text(Some(eur(100_500)), settings()), "Computed: 1.005,00 €");
    assert_eq!(computed_text(None, settings()), "");
}

#[test]
fn a_purchase_stores_the_computed_settlement_unless_the_user_overrides_it() {
    let context = units_context();
    let draft = entry_draft(EntryChoice::Buy, &form("10", "100", "5"), &context, None, PaymentLink::Open).unwrap();
    assert_eq!((draft.security_id, draft.date, draft.settlement_date), (7, day(6, 1), None));
    let trade = trade_of(&draft);
    assert_eq!(trade.quantity, units("10"));
    assert_eq!(trade.price, Some(per_unit("100")));
    assert_eq!((trade.fees, trade.taxes, trade.settlement), (Some(eur(500)), None, Some(eur(100_500))));

    let overridden = EntryForm { settlement: "1.004,99".into(), ..form("10", "100", "5") };
    let draft = entry_draft(EntryChoice::Buy, &overridden, &context, None, PaymentLink::Open).unwrap();
    assert_eq!(trade_of(&draft).settlement, Some(eur(100_499)));

    // Without a price there is nothing to compute.
    let draft = entry_draft(EntryChoice::Buy, &form("10", "", ""), &context, None, PaymentLink::Open).unwrap();
    assert_eq!((trade_of(&draft).price, trade_of(&draft).settlement), (None, None));
    // Taxes count for sales only.
    let with_taxes = EntryForm { taxes: "5".into(), ..form("1", "10", "") };
    let draft = entry_draft(EntryChoice::Buy, &with_taxes, &context, None, PaymentLink::Open).unwrap();
    assert_eq!((trade_of(&draft).taxes, trade_of(&draft).settlement), (None, Some(eur(1_000))));
    let draft = entry_draft(
        EntryChoice::Sell,
        &EntryForm { taxes: "-5".into(), ..with_taxes },
        &context,
        None,
        PaymentLink::Open,
    )
    .unwrap();
    assert_eq!((trade_of(&draft).taxes, trade_of(&draft).settlement), (Some(eur(-500)), Some(eur(1_500))));
}

#[test]
fn invalid_input_names_the_row_to_fix() {
    let context = units_context();
    let field =
        |choice, form: EntryForm| entry_draft(choice, &form, &context, None, PaymentLink::Open).unwrap_err().field;
    let buy = EntryChoice::Buy;
    let cases = [
        (buy, EntryForm { security_id: None, ..form("1", "", "") }, EntryField::Security),
        (buy, EntryForm { date: Entered::read(""), ..form("1", "", "") }, EntryField::Date),
        (buy, EntryForm { date: Entered::read("16.06.2026"), ..form("1", "", "") }, EntryField::Date),
        (
            buy,
            EntryForm { settlement_date: Entered::read("31.05.2026"), ..form("1", "", "") },
            EntryField::SettlementDate,
        ),
        (
            buy,
            EntryForm { settlement_date: Entered::read("32.06.2026"), ..form("1", "", "") },
            EntryField::SettlementDate,
        ),
        (buy, form("", "", ""), EntryField::Quantity),
        (buy, form("0", "", ""), EntryField::Quantity),
        (buy, form("-1", "", ""), EntryField::Quantity),
        (buy, form("1", "-2", ""), EntryField::Price),
        (buy, form("1", "1.5.0", ""), EntryField::Price),
        (buy, form("1", "1", "-1"), EntryField::Fees),
        (buy, form("1", "1", "1,001"), EntryField::Fees),
        (buy, EntryForm { settlement: "-3".into(), ..form("1", "1", "") }, EntryField::Settlement),
        // A sale whose fees and taxes exceed its proceeds needs its amount.
        (EntryChoice::Sell, EntryForm { taxes: "20".into(), ..form("1", "10", "") }, EntryField::Settlement),
        (EntryChoice::TransferIn, EntryForm { cost: "-1".into(), ..form("1", "", "") }, EntryField::Cost),
        (
            EntryChoice::Split,
            EntryForm { split_old: "1".into(), split_new: "1".into(), ..form("", "", "") },
            EntryField::Split,
        ),
        (
            EntryChoice::Split,
            EntryForm { split_old: "1,5".into(), split_new: "3".into(), ..form("", "", "") },
            EntryField::Split,
        ),
        (
            EntryChoice::Split,
            EntryForm { split_old: "0".into(), split_new: "3".into(), ..form("", "", "") },
            EntryField::Split,
        ),
    ];
    for (choice, form, expected) in cases {
        assert_eq!(field(choice, form.clone()), expected, "{choice:?} {form:?}");
    }
    // A quantity that may be read with a thousands separator.
    let period = EntryContext { format: NumberFormat::new(DecimalSeparator::Period, true), ..context };
    let error = entry_draft(buy, &form("1.000", "", ""), &period, None, PaymentLink::Open).unwrap_err();
    assert_eq!(error.field, EntryField::Quantity);
    assert!(error.message.starts_with("Quantity: this could be read as a thousands separator"), "{}", error.message);
    // Only units can be split.
    let nominal = self::context(QuantityKind::FaceAmount(Currency::EUR));
    let split = EntryForm { split_old: "1".into(), split_new: "2".into(), ..form("", "", "") };
    assert_eq!(
        entry_draft(EntryChoice::Split, &split, &nominal, None, PaymentLink::Open).unwrap_err().field,
        EntryField::Split
    );
    assert_eq!(
        entry_draft(EntryChoice::Split, &split, &context, None, PaymentLink::Open).unwrap().kind,
        EntryKind::Split { new: 2, old: 1 }
    );
}

#[test]
fn a_nominal_amount_is_read_in_its_currency_and_priced_in_percent() {
    let context = context(QuantityKind::FaceAmount(Currency::EUR));
    let draft =
        entry_draft(EntryChoice::Buy, &form("2.000 €", "109,91 %", ""), &context, None, PaymentLink::Open).unwrap();
    let trade = trade_of(&draft);
    assert_eq!(trade.quantity, Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("2000") });
    assert_eq!(trade.price, Some(SecurityPrice { value: dec("109.91"), unit: PriceUnit::PercentOfFace }));
    assert_eq!(trade.settlement, Some(eur(219_820)));
}

#[test]
fn a_bank_entry_keeps_what_is_locked_whatever_the_form_says() {
    let entry = bank_buy(Some(eur(15_000)));
    let context = units_context();
    let mut form = form_of(&entry, &context, settings());
    assert_eq!((form.quantity.as_str(), form.settlement.as_str()), ("1,2345", "150,00"));
    form.security_id = Some(99);
    form.date = Entered::read("01.01.2026");
    form.quantity = "3".into();
    form.settlement = "1,00".into();
    form.price = "121,50".into();
    form.fees = "1,50".into();
    form.note = " Sparplan ".into();
    let draft = entry_draft(EntryChoice::Sell, &form, &context, Some(&entry), entry.payment).unwrap();
    assert_eq!(
        (draft.security_id, draft.date, draft.settlement_date, draft.payment),
        (7, day(5, 4), Some(day(5, 6)), PaymentLink::Matched(40))
    );
    assert_eq!(draft.note.as_deref(), Some("Sparplan"));
    let EntryKind::Buy(trade) = &draft.kind else { panic!("{:?}", draft.kind) };
    assert_eq!((trade.quantity, trade.settlement), (units("1.2345"), Some(eur(15_000))));
    assert_eq!((trade.price, trade.fees), (Some(per_unit("121.5")), Some(eur(150))));

    // Without a reported amount, the computed or typed one is stored.
    let open = bank_buy(None);
    let mut form = form_of(&open, &context, settings());
    form.price = "121,50".into();
    let draft = entry_draft(EntryChoice::Buy, &form, &context, Some(&open), open.payment).unwrap();
    assert_eq!(trade_of(&draft).settlement, Some(eur(14_999)));
}

#[test]
fn an_entry_s_form_reads_back_to_the_same_entry() {
    let context = units_context();
    let trade = |settlement| Trade {
        quantity: units("1234.5"),
        price: Some(per_unit("10.25")),
        settlement: Some(eur(settlement)),
        fees: Some(eur(150)),
        taxes: None,
    };
    let manual = |kind| SecurityEntry {
        source: EntrySource::Manual,
        payment: PaymentLink::Open,
        ..bank_entry(kind, EntryState::Counted)
    };
    let kinds = [
        EntryKind::Buy(trade(1_265_513)),
        EntryKind::Buy(trade(1_000_000)),
        EntryKind::Sell(Trade { taxes: Some(eur(1_000)), ..trade(1_253_363) }),
        EntryKind::TransferIn { quantity: units("0.000001"), cost: Some(eur(1)) },
        EntryKind::TransferIn { quantity: units("3"), cost: None },
        EntryKind::TransferOut { quantity: units("1000") },
        EntryKind::Split { new: 4, old: 1 },
    ];
    for kind in kinds {
        let entry = manual(kind);
        let form = form_of(&entry, &context, settings());
        let draft = entry_draft(EntryChoice::of(&entry.kind), &form, &context, Some(&entry), entry.payment).unwrap();
        assert_eq!(draft.kind, entry.kind, "{form:?}");
        assert_eq!((draft.date, draft.settlement_date), (entry.date, entry.settlement_date));
    }
    // The computed settlement is left to follow the other rows; another
    // one is shown.
    assert_eq!(form_of(&manual(EntryKind::Buy(trade(1_265_513))), &context, settings()).settlement, "");
    assert_eq!(form_of(&manual(EntryKind::Buy(trade(1_000_000))), &context, settings()).settlement, "10.000,00");
}

#[test]
fn a_split_has_no_payment_whatever_was_chosen() {
    let split = EntryForm { split_old: "1".into(), split_new: "4".into(), ..form("", "", "") };
    let draft = entry_draft(EntryChoice::Split, &split, &units_context(), None, PaymentLink::Chosen(3)).unwrap();
    assert_eq!(draft.payment, PaymentLink::Open);
    let draft =
        entry_draft(EntryChoice::Buy, &form("1", "10", ""), &units_context(), None, PaymentLink::Chosen(3)).unwrap();
    assert_eq!(draft.payment, PaymentLink::Chosen(3));
}

#[test]
fn a_prefilled_form_shows_what_the_mismatch_suggests() {
    let prefill = EntryPrefill {
        date: Some(day(3, 1)),
        settlement_date: Some(day(3, 1)),
        quantity: Some(dec("10")),
        cost: Some(eur(48_200)),
        split: Some((4, 1)),
        note: Some("estimate".into()),
        settlement: Some(eur(15_000)),
        payment: PaymentLink::Chosen(3),
    };
    let form = prefilled_form(Some(7), &prefill, today(), settings());
    assert_eq!(
        (form.date, form.settlement_date, form.quantity.as_str(), form.cost.as_str()),
        (Entered::Day(day(3, 1)), Entered::Day(day(3, 1)), "10", "482,00")
    );
    assert_eq!(form.settlement, "150,00");
    assert_eq!((form.split_old.as_str(), form.split_new.as_str(), form.note.as_str()), ("1", "4", "estimate"));
    let blank = prefilled_form(None, &EntryPrefill::default(), today(), settings());
    assert_eq!(blank, blank_form(None, today()));
    assert_eq!(blank.date, Entered::Day(today()));
}

#[test]
fn the_menu_offers_what_the_depot_can_use() {
    use Availability::{BankDecides, NotOffered, Offered};
    let services = |holdings, depot_movements| AccountServices {
        balance: NotOffered,
        transactions: NotOffered,
        statements: NotOffered,
        transfers: NotOffered,
        instant_transfers: NotOffered,
        scheduled_transfers: NotOffered,
        standing_orders: NotOffered,
        standing_order_changes: NotOffered,
        standing_order_change_rules: None,
        payee_verification: NotOffered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings,
        holdings_tan_required: false,
        depot_movements,
        statements_tan_required: false,
        more: Default::default(),
    };
    let menu = |add_purchase, update_prices, older_movements| HoldingsMenu {
        add_purchase,
        add_security: true,
        update_prices,
        older_movements,
    };
    let cases = [
        // A manual depot: prices by hand once something is held.
        (false, None, true, true, menu(true, true, false)),
        (false, None, true, false, menu(true, false, false)),
        (false, None, false, false, menu(false, false, false)),
        // Linked: the bank's prices; older movements unless not offered.
        (true, None, true, true, menu(true, false, true)),
        (true, Some(services(Offered, Offered)), true, true, menu(true, false, true)),
        (true, Some(services(BankDecides, NotOffered)), true, true, menu(true, false, false)),
        // A bank without statements of holdings: prices by hand.
        (true, Some(services(NotOffered, BankDecides)), true, true, menu(true, true, true)),
    ];
    for (linked, services, securities, held, expected) in cases {
        assert_eq!(holdings_menu(linked, services.as_ref(), securities, held), expected, "{linked} {services:?}");
    }
}

#[test]
fn the_mismatch_banner_offers_what_may_explain_the_difference() {
    use MismatchAction::{AddPurchase, AddSale, AddSplit, UseBankAverage};
    let fewer = |split| Some(QuantityMatch::Fewer { entries: dec("10"), bank: dec("40"), split });
    let cases = [
        (None, true, vec![]),
        (Some(QuantityMatch::Equal), true, vec![]),
        (fewer(None), false, vec![AddPurchase]),
        (fewer(Some((4, 1))), false, vec![AddPurchase, AddSplit]),
        (fewer(Some((4, 1))), true, vec![AddPurchase, AddSplit, UseBankAverage]),
        (Some(QuantityMatch::More { entries: dec("5"), bank: dec("3") }), true, vec![AddSale]),
        (Some(QuantityMatch::NotListed { entries: dec("5") }), true, vec![AddSale]),
    ];
    for (matched, can_estimate, expected) in cases {
        assert_eq!(mismatch_actions(matched, true, can_estimate), expected, "{matched:?}");
    }
    // Only the bank's older purchases are missing: a ratio is chance.
    assert_eq!(mismatch_actions(fewer(Some((4, 1))), false, true), [AddPurchase, UseBankAverage]);
}

/// A manual depot (2) with a share bought on 1 June.
fn manual_depot() -> (Database, u64) {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    assert_eq!(database.add_account("Investments", "Broker".into(), AccountType::Depot, eur(0)), DEPOT);
    let share = database.add_security(security_draft(&share_form(), Currency::EUR).unwrap()).unwrap();
    let draft = entry_draft(
        EntryChoice::Buy,
        &EntryForm { security_id: Some(share), ..form("10", "100", "") },
        &units_context(),
        None,
        PaymentLink::Open,
    )
    .unwrap();
    database.add_security_entry(DEPOT, draft).unwrap();
    (database, share)
}

fn share_form() -> SecurityForm {
    SecurityForm { name: " World ETF ".into(), isin: "ie00b4l5y983".into(), ..SecurityForm::default() }
}

#[test]
fn a_manual_depot_has_no_mismatch_and_no_duplicates() {
    let (database, share) = manual_depot();
    for action in
        [MismatchAction::AddPurchase, MismatchAction::AddSale, MismatchAction::AddSplit, MismatchAction::UseBankAverage]
    {
        assert_eq!(mismatch_entry(&database, DEPOT, share, action), None);
    }
    assert_eq!(duplicate_hint(&database, DEPOT, share), None);
}

#[test]
fn a_security_needs_a_name_and_valid_identifiers() {
    let draft = security_draft(&share_form(), Currency::EUR).unwrap();
    assert_eq!(draft.name, "World ETF");
    assert_eq!(draft.isin.as_ref().map(Isin::as_str), Some("IE00B4L5Y983"));
    assert_eq!((draft.currency, draft.quantity_kind, draft.kind), (Some(Currency::EUR), QuantityKind::Units, None));

    let bond = SecurityForm {
        name: "Bund".into(),
        wkn: "a1eww w".into(),
        currency: "usd".into(),
        nominal: true,
        kind: 4,
        ..SecurityForm::default()
    };
    let draft = security_draft(&bond, Currency::EUR).unwrap();
    let usd = Currency::new("USD").unwrap();
    assert_eq!(draft.wkn.as_ref().map(Wkn::as_str), Some("A1EWWW"));
    assert_eq!((draft.quantity_kind, draft.kind), (QuantityKind::FaceAmount(usd), Some(SecurityKind::Bond)));

    let cases = [
        (SecurityForm { name: "  ".into(), ..share_form() }, SecurityField::Name),
        (SecurityForm { isin: "IE00B4L5Y984".into(), ..share_form() }, SecurityField::Isin),
        (SecurityForm { wkn: "A1EW".into(), ..share_form() }, SecurityField::Wkn),
        (SecurityForm { currency: "Euro".into(), ..share_form() }, SecurityField::Currency),
    ];
    for (form, field) in cases {
        assert_eq!(security_draft(&form, Currency::EUR).unwrap_err().field, field, "{form:?}");
    }
}

#[test]
fn a_security_type_is_automatic_until_chosen() {
    let choices = kind_choices("World UCITS ETF");
    assert_eq!(choices.len(), KINDS.len() + 1);
    assert_eq!(choices[0], "Automatic (ETF)");
    assert_eq!(choices[1], "Stock");
    assert_eq!(kind_of_selection(0), None);
    for (index, kind) in KINDS.iter().enumerate() {
        assert_eq!(kind_of_selection(index as u32 + 1), Some(*kind));
    }
    assert_eq!(kind_of_selection(99), None);

    let (mut database, share) = manual_depot();
    assert_eq!(kind_selection(database.security(share).unwrap()), 0);
    database.set_security_kind(share, Some(SecurityKind::Fund)).unwrap();
    let selected = kind_selection(database.security(share).unwrap());
    assert_eq!(kind_of_selection(selected), Some(SecurityKind::Fund));
}

#[test]
fn a_security_s_edit_keeps_currency_and_quantity_kind_while_in_use() {
    let (mut database, share) = manual_depot();
    let security = database.security(share).unwrap().clone();
    let form = security_form_of(&security, Currency::EUR);
    assert_eq!(form.name, "World ETF");
    assert_eq!((form.isin.as_str(), form.wkn.as_str(), form.currency.as_str()), ("IE00B4L5Y983", "", "EUR"));
    assert_eq!((form.nominal, form.kind), (false, 0));

    let usd = Currency::new("USD").unwrap();
    let changed = SecurityForm { name: "World Fund".into(), currency: "USD".into(), nominal: true, ..form.clone() };
    let cases = [
        // (in use, currency, quantity kind)
        (true, Some(Currency::EUR), QuantityKind::Units),
        (false, Some(usd), QuantityKind::FaceAmount(usd)),
    ];
    for (in_use, currency, quantity_kind) in cases {
        let edit =
            security_edit(&changed, &security, Currency::EUR, SecurityUsage { in_use, ..SecurityUsage::default() })
                .unwrap();
        assert_eq!(edit.draft.name, "World Fund", "{in_use}");
        assert_eq!((edit.draft.currency, edit.draft.quantity_kind), (currency, quantity_kind), "{in_use}");
        assert_eq!((edit.draft.kind, edit.kind), (None, None), "the type unchanged: {in_use}");
    }
    let bad = SecurityForm { isin: "IE00B4L5Y984".into(), ..form.clone() };
    assert_eq!(security_edit(&bad, &security, Currency::EUR, used()).unwrap_err().field, SecurityField::Isin);

    // Choosing a type, and Automatic again.
    let fund = SecurityForm { kind: kind_selection_of(SecurityKind::Fund), ..form.clone() };
    let edit = security_edit(&fund, &security, Currency::EUR, used()).unwrap();
    assert_eq!(edit.kind, Some(Some(SecurityKind::Fund)));
    database.set_security_kind(share, Some(SecurityKind::Fund)).unwrap();
    let chosen = database.security(share).unwrap().clone();
    let automatic = SecurityForm { kind: 0, ..security_form_of(&chosen, Currency::EUR) };
    assert_eq!(security_edit(&automatic, &chosen, Currency::EUR, used()).unwrap().kind, Some(None));

    // A security without its own currency shows the depot's, and keeps
    // none while in use.
    let unset = Security { currency: None, ..security };
    assert_eq!(security_form_of(&unset, Currency::EUR).currency, "EUR");
    let edit = security_edit(&security_form_of(&unset, Currency::EUR), &unset, Currency::EUR, used()).unwrap();
    assert_eq!(edit.draft.currency, None);
}

fn used() -> SecurityUsage {
    SecurityUsage { in_use: true, locks: IdentityLocks::default() }
}

#[test]
fn the_security_dialog_lets_change_what_neither_use_nor_the_bank_holds_and_removes_what_nothing_uses() {
    let locks = |isin, wkn, name| IdentityLocks { isin, wkn, name };
    let cases = [
        // (editing, (name, isin, wkn, held, remove))
        (None, (true, true, true, true, false)),
        (Some(SecurityUsage::default()), (true, true, true, true, true)),
        (Some(used()), (true, true, true, false, false)),
        (Some(SecurityUsage { in_use: true, locks: locks(true, false, false) }), (true, false, true, false, false)),
        (Some(SecurityUsage { in_use: true, locks: locks(false, true, false) }), (true, true, false, false, false)),
        (Some(SecurityUsage { in_use: true, locks: locks(true, true, true) }), (false, false, false, false, false)),
    ];
    for (editing, expected) in cases {
        let rows = security_rows(editing);
        assert_eq!((rows.name, rows.isin, rows.wkn, rows.held, rows.remove), expected, "{editing:?}");
    }
}

#[test]
fn the_security_dialog_says_why_rows_are_locked_and_what_stays_once_added() {
    let base = security_rows(None).description;
    assert!(!base.contains('\n'));
    assert_eq!(security_rows(Some(SecurityUsage::default())).description, base);
    let with = |isin, wkn, name| {
        security_rows(Some(SecurityUsage { in_use: true, locks: IdentityLocks { isin, wkn, name } })).description
    };
    assert_eq!(with(false, false, false).lines().count(), 2, "in use");
    assert!(with(true, false, false).contains("by its ISIN") && with(true, false, false).contains("A WKN you add"));
    assert!(with(false, true, false).contains("by its WKN") && with(false, true, false).contains("An ISIN you add"));
    assert!(with(true, true, false).contains("ISIN and WKN") && !with(true, true, false).contains("you add"));
    assert!(with(true, true, true).contains("by its name"));
}

#[test]
fn a_security_s_edit_keeps_what_the_bank_finds_it_by() {
    let (database, share) = manual_depot();
    let security = database.security(share).unwrap().clone();
    let form = SecurityForm {
        name: "Renamed".into(),
        isin: "US0378331005".into(),
        wkn: "A0RPWH".into(),
        ..security_form_of(&security, Currency::EUR)
    };
    let usage = |isin, wkn, name| SecurityUsage { in_use: true, locks: IdentityLocks { isin, wkn, name } };

    let edit = security_edit(&form, &security, Currency::EUR, usage(true, false, false)).unwrap().draft;
    assert_eq!(edit.isin, security.isin, "kept");
    assert_eq!((edit.wkn.as_ref().map(Wkn::as_str), edit.name.as_str()), (Some("A0RPWH"), "Renamed"), "added");
    let unidentified = Security { isin: None, ..security.clone() };
    let edit = security_edit(&form, &unidentified, Currency::EUR, usage(true, true, true)).unwrap().draft;
    assert_eq!((edit.isin, edit.wkn, edit.name.as_str()), (None, None, "World ETF"));
    let bad_wkn = SecurityForm { wkn: "A0".into(), ..form };
    let refused = security_edit(&bad_wkn, &security, Currency::EUR, usage(true, false, false)).unwrap_err();
    assert_eq!(refused.field, SecurityField::Wkn);
}

#[test]
fn a_taken_identifier_or_name_is_reported_at_its_row_with_the_other_security() {
    for (taken, field) in
        [(TakenBy::Isin, SecurityField::Isin), (TakenBy::Wkn, SecurityField::Wkn), (TakenBy::Name, SecurityField::Name)]
    {
        let error = taken_error(taken, "World ETF");
        assert_eq!(error.field, field, "{taken:?}");
        assert!(error.message.contains("“World ETF”"), "{taken:?}: {}", error.message);
    }
}

fn kind_selection_of(kind: SecurityKind) -> u32 {
    KINDS.iter().position(|k| *k == kind).unwrap() as u32 + 1
}

#[test]
fn new_prices_are_read_for_the_positions_held() {
    let (mut database, share) = manual_depot();
    let sold = database
        .add_security(SecurityDraft {
            name: "Sold".into(),
            isin: None,
            ..security_draft(&share_form(), Currency::EUR).unwrap()
        })
        .unwrap();
    let context = units_context();
    for (choice, quantity) in [(EntryChoice::Buy, "1"), (EntryChoice::Sell, "1")] {
        let draft = entry_draft(
            choice,
            &EntryForm { security_id: Some(sold), ..form(quantity, "", "") },
            &context,
            None,
            PaymentLink::Open,
        )
        .unwrap();
        database.add_security_entry(DEPOT, draft).unwrap();
    }
    database.record_manual_snapshot(DEPOT, day(6, 2), &[(share, per_unit("101.5"))]).unwrap();

    let rows = price_rows(&database, DEPOT, settings());
    assert_eq!(rows.len(), 1, "only what is held");
    assert_eq!((rows[0].security_id, rows[0].text.as_str()), (share, "101,50"));

    let prices = read_prices(&rows, &["102,25 €".to_string()], comma()).unwrap();
    assert_eq!(prices, vec![(share, per_unit("102.25"))]);
    assert_eq!(read_prices(&rows, &[" ".to_string()], comma()).unwrap_err().row, None, "at least one price");
    assert_eq!(read_prices(&rows, &["-1".to_string()], comma()).unwrap_err().row, Some(0));
    assert_eq!(read_prices(&rows, &["abc".to_string()], comma()).unwrap_err().row, Some(0));
}

#[test]
fn every_refused_change_has_a_message() {
    for error in [DepotError::InexactSplit, DepotError::BankEntryNotRemovable, DepotError::SecurityTaken] {
        assert!(!depot_error_text(error).is_empty());
    }
    assert_eq!(depot_error_field(DepotError::InexactSplit), Some(EntryField::Split));
    assert_eq!(security_error_field(DepotError::SecurityTaken), SecurityField::Isin);
    assert_eq!(security_error_field(DepotError::BankIdentifierLocked), SecurityField::Isin);
    assert!(!depot_error_text(DepotError::BankIdentifierLocked).is_empty());
}
