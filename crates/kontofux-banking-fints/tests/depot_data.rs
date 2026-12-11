/* tests/depot_data.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Kontofux asks for no TAN only for a depot's movements.

mod support;

use kontofux_fints_testkit::bank::{MockDepot, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::Availability;

use crate::support::app::App;
use crate::support::depot::{
    depot_account, depot_fetch, detailed_holdings, fetch, fetch_without_tan, november, DEPOT_IBAN, SALES,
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
