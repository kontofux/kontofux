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
        (runs && self.mark.is_to_its_payee(o) && about).then(|| (magnitude(o) - self.amount).abs())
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
        let cadence = self.mark.marked.cadence;
        let early = cadence.grace_days().min(MAX_LATE_DAYS);
        let is_due = self.last.is_none_or(|last| last.days_until(o.date) >= cadence.days() - early);
        let apart = self.apart(o)?;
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
    let longest = sharers.iter().map(|sharer| sharer.mark.marked.cadence.days() / 2).max().unwrap_or(0);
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
        let ahead = payments[at..].iter().zip(&is_marked[at..]);
        let ahead = ahead.take_while(|(next, _)| o.date.days_until(next.date) <= longest);
        let costs: Vec<Vec<Option<i128>>> = ahead
            .filter(|(_, &is_marked)| !is_marked)
            .map(|(next, _)| {
                let days = o.date.days_until(next.date);
                let cost = |sharer: &Sharer| {
                    let soon = days * 2 <= sharer.mark.marked.cadence.days();
                    sharer.cost(next).filter(|_| soon)
                };
                sharers.iter().map(cost).collect::<Vec<_>>()
            })
            .enumerate()
            // What no mark can take only costs time.
            .filter(|(row, costs)| *row == 0 || costs.iter().any(Option::is_some))
            .map(|(_, costs)| costs)
            .collect();
        let taker = pair(&costs)[0];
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

/// Per row of `costs` its column, one each: as many pairs as possible, of
/// those the cheapest (`None` in `costs`: no pair). Adds a pair at a time along
/// the cheapest path that may move earlier ones.
fn pair(costs: &[Vec<Option<i128>>]) -> Vec<Option<usize>> {
    let columns = costs.first().map_or(0, Vec::len);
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
                    Some(column) => match (best[column], row_costs[column]) {
                        (Some((way, _)), Some(own)) => way - own,
                        _ => continue,
                    },
                };
                for (column, cost) in row_costs.iter().enumerate() {
                    let Some(cost) = cost.filter(|_| of_row[row] != Some(column)) else { continue };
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
        assert_eq!(pair(&[vec![Some(60), Some(40)], vec![None, Some(0)]]), [Some(0), Some(1)]);
        assert_eq!(pair(&[vec![Some(40), Some(60)], vec![Some(40), None]]), [Some(1), Some(0)]);
        assert_eq!(pair(&[vec![Some(5)], vec![Some(3)]]), [None, Some(0)], "one is left over");
        assert_eq!(pair(&[vec![None, None]]), [None]);
        let three = [vec![Some(1), Some(2), None], vec![Some(1), None, Some(9)], vec![Some(3), Some(8), None]];
        assert_eq!(pair(&three), [Some(1), Some(2), Some(0)]);
    }
}
