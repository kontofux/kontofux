/* mapping/extras/depot.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says in a depot's statements beyond the app's holdings and
//! movements: where a price is from, the accrued interest, how and where the
//! parts of a position are kept, the terms of a security, how much of each
//! security there was before and after the movements.
//!
//! As for payments, only what says something is kept: no price "of the
//! market" without more about it, no interest of zero, no part of a position
//! that is all of it and plainly available. What the app can't count (a
//! position or a movement its types can't hold) becomes a record with
//! everything the bank said about it.

use kontofux_banking::types::RemoteStatement;
use kontofux_fints_banking::securities::{
    BalanceTiming, ContractDetails, ContractKind, CustodyType, Position, PositionDetails, Price, PriceKind,
    PriceSourceKind, PriceValue, Quantity, QuantityKind, SecurityId, SecurityMovements, SecurityTransaction,
    SettlementDirection, SubBalance, SubBalanceDetails, SubBalanceKind, Timestamp, TransactionIndicator,
    TransactionStatement,
};
use kontofux_fints_banking::{Amount, Holdings};
use kontofux_model::extras::{keys, ExactAmount, Moment, RecordBuilder, TimeOfDay};
use kontofux_model::{BankExtras, Currency};

use super::super::securities::{face_currency, face_of, PIECES};
use super::super::{date, decimal, exact, money};
use super::details::{with, List};
use super::{put_lists, some_of, Nested, RecordList, MAX_ENTRIES_SIZE};

/// Plain values, and lists beside them.
#[derive(Default)]
struct About {
    values: RecordBuilder,
    lists: Vec<List>,
}

impl About {
    fn into_extras(self) -> BankExtras {
        let mut extras = BankExtras::builder();
        extras.values(self.values);
        let left_out = put_lists(&mut extras, self.lists);
        extras.put(keys::RECORDS_LEFT_OUT, some_of(left_out));
        extras.build()
    }
}

/// What the `details` of a position, which holds `quantity`, say about its
/// security.
pub(in super::super) fn of_security(details: &PositionDetails, quantity: Quantity) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras.values(with(|values| security_values(values, details, quantity)));
    extras.build()
}

fn security_values(values: &mut RecordBuilder, details: &PositionDetails, quantity: Quantity) {
    // Pieces and the currency of a nominal amount are in the quantity.
    let in_quantity = |held_in: &&str| match quantity.kind() {
        QuantityKind::Units => held_in.trim() == PIECES,
        QuantityKind::FaceAmount => face_currency(held_in).is_some(),
        _ => false,
    };
    values
        .text(keys::DEPOT_CURRENCY, details.currency_or_kind().filter(|held_in| !in_quantity(held_in)))
        .text(keys::INDUSTRY, details.industry())
        .text(keys::ISSUER_COUNTRY, details.issuer_country())
        .put(keys::MATURITY, details.maturity().and_then(date))
        .put(keys::INTEREST_RATE, details.interest_rate().and_then(decimal));
    if let Some(contract) = details.contract() {
        contract_values(values, contract);
    }
}

fn contract_values(values: &mut RecordBuilder, contract: &ContractDetails) {
    let kind = contract.kind().and_then(|kind| match kind {
        ContractKind::Call => Some(1),
        ContractKind::Put => Some(2),
        ContractKind::Future => Some(3),
        _ => None,
    });
    let expiry = contract.expiry().map(|(year, month)| format!("{year:04}-{month:02}"));
    values
        .put(keys::CONTRACT_KIND, kind)
        .text(keys::CONTRACT_EXPIRY, expiry.as_deref())
        .put(keys::CONTRACT_VERSION, contract.version().map(i64::from))
        .put(keys::CONTRACT_SIZE, contract.contract_size().map(i64::from))
        .text(keys::CONTRACT_SYMBOL, contract.symbol())
        .text(keys::UNDERLYING_ISIN, contract.underlying_isin())
        .text(keys::UNDERLYING_WKN, contract.underlying_wkn())
        .put(keys::STRIKE_PRICE, contract.strike().and_then(decimal))
        .put(keys::STRIKE_CURRENCY, contract.strike_currency().and_then(currency));
}

/// What the bank says about a position besides its fields, which have the
/// market values `in_fields` accepts by their place in the list.
pub(in super::super) fn of_position(bank: &Position, in_fields: impl Fn(usize, Amount) -> bool) -> BankExtras {
    about_position(bank, in_fields).into_extras()
}

fn about_position(bank: &Position, in_fields: impl Fn(usize, Amount) -> bool) -> About {
    let mut values = with(|values| {
        values.put(keys::ACCRUED_DAYS, bank.accrued_days().map(i64::from).filter(|days| *days != 0));
        if let Some(rate) = bank.exchange_rate() {
            values
                .put(keys::EXCHANGE_RATE, decimal(rate.rate()))
                .put(keys::EXCHANGE_FROM, currency(rate.from()))
                .put(keys::EXCHANGE_TO, currency(rate.to()));
        }
    });
    if let Some(price) = bank.price() {
        about_price(&mut values, price);
        values.put(keys::PRICE_QUOTED_AT, price.quoted().filter(|quoted| quoted.time().is_some()).and_then(moment));
    }
    let others = bank.market_values().iter().enumerate().filter(|(index, value)| !in_fields(*index, **value));
    let market_values = others.filter_map(|(_, value)| amount_record(*value)).collect();
    let interest = bank.accrued_interest().iter().filter(|amount| !amount.value.is_zero());
    let parts = bank.sub_balances();
    let plain = matches!(parts, [only] if is_plain(only, bank.total()));
    let face = face_of(bank);
    let parts = parts.iter().filter(|_| !plain).map(|part| sub_balance(part, face)).collect();
    About {
        values,
        lists: vec![
            (keys::ACCRUED_INTEREST, interest.filter_map(|amount| amount_record(*amount)).collect()),
            (keys::MARKET_VALUES, market_values),
            (keys::SUB_BALANCES, parts),
        ],
    }
}

/// What kind of price it is and where it is from.
fn about_price(values: &mut RecordBuilder, price: &Price) {
    let kind = match price.kind() {
        PriceKind::Market => None,
        PriceKind::Indicative => Some(2),
        _ => Some(3),
    };
    let source = price.source().map(|source| match source {
        PriceSourceKind::LocalMarket => 1,
        PriceSourceKind::Theoretical => 2,
        PriceSourceKind::Vendor => 3,
        _ => 4,
    });
    values.put(keys::PRICE_KIND, kind).put(keys::PRICE_SOURCE, source).text(keys::PRICE_MARKET, price.market());
}

/// Whether `part` is the `whole` position, available and without anything
/// else to say about it.
fn is_plain(part: &SubBalance, whole: Quantity) -> bool {
    part.kind() == SubBalanceKind::TotalAvailable
        && part.available()
        && part.quantity() == whole
        && part.safekeeping_country().is_none()
        && part.details().is_none_or(|details| *details == SubBalanceDetails::default())
}

fn sub_balance(part: &SubBalance, face: Option<Currency>) -> RecordBuilder {
    let kind = match part.kind() {
        SubBalanceKind::Blocked => 1,
        SubBalanceKind::Borrowed => 2,
        SubBalanceKind::CollateralIn => 3,
        SubBalanceKind::CollateralOut => 4,
        SubBalanceKind::OnLoan => 5,
        SubBalanceKind::Nominee => 6,
        SubBalanceKind::PendingCorporateAction => 7,
        SubBalanceKind::PendingDelivery => 8,
        SubBalanceKind::PendingReceipt => 9,
        SubBalanceKind::OutForRegistration => 10,
        SubBalanceKind::Restricted => 11,
        SubBalanceKind::OffExchange => 12,
        SubBalanceKind::TotalAvailable => 13,
        SubBalanceKind::InTransfer => 14,
        _ => 15,
    };
    with(|record| {
        record
            .put(keys::SUB_BALANCE_KIND, kind)
            .mark(keys::AVAILABLE, part.available())
            .text(keys::COUNTRY, part.safekeeping_country());
        quantity(record, part.quantity(), face);
        let Some(details) = part.details() else { return };
        let custody = details.custody().map(|custody| match custody {
            CustodyType::CollectiveSafeCustody => 1,
            CustodyType::IndividualSafeCustody => 2,
            CustodyType::BankCollectiveCustody => 3,
            CustodyType::SecuritiesAccount => 4,
            _ => 5,
        });
        record
            .text(keys::DEPOT_KEY, details.depot_key())
            .put(keys::CUSTODY, custody)
            .text(keys::LOCATION, details.location())
            .put(keys::BLOCKED_UNTIL, details.blocked_until().and_then(date))
            .text(keys::NOTES, &*details.notes().join("\n"));
    })
}

/// What the bank says about a movement besides its fields, and the `price`
/// of its security.
pub(in super::super) fn of_movement(price: Option<&Price>, bank: &SecurityTransaction) -> BankExtras {
    let mut about = about_movement(price, bank);
    let timed = |at: Option<Timestamp>| at.filter(|at| at.time().is_some()).and_then(moment);
    about.values.put(keys::TRADED_AT, timed(bank.trade_date())).put(keys::SETTLED_AT, timed(bank.settlement_date()));
    about.into_extras()
}

fn about_movement(price: Option<&Price>, bank: &SecurityTransaction) -> About {
    let values = with(|values| {
        values.put(keys::ACCRUED_DAYS, bank.accrued_days().map(i64::from).filter(|days| *days != 0));
        if let Some(price) = price {
            about_price(values, price);
            values.put(keys::PRICE_QUOTED_AT, price.quoted().and_then(moment));
        }
    });
    let interest = bank.accrued_interest().filter(|amount| !amount.value.is_zero()).and_then(amount_record);
    About { values, lists: vec![(keys::ACCRUED_INTEREST, interest.into_iter().collect())] }
}

/// Records of what a statement lists and the app can't count, with the
/// lists that belong to them.
pub(in super::super) struct Uncounted(RecordList);

impl Default for Uncounted {
    fn default() -> Self {
        Uncounted(RecordList::new(MAX_ENTRIES_SIZE))
    }
}

impl Uncounted {
    /// Keeps the position `bank`.
    pub fn position(&mut self, bank: &Position) {
        self.0.add(|| {
            // The first value is the record's amount.
            let About { mut values, lists } = about_position(bank, |index, _| index == 0);
            identity(&mut values, bank.security());
            quantity(&mut values, bank.total(), face_of(bank));
            price(&mut values, bank.price());
            values.put(keys::AMOUNT, bank.market_values().first().copied().and_then(exact));
            values.put(keys::PRICE_QUOTED_AT, bank.price().and_then(Price::quoted).and_then(moment));
            if let Some(details) = bank.details() {
                security_values(&mut values, details, bank.total());
                let cost = details.cost_price().and_then(decimal);
                match details.cost_price_currency().and_then(currency) {
                    Some(currency) => {
                        values.put(keys::COST_PER_UNIT, cost.map(|value| ExactAmount { value, currency }))
                    }
                    None => values.put(keys::COST_PERCENT, cost),
                };
                values
                    .text(keys::KIND_CODE, details.security_type())
                    .put(keys::PURCHASED_ON, details.purchase_date().and_then(date));
            }
            (values.build(), lists)
        });
    }

    /// Keeps the movement `bank` of the security `id` at `at`; its nominal
    /// amount is in `face`.
    fn movement(&mut self, id: &SecurityId, at: Option<&Price>, bank: &SecurityTransaction, face: Option<Currency>) {
        self.0.add(|| {
            let About { mut values, lists } = about_movement(at, bank);
            identity(&mut values, id);
            quantity(&mut values, bank.quantity(), face);
            price(&mut values, at);
            let direction = match bank.direction() {
                SettlementDirection::Receipt => Some(1),
                SettlementDirection::Delivery => Some(2),
                _ => None,
            };
            let kind = match bank.indicator() {
                TransactionIndicator::Settlement => 1,
                TransactionIndicator::CorporateAction => 2,
                TransactionIndicator::Collateral => 3,
                TransactionIndicator::BorrowingLending => 4,
                _ => 5,
            };
            values
                .put(keys::DIRECTION, direction)
                .put(keys::MOVEMENT_KIND, kind)
                .put(keys::SETTLEMENT, bank.amount().and_then(exact))
                .put(keys::TRADED_AT, bank.trade_date().and_then(moment))
                .put(keys::SETTLED_AT, bank.settlement_date().and_then(moment))
                .mark(keys::REVERSAL, bank.is_reversal())
                .text(keys::NOTES, &*bank.narrative().join("\n"));
            (values.build(), lists)
        });
    }
}

/// What the statement of holdings `read` says as a whole, with the positions
/// the app can't count.
pub(in super::super) fn of_holdings(read: &Holdings, uncounted: Uncounted) -> BankExtras {
    let statements = read.statements();
    let mut numbers: Vec<&str> = statements.iter().filter_map(|statement| statement.number()).collect();
    numbers.dedup();
    let unreadable: usize = statements.iter().map(|statement| statement.unreadable().len()).sum();
    let mut extras = BankExtras::builder();
    extras
        .text(keys::STATEMENT_NUMBER, &*numbers.join(", "))
        .put(keys::PREPARED_AT, statements.iter().find_map(|statement| statement.prepared()).and_then(moment))
        .put(keys::UNREADABLE, some_of(unreadable));
    let total_known = read.total_value().and_then(money).is_some();
    let totals = statements.iter().filter(|_| !total_known).filter_map(|statement| statement.total_value());
    let totals = totals.filter_map(amount_record).collect();
    let mut left_out = put_lists(&mut extras, vec![(keys::PART_TOTALS, totals)]);
    let mut nested = Nested::default();
    nested.add(0, uncounted.0.lists);
    left_out += uncounted.0.left_out + nested.left_out;
    extras
        .records(keys::UNCOUNTED_POSITIONS, uncounted.0.records)
        .records(keys::NESTED, nested.records)
        .put(keys::RECORDS_LEFT_OUT, some_of(left_out));
    extras.build()
}

/// What the statements of a depot's movements say beyond them. The messages
/// with the same number are the pages of one statement.
#[derive(Default)]
pub(in super::super) struct MovementStatements {
    statements: Vec<MovementStatement>,
}

/// One of [`MovementStatements`].
pub(in super::super) struct MovementStatement {
    number: Option<String>,
    prepared: Option<Timestamp>,
    period: Option<(Timestamp, Timestamp)>,
    unreadable: usize,
    balances: RecordList,
    uncounted: Uncounted,
}

impl MovementStatements {
    /// The statement the message `page` belongs to.
    pub fn of(&mut self, page: &TransactionStatement) -> &mut MovementStatement {
        let known = self.statements.iter().position(|statement| statement.number.as_deref() == page.number());
        let index = known.unwrap_or_else(|| {
            self.statements.push(MovementStatement {
                number: page.number().map(str::to_owned),
                prepared: None,
                period: None,
                unreadable: 0,
                balances: RecordList::new(MAX_ENTRIES_SIZE),
                uncounted: Uncounted::default(),
            });
            self.statements.len() - 1
        });
        let statement = &mut self.statements[index];
        statement.prepared = statement.prepared.or(page.prepared());
        statement.period = match (statement.period, page.period()) {
            (Some((from, to)), Some((start, end))) => Some((from.min(start), to.max(end))),
            (known, new) => known.or(new),
        };
        statement.unreadable += page.unreadable().len();
        statement
    }

    pub fn into_remote(self) -> impl Iterator<Item = RemoteStatement> {
        self.statements.into_iter().map(MovementStatement::into_remote).filter(|statement| !statement.extras.is_empty())
    }
}

impl MovementStatement {
    /// Keeps how much there was of a security before and after its
    /// movements; nominal amounts are in `face`.
    pub fn balances_of(&mut self, securities: &SecurityMovements, face: Option<Currency>) {
        for balance in securities.balances() {
            self.balances.add(|| {
                let timing = match balance.timing() {
                    BalanceTiming::FirstOpening => Some(1),
                    BalanceTiming::IntermediateOpening => Some(2),
                    BalanceTiming::FinalClosing => Some(3),
                    BalanceTiming::IntermediateClosing => Some(4),
                    _ => None,
                };
                let record = with(|record| {
                    identity(record, securities.security());
                    quantity(record, balance.quantity(), face);
                    price(record, securities.price());
                    if let Some(price) = securities.price() {
                        about_price(record, price);
                        record.put(keys::PRICE_QUOTED_AT, price.quoted().and_then(moment));
                    }
                    record.put(keys::SECURITY_BALANCE_TIMING, timing);
                });
                (record.build(), Vec::new())
            });
        }
    }

    /// Keeps a movement of `securities` the app can't count.
    pub fn uncounted(&mut self, securities: &SecurityMovements, bank: &SecurityTransaction, face: Option<Currency>) {
        self.uncounted.movement(securities.security(), securities.price(), bank, face);
    }

    fn into_remote(self) -> RemoteStatement {
        let mut nested = Nested::default();
        nested.add(0, self.uncounted.0.lists);
        let left_out = self.balances.left_out + self.uncounted.0.left_out + nested.left_out;
        let (from, to) = self.period.unzip();
        let mut extras = BankExtras::builder();
        extras
            .text(keys::STATEMENT_NUMBER, self.number.as_deref())
            .put(keys::PREPARED_AT, self.prepared.and_then(moment))
            .put(keys::PERIOD_START, from.and_then(moment))
            .put(keys::PERIOD_END, to.and_then(moment))
            .put(keys::UNREADABLE, some_of(self.unreadable))
            .records(keys::SECURITY_BALANCES, self.balances.records)
            .records(keys::UNCOUNTED_MOVEMENTS, self.uncounted.0.records)
            .records(keys::NESTED, nested.records)
            .put(keys::RECORDS_LEFT_OUT, some_of(left_out));
        RemoteStatement { day: to.and_then(|to| date(to.date())), extras: extras.build() }
    }
}

/// How the bank names a security, also where it is no valid ISIN or WKN.
fn identity(record: &mut RecordBuilder, id: &SecurityId) {
    record.text(keys::NAME, &*id.description()).text(keys::ISIN, id.isin()).text(keys::WKN, id.wkn());
}

fn quantity(record: &mut RecordBuilder, bank: Quantity, face: Option<Currency>) {
    let value = decimal(bank.value());
    match (bank.kind(), face) {
        (QuantityKind::Units, _) => record.put(keys::UNITS, value),
        (QuantityKind::FaceAmount, Some(currency)) => {
            record.put(keys::FACE_AMOUNT, value.map(|value| ExactAmount { value, currency }))
        }
        // Without a currency, or a kind the library learns later.
        _ => record.put(keys::FACE_VALUE, value),
    };
}

fn price(record: &mut RecordBuilder, bank: Option<&Price>) {
    match bank.map(Price::value) {
        Some(PriceValue::Amount(amount)) => record.put(keys::PRICE, exact(amount)),
        Some(PriceValue::Percent(percent)) => record.put(keys::PRICE_PERCENT, decimal(percent)),
        _ => record,
    };
}

fn amount_record(amount: Amount) -> Option<RecordBuilder> {
    let amount = exact(amount)?;
    Some(with(|record| _ = record.put(keys::AMOUNT, amount)))
}

fn currency(bank: kontofux_fints_banking::Currency) -> Option<Currency> {
    Currency::new(bank.as_str()).ok()
}

/// `at` in the bank's local time.
fn moment(at: Timestamp) -> Option<Moment> {
    let time = at.time().and_then(|time| {
        let seconds = (u32::from(time.hour()) * 60 + u32::from(time.minute())) * 60 + u32::from(time.second());
        TimeOfDay::new(seconds, None).ok()
    });
    Some(Moment { date: date(at.date())?, time })
}
