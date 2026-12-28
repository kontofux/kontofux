/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use kontofux_core::reports::{Month, Moved, PeriodStart};
use kontofux_core::{BookingStatus, Currency};

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn settings() -> Settings {
    Settings::default()
}

fn names(id: u64) -> String {
    match id {
        3 => "Broker".into(),
        _ => format!("Account {id}"),
    }
}

/// The concept's example: since 28 November, 500,00 € moved in, 7,60 €
/// interest, the securities gained 612,30 €.
fn example() -> PeriodChange {
    PeriodChange {
        period: Period {
            start: day(11, 28),
            end: day(12, 27),
            start_kind: PeriodStart::Calendar,
            label_month: Month { year: 2026, month: 12 },
        },
        through: day(12, 18),
        currency: Currency::EUR,
        change: Ok(vec![eur(111_990)]),
        income: eur(760),
        spending: eur(0),
        moved: Ok(Moved { moved_in: eur(50_000), moved_out: eur(0) }),
        securities: Some(Ok(eur(61_230))),
        still_booking: None,
        unexplained: None,
        excluded_currencies: Vec::new(),
        depots: Vec::new(),
    }
}

fn kinds(lines: &[PeriodLine]) -> Vec<LineKind> {
    lines.iter().map(|line| line.kind).collect()
}

#[test]
fn each_selection_shows_its_blocks() {
    use AccountType::{Checking, CreditCard, Depot, Savings};
    let all = blocks(Selection::of(&[Checking, CreditCard, Savings, Depot], false));
    assert_eq!((all.lower_right, all.split_total, all.latest, all.attention), (LowerRight::ComingUp, true, true, true));
    assert!(all.balance && !all.depot_cards && !all.depot_rows);

    let giro = blocks(Selection::of(&[Checking], true));
    assert_eq!((giro.lower_right, giro.split_total, giro.latest), (LowerRight::ComingUp, false, true));

    let savings = blocks(Selection::of(&[Savings], true));
    assert_eq!((savings.lower_right, savings.attention), (LowerRight::Nothing, false), "no forecast for savings");

    let retirement = blocks(Selection::of(&[Savings, Depot], false));
    assert_eq!((retirement.lower_right, retirement.split_total), (LowerRight::LargestPositions, true));
    assert!(retirement.latest && !retirement.depot_rows && !retirement.attention);

    let only_depots = blocks(Selection::of(&[Depot, Depot], false));
    assert_eq!((only_depots.depot_rows, only_depots.latest), (true, false));
    assert_eq!(only_depots.lower_right, LowerRight::LargestPositions);

    let one_depot = blocks(Selection::of(&[Depot], true));
    assert!(one_depot.depot_cards && !one_depot.balance && !one_depot.depot_rows);
    let group_of_one_depot = blocks(Selection::of(&[Depot], false));
    assert!(group_of_one_depot.depot_rows && group_of_one_depot.balance);
}

#[test]
fn the_balance_is_titled_by_what_is_selected() {
    assert_eq!(balance_title(true, false, "All Accounts"), "Total Balance");
    assert_eq!(balance_title(false, true, "Giro"), "Balance");
    assert_eq!(balance_title(false, false, "Retirement"), "Retirement");
}

#[test]
fn the_example_shows_its_parts_with_securities_coloured_as_a_gain() {
    let lines = period_lines(&example(), true, &names, settings());

    assert_eq!(kinds(&lines), [LineKind::MovedIn, LineKind::Income, LineKind::Securities], "spending 0 left out");
    let amounts: Vec<&str> = lines.iter().map(|line| line.amount.as_str()).collect();
    assert_eq!(amounts, ["500,00 €", "7,60 €", "+612,30 €"]);
    assert_eq!(lines[2].development, Development::Better);
    assert_eq!(lines[0].development, Development::Same, "money moved in is a flow");
    assert_eq!(line_spoken(&lines[2]), "Securities, gain 612,30 €");
    assert_eq!(period_heading(&example().period), "Since 28 November");
}

