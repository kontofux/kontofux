/* demo_data/depot_statement.rs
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

// The demo depot's newest statement, as a bank sends one: with the value of
// the fund in another currency, a blocked part of the share, and a bond
// received in an exchange, with its accrued interest and terms. All made up.

use super::bank_details::{amount, at, record};
use super::{units, DEPOT, ETF_ISIN, STOCK_ISIN};
use crate::depot::merge::{
    MovementDirection, MovementIndicator, SyncHoldings, SyncMovement, SyncPosition, SyncSecurity,
};
use crate::depot::SnapshotPosition;
use crate::extras::{keys, ExtrasBuilder};
use crate::{
    BankExtras, Currency, Database, Date, Decimal, DecimalError, Isin, Money, PriceUnit, Quantity, QuantityKind,
    SecurityPrice,
};

const BOND_ISIN: &str = "QZ000DEMO049";
const BOND_FACE: i64 = 2_000;
/// What the bond is worth at 98.40 %, and the interest accrued on it: 117
/// days at 3.25 %.
const BOND_VALUE: i64 = 196_800;
const BOND_INTEREST: i64 = 2_084;
const BOND_DAYS: i64 = 117;

fn said(set: impl FnOnce(&mut ExtrasBuilder)) -> BankExtras {
    let mut extras = BankExtras::builder();
    set(&mut extras);
    extras.build()
}

fn bond(today: Date, extras: BankExtras) -> Option<SyncSecurity> {
    let name = format!("Demo Republic 3.25% Bond {}", today.year() + 5);
    Some(SyncSecurity { isin: Some(Isin::new(BOND_ISIN).ok()?), wkn: None, name, type_code: None, extras })
}

fn bond_quantity() -> Result<Quantity, DecimalError> {
    Ok(Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: Decimal::from_integer(BOND_FACE)? })
}

fn percent(hundredths: i64) -> Result<SecurityPrice, DecimalError> {
    Ok(SecurityPrice { value: Decimal::new(hundredths, 2)?, unit: PriceUnit::PercentOfFace })
}

/// Records what the demo depot holds on `today` as its bank's statement,
/// with the prices of its snapshot of that day, and the bond.
pub(super) fn seed(database: &mut Database, today: Date) -> Result<(), DecimalError> {
    let Some(bond_security) = bond(today, BankExtras::default()) else { return Ok(()) };
    let exchange = SyncMovement {
        security: bond_security,
        direction: MovementDirection::Receipt,
        indicator: MovementIndicator::CorporateAction,
        quantity: bond_quantity()?,
        settlement: None,
        price: Some(percent(9_840)?),
        trade_date: Some(today),
        settlement_date: Some(today),
        reversal: false,
        narrative: "Umtausch Demo Republic".into(),
        extras: said(|extras| _ = extras.put(keys::TRADED_AT, at(today, 9, 30))),
    };
    database.merge_security_movements(DEPOT, &[exchange]);

    let newest = database.depot_snapshots(DEPOT).last().map(|snapshot| snapshot.positions.clone());
    let mut positions: Vec<SyncPosition> = newest
        .unwrap_or_default()
        .iter()
        .filter(|position| position.quantity.value.is_positive() && position.value.is_some())
        .filter_map(|position| listed(database, position, today))
        .collect();
    positions.extend(bond_position(today)?);
    let holdings = SyncHoldings {
        as_of: Some(today),
        as_of_minutes: Some(17 * 60 + 30),
        total_value: None,
        positions,
        complete: true,
        extras: said(|extras| _ = extras.text(keys::STATEMENT_NUMBER, "12").put(keys::PREPARED_AT, at(today, 18, 0))),
    };
    database.record_bank_holdings(DEPOT, holdings, today);
    Ok(())
}

/// `position` as the bank lists it.
fn listed(database: &Database, position: &SnapshotPosition, today: Date) -> Option<SyncPosition> {
    let security = database.security(position.security_id)?;
    let isin = security.isin.clone()?;
    let value = position.value?;
    let mut market_values = vec![value];
    let mut extras = BankExtras::builder();
    let mut terms = BankExtras::builder();
    extras.put(keys::PRICE_SOURCE, 1).text(keys::PRICE_MARKET, "XETR").put(keys::PRICE_QUOTED_AT, at(today, 17, 30));
    terms.text(keys::ISSUER_COUNTRY, "DE");
    if isin.as_str() == ETF_ISIN {
        // 1 EUR is 1.0850 USD.
        market_values.push(Money::from_minor(value.minor() * 10_850 / 10_000, Currency::new("USD").ok()?));
        extras
            .put(keys::EXCHANGE_RATE, Decimal::new(10_850, 4).ok())
            .put(keys::EXCHANGE_FROM, Currency::EUR)
            .put(keys::EXCHANGE_TO, Currency::new("USD").ok())
            .text(keys::PRICE_MARKET, "XFRA");
        terms.text(keys::ISSUER_COUNTRY, "IE");
    } else if isin.as_str() == STOCK_ISIN {
        let blocked = units(2, 0).ok()?;
        let rest = Quantity { value: position.quantity.value.checked_sub(blocked.value).ok()?, ..blocked };
        let part = |kind: i64, quantity: &Quantity, until: Option<Date>| {
            record(|part| {
                part.put(keys::SUB_BALANCE_KIND, kind)
                    .mark(keys::AVAILABLE, until.is_none())
                    .quantity(quantity)
                    .put(keys::CUSTODY, 1)
                    .text(keys::LOCATION, "Clearstream Frankfurt")
                    .text(keys::COUNTRY, "DE")
                    .put(keys::BLOCKED_UNTIL, until)
                    .text(keys::NOTES, until.map(|_| "Hauptversammlung"));
            })
        };
        let parts = [part(13, &rest, None), part(1, &blocked, Some(today.add_days(21)))];
        extras.records(keys::SUB_BALANCES, parts.into_iter().flatten().collect());
    }
    Some(SyncPosition {
        security: SyncSecurity {
            isin: Some(isin),
            wkn: None,
            name: security.name.clone(),
            type_code: None,
            extras: terms.build(),
        },
        quantity: position.quantity,
        price: position.price,
        price_date: None,
        market_values,
        cost_price: None,
        purchase_date: None,
        extras: extras.build(),
    })
}

fn bond_position(today: Date) -> Result<Option<SyncPosition>, DecimalError> {
    let terms = said(|extras| {
        extras
            .put(keys::MATURITY, Date::new(today.year() + 5, 3, 1))
            .put(keys::INTEREST_RATE, Decimal::new(325, 2).ok())
            .text(keys::ISSUER_COUNTRY, "QZ");
    });
    let interest = record(|interest| _ = interest.put(keys::AMOUNT, amount(BOND_INTEREST, "EUR")));
    let extras = said(|extras| {
        extras
            .put(keys::ACCRUED_DAYS, BOND_DAYS)
            .records(keys::ACCRUED_INTEREST, interest.into_iter().collect())
            .put(keys::PRICE_KIND, 2)
            .put(keys::PRICE_SOURCE, 3);
    });
    let (quantity, price) = (bond_quantity()?, percent(9_840)?);
    Ok(bond(today, terms).map(|security| SyncPosition {
        security,
        quantity,
        price: Some(price),
        price_date: Some(today.add_days(-1)),
        market_values: vec![Money::from_minor(BOND_VALUE, Currency::EUR)],
        cost_price: Some(price),
        purchase_date: None,
        extras,
    }))
}
