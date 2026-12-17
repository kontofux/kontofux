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

// Linking cash payments to depot entries: automatic matching, the user's
// choices, suggestions, the payment picker and what reports make of a
// linked payment, on small hand-made histories.

use std::collections::HashSet;

use super::*;
use crate::depot::{EntryDraft, SecurityDraft, Trade};
use crate::reports::{Analysis, LineKind, PeriodMode, ReportScope, Transfer, TransferCounterpart, TransferFound};
use crate::{
    AccountLink, BackendId, BankAccount, ConnectionKind, Decimal, FinTsPinTan, Isin, LinkDecision, Quantity,
    QuantityKind, Wkn,
};

const GIRO: u64 = 1;
const DEPOT: u64 = 2;
const SAVINGS: u64 = 3;
const ISIN: &str = "DE0005140008";
const WKN: &str = "514000";

fn date(day: u32) -> Date {
    Date::new(2026, 2, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A checking account (1), a depot paid from it (2, depot number
/// 0001234567), a savings account (3) and a share; calendar months.
fn setup() -> (Database, u64) {
    let mut database = Database::empty();
    assert_eq!(database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0)), GIRO);
    assert_eq!(database.add_account("Broker", "Depot".into(), AccountType::Depot, eur(0)), DEPOT);
    assert_eq!(database.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0)), SAVINGS);
    database.account_mut(DEPOT).unwrap().account_number = Some("0001234567".into());
    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    let share = database
        .add_security(SecurityDraft {
            isin: Some(Isin::new(ISIN).unwrap()),
            wkn: Some(Wkn::new(WKN).unwrap()),
            name: "Example Share".into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::Units,
            kind: None,
        })
        .unwrap();
    (database, share)
}

fn trade(settlement: i64) -> Trade {
    Trade {
        quantity: Quantity { kind: QuantityKind::Units, value: Decimal::from_integer(1).unwrap() },
        price: None,
        settlement: Some(eur(settlement)),
        fees: None,
        taxes: None,
    }
}

fn buy(security_id: u64, day: u32, settlement: i64) -> EntryDraft {
    EntryDraft {
        security_id,
        date: date(day),
        settlement_date: None,
        kind: EntryKind::Buy(trade(settlement)),
        payment: PaymentLink::Open,
        note: None,
    }
}

fn sell(security_id: u64, day: u32, settlement: i64) -> EntryDraft {
    EntryDraft { kind: EntryKind::Sell(trade(settlement)), ..buy(security_id, day, settlement) }
}

fn pay(database: &mut Database, account: u64, minor: i64, day: u32, purpose: &str) -> u64 {
    let tx = Transaction {
        counterparty: "Broker".into(),
        purpose: purpose.into(),
        amount: eur(minor),
        booking_date: date(day),
        ..Transaction::default()
    };
    database.add_transaction(account, tx).unwrap()
}

/// A payment from or to `counterparty_bic` and `counterparty_iban`.
fn pay_to(database: &mut Database, minor: i64, day: u32, bic: Option<&str>, iban: Option<&str>) -> u64 {
    let tx = Transaction {
        counterparty: "Broker".into(),
        purpose: "Rechnung 4711".into(),
        amount: eur(minor),
        booking_date: date(day),
        counterparty_bic: bic.map(str::to_string),
        counterparty_iban: iban.map(str::to_string),
        ..Transaction::default()
    };
    database.add_transaction(GIRO, tx).unwrap()
}

fn add(database: &mut Database, draft: EntryDraft) -> u64 {
    database.add_security_entry(DEPOT, draft).unwrap()
}

fn link(database: &Database, entry: u64) -> PaymentLink {
    database.security_entry(entry).unwrap().payment
}

#[test]
fn a_payment_naming_the_security_links_even_among_equal_amounts() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    pay(&mut database, GIRO, -50_000, 9, "Miete");
    let named = pay(&mut database, GIRO, -50_000, 11, &format!("WP-Kauf ISIN {ISIN}"));
    assert_eq!(link(&database, entry), PaymentLink::Matched(named));

    // By the WKN or the depot number (written with or without its
    // leading zeros) as well, a sale's proceeds coming in.
    let sale = add(&mut database, sell(share, 20, 52_000));
    pay(&mut database, GIRO, 52_000, 19, "Gutschrift");
    let by_number = pay(&mut database, GIRO, 52_000, 22, "Depot 1234567 Verkauf");
    assert_eq!(link(&database, sale), PaymentLink::Matched(by_number));
}

