/* depot/confirmed.rs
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

// What a depot realised, as far as it can be known (pure but for the
// `Database` methods).
//
// The first-in, first-out lots tell what a sale earned only if the entries
// hold every purchase from before it. A bank sends the movements of about
// the last three months, so of a savings plan that runs for years Kontofux
// knows the latest purchases only, and would take a sale's cost from the
// wrong ones. What the depot really held, the bank's statements say:
//
// - A sale's gain counts if the first statement that counts the sale agrees
//   with the entries (they add up to its quantity), or a later one does
//   without an entry traded in between: a statement may count a trade on
//   another day than its settlement date. (With one, say what the user had
//   before, entered as of today, the entries lacked it when the sale was
//   made.) A sale no statement counts yet needs the newest one to agree. A
//   purchase missing after that doesn't matter: the sale used older ones.
// - That a year had no sales is known if the newest statement agrees, or if
//   the entries explain how the quantity changed since the last statement
//   before the year (purchases missing from before don't matter), and it
//   never fell in between without an entry.
// - Without a bank's statement (a depot kept by hand), the entries are all
//   there is: they count, unless every one of them is from a bank, which
//   says nothing about what was before.

use std::collections::BTreeSet;

use super::calc::{Disposal, QuantityMatch, StatementCut};
use super::{ledger, EntrySource, EntryState, PositionFigures, SecurityEntry, SnapshotSource};
use crate::{Database, Date, Decimal, Money};

/// What sales earned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Realised {
    /// There were no sales.
    NoSales,
    Known(Money),
    /// The gain of a sale isn't known, or sales may be missing.
    Unknown,
}

/// Whether none of a position's `entries` is the user's: made by them, or
/// left out by them.
pub(super) fn only_from_bank<'a>(entries: impl IntoIterator<Item = &'a SecurityEntry>) -> bool {
    entries.into_iter().all(|entry| entry.source != EntrySource::Manual && entry.state != EntryState::Excluded)
}

/// The quantity a statement of the bank gives for a security on its day.
type Stated = (Date, Decimal);

/// One security's entries and what the bank's statements say about it.
pub(super) struct Record<'a> {
    security_id: u64,
    /// The counted entries, in the order they took effect.
    entries: Vec<&'a SecurityEntry>,
    /// The bank's statements that tell about it, oldest first.
    statements: Vec<Stated>,
    /// The user keeps the position: the newest snapshot that tells about it
    /// isn't a bank's (or there is none), and not all entries are a bank's.
    kept_by_user: bool,
}

impl<'a> Record<'a> {
    pub(super) fn of(database: &'a Database, account_id: u64, security_id: u64) -> Record<'a> {
        let of_security = || database.security_entries(account_id).filter(|entry| entry.security_id == security_id);
        let from_bank =
            database.position_statement(account_id, security_id).is_some_and(|s| s.source == SnapshotSource::Bank);
        let statements = database
            .depot_snapshots(account_id)
            .into_iter()
            .filter(|snapshot| snapshot.source == SnapshotSource::Bank)
            .filter_map(|snapshot| {
                let listed = snapshot.positions.iter().find(|position| position.security_id == security_id);
                match listed {
                    Some(position) => Some((snapshot.as_of, position.quantity.value)),
                    // An incomplete one says nothing about what it lacks.
                    None => (!snapshot.incomplete).then_some((snapshot.as_of, Decimal::ZERO)),
                }
            })
            .collect();
        Record {
            security_id,
            entries: ledger::counted_in_order(of_security()),
            statements,
            kept_by_user: !from_bank && !only_from_bank(of_security()),
        }
    }

    /// The cut by which the entries explain how the quantity became that of
    /// the statement `to`, from the one of the statement `from` (`None`:
    /// from nothing); `None` if they don't.
    fn explained(&self, from: Option<Stated>, to: Stated) -> Option<StatementCut> {
        [StatementCut::Settled, StatementCut::Traded].into_iter().find(|cut| {
            let mut holdings =
                ledger::Holdings::from([(self.security_id, from.map_or(Decimal::ZERO, |(_, quantity)| quantity))]);
            let mut moved = self
                .entries
                .iter()
                .filter(|entry| cut.counts(entry, to.0) && from.is_none_or(|(day, _)| !cut.counts(entry, day)));
            moved.all(|entry| ledger::apply(&mut holdings, entry).is_ok())
                && holdings.get(&self.security_id) == Some(&to.1)
        })
    }

    /// Whether the entries add up to the quantity of the statement.
    fn agrees(&self, statement: Stated) -> bool {
        self.explained(None, statement).is_some()
    }

    /// Whether the entries hold everything `sale` may have sold.
    fn confirms(&self, sale: &SecurityEntry) -> bool {
        // No statement before its trade date counts it.
        let earliest = self.statements.partition_point(|(as_of, _)| *as_of < sale.date);
        let counting = (earliest..self.statements.len()).find(|&index| {
            let statement = self.statements[index];
            self.explained(None, statement).unwrap_or(StatementCut::Settled).counts(sale, statement.0)
        });
        let Some(first) = counting else {
            return self.kept_by_user || self.statements.last().is_some_and(|newest| self.agrees(*newest));
        };
        let (since, _) = self.statements[first];
        let next_trade = self.entries.iter().map(|entry| entry.date).find(|date| *date > since);
        self.statements[first..]
            .iter()
            .take_while(|(as_of, _)| next_trade.is_none_or(|traded| *as_of < traded))
            .any(|statement| self.agrees(*statement))
    }

    /// Forgets what the sales among `disposals` cost and earned where the
    /// entries may lack what they sold.
    pub(super) fn clear_unconfirmed(&self, disposals: &mut [Disposal]) {
        for disposal in disposals.iter_mut().filter(|disposal| disposal.sale && disposal.gain.is_some()) {
            let sale = self.entries.iter().find(|entry| entry.id == disposal.entry_id);
            if !sale.is_some_and(|sale| self.confirms(sale)) {
                (disposal.cost, disposal.gain) = (None, None);
            }
        }
    }

    /// Whether a sale in the year that begins on `start` would be among the
    /// entries.
    fn knows_sales_since(&self, start: Date) -> bool {
        if self.kept_by_user {
            return true;
        }
        let Some(&newest) = self.statements.last() else { return false };
        // The last statement before the year, if any, and those since.
        let before = self.statements.partition_point(|(as_of, _)| *as_of < start).checked_sub(1);
        let explained = self.agrees(newest)
            || before.is_some_and(|before| self.explained(Some(self.statements[before]), newest).is_some());
        let fell = |pair: &[Stated]| pair[1].1 < pair[0].1 && self.explained(Some(pair[0]), pair[1]).is_none();
        explained && !self.statements[before.unwrap_or(0)..].windows(2).any(fell)
    }
}

impl Database {
    /// What the sales of the position `figures` of the depot `account_id`
    /// earned: all of them, and those of the calendar year `year`.
    pub fn position_realised(&self, account_id: u64, figures: &PositionFigures, year: i32) -> (Realised, Realised) {
        let lacks_sale =
            matches!(figures.quantity_match, Some(QuantityMatch::More { .. } | QuantityMatch::NotListed { .. }));
        let known = |gain: Option<Money>| match gain {
            Some(gain) if !lacks_sale => Realised::Known(gain),
            _ => Realised::Unknown,
        };
        let sold = figures.ledger.disposals.iter().any(|disposal| disposal.sale);
        let total = if sold { known(figures.ledger.realised_gain().ok().flatten()) } else { Realised::NoSales };
        let this_year = match figures.ledger.realised_gain_by_year().map(|years| years.get(&year).copied()) {
            Ok(Some(gain)) => known(gain),
            Ok(None) => {
                let record = Record::of(self, account_id, figures.security_id);
                match Date::new(year, 1, 1) {
                    Some(start) if record.knows_sales_since(start) => Realised::NoSales,
                    _ => Realised::Unknown,
                }
            }
            Err(_) => Realised::Unknown,
        };
        (total, this_year)
    }

    /// How many securities the bank's statements of the depot `account_id`
    /// listed in the calendar year `year` (or last before it) that have no
    /// figures any more ([`Self::depot_position_ids`]): the depot held them,
    /// but the bank sent no sale of them.
    pub fn securities_gone(&self, account_id: u64, year: i32) -> usize {
        let Some(start) = Date::new(year, 1, 1) else { return 0 };
        let mut snapshots = self.depot_snapshots(account_id);
        snapshots.retain(|snapshot| snapshot.source == SnapshotSource::Bank);
        let before = snapshots.partition_point(|snapshot| snapshot.as_of < start).saturating_sub(1);
        let listed: BTreeSet<u64> = snapshots[before..]
            .iter()
            .flat_map(|snapshot| &snapshot.positions)
            .filter(|position| !position.quantity.value.is_zero())
            .map(|position| position.security_id)
            .collect();
        let shown: BTreeSet<u64> = self.depot_position_ids(account_id).into_iter().collect();
        listed.difference(&shown).count()
    }
}

#[cfg(test)]
mod tests;
