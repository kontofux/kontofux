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
//   with the entries (they add up to its quantity). A statement may show a
//   trade some days late; then a later one has to agree. A sale no statement
//   counts yet needs the newest one to agree. A purchase missing after that
//   doesn't matter: the sale used older ones.
// - Adding up isn't enough, the oldest units have to be the oldest lots. The
//   last statement before the sale may not show more units than the entries,
//   and an entry the user added may not stand for units a statement from
//   before its day already showed: what was held long before, entered as of
//   today, would be sold last instead of first. Where no statement from
//   before its day tells, the user's units have to start the history. Nor
//   may a sale the user added stand for units that were gone before its day.
// - Units a corporate action moved while others were held (a split sent as a
//   delivery) change what every unit cost: no sale after it has a gain.
// - That a year had no sales is known if a statement from before the year
//   exists and the entries explain how the quantity changed since (purchases
//   missing from before don't matter), or add up to the newest one, and it
//   never fell in between without an entry. In the year an account was set
//   up, the bank's entries alone don't tell.
// - Without a bank's statement (a depot kept by hand), the entries are all
//   there is: they count, unless every one of them is from a bank, which
//   says nothing about what was before.

use std::collections::BTreeSet;

use super::calc::{self, Disposal, QuantityMatch, StatementCut};
use super::merge::MovementIndicator;
use super::uncounted::kind_number;
use super::{ledger, EntryKind, EntrySource, EntryState, PositionFigures, SecurityEntry, SnapshotSource};
use crate::extras::keys;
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

/// Days for which a statement may not show a trade yet.
const BOOKING_DAYS: i64 = 7;

/// The user's entries that may stand for something from before their day, by
/// the bank's statements.
struct Misdated {
    /// The day of the first purchase, transfer in or split among them.
    acquired: Option<Date>,
    /// The sales and transfers out among them, by id.
    disposed: Vec<(u64, Date)>,
}

/// The quantity a statement of the bank gives for a security on its day.
type Stated = (Date, Decimal);

