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
//   range of that amount belongs to it, too: it learns. Not from one that
//   comes much too soon after the last, which only belongs to it.
// - The payments by its earlier keys, each up to its last day, are its past.
//   What is paid by an old key after that day isn't: if a series was detected
//   there, or was marked, it goes on with these payments.
// - A payment of the merged series that is far from that amount belongs to it,
//   but is no new amount until detection expects it, too.
// - A payment belongs to one series: where several marks could take it, they
//   are shared out (`sharing`).

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use super::sharing::share;
use super::{
    build, find_series, is_fixed, near, next_after, same_series, status, typical_day, AmountChange, AmountKind,
    Cadence, Copies, Detected, Groups, Occurrence, Shape, CLUSTER, FIXED_TOLERANCE_DIVISOR, MANUAL_CONFIDENCE,
    MAX_TYPICAL_DAY_PAYMENTS,
};
use crate::reports::model::{Direction, EarlierSeries, ManualRecurring, PayeeKey, SeriesKey};
use crate::{Date, Money};

/// A mark with what finds its payments.
pub(super) struct Mark<'a> {
    pub(super) marked: &'a ManualRecurring,
    /// How its payee is named: as stored, as the copies of an account name
    /// it, and on the payment it was marked on.
    payees: Vec<PayeeKey>,
    /// Per earlier key, how its payee is named.
    earlier: Vec<(&'a EarlierSeries, Vec<PayeeKey>)>,
    /// How many of `payees` are its stored name and those of the copies.
    named: usize,
    /// The payment it was marked on, if it still exists.
    pub(super) anchor: Option<&'a Occurrence>,
}

/// The names of the payee of `key`: its own, then those of the copies.
fn names(key: &SeriesKey, copies: &Copies) -> Vec<PayeeKey> {
    std::iter::once(&key.payee).chain(copies.other_names(key)).cloned().collect()
}

/// An amount as a magnitude.
pub(super) fn magnitude(o: &Occurrence) -> i128 {
    i128::from(o.amount).abs()
}