#[test]
fn money_out_and_spending_are_red_and_a_loss_too() {
    let change = PeriodChange {
        moved: Ok(Moved { moved_in: eur(0), moved_out: eur(20_000) }),
        spending: eur(4_210),
        securities: Some(Ok(eur(-1_000))),
        still_booking: Some(eur(-4_210)),
        ..example()
    };

    let lines = period_lines(&change, true, &names, settings());

    assert_eq!(
        kinds(&lines),
        [LineKind::MovedOut, LineKind::Income, LineKind::Spending, LineKind::Securities, LineKind::StillBooking]
    );
    let worse: Vec<bool> = lines.iter().map(|line| line.development == Development::Worse).collect();
    assert_eq!(worse, [true, false, true, true, true]);
    assert_eq!(lines[3].amount, "-10,00 €");
    assert_eq!(line_spoken(&lines[3]), "Securities, loss 10,00 €");
}

#[test]
fn an_unknown_part_is_a_dash_with_its_reason_never_a_partial_sum() {
    let transferred = Gap { account: Some(3), reason: GapReason::Depot(Unknown::Transferred) };
    let change = PeriodChange {
        moved: Err(Gap { account: Some(3), reason: GapReason::Unlinked }),
        securities: Some(Err(transferred)),
        ..example()
    };

    let lines = period_lines(&change, true, &names, settings());

    assert_eq!(kinds(&lines), [LineKind::Moved, LineKind::Income, LineKind::Securities]);
    assert_eq!((lines[0].amount.as_str(), lines[2].amount.as_str()), (UNKNOWN, UNKNOWN));
    assert_eq!(lines[2].reason.as_deref(), Some("Broker: securities were transferred in or out."));
    assert_eq!(lines[0].reason.as_deref(), Some("Broker: a purchase or sale isn’t linked to its payment."));
    assert_eq!(line_spoken(&lines[2]), "Securities, unknown, Broker: securities were transferred in or out.");
}

#[test]
fn only_securities_have_no_income_line_and_a_selection_without_them_no_securities_line() {
    let only_depots = period_lines(&PeriodChange { income: eur(0), ..example() }, false, &names, settings());
    assert_eq!(kinds(&only_depots), [LineKind::MovedIn, LineKind::Securities]);

    let cash = period_lines(&PeriodChange { securities: None, ..example() }, true, &names, settings());
    assert_eq!(kinds(&cash), [LineKind::MovedIn, LineKind::Income]);
}

#[test]
fn the_change_under_the_balance_is_a_development_with_its_sign_and_words() {
    let (lines, reason) = change_lines(&example(), &names, settings());
    assert_eq!(reason, None);
    assert_eq!(lines[0].text, "+1.119,90 € since 28 Nov");
    assert_eq!(lines[0].development, Development::Better);
    assert_eq!(lines[0].spoken, "gain 1.119,90 € since 28 Nov");

    let fallen = PeriodChange { change: Ok(vec![eur(-500)]), ..example() };
    let (lines, _) = change_lines(&fallen, &names, settings());
    assert_eq!((lines[0].text.as_str(), lines[0].development), ("-5,00 € since 28 Nov", Development::Worse));

    let unchanged = PeriodChange { change: Ok(vec![eur(0)]), ..example() };
    assert_eq!(change_lines(&unchanged, &names, settings()).0[0].development, Development::Same);

    let usd = Money::from_minor(1_000, Currency::new("USD").unwrap());
    let two = PeriodChange { change: Ok(vec![eur(100), usd]), ..example() };
    assert_eq!(change_lines(&two, &names, settings()).0.len(), 2, "one line per currency");

    let gap = Gap { account: Some(3), reason: GapReason::Depot(Unknown::NoNewPrices(Some(day(11, 20)))) };
    let unknown = PeriodChange { change: Err(gap), ..example() };
    let (lines, reason) = change_lines(&unknown, &names, settings());
    assert_eq!(lines[0].text, "— since 28 Nov");
    assert_eq!(reason.as_deref(), Some("Broker: no new prices since 20 November."));
}