#[test]
fn a_payment_unique_by_amount_and_date_on_the_reference_account_links_if_it_looks_like_a_trade() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    // Too far, the wrong sign, another account: none of them fit.
    pay(&mut database, GIRO, -50_000, 4, "Wertpapierkauf");
    pay(&mut database, GIRO, 50_000, 10, "Wertpapierkauf");
    pay(&mut database, SAVINGS, -50_000, 10, "Wertpapierkauf");
    assert_eq!(link(&database, entry), PaymentLink::Open);
    let paid = pay(&mut database, GIRO, -50_000, 15, "Wertpapierkauf Example Share");
    assert_eq!(link(&database, entry), PaymentLink::Matched(paid), "five days after");
}

#[test]
fn amount_and_date_alone_are_only_a_suggestion() {
    // The reported risk: any payment of the same amount near the day (on a
    // reference account preset to the wrong account, say) was linked, and
    // real spending vanished from the reports as money moved to the depot.
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    let rent = pay(&mut database, GIRO, -50_000, 11, "Miete Februar");

    assert_eq!(link(&database, entry), PaymentLink::Open);
    let suggested: Vec<(u64, Option<u64>)> =
        database.depot_payment_suggestions(date(20)).iter().map(|s| (s.transaction, s.entry)).collect();
    assert_eq!(suggested, [(rent, Some(entry))], "the user decides");
    let analysis = Analysis::build(&database, date(20));
    assert_eq!(analysis.assignment(rent).unwrap().transfer, None, "still spending");
}

#[test]
fn the_depot_s_bank_as_counterparty_is_a_sign_of_a_trade() {
    let (mut database, share) = setup();
    let depot = database.account_mut(DEPOT).unwrap();
    depot.bic = Some("BROKDEFFXXX".into());
    depot.bank_code = Some("50010060".into());
    let by_bic = add(&mut database, buy(share, 10, 50_000));
    let by_iban = add(&mut database, sell(share, 10, 60_000));
    let other_bank = add(&mut database, buy(share, 10, 70_000));

    let bic_paid = pay_to(&mut database, -50_000, 11, Some("brokdeff"), None);
    let iban_paid = pay_to(&mut database, 60_000, 11, None, Some("DE89 5001 0060 0123 4567 89"));
    pay_to(&mut database, -70_000, 11, Some("OTHRDEFFXXX"), Some("DE02120300000000202051"));

    assert_eq!(link(&database, by_bic), PaymentLink::Matched(bic_paid), "the bank of its BIC");
    assert_eq!(link(&database, by_iban), PaymentLink::Matched(iban_paid), "its bank code in the IBAN");
    assert_eq!(link(&database, other_bank), PaymentLink::Open, "another bank's");
}

#[test]
fn ambiguous_payments_are_suggested_not_linked() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    let first = pay(&mut database, GIRO, -50_000, 9, "Wertpapierkauf");
    let second = pay(&mut database, GIRO, -50_000, 12, "Wertpapierkauf");
    assert_eq!(link(&database, entry), PaymentLink::Open);

    let suggestions = database.depot_payment_suggestions(date(20));
    let suggested: Vec<(u64, Option<u64>)> = suggestions.iter().map(|s| (s.transaction, s.entry)).collect();
    assert_eq!(suggested, [(second, Some(entry)), (first, Some(entry))], "newest first");
    assert!(suggestions.iter().all(|s| s.depot == DEPOT));

    // "No" for one: the other is the only one left and links.
    database.reject_depot_payment(DEPOT, first).unwrap();
    assert_eq!(link(&database, entry), PaymentLink::Matched(second));
    assert!(database.depot_payment_suggestions(date(20)).is_empty());
}

#[test]
fn one_payment_fitting_two_entries_links_neither() {
    let (mut database, share) = setup();
    let first = add(&mut database, buy(share, 10, 50_000));
    let second = add(&mut database, buy(share, 12, 50_000));
    let paid = pay(&mut database, GIRO, -50_000, 11, "");
    assert_eq!((link(&database, first), link(&database, second)), (PaymentLink::Open, PaymentLink::Open));
    let suggestions = database.depot_payment_suggestions(date(20));
    assert_eq!(suggestions.len(), 1);
    assert_eq!((suggestions[0].transaction, suggestions[0].entry), (paid, Some(first)), "the nearer, then the older");
}

