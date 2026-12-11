/* mapping/securities.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A depot's statement of holdings (MT 535) and its movements (MT 536) as
//! the app's neutral holdings and movements (docs/architecture.md, "Data
//! mapping").
//!
//! - Values keep their exact value: the library's decimals are the app's
//!   (both an `i64` mantissa with 0 to 18 places), amounts go through
//!   [`money`]. A price per unit has its currency, a percent price none.
//! - A nominal amount (bonds) is held in the currency the bank names for
//!   it: for a position the "Depotwährung" of its details, else the
//!   currency of its last market value (the bank lists the security's own
//!   currency last); for a movement the currency of that security in the
//!   holdings read in the same dialog, else the currency of its settlement
//!   amount.
//! - The ISIN and the WKN are kept where they are valid; the name is the
//!   bank's description; the bank's code for the type of security is kept
//!   as it is.
//! - A position or movement that can't be represented (a value beyond the
//!   app's range, a nominal amount without a currency, a movement without a
//!   date, a security without identification or name) is left out and
//!   counted, as are those the library couldn't read. A market value that
//!   can't be represented is left out of its position, which then makes
//!   the holdings incomplete.
//! - What the bank says beyond the fields goes into the `extras` (`extras/depot.rs`),
//!   and so does what is left out: a position into those of the holdings, a
//!   movement into those of its statement.
//! - What the reader noticed about a value or an item (not a mere notice
//!   about the form) makes the result incomplete: it is never presented as
//!   all the bank holds.
//!
//! Nothing here logs: ISINs, quantities and amounts are the user's data.

use std::collections::HashMap;

use kontofux_banking::types::{
    DateRange, MovementDirection, MovementIndicator, RemoteDepotMovements, RemoteHoldings, RemotePosition,
    RemoteSecurity, RemoteSecurityMovement,
};
use kontofux_banking::validate::{
    MAX_MARKET_VALUES, MAX_NARRATIVE_LEN, MAX_SECURITY_NAME_LEN, MAX_SECURITY_TYPE_CODE_LEN,
};
use kontofux_fints_banking::securities::{
    Position, PriceValue, SecurityId, SecurityMovements, SecurityTransaction, SettlementDirection, Timestamp,
    TransactionIndicator,
};
use kontofux_fints_banking::securities::{Price, Quantity as BankQuantity, QuantityKind as BankQuantityKind};
use kontofux_fints_banking::statement::{Diagnostic, Severity};
use kontofux_fints_banking::{DepotActivity, Holdings};
use kontofux_model::{BankExtras, Currency, Isin, Money, PriceUnit, Quantity, QuantityKind, SecurityPrice, Wkn};

use super::extras::depot::{self, MovementStatements, Uncounted};
use super::transactions::bounded;
use super::{date, decimal, money, Budget};

/// "Depotwährung" of a security quoted in pieces.
pub(super) const PIECES: &str = "STK";
/// "Depotwährung" of a contract.
const CONTRACTS: &str = "KON";

/// The currencies of the nominal amounts of the securities held, by ISIN
/// and by WKN: what a movement's nominal amount is in.
#[derive(Debug, Default)]
pub struct FaceCurrencies {
    by_isin: HashMap<Isin, Currency>,
    by_wkn: HashMap<Wkn, Currency>,
}

impl FaceCurrencies {
    /// Those of `holdings`.
    pub fn of(holdings: &RemoteHoldings) -> Self {
        let mut currencies = Self::default();
        for position in &holdings.positions {
            let QuantityKind::FaceAmount(currency) = position.quantity.kind else { continue };
            if let Some(isin) = &position.security.isin {
                currencies.by_isin.insert(isin.clone(), currency);
            }
            if let Some(wkn) = &position.security.wkn {
                currencies.by_wkn.insert(wkn.clone(), currency);
            }
        }
        currencies
    }

    fn of_security(&self, security: &RemoteSecurity) -> Option<Currency> {
        let by_isin = security.isin.as_ref().and_then(|isin| self.by_isin.get(isin));
        by_isin.or_else(|| security.wkn.as_ref().and_then(|wkn| self.by_wkn.get(wkn))).copied()
    }
}

/// `read` as the app's holdings, with at most `max_positions` positions
/// (more are left out and counted); `incomplete` if the library reported
/// it so. What is said beyond the fields is kept as far as `budget` allows.
pub fn holdings(read: &Holdings, max_positions: usize, incomplete: bool, budget: &mut Budget) -> RemoteHoldings {
    let mut mapped = RemoteHoldings {
        as_of: read.as_of().and_then(|as_of| date(as_of.date())),
        as_of_minutes: read.as_of().and_then(minutes),
        total_value: read.total_value().and_then(money),
        positions: Vec::new(),
        incomplete: incomplete || noticed_a_gap(read.diagnostics()),
        skipped: 0,
        extras: BankExtras::default(),
    };
    for statement in read.statements() {
        mapped.skipped = add(mapped.skipped, statement.unreadable().len());
    }
    let mut uncounted = Uncounted::default();
    for bank in read.positions() {
        match position(bank) {
            Some((mut position, values_complete)) if mapped.positions.len() < max_positions => {
                mapped.incomplete |= !values_complete;
                budget.bound(&mut position.extras);
                budget.bound(&mut position.security.extras);
                mapped.positions.push(position);
            }
            beyond => {
                mapped.incomplete |= beyond.is_some();
                mapped.skipped = add(mapped.skipped, 1);
                uncounted.position(bank);
            }
        }
    }
    mapped.extras = depot::of_holdings(read, uncounted);
    budget.bound(&mut mapped.extras);
    mapped
}

/// `bank` as the app's position, and whether all its market values could
/// be kept; `None` if it can't be represented.
fn position(bank: &Position) -> Option<(RemotePosition, bool)> {
    let details = bank.details();
    let type_code = details.and_then(|details| details.security_type()).and_then(type_code);
    let mut security = security(bank.security(), type_code)?;
    if let Some(details) = details {
        security.extras = depot::of_security(details, bank.total());
    }
    let bank_values = bank.market_values();
    let market_values: Vec<Money> =
        bank_values.iter().take(MAX_MARKET_VALUES).filter_map(|value| money(*value)).collect();
    let values_complete = market_values.len() == bank_values.len();
    let quantity = quantity(bank.total(), face_of(bank))?;
    let cost_price = details.and_then(|details| {
        let value = decimal(details.cost_price()?)?;
        let unit = match details.cost_price_currency() {
            Some(currency) => PriceUnit::PerUnit(Currency::new(currency.as_str()).ok()?),
            None => PriceUnit::PercentOfFace,
        };
        Some(SecurityPrice { value, unit })
    });
    let position = RemotePosition {
        security,
        quantity,
        price: bank.price().and_then(price),
        price_date: bank.price().and_then(Price::quoted).and_then(|quoted| date(quoted.date())),
        market_values,
        cost_price,
        purchase_date: details.and_then(|details| details.purchase_date()).and_then(date),
        extras: depot::of_position(bank, |index, value| index < MAX_MARKET_VALUES && money(value).is_some()),
    };
    Some((position, values_complete))
}

/// The currency of the nominal amounts of the position `bank`.
pub(super) fn face_of(bank: &Position) -> Option<Currency> {
    let named = bank.details().and_then(|details| details.currency_or_kind()).and_then(face_currency);
    named.or_else(|| bank.market_values().last().and_then(|value| Currency::new(value.currency.as_str()).ok()))
}

/// The movements of `read` within `requested`, with at most
/// `max_movements` (more are left out and counted); `incomplete` if the
/// library reported them so. `faces` names the currencies of nominal
/// amounts. What is said beyond the fields is kept as far as `budget` allows.
pub fn movements(
    read: &DepotActivity,
    requested: DateRange,
    faces: &FaceCurrencies,
    max_movements: usize,
    incomplete: bool,
    budget: &mut Budget,
) -> RemoteDepotMovements {
    let mut mapped = RemoteDepotMovements {
        read_range: read_range(read, requested),
        entries: Vec::new(),
        incomplete: incomplete || noticed_a_gap(read.diagnostics()),
        skipped: 0,
        statements: Vec::new(),
    };
    let mut statements = MovementStatements::default();
    for page in read.statements() {
        mapped.skipped = add(mapped.skipped, page.unreadable().len());
        let statement = statements.of(page);
        for securities in page.securities() {
            let held_in = security(securities.security(), None).and_then(|security| faces.of_security(&security));
            statement.balances_of(securities, held_in);
            for transaction in securities.transactions() {
                match movement(securities, transaction, held_in) {
                    Some(mut movement) if mapped.entries.len() < max_movements => {
                        if !budget.ahead(&movement.extras) {
                            movement.extras = BankExtras::default();
                        }
                        mapped.entries.push(movement);
                    }
                    beyond => {
                        mapped.incomplete |= beyond.is_some();
                        mapped.skipped = add(mapped.skipped, 1);
                        statement.uncounted(securities, transaction, held_in);
                    }
                }
            }
        }
    }
    for statement in statements.into_remote() {
        if budget.statement(&statement, mapped.statements.len()) {
            mapped.statements.push(statement);
        }
    }
    mapped
}

/// `bank`, one of the movements of `securities`, as the app's movement;
/// `None` if it can't be represented. `held_in` is the currency of nominal
/// amounts of the security, where the holdings name it.
fn movement(
    securities: &SecurityMovements,
    bank: &SecurityTransaction,
    held_in: Option<Currency>,
) -> Option<RemoteSecurityMovement> {
    let security = security(securities.security(), None)?;
    let settlement = match bank.amount() {
        Some(amount) => Some(money(amount)?),
        None => None,
    };
    let face = held_in.or_else(|| settlement.map(|amount| amount.currency()));
    let trade_date = bank.trade_date().and_then(|day| date(day.date()));
    let settlement_date = bank.settlement_date().and_then(|day| date(day.date()));
    if trade_date.is_none() && settlement_date.is_none() {
        return None;
    }
    Some(RemoteSecurityMovement {
        quantity: quantity(bank.quantity(), face)?,
        direction: match bank.direction() {
            SettlementDirection::Receipt => MovementDirection::Receipt,
            SettlementDirection::Delivery => MovementDirection::Delivery,
            // A direction the library learns later: which way it went is
            // unknown, so it can't be counted.
            _ => return None,
        },
        indicator: match bank.indicator() {
            TransactionIndicator::Settlement => MovementIndicator::Settlement,
            TransactionIndicator::CorporateAction => MovementIndicator::CorporateAction,
            TransactionIndicator::Collateral => MovementIndicator::Collateral,
            TransactionIndicator::BorrowingLending => MovementIndicator::Lending,
            _ => MovementIndicator::Other,
        },
        security,
        settlement,
        price: securities.price().and_then(price),
        trade_date,
        settlement_date,
        reversal: bank.is_reversal(),
        narrative: bounded(&bank.narrative().join("\n"), MAX_NARRATIVE_LEN),
        extras: depot::of_movement(securities.price(), bank),
    })
}

/// The security `id` names, with `type_code`; `None` if it is neither
/// identified nor named.
fn security(id: &SecurityId, type_code: Option<String>) -> Option<RemoteSecurity> {
    let security = RemoteSecurity {
        isin: id.isin().and_then(|isin| Isin::new(isin).ok()),
        wkn: id.wkn().and_then(|wkn| Wkn::new(wkn).ok()),
        name: bounded(id.description().trim(), MAX_SECURITY_NAME_LEN),
        type_code,
        extras: BankExtras::default(),
    };
    (security.isin.is_some() || security.wkn.is_some() || !security.name.trim().is_empty()).then_some(security)
}

/// The bank's code of a type of security as the protocol carries it.
fn type_code(code: &str) -> Option<String> {
    Some(bounded(code.trim(), MAX_SECURITY_TYPE_CODE_LEN)).filter(|code| !code.is_empty())
}

/// The currency of a nominal amount the details name ("Depotwährung"),
/// unless they say the security is quoted in pieces or a contract.
pub(super) fn face_currency(text: &str) -> Option<Currency> {
    let text = text.trim();
    (text != PIECES && text != CONTRACTS).then(|| Currency::new(text).ok()).flatten()
}

/// `bank` as the app's quantity: units, or a nominal amount in `face`;
/// `None` for a nominal amount without a currency or a kind the adapter
/// doesn't know.
fn quantity(bank: BankQuantity, face: Option<Currency>) -> Option<Quantity> {
    let kind = match bank.kind() {
        BankQuantityKind::Units => QuantityKind::Units,
        BankQuantityKind::FaceAmount => QuantityKind::FaceAmount(face?),
        _ => return None,
    };
    Some(Quantity { kind, value: decimal(bank.value())? })
}

fn price(bank: &Price) -> Option<SecurityPrice> {
    match bank.value() {
        PriceValue::Percent(value) => Some(SecurityPrice { value: decimal(value)?, unit: PriceUnit::PercentOfFace }),
        PriceValue::Amount(amount) => Some(SecurityPrice {
            value: decimal(amount.value)?,
            unit: PriceUnit::PerUnit(Currency::new(amount.currency.as_str()).ok()?),
        }),
        _ => None,
    }
}

/// The time of `timestamp` in minutes after midnight, if it has one.
fn minutes(timestamp: Timestamp) -> Option<u16> {
    let time = timestamp.time()?;
    Some(u16::from(time.hour()) * 60 + u16::from(time.minute())).filter(|minutes| *minutes < 24 * 60)
}

/// Whether the reader noticed something about a value or an item, not
/// just about the form.
fn noticed_a_gap(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|diagnostic| diagnostic.kind.severity() > Severity::Notice)
}

/// The range the movements cover, within `requested`: from the start of the
/// earliest period the bank's statements name where that is later (the bank
/// keeps them for a limited time), to the end asked for.
fn read_range(read: &DepotActivity, requested: DateRange) -> DateRange {
    let start = read.statements().iter().filter_map(|statement| statement.period()).map(|(from, _)| from.date()).min();
    let from = start.and_then(date).map_or(requested.from, |start| start.max(requested.from));
    let from = requested.to.map_or(from, |to| from.min(to));
    DateRange { from, to: requested.to }
}

fn add(count: u32, more: usize) -> u32 {
    count.saturating_add(u32::try_from(more).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_depot_currency_of_pieces_and_contracts_is_no_currency() {
        assert_eq!(face_currency("EUR"), Some(Currency::EUR));
        assert_eq!(face_currency(" USD "), Currency::new("USD").ok());
        assert_eq!(face_currency(PIECES), None);
        assert_eq!(face_currency(CONTRACTS), None);
        assert_eq!(face_currency("Euro"), None);
    }

    #[test]
    fn a_quantity_keeps_its_scale_and_a_nominal_amount_needs_a_currency() {
        let bank = |kind, mantissa, scale| {
            BankQuantity::new(kind, kontofux_fints_banking::Decimal::new(mantissa, scale).unwrap())
        };
        let units = quantity(bank(BankQuantityKind::Units, 12_500, 3), None).unwrap();
        assert_eq!((units.kind, units.value.mantissa(), units.value.scale()), (QuantityKind::Units, 12_500, 3));
        let face = quantity(bank(BankQuantityKind::FaceAmount, 5_000, 0), Some(Currency::EUR)).unwrap();
        assert_eq!(face.kind, QuantityKind::FaceAmount(Currency::EUR));
        assert_eq!(quantity(bank(BankQuantityKind::FaceAmount, 5_000, 0), None), None);
    }

    #[test]
    fn type_codes_are_kept_as_sent_within_the_limit() {
        assert_eq!(type_code(" 1 "), Some("1".into()));
        assert_eq!(type_code(""), None);
        assert_eq!(type_code(&"9".repeat(40)).map(|code| code.len()), Some(MAX_SECURITY_TYPE_CODE_LEN));
    }
}