#[test]
fn every_reason_has_words() {
    let reasons = [
        GapReason::Depot(Unknown::NoEarlierValue),
        GapReason::Depot(Unknown::NoNewPrices(None)),
        GapReason::Depot(Unknown::Incomplete),
        GapReason::Depot(Unknown::Unexplained),
        GapReason::Depot(Unknown::AmountMissing),
        GapReason::Depot(Unknown::Currencies),
        GapReason::Depot(Unknown::Overflow),
        GapReason::Currencies,
        GapReason::Unlinked,
        GapReason::AmountMissing,
        GapReason::TradeByText,
        GapReason::Overflow,
        GapReason::Balance(UnknownBalance::Undated),
        GapReason::Balance(UnknownBalance::NoHistory),
        GapReason::Balance(UnknownBalance::NoStatement),
        GapReason::Balance(UnknownBalance::Duplicates),
        GapReason::Balance(UnknownBalance::Disagrees),
        GapReason::Balance(UnknownBalance::OtherCurrency),
        GapReason::Balance(UnknownBalance::Undecided),
    ];
    for reason in reasons {
        let text = gap_text(&Gap { account: None, reason }, &names);
        assert!(text.len() > 10 && text.ends_with('.') && text.starts_with(char::is_uppercase), "{reason:?}: {text}");
    }
}

#[test]
fn the_prices_note_names_the_oldest_day() {
    assert_eq!(prices_note(&example()), None, "no depots");
}

fn database() -> (Database, u64, u64) {
    let mut database = Database::default();
    let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    let savings = database.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    (database, giro, savings)
}

fn add(database: &mut Database, account: u64, name: &str, minor: i64, date: Date, status: BookingStatus) -> u64 {
    let tx = Transaction {
        counterparty: name.into(),
        amount: eur(minor),
        booking_date: date,
        status,
        ..Transaction::default()
    };
    database.add_transaction(account, tx).unwrap()
}

#[test]
fn the_newest_five_come_first_the_last_added_first_on_a_day_and_pending_ones_say_so() {
    let (mut database, giro, savings) = database();
    let booked = BookingStatus::Booked;
    add(&mut database, giro, "Old", -100, day(12, 1), booked);
    let first = add(&mut database, giro, "First", -200, day(12, 15), booked);
    let second = add(&mut database, giro, "Second", -300, day(12, 15), booked);
    let rewe = add(&mut database, giro, "Rewe", -4_210, day(12, 18), BookingStatus::Pending);
    let salary = add(&mut database, giro, "Salary", 320_000, day(12, 17), booked);
    let other = add(&mut database, savings, "Interest", 760, day(12, 18), booked);
    add(&mut database, giro, "Older", -100, day(11, 1), booked);

    let rows = latest_transactions(&database, Some(&[giro]), LATEST_TRANSACTIONS, day(12, 18), settings());

    let ids: Vec<u64> = rows.iter().map(|row| row.id).collect();
    assert_eq!(ids[..4], [rewe, salary, second, first]);
    assert_eq!(rows.len(), 5);
    assert_eq!((rows[0].day.as_str(), rows[1].day.as_str(), rows[2].day.as_str()), ("Today", "Yesterday", "15 Dec"));
    assert!(rows[0].pending && rows[0].negative && rows[0].spoken.ends_with("pending"));
    assert_eq!((rows[1].amount.as_str(), rows[1].negative), ("3.200,00 €", false));
    let all = latest_transactions(&database, None, LATEST_TRANSACTIONS, day(12, 18), settings());
    assert_eq!(all.iter().map(|row| row.id).take(2).collect::<Vec<_>>(), [other, rewe], "the later added first");
    assert!(latest_transactions(&database, Some(&[]), 5, day(12, 18), settings()).is_empty());
}

#[test]
fn the_newest_transactions_are_those_of_a_full_sort() {
    let database = kontofux_core::test_support::demo_database(day(12, 17));
    let mut sorted: Vec<&Transaction> = database.transactions.iter().collect();
    sorted.sort_by_key(|tx| std::cmp::Reverse((tx.booking_date, tx.id)));

    let rows = latest_transactions(&database, None, LATEST_TRANSACTIONS, day(12, 17), settings());

    let expected: Vec<u64> = sorted.iter().take(LATEST_TRANSACTIONS).map(|tx| tx.id).collect();
    assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), expected);
}

#[test]
fn a_mixed_group_names_its_accounts_and_securities_totals() {
    let (mut database, giro, _) = database();
    let depot = database.add_account("Bank", "Depot".into(), AccountType::Depot, eur(2_214_000));
    database.account_mut(giro).unwrap().balance = eur(217_055);

    let lines = split_total(&database, &[giro, depot], settings());

    assert_eq!(
        lines,
        [("Accounts".to_string(), "2.170,55 €".to_string()), ("Securities".to_string(), "22.140,00 €".to_string())]
    );
}

