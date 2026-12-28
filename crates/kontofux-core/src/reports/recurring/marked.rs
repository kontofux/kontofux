/* marked.rs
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

// The recurring payments the user marked by hand (`ManualRecurring`), made
// from the payments of all payees after detection ran:
//
// - The payments of its key (payee, direction, currency, an amount within
//   15 % or two currency units) belong to it. The user's amount counts until
//   a payment comes after the one it was marked on; then the latest one
//   counts (varying: the median of up to three), and one within the same
//   range of that amount belongs to it, too: it learns.
// - The payments by its earlier keys, each up to its last day, are its past.
//   What is paid by an old key after that day isn't: if a series was detected
//   there, or was marked, it goes on with these payments.
// - A payment belongs to one series: that of another mark it was marked for
//   or whose amount is nearer is left to that one.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use super::{
    build, find_series, near, next_after, same_series, status, typical_day, AmountChange, AmountKind, Copies, Detected,
    Groups, Occurrence, Shape, CLUSTER, FIXED_TOLERANCE_DIVISOR, MANUAL_CONFIDENCE, MAX_TYPICAL_DAY_PAYMENTS,
};
use crate::reports::model::{Direction, EarlierSeries, ManualRecurring, PayeeKey, SeriesKey};
use crate::{Date, Money};

/// A mark with what finds its payments.
struct Mark<'a> {
    marked: &'a ManualRecurring,
    /// How its payee is named: as stored, as the copies of an account name
    /// it, and on the payment it was marked on.
    payees: Vec<PayeeKey>,
    /// Per earlier key, how its payee is named.
    earlier: Vec<(&'a EarlierSeries, Vec<PayeeKey>)>,
    /// A copy has another name for its payee.
    renamed: bool,
    /// The payment it was marked on, if it still exists.
    anchor: Option<&'a Occurrence>,
}

/// The names of the payee of `key`: its own, then those of the copies.
fn names(key: &SeriesKey, copies: &Copies) -> Vec<PayeeKey> {
    std::iter::once(&key.payee).chain(copies.other_names(key)).cloned().collect()
}

/// An amount as a magnitude.
fn magnitude(o: &Occurrence) -> i128 {
    i128::from(o.amount).abs()
}

/// How far the amount of `o` is from that of `key`, if it is near it.
fn distance(o: &Occurrence, key: &SeriesKey) -> Option<i128> {
    let wanted = i128::from(key.amount.minor());
    let apart = (magnitude(o) - wanted).abs();
    near(apart, wanted, o.currency, CLUSTER).then_some(apart)
}

/// Whether `o` is money of `key`'s currency and direction.
fn same_way(o: &Occurrence, key: &SeriesKey) -> bool {
    o.currency == key.amount.currency() && (o.amount > 0) == (key.direction == Direction::In)
}

impl<'a> Mark<'a> {
    fn new(marked: &'a ManualRecurring, by_id: &HashMap<u64, &'a Occurrence>, copies: &Copies) -> Self {
        let mut payees = names(&marked.key, copies);
        let renamed = payees.len() > 1;
        let anchor = by_id.get(&copies.of(marked.transaction)).copied().filter(|o| same_way(o, &marked.key));
        if let Some(anchor) = anchor.filter(|anchor| !payees.contains(&anchor.payee)) {
            payees.push(anchor.payee.clone());
        }
        let earlier = marked.earlier.iter().map(|earlier| (earlier, names(&earlier.key, copies))).collect();
        Mark { marked, payees, earlier, renamed, anchor }
    }

    fn is_anchor(&self, o: &Occurrence) -> bool {
        self.anchor.is_some_and(|anchor| anchor.transaction == o.transaction)
    }

    /// How far `o` is from the payments of its own key; `None` if it isn't one.
    fn distance(&self, o: &Occurrence) -> Option<i128> {
        if self.is_anchor(o) {
            return Some(-1);
        }
        (same_way(o, &self.marked.key) && self.payees.contains(&o.payee)).then(|| distance(o, &self.marked.key))?
    }

    /// The same for the nearest of its earlier keys.
    fn earlier_distance(&self, o: &Occurrence) -> Option<i128> {
        let by_key = self.earlier.iter().filter(|(earlier, payees)| {
            o.date <= earlier.until && same_way(o, &earlier.key) && payees.contains(&o.payee)
        });
        by_key.filter_map(|(earlier, _)| distance(o, &earlier.key)).min()
    }

    /// Whether it goes on for `other`, whose payments are then its past.
    fn continues(&self, other: &Mark) -> bool {
        self.earlier.iter().any(|(earlier, _)| {
            same_series(&other.marked.key, &earlier.key)
                && other.anchor.is_none_or(|anchor| anchor.date <= earlier.until)
        })
    }

    fn last_until(&self) -> Option<Date> {
        self.marked.earlier.iter().map(|earlier| earlier.until).max()
    }
}

/// Adds the series the user marked (`manual`) to the detected ones in `found`,
/// taking over the payments of those they are merged with.
pub(super) fn add_marked(
    found: &mut Vec<Detected>,
    groups: &Groups,
    manual: &[ManualRecurring],
    copies: &Copies,
    today: Date,
    salary: &HashSet<u64>,
) {
    if manual.is_empty() {
        return;
    }
    let by_id: HashMap<u64, &Occurrence> = groups.values().flatten().map(|o| (o.transaction, o)).collect();
    let marks: Vec<Mark> = manual.iter().map(|marked| Mark::new(marked, &by_id, copies)).collect();
    let mut by_payee: HashMap<&PayeeKey, Vec<usize>> = HashMap::new();
    for (index, mark) in marks.iter().enumerate() {
        for payee in &mark.payees {
            by_payee.entry(payee).or_default().push(index);
        }
    }
    // One that goes on for another comes before it. One stored under a
    // payee's name of now comes before one under another name of it: the same
    // payment may be marked on both copies.
    let mut order: Vec<usize> = (0..marks.len()).collect();
    order.sort_by_key(|&index| {
        let until = marks[index].last_until();
        let newest_first = if until.is_some() { marks.len() - index } else { index };
        (Reverse(until), marks[index].renamed, newest_first)
    });
    for index in order {
        let mark = &marks[index];
        // Another mark's payment, by a nearer amount than `own`.
        let another_ones = |o: &Occurrence, own: i128| {
            by_payee.get(&o.payee).into_iter().flatten().any(|&other| {
                other != index
                    && marks[other].distance(o).is_some_and(|apart| apart < own)
                    && !mark.continues(&marks[other])
            })
        };
        add(found, groups, &by_id, mark, &another_ones, today, salary);
    }
}

/// The detected series among `found` that `mark` takes over.
struct Merged {
    /// The one of its key: about its amount, else the one holding the payment
    /// it was marked on (the user changed that series' amount), else about the
    /// amount it has learned since (the marked payment is long ago).
    current: Option<usize>,
    /// Those of its earlier keys, each up to that key's last day.
    past: HashMap<usize, Date>,
}

/// The amount `mark` has come to by all payments to its payee, whichever
/// series they are in.
fn learned_amount(mark: &Mark, groups: &Groups) -> i128 {
    let mut amount = i128::from(mark.marked.key.amount.minor());
    let mut last = mark.anchor.map(|anchor| (anchor.date, anchor.transaction));
    for o in payments_to(groups, &mark.payees, &mark.marked.key) {
        let gap = last.map(|last| last.0.days_until(o.date) * 2);
        let is_next = last.is_none_or(|last| (o.date, o.transaction) > last)
            && gap.is_none_or(|gap| gap >= mark.marked.cadence.days());
        if is_next && near((magnitude(o) - amount).abs(), amount, o.currency, CLUSTER) {
            amount = magnitude(o);
            last = Some((o.date, o.transaction));
        }
    }
    amount
}

/// The payments to one of `payees` in the direction and currency of `key`, by
/// date.
fn payments_to<'a>(groups: &'a Groups, payees: &[PayeeKey], key: &SeriesKey) -> Vec<&'a Occurrence> {
    let mut payments: Vec<&Occurrence> = payees
        .iter()
        .filter_map(|payee| groups.get(&(payee.clone(), key.amount.currency(), key.direction == Direction::In)))
        .flatten()
        .collect();
    payments.sort_unstable_by_key(|o| (o.date, o.transaction));
    payments
}

fn merged(found: &[Detected], groups: &Groups, by_id: &HashMap<u64, &Occurrence>, mark: &Mark) -> Merged {
    let key = &mark.marked.key;
    let detected_for = |detected: &Detected, key: &SeriesKey, payees: &[PayeeKey]| {
        let series = &detected.series;
        series.manual.is_none()
            && payees.contains(&series.key.payee)
            && series.key.direction == key.direction
            && detected.currency() == key.amount.currency()
    };
    let of_amount = |amount: Money| {
        mark.payees.iter().find_map(|payee| {
            let named = SeriesKey { payee: payee.clone(), amount, ..key.clone() };
            find_series(found.iter().map(|d| &d.series), &named)
                .filter(|&index| detected_for(&found[index], key, &mark.payees))
        })
    };
    let holds_anchor = |detected: &Detected| {
        detected_for(detected, key, &mark.payees)
            && mark.anchor.is_some_and(|anchor| detected.series.transactions.contains(&anchor.transaction))
    };
    let of_learned_amount =
        || of_amount(Money::from_minor_i128(learned_amount(mark, groups), key.amount.currency()).ok()?);
    let current = of_amount(key.amount).or_else(|| found.iter().position(holds_anchor)).or_else(of_learned_amount);
    // An earlier key was made from a payment, so its series holds one of
    // exactly that amount; a similar contract with the payee doesn't.
    let mut past: HashMap<usize, Date> = HashMap::new();
    for (earlier, payees) in &mark.earlier {
        let last_by_it = |detected: &Detected| {
            let ids = detected.series.transactions.iter().rev();
            let mut by_it = ids.filter_map(|id| by_id.get(id)).filter(|o| o.date <= earlier.until);
            by_it.find(|o| magnitude(o) == i128::from(earlier.key.amount.minor())).map(|o| o.date)
        };
        let holding = found.iter().enumerate().filter(|(_, detected)| detected_for(detected, &earlier.key, payees));
        let holding = holding.filter_map(|(index, detected)| Some((last_by_it(detected)?, index)));
        if let Some((_, index)) = holding.max() {
            let until = past.entry(index).or_insert(earlier.until);
            *until = earlier.until.max(*until);
        }
    }
    Merged { current, past }
}

/// Adds the series of `mark` (see above). Nothing without a payment.
fn add(
    found: &mut Vec<Detected>,
    groups: &Groups,
    by_id: &HashMap<u64, &Occurrence>,
    mark: &Mark,
    another_ones: &dyn Fn(&Occurrence, i128) -> bool,
    today: Date,
    salary: &HashSet<u64>,
) {
    let key = &mark.marked.key;
    let merged = merged(found, groups, by_id, mark);
    let mut indices: Vec<usize> = merged.past.keys().copied().chain(merged.current).collect();
    indices.sort_unstable();
    indices.dedup();
    // One marked under another name of the payee has its payments, too.
    let kept = found.iter().enumerate().filter(|(index, _)| !indices.contains(index));
    let theirs: HashSet<u64> = kept.flat_map(|(_, detected)| detected.series.transactions.iter().copied()).collect();
    let of_payees = |payees: &[PayeeKey], key: &SeriesKey| {
        payments_to(groups, payees, key).into_iter().filter(|o| !theirs.contains(&o.transaction)).collect::<Vec<_>>()
    };

    // Its past.
    let mut taken: HashSet<u64> = HashSet::new();
    for (&index, &until) in &merged.past {
        let payments = found[index].series.transactions.iter().filter_map(|id| by_id.get(id));
        for o in payments.filter(|o| o.date <= until) {
            if !another_ones(o, mark.earlier_distance(o).unwrap_or(i128::MAX)) {
                taken.insert(o.transaction);
            }
        }
    }
    for (earlier, payees) in &mark.earlier {
        for o in of_payees(payees, &earlier.key) {
            if mark.earlier_distance(o).is_some_and(|apart| !another_ones(o, apart)) {
                taken.insert(o.transaction);
            }
        }
    }

    // Its payments now.
    let linked = !mark.earlier.is_empty();
    let merged_now: HashSet<u64> =
        merged.current.iter().flat_map(|&index| found[index].series.transactions.iter().copied()).collect();
    let mut last = mark.anchor.map(|anchor| anchor.date);
    let marked_on = mark.anchor.map(|anchor| (anchor.date, anchor.transaction));
    let marked_on = marked_on.or_else(|| mark.last_until().map(|until| (until, u64::MAX)));
    let mut amount = i128::from(key.amount.minor());
    // The amounts since the user confirmed theirs.
    let mut later: Vec<i128> = Vec::new();
    for o in of_payees(&mark.payees, key) {
        let is_later = marked_on.is_none_or(|marked_on| (o.date, o.transaction) > marked_on);
        if taken.contains(&o.transaction) && !is_later {
            continue;
        }
        let own = mark.distance(o);
        // Too soon after the last one to be the next: where the amount or
        // the payee changed, it may as well be by the old key.
        let soon = is_later && last.is_some_and(|last| last.days_until(o.date) * 2 < mark.marked.cadence.days());
        let may_be_old = linked && soon;
        let learned = near((magnitude(o) - amount).abs(), amount, o.currency, CLUSTER);
        let belongs = if mark.is_anchor(o) {
            true
        } else if own.is_some() || merged_now.contains(&o.transaction) {
            !may_be_old && !another_ones(o, own.unwrap_or(i128::MAX))
        } else {
            is_later && learned && !soon && !another_ones(o, i128::MAX)
        };
        if !belongs {
            continue;
        }
        taken.insert(o.transaction);
        if is_later {
            amount = magnitude(o);
            later.push(amount);
            last = Some(o.date);
        }
    }

    let by_date = |ids: &mut dyn Iterator<Item = u64>| -> Vec<&Occurrence> {
        let mut payments: Vec<&Occurrence> = ids.filter_map(|id| by_id.get(&id).copied()).collect();
        payments.sort_unstable_by_key(|o| (o.date, o.transaction));
        payments
    };
    let payments = by_date(&mut taken.iter().copied());
    if payments.is_empty() {
        return;
    }
    let mut replaced: Vec<(usize, Detected)> =
        indices.into_iter().rev().map(|index| (index, found.remove(index))).collect();
    // What is paid by an old key after its last day goes on by itself, and
    // another mark's payments are left for that one.
    for (_, detected) in &replaced {
        let rest = by_date(&mut detected.series.transactions.iter().copied().filter(|id| !taken.contains(id)));
        found.extend(rest_of(detected, &rest, today, salary));
    }
    // What the old one was says how the amount behaves, until there is more.
    replaced.sort_by_key(|&(index, _)| (Some(index) != merged.current, index));
    let now = replaced.first().map(|(index, detected)| (Some(*index) == merged.current, detected));
    found.push(build_marked(&payments, mark, now, &later, today, salary));
}

/// The detected series with only `rest` of its payments, if any.
fn rest_of(detected: &Detected, rest: &[&Occurrence], today: Date, salary: &HashSet<u64>) -> Option<Detected> {
    let series = &detected.series;
    let amounts: Vec<i128> = rest.iter().map(|o| magnitude(o)).collect();
    let expected = expected(series.amount_kind, &amounts)?;
    let gaps = rest.len() - 1;
    let shape = Shape {
        cadence: series.cadence,
        hits: gaps,
        misses: 0,
        gaps,
        kind: series.amount_kind,
        expected,
        price_change: None,
    };
    let mut left = build(rest, shape, today, salary);
    left.series.confidence = series.confidence;
    Some(left)
}

/// What comes after payments of `amounts`: the latest, or for varying ones
/// the median of up to three.
fn expected(kind: AmountKind, amounts: &[i128]) -> Option<i128> {
    match kind {
        AmountKind::Fixed => amounts.last().copied(),
        AmountKind::Variable => super::median(&mut amounts[amounts.len().saturating_sub(3)..].to_vec()),
    }
}

/// The series of `payments` (by date, at least one) of `mark`, merged with a
/// detected one (`base`; whether it is the one of its key): the user's
/// cadence and next date, the amount of the payments `later` than the one the
/// user confirmed theirs on, else the user's; reliable while active.
fn build_marked(
    payments: &[&Occurrence],
    mark: &Mark,
    base: Option<(bool, &Detected)>,
    later: &[i128],
    today: Date,
    salary: &HashSet<u64>,
) -> Detected {
    let marked = mark.marked;
    let cadence = marked.cadence;
    let gaps = payments.len() - 1;
    // A single new amount after fixed ones is a change, no varying bill.
    let varying = base.filter(|(_, base)| base.changed_to.is_none());
    let kind = varying.map_or(AmountKind::Fixed, |(_, base)| base.series.amount_kind);
    let expected = expected(kind, later).unwrap_or_else(|| i128::from(marked.key.amount.minor()));
    let price_change = (kind == AmountKind::Fixed).then(|| price_change(payments, expected)).flatten();
    let shape = Shape { cadence, hits: gaps, misses: 0, gaps, kind, expected, price_change };
    let mut detected = build(payments, shape, today, salary);
    // A payee of before may have been paid on another day of the month.
    let now: Vec<&Occurrence> = payments.iter().copied().filter(|o| mark.payees.contains(&o.payee)).collect();
    let now = if now.is_empty() { payments } else { &now };
    let days: Vec<u32> = now.iter().rev().take(MAX_TYPICAL_DAY_PAYMENTS).map(|o| o.date.day()).collect();
    if let Some(day) = typical_day(&days[..days.len().min(cadence.typical_day_payments())]) {
        detected.typical_day = day;
    }
    detected.recent_days = days;
    if let Some(until) = mark.last_until() {
        let since = payments.iter().map(|o| o.date).find(|date| *date > until);
        detected.since = since.unwrap_or(detected.series.last_date);
    }
    let following = next_after(cadence, detected.typical_day, detected.series.last_date);
    let series = &mut detected.series;
    // The user's date until a payment comes within half a cadence of it.
    series.next_date = match marked.next {
        Some(next) if series.last_date < next.add_days(-(cadence.days() / 2)) => next,
        _ => following,
    };
    series.status = status(cadence, series.next_date, today);
    series.key = SeriesKey { amount: series.expected_amount, ..marked.key.clone() };
    series.confidence = MANUAL_CONFIDENCE;
    let of_base = base.filter(|(of_its_key, _)| *of_its_key).and_then(|(_, base)| base.series.price_change);
    series.price_change = of_base.or(series.price_change);
    series.manual = Some(marked.clone());
    detected
}

/// The change to the amount of the latest `payments` from the one before
/// them, if that is what is `expected` now.
fn price_change(payments: &[&Occurrence], expected: i128) -> Option<AmountChange> {
    let same = |amount: i128| (amount - expected).abs() * FIXED_TOLERANCE_DIVISOR <= expected;
    let run = payments.iter().rev().take_while(|o| same(magnitude(o))).count();
    let first = payments.len() - run;
    let before = payments[..first].last()?;
    (run > 0).then(|| AmountChange { from: magnitude(before), to: expected, first })
}
