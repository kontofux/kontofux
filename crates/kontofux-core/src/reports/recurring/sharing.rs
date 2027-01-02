/* sharing.rs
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

// Which mark a payment belongs to where several could take it: contracts with
// one payee whose amounts are close to each other. Payments are shared out one
// to one per cycle, by the smallest total difference from what each mark has
// learned, looking half a cycle ahead: a mark leaves a payment to another only
// where that one takes it.

use std::cmp::Reverse;
use std::collections::HashMap;

use super::marked::{magnitude, near_amount, Mark};
use super::{Occurrence, MAX_LATE_DAYS};
use crate::Date;

/// More than all amounts together can be apart.
const NOT_DUE: i128 = 1 << 80;

/// A mark while payments are shared out.
struct Sharer<'a> {
    /// Its place among the marks.
    index: usize,
    mark: &'a Mark<'a>,
    /// Its last day, for one that another mark continues.
    stops: Option<Date>,
    /// The amount it has learned so far.
    amount: i128,
    /// The day of its latest payment so far, without any in between.
    last: Option<Date>,
}

impl Sharer<'_> {
    /// How far the amount of `o` is from what it learned; `None` if `o` can't
    /// be its payment on any day.
    fn apart(&self, o: &Occurrence) -> Option<i128> {
        let typed = i128::from(self.mark.marked.key.amount.minor());
        let about = near_amount(o, typed) || near_amount(o, self.amount);
        let runs = self.stops.is_none_or(|stops| o.date <= stops);
        // The names come last, as comparing them costs most.
        (about && runs && self.mark.is_to_its_payee(o)).then(|| (magnitude(o) - self.amount).abs())
    }

    /// Whether `o` comes long enough after its latest payment (and before the
    /// one it was marked on) to be the one of another cycle.
    fn is_in_time(&self, o: &Occurrence) -> bool {
        let enough = |from: Date, to: Date| from.days_until(to) * 4 >= self.mark.marked.cadence.days() * 3;
        self.last.is_none_or(|last| enough(last, o.date))
            && self.mark.anchor.is_none_or(|anchor| o.date > anchor.date || enough(o.date, anchor.date))
    }

    /// What it costs to take `o` for its next payment; `None` if it can't be
    /// that one. One that isn't due yet comes after all that are. After a late
    /// payment, the next one of the same amount may come early; a mark of that
    /// amount it is in time for comes first.
    fn cost(&self, o: &Occurrence) -> Option<i128> {
        let apart = self.apart(o)?;
        let cadence = self.mark.marked.cadence;
        let early = cadence.grace_days().min(MAX_LATE_DAYS);
        let is_due = self.last.is_none_or(|last| last.days_until(o.date) >= cadence.days() - early);
        let apart = match (self.is_in_time(o), apart) {
            (true, apart) => apart,
            (false, 0) => 1,
            (false, _) => return None,
        };
        Some(if is_due { apart } else { apart + NOT_DUE })
    }

    fn take(&mut self, o: &Occurrence) {
        // One more in between doesn't move the day it is paid on.
        if self.is_in_time(o) {
            self.last = Some(o.date);
        }
        // Before the payment it was marked on, the user's amount counts.
        if self.mark.anchor.is_none_or(|anchor| o.date > anchor.date) {
            self.amount = magnitude(o);
        }
    }
}

/// By payment of `payments` (by date), the mark that takes it, of `marks` (the
/// first ones first, each with its last day if another mark continues it).
/// One left over goes to the mark with the nearest amount. Payments left out are
/// for whichever mark takes them.
pub(super) fn share(payments: &[&Occurrence], marks: &[(usize, &Mark, Option<Date>)]) -> HashMap<u64, usize> {
    let mut sharers: Vec<Sharer> = marks
        .iter()
        .map(|&(index, mark, stops)| {
            let amount = i128::from(mark.marked.key.amount.minor());
            Sharer { index, mark, stops, amount, last: None }
        })
        .collect();
    // The ones that look ahead furthest first.
    let mut by_cadence: Vec<usize> = (0..sharers.len()).collect();
    by_cadence.sort_by_key(|&index| Reverse(sharers[index].mark.marked.cadence.days()));
    let is_marked: Vec<bool> = payments.iter().map(|o| sharers.iter().any(|sharer| sharer.mark.is_anchor(o))).collect();
    let mut shared = HashMap::new();
    for (at, o) in payments.iter().enumerate() {
        if is_marked[at] {
            if let Some(sharer) = sharers.iter_mut().find(|sharer| sharer.mark.is_anchor(o)) {
                sharer.last = Some(o.date);
                sharer.amount = i128::from(sharer.mark.marked.key.amount.minor());
                shared.insert(o.transaction, sharer.index);
            }
            continue;
        }
        if sharers.iter().all(|sharer| sharer.apart(o).is_none()) {
            continue;
        }
        let ahead = payments[at..].iter().copied().zip(is_marked[at..].iter().copied());
        let taker = taker_of_first(ahead, &sharers, &by_cadence);
        if let Some(taker) = taker {
            sharers[taker].take(o);
        }
        let by_earlier_key = |sharer: &Sharer| sharer.mark.is_by_an_earlier_key(o, sharer.amount);
        let apart = |(at, sharer): (usize, &Sharer)| Some((sharer.apart(o).filter(|_| !by_earlier_key(sharer))?, at));
        let nearest = || Some(sharers.iter().enumerate().filter_map(apart).min()?.1);
        if let Some(taker) = taker.or_else(nearest) {
            shared.insert(o.transaction, sharers[taker].index);
        }
    }
    shared
}

/// The mark among `sharers` (its index) that takes the first of the payments
/// `ahead` (by date, each with whether a mark was made on it), when each mark
/// takes one of those up to half a cycle later. `by_cadence`: the indices of
/// `sharers`, those of the longest cadence first.
fn taker_of_first<'a>(
    mut ahead: impl Iterator<Item = (&'a Occurrence, bool)>,
    sharers: &[Sharer],
    by_cadence: &[usize],
) -> Option<usize> {
    // Into `costs`, which is used again as most payments have none.
    let costs = |costs: &mut Vec<(usize, i128)>, o: &Occurrence, days: i64| {
        let looks = |&&index: &&usize| days * 2 <= sharers[index].mark.marked.cadence.days();
        let looking = by_cadence.iter().take_while(looks);
        costs.clear();
        costs.extend(looking.filter_map(|&index| Some((index, sharers[index].cost(o)?))));
    };
    let (first, _) = ahead.next()?;
    let mut row = Vec::new();
    costs(&mut row, first, 0);
    if row.is_empty() {
        return None;
    }
    let mut rows = vec![row.clone()];
    // Of the payments that only one mark can take, its cheapest: the row.
    let mut cheapest: Vec<Option<usize>> = vec![None; sharers.len()];
    let longest = by_cadence.first().map_or(0, |&index| sharers[index].mark.marked.cadence.days());
    for (o, is_marked) in ahead {
        let days = first.date.days_until(o.date);
        if days * 2 > longest {
            break;
        }
        if is_marked {
            continue;
        }
        costs(&mut row, o, days);
        if let [(column, cost)] = row[..] {
            if let Some(before) = cheapest[column] {
                if rows[before][0].1 <= cost {
                    continue;
                }
                rows[before] = Vec::new();
            }
            cheapest[column] = Some(rows.len());
        }
        if !row.is_empty() {
            rows.push(row.clone());
        }
    }
    pair(&rows, sharers.len())[0]
}

/// Per row of `costs` its column, one each: as many pairs as possible, of
/// those the cheapest. A row has the columns (of `columns`) it may get, with the
/// cost. Adds a pair at a time along the cheapest path that may move earlier
/// ones.
fn pair(costs: &[Vec<(usize, i128)>], columns: usize) -> Vec<Option<usize>> {
    let mut of_row: Vec<Option<usize>> = vec![None; costs.len()];
    let mut of_column: Vec<Option<usize>> = vec![None; columns];
    loop {
        // The cheapest way to each column, and the row it comes from.
        let mut best: Vec<Option<(i128, usize)>> = vec![None; columns];
        for _ in 0..=costs.len() {
            let mut changed = false;
            for (row, row_costs) in costs.iter().enumerate() {
                let start = match of_row[row] {
                    None => 0,
                    Some(column) => {
                        let own = row_costs.iter().find(|(one, _)| *one == column);
                        match (best[column], own) {
                            (Some((way, _)), Some((_, own))) => way - own,
                            _ => continue,
                        }
                    }
                };
                for &(column, cost) in row_costs.iter().filter(|(column, _)| of_row[row] != Some(*column)) {
                    if best[column].is_none_or(|(way, _)| start + cost < way) {
                        best[column] = Some((start + cost, row));
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let free = (0..columns).filter(|&column| of_column[column].is_none());
        let Some((_, mut column)) = free.filter_map(|column| Some((best[column]?.0, column))).min() else {
            return of_row;
        };
        while let Some((_, row)) = best[column] {
            let before = of_row[row].replace(column);
            of_column[column] = Some(row);
            match before {
                Some(before) => column = before,
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_are_as_many_as_possible_and_then_the_cheapest() {
        let paired = |costs: &[Vec<Option<i128>>]| {
            let sparse =
                |row: &Vec<Option<i128>>| (0..).zip(row).filter_map(|(at, cost)| Some((at, (*cost)?))).collect();
            pair(&costs.iter().map(sparse).collect::<Vec<_>>(), costs[0].len())
        };
        assert_eq!(paired(&[vec![Some(60), Some(40)], vec![None, Some(0)]]), [Some(0), Some(1)]);
        assert_eq!(paired(&[vec![Some(40), Some(60)], vec![Some(40), None]]), [Some(1), Some(0)]);
        assert_eq!(paired(&[vec![Some(5)], vec![Some(3)]]), [None, Some(0)], "one is left over");
        assert_eq!(paired(&[vec![None, None]]), [None]);
        let three = [vec![Some(1), Some(2), None], vec![Some(1), None, Some(9)], vec![Some(3), Some(8), None]];
        assert_eq!(paired(&three), [Some(1), Some(2), Some(0)]);
    }

    #[test]
    fn a_mark_waits_for_the_best_of_the_payments_only_it_can_take() {
        use crate::reports::recurring::tests::{date, eur, tx};
        use crate::reports::recurring::{Copies, Counterpart};
        use crate::reports::{Cadence, Direction, ManualRecurring, PayeeKey, SeriesKey};

        let payee = PayeeKey::Name(crate::reports::salary::name_key("Kaufhaus"));
        let key = SeriesKey { payee, direction: Direction::Out, amount: eur(3_000) };
        let marked =
            ManualRecurring { key, cadence: Cadence::Monthly, next: None, transaction: 99, earlier: Vec::new() };
        let mark = Mark::new(&marked, &HashMap::new(), &Copies::default());
        let amount = eur(9_000);
        let yearly = ManualRecurring {
            key: SeriesKey { amount, ..marked.key.clone() },
            cadence: Cadence::Yearly,
            ..marked.clone()
        };
        let yearly = Mark::new(&yearly, &HashMap::new(), &Copies::default());
        let sharer = |mark, amount| Sharer { index: 0, mark, stops: None, amount, last: None };
        let sharers = [sharer(&mark, 3_000), sharer(&yearly, 9_000)];
        let taker = |payments: &[(i64, i64, bool)]| {
            let payments: Vec<(Occurrence, bool)> = payments
                .iter()
                .map(|&(days, amount, is_marked)| {
                    let payment = tx("Kaufhaus", -amount, date(2026, 3, 1).add_days(days));
                    (Occurrence::new(&payment, 0, Counterpart::None, None).unwrap(), is_marked)
                })
                .collect();
            taker_of_first(payments.iter().map(|(o, is_marked)| (o, *is_marked)), &sharers, &[1, 0])
        };
        assert_eq!(taker(&[(0, 3_050, false)]), Some(0));
        assert_eq!(taker(&[(0, 3_050, false), (1, 3_100, false)]), Some(0), "a worse one");
        assert_eq!(taker(&[(0, 3_050, false), (1, 3_100, false), (2, 3_000, false)]), None, "the last is the best");
        assert_eq!(taker(&[(0, 3_050, false), (2, 3_000, true)]), Some(0), "the best belongs to another mark");
        assert_eq!(taker(&[(0, 3_050, false), (15, 3_000, false)]), None, "within half a month");
        assert_eq!(taker(&[(0, 3_050, false), (16, 3_000, false)]), Some(0), "over half a month later");
        assert_eq!(taker(&[(0, 9_100, false), (150, 9_000, false)]), None, "within half a year");
        assert_eq!(taker(&[(0, 6_000, false), (1, 3_000, false)]), None, "nobody's payment");
    }

    /// 20,000 payments to one payee and 50 marks of it, one of them yearly, so
    /// that half a year of payments is looked at for each. Run with `cargo test
    /// --release -p kontofux-core many_marks -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn payments_are_shared_out_among_many_marks_quickly() {
        use crate::reports::recurring::tests::{database, date, eur, push, tx};
        use crate::reports::{Analysis, Cadence, Direction, ManualRecurring, PayeeKey, SeriesKey};
        use std::time::{Duration, Instant};

        // Closer marks would replace each other.
        let mut amounts = vec![1_500_i64];
        while amounts.len() < 50 {
            amounts.push(amounts[amounts.len() - 1] * 6 / 5);
        }
        for what in ["any amount", "a mark's amount"] {
            let mut database = database();
            let today = date(2026, 12, 15);
            for n in 0..20_000_usize {
                let amount = match what {
                    "any amount" => 100 + n as i64 * 7_919 % 60_000,
                    _ => amounts[n * 7 % 50] + (n % 90) as i64,
                };
                push(&mut database, tx("Kaufhaus", -amount, today.add_days(-(n as i64 * 1_450 / 20_000))));
            }
            let payee = PayeeKey::Name(crate::reports::salary::name_key("Kaufhaus"));
            for (n, &amount) in amounts.iter().enumerate() {
                let key = SeriesKey { payee: payee.clone(), direction: Direction::Out, amount: eur(amount) };
                let cadence = if n == 0 { Cadence::Yearly } else { Cadence::Monthly };
                let transaction = 19_000 - n as u64;
                database.transactions.make_mut(transaction as usize - 1).amount = eur(-amount);
                let mark = ManualRecurring { key, cadence, next: None, transaction, earlier: Vec::new() };
                database.set_manual_recurring(None, mark).unwrap();
            }
            assert_eq!(database.report_settings().manual_recurring.len(), 50);
            let started = Instant::now();
            drop(Analysis::build(&database, today));
            let took = started.elapsed();
            eprintln!("{what}: {took:?}");
            assert!(took < Duration::from_secs(5), "{what}: {took:?}");
        }
    }
}
