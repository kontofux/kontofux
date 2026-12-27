/* depot/calc.rs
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

//! The figures of a depot position (pure): cost basis, gains and how the
//! entries compare with the bank's holdings.
//!
//! - **FIFO lots.** Every counted purchase or transfer in opens a lot (its
//!   quantity and cost: the settlement amount, fees included, or the cost
//!   entered for a transfer, which may be unknown). Sales and transfers
//!   out use the oldest lots first. The part of a lot used costs
//!   `cost × used / quantity`, rounded half away from zero to the cent, and
//!   the lot keeps the rest of its cost: no cent is ever lost. Everything
//!   is exact: quantities are decimals, amounts minor units, intermediate
//!   products `i128`, all checked.
//! - **Sales.** The proceeds before taxes are the settlement amount plus
//!   the taxes withheld (sale fees are already deducted from it). The
//!   realised gain is the proceeds minus the cost of the lots used; unknown
//!   if a lot used has no known cost, or the sale goes beyond the holdings.
//!   A partial figure would mislead.
//! - **Splits** multiply the quantities of the open lots, keeping their
//!   cost.
//! - **Beyond the holdings.** Units sold or transferred out that the
//!   entries don't hold are owed ("short") and covered by the next
//!   purchases first, so the open lots always add up to the entries'
//!   quantity whenever that isn't negative.
//! - **Currencies.** Cost and value are in the depot account's currency;
//!   nothing is ever converted. An amount in another currency (refused
//!   when entered, but a file may hold anything) counts as unknown.
//!
//! Kontofux shows these figures; it doesn't compute taxes.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use super::ledger;
use super::{EntryKind, SecurityEntry};
use crate::{
    Currency, Date, Decimal, DecimalError, Money, MoneyError, PriceUnit, Quantity, QuantityKind, SecurityPrice,
};

/// Decimal places of an average price.
pub const AVERAGE_PRICE_PLACES: u8 = 4;
/// Decimal places of a gain in percent.
pub const PERCENT_PLACES: u8 = 2;
/// Business days after the trade date by which an entry without a
/// settlement date counts as settled (T+2).
pub const SETTLEMENT_DAYS: u32 = 2;
/// The largest `old` and `new` of a split that is suggested to explain a
/// difference of quantities ("simple ratios" such as 3:2, 4:1 or 10:1).
pub const MAX_SUGGESTED_SPLIT_OLD: u32 = 4;
pub const MAX_SUGGESTED_SPLIT_NEW: u32 = 1_000;

/// Why a position's figures can't be computed (only from data no
/// validated change produces, or absurd amounts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcError {
    /// An amount or quantity out of range.
    Overflow,
    /// A split whose result isn't exact within 18 decimal places.
    InexactSplit,
    /// An entry moving a quantity that isn't above zero.
    InvalidQuantity,
}

impl fmt::Display for CalcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CalcError::Overflow => "an amount or quantity is out of range",
            CalcError::InexactSplit => "a split's result isn't exact",
            CalcError::InvalidQuantity => "an entry's quantity isn't above zero",
        })
    }
}

impl std::error::Error for CalcError {}

impl From<MoneyError> for CalcError {
    fn from(_: MoneyError) -> Self {
        CalcError::Overflow
    }
}

impl From<DecimalError> for CalcError {
    fn from(error: DecimalError) -> Self {
        match error {
            DecimalError::Inexact => CalcError::InexactSplit,
            DecimalError::OutOfRange | DecimalError::Invalid => CalcError::Overflow,
        }
    }
}

/// An open lot: what is left of one purchase or transfer in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lot {
    /// The entry that opened it.
    pub entry_id: u64,
    pub date: Date,
    pub quantity: Decimal,
    /// The cost of what is left of it; `None` if unknown.
    pub cost: Option<Money>,
}

/// A sale or transfer out: which lots' cost it took and, for a sale, what
/// it earned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposal {
    pub entry_id: u64,
    pub date: Date,
    pub quantity: Decimal,
    /// Whether it was a sale (else a transfer out).
    pub sale: bool,
    /// The cost of the lots used; `None` if any part of it is unknown, it
    /// went beyond the holdings or the entries may lack what it sold
    /// (`Database::depot_position` compares them with the bank's statements).
    pub cost: Option<Money>,
    /// A sale's proceeds before taxes; `None` for a transfer out or an
    /// unknown settlement amount.
    pub proceeds: Option<Money>,
    /// The taxes withheld (negative: refunded), if known.
    pub taxes: Option<Money>,
    /// The realised gain of a sale, if known.
    pub gain: Option<Money>,
    /// Units it took beyond the holdings.
    pub beyond_holdings: Decimal,
}

impl Disposal {
    /// Whether the proceeds are after taxes withheld, because the sale's
    /// taxes are unknown.
    pub fn proceeds_after_taxes(&self) -> bool {
        self.sale && self.proceeds.is_some() && self.taxes.is_none()
    }
}

/// The FIFO bookkeeping of one security in one depot (see the module
/// documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionLedger {
    pub currency: Currency,
    /// The open lots, oldest first.
    pub lots: Vec<Lot>,
    /// Units taken beyond the holdings that no purchase covered yet.
    pub short: Decimal,
    /// Every sale and transfer out, in the order they took effect.
    pub disposals: Vec<Disposal>,
}

/// The FIFO bookkeeping of the security `security_id` from `entries`
/// (any order; only the counted ones of that security count, in the order
/// they took effect), in the depot's `currency`.
pub fn fifo<'a>(
    entries: impl IntoIterator<Item = &'a SecurityEntry>,
    security_id: u64,
    currency: Currency,
) -> Result<PositionLedger, CalcError> {
    let ordered = ledger::counted_in_order(entries.into_iter().filter(|entry| entry.security_id == security_id));
    let mut book = Book { currency, lots: VecDeque::new(), short: Decimal::ZERO, disposals: Vec::new() };
    for entry in ordered {
        book.apply(entry)?;
    }
    Ok(PositionLedger { currency, lots: book.lots.into(), short: book.short, disposals: book.disposals })
}

struct Book {
    currency: Currency,
    lots: VecDeque<Lot>,
    short: Decimal,
    disposals: Vec<Disposal>,
}

impl Book {
    fn apply(&mut self, entry: &SecurityEntry) -> Result<(), CalcError> {
        let currency = self.currency;
        let in_currency = |amount: Option<Money>| amount.filter(|amount| amount.currency() == currency);
        match &entry.kind {
            EntryKind::Buy(trade) => self.open(entry, trade.quantity.value, in_currency(trade.settlement)),
            EntryKind::TransferIn { quantity, cost } => self.open(entry, quantity.value, in_currency(*cost)),
            EntryKind::Sell(trade) => {
                let taxes = in_currency(trade.taxes);
                let proceeds = match (in_currency(trade.settlement), taxes) {
                    (Some(settlement), Some(taxes)) => Some(settlement.checked_add(taxes)?),
                    (settlement, _) => settlement,
                };
                self.dispose(entry, trade.quantity.value, true, proceeds, taxes)
            }
            EntryKind::TransferOut { quantity } => self.dispose(entry, quantity.value, false, None, None),
            EntryKind::Split { new, old } => {
                for lot in &mut self.lots {
                    lot.quantity = lot.quantity.checked_mul_ratio(*new, *old)?;
                }
                self.short = self.short.checked_mul_ratio(*new, *old)?;
                Ok(())
            }
        }
    }

    /// Opens a lot, after covering what is owed.
    fn open(&mut self, entry: &SecurityEntry, quantity: Decimal, cost: Option<Money>) -> Result<(), CalcError> {
        if !quantity.is_positive() {
            return Err(CalcError::InvalidQuantity);
        }
        let mut lot = Lot { entry_id: entry.id, date: entry.date, quantity, cost };
        if self.short.is_positive() {
            if lot.quantity <= self.short {
                self.short = self.short.checked_sub(lot.quantity)?;
                return Ok(());
            }
            take(&mut lot, self.short)?;
            self.short = Decimal::ZERO;
        }
        self.lots.push_back(lot);
        Ok(())
    }

    /// Takes `quantity` from the oldest lots.
    fn dispose(
        &mut self,
        entry: &SecurityEntry,
        quantity: Decimal,
        sale: bool,
        proceeds: Option<Money>,
        taxes: Option<Money>,
    ) -> Result<(), CalcError> {
        if !quantity.is_positive() {
            return Err(CalcError::InvalidQuantity);
        }
        let mut remaining = quantity;
        let mut cost = Some(Money::zero(self.currency));
        while remaining.is_positive() {
            let Some(lot) = self.lots.front_mut() else { break };
            let used = if lot.quantity <= remaining {
                let whole = self.lots.pop_front().expect("the front lot exists");
                remaining = remaining.checked_sub(whole.quantity)?;
                whole.cost
            } else {
                let used = take(lot, remaining)?;
                remaining = Decimal::ZERO;
                used
            };
            cost = match (cost, used) {
                (Some(cost), Some(used)) => Some(cost.checked_add(used)?),
                _ => None,
            };
        }
        if remaining.is_positive() {
            self.short = self.short.checked_add(remaining)?;
            cost = None;
        }
        let gain = match (sale, proceeds, cost) {
            (true, Some(proceeds), Some(cost)) => Some(proceeds.checked_sub(cost)?),
            _ => None,
        };
        self.disposals.push(Disposal {
            entry_id: entry.id,
            date: entry.date,
            quantity,
            sale,
            cost,
            proceeds: if sale { proceeds } else { None },
            taxes,
            gain,
            beyond_holdings: remaining,
        });
        Ok(())
    }
}

/// Takes `part` (less than its quantity) from `lot`; returns the cost of
/// the part taken, the lot keeps the rest.
fn take(lot: &mut Lot, part: Decimal) -> Result<Option<Money>, CalcError> {
    let used = match lot.cost {
        Some(cost) => {
            let used = Money::from_minor_i128(share(i128::from(cost.minor()), part, lot.quantity)?, cost.currency())?;
            lot.cost = Some(cost.checked_sub(used)?);
            Some(used)
        }
        None => None,
    };
    lot.quantity = lot.quantity.checked_sub(part)?;
    Ok(used)
}

/// `minor × part / whole`, rounded half away from zero; `whole` is above
/// zero.
fn share(minor: i128, part: Decimal, whole: Decimal) -> Result<i128, CalcError> {
    let (part, whole) = aligned(part, whole);
    let divisor = gcd(part, whole).max(1);
    let (part, whole) = (part / divisor, whole / divisor);
    let product = minor.checked_mul(part).ok_or(CalcError::Overflow)?;
    Ok(divide_rounding_half_away(product, whole))
}

/// Both mantissas at the larger of the two scales (at most `|i64| × 10^18`
/// each: fits an `i128`).
fn aligned(a: Decimal, b: Decimal) -> (i128, i128) {
    let scale = a.scale().max(b.scale());
    let widen = |d: Decimal| i128::from(d.mantissa()) * 10i128.pow(u32::from(scale - d.scale()));
    (widen(a), widen(b))
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    (a, b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `numerator / denominator` rounded half away from zero; `denominator`
/// is above zero.
fn divide_rounding_half_away(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = (numerator % denominator).abs();
    if remainder >= denominator - remainder {
        quotient + numerator.signum()
    } else {
        quotient
    }
}

impl PositionLedger {
    /// The quantity the entries add up to (negative if more was taken
    /// than held).
    pub fn quantity(&self) -> Result<Decimal, CalcError> {
        let mut quantity = Decimal::ZERO;
        for lot in &self.lots {
            quantity = quantity.checked_add(lot.quantity)?;
        }
        Ok(quantity.checked_sub(self.short)?)
    }

    /// The cost of the open lots: `None` if any of them has none (see
    /// [`Self::unknown_cost_quantity`]).
    pub fn remaining_cost(&self) -> Result<Option<Money>, CalcError> {
        let mut total = Money::zero(self.currency);
        for lot in &self.lots {
            let Some(cost) = lot.cost else { return Ok(None) };
            total = total.checked_add(cost)?;
        }
        Ok(Some(total))
    }

    /// The quantity of the open lots without a known cost.
    pub fn unknown_cost_quantity(&self) -> Result<Decimal, CalcError> {
        let mut quantity = Decimal::ZERO;
        for lot in self.lots.iter().filter(|lot| lot.cost.is_none()) {
            quantity = quantity.checked_add(lot.quantity)?;
        }
        Ok(quantity)
    }

    /// The realised gain of every sale: `None` if any of them is unknown.
    pub fn realised_gain(&self) -> Result<Option<Money>, CalcError> {
        sum_gains(self.disposals.iter().filter(|disposal| disposal.sale), self.currency)
    }

    /// The realised gain per calendar year of the sale (trade date): a
    /// year is `None` if any of its sales' gain is unknown. Years without
    /// sales are left out.
    pub fn realised_gain_by_year(&self) -> Result<BTreeMap<i32, Option<Money>>, CalcError> {
        let mut years: BTreeMap<i32, Vec<&Disposal>> = BTreeMap::new();
        for disposal in self.disposals.iter().filter(|disposal| disposal.sale) {
            years.entry(disposal.date.year()).or_default().push(disposal);
        }
        years.into_iter().map(|(year, sales)| Ok((year, sum_gains(sales.into_iter(), self.currency)?))).collect()
    }

    /// The taxes withheld on sales, where known.
    pub fn taxes_withheld(&self) -> Result<Money, CalcError> {
        let mut total = Money::zero(self.currency);
        for taxes in self.disposals.iter().filter_map(|disposal| disposal.taxes) {
            total = total.checked_add(taxes)?;
        }
        Ok(total)
    }
}

fn sum_gains<'a>(sales: impl Iterator<Item = &'a Disposal>, currency: Currency) -> Result<Option<Money>, CalcError> {
    let mut total = Money::zero(currency);
    for sale in sales {
        let Some(gain) = sale.gain else { return Ok(None) };
        total = total.checked_add(gain)?;
    }
    Ok(Some(total))
}

/// The average price of `quantity` bought for `cost`, at
/// [`AVERAGE_PRICE_PLACES`] places (display only): per unit in the cost's
/// currency, or for a nominal amount in percent of it (then only if the
/// nominal amount is in the cost's currency). `None` for a quantity not
/// above zero.
pub fn average_price(cost: Money, quantity: Quantity) -> Option<SecurityPrice> {
    if !quantity.value.is_positive() {
        return None;
    }
    let (unit, percent) = match quantity.kind {
        QuantityKind::Units => (PriceUnit::PerUnit(cost.currency()), false),
        QuantityKind::FaceAmount(currency) if currency == cost.currency() => (PriceUnit::PercentOfFace, true),
        QuantityKind::FaceAmount(_) => return None,
    };
    // cost / 10^exponent / (mantissa / 10^scale) [× 100] at `PLACES`:
    // cost × 10^(PLACES + scale) [× 100] / (mantissa × 10^exponent).
    let places = u32::from(AVERAGE_PRICE_PLACES) + u32::from(quantity.value.scale()) + if percent { 2 } else { 0 };
    let numerator = i128::from(cost.minor()).checked_mul(10i128.checked_pow(places)?)?;
    let denominator =
        i128::from(quantity.value.mantissa()).checked_mul(10i128.checked_pow(cost.currency().exponent())?)?;
    let mantissa = i64::try_from(divide_rounding_half_away(numerator, denominator)).ok()?;
    Some(SecurityPrice { value: Decimal::new(mantissa, AVERAGE_PRICE_PLACES).ok()?, unit })
}

/// A gain (or loss) and its share of the cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gain {
    pub amount: Money,
    /// In percent of the cost at [`PERCENT_PLACES`] places; `None` for a
    /// cost of zero.
    pub percent: Option<Decimal>,
}

/// The unrealised gain of a position worth `value` that cost `cost` (same
/// currency, else `None`).
pub fn unrealised_gain(value: Money, cost: Money) -> Result<Option<Gain>, CalcError> {
    if value.currency() != cost.currency() {
        return Ok(None);
    }
    let amount = value.checked_sub(cost)?;
    let percent = if cost.is_zero() {
        None
    } else {
        let scaled = i128::from(amount.minor()) * 10i128.pow(u32::from(PERCENT_PLACES) + 2);
        let mantissa = divide_rounding_half_away(scaled, i128::from(cost.minor()).abs());
        Some(Decimal::new(i64::try_from(mantissa).map_err(|_| CalcError::Overflow)?, PERCENT_PLACES)?)
    };
    Ok(Some(Gain { amount, percent }))
}

/// A position's value in the depot's `currency`: the first of the bank's
/// `market_values` in it, else `quantity × price` where the price is in it
/// (rounded to the cent); else unknown (nothing is ever converted).
pub fn position_value(
    market_values: &[Money],
    quantity: &Quantity,
    price: Option<&SecurityPrice>,
    currency: Currency,
) -> Option<Money> {
    market_values
        .iter()
        .copied()
        .find(|value| value.currency() == currency)
        .or_else(|| quantity.value_at(price?, currency).ok().flatten())
}

/// The cash a purchase (`sale` false) or a sale of `quantity` at `price`
/// moves, as its settlement amount: quantity × price rounded half away
/// from zero to the minor unit of `currency`, plus the `fees` for a
/// purchase, minus the `fees` and the `taxes` withheld for a sale (taxes
/// below zero, a refund, add to it). Taxes count for sales only. `None`
/// where the price or an amount isn't in `currency` (nothing is ever
/// converted) or the price doesn't fit the quantity.
pub fn trade_settlement(
    sale: bool,
    quantity: &Quantity,
    price: &SecurityPrice,
    fees: Option<Money>,
    taxes: Option<Money>,
    currency: Currency,
) -> Result<Option<Money>, CalcError> {
    let Some(gross) = quantity.value_at(price, currency)? else {
        return Ok(None);
    };
    let fees = fees.unwrap_or(Money::zero(currency));
    let taxes = if sale { taxes.unwrap_or(Money::zero(currency)) } else { Money::zero(currency) };
    if fees.currency() != currency || taxes.currency() != currency {
        return Ok(None);
    }
    let settlement = if sale { gross.checked_sub(fees)?.checked_sub(taxes)? } else { gross.checked_add(fees)? };
    Ok(Some(settlement))
}

/// Where a position's cost basis comes from (D.2 of the design).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostSource {
    /// The entries' FIFO lots: they explain the bank's quantity (or there
    /// is no bank) and every open lot's cost is known.
    Entries,
    /// The bank's average purchase price × its quantity.
    Bank,
    Unknown,
}

/// A position's cost basis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostBasis {
    pub source: CostSource,
    /// `None` exactly when the source is unknown.
    pub cost: Option<Money>,
    /// The bank's figure where the entries' is used and differs from it
    /// (shown as "not used").
    pub bank_unused: Option<Money>,
}

/// What the bank says about a position, for [`cost_basis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankPosition {
    pub quantity: Quantity,
    pub cost_price: Option<SecurityPrice>,
    /// Whether the entries' quantity equals it ([`QuantityMatch::Equal`]).
    pub matches_entries: bool,
}

/// The cost basis of a position (D.2): from the entries if they explain
/// the bank's quantity (or there is no bank: a manual depot) and know
/// every lot's cost; else from the bank's average purchase price, if it
/// reports one in the depot's `currency`; else unknown.
pub fn cost_basis(entries_cost: Option<Money>, bank: Option<&BankPosition>, currency: Currency) -> CostBasis {
    let bank_cost = bank.and_then(|bank| bank.quantity.value_at(bank.cost_price.as_ref()?, currency).ok().flatten());
    let entries_usable = bank.is_none_or(|bank| bank.matches_entries);
    match (entries_cost.filter(|_| entries_usable), bank_cost) {
        (Some(cost), bank_cost) => CostBasis {
            source: CostSource::Entries,
            cost: Some(cost),
            bank_unused: bank_cost.filter(|bank_cost| *bank_cost != cost),
        },
        (None, Some(bank_cost)) => CostBasis { source: CostSource::Bank, cost: Some(bank_cost), bank_unused: None },
        (None, None) => CostBasis { source: CostSource::Unknown, cost: None, bank_unused: None },
    }
}

/// The day an entry counts in a statement of holdings: its settlement
/// date, else [`SETTLEMENT_DAYS`] business days after the trade date. A
/// split counts from its own date.
pub fn effective_date(entry: &SecurityEntry) -> Date {
    if let Some(settled) = entry.settlement_date {
        return settled;
    }
    if matches!(entry.kind, EntryKind::Split { .. }) {
        return entry.date;
    }
    let mut date = entry.date;
    for _ in 0..SETTLEMENT_DAYS {
        date = date.add_days(1);
        while !date.is_sepa_business_day() {
            date = date.add_days(1);
        }
    }
    date
}

/// The quantity of the security the counted `entries` hold on `as_of`, as
/// a statement of holdings shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerQuantities {
    /// Of the entries settled by then (see [`effective_date`]): what a
    /// settlement-based statement shows.
    pub settled: Decimal,
    /// Of the entries traded by then: what a trade-based statement shows.
    pub traded: Decimal,
}

/// [`LedgerQuantities`] of `security_id` on `as_of`.
pub fn ledger_quantities<'a>(
    entries: impl IntoIterator<Item = &'a SecurityEntry>,
    security_id: u64,
    as_of: Date,
) -> Result<LedgerQuantities, CalcError> {
    let ordered = ledger::counted_in_order(entries.into_iter().filter(|entry| entry.security_id == security_id));
    let quantity = |counts: &dyn Fn(&SecurityEntry) -> bool| -> Result<Decimal, CalcError> {
        let mut holdings = ledger::Holdings::new();
        for entry in ordered.iter().filter(|entry| counts(entry)) {
            ledger::apply(&mut holdings, entry)?;
        }
        Ok(holdings.get(&security_id).copied().unwrap_or(Decimal::ZERO))
    };
    Ok(LedgerQuantities {
        settled: quantity(&|entry| effective_date(entry) <= as_of)?,
        traded: quantity(&|entry| entry.date <= as_of)?,
    })
}

/// Which entries a statement of holdings counts: those settled by its day
/// or those traded by then, whichever explains its quantity (settled
/// where both or neither do).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementCut {
    Settled,
    Traded,
}

impl StatementCut {
    /// The cut by which the entries' `ledger` quantities explain the
    /// `bank` quantity.
    pub fn of(ledger: LedgerQuantities, bank: Decimal) -> StatementCut {
        if ledger.settled != bank && ledger.traded == bank {
            StatementCut::Traded
        } else {
            StatementCut::Settled
        }
    }

    /// Whether a statement of `as_of` counts `entry`.
    pub fn counts(self, entry: &SecurityEntry, as_of: Date) -> bool {
        match self {
            StatementCut::Settled => effective_date(entry) <= as_of,
            StatementCut::Traded => entry.date <= as_of,
        }
    }
}

/// How the entries' quantity compares with the bank's (D.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantityMatch {
    /// The entries explain the bank's quantity (settled, or for a
    /// trade-based statement traded).
    Equal,
    /// The entries explain fewer units than the bank holds ("Your entries
    /// explain X of Y units"); `split` is a split (new, old) that would
    /// explain the rest.
    Fewer { entries: Decimal, bank: Decimal, split: Option<(u32, u32)> },
    /// The entries hold more units than the bank: a sale or transfer out
    /// may be missing.
    More { entries: Decimal, bank: Decimal },
    /// The bank no longer lists the position, but the entries hold some.
    NotListed { entries: Decimal },
}

/// Compares the entries' `ledger` quantities on a statement's day with the
/// bank's quantity on it (`None`: not listed).
pub fn quantity_match(ledger: LedgerQuantities, bank: Option<Decimal>) -> QuantityMatch {
    let entries = ledger.settled;
    let bank = bank.unwrap_or(Decimal::ZERO);
    if entries == bank || ledger.traded == bank {
        QuantityMatch::Equal
    } else if bank.is_zero() && entries.is_positive() {
        QuantityMatch::NotListed { entries }
    } else if entries < bank {
        QuantityMatch::Fewer { entries, bank, split: split_ratio(entries, bank) }
    } else {
        QuantityMatch::More { entries, bank }
    }
}

/// The split (new, old) that turns `entries` units into `bank` units, if
/// it is a simple one (old at most [`MAX_SUGGESTED_SPLIT_OLD`], new at
/// most [`MAX_SUGGESTED_SPLIT_NEW`]) that increases the units.
pub fn split_ratio(entries: Decimal, bank: Decimal) -> Option<(u32, u32)> {
    if !entries.is_positive() || bank <= entries {
        return None;
    }
    let (old, new) = aligned(entries, bank);
    let divisor = gcd(old, new);
    let (new, old) = (u32::try_from(new / divisor).ok()?, u32::try_from(old / divisor).ok()?);
    (old <= MAX_SUGGESTED_SPLIT_OLD && new <= MAX_SUGGESTED_SPLIT_NEW).then_some((new, old))
}

/// The day a suggested split took effect: of the bank's quantities of the
/// security per statement day (`history`, oldest first), the first day on
/// which it changed although no entry (by [`effective_date`], in
/// `movements`) took effect since the statement before.
pub fn split_date(history: &[(Date, Decimal)], movements: &[Date]) -> Option<Date> {
    history.windows(2).find_map(|pair| {
        let ((before, earlier), (day, later)) = (pair[0], pair[1]);
        let moved = movements.iter().any(|date| *date > before && *date <= day);
        (earlier != later && !moved).then_some(day)
    })
}

#[cfg(test)]
mod tests;
