/* depot/change.rs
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

// How a depot's value changed over a period, and how much of that the
// securities gained or lost (design: docs/architecture.md, "Securities
// accounts").
//
// From the depot's statements with a total: `V0` on `t0`, the newest on or
// before the day before the period (at most `START_TOLERANCE_DAYS` earlier),
// and `V1` on `t1`, the newest up to its last day. `F` is what the trades
// the statement of `t1` counts and the one of `t0` doesn't cost (their
// settlements, else the linked payment's amount; purchases less sales). The
// securities gained `V1 - V0 - F`. Fees and taxes inside a settlement lower
// it; dividends are no part of it (they are income on a cash account).
//
// Nothing is estimated: where a figure can't be known, the reason is given
// instead. A statement that didn't arrive complete, no total before the
// period (unless the entries since then explain everything it holds, from
// nothing) or none since its start leave the value change unknown. Entries
// that don't explain how each quantity changed between the two statements
// (the bank sends only holdings, a spin-off), securities transferred in or
// out (their value that day isn't known; their cost isn't it) and a trade
// without its amount leave the gain unknown. Only the difference between
// the two statements is checked, so purchases missing from long ago don't
// matter.

use std::collections::{BTreeMap, BTreeSet};

use super::calc::{self, StatementCut};
use super::{ledger, DepotSnapshot, EntryKind, EntryState, SecurityEntry};
use crate::{Currency, Date, Decimal, Money, MoneyError};

/// How many days before a period its earlier statement may be.
pub const START_TOLERANCE_DAYS: i64 = 14;

/// What a change needs of one statement of holdings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub as_of: Date,
    pub total: Option<Money>,
    pub incomplete: bool,
    /// The quantity of each security it lists.
    pub quantities: BTreeMap<u64, Decimal>,
}

impl Statement {
    pub fn of(snapshot: &DepotSnapshot) -> Statement {
        Statement {
            as_of: snapshot.as_of,
            total: snapshot.total,
            incomplete: snapshot.incomplete,
            quantities: snapshot
                .positions
                .iter()
                .map(|position| (position.security_id, position.quantity.value))
                .collect(),
        }
    }
}

/// Why a depot's figure for a period isn't known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// No statement with a total in the days before the period.
    NoEarlierValue,
    /// No statement with a total since the period began (`None`: none at
    /// all); the day of the newest before.
    NoNewPrices(Option<Date>),
    /// One of the two statements didn't arrive complete.
    Incomplete,
    /// The entries don't explain how the quantity of a security changed
    /// between the two statements.
    Unexplained,
    /// Securities were transferred in or out.
    Transferred,
    /// A purchase or sale has no amount and no linked payment.
    AmountMissing,
    /// The amounts are in different currencies.
    Currencies,
    /// A sum is too large.
    Overflow,
}

/// The depot's value at both ends of a period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Values {
    pub start: Money,
    /// The day of `start`'s statement; `None` if it held nothing then.
    pub start_day: Option<Date>,
    pub end: Money,
    /// The day of `end`'s statement; `None` for a depot that never held
    /// anything.
    pub end_day: Option<Date>,
    /// What the trades between `start`'s statement and the period's first
    /// day cost (purchases less sales): they are no part of the period.
    pub before: Money,
}

impl Values {
    /// The depot's part of the period's change: `end - start - before`.
    pub fn change(&self) -> Result<Money, Unknown> {
        let minor = i128::from(self.end.minor()) - i128::from(self.start.minor()) - i128::from(self.before.minor());
        Money::from_minor_i128(minor, self.end.currency()).map_err(|_| Unknown::Overflow)
    }
}

/// What the securities did between the two statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trades {
    /// What the purchases cost.
    pub bought: Money,
    /// What the sales brought.
    pub sold: Money,
    /// `end - start - (bought - sold)`.
    pub gain: Money,
}

/// A depot's change over a period (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepotChange {
    pub values: Result<Values, Unknown>,
    pub trades: Result<Trades, Unknown>,
}

impl DepotChange {
    fn unknown(reason: Unknown) -> DepotChange {
        DepotChange { values: Err(reason), trades: Err(reason) }
    }
}

/// The change of a depot from `start` to `end` (both inclusive): its
/// `statements` (oldest first), its `entries` and the amount (a magnitude)
/// of the payment linked to a transaction, if known.
pub fn securities_change(
    statements: &[Statement],
    entries: &[SecurityEntry],
    payment: &dyn Fn(u64) -> Option<Money>,
    start: Date,
    end: Date,
) -> DepotChange {
    let counted: Vec<&SecurityEntry> =
        ledger::counted_in_order(entries.iter().filter(|entry| entry.state == EntryState::Counted));
    if statements.is_empty() && counted.is_empty() {
        // A depot that never held anything.
        let zero = Money::zero(Currency::EUR);
        let values = Values { start: zero, start_day: None, end: zero, end_day: None, before: zero };
        return DepotChange { values: Ok(values), trades: Ok(Trades { bought: zero, sold: zero, gain: zero }) };
    }
    let valued = |statement: &&Statement| statement.total.is_some();
    let before = start.add_days(-1);
    let Some(last) = statements.iter().filter(valued).rfind(|statement| statement.as_of <= end) else {
        return DepotChange::unknown(Unknown::NoNewPrices(None));
    };
    if last.as_of < start {
        return DepotChange::unknown(Unknown::NoNewPrices(Some(last.as_of)));
    }
    let first = statements.iter().filter(valued).rfind(|statement| statement.as_of <= before);
    let first = match first {
        Some(first) if first.as_of >= start.add_days(-START_TOLERANCE_DAYS) => Some(first),
        _ if held_nothing_before(statements, &counted, first, start) => None,
        _ => return DepotChange::unknown(Unknown::NoEarlierValue),
    };
    if last.incomplete || first.is_some_and(|first| first.incomplete) {
        return DepotChange::unknown(Unknown::Incomplete);
    }
    let Some(end_value) = last.total else { return DepotChange::unknown(Unknown::NoNewPrices(None)) };
    let start_value = first.and_then(|first| first.total).unwrap_or(Money::zero(end_value.currency()));
    if start_value.currency() != end_value.currency() {
        return DepotChange::unknown(Unknown::Currencies);
    }
    let mut values = Values {
        start: start_value,
        start_day: first.map(|first| first.as_of),
        end: end_value,
        end_day: Some(last.as_of),
        before: Money::zero(end_value.currency()),
    };
    let empty = BTreeMap::new();
    let from = first.map_or(&empty, |first| &first.quantities);
    let window = between(from, first.map(|first| first.as_of), last, &counted);
    // Trades that may have taken effect after the earlier statement and
    // before the period: their cost is no part of its change.
    let early = first.is_some_and(|first| {
        counted.iter().any(|entry| {
            let (traded, settled) = (entry.date, calc::effective_date(entry));
            traded.max(settled) > first.as_of && traded.min(settled) < start
        })
    });
    if early {
        let net = window.as_ref().map_err(|reason| *reason).and_then(|window| {
            let early_trades: Vec<&SecurityEntry> =
                window.iter().filter(|(entry, cut)| cut.counts(entry, before)).map(|(entry, _)| *entry).collect();
            net_cost(&early_trades, end_value.currency(), payment)
        });
        match net {
            Ok(net) => values.before = net,
            Err(reason) => return DepotChange::unknown(reason),
        }
    }
    let trades = window.and_then(|window| {
        let entries: Vec<&SecurityEntry> = window.iter().map(|(entry, _)| *entry).collect();
        trades(&entries, values, payment)
    });
    DepotChange { values: Ok(values), trades }
}

/// Whether the depot held nothing before `start`: no earlier statement
/// (`earlier`, the newest with a total) lists anything and no entry before
/// `start` is counted, and the entries since explain everything the newest
/// statement holds.
fn held_nothing_before(
    statements: &[Statement],
    counted: &[&SecurityEntry],
    earlier: Option<&Statement>,
    start: Date,
) -> bool {
    let listed_before = statements
        .iter()
        .filter(|statement| statement.as_of < start)
        .any(|statement| statement.quantities.values().any(|quantity| !quantity.is_zero()));
    let earlier_value = earlier.and_then(|statement| statement.total).is_some_and(|total| !total.is_zero());
    !listed_before && !earlier_value && counted.iter().all(|entry| entry.date >= start)
}

/// The counted entries that took effect between the statements of `from_day`
/// (`None`: from nothing, holding `from`) and `to`, if they explain how
/// every quantity changed: per security, by the cut its quantities show.
fn between<'a>(
    from: &BTreeMap<u64, Decimal>,
    from_day: Option<Date>,
    to: &Statement,
    counted: &[&'a SecurityEntry],
) -> Result<Vec<(&'a SecurityEntry, StatementCut)>, Unknown> {
    let securities: BTreeSet<u64> =
        from.keys().chain(to.quantities.keys()).copied().chain(counted.iter().map(|entry| entry.security_id)).collect();
    let mut window = Vec::new();
    for security in securities {
        let held = from.get(&security).copied().unwrap_or(Decimal::ZERO);
        let wanted = to.quantities.get(&security).copied().unwrap_or(Decimal::ZERO);
        let explained = [StatementCut::Settled, StatementCut::Traded].into_iter().find_map(|cut| {
            let moved: Vec<&SecurityEntry> = counted
                .iter()
                .copied()
                .filter(|entry| entry.security_id == security)
                .filter(|entry| cut.counts(entry, to.as_of) && from_day.is_none_or(|day| !cut.counts(entry, day)))
                .collect();
            let mut holdings = ledger::Holdings::from([(security, held)]);
            for entry in &moved {
                ledger::apply(&mut holdings, entry).ok()?;
            }
            (holdings.get(&security).copied().unwrap_or(Decimal::ZERO) == wanted)
                .then(|| moved.into_iter().map(|entry| (entry, cut)).collect::<Vec<_>>())
        });
        window.extend(explained.ok_or(Unknown::Unexplained)?);
    }
    Ok(window)
}

/// What the trades in `window` cost and brought, and the gain from
/// `values`.
fn trades(
    window: &[&SecurityEntry],
    values: Values,
    payment: &dyn Fn(u64) -> Option<Money>,
) -> Result<Trades, Unknown> {
    let currency = values.end.currency();
    let (bought, sold) = sums(window, currency, payment)?;
    let gain = i128::from(values.end.minor()) - i128::from(values.start.minor()) - (bought - sold);
    let money = |minor: i128| Money::from_minor_i128(minor, currency).map_err(|_: MoneyError| Unknown::Overflow);
    Ok(Trades { bought: money(bought)?, sold: money(sold)?, gain: money(gain)? })
}

/// What the purchases in `entries` cost and the sales brought, in minor
/// units of `currency`.
fn sums(
    entries: &[&SecurityEntry],
    currency: Currency,
    payment: &dyn Fn(u64) -> Option<Money>,
) -> Result<(i128, i128), Unknown> {
    let (mut bought, mut sold) = (0i128, 0i128);
    for entry in entries {
        let (trade, total) = match &entry.kind {
            EntryKind::Buy(trade) => (trade, &mut bought),
            EntryKind::Sell(trade) => (trade, &mut sold),
            EntryKind::TransferIn { .. } | EntryKind::TransferOut { .. } => return Err(Unknown::Transferred),
            EntryKind::Split { .. } => continue,
        };
        let amount =
            trade.settlement.or_else(|| entry.payment.transaction().and_then(payment)).ok_or(Unknown::AmountMissing)?;
        if amount.currency() != currency {
            return Err(Unknown::Currencies);
        }
        *total += i128::from(amount.minor());
    }
    Ok((bought, sold))
}

/// Purchases less sales of `entries`.
fn net_cost(
    entries: &[&SecurityEntry],
    currency: Currency,
    payment: &dyn Fn(u64) -> Option<Money>,
) -> Result<Money, Unknown> {
    let (bought, sold) = sums(entries, currency, payment)?;
    Money::from_minor_i128(bought - sold, currency).map_err(|_| Unknown::Overflow)
}

#[cfg(test)]
mod tests;