/// One security's entries and what the bank's statements say about it.
pub(super) struct Record<'a> {
    /// The counted entries, in the order they took effect, each with the day
    /// it counts in a statement ([`calc::effective_date`]).
    entries: Vec<(&'a SecurityEntry, Date)>,
    /// The bank's statements that tell about it, oldest first.
    statements: Vec<Stated>,
    /// The user keeps the position: the newest snapshot that tells about it
    /// isn't a bank's (or there is none), and not all entries are a bank's.
    kept_by_user: bool,
    /// Not all entries are a bank's as it sent them.
    has_own_entries: bool,
    /// The days of the bank's corporate actions the user left out.
    left_out_actions: Vec<Date>,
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
        let has_own_entries = !only_from_bank(of_security());
        let entries = ledger::counted_in_order(of_security());
        Record {
            entries: entries.into_iter().map(|entry| (entry, calc::effective_date(entry))).collect(),
            statements,
            kept_by_user: !from_bank && has_own_entries,
            has_own_entries,
            left_out_actions: of_security()
                .filter(|entry| entry.state == EntryState::Excluded && is_corporate_action(entry))
                .map(|entry| entry.date)
                .collect(),
        }
    }

    /// What the entries make of `held` that the statement of `to` counts by
    /// `cut` and the one of `from`, if any, doesn't.
    fn moved(&self, cut: StatementCut, held: Decimal, from: Option<Date>, to: Date) -> Option<Decimal> {
        self.entries
            .iter()
            .filter(|(entry, effective)| {
                let day = match cut {
                    StatementCut::Settled => *effective,
                    StatementCut::Traded => entry.date,
                };
                day <= to && from.is_none_or(|from| day > from)
            })
            .try_fold(held, |held, (entry, _)| ledger::moved(held, &entry.kind).ok())
    }

    /// The cut by which the entries explain how the quantity became that of
    /// the statement `to`, from the one of the statement `from` (`None`:
    /// from nothing); `None` if they don't.
    fn explained(&self, from: Option<Stated>, to: Stated) -> Option<StatementCut> {
        let (day, held) = from.map_or((None, Decimal::ZERO), |(day, held)| (Some(day), held));
        [StatementCut::Settled, StatementCut::Traded]
            .into_iter()
            .find(|cut| self.moved(*cut, held, day, to.0) == Some(to.1))
    }

    /// Whether the entries add up to the quantity of the statement.
    fn agrees(&self, statement: Stated) -> bool {
        self.explained(None, statement).is_some()
    }

    /// Whether the entries add up to the quantity of the statement, maybe
    /// without the newest trades: it may show those some days late.
    fn fits(&self, statement: Stated) -> bool {
        let (as_of, quantity) = statement;
        let recent = as_of.add_days(-BOOKING_DAYS);
        let mut held = Some(Decimal::ZERO);
        self.agrees(statement)
            || self.entries.iter().filter(|(entry, _)| entry.date <= as_of).any(|(entry, _)| {
                let without = entry.date > recent && held == Some(quantity);
                held = held.and_then(|held| ledger::moved(held, &entry.kind).ok());
                without
            })
    }

    /// Whether the bank held units on the day of `statement` that the
    /// entries lack.
    fn lacks_units(&self, statement: Stated) -> bool {
        let traded = self.moved(StatementCut::Traded, Decimal::ZERO, None, statement.0);
        !self.fits(statement) && traded.is_none_or(|traded| traded < statement.1)
    }

    /// [`Self::lacks_units`] without allowing for trades booked late, for
    /// judging the day of an entry of the user's: units missing for long may
    /// equal the newest trade by chance, and no later statement would tell.
    fn lacks_units_strictly(&self, statement: Stated) -> bool {
        let traded = self.moved(StatementCut::Traded, Decimal::ZERO, None, statement.0);
        !self.agrees(statement) && traded.is_none_or(|traded| traded < statement.1)
    }

    /// Whether the entries held units on the day of `statement` that the
    /// bank no longer did; as strict.
    fn lacks_disposal_strictly(&self, statement: Stated) -> bool {
        let traded = self.moved(StatementCut::Traded, Decimal::ZERO, None, statement.0);
        !self.agrees(statement) && traded.is_none_or(|traded| traded > statement.1)
    }

    /// The last statement of a day before `date`.
    fn last_before(&self, date: Date) -> Option<Stated> {
        self.statements.partition_point(|(as_of, _)| *as_of < date).checked_sub(1).map(|index| self.statements[index])
    }

    /// Whether the entries hold everything `sale` may have sold, the oldest
    /// first; `misdated` are the user's entries that may be older than they
    /// say.
    fn confirms(&self, sale: &SecurityEntry, misdated: &Misdated) -> bool {
        let before_sale = self.entries.iter().map(|(entry, _)| *entry).take_while(|entry| entry.id != sale.id);
        if reshaped(before_sale, |_| true)
            || self.last_before(sale.date).is_some_and(|statement| self.lacks_units(statement))
        {
            return false;
        }
        let Some(agreed) = self.agreed_on(sale) else { return false };
        let counted = |date: Date| agreed.is_none_or(|agreed| date <= agreed);
        !misdated.acquired.is_some_and(counted)
            && !misdated.disposed.iter().any(|(id, date)| *id != sale.id && *date >= sale.date && counted(*date))
    }

    /// The day of the statement that shows that the entries add up after
    /// `sale` (`Some(None)`: no statement counts the sale yet, but nothing
    /// speaks against them); `None` if they may not.
    fn agreed_on(&self, sale: &SecurityEntry) -> Option<Option<Date>> {
        // No statement before its trade date counts it.
        let earliest = self.statements.partition_point(|(as_of, _)| *as_of < sale.date);
        let counting = (earliest..self.statements.len()).find(|&index| {
            let statement = self.statements[index];
            self.explained(None, statement).unwrap_or(StatementCut::Settled).counts(sale, statement.0)
        });
        let Some(first) = counting else {
            let agrees = self.kept_by_user || self.statements.last().is_some_and(|newest| self.agrees(*newest));
            return agrees.then_some(None);
        };
        // Up to the first that agrees, each has to fit.
        let decisive = self.statements[first..].iter().find(|s| self.agrees(**s) || !self.fits(**s))?;
        self.agrees(*decisive).then_some(Some(decisive.0))
    }

    /// The user's entries that may stand for something from before their
    /// day.
    fn misdated(&self) -> Misdated {
        let own = |entry: &SecurityEntry| entry.source == EntrySource::Manual;
        let disposal = |entry: &SecurityEntry| matches!(entry.kind, EntryKind::Sell(_) | EntryKind::TransferOut { .. });
        let acquisitions: Vec<&SecurityEntry> =
            self.entries.iter().map(|(entry, _)| *entry).filter(|entry| !disposal(entry)).collect();
        let acquired = (0..acquisitions.len())
            .find(|&index| own(acquisitions[index]) && self.may_be_older(&acquisitions[..index], acquisitions[index]))
            .map(|index| acquisitions[index].date);
        let gone = |entry: &&SecurityEntry| {
            own(entry)
                && disposal(entry)
                && self.last_before(entry.date).is_some_and(|statement| self.lacks_disposal_strictly(statement))
        };
        let disposed =
            self.entries.iter().map(|(entry, _)| *entry).filter(gone).map(|entry| (entry.id, entry.date)).collect();
        Misdated { acquired, disposed }
    }

    /// Whether the units of the user's `entry` may have been there before
    /// some of the `earlier` ones (the purchases, transfers in and splits
    /// that took effect before it).
    fn may_be_older(&self, earlier: &[&SecurityEntry], entry: &SecurityEntry) -> bool {
        let (Some(oldest), Some(newest)) = (earlier.first(), earlier.last()) else { return false };
        let Some(statement) = self.last_before(entry.date) else {
            return oldest.source != EntrySource::Manual && !self.replaces_action(entry);
        };
        if !self.lacks_units_strictly(statement) {
            return false;
        }
        // They came in after the last statement that didn't show them.
        let without = self.statements.iter().rev().filter(|(as_of, _)| *as_of < statement.0);
        let without = without.copied().find(|statement| !self.lacks_units_strictly(*statement));
        without.is_none_or(|(as_of, _)| newest.date > as_of)
    }

    /// Whether the user's `entry` is the split they entered for a corporate
    /// action of the bank's that they left out: that one tells its day.
    fn replaces_action(&self, entry: &SecurityEntry) -> bool {
        matches!(entry.kind, EntryKind::Split { .. })
            && self.left_out_actions.iter().any(|day| day.days_until(entry.date).abs() <= BOOKING_DAYS)
    }

    /// Forgets what the sales among `disposals` cost and earned where the
    /// entries may lack what they sold.
    pub(super) fn clear_unconfirmed(&self, disposals: &mut [Disposal]) {
        let misdated = self.misdated();
        for disposal in disposals.iter_mut().filter(|disposal| disposal.sale && disposal.gain.is_some()) {
            let sale = self.entries.iter().find(|(entry, _)| entry.id == disposal.entry_id);
            if !sale.is_some_and(|(sale, _)| self.confirms(sale, &misdated)) {
                (disposal.cost, disposal.gain) = (None, None);
            }
        }
    }

    /// Whether the quantity fell by the statement `pair[1]` without an entry
    /// that explains it.
    fn fell(&self, pair: &[Stated]) -> bool {
        pair[1].1 < pair[0].1 && self.explained(Some(pair[0]), pair[1]).is_none()
    }

    /// Whether a sale in the year that begins on `start` would be among the
    /// entries.
    fn knows_sales_since(&self, start: Date) -> bool {
        let Some(&newest) = self.statements.last() else { return self.kept_by_user };
        // The last statement before the year, if any, and those since.
        let before = self.statements.partition_point(|(as_of, _)| *as_of < start).checked_sub(1);
        let explained = match before {
            Some(before) => self.agrees(newest) || self.explained(Some(self.statements[before]), newest).is_some(),
            // The bank may have sent no sale from before the account was set
            // up; a user who completed the entries knows.
            None => self.has_own_entries && self.agrees(newest),
        };
        explained && !self.statements[before.unwrap_or(0)..].windows(2).any(|pair| self.fell(pair))
    }

    /// Whether units went away without an entry after the entries last
    /// agreed with the bank: a sale is missing. (Before that, a statement
    /// may have counted one on another day.)
    fn lost_units(&self) -> bool {
        let agreed = self.statements.iter().rposition(|statement| self.agrees(*statement));
        agreed.is_some_and(|agreed| self.statements[agreed..].windows(2).any(|pair| self.fell(pair)))
    }

    /// Whether the entries once added up to what the bank held.
    pub(super) fn agreed_once(&self) -> bool {
        self.statements.iter().any(|statement| self.agrees(*statement))
    }

    /// The day after which, and the day by which, units the entries lack
    /// came in: the last statement the entries agree with and the one after
    /// it. `None` if none agrees, or the newest does.
    pub(super) fn lacking_since(&self) -> Option<(Date, Date)> {
        let agreed = self.statements.iter().rposition(|statement| self.agrees(*statement))?;
        Some((self.statements[agreed].0, self.statements.get(agreed + 1)?.0))
    }
}