#[test]
fn without_a_reference_account_only_strong_matches_on_the_connections_accounts_link() {
    let (mut database, share) = setup();
    database.set_reference_account(DEPOT, None).unwrap();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = database.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
    let remote = |reference: &str| BankAccount {
        backend_ref: Some(reference.into()),
        currency: Some(Currency::EUR),
        ..BankAccount::default()
    };
    database
        .link_bank_accounts(
            connection,
            &[(remote("1"), LinkDecision::Link(SAVINGS)), (remote("2"), LinkDecision::Link(DEPOT))],
        )
        .unwrap();
    assert!(database.account_links.iter().any(|l: &AccountLink| l.account_id == SAVINGS));

    let by_amount = add(&mut database, buy(share, 10, 50_000));
    pay(&mut database, SAVINGS, -50_000, 10, "");
    pay(&mut database, GIRO, -70_000, 10, &format!("Kauf {ISIN}"));
    let by_text = add(&mut database, buy(share, 10, 70_000));
    let named = pay(&mut database, SAVINGS, -70_000, 11, &format!("Kauf {ISIN}"));

    assert_eq!(link(&database, by_amount), PaymentLink::Open, "amount and date alone need a reference account");
    assert_eq!(link(&database, by_text), PaymentLink::Matched(named), "not the giro: not the connection's");
}

#[test]
fn not_a_transfer_and_the_users_links_win_over_matching() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    let paid = pay(&mut database, GIRO, -50_000, 10, "Wertpapierkauf");
    assert_eq!(link(&database, entry), PaymentLink::Matched(paid));

    database.set_transfer_marks(&HashSet::from([paid]), Some(TransferMark::NotTransfer));
    assert_eq!(link(&database, entry), PaymentLink::Open, "\"Not a Transfer\" keeps it out");
    database.set_transfer_marks(&HashSet::from([paid]), None);
    assert_eq!(link(&database, entry), PaymentLink::Matched(paid));

    // Removed by the user: matching leaves the entry alone.
    database.set_entry_payment(entry, PaymentLink::Removed).unwrap();
    database.match_depot_payments();
    assert_eq!(link(&database, entry), PaymentLink::Removed);

    // Chosen by the user: kept although it fits nothing, and taken from
    // the entry matching had linked it to.
    let other = add(&mut database, buy(share, 11, 50_000));
    assert_eq!(link(&database, other), PaymentLink::Matched(paid));
    let elsewhere = pay(&mut database, SAVINGS, -1_000, 1, "");
    database.set_entry_payment(entry, PaymentLink::Chosen(paid)).unwrap();
    assert_eq!((link(&database, entry), link(&database, other)), (PaymentLink::Chosen(paid), PaymentLink::Open));
    database.set_entry_payment(other, PaymentLink::Chosen(elsewhere)).unwrap();
    assert_eq!(database.set_entry_payment(other, PaymentLink::Chosen(paid)), Err(DepotError::PaymentTaken));
    assert_eq!(database.set_entry_payment(other, PaymentLink::Chosen(999)), Err(DepotError::UnknownTransaction));
    database.match_depot_payments();
    assert_eq!(link(&database, other), PaymentLink::Chosen(elsewhere));

    // An entry that no longer counts loses what matching found.
    database.set_entry_payment(other, PaymentLink::Open).unwrap();
    let third = add(&mut database, buy(share, 20, 30_000));
    let fitting = pay(&mut database, GIRO, -30_000, 20, "Sparplan");
    assert_eq!(link(&database, third), PaymentLink::Matched(fitting));
    database.set_security_entry_counted(third, false).unwrap();
    assert_eq!(link(&database, third), PaymentLink::Open);
}

#[test]
fn a_new_reference_account_rematches_and_keeps_the_users_links() {
    let (mut database, share) = setup();
    let matched = add(&mut database, buy(share, 10, 50_000));
    let chosen = add(&mut database, buy(share, 12, 20_000));
    let on_giro = pay(&mut database, GIRO, -50_000, 10, "Wertpapierkauf");
    let chosen_payment = pay(&mut database, GIRO, -20_000, 12, "");
    let on_savings = pay(&mut database, SAVINGS, -50_000, 11, "Wertpapierkauf");
    database.set_entry_payment(chosen, PaymentLink::Chosen(chosen_payment)).unwrap();
    assert_eq!(link(&database, matched), PaymentLink::Matched(on_giro));

    database.set_reference_account(DEPOT, Some(SAVINGS)).unwrap();

    assert_eq!(link(&database, matched), PaymentLink::Matched(on_savings));
    assert_eq!(link(&database, chosen), PaymentLink::Chosen(chosen_payment));
}