#[test]
fn the_reports_name_why_money_moved_may_be_missing() {
    let gap = Gap { account: Some(3), reason: GapReason::Unlinked };
    assert_eq!(
        crate::report_text::moved_gap_note(&gap, &names),
        "Money moved for securities may be missing. Broker: a purchase or sale isn’t linked to its payment."
    );
}

fn depot(
    start: i64,
    start_day: Option<Date>,
    end: i64,
    end_day: Date,
    bought: i64,
    sold: i64,
) -> kontofux_core::depot::change::DepotChange {
    use kontofux_core::depot::change::{DepotChange, Trades, Values};
    DepotChange {
        values: Ok(Values { start: eur(start), start_day, end: eur(end), end_day: Some(end_day), before: eur(0) }),
        trades: Ok(Trades { bought: eur(bought), sold: eur(sold), gain: eur(end - start - bought + sold) }),
    }
}

#[test]
fn the_securities_block_sums_the_depots_with_the_oldest_price_days() {
    let change = PeriodChange {
        depots: vec![
            (3, depot(2_102_770, Some(day(11, 27)), 2_214_000, day(12, 16), 50_000, 0)),
            (4, depot(100_000, Some(day(11, 26)), 101_000, day(12, 12), 0, 0)),
        ],
        ..example()
    };

    let lines = securities_lines(&change, &names, settings());

    let shown: Vec<(&str, &str)> = lines.iter().map(|line| (line.label.as_str(), line.amount.as_str())).collect();
    assert_eq!(
        shown,
        [
            ("Value on 26 November", "22.027,70 €"),
            ("Bought", "500,00 €"),
            ("Sold", "0,00 €"),
            ("Gain or Loss", "+622,30 €"),
            ("Value on 12 December", "23.150,00 €"),
        ]
    );
    assert_eq!(lines[3].development, Development::Better);
    assert!(securities_lines(&PeriodChange { depots: Vec::new(), ..example() }, &names, settings()).is_empty());
}

#[test]
fn the_securities_block_shows_a_dash_with_its_reason_never_a_partial_sum() {
    use kontofux_core::depot::change::DepotChange;
    let transferred =
        DepotChange { trades: Err(Unknown::Transferred), ..depot(100, Some(day(11, 27)), 200, day(12, 1), 0, 0) };
    let change = PeriodChange {
        depots: vec![(3, transferred), (4, depot(100_000, Some(day(11, 26)), 101_000, day(12, 12), 0, 0))],
        ..example()
    };

    let lines = securities_lines(&change, &names, settings());

    let amounts: Vec<&str> = lines.iter().map(|line| line.amount.as_str()).collect();
    assert_eq!(amounts, ["1.001,00 €", UNKNOWN, UNKNOWN, UNKNOWN, "1.012,00 €"]);
    assert_eq!(lines[3].reason.as_deref(), Some("Broker: securities were transferred in or out."));

    let no_prices = DepotChange { values: Err(Unknown::NoNewPrices(None)), trades: Err(Unknown::NoNewPrices(None)) };
    let change = PeriodChange { depots: vec![(3, no_prices)], ..example() };
    let lines = securities_lines(&change, &names, settings());
    assert!(lines.iter().all(|line| line.amount == UNKNOWN), "{lines:?}");
    assert_eq!(lines[0].label, "Value at the Start");
}

#[test]
fn a_savings_groups_chart_says_what_usually_comes_in() {
    use kontofux_core::reports::{Usual, UsualAmount};
    let amount = |minor, periods| UsualAmount { amount: eur(minor), periods, since_change: false };
    let usual = Usual {
        income: amount(760, 6),
        spending: amount(0, 6),
        left_over: amount(50_760, 6),
        moved: amount(50_000, 6),
    };
    assert_eq!(moved_trend_footer(Some(&usual), settings()), "Usually moved in: 500,00 € per period (last 6 periods)");
    assert_eq!(moved_trend_footer(None, settings()), "What is usual shows after 3 complete periods.");
}

