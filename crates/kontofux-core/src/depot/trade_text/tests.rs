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

// Realistic bank texts, German and English: those that are trades, and
// those that must stay what they are.

use super::*;
use crate::{Currency, Date, Money};

const GIRO: u64 = 1;
const DEPOT: u64 = 2;
const OTHER: u64 = 3;
/// The depot bank's BIC.
const BROKER_BIC: &str = "COBADEFFXXX";

fn database() -> Database {
    let mut database = Database::empty();
    assert_eq!(database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR)), GIRO);
    assert_eq!(database.add_account("Broker", "Depot".into(), AccountType::Depot, Money::zero(Currency::EUR)), DEPOT);
    assert_eq!(database.add_account("Bank", "Other".into(), AccountType::Checking, Money::zero(Currency::EUR)), OTHER);
    let depot = database.account_mut(DEPOT).unwrap();
    depot.bic = Some(BROKER_BIC.into());
    depot.account_number = Some("0001234567".into());
    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();
    database
}

fn tx(counterparty: &str, purpose: &str, booking_text: Option<&str>, minor: i64) -> Transaction {
    Transaction {
        id: 1,
        account_id: GIRO,
        counterparty: counterparty.into(),
        purpose: purpose.into(),
        booking_text: booking_text.map(str::to_string),
        amount: Money::from_minor(minor, Currency::EUR),
        booking_date: Date::new(2026, 2, 3).unwrap(),
        ..Transaction::default()
    }
}

/// Counterparty, purpose, booking text, amount; whether it is a trade and
/// a sale.
type Case = (&'static str, &'static str, Option<&'static str>, i64, Option<bool>);

#[test]
fn trades_are_recognised_by_strong_evidence_only() {
    let database = database();
    let found = SecuritiesTrades::new(&database).unwrap();
    let cases: &[Case] = &[
        // Trades.
        ("Depotbank", "Wertpapierabrechnung Kauf LU0290358497", None, -50_000, Some(false)),
        ("Depotbank", "Wertpapierabrechnung Kauf DWS Top Dividende LD", None, -50_000, Some(false)),
        ("Depotbank", "Wertpapierabrechnung Verkauf DWS Top Dividende LD", None, 1_500_000, Some(true)),
        ("Depotbank", "WP-Verkauf SPDR S&P US Dividend Aristocrats IE00B6YX5D40", None, 90_000, Some(true)),
        ("Comdirect", "Sparplanausführung iShares Core MSCI World", None, -10_000, Some(false)),
        ("Depotbank", "Kauf IE00B4L5Y983 iShares", None, -10_000, Some(false)),
        ("Depotbank", "WP Kauf WKN A0RPWH", None, -10_000, Some(false)),
        ("Depotbank", "Depot 0001234567 Order 4711", Some("WERTPAPIERE"), -10_000, Some(false)),
        ("Broker", "Purchase of securities", None, -10_000, Some(false)),
        ("Broker", "Securities trade BUY Apple Inc.", None, -10_000, Some(false)),
        ("Broker", "Savings plan execution", None, -10_000, Some(false)),
        ("Broker", "Sale of securities", None, 20_000, Some(true)),
        // Utilities, shops, people, books: visible spending.
        ("Stadtwerke Musterstadt", "WP Abrechnung 2026 Strom", None, -12_000, None),
        ("Heizung Meier", "WP Kauf Anzahlung Wärmepumpe", None, -900_000, None),
        ("Lena Schmidt", "Sparplan Führerschein", None, -5_000, None),
        ("Thalia", "Wertpapieranalyse Fachbuch", None, -3_999, None),
        ("Effekten Spiel GmbH", "Effekten", None, -2_000, None),
        ("Depotbank", "WP-Kauf SPDR S&P US Dividend Aristocrats", None, -10_000, None),
        // Fees, interest, taxes, loans, dividends: what they are.
        ("Depotbank", "Sollzinsen Wertpapierkredit", None, -4_000, None),
        ("Depotbank", "Depotentgelt Wertpapierdepot", None, -1_500, None),
        ("Depotbank", "Wertpapiergebühren Kauf", None, -900, None),
        ("Depotbank", "Vorabpauschale Wertpapiere Steuer", None, -1_200, None),
        ("Depotbank", "Kapitalertragsteuer Wertpapierverkauf", None, -3_000, None),
        ("Depotbank", "Wertpapiere Zinszahlung Bundesanleihe", None, 3_000, None),
        ("Depotbank", "Dividende DE0005140008", Some("WERTPAPIERABRECHNUNG"), 4_000, None),
        ("Depotbank", "Ertragsausschüttung IE00B4L5Y983", None, 2_000, None),
        ("Broker", "Custody fee securities account", None, -500, None),
        ("Broker", "Interest on securities loan", None, -500, None),
    ];
    for &(counterparty, purpose, booking_text, minor, expected) in cases {
        let tx = tx(counterparty, purpose, booking_text, minor);
        let trade = found.trade(&tx);
        assert_eq!(trade.as_ref().map(|trade| trade.sale), expected, "{purpose}");
        if let Some(trade) = trade {
            assert_eq!(trade.depots, [DEPOT], "{purpose}");
        }
    }
}

#[test]
fn the_depots_bank_as_counterparty_identifies_a_short_text() {
    let database = database();
    let found = SecuritiesTrades::new(&database).unwrap();
    let plain = tx("Depotbank", "WP Kauf 4711", None, -10_000);
    assert_eq!(found.trade(&plain), None);
    let from_the_bank = Transaction { counterparty_bic: Some(BROKER_BIC.into()), ..plain };
    assert_eq!(found.trade(&from_the_bank), Some(TradeText { depots: vec![DEPOT], sale: false }));
}

#[test]
fn which_depot_a_trade_may_be_with_and_what_the_user_rejected() {
    let mut database = database();
    let trade = tx("Depotbank", "Wertpapierkauf", None, -10_000);
    let found = SecuritiesTrades::new(&database).unwrap();
    assert_eq!(found.trade(&trade).unwrap().depots, [DEPOT]);
    // Paid from an account the depot isn't paid from: another depot's.
    let elsewhere = Transaction { account_id: OTHER, ..trade.clone() };
    assert_eq!(found.trade(&elsewhere).unwrap().depots, Vec::<u64>::new());
    assert!(SecuritiesTrades::new(&Database::empty()).is_none(), "only with a securities account");

    let id = database.add_transaction(GIRO, trade).unwrap();
    database.reject_depot_payment(DEPOT, id).unwrap();
    let rejected = database.transaction(id).unwrap().clone();
    assert_eq!(SecuritiesTrades::new(&database).unwrap().trade(&rejected), None, "the user said it isn't");
}