/// Whether the bank sent `entry` as the movement of a corporate action.
fn is_corporate_action(entry: &SecurityEntry) -> bool {
    entry.extras.get(keys::MOVEMENT_KIND) == Some(kind_number(MovementIndicator::CorporateAction))
}

/// Whether a corporate action the bank sent as a movement `counts`, one that
/// moved units while others were held: the lots of `entries` (one security's,
/// in the order they took effect) then have the wrong cost each. Once nothing
/// is held, lots start anew.
pub(super) fn reshaped<'a>(
    entries: impl IntoIterator<Item = &'a SecurityEntry>,
    counts: impl Fn(&EntryKind) -> bool,
) -> bool {
    let (mut held, mut reshaped) = (Decimal::ZERO, false);
    for entry in entries {
        reshaped |= !held.is_zero() && is_corporate_action(entry) && counts(&entry.kind);
        let Ok(after) = ledger::moved(held, &entry.kind) else { return true };
        held = after;
        reshaped &= !held.is_zero();
    }
    reshaped
}

impl Database {
    /// What the sales of the position `figures` of the depot `account_id`
    /// earned: all of them, and those of the calendar year `year`.
    pub fn position_realised(&self, account_id: u64, figures: &PositionFigures, year: i32) -> (Realised, Realised) {
        let record = Record::of(self, account_id, figures.security_id);
        let lacks_sale =
            matches!(figures.quantity_match, Some(QuantityMatch::More { .. } | QuantityMatch::NotListed { .. }));
        let known = |gain: Option<Money>| match gain {
            Some(gain) if !lacks_sale && !record.lost_units() => Realised::Known(gain),
            _ => Realised::Unknown,
        };
        let sold = figures.ledger.disposals.iter().any(|disposal| disposal.sale);
        let total = if sold { known(figures.ledger.realised_gain().ok().flatten()) } else { Realised::NoSales };
        let this_year = match figures.ledger.realised_gain_by_year().map(|years| years.get(&year).copied()) {
            Ok(Some(gain)) => known(gain),
            Ok(None) => match Date::new(year, 1, 1) {
                Some(start) if record.knows_sales_since(start) => Realised::NoSales,
                _ => Realised::Unknown,
            },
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

    /// The day of the first statement of the depot `account_id`, if a bank
    /// made it in the calendar year `year`: a sale from earlier in the year,
    /// of a security held no more, may be missing.
    pub fn depot_known_since(&self, account_id: u64, year: i32) -> Option<Date> {
        let first = self.depot_snapshots(account_id).into_iter().next()?;
        (first.source == SnapshotSource::Bank && first.as_of >= Date::new(year, 1, 1)?).then_some(first.as_of)
    }
}

#[cfg(test)]
mod tests;