#[test]
fn deleting_a_payment_clears_its_link_and_what_was_decided_about_it() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 10, 50_000));
    let paid = pay(&mut database, GIRO, -50_000, 10, "");
    let rejected = pay(&mut database, GIRO, -9_000, 10, "Wertpapierkauf");
    database.set_entry_payment(entry, PaymentLink::Chosen(paid)).unwrap();
    database.reject_depot_payment(DEPOT, rejected).unwrap();

    database.remove_transactions(&HashSet::from([paid, rejected])).unwrap();

    assert_eq!(link(&database, entry), PaymentLink::Open);
    assert!(database.depot_settings(DEPOT).is_none(), "nothing left to remember");
}

#[test]
fn dividends_naming_one_held_security_are_attributed_and_stay_income() {
    let (mut database, share) = setup();
    add(&mut database, buy(share, 1, 50_000));
    let dividend = pay(&mut database, GIRO, 1_760, 12, &format!("Dividendengutschrift {ISIN} 20 Stk"));
    // No dividend word, or not a security of this depot.
    pay(&mut database, GIRO, 1_000, 12, &format!("Gutschrift {ISIN}"));
    pay(&mut database, GIRO, 1_000, 13, "Dividende US0378331005");
    // On another account than the reference account.
    pay(&mut database, SAVINGS, 1_000, 13, &format!("Dividende {WKN}"));

    let dividends = &database.depot_settings(DEPOT).unwrap().dividends;
    assert_eq!(dividends, &[DividendLink { transaction_id: dividend, security_id: share }]);
    let analysis = Analysis::build(&database, date(20));
    assert_eq!(analysis.assignment(dividend).unwrap().transfer, None);

    // Held in two depots paid from the same account: whose is unclear.
    let second = database.add_account("Broker", "Depot 2".into(), AccountType::Depot, eur(0));
    database.set_reference_account(second, Some(GIRO)).unwrap();
    database.add_security_entry(second, buy(share, 1, 10_000)).unwrap();
    assert!(database.depot_settings(DEPOT).is_none_or(|settings| settings.dividends.is_empty()));
}

#[test]
fn a_linked_payment_is_money_moved_to_the_depot_not_spending() {
    let (mut database, share) = setup();
    pay(&mut database, GIRO, 300_000, 1, "Gehalt");
    let bought = add(&mut database, buy(share, 10, 50_000));
    let paid = pay(&mut database, GIRO, -50_000, 10, "Wertpapierkauf");
    let sold = add(&mut database, sell(share, 15, 20_000));
    let received = pay(&mut database, GIRO, 20_000, 15, "Wertpapierverkauf");
    assert_eq!(link(&database, bought), PaymentLink::Matched(paid));
    assert_eq!(link(&database, sold), PaymentLink::Matched(received));

    let analysis = Analysis::build(&database, date(20));
    let to_depot = Transfer { counterpart: TransferCounterpart::Account(DEPOT), found: TransferFound::DepotEntry };
    assert_eq!(analysis.assignment(paid).unwrap().transfer, Some(to_depot));
    assert_eq!(analysis.assignment(received).unwrap().transfer, Some(to_depot));
    // Seen from the giro alone: moved to savings and back.
    let report = analysis.period_report(ReportScope::Account(GIRO), 0).unwrap().unwrap();
    assert_eq!((report.moved_out, report.moved_in), (eur(50_000), eur(20_000)));
    assert_eq!(report.saved, eur(300_000), "the salary: nothing spent, nothing earned");
    let savings = report.moved_out_by_account.iter().find(|line| line.kind == LineKind::Savings).unwrap();
    assert_eq!(savings.amount, eur(50_000));
    // With every account the depot is in scope: nothing moved out.
    let all = analysis.period_report(ReportScope::All, 0).unwrap().unwrap();
    assert_eq!((all.spending, all.moved_out), (eur(0), eur(0)));

    // A user's link wins over "Transfer" too; "Not a Transfer" wins over
    // the link.
    database.set_entry_payment(bought, PaymentLink::Chosen(paid)).unwrap();
    database.set_transfer_marks(&HashSet::from([paid]), Some(TransferMark::NotTransfer));
    let analysis = Analysis::build(&database, date(20));
    assert_eq!(analysis.assignment(paid).unwrap().transfer, None);
    let report = analysis.period_report(ReportScope::Account(GIRO), 0).unwrap().unwrap();
    assert_eq!((report.moved_out, report.saved), (eur(0), eur(250_000)), "spent");
}