/// Whether the amount of `o` is about `amount`.
pub(super) fn near_amount(o: &Occurrence, amount: i128) -> bool {
    near((magnitude(o) - amount).abs(), amount, o.currency, CLUSTER)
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
    pub(super) fn new(marked: &'a ManualRecurring, by_id: &HashMap<u64, &'a Occurrence>, copies: &Copies) -> Self {
        let mut payees = names(&marked.key, copies);
        let named = payees.len();
        let anchor = by_id.get(&copies.of(marked.transaction)).copied().filter(|o| same_way(o, &marked.key));
        if let Some(anchor) = anchor.filter(|anchor| !payees.contains(&anchor.payee)) {
            payees.push(anchor.payee.clone());
        }
        let earlier = marked.earlier.iter().map(|earlier| (earlier, names(&earlier.key, copies))).collect();
        Mark { marked, payees, earlier, named, anchor }
    }

    pub(super) fn is_anchor(&self, o: &Occurrence) -> bool {
        self.anchor.is_some_and(|anchor| anchor.transaction == o.transaction)
    }

    /// Whether `o` is a payment to (or from) its payee as it is paid now.
    pub(super) fn is_to_its_payee(&self, o: &Occurrence) -> bool {
        same_way(o, &self.marked.key) && self.payees.contains(&o.payee)
    }

    /// Whether `o` is rather a payment by one of its earlier keys than one of
    /// about `amount`.
    pub(super) fn is_by_an_earlier_key(&self, o: &Occurrence, amount: i128) -> bool {
        self.earlier.iter().any(|(earlier, payees)| {
            same_way(o, &earlier.key)
                && payees.contains(&o.payee)
                && distance(o, &earlier.key).is_some_and(|apart| apart < (magnitude(o) - amount).abs())
        })
    }

    /// Whether `other`, before it, is a mark of the same contract: of the same
    /// payment, or stored under another of the payee's names.
    fn repeats(&self, other: &Mark) -> bool {
        let same_payment = self.anchor.is_some_and(|anchor| other.is_anchor(anchor));
        let (one, another) = (&self.marked.key, &other.marked.key);
        let named = SeriesKey { payee: another.payee.clone(), ..one.clone() };
        let renamed = one.payee != another.payee
            && self.payees[..self.named].iter().any(|payee| other.payees[..other.named].contains(payee))
            && same_series(&named, another);
        same_payment || renamed
    }

    /// Whether `o` was paid by one of its earlier keys, before that changed.
    fn was_paid(&self, o: &Occurrence) -> bool {
        self.earlier.iter().any(|(earlier, payees)| {
            o.date <= earlier.until
                && same_way(o, &earlier.key)
                && payees.contains(&o.payee)
                && distance(o, &earlier.key).is_some()
        })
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
    // One that goes on for another comes before it. One stored under a
    // payee's name of now comes before one under another name of it: the same
    // payment may be marked on both copies.
    let mut order: Vec<usize> = (0..marks.len()).collect();
    order.sort_by_key(|&index| {
        let until = marks[index].last_until();
        let newest_first = if until.is_some() { marks.len() - index } else { index };
        (Reverse(until), marks[index].named > 1, newest_first)
    });
    let shared = share_payments(found, groups, &by_id, &marks, &order);
    for index in order {
        let mark = &marks[index];
        let shares = Shares {
            own: shared.iter().filter(|(_, &taker)| taker == index).map(|(&id, _)| id).collect(),
            others: shared
                .iter()
                .filter(|(_, &taker)| taker != index && !mark.continues(&marks[taker]))
                .map(|(&id, _)| id)
                .collect(),
        };
        add(found, groups, &by_id, mark, &shares, today, salary);
    }
}

/// What a mark got when payments were shared out.
struct Shares {
    /// The payments it takes.
    own: HashSet<u64>,
    /// Those other marks take.
    others: HashSet<u64>,
}

/// The payments that more than one of `marks` (in `order`) could take, by the
/// mark that takes them.
fn share_payments(
    found: &[Detected],
    groups: &Groups,
    by_id: &HashMap<u64, &Occurrence>,
    marks: &[Mark],
    order: &[usize],
) -> HashMap<u64, usize> {
    let mut shared = HashMap::new();
    if marks.len() < 2 {
        return shared;
    }
    let mut open: Vec<usize> = Vec::new();
    for &index in order {
        if !open.iter().any(|&before| marks[index].repeats(&marks[before])) {
            open.push(index);
        }
    }
    let sharing = open.clone();
    while !open.is_empty() {
        // Marks of one payee, also over another that has the names of both.
        let mut together = vec![open.remove(0)];
        let mut at = 0;
        while at < together.len() {
            let payees = &marks[together[at]].payees;
            let (same, rest) = open.iter().partition(|&&other| {
                marks[other].payees.iter().any(|payee| payees.contains(payee))
                    && marks[other].marked.key.direction == marks[together[at]].marked.key.direction
                    && marks[other].marked.key.amount.currency() == marks[together[at]].marked.key.amount.currency()
            });
            open = rest;
            let mut same: Vec<usize> = same;
            together.append(&mut same);
            at += 1;
        }
        let payees: Vec<PayeeKey> = together.iter().flat_map(|&index| marks[index].payees.iter().cloned()).collect();
        let is_past_of_another = sharing.iter().any(|index| {
            let mut earlier = marks[*index].earlier.iter().flat_map(|(_, names)| names);
            !together.contains(index) && earlier.any(|name| payees.contains(name))
        });
        if together.len() < 2 && !is_past_of_another {
            continue;
        }
        together.sort_by_key(|index| order.iter().position(|one| one == index));
        // Another contract Kontofux found by itself keeps its payments.
        let mut taken_over: HashSet<usize> = HashSet::new();
        for &index in &together {
            let merged = merged(found, groups, by_id, &marks[index]);
            taken_over.extend(merged.past.into_keys().chain(merged.current));
        }
        let kept = found.iter().enumerate().filter(|(index, _)| !taken_over.contains(index));
        let theirs: HashSet<u64> = kept.flat_map(|(_, one)| one.series.transactions.iter().copied()).collect();
        let mut names = payees;
        names.sort_unstable();
        names.dedup();
        let mut payments = payments_to(groups, &names, &marks[together[0]].marked.key);
        payments.retain(|o| !theirs.contains(&o.transaction));
        let sharers: Vec<(usize, &Mark, Option<Date>)> = together
            .iter()
            .map(|&index| {
                let continued = marks.iter().enumerate().filter(|(other, _)| *other != index);
                let by = continued.filter(|(_, other)| other.continues(&marks[index]));
                (index, &marks[index], by.filter_map(|(_, other)| other.last_until()).max())
            })
            .collect();
        shared.extend(share(&payments, &sharers));
    }
    shared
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
    let confirmed = mark.anchor.is_some_and(|anchor| near_amount(anchor, i128::from(key.amount.minor())));
    // An odd payment may only look like one of a series whose amounts vary,
    // unless all are by the mandate of one contract.
    let holds = |detected: &Detected, anchor: &Occurrence| {
        let of_mandate = matches!(detected.series.key.payee, PayeeKey::Mandate { .. });
        detected.series.transactions.contains(&anchor.transaction)
            && (confirmed || of_mandate || near_amount(anchor, i128::from(detected.series.expected_amount.minor())))
    };
    // One without the payment it was marked on may be the payee's other
    // contract, however close the amounts are. Where the user confirmed about
    // that payment's amount, it is if it was paid before, or has another
    // cadence (detection looks back two years, so its first day may be later).
    // Where that was an odd payment, unless it has the amount the user typed
    // and comes when they expect the next one. In doubt both count.
    let is_another_contract = |detected: &Detected| {
        mark.anchor.is_some_and(|anchor| {
            let of_cadence = detected.series.cadence == mark.marked.cadence;
            let is_its = match confirmed {
                true => of_cadence && detected.first > anchor.date,
                false => {
                    of_cadence
                        && has_typed_amount(detected, by_id, mark, anchor)
                        && comes_when_expected(detected, by_id, mark, anchor)
                }
            };
            !is_its && !holds(detected, anchor)
        })
    };
    let of_amount = |amount: Money| {
        mark.payees.iter().find_map(|payee| {
            let named = SeriesKey { payee: payee.clone(), amount, ..key.clone() };
            find_series(found.iter().map(|d| &d.series), &named)
                .filter(|&index| detected_for(&found[index], key, &mark.payees) && !is_another_contract(&found[index]))
        })
    };
    let holds_anchor = |detected: &Detected| {
        detected_for(detected, key, &mark.payees) && mark.anchor.is_some_and(|anchor| holds(detected, anchor))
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

/// Whether the amount the user typed for `mark` (made on `anchor`) is that of
/// `detected`, one about that amount: what it was then, as it may have become
/// dearer since. Of varying ones, and of payments since, about is enough.
fn has_typed_amount(detected: &Detected, by_id: &HashMap<u64, &Occurrence>, mark: &Mark, anchor: &Occurrence) -> bool {
    let payments = detected.series.transactions.iter().filter_map(|id| by_id.get(id));
    let before = payments.take_while(|o| (o.date, o.transaction) < (anchor.date, anchor.transaction));
    let before: Vec<i128> = before.map(|o| magnitude(o)).collect();
    let typed = i128::from(mark.marked.key.amount.minor());
    // The odd payment alone may make fixed ones seem to vary.
    let latest = &before[before.len().saturating_sub(3)..];
    let varies = detected.series.amount_kind == AmountKind::Variable && !is_fixed(latest);
    varies || before.last().is_none_or(|last| (typed - last).abs() * FIXED_TOLERANCE_DIVISOR <= *last)
}

/// Whether a payment of `detected`, or its next one, is on the day the user
/// expects the next one of `mark` (made on `anchor`) after that; if its first
/// one is later, on such a day some cycles on.
fn comes_when_expected(
    detected: &Detected,
    by_id: &HashMap<u64, &Occurrence>,
    mark: &Mark,
    anchor: &Occurrence,
) -> bool {
    let cadence = mark.marked.cadence;
    let next = mark.marked.next.unwrap_or_else(|| next_after(cadence, anchor.date.day(), anchor.date));
    let mut expected = next;
    while expected < detected.first && !is_on(detected.first, expected, cadence) {
        expected = next_after(cadence, next.day(), expected);
    }
    let payments = detected.series.transactions.iter().filter_map(|id| by_id.get(id)).map(|o| o.date);
    payments.chain([detected.series.next_date]).any(|date| is_on(date, expected, cadence))
}

/// Whether a payment on `date` is the one expected on `expected`, as far as the
/// gaps of `cadence` vary.
fn is_on(date: Date, expected: Date, cadence: Cadence) -> bool {
    let (shortest, longest) = cadence.gap_range();
    expected.days_until(date).abs() * 2 <= longest - shortest
}

/// Adds the series of `mark` (see above). Nothing without a payment.
fn add(
    found: &mut Vec<Detected>,
    groups: &Groups,
    by_id: &HashMap<u64, &Occurrence>,
    mark: &Mark,
    shares: &Shares,
    today: Date,
    salary: &HashSet<u64>,
) {
    let key = &mark.marked.key;
    let merged = merged(found, groups, by_id, mark);
    // What it got, or was marked on, may be in a series that isn't its own.
    let is_own = |id: u64| shares.own.contains(&id) || mark.anchor.is_some_and(|anchor| anchor.transaction == id);
    let holds_own = |detected: &Detected| {
        detected.series.manual.is_none() && detected.series.transactions.iter().any(|&id| is_own(id))
    };
    let holding = found.iter().enumerate().filter(|(_, detected)| holds_own(detected)).map(|(index, _)| index);
    let mut indices: Vec<usize> = merged.past.keys().copied().chain(merged.current).chain(holding).collect();
    indices.sort_unstable();
    indices.dedup();
    // One marked under another name of the payee has its payments, too.
    let is_merged = |index: &usize| merged.past.contains_key(index) || merged.current == Some(*index);
    let kept = found.iter().enumerate().filter(|(index, _)| !is_merged(index));
    // What another mark has taken by now stays its.
    let is_theirs = |detected: &Detected, id: u64| detected.series.manual.is_some() || !is_own(id);
    let theirs = kept.flat_map(|(_, one)| one.series.transactions.iter().filter(move |id| is_theirs(one, **id)));
    let theirs: HashSet<u64> = theirs.chain(&shares.others).copied().collect();
    let of_payees = |payees: &[PayeeKey], key: &SeriesKey| {
        payments_to(groups, payees, key).into_iter().filter(|o| !theirs.contains(&o.transaction)).collect::<Vec<_>>()
    };

    // Its past.
    let mut taken: HashSet<u64> = HashSet::new();
    for (&index, &until) in &merged.past {
        let payments = found[index].series.transactions.iter().filter_map(|id| by_id.get(id));
        let its = payments.filter(|o| o.date <= until && !theirs.contains(&o.transaction));
        taken.extend(its.map(|o| o.transaction));
    }
    for (earlier, payees) in &mark.earlier {
        let its = of_payees(payees, &earlier.key).into_iter().filter(|o| mark.was_paid(o));
        taken.extend(its.map(|o| o.transaction));
    }

    // Its payments now.
    let merged_now: HashSet<u64> =
        merged.current.iter().flat_map(|&index| found[index].series.transactions.iter().copied()).collect();
    let mut last = mark.anchor.map(|anchor| anchor.date);
    let marked_on = mark.anchor.map(|anchor| (anchor.date, anchor.transaction));
    let marked_on = marked_on.or_else(|| mark.last_until().map(|until| (until, u64::MAX)));
    let mut amount = i128::from(key.amount.minor());
    // The amounts since the user confirmed theirs.
    let mut later: Vec<i128> = Vec::new();
    let mut latest = None;
    // Those that say nothing about the next one's amount and day.
    let mut too_soon: HashSet<u64> = HashSet::new();
    for o in of_payees(&mark.payees, key) {
        let is_later = marked_on.is_none_or(|marked_on| (o.date, o.transaction) > marked_on);
        if taken.contains(&o.transaction) && !is_later {
            continue;
        }
        let own = distance(o, key).is_some();
        // Too soon after the last one to be the next: then it may as well be
        // by an old key.
        let soon = is_later && last.is_some_and(|last| last.days_until(o.date) * 2 < mark.marked.cadence.days());
        let may_be_old = soon && mark.is_by_an_earlier_key(o, amount);
        let learned = near_amount(o, amount);
        let belongs = if mark.is_anchor(o) || shares.own.contains(&o.transaction) {
            true
        } else if own || merged_now.contains(&o.transaction) {
            !may_be_old
        } else {
            is_later && learned && !soon
        };
        if !belongs {
            continue;
        }
        taken.insert(o.transaction);
        let is_expected = mark.marked.next.is_some_and(|next| is_on(o.date, next, mark.marked.cadence));
        if soon && !is_expected && !merged_now.contains(&o.transaction) {
            too_soon.insert(o.transaction);
        } else if is_later {
            // One far from what is expected may be a single one: a bonus, a
            // refund set off, a first month in part.
            if own || learned {
                amount = magnitude(o);
            }
            later.push(magnitude(o));
            last = Some(o.date);
            latest = Some(o.transaction);
        }
    }

    let by_date = |ids: &mut dyn Iterator<Item = u64>| -> Vec<&Occurrence> {
        let mut payments: Vec<&Occurrence> = ids.filter_map(|id| by_id.get(&id).copied()).collect();
        payments.sort_unstable_by_key(|o| (o.date, o.transaction));
        payments
    };
    let payments = by_date(&mut taken.iter().copied().filter(|id| !too_soon.contains(id)));
    if payments.is_empty() {
        return;
    }
    // The series found by itself expects a new amount once it came twice.
    if let Some(series) = merged.current.map(|index| &found[index].series).filter(|_| latest.is_some()) {
        if series.amount_kind == AmountKind::Fixed && series.transactions.last().copied() == latest {
            amount = i128::from(series.expected_amount.minor());
        }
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
    let mut marked = build_marked(&payments, mark, now, (amount, &later), today, salary);
    if !too_soon.is_empty() {
        marked.series.transactions = by_date(&mut taken.iter().copied()).iter().map(|o| o.transaction).collect();
    }
    found.push(marked);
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
/// cadence and next date, the amount `learned` since the payment the user
/// confirmed theirs on (for varying ones the median of up to three of those
/// after it, with the user's in place of missing ones); reliable while active.
fn build_marked(
    payments: &[&Occurrence],
    mark: &Mark,
    base: Option<(bool, &Detected)>,
    (learned, later): (i128, &[i128]),
    today: Date,
    salary: &HashSet<u64>,
) -> Detected {
    let marked = mark.marked;
    let cadence = marked.cadence;
    let gaps = payments.len() - 1;
    // A single new amount after fixed ones is a change, no varying bill.
    let varying = base.filter(|(_, base)| base.changed_to.is_none());
    let kind = varying.map_or(AmountKind::Fixed, |(_, base)| base.series.amount_kind);
    let typed = i128::from(marked.key.amount.minor());
    let expected = match kind {
        AmountKind::Fixed => learned,
        AmountKind::Variable => expected(kind, &[&[typed, typed], later].concat()).unwrap_or(typed),
    };
    let price_change = (kind == AmountKind::Fixed).then(|| price_change(payments, expected)).flatten();
    let shape = Shape { cadence, hits: gaps, misses: 0, gaps, kind, expected, price_change };
    let mut detected = build(payments, shape, today, salary);
    // A payee of before may have been paid on another day of the month.
    let now: Vec<&Occurrence> = payments.iter().copied().filter(|o| mark.payees.contains(&o.payee)).collect();
    let now = if now.is_empty() { payments } else { &now };
    detected.latest = now.last().map_or(detected.latest, |o| o.transaction);
    let days: Vec<u32> = now.iter().rev().take(MAX_TYPICAL_DAY_PAYMENTS).map(|o| o.date.day()).collect();
    if let Some(day) = typical_day(&days[..days.len().min(cadence.typical_day_payments())]) {
        detected.typical_day = day;
    }
    detected.recent_days = days;
    if let Some(until) = mark.last_until() {
        let since = payments.iter().map(|o| o.date).find(|date| *date > until);
        detected.since = since.unwrap_or(detected.series.last_date);
    }
    // The old payee may have been paid once more since.
    let last_date = now.last().map_or(detected.series.last_date, |o| o.date);
    let following = next_after(cadence, detected.typical_day, last_date);
    let series = &mut detected.series;
    // The user's date until a payment comes within half a cadence of it, not
    // counting the one it was marked on.
    let is_marked_on = now.last().is_some_and(|o| mark.is_anchor(o));
    series.next_date = match marked.next {
        Some(next) if last_date < next.add_days(-(cadence.days() / 2)) => next,
        Some(next) if is_marked_on && last_date < next => next,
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
