/* tests/depot_data.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says in a depot's statements beyond the app's holdings and
//! movements, read from the library's mock bank; and that Kontofux asks for
//! no TAN only for movements.

mod support;

use kontofux_banking::types::{AccountData, RemoteDepotMovements, RemoteHoldings, RemotePosition};
use kontofux_fints_testkit::bank::{MockDepot, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, ExactAmount, Key, Moment, Record, TimeOfDay};
use kontofux_model::{Availability, BankExtras, Currency, Date, Decimal};

use crate::support::app::App;
use crate::support::depot::{
    bond, depot_account, depot_fetch, detailed_holdings, fetch, fetch_without_tan, november, shares_and_fund, total,
    DEPOT_IBAN, MOVEMENTS, SALES,
};

fn app(holdings: &str, movements: &str) -> App {
    App::new(scenario(holdings, movements))
}

fn scenario(holdings: &str, movements: &str) -> Scenario {
    let depot = MockDepot::new(fixtures::iban(DEPOT_IBAN))
        .holdings(vec![holdings.as_bytes().to_vec()])
        .transactions(vec![movements.as_bytes().to_vec()]);
    Scenario::new().depot(depot)
}

fn read(app: &mut App) -> AccountData {
    let depot = depot_account(app);
    let wanted = depot_fetch(&depot.reference, true, Some(november()));
    fetch(app, vec![wanted]).remove(0).unwrap()
}

fn holdings() -> RemoteHoldings {
    read(&mut app(&detailed_holdings(), SALES)).holdings.unwrap()
}

fn movements() -> RemoteDepotMovements {
    read(&mut app(&detailed_holdings(), SALES)).depot_movements.unwrap()
}

fn position<'a>(holdings: &'a RemoteHoldings, name: &str) -> &'a RemotePosition {
    holdings.positions.iter().find(|position| position.security.name.contains(name)).unwrap()
}

fn amount(value: &str, currency: &str) -> Option<ExactAmount> {
    Some(ExactAmount { value: value.parse().unwrap(), currency: Currency::new(currency).unwrap() })
}

fn number(value: &str) -> Option<Decimal> {
    Some(value.parse().unwrap())
}

fn at(month: u32, day: u32, time: Option<(u32, u32, u32)>) -> Option<Moment> {
    let time = time.map(|(hour, minute, second)| TimeOfDay::new((hour * 60 + minute) * 60 + second, None).unwrap());
    Some(Moment { date: Date::new(2026, month, day).unwrap(), time })
}

fn amounts(extras: &BankExtras, key: Key<[Record]>) -> Vec<Option<ExactAmount>> {
    extras.records(key).iter().map(|record| record.get(keys::AMOUNT)).collect()
}

#[test]
fn a_position_keeps_how_and_where_its_parts_are_held() {
    let holdings = holdings();
    let share = position(&holdings, "Beispiel AG");

    let [available, blocked] = share.extras.records(keys::SUB_BALANCES) else { panic!("{share:?}") };
    assert!(available.has(keys::AVAILABLE) && !blocked.has(keys::AVAILABLE));
    assert_eq!((available.get(keys::SUB_BALANCE_KIND), available.get(keys::UNITS)), (Some(13), number("20.5")));
    assert_eq!((blocked.get(keys::SUB_BALANCE_KIND), blocked.get(keys::UNITS)), (Some(1), number("5")));
    assert_eq!((blocked.text(keys::COUNTRY), blocked.text(keys::DEPOT_KEY)), (Some("DE"), Some("DK-0002")));
    assert_eq!((blocked.get(keys::CUSTODY), blocked.text(keys::LOCATION)), (Some(1), Some("Clearstream Frankfurt")));
    assert_eq!(blocked.get(keys::BLOCKED_UNTIL), Date::new(2027, 6, 30));
    assert_eq!(blocked.text(keys::NOTES), Some("Verpfaendet fuer Darlehen\nbis zur Rueckzahlung"));

    let extras = &share.extras;
    assert_eq!((extras.get(keys::PRICE_KIND), extras.get(keys::PRICE_SOURCE)), (Some(2), Some(1)));
    assert_eq!(extras.text(keys::PRICE_MARKET), Some("XETR"));
    assert_eq!(extras.get(keys::PRICE_QUOTED_AT), at(12, 3, Some((17, 30, 0))));
    assert!(extras.records(keys::MARKET_VALUES).is_empty(), "the field has it");
    let security = &share.security.extras;
    assert_eq!((security.text(keys::ISSUER_COUNTRY), security.text(keys::INDUSTRY)), (Some("DE"), Some("00081")));
    assert_eq!(security.text(keys::DEPOT_CURRENCY), None, "pieces, as its quantity says");
}

#[test]
fn a_bond_keeps_its_accrued_interest_and_terms() {
    let holdings = holdings();
    let bond = position(&holdings, "Finance");

    let extras = &bond.extras;
    assert_eq!(extras.get(keys::ACCRUED_DAYS), Some(117));
    assert_eq!(amounts(extras, keys::ACCRUED_INTEREST), [amount("68.12", "EUR"), amount("72.2", "USD")]);
    assert_eq!(extras.get(keys::EXCHANGE_RATE), number("0.94248"));
    assert_eq!(
        (extras.get(keys::EXCHANGE_FROM), extras.get(keys::EXCHANGE_TO)),
        (Currency::new("USD").ok(), Some(Currency::EUR))
    );
    assert_eq!(amounts(extras, keys::MARKET_VALUES), [amount("5372.875", "USD")], "no whole cents");
    assert_eq!(extras.get(keys::PRICE_KIND), None, "of the market, as usual");
    assert_eq!((extras.get(keys::PRICE_SOURCE), extras.text(keys::PRICE_MARKET)), (Some(3), Some("WMDATEN")));
    assert_eq!(extras.get(keys::PRICE_QUOTED_AT), None, "the day is in its field");
    assert!(extras.records(keys::SUB_BALANCES).is_empty(), "all of it is plainly available");
    let security = &bond.security.extras;
    assert_eq!(security.get(keys::MATURITY), Date::new(2031, 3, 1));
    assert_eq!((security.get(keys::INTEREST_RATE), security.text(keys::ISSUER_COUNTRY)), (number("4.25"), Some("LU")));
    assert!(holdings.incomplete, "a value was no whole number of cents");
}

#[test]
fn a_contract_keeps_its_terms() {
    let holdings = holdings();
    let security = &position(&holdings, "BTX Put").security.extras;
    assert_eq!(security.text(keys::DEPOT_CURRENCY), Some("KON"));
    assert_eq!((security.get(keys::CONTRACT_KIND), security.text(keys::CONTRACT_EXPIRY)), (Some(2), Some("2027-06")));
    assert_eq!((security.get(keys::CONTRACT_VERSION), security.get(keys::CONTRACT_SIZE)), (Some(2), Some(100)));
    assert_eq!(security.text(keys::CONTRACT_SYMBOL), Some("BTX"));
    assert_eq!(security.text(keys::UNDERLYING_WKN), Some("514000"));
    assert_eq!(security.text(keys::UNDERLYING_ISIN), Some("DE0005140008"));
    assert_eq!(
        (security.get(keys::STRIKE_PRICE), security.get(keys::STRIKE_CURRENCY)),
        (number("17.5"), Some(Currency::EUR))
    );
}

#[test]
fn the_statement_of_holdings_keeps_what_it_is_and_what_cant_be_counted() {
    let holdings = holdings();
    let extras = &holdings.extras;

    assert_eq!(holdings.total_value, None, "in two currencies");
    assert_eq!(amounts(extras, keys::PART_TOTALS), [amount("3147.98", "EUR"), amount("5372.87", "USD")]);
    assert_eq!(extras.text(keys::STATEMENT_NUMBER), Some("001"));
    assert_eq!(extras.get(keys::PREPARED_AT), at(12, 4, Some((12, 0, 0))));
    assert_eq!((holdings.positions.len(), holdings.skipped), (3, 1));
    let [uncounted] = extras.records(keys::UNCOUNTED_POSITIONS) else { panic!("{extras:?}") };
    assert_eq!(uncounted.text(keys::NAME), Some("Unbekannte Anleihe"));
    assert_eq!(uncounted.get(keys::FACE_VALUE), number("1000"), "of an unknown currency");
    assert_eq!((uncounted.get(keys::PRICE_PERCENT), uncounted.get(keys::PRICE_KIND)), (number("98.5"), Some(2)));
    assert_eq!(uncounted.get(keys::ACCRUED_DAYS), Some(12));
    let parts: Vec<_> = extras.nested(keys::SUB_BALANCES, 1).collect();
    assert_eq!(parts.len(), 1);
    assert_eq!((parts[0].get(keys::SUB_BALANCE_KIND), parts[0].text(keys::COUNTRY)), (Some(1), Some("CH")));
}

#[test]
fn a_plain_position_says_nothing_more() {
    let document = shares_and_fund("1/MORE", "") + &bond("2/LAST", &total("1,"));
    let holdings = read(&mut app(&document, MOVEMENTS)).holdings.unwrap();
    assert_eq!(position(&holdings, "Beispiel AG").extras, BankExtras::default());
}

#[test]
fn a_movement_keeps_its_interest_time_and_price() {
    let movements = movements();
    let [sale] = &movements.entries[..] else { panic!("{movements:?}") };
    let extras = &sale.extras;
    assert_eq!(extras.get(keys::ACCRUED_DAYS), Some(112));
    assert_eq!(amounts(extras, keys::ACCRUED_INTEREST), [amount("43.56", "EUR")]);
    assert_eq!(extras.get(keys::TRADED_AT), at(11, 19, Some((9, 15, 12))));
    assert_eq!(extras.get(keys::SETTLED_AT), None, "the day is in its field");
    assert_eq!((extras.get(keys::PRICE_KIND), extras.text(keys::PRICE_MARKET)), (Some(2), Some("XSTU")));
    assert_eq!(extras.get(keys::PRICE_QUOTED_AT), at(11, 19, None));
}

#[test]
fn the_statement_of_movements_keeps_the_balances_and_what_cant_be_counted() {
    let movements = movements();
    let [statement] = &movements.statements[..] else { panic!("{movements:?}") };
    assert_eq!(statement.day, Date::new(2026, 11, 30));
    let extras = &statement.extras;
    assert_eq!(extras.text(keys::STATEMENT_NUMBER), Some("008"));
    assert_eq!(extras.get(keys::PREPARED_AT), at(12, 1, None));
    assert_eq!((extras.get(keys::PERIOD_START), extras.get(keys::PERIOD_END)), (at(11, 1, None), at(11, 30, None)));
    let [before, after] = extras.records(keys::SECURITY_BALANCES) else { panic!("{extras:?}") };
    assert_eq!((before.get(keys::SECURITY_BALANCE_TIMING), before.get(keys::FACE_VALUE)), (Some(1), number("10000")));
    assert_eq!((after.get(keys::SECURITY_BALANCE_TIMING), after.get(keys::FACE_VALUE)), (Some(3), number("6000")));
    assert_eq!((after.text(keys::WKN), after.text(keys::NAME)), (Some("TEST09"), Some("Beispiel Energie Anleihe")));

    assert_eq!(movements.skipped, 1, "half a cent");
    let [uncounted] = extras.records(keys::UNCOUNTED_MOVEMENTS) else { panic!("{extras:?}") };
    assert_eq!(uncounted.get(keys::SETTLEMENT), amount("510.005", "EUR"));
    assert_eq!((uncounted.get(keys::DIRECTION), uncounted.get(keys::MOVEMENT_KIND)), (Some(2), Some(3)));
    assert_eq!((uncounted.get(keys::TRADED_AT), uncounted.text(keys::NOTES)), (at(11, 20, None), Some("Sicherheit")));
    assert_eq!(uncounted.get(keys::PRICE_PERCENT), number("102"));
    let interest: Vec<_> = extras.nested(keys::ACCRUED_INTEREST, 1).map(|record| record.get(keys::AMOUNT)).collect();
    assert_eq!(interest, [amount("5.4", "EUR")]);
}

/// The pages of one statement have its number; their balances belong
/// together.
#[test]
fn the_pages_of_a_statement_of_movements_are_one() {
    let pages = SALES.replace("1/ONLY", "1/MORE") + &SALES.replace("1/ONLY", "2/LAST").replace("TEST09", "TEST08");
    let movements = read(&mut app(&detailed_holdings(), &pages)).depot_movements.unwrap();
    let [statement] = &movements.statements[..] else { panic!("{movements:?}") };
    let securities = statement.extras.records(keys::SECURITY_BALANCES).iter().map(|balance| balance.text(keys::WKN));
    assert_eq!(securities.collect::<Vec<_>>(), [Some("TEST09"), Some("TEST09"), Some("TEST08"), Some("TEST08")]);
}

#[test]
fn a_sync_of_all_accounts_asks_for_no_tan_only_for_movements() {
    let mut app = App::new(scenario(&detailed_holdings(), SALES).sca(Transaction::DepotTransactions, Sca::Required));
    let depot = depot_account(&mut app);
    let services = app.report.clone().unwrap().accounts.into_iter().find(|e| e.account == depot.reference).unwrap();
    assert_eq!(services.services.depot_movements, Availability::Offered);
    assert!(!services.services.holdings_tan_required);
    let requests = |app: &App| app.mock.ledger().messages().iter().filter(|m| m.contains("HKWDU")).count();
    let wanted = || vec![depot_fetch(&depot.reference, true, Some(november()))];

    let data = fetch_without_tan(&mut app, wanted()).remove(0).unwrap();

    assert!(data.movements_need_tan && data.depot_movements.is_none());
    assert!(data.holdings.is_some(), "the holdings need none");
    assert_eq!((requests(&app), app.script.prompts().len()), (0, 1), "only the PIN was asked for");

    let data = fetch(&mut app, wanted()).remove(0).unwrap();
    assert!(data.movements_need_tan && data.depot_movements.is_some(), "on its own it is read with a TAN");
}

#[test]
fn movements_that_need_no_tan_are_read_in_a_sync_of_all_accounts() {
    let mut app = app(&detailed_holdings(), SALES);
    let depot = depot_account(&mut app);
    let wanted = vec![depot_fetch(&depot.reference, true, Some(november()))];
    let data = fetch_without_tan(&mut app, wanted).remove(0).unwrap();
    assert!(!data.movements_need_tan && data.depot_movements.is_some());
}