#[test]
fn recent_texts_of_securities_trades_are_suggested_until_rejected() {
    let (mut database, _) = setup();
    let recent = pay(&mut database, GIRO, -10_000, 18, "WP Kauf 4711");
    let plan = pay(&mut database, GIRO, -15_000, 17, "Sparplan ETF");
    pay(&mut database, GIRO, -10_000, 18, "Wochenmarkt");
    pay(&mut database, SAVINGS, -10_000, 18, "Wertpapierkauf");
    let marked = pay(&mut database, GIRO, -10_000, 18, "Wertpapierkauf");
    database.set_transfer_marks(&HashSet::from([marked]), Some(TransferMark::Transfer));
    let today = date(20);
    let old = Date::new(2025, 11, 1).unwrap();
    database
        .add_transaction(
            GIRO,
            Transaction {
                purpose: "Wertpapierkauf".into(),
                amount: eur(-1),
                booking_date: old,
                ..Transaction::default()
            },
        )
        .unwrap();

    let suggestions = database.depot_payment_suggestions(today);
    let suggested: Vec<(u64, Option<u64>)> = suggestions.iter().map(|s| (s.transaction, s.entry)).collect();
    assert_eq!(suggested, [(recent, None), (plan, None)]);

    database.reject_depot_payment(DEPOT, recent).unwrap();
    assert_eq!(database.depot_settings(DEPOT).unwrap().rejected_payments, [recent]);
    let left: Vec<u64> = database.depot_payment_suggestions(today).iter().map(|s| s.transaction).collect();
    assert_eq!(left, [plan]);
    assert_eq!(database.reject_depot_payment(GIRO, plan), Err(DepotError::NotADepot));
}

#[test]
fn the_picker_offers_unlinked_payments_near_the_date_with_the_right_sign() {
    let (mut database, share) = setup();
    let entry = add(&mut database, buy(share, 15, 50_000));
    let own = pay(&mut database, GIRO, -50_000, 15, "Wertpapierkauf");
    assert_eq!(link(&database, entry), PaymentLink::Matched(own));
    let other_entry = add(&mut database, buy(share, 1, 1_000));
    let taken = pay(&mut database, GIRO, -2_000, 14, "");
    database.set_entry_payment(other_entry, PaymentLink::Chosen(taken)).unwrap();
    let near_savings = pay(&mut database, SAVINGS, -3_000, 15, "");
    let near = pay(&mut database, GIRO, -4_000, 17, "");
    let far = pay(&mut database, GIRO, -5_000, 25, "");
    pay(&mut database, GIRO, -6_000, 26, "");
    let incoming = pay(&mut database, GIRO, 7_000, 15, "");

    let offered = database.payment_candidates(DEPOT, Some(entry), date(15), PaymentDirection::Out);
    assert_eq!(offered, [own, near, far, near_savings], "the reference account first, then by distance");
    let for_new = database.payment_candidates(DEPOT, None, date(15), PaymentDirection::Out);
    assert!(!for_new.contains(&own), "linked to another entry");
    assert_eq!(database.payment_candidates(DEPOT, None, date(15), PaymentDirection::In), [incoming]);
    assert!(database.payment_candidates(GIRO, None, date(15), PaymentDirection::Either).is_empty());
}

#[test]
fn payment_directions_follow_the_entry_kind() {
    let cases = [
        (EntryKind::Buy(trade(1)), Some(PaymentDirection::Out)),
        (EntryKind::Sell(trade(1)), Some(PaymentDirection::In)),
        (EntryKind::Split { new: 2, old: 1 }, None),
    ];
    for (kind, expected) in cases {
        assert_eq!(PaymentDirection::of(&kind), expected, "{kind:?}");
    }
    assert!(PaymentDirection::Out.fits(-1) && !PaymentDirection::Out.fits(1));
    assert!(PaymentDirection::In.fits(1) && !PaymentDirection::In.fits(0));
    assert!(PaymentDirection::Either.fits(-1) && !PaymentDirection::Either.fits(0));
}

#[test]
fn purpose_words_ignore_case_umlauts_and_leading_zeros() {
    assert_eq!(words("WP-Kauf 0001234567 Ausschüttung"), ["wp", "kauf", "1234567", "ausschuettung"]);
    assert!(says_securities_trade(&words("WP-Kauf")));
    assert!(says_securities_trade(&words("Wertpapierabrechnung")));
    assert!(!says_securities_trade(&words("WP Rechnung")));
    assert!(is_dividend_word("ertragsausschuettung") && is_dividend_word("dividendengutschrift"));
    assert!(!is_dividend_word("vertrag"));
}

