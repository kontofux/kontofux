/* depots.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A depot through the backend, the way the app syncs it: listed as a
//! depot, its services reported, its holdings (MT 535) and movements
//! (MT 536) read in the sync's dialog and mapped exactly, against the
//! library's mock bank (never the network, never a real bank).

mod support;

use kontofux_banking::types::{
    AccountData, AccountFetch, AccountRef, DateRange, FetchRequest, MovementDirection, MovementIndicator,
    RemoteAccount, RemoteHoldings, RemotePosition,
};
use kontofux_banking::{BankBackend, BankError, SetupRequest, SetupResponse, Validate};
use kontofux_fints_testkit::bank::{MockDepot, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{
    AccountType, Availability, Currency, Date, Decimal, Isin, Money, PriceUnit, QuantityKind, SecurityPrice, Wkn,
};

use crate::support::app::{answers, connection, App};

/// The depot's account: national number `9900000001` at the test bank.
const DEPOT_IBAN: &str = "DE97000000009900000001";
const DEPOT_NUMBER: &str = "9900000001";

/// The first message of an MT 535: a share with the bank's details and a
/// fund valued in euro and in dollars; page `page` ("1/MORE", "1/ONLY").
fn shares_and_fund(page: &str, total: &str) -> String {
    format!(
        "\r\n:16R:GENL\r\n:28E:{page}\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n:98C::STAT//20261203173000\r\n\
:22F::STTY//CUST\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN DE0005140008\r\n/DE/514000\r\nBeispiel AG Namensaktien\r\n\
:90B::MRKT//ACTU/EUR123,45\r\n:98A::PRIC//20261202\r\n:93B::AGGR//UNIT/25,5\r\n\
:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/25,5\r\n:16S:SUBBAL\r\n:19A::HOLD//EUR3147,98\r\n\
:70E::HOLD//1STK+111+00081+DE+20250115\r\n2101,2+EUR\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:/DE/A0RPWH\r\nBeispiel Weltfonds\r\n:90B::INDC//ACTU/USD45,6789\r\n\
:93B::AGGR//UNIT/12,345\r\n:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/12,345\r\n:16S:SUBBAL\r\n\
:19A::HOLD//EUR531,47\r\n:19A::HOLD//USD563,91\r\n:92B::EXCH//USD/EUR/0,94248\r\n:16S:FIN\r\n\
{total}-"
    )
}

/// The second message: a bond held as a nominal amount at a percent price.
fn bond(page: &str, total: &str) -> String {
    format!(
        "\r\n:16R:GENL\r\n:28E:{page}\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n:98A::STAT//20261203\r\n\
:22F::STTY//CUST\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nBeispiel Finance 4,25% 2024(2031)\r\n:90A::MRKT//PRCT/101,375\r\n\
:93B::AGGR//FAMT/5000,\r\n:16R:SUBBAL\r\n:93C::TAVI//FAMT/AVAI/5000,\r\n:16S:SUBBAL\r\n\
:19A::HOLD//EUR5068,75\r\n:70E::HOLD//1EUR+141+00024+DE+20240301+20310301\r\n299,5++4,25\r\n:16S:FIN\r\n\
{total}-"
    )
}

fn total(value: &str) -> String {
    format!(":16R:ADDINFO\r\n:19A::HOLP//EUR{value}\r\n:16S:ADDINFO\r\n")
}

/// `document` cut by the bank into three pages, the first cut inside a
/// field.
fn pages(document: &str) -> Vec<Vec<u8>> {
    let bytes = document.as_bytes();
    let (first, rest) = bytes.split_at(100);
    let (second, third) = rest.split_at(400);
    vec![first.to_vec(), second.to_vec(), third.to_vec()]
}

/// Holdings over two messages and three pages, each message with its
/// total (`totals`) or without.
fn holdings_pages(totals: bool) -> Vec<Vec<u8>> {
    let (first, second) = if totals { (total("3679,45"), total("5068,75")) } else { (String::new(), String::new()) };
    pages(&(shares_and_fund("1/MORE", &first) + &bond("2/LAST", &second)))
}

/// An MT 536 of November: a purchase, a sale the bank reversed, a bond
/// received in a corporate action.
const MOVEMENTS: &str = "\r\n:16R:GENL\r\n:28E:1/ONLY\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n\
:69A::STAT//20261101/20261130\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN DE0005140008\r\n/DE/514000\r\nBeispiel AG Namensaktien\r\n:90B::MRKT//ACTU/EUR120,\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//UNIT/15,5\r\n\
:19A::PSTA//NEUR1860,\r\n:22F::TRAN//SETT\r\n:22H::REDE//RECE\r\n:22H::PAYM//FREE\r\n\
:98C::ESET//20261110091512\r\n:98A::SETT//20261112\r\n:70E::TRDE//Kauf ueber XETRA\r\nOrdernummer 4711\r\n\
:16S:TRANSDET\r\n:16S:TRAN\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//UNIT/2,\r\n\
:19A::PSTA//EUR250,\r\n:22F::TRAN//SETT\r\n:22H::REDE//DELI\r\n:22H::PAYM//FREE\r\n:98A::ESET//20261120\r\n\
:98A::SETT//20261124\r\n:25D::MOVE//REVE\r\n:16S:TRANSDET\r\n:16S:TRAN\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nBeispiel Finance 4,25% 2024(2031)\r\n:90A::MRKT//PRCT/101,\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//FAMT/2000,\r\n\
:19A::PSTA//NEUR2020,\r\n:22F::TRAN//CORP\r\n:22H::REDE//RECE\r\n:22H::PAYM//FREE\r\n:98A::ESET//20261116\r\n\
:16S:TRANSDET\r\n:16S:TRAN\r\n:16S:FIN\r\n-";

fn depot(holdings: Vec<Vec<u8>>) -> MockDepot {
    MockDepot::new(fixtures::iban(DEPOT_IBAN)).holdings(holdings).transactions(vec![MOVEMENTS.as_bytes().to_vec()])
}

fn with_depot() -> Scenario {
    Scenario::new().depot(depot(holdings_pages(false)))
}

fn day(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn decimal(mantissa: i64, scale: u8) -> Decimal {
    Decimal::new(mantissa, scale).unwrap()
}

fn money(minor: i64, currency: &str) -> Money {
    Money::from_minor(minor, Currency::new(currency).unwrap())
}

fn per_unit(mantissa: i64, scale: u8, currency: &str) -> SecurityPrice {
    SecurityPrice { value: decimal(mantissa, scale), unit: PriceUnit::PerUnit(Currency::new(currency).unwrap()) }
}

fn percent(mantissa: i64, scale: u8) -> SecurityPrice {
    SecurityPrice { value: decimal(mantissa, scale), unit: PriceUnit::PercentOfFace }
}

/// The login's accounts, as the setup lists them.
fn accounts(app: &mut App) -> Vec<RemoteAccount> {
    let request = SetupRequest::RefreshAccounts { connection: connection() };
    let response = app.run(|script| answers(script, &[fixtures::PIN]), |backend, op| backend.setup(op, &request));
    match response {
        Ok(SetupResponse::Accounts(accounts)) => accounts,
        other => panic!("not accounts: {other:?}"),
    }
}

fn depot_account(app: &mut App) -> RemoteAccount {
    let accounts = accounts(app);
    accounts.into_iter().find(|account| account.reference.account_number.as_deref() == Some(DEPOT_NUMBER)).unwrap()
}

/// November, as the movements are asked for.
fn november() -> DateRange {
    DateRange { from: day(2026, 11, 1), to: Some(day(2026, 11, 30)) }
}

fn depot_fetch(account: &AccountRef, holdings: bool, movements: Option<DateRange>) -> AccountFetch {
    AccountFetch { account: account.clone(), balances: false, transactions: None, holdings, depot_movements: movements }
}

/// Fetches `fetch`, answering the PIN and a TAN for each page a bank that
/// wants one may send.
fn fetch(app: &mut App, fetch: Vec<AccountFetch>) -> Vec<Result<AccountData, BankError>> {
    let request = FetchRequest { accounts: fetch };
    let results = app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN, fixtures::TAN, fixtures::TAN, fixtures::TAN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request),
    );
    let results = results.unwrap();
    for result in &results {
        assert!(result.validate().is_ok(), "what the backend sends is valid: {result:?}");
    }
    results.into_iter().map(|result| result.outcome).collect()
}

fn holdings_of(app: &mut App) -> RemoteHoldings {
    let depot = depot_account(app);
    let results = fetch(app, vec![depot_fetch(&depot.reference, true, None)]);
    results.into_iter().next().unwrap().unwrap().holdings.expect("holdings")
}

fn position<'a>(holdings: &'a RemoteHoldings, name: &str) -> &'a RemotePosition {
    holdings.positions.iter().find(|position| position.security.name.contains(name)).unwrap()
}

#[test]
fn a_depot_is_listed_as_one_with_its_services() {
    let mut app = App::new(with_depot());

    let accounts = accounts(&mut app);

    let depot = accounts.iter().find(|a| a.reference.account_number.as_deref() == Some(DEPOT_NUMBER)).unwrap();
    assert_eq!(depot.account_type, Some(AccountType::Depot));
    let checking = accounts.iter().find(|a| a.reference.iban.as_deref() == Some(fixtures::IBAN)).unwrap();
    assert_eq!(checking.account_type, None, "not a depot");
    let report = app.report.clone().expect("a login report");
    let services = |reference: &AccountRef| {
        report.accounts.iter().find(|entry| entry.account == *reference).expect("reported").services
    };
    let depot_services = services(&depot.reference);
    assert_eq!(
        (depot_services.holdings, depot_services.depot_movements),
        (Availability::Offered, Availability::Offered)
    );
    assert!(!depot_services.holdings_tan_required);
    let checking_services = services(&checking.reference);
    assert_eq!(checking_services.holdings, Availability::NotOffered);
    assert_eq!(checking_services.depot_movements, Availability::NotOffered);
}

#[test]
fn holdings_that_need_a_tan_are_reported_so() {
    let mut app = App::new(with_depot().sca(Transaction::DepotStatement, Sca::Required));
    let depot = depot_account(&mut app);

    let services = app.report.clone().unwrap().accounts.into_iter().find(|e| e.account == depot.reference).unwrap();
    assert!(services.services.holdings_tan_required);
    let holdings = holdings_of(&mut app);
    assert_eq!(holdings.positions.len(), 3, "read after the TAN");
}

#[test]
fn holdings_over_pages_are_read_exactly() {
    let mut app = App::new(with_depot());

    let holdings = holdings_of(&mut app);

    assert_eq!((holdings.as_of, holdings.as_of_minutes), (Some(day(2026, 12, 3)), Some(17 * 60 + 30)));
    assert!(!holdings.incomplete && holdings.skipped == 0, "{holdings:?}");
    assert_eq!(holdings.total_value, None, "one message has no total");
    let share = position(&holdings, "Beispiel AG");
    assert_eq!(share.security.isin, Some(Isin::new("DE0005140008").unwrap()));
    assert_eq!(share.security.wkn, Some(Wkn::new("514000").unwrap()));
    assert_eq!(share.security.name, "Beispiel AG Namensaktien");
    assert_eq!(share.security.type_code.as_deref(), Some("111"), "the bank's code, as it is");
    assert_eq!(share.quantity.kind, QuantityKind::Units);
    assert_eq!((share.quantity.value.mantissa(), share.quantity.value.scale()), (255, 1), "lossless");
    assert_eq!(share.price, Some(per_unit(12_345, 2, "EUR")));
    assert_eq!(share.price_date, Some(day(2026, 12, 2)));
    assert_eq!(share.market_values, [money(314_798, "EUR")]);
    assert_eq!(share.cost_price, Some(per_unit(1_012, 1, "EUR")));
    assert_eq!(share.purchase_date, Some(day(2025, 1, 15)));
}

#[test]
fn a_foreign_currency_value_and_a_nominal_amount_keep_their_currencies() {
    let mut app = App::new(with_depot());

    let holdings = holdings_of(&mut app);

    let fund = position(&holdings, "Weltfonds");
    assert_eq!((fund.security.isin.as_ref(), fund.security.wkn.as_ref()), (None, Some(&Wkn::new("A0RPWH").unwrap())));
    assert_eq!(fund.price, Some(per_unit(456_789, 4, "USD")));
    assert_eq!(fund.market_values, [money(53_147, "EUR"), money(56_391, "USD")]);
    let bond = position(&holdings, "Finance");
    assert_eq!(bond.quantity.kind, QuantityKind::FaceAmount(Currency::EUR));
    assert_eq!(bond.quantity.value, decimal(5_000, 0));
    assert_eq!(bond.price, Some(percent(101_375, 3)));
    assert_eq!(bond.cost_price, Some(percent(995, 1)), "a percent price has no currency");
    assert_eq!(bond.purchase_date, Some(day(2024, 3, 1)));
}

#[test]
fn the_total_is_the_sum_of_the_messages_totals() {
    let mut app = App::new(Scenario::new().depot(depot(holdings_pages(true))));

    let holdings = holdings_of(&mut app);

    assert_eq!(holdings.total_value, Some(money(874_820, "EUR")));
}

#[test]
fn a_position_that_cant_be_read_makes_the_holdings_incomplete() {
    // A quantity that is no number.
    let broken = shares_and_fund("1/ONLY", "").replace(":93B::AGGR//UNIT/25,5", ":93B::AGGR//UNIT/X");
    let mut app = App::new(Scenario::new().depot(depot(pages(&broken))));

    let holdings = holdings_of(&mut app);

    assert!(holdings.incomplete, "never passed off as complete");
    assert!(holdings.skipped >= 1, "{holdings:?}");
    assert_eq!(holdings.positions.len(), 1, "the fund is kept");
}

#[test]
fn movements_are_read_with_their_reversal_in_the_same_dialog_as_the_holdings() {
    let mut app = App::new(with_depot());
    let depot = depot_account(&mut app);
    let dialogs = |app: &App| app.mock.ledger().messages().iter().filter(|message| message.contains("HKIDN")).count();
    let before = dialogs(&app);

    let results = fetch(&mut app, vec![depot_fetch(&depot.reference, true, Some(november()))]);

    assert_eq!(dialogs(&app) - before, 1, "one dialog");
    let data = results[0].as_ref().unwrap();
    assert!(data.holdings.is_some());
    let movements = data.depot_movements.as_ref().unwrap();
    assert_eq!(movements.read_range, november());
    assert!(!movements.incomplete && movements.skipped == 0, "{movements:?}");
    let [purchase, reversed, received] = movements.entries.as_slice() else { panic!("three movements") };
    assert_eq!((purchase.direction, purchase.indicator), (MovementDirection::Receipt, MovementIndicator::Settlement));
    assert_eq!(purchase.quantity.value, decimal(155, 1));
    assert_eq!(purchase.settlement, Some(money(-186_000, "EUR")), "signed as the bank wrote it");
    assert_eq!(purchase.price, Some(per_unit(120, 0, "EUR")), "the price of its security");
    assert_eq!((purchase.trade_date, purchase.settlement_date), (Some(day(2026, 11, 10)), Some(day(2026, 11, 12))));
    assert_eq!(purchase.narrative, "Kauf ueber XETRA\nOrdernummer 4711");
    assert!(!purchase.reversal);
    assert_eq!(reversed.direction, MovementDirection::Delivery);
    assert!(reversed.reversal);
    assert_eq!(received.indicator, MovementIndicator::CorporateAction);
    assert_eq!(received.quantity.kind, QuantityKind::FaceAmount(Currency::EUR), "as the holdings have it");
    assert_eq!(received.price, Some(percent(101, 0)));
    assert_eq!(received.settlement_date, None);
}

#[test]
fn movements_alone_take_a_nominal_amounts_currency_from_its_settlement() {
    let mut app = App::new(with_depot());
    let depot = depot_account(&mut app);

    let results = fetch(&mut app, vec![depot_fetch(&depot.reference, false, Some(november()))]);

    let data = results[0].as_ref().unwrap();
    assert!(data.holdings.is_none(), "not asked for");
    let movements = data.depot_movements.as_ref().unwrap();
    assert_eq!(movements.entries[2].quantity.kind, QuantityKind::FaceAmount(Currency::EUR));
}

#[test]
fn movements_the_bank_doesnt_offer_are_none_and_not_asked_for() {
    let mut app = App::new(with_depot().not_offered(Transaction::DepotTransactions));
    let depot = depot_account(&mut app);

    let results = fetch(&mut app, vec![depot_fetch(&depot.reference, true, Some(november()))]);

    let data = results[0].as_ref().unwrap();
    assert!(data.depot_movements.is_none());
    assert!(data.holdings.is_some(), "the rest is read");
    assert_eq!(app.mock.ledger().messages().iter().filter(|message| message.contains("HKWDU")).count(), 0);
}

#[test]
fn an_account_that_is_no_depot_has_no_holdings() {
    let mut app = App::new(with_depot());
    let accounts = accounts(&mut app);
    let checking = accounts.iter().find(|a| a.reference.iban.as_deref() == Some(fixtures::IBAN)).unwrap();

    let results = fetch(&mut app, vec![depot_fetch(&checking.reference, true, Some(november()))]);

    let data = results[0].as_ref().unwrap();
    assert!(data.holdings.is_none() && data.depot_movements.is_none(), "{data:?}");
    let sent = app.mock.ledger().messages().iter().filter(|m| m.contains("HKWPD") || m.contains("HKWDU")).count();
    assert_eq!(sent, 0, "nothing asked for that the bank doesn't offer");
}