#[test]
fn only_the_newest_requests_answer_for_the_selection_shown_counts() {
    // (selection, analysis)
    let mut gate: AnswerGate<(&str, u32)> = AnswerGate::default();
    let all = ("all", 1);
    let retirement = ("retirement", 1);

    // All Accounts from the cache, Retirement queried, back to All
    // Accounts (cached again) before Retirement's answer arrives.
    let first = gate.want(all);
    gate.shown(all);
    let queried = gate.want(retirement);
    let back = gate.want(all);
    gate.shown(all);
    assert!(!gate.accepts(queried, &retirement), "a late answer for another selection");
    assert!(!gate.accepts(first, &all), "an older request's");
    assert!(gate.accepts(back, &all));

    // Two uncached queries: only the second one's answer.
    let one = gate.want(retirement);
    let two = gate.want(("giro", 1));
    assert!(!gate.accepts(one, &retirement));
    assert!(gate.accepts(two, &("giro", 1)));
    assert!(!gate.accepts(two, &("giro", 2)), "for another analysis");

    // Locking drops everything still computed.
    let pending = gate.want(retirement);
    gate.clear();
    assert!(!gate.accepts(pending, &retirement));
    assert_eq!(gate.showing(), None);
}

#[test]
fn the_securities_line_names_an_earlier_statements_day() {
    let with = |start_day| PeriodChange {
        depots: vec![(3, depot(2_000_000, Some(start_day), 2_214_000, day(12, 16), 50_000, 0))],
        ..example()
    };
    let label = |change: &PeriodChange| {
        period_lines(change, true, &names, settings())
            .into_iter()
            .find(|line| line.kind == LineKind::Securities)
            .unwrap()
            .label
    };
    assert_eq!(label(&with(day(11, 24))), "Securities since 24 November");
    assert_eq!(label(&with(day(11, 25))), "Securities", "3 days before is the start");
    assert_eq!(label(&with(day(11, 27))), "Securities");
}

#[test]
fn what_an_unlinked_trade_leaves_over_is_named_with_its_reason() {
    let gap = Gap { account: Some(3), reason: GapReason::Unlinked };
    let change = PeriodChange { unexplained: Some((eur(50_000), gap)), ..example() };

    let lines = period_lines(&change, true, &names, settings());

    let last = lines.last().unwrap();
    assert_eq!(
        (last.kind, last.label.as_str(), last.amount.as_str()),
        (LineKind::NotLinked, "Trades Not Linked", "+500,00 €")
    );
    assert_eq!(last.reason.as_deref(), Some("Broker: a purchase or sale isn’t linked to its payment."));
    assert!(!lines.iter().any(|line| line.kind == LineKind::StillBooking));
    assert_eq!(
        line_spoken(last),
        "Trades Not Linked, +500,00 €, Broker: a purchase or sale isn’t linked to its payment.",
        "its amount, not \"unknown\""
    );
}

#[test]
fn the_period_note_names_the_currencies_left_out() {
    let usd = Currency::new("USD").unwrap();
    let change = PeriodChange { excluded_currencies: vec![usd], ..example() };
    assert_eq!(period_note(&change).as_deref(), Some("Transactions in USD are left out: the parts show EUR only."));
    assert_eq!(period_note(&example()), None);
}

#[test]
fn coming_up_shows_the_payments_until_the_salary() {
    use kontofux_core::reports::ExpectedSource;
    let mut outlook = crate::forecast_text::tests::outlook();
    let today = day(11, 14);
    let telekom = outlook.payments[0].clone();
    let sent = |date, name: &str| {
        let source = ExpectedSource::Order(7);
        kontofux_core::reports::ExpectedPayment { date, name: name.to_string(), source, ..telekom.clone() }
    };
    outlook.payments.splice(1..1, [sent(day(11, 13), "Verein"), sent(today, "")]);
    let (rows, summary) = coming_up(&outlook, true, today, settings());
    let shown: Vec<(&str, &str)> = rows.iter().map(|row| (row.day.as_str(), row.name.as_str())).collect();
    // Neither the salary nor what comes after it; what was sent yesterday
    // isn't late.
    assert_eq!(shown, [("late, 10 Nov", "Telekom"), ("Yesterday", "Verein"), ("Today", "Unknown")]);
    assert!(rows.iter().all(|row| row.negative && row.amount == "-40,00 €"));
    assert_eq!(summary, "Still due before your salary: 40,00 €");

    outlook.payments.retain(|payment| payment.source == ExpectedSource::Salary);
    let (rows, summary) = coming_up(&outlook, true, today, settings());
    assert_eq!((rows, summary.as_str()), (Vec::new(), "Nothing more is due in this period."));
}