#[test]
fn a_linked_payment_goes_the_way_of_its_entry() {
    let (mut database, share) = setup();
    let paid = pay(&mut database, GIRO, -50_000, 10, "Rechnung");
    let received = pay(&mut database, GIRO, 52_000, 20, "Gutschrift");
    let with_kind = |kind| EntryDraft { kind, ..buy(share, 10, 0) };
    let quantity = Quantity { kind: QuantityKind::Units, value: Decimal::from_integer(1).unwrap() };
    let cases = [
        (buy(share, 10, 50_000), paid, Ok(())),
        (buy(share, 10, 50_000), received, Err(DepotError::PaymentDirectionMismatch)),
        (sell(share, 20, 52_000), received, Ok(())),
        (sell(share, 20, 52_000), paid, Err(DepotError::PaymentDirectionMismatch)),
        (with_kind(EntryKind::TransferIn { quantity, cost: None }), received, Ok(())),
        (with_kind(EntryKind::TransferOut { quantity }), paid, Ok(())),
        (with_kind(EntryKind::Split { new: 2, old: 1 }), paid, Err(DepotError::PaymentDirectionMismatch)),
    ];
    for (draft, transaction, expected) in cases {
        let mut tried = database.clone();
        let draft = EntryDraft { payment: PaymentLink::Chosen(transaction), ..draft };
        let result = tried.add_security_entry(DEPOT, draft.clone()).map(|_| ());
        assert_eq!(result, expected, "{:?} paid by {transaction}", draft.kind);
    }

    // Changing an entry's kind: its payment must fit the new one.
    let entry = add(&mut database, EntryDraft { payment: PaymentLink::Chosen(paid), ..buy(share, 10, 50_000) });
    let as_sale = EntryDraft { payment: PaymentLink::Chosen(paid), ..sell(share, 10, 50_000) };
    assert_eq!(database.update_security_entry(entry, as_sale), Err(DepotError::PaymentDirectionMismatch));
    assert!(matches!(database.security_entry(entry).unwrap().kind, EntryKind::Buy(_)), "unchanged");
    assert_eq!(database.update_security_entry(entry, sell(share, 10, 50_000)), Ok(()), "without the payment");
    assert_eq!(database.set_entry_payment(entry, PaymentLink::Chosen(paid)), Err(DepotError::PaymentDirectionMismatch));
    assert_eq!(database.set_entry_payment(entry, PaymentLink::Chosen(received)), Ok(()));
}

#[test]
fn texts_of_securities_trades_are_found_for_reports_but_no_dividends() {
    let (mut database, _) = setup();
    let mut booked = |purpose: &str, booking_text: Option<&str>| {
        let id = pay(&mut database, GIRO, -10_000, 18, purpose);
        let mut tx = database.transaction(id).unwrap().clone();
        tx.booking_text = booking_text.map(str::to_string);
        tx
    };
    let trades = [
        booked("Wertpapierabrechnung Kauf LU0290358497", None),
        booked("WP-KAUF 4711", None),
        booked("DEPOT 4711", Some("WERTPAPIERE")),
    ];
    let others = [
        booked("Wertpapierabrechnung Dividende", None),
        booked("Dividende DE0005140008", Some("WERTPAPIERABRECHNUNG")),
        booked("ETF 4711", Some("WERTPAPIERERTRÄGE")),
        booked("WP Rechnung 12", None),
    ];
    let found = SecuritiesTrades::new(&database).unwrap();
    assert!(trades.iter().all(|tx| found.depots_of(tx) == Some(vec![DEPOT])));
    for tx in &others {
        assert_eq!(found.depots_of(tx), None, "{tx:?}");
    }
    assert!(SecuritiesTrades::new(&Database::empty()).is_none(), "only with a securities account");

    // Not this depot's: paid from an account it isn't paid from, or the
    // user said so.
    let elsewhere = Transaction { account_id: SAVINGS, ..trades[0].clone() };
    assert_eq!(found.depots_of(&elsewhere), Some(Vec::new()));
    database.reject_depot_payment(DEPOT, trades[0].id).unwrap();
    assert_eq!(SecuritiesTrades::new(&database).unwrap().depots_of(&trades[0]), Some(Vec::new()));
}
