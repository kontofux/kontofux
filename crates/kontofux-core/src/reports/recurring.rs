/* recurring.rs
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

// Recurring payments (design: docs/architecture.md, "Reports engine"): fixed costs,
// subscriptions and regular income, found in the last 24 months of all
// accounts (four years for half-yearly and yearly ones), both directions.
//
// 1. Transactions are grouped by payee (creditor id and mandate, else
//    IBAN, else name), currency and direction. A group is tried as one
//    series first (a phone bill varies); if it isn't one, its amounts are
//    split into clusters (within 15 % or two currency units of their
//    median), so a subscription stands out among one-off purchases from
//    the same shop, and a cluster that isn't one either into clusters of
//    one fixed amount (within 2 %).
// 2. The cadence is the template (weekly … yearly) whose gap range covers
//    most gaps, at least 70 %; a gap of about two steps is a missed
//    payment and covered, but counts less. Payees with payments before the
//    last 24 months are tried once more over four years for half-yearly
//    and yearly series still paid in the last 24 months, which replace
//    the shorter view of the same payments if it has their cadence: three or four yearly payments
//    are a reliable series where two aren't.
// 3. Amounts are fixed (all within 2 % of their median, or so after a
//    price change: the latest two or more equal amounts, or one that came
//    on time, differ by more than 2 % from the earlier median) or
//    variable (coefficient of
//    variation at most 40 %, monthly or longer cadences only, at least
//    three payments, and only with a mandate or IBAN: a bill, not the
//    monthly trip to the same supermarket; half-yearly and yearly only
//    with a mandate, a contract rather than the yearly Christmas shopping
//    at one online shop, and standing out among the payee's other
//    payments: a payment service debits every purchase by one mandate).
// 4. The next payment follows the last by the cadence (on the typical day
//    of the month of about the last year's payments, clamped to short
//    months: a yearly one on the latest payment's day). A series
//    is possibly ended once that date passed by more than half a cadence
//    (at least five days), ended by more than two and a half.
// 5. The user can say a series isn't recurring or has ended
//    (`RecurringOverride`), or mark one by hand (`ManualRecurring`): it
//    takes the payee's payments within 15 % or two currency units of its
//    amount, merges with a detected series of the same key (its own
//    cadence, amount and next date winning) and is reliable at once.
//
// Transfers between the user's own accounts form series too: the
// forecast needs a monthly transfer to savings, but they aren't listed.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use super::analysis::{Analysis, Counterpart};
use super::edit::is_valid_mandate;
use super::model::{Cadence, Direction, ManualRecurring, PayeeKey, RecurringDecision, RecurringOverride, SeriesKey};
use super::salary::{add_months, month_day, name_key, MAX_PAYER_NAME_LEN};
use super::scope::ReportScope;
use super::stats::{div_round, median};
use super::text::{is_valid_creditor_id, normalize_identifier};
use crate::sepa::validate_any_iban;
use crate::{Currency, Date, Money, MoneyError, Transaction};

/// How far back detection looks (about 24 months).
pub(super) const LOOKBACK_DAYS: i64 = 730;
/// How far back half-yearly and yearly series are followed (four years).
pub(super) const LONG_LOOKBACK_DAYS: i64 = 1_461;
/// The cadences followed over [`LONG_LOOKBACK_DAYS`].
const LONG_CADENCES: [Cadence; 2] = [Cadence::HalfYearly, Cadence::Yearly];
/// Entries the bank dates further ahead than this are left out.
pub(super) const LOOKAHEAD_DAYS: i64 = 45;
/// The most payments of one series looked at ahead.
const MAX_DUE: usize = 400;
/// The forecast relies on series at least this confident.
pub const MIN_FORECAST_CONFIDENCE: u8 = 60;
/// A payment is still waited for this many days after the day it was
/// expected (as long as a monthly one stays active). A series of a longer
/// cadence stays active for longer, but by then its payment was most likely
/// made in a way Kontofux doesn't recognise, or won't come.
pub const MAX_LATE_DAYS: i64 = 15;
/// Least share of gaps a cadence must cover, in thousandths.
const MIN_COVERED_PERMILLE: usize = 700;
/// Fixed amounts are within 1/50 (2 %) of their median.
const FIXED_TOLERANCE_DIVISOR: i128 = 50;
/// Largest coefficient of variation of a variable amount.
const MAX_VARIABLE_CV: f64 = 0.4;
/// How close an amount must be to a cluster's median to belong to it.
#[derive(Debug, Clone, Copy)]
struct Tolerance {
    /// Within this many percent of the median…
    percent: i128,
    /// … or within this many currency units.
    units: i128,
}

/// Payments of about one amount: a subscription among one-off purchases.
const CLUSTER: Tolerance = Tolerance { percent: 15, units: 2 };
/// Payments of one fixed amount, for a cluster that holds purchases close
/// to a subscription's amount or two subscriptions with one payee (0.99
/// and 2.99).
const FIXED_CLUSTER: Tolerance = Tolerance { percent: 2, units: 0 };
/// Price changes older than this aren't news any more.
const PRICE_CHANGE_DAYS: i64 = 183;
/// The typical day of the month looks at most at this many payments.
const MAX_TYPICAL_DAY_PAYMENTS: usize = 6;
/// A manual series' confidence: the user said so.
const MANUAL_CONFIDENCE: u8 = 100;

impl Cadence {
    /// Every cadence, the shortest first.
    pub const ALL: [Cadence; 7] = [
        Cadence::Weekly,
        Cadence::BiWeekly,
        Cadence::Monthly,
        Cadence::BiMonthly,
        Cadence::Quarterly,
        Cadence::HalfYearly,
        Cadence::Yearly,
    ];

    /// The usual number of days between two payments.
    pub fn days(self) -> i64 {
        match self {
            Cadence::Weekly => 7,
            Cadence::BiWeekly => 14,
            Cadence::Monthly => 30,
            Cadence::BiMonthly => 61,
            Cadence::Quarterly => 91,
            Cadence::HalfYearly => 182,
            Cadence::Yearly => 365,
        }
    }

    /// The gaps, in days, that count as one step (inclusive).
    fn gap_range(self) -> (i64, i64) {
        match self {
            Cadence::Weekly => (6, 8),
            Cadence::BiWeekly => (12, 16),
            Cadence::Monthly => (26, 35),
            Cadence::BiMonthly => (55, 67),
            Cadence::Quarterly => (83, 99),
            Cadence::HalfYearly => (172, 192),
            Cadence::Yearly => (350, 380),
        }
    }

    /// For cadences counted in months: how many.
    fn months(self) -> Option<i64> {
        match self {
            Cadence::Weekly | Cadence::BiWeekly => None,
            Cadence::Monthly => Some(1),
            Cadence::BiMonthly => Some(2),
            Cadence::Quarterly => Some(3),
            Cadence::HalfYearly => Some(6),
            Cadence::Yearly => Some(12),
        }
    }

    /// Fewest payments that make a series: a few equal weekly purchases
    /// are a coincidence more easily than three monthly ones.
    fn min_payments(self) -> usize {
        match self {
            Cadence::Weekly => 5,
            Cadence::BiWeekly => 4,
            Cadence::Yearly => 2,
            _ => 3,
        }
    }

    /// Whether payments come once a month at most: a contract rather than
    /// the weekly shopping.
    pub(super) fn is_monthly_or_longer(self) -> bool {
        self.months().is_some()
    }

    /// Whether payments come every two months or less often: then most
    /// months have none.
    pub(super) fn is_rare(self) -> bool {
        self.months().is_some_and(|months| months >= 2)
    }

    /// Payments per month as a fraction (numerator, denominator).
    pub(super) fn per_month(self) -> (i128, i128) {
        match self {
            Cadence::Weekly => (52, 12),
            Cadence::BiWeekly => (26, 12),
            Cadence::Monthly => (1, 1),
            Cadence::BiMonthly => (1, 2),
            Cadence::Quarterly => (1, 3),
            Cadence::HalfYearly => (1, 6),
            Cadence::Yearly => (1, 12),
        }
    }

    /// Days after an expected payment until a series counts as possibly
    /// ended: half a cadence, at least five.
    pub fn grace_days(self) -> i64 {
        (self.days() / 2).max(5)
    }

    /// The typical day of the month is the median of this many latest
    /// payments: those of about a year (at most six), so a yearly payment
    /// drifting by a few days a year is expected on its latest day.
    fn typical_day_payments(self) -> usize {
        self.months()
            .map_or(MAX_TYPICAL_DAY_PAYMENTS, |months| (12 / months).clamp(1, MAX_TYPICAL_DAY_PAYMENTS as i64) as usize)
    }

    /// The cadence whose gap range holds `gap`, else the one whose usual
    /// gap is nearest.
    pub(super) fn nearest(gap: i64) -> Cadence {
        Cadence::ALL
            .into_iter()
            .find(|cadence| {
                let (low, high) = cadence.gap_range();
                (low..=high).contains(&gap)
            })
            .unwrap_or_else(|| {
                Cadence::ALL.into_iter().min_by_key(|cadence| (cadence.days() - gap).abs()).unwrap_or(Cadence::Monthly)
            })
    }
}

/// Whether a series' amount stays the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmountKind {
    /// All payments within 2 % (after the latest price change).
    Fixed,
    /// Varies, like a phone bill.
    Variable,
}

/// A fixed amount that changed recently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceChange {
    /// The earlier amount (median), as a magnitude.
    pub from: Money,
    /// The amount now, as a magnitude.
    pub to: Money,
    /// The first payment of the new amount.
    pub since: Date,
}

/// Whether a series still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SeriesStatus {
    Active,
    /// The next payment is late by more than [`Cadence::grace_days`].
    PossiblyEnded,
    /// Late by more than two and a half cadences, or the user said so.
    Ended,
}

/// A recurring payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecurringSeries {
    /// Identifies it for a [`RecurringOverride`] and
    /// [`Analysis::series_transactions`].
    pub key: SeriesKey,
    /// The counterparty as the bank wrote it on the latest payment.
    pub name: String,
    pub cadence: Cadence,
    pub amount_kind: AmountKind,
    /// What the next payment is expected to be, as a magnitude: the latest
    /// for a fixed amount, else the median of the latest three.
    pub expected_amount: Money,
    /// A change of a fixed amount in the last six months.
    pub price_change: Option<PriceChange>,
    /// The booking date of the latest payment (may lie ahead of today if
    /// the bank dates it so).
    pub last_date: Date,
    pub next_date: Date,
    pub status: SeriesStatus,
    /// The user's decision that applies, if any (to take it back).
    pub decision: Option<RecurringOverride>,
    /// The user marked it by hand with these settings (to change or remove
    /// them).
    pub manual: Option<ManualRecurring>,
    /// 0 to 100; the forecast relies on series with at least
    /// [`MIN_FORECAST_CONFIDENCE`].
    pub confidence: u8,
    /// The effective category of the latest payment.
    pub category: Option<u64>,
    /// The account of the latest payment.
    pub account: u64,
    /// A transfer between the user's own accounts.
    pub own_transfer: bool,
    /// The salary that starts report periods.
    pub salary: bool,
    /// Money moved to or from savings by its category (a savings plan),
    /// no fixed cost or income.
    pub saving: bool,
    /// Its transactions, oldest first.
    pub transactions: Vec<u64>,
}

impl RecurringSeries {
    pub fn direction(&self) -> Direction {
        self.key.direction
    }

    /// About how much it amounts to per month, as a magnitude.
    pub fn monthly_amount(&self) -> Result<Money, MoneyError> {
        let (numerator, denominator) = self.cadence.per_month();
        let monthly = div_round(i128::from(self.expected_amount.minor()) * numerator, denominator);
        Money::from_minor_i128(monthly, self.expected_amount.currency())
    }

    /// Whether the next payment is so late on `today` that it isn't waited
    /// for any more ([`MAX_LATE_DAYS`]); the series may well go on.
    pub fn is_missed(&self, today: Date) -> bool {
        missed(self.next_date, today)
    }

    /// Whether the forecast counts on it.
    pub fn is_reliable(&self) -> bool {
        self.status == SeriesStatus::Active && self.confidence >= MIN_FORECAST_CONFIDENCE
    }
}

/// The recurring payments of a scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecurringReport {
    pub currency: Currency,
    /// Active ones first (money out before money in, by next date), then
    /// possibly ended, then ended ones; transfers between own accounts are
    /// left out.
    pub series: Vec<RecurringSeries>,
    /// Active money out per month (fixed costs and subscriptions, without
    /// savings plans).
    pub monthly_out: Money,
    /// Active money in per month (regular income).
    pub monthly_in: Money,
    /// Active money out per month to savings and investments.
    pub monthly_saved: Money,
}

/// One transaction as recurring detection sees it.
#[derive(Debug, Clone)]
pub(super) struct Occurrence {
    pub transaction: u64,
    /// The booking date as the bank gives it.
    pub date: Date,
    /// Signed minor units.
    pub amount: i64,
    pub currency: Currency,
    /// Index into `Analysis::accounts`.
    pub account: u32,
    /// For a transfer between own accounts, the other side.
    pub counterpart: Counterpart,
    pub payee: PayeeKey,
    /// The counterparty as written, trimmed and shortened.
    pub name: String,
    pub category: Option<u64>,
}

impl Occurrence {
    /// `tx` as a possible recurring payment; `None` without an amount or
    /// anything naming the payee.
    pub(super) fn new(
        tx: &Transaction,
        account: u32,
        counterpart: Counterpart,
        category: Option<u64>,
    ) -> Option<Occurrence> {
        if tx.amount.minor() == 0 {
            return None;
        }
        Some(Occurrence {
            transaction: tx.id,
            date: tx.booking_date,
            amount: tx.amount.minor(),
            currency: tx.amount.currency(),
            account,
            counterpart,
            payee: payee_key(tx)?,
            name: tx.counterparty.trim().chars().take(MAX_PAYER_NAME_LEN).collect(),
            category,
        })
    }
}

/// The strongest identifier of who `tx` is with.
pub(super) fn payee_key(tx: &Transaction) -> Option<PayeeKey> {
    let creditor = tx.creditor_id.as_deref().map(normalize_identifier).filter(|id| is_valid_creditor_id(id));
    let mandate = tx.mandate_reference.as_deref().map(normalize_identifier).filter(|m| is_valid_mandate(m));
    if let (Some(creditor_id), Some(mandate)) = (creditor, mandate) {
        return Some(PayeeKey::Mandate { creditor_id, mandate });
    }
    if let Some(iban) = tx.counterparty_iban.as_deref().and_then(|iban| validate_any_iban(iban).ok()) {
        return Some(PayeeKey::Iban(iban));
    }
    let name = name_key(&tx.counterparty);
    (!name.is_empty()).then_some(PayeeKey::Name(name))
}

/// A detected series with what queries need besides its public figures.
#[derive(Debug, Clone)]
pub(super) struct Detected {
    pub series: RecurringSeries,
    /// Index of its latest payment's account.
    pub account: u32,
    /// For transfers between own accounts, the other side.
    pub counterpart: Counterpart,
    /// For monthly and longer cadences, the typical day of the month.
    pub typical_day: u32,
    /// The days of the month of its latest payments, the latest first
    /// (at most six).
    pub recent_days: Vec<u32>,
}

impl Detected {
    pub(super) fn currency(&self) -> Currency {
        self.series.expected_amount.currency()
    }

    /// The days its next payments are due on, up to `end`, without those too
    /// late on `today` to be waited for.
    pub(super) fn due(&self, today: Date, end: Date) -> impl Iterator<Item = Date> + '_ {
        // A weekly series has a few payments in a period; the bound only
        // guards odd dates.
        std::iter::successors(Some(self.series.next_date), |date| Some(self.next_after(*date)))
            .take(MAX_DUE)
            .take_while(move |date| *date <= end)
            .filter(move |date| !missed(*date, today))
    }

    /// The payment expected after one on `date`.
    pub(super) fn next_after(&self, date: Date) -> Date {
        next_after(self.series.cadence, self.typical_day, date)
    }
}

/// What a group of payments looks like, if it is a series.
#[derive(Debug, Clone, Copy)]
struct Shape {
    cadence: Cadence,
    /// Gaps of one step.
    hits: usize,
    /// Gaps of about two steps (a payment missed).
    misses: usize,
    gaps: usize,
    kind: AmountKind,
    /// Magnitude, minor units.
    expected: i128,
    price_change: Option<AmountChange>,
}

/// A price change found in a series' amounts.
#[derive(Debug, Clone, Copy)]
struct AmountChange {
    /// The earlier median, minor units.
    from: i128,
    /// The new amount, minor units.
    to: i128,
    /// Index of the first payment of the new amount.
    first: usize,
}

/// What was found twice, on accounts kept more than once.
#[derive(Debug, Default)]
pub(super) struct Copies {
    /// By transaction of a copy, the one that counts.
    pub same: HashMap<u64, u64>,
    /// By account at the bank, direction (in or not) and payee as one copy
    /// names it, how the payments that count name it.
    names: HashMap<(u32, bool, PayeeKey), Vec<PayeeKey>>,
}

impl Copies {
    /// The transaction that counts for `transaction`.
    pub(super) fn of(&self, transaction: u64) -> u64 {
        *self.same.get(&transaction).unwrap_or(&transaction)
    }

    /// How else payments to the payee of `key` are named that this name was
    /// found for: what the user decided about them is stored under it.
    fn other_names(&self, key: &SeriesKey) -> Vec<&PayeeKey> {
        let money_in = key.direction == Direction::In;
        let of_key = self.names.iter().filter(|((_, positive, payee), _)| *positive == money_in && *payee == key.payee);
        let mut others: Vec<&PayeeKey> =
            of_key.flat_map(|(_, names)| names).filter(|name| **name != key.payee).collect();
        others.sort_unstable();
        others.dedup();
        others
    }
}

/// `occurrences` without those another copy of the same account has too
/// (`banks`: per account index the account it is at the bank): same day,
/// amount and payee, as often as one copy has it. Copies may name the payee
/// differently (one has the IBAN, the other only the name), so what is left
/// then is compared without it, and gets the payee's name in the latest copy:
/// a payment only the older one has is one of the same series.
pub(super) fn without_copies(mut occurrences: Vec<Occurrence>, banks: &[u32]) -> (Vec<Occurrence>, Copies) {
    let kept_twice = |bank: &u32| banks.iter().filter(|other| *other == bank).count() > 1;
    let kept_twice: Vec<bool> = banks.iter().map(kept_twice).collect();
    let mut copies = Copies::default();
    if !kept_twice.contains(&true) {
        return (occurrences, copies);
    }
    // The copy with the latest payment names the payees of all: a series
    // that goes on doesn't change its payee in between.
    let mut latest = vec![Date::MIN; banks.len()];
    for one in &occurrences {
        let latest = &mut latest[one.account as usize];
        *latest = one.date.max(*latest);
    }
    occurrences.sort_by_key(|one| (Reverse(latest[one.account as usize]), one.account));
    type Payment = (u32, Date, i64, Currency, Option<PayeeKey>);
    // By what is kept, the accounts that have it.
    let mut held_by: HashMap<u64, Vec<u32>> = HashMap::new();
    let named = |one: &Occurrence| (banks[one.account as usize], one.amount > 0, one.payee.clone());
    for by_payee in [true, false] {
        let mut kept: HashMap<Payment, Vec<(u64, PayeeKey)>> = HashMap::new();
        occurrences.retain(|one| {
            if !kept_twice[one.account as usize] {
                return true;
            }
            let bank = banks[one.account as usize];
            let kept = kept
                .entry((bank, one.date, one.amount, one.currency, by_payee.then(|| one.payee.clone())))
                .or_default();
            let own = held_by.remove(&one.transaction).unwrap_or_else(|| vec![one.account]);
            let same = kept.iter().find(|(same, _)| held_by[same].iter().all(|account| !own.contains(account)));
            let Some((id, payee)) = same.cloned() else {
                held_by.insert(one.transaction, own);
                kept.push((one.transaction, one.payee.clone()));
                return true;
            };
            held_by.entry(id).or_default().extend(own);
            copies.same.insert(one.transaction, id);
            let names = copies.names.entry(named(one)).or_default();
            if !names.contains(&payee) {
                names.push(payee);
            }
            false
        });
    }
    for one in occurrences.iter_mut().filter(|one| kept_twice[one.account as usize]) {
        // Where they don't agree on one, nobody knows which it is.
        if let Some([name]) = copies.names.get(&named(one)).map(Vec::as_slice) {
            one.payee = name.clone();
        }
    }
    // What the first pass found to be one the second one found to be another.
    let of_first: Vec<(u64, u64)> =
        copies.same.iter().filter_map(|(&copy, same)| Some((copy, *copies.same.get(same)?))).collect();
    copies.same.extend(of_first);
    (occurrences, copies)
}

/// The payments of one payee in one currency and direction, by date.
type Groups = HashMap<(PayeeKey, Currency, bool), Vec<Occurrence>>;

/// Payments (by date) that form a series of `Shape`.
type Candidate<'a> = (Vec<&'a Occurrence>, Shape);

/// Finds the series among `occurrences` (any order, the last
/// [`LONG_LOOKBACK_DAYS`]) as of `today`; `salary` holds the transactions
/// of the salary that starts periods. Adds the series the user marked
/// (`manual`) and applies the user's `overrides`, also those for a payee
/// `copies` has another name for; the result is sorted (see
/// [`RecurringReport::series`]).
pub(super) fn detect(
    occurrences: Vec<Occurrence>,
    overrides: &[RecurringOverride],
    manual: &[ManualRecurring],
    today: Date,
    salary: &HashSet<u64>,
    copies: &Copies,
) -> Vec<Detected> {
    let mut groups: Groups = HashMap::new();
    for occurrence in occurrences {
        let key = (occurrence.payee.clone(), occurrence.currency, occurrence.amount > 0);
        groups.entry(key).or_default().push(occurrence);
    }
    for members in groups.values_mut() {
        members.sort_unstable_by_key(|o| (o.date, o.transaction));
    }
    let mut ordered: Vec<_> = groups.iter().collect();
    ordered.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let recent_start = today.add_days(-LOOKBACK_DAYS);
    let mut found = Vec::new();
    for (_, members) in ordered {
        for (payments, shape) in group_series(members, recent_start) {
            found.push(build(&payments, shape, today, salary));
        }
    }
    // One stored under a payee's name of now comes before one under another
    // name of it: the same payment may be marked on both copies.
    let (renamed, named): (Vec<_>, Vec<_>) =
        manual.iter().map(|marked| (marked, copies.other_names(&marked.key))).partition(|(_, names)| !names.is_empty());
    for (marked, names) in named.into_iter().chain(renamed) {
        add_manual(&mut found, &groups, marked, &names, copies.of(marked.transaction), today, salary);
    }
    apply_overrides(&mut found, overrides, copies);
    found.sort_by(|a, b| {
        let order = |d: &Detected| {
            (d.series.status, d.series.key.direction == Direction::In, d.series.next_date, d.series.name.to_lowercase())
        };
        order(a).cmp(&order(b)).then_with(|| a.series.transactions.cmp(&b.series.transactions))
    });
    found
}

/// The series among one payee's `members` (by date): any cadence in the
/// payments from `recent_start` on; half-yearly and yearly ones over all
/// of them where that adds older payments to a series still paid since
/// `recent_start`, replacing the shorter view of it.
fn group_series(members: &[Occurrence], recent_start: Date) -> Vec<Candidate<'_>> {
    let split = members.partition_point(|o| o.date < recent_start);
    let recent: Vec<&Occurrence> = members[split..].iter().collect();
    let mut found = series_among(&recent, &Cadence::ALL);
    if split == 0 {
        return found;
    }
    let all: Vec<&Occurrence> = members.iter().collect();
    for (payments, shape) in series_among(&all, &LONG_CADENCES) {
        let (Some(first), Some(last)) = (payments.first(), payments.last()) else { continue };
        if first.date >= recent_start || last.date < recent_start {
            continue;
        }
        let ids: HashSet<u64> = payments.iter().map(|p| p.transaction).collect();
        let overlapping: Vec<usize> =
            (0..found.len()).filter(|&index| found[index].0.iter().any(|p| ids.contains(&p.transaction))).collect();
        // It only lengthens a series of its cadence: never at the cost of
        // another cadence the last two years show among the same payments
        // (an older half-yearly rhythm doesn't hide a yearly one paid now).
        let replaces = overlapping.iter().all(|&index| {
            let (shorter, recent) = &found[index];
            recent.cadence == shape.cadence && shorter.iter().all(|p| ids.contains(&p.transaction))
        });
        if replaces {
            for index in overlapping.into_iter().rev() {
                found.remove(index);
            }
            found.push((payments, shape));
        }
    }
    found
}

/// The series among `members` (one payee's, by date) with one of
/// `cadences`: all of them as one, else their amount clusters (half-yearly
/// and yearly ones of varying amounts only standing out among the rest),
/// else clusters of one fixed amount standing out among the rest.
fn series_among<'a>(members: &[&'a Occurrence], cadences: &[Cadence]) -> Vec<Candidate<'a>> {
    if let Some(shape) = shape(members, cadences) {
        return vec![(members.to_vec(), shape)];
    }
    let mut found = Vec::new();
    for cluster in amount_clusters(members, CLUSTER) {
        // A payment service debits every purchase by one mandate: about
        // the same amount each December among other purchases is no bill.
        let rare_and_varying =
            |shape: &Shape| shape.kind == AmountKind::Variable && LONG_CADENCES.contains(&shape.cadence);
        let cluster_shape =
            shape(&cluster, cadences).filter(|shape| !rare_and_varying(shape) || stands_out(&cluster, members));
        if let Some(shape) = cluster_shape {
            found.push((cluster, shape));
            continue;
        }
        for fixed in amount_clusters(&cluster, FIXED_CLUSTER) {
            if let Some(shape) = shape(&fixed, cadences).filter(|_| stands_out(&fixed, members)) {
                found.push((fixed, shape));
            }
        }
    }
    found
}

/// Adds the series the user marked as `marked`: the payee's payments
/// within 15 % or two currency units of its amount (and the one it was
/// marked on), merged with the detected series of the same key (else the
/// one holding the payment it was marked on, `transaction`), whose payments
/// it takes over; payments of the payee's other series stay theirs. The
/// payee may have `other_names` by now. Nothing without a payment.
fn add_manual(
    found: &mut Vec<Detected>,
    groups: &Groups,
    marked: &ManualRecurring,
    other_names: &[&PayeeKey],
    transaction: u64,
    today: Date,
    salary: &HashSet<u64>,
) {
    let key = &marked.key;
    let currency = key.amount.currency();
    let payees: Vec<&PayeeKey> = std::iter::once(&key.payee).chain(other_names.iter().copied()).collect();
    let mut members: Vec<&Occurrence> = payees
        .iter()
        .filter_map(|&payee| groups.get(&(payee.clone(), currency, key.direction == Direction::In)))
        .flatten()
        .collect();
    members.sort_by_key(|o| (o.date, o.transaction));
    let detected_here = |detected: &Detected| {
        let series = &detected.series;
        series.manual.is_none()
            && payees.contains(&&series.key.payee)
            && series.key.direction == key.direction
            && detected.currency() == currency
    };
    // The detected series of about its amount, else the one holding the
    // payment it was marked on: the user changed that series' amount.
    let of_its_amount = |payee: &&PayeeKey| {
        let named = SeriesKey { payee: (*payee).clone(), ..key.clone() };
        find_series(found.iter().map(|d| &d.series), &named).filter(|&index| detected_here(&found[index]))
    };
    let merged = payees.iter().find_map(of_its_amount).or_else(|| {
        found.iter().position(|detected| detected_here(detected) && detected.series.transactions.contains(&transaction))
    });
    let mut theirs: HashSet<u64> = HashSet::new();
    let mut merged_ids: HashSet<u64> = HashSet::new();
    for (index, detected) in found.iter().enumerate() {
        // One marked under another name of the payee has its payments, too.
        let ids = if Some(index) == merged { &mut merged_ids } else { &mut theirs };
        ids.extend(detected.series.transactions.iter().copied());
    }
    let wanted = i128::from(key.amount.minor());
    let payments: Vec<&Occurrence> = members
        .into_iter()
        .filter(|o| !theirs.contains(&o.transaction))
        .filter(|o| {
            o.transaction == transaction
                || merged_ids.contains(&o.transaction)
                || near((i128::from(o.amount).abs() - wanted).abs(), wanted, currency, CLUSTER)
        })
        .collect();
    if payments.is_empty() {
        return;
    }
    let base = merged.map(|index| found.remove(index));
    found.push(build_manual(&payments, marked, base.as_ref(), today, salary));
}

/// The series of `payments` (by date, at least one) the user marked as
/// `marked`, merged with the detected series `base`: the user's cadence,
/// amount and next date, reliable while active.
fn build_manual(
    payments: &[&Occurrence],
    marked: &ManualRecurring,
    base: Option<&Detected>,
    today: Date,
    salary: &HashSet<u64>,
) -> Detected {
    let cadence = marked.cadence;
    let gaps = payments.len() - 1;
    let kind = base.map_or(AmountKind::Fixed, |base| base.series.amount_kind);
    let expected = i128::from(marked.key.amount.minor());
    let shape = Shape { cadence, hits: gaps, misses: 0, gaps, kind, expected, price_change: None };
    let mut detected = build(payments, shape, today, salary);
    let series = &mut detected.series;
    let following = series.next_date;
    // The user's date until a payment comes within half a cadence of it.
    series.next_date = match marked.next {
        Some(next) if series.last_date < next.add_days(-(cadence.days() / 2)) => next,
        _ => following,
    };
    series.status = status(cadence, series.next_date, today);
    series.key = marked.key.clone();
    series.confidence = MANUAL_CONFIDENCE;
    series.price_change = base.and_then(|base| base.series.price_change);
    series.manual = Some(marked.clone());
    detected
}

/// The series of `found` that `key` stands for: same payee, direction and
/// currency, the expected amount nearest to the key's (within 15 % or two
/// currency units of it).
pub(super) fn find_series<'a>(found: impl Iterator<Item = &'a RecurringSeries>, key: &SeriesKey) -> Option<usize> {
    let wanted = i128::from(key.amount.minor());
    found
        .enumerate()
        .filter(|(_, s)| {
            s.key.payee == key.payee
                && s.key.direction == key.direction
                && s.expected_amount.currency() == key.amount.currency()
        })
        .map(|(index, s)| (index, (i128::from(s.expected_amount.minor()) - wanted).abs()))
        .filter(|&(_, difference)| near(difference, wanted, key.amount.currency(), CLUSTER))
        .min_by_key(|&(index, difference)| (difference, index))
        .map(|(index, _)| index)
}

/// Whether `key` stands for the same series as `other`: same payee,
/// direction and currency, an amount within 15 % or two currency units of
/// `other`'s.
pub(crate) fn same_series(key: &SeriesKey, other: &SeriesKey) -> bool {
    let currency = other.amount.currency();
    let wanted = i128::from(other.amount.minor());
    key.payee == other.payee
        && key.direction == other.direction
        && key.amount.currency() == currency
        && near((i128::from(key.amount.minor()) - wanted).abs(), wanted, currency, CLUSTER)
}

/// Whether an amount `difference` away from `reference` may be a payment of
/// the same series or order.
pub(super) fn about_the_amount(difference: i128, reference: i128, currency: Currency) -> bool {
    near(difference, reference, currency, CLUSTER)
}

/// Whether two amounts `difference` apart are close for `reference`.
fn near(difference: i128, reference: i128, currency: Currency, tolerance: Tolerance) -> bool {
    let unit = 10i128.pow(currency.exponent());
    difference * 100 <= reference * tolerance.percent || difference <= tolerance.units * unit
}

/// Marks or drops the series the user decided about; a series the user
/// marked by hand isn't dropped. Of a payee that has one other name in
/// `copies` by now, it is the series under that one.
fn apply_overrides(found: &mut Vec<Detected>, overrides: &[RecurringOverride], copies: &Copies) {
    let mut drop = vec![false; found.len()];
    for decided in overrides {
        let position = |key: &SeriesKey| find_series(found.iter().map(|d| &d.series), key);
        let renamed = || match copies.other_names(&decided.key)[..] {
            [name] => position(&SeriesKey { payee: name.clone(), ..decided.key.clone() }),
            _ => None,
        };
        let Some(index) = position(&decided.key).or_else(renamed) else { continue };
        let series = &mut found[index].series;
        match decided.decision {
            RecurringDecision::NotRecurring => drop[index] = series.manual.is_none(),
            // A payment after the one it ended with: it resumed.
            RecurringDecision::Ended { last } if series.last_date <= last => {
                series.status = SeriesStatus::Ended;
                series.decision = Some(decided.clone());
            }
            RecurringDecision::Ended { .. } => {}
        }
    }
    let mut index = 0;
    found.retain(|_| {
        index += 1;
        !drop[index - 1]
    });
}

/// `members` (by date) split by amount: clusters of payments within
/// `tolerance` of the cluster's median, each by date; payments outside
/// every cluster are left out.
fn amount_clusters<'a>(members: &[&'a Occurrence], tolerance: Tolerance) -> Vec<Vec<&'a Occurrence>> {
    let Some(first) = members.first() else { return Vec::new() };
    let unit = 10i128.pow(first.currency.exponent());
    let magnitude = |o: &Occurrence| i128::from(o.amount).abs();
    let mut by_amount: Vec<&Occurrence> = members.to_vec();
    by_amount.sort_by_key(|o| (magnitude(o), o.date, o.transaction));

    let mut clusters = Vec::new();
    let mut start = 0;
    while start < by_amount.len() {
        let low = magnitude(by_amount[start]);
        // Twice the tolerance: the median lies in the middle.
        let limit = (low * (100 + 2 * tolerance.percent) / 100).max(low + 2 * tolerance.units * unit);
        let end = start + by_amount[start..].iter().take_while(|o| magnitude(o) <= limit).count();
        let span = &by_amount[start..end];
        let mut amounts: Vec<i128> = span.iter().map(|o| magnitude(o)).collect();
        if let Some(center) = median(&mut amounts) {
            let mut kept: Vec<&Occurrence> = span
                .iter()
                .copied()
                .filter(|o| near((magnitude(o) - center).abs(), center, o.currency, tolerance))
                .collect();
            if kept.len() >= 2 {
                kept.sort_by_key(|o| (o.date, o.transaction));
                clusters.push(kept);
            }
        }
        start = end;
    }
    clusters
}

/// Whether `series` (by date), payments of one amount picked from the
/// payee's `payments`, is more than every n-th of a denser stream: at most
/// one other payment to the payee per gap. Weekly shopping whose basket
/// costs the same every fourth week isn't a monthly payment.
fn stands_out(series: &[&Occurrence], payments: &[&Occurrence]) -> bool {
    let (Some(first), Some(last)) = (series.first(), series.last()) else { return false };
    let within = payments.iter().filter(|o| (first.date..=last.date).contains(&o.date)).count();
    within.saturating_sub(series.len()) < series.len()
}

/// The shape of `payments` (by date) if they form a series of one of
/// `cadences`.
fn shape(payments: &[&Occurrence], cadences: &[Cadence]) -> Option<Shape> {
    if payments.len() < 2 {
        return None;
    }
    let gaps: Vec<i64> = payments.windows(2).map(|pair| pair[0].date.days_until(pair[1].date)).collect();
    let (cadence, hits, misses) = cadences
        .iter()
        .filter(|cadence| payments.len() >= cadence.min_payments())
        .filter_map(|&cadence| {
            let (low, high) = cadence.gap_range();
            let hits = gaps.iter().filter(|gap| (low..=high).contains(gap)).count();
            let misses = gaps.iter().filter(|gap| (2 * low..=2 * high).contains(gap)).count();
            let covered = (hits + misses) * 1000 >= gaps.len() * MIN_COVERED_PERMILLE;
            (covered && hits > misses).then_some((cadence, hits, misses))
        })
        .max_by_key(|&(cadence, hits, misses)| (hits + misses, hits, Reverse(cadence)))?;

    let amounts: Vec<i128> = payments.iter().map(|p| i128::from(p.amount).abs()).collect();
    // A bill varies; two payments that differ are no sign of one, and
    // half-yearly or yearly ones only with a direct debit mandate.
    let may_vary = payments.len() >= 3
        && match payments[0].payee {
            PayeeKey::Mandate { .. } => cadence.months().is_some(),
            PayeeKey::Iban(_) => cadence.months().is_some() && cadence <= Cadence::Quarterly,
            PayeeKey::Name(_) => false,
        };
    let (low, high) = cadence.gap_range();
    let last_on_cadence = gaps.last().is_some_and(|gap| (low..=high).contains(gap));
    let new_price = last_on_cadence.then_some(payments[0].currency);
    let (kind, price_change) = amount_kind(&amounts, may_vary, new_price)?;
    let last = *amounts.last()?;
    let expected = match kind {
        AmountKind::Fixed => last,
        AmountKind::Variable => median(&mut amounts[amounts.len().saturating_sub(3)..].to_vec())?,
    };
    Some(Shape { cadence, hits, misses, gaps: gaps.len(), kind, expected, price_change })
}

/// Whether `amounts` (magnitudes, by date) are fixed or variable, and a
/// price change: the latest two or more equal amounts differing by more
/// than 2 % from the earlier ones, which were fixed. `None` if they vary
/// too much or (unless `may_vary`) at all. Failing that, with
/// `new_price` (the latest payment came on time; its currency) a latest
/// amount alone that differs from the fixed earlier ones, but within 15 %
/// or two currency units (not a one-off purchase), is taken as a price
/// change too, so the series doesn't drop out (or expect the old amount
/// again) for a cadence.
fn amount_kind(
    amounts: &[i128],
    may_vary: bool,
    new_price: Option<Currency>,
) -> Option<(AmountKind, Option<AmountChange>)> {
    let last = *amounts.last()?;
    let run = amounts.iter().rev().take_while(|&&amount| amount == last).count();
    if run >= 2 && run < amounts.len() {
        let earlier = &amounts[..amounts.len() - run];
        let before = median(&mut earlier.to_vec())?;
        if (last - before).abs() * FIXED_TOLERANCE_DIVISOR > before && is_fixed(earlier) {
            return Some((
                AmountKind::Fixed,
                Some(AmountChange { from: before, to: last, first: amounts.len() - run }),
            ));
        }
    }
    if is_fixed(amounts) {
        Some((AmountKind::Fixed, None))
    } else if may_vary && is_moderately_variable(amounts) {
        Some((AmountKind::Variable, None))
    } else {
        let earlier = &amounts[..amounts.len() - 1];
        let before = median(&mut earlier.to_vec())?;
        let plausible = new_price.is_some_and(|currency| near((last - before).abs(), before, currency, CLUSTER));
        (run == 1 && plausible && earlier.len() >= 2 && is_fixed(earlier))
            .then_some((AmountKind::Fixed, Some(AmountChange { from: before, to: last, first: amounts.len() - 1 })))
    }
}

/// All within 2 % of their median.
fn is_fixed(amounts: &[i128]) -> bool {
    let Some(center) = median(&mut amounts.to_vec()) else { return false };
    amounts.iter().all(|&amount| (amount - center).abs() * FIXED_TOLERANCE_DIVISOR <= center)
}

/// A coefficient of variation of at most 40 % (floating point only for
/// this statistical test).
fn is_moderately_variable(amounts: &[i128]) -> bool {
    let count = amounts.len() as f64;
    let mean = amounts.iter().map(|&a| a as f64).sum::<f64>() / count;
    if mean <= 0.0 {
        return false;
    }
    let variance = amounts.iter().map(|&a| (a as f64 - mean).powi(2)).sum::<f64>() / count;
    variance.sqrt() / mean <= MAX_VARIABLE_CV
}

/// The series of `payments` (by date, at least two) shaped `shape`.
fn build(payments: &[&Occurrence], shape: Shape, today: Date, salary: &HashSet<u64>) -> Detected {
    let latest = payments[payments.len() - 1];
    let currency = latest.currency;
    let money = |minor: i128| Money::from_minor_i128(minor, currency).unwrap_or(Money::zero(currency));
    let days: Vec<u32> =
        payments.iter().rev().take(shape.cadence.typical_day_payments()).map(|p| p.date.day()).collect();
    let typical_day = typical_day(&days).unwrap_or(latest.date.day());
    let last_date = latest.date;
    let next_date = next_after(shape.cadence, typical_day, last_date);
    let price_change = shape.price_change.and_then(|change| {
        let since = payments[change.first].date;
        (since.days_until(today) <= PRICE_CHANGE_DAYS).then(|| PriceChange {
            from: money(change.from),
            to: money(change.to),
            since,
        })
    });
    let direction = if latest.amount > 0 { Direction::In } else { Direction::Out };
    let expected_amount = money(shape.expected);
    let name = payments
        .iter()
        .rev()
        .map(|p| p.name.as_str())
        .find(|name| !name.is_empty())
        .map_or_else(|| payee_text(&latest.payee), str::to_string);
    let series = RecurringSeries {
        key: SeriesKey { payee: latest.payee.clone(), direction, amount: expected_amount },
        name,
        cadence: shape.cadence,
        amount_kind: shape.kind,
        expected_amount,
        price_change,
        last_date,
        next_date,
        status: status(shape.cadence, next_date, today),
        decision: None,
        manual: None,
        confidence: confidence(payments.len(), &shape, &latest.payee),
        category: latest.category,
        account: 0,
        own_transfer: latest.counterpart.is_transfer(),
        salary: payments.iter().any(|p| salary.contains(&p.transaction)),
        saving: false,
        transactions: payments.iter().map(|p| p.transaction).collect(),
    };
    let recent_days = payments.iter().rev().take(MAX_TYPICAL_DAY_PAYMENTS).map(|p| p.date.day()).collect();
    Detected { series, account: latest.account, counterpart: latest.counterpart, typical_day, recent_days }
}

/// The usual day of the month of payments on `days`: their median, taken
/// across the turn of the month when they straddle it (30, 31, 1, 2 gives
/// the 31st, not the 16th); 31 stands for the month's last day.
fn typical_day(days: &[u32]) -> Option<u32> {
    let (low, high) = (*days.iter().min()?, *days.iter().max()?);
    let wraps = high - low > 15;
    let mut shifted: Vec<i128> =
        days.iter().map(|&day| i128::from(if wraps && day <= 15 { day + 31 } else { day })).collect();
    let day = median(&mut shifted)?;
    Some((if day > 31 { day - 31 } else { day }).clamp(1, 31) as u32)
}

/// The payee's identifier, for a series whose payments name nobody.
fn payee_text(payee: &PayeeKey) -> String {
    match payee {
        PayeeKey::Mandate { creditor_id, .. } => creditor_id.clone(),
        PayeeKey::Iban(iban) => iban.clone(),
        PayeeKey::Name(name) => name.clone(),
    }
}

/// Whether a payment expected on `date` isn't waited for on `today` any
/// more.
pub(super) fn missed(date: Date, today: Date) -> bool {
    date.days_until(today) > MAX_LATE_DAYS
}

/// When a series due on `next` stands as of `today`.
fn status(cadence: Cadence, next: Date, today: Date) -> SeriesStatus {
    let overdue = next.days_until(today);
    if overdue * 2 > 5 * cadence.days() {
        SeriesStatus::Ended
    } else if overdue > cadence.grace_days() {
        SeriesStatus::PossiblyEnded
    } else {
        SeriesStatus::Active
    }
}

/// 0 to 100 from the number of payments, how regular their gaps are, the
/// amount kind and how well the payee is identified; series of fewer than
/// three payments (yearly ones) stay low, unless they are a fixed direct
/// debit, which just reaches [`MIN_FORECAST_CONFIDENCE`].
fn confidence(payments: usize, shape: &Shape, payee: &PayeeKey) -> u8 {
    let count = payments.min(12) * 25 / 12;
    let regularity = (2 * shape.hits + shape.misses) * 25 / (2 * shape.gaps.max(1));
    let amount = match shape.kind {
        AmountKind::Fixed => 25,
        AmountKind::Variable => 12,
    };
    let key = match payee {
        PayeeKey::Mandate { .. } => 25,
        PayeeKey::Iban(_) => 18,
        PayeeKey::Name(_) => 10,
    };
    let total = count + regularity + amount + key;
    // Two payments (yearly ones) are a weak sign, except for the same
    // amount a year apart by the same direct debit mandate (an insurance,
    // a membership): with two years looked at, a yearly payment never has
    // three, and the forecast should know it is due.
    let cap = match payee {
        _ if payments >= 3 => 100,
        PayeeKey::Mandate { .. } if shape.kind == AmountKind::Fixed && shape.hits == shape.gaps => {
            usize::from(MIN_FORECAST_CONFIDENCE)
        }
        _ => 40,
    };
    total.min(cap) as u8
}

/// The payment expected one cadence after `date`: for cadences in months
/// on `typical_day` (clamped to the month), in the month nearest to an
/// average step after `date`.
fn next_after(cadence: Cadence, typical_day: u32, date: Date) -> Date {
    let Some(months) = cadence.months() else {
        return date.add_days(cadence.days());
    };
    // An average month has 30.44 days.
    let target = date.add_days(div_round(i128::from(months) * 3_044, 100) as i64);
    let (year, month) = (i64::from(date.year()), date.month());
    (months - 1..=months + 1)
        .map(|offset| {
            let (year, month) = add_months(year, month, offset);
            month_day(year, month, typical_day)
        })
        .min_by_key(|candidate| (candidate.days_until(target).abs(), *candidate))
        .unwrap_or(target)
}

impl Analysis {
    /// The recurring payments of accounts in `scope` in its report
    /// currency; see [`RecurringReport`].
    pub fn recurring(&self, scope: ReportScope) -> Result<RecurringReport, MoneyError> {
        let filter = self.filter(scope);
        let currency = filter.currency;
        let mut report = RecurringReport {
            currency,
            series: Vec::new(),
            monthly_out: Money::zero(currency),
            monthly_in: Money::zero(currency),
            monthly_saved: Money::zero(currency),
        };
        let (mut monthly_out, mut monthly_in, mut monthly_saved) = (0i128, 0i128, 0i128);
        for detected in &self.recurring {
            // Payments into a securities account (a savings plan with a
            // linked purchase) are listed as savings, also where the scope
            // holds both sides; other transfers between own accounts aren't.
            let into_depot = matches!(detected.counterpart, Counterpart::Account(other) if self.is_depot(other));
            let skipped = detected.series.own_transfer && !into_depot;
            if !filter.mask[detected.account as usize] || detected.currency() != currency || skipped {
                continue;
            }
            let mut series = std::borrow::Cow::Borrowed(&detected.series);
            if into_depot {
                series.to_mut().saving = true;
            }
            if series.status == SeriesStatus::Active {
                let monthly = i128::from(series.monthly_amount()?.minor());
                match (series.key.direction, series.saving) {
                    (Direction::Out, true) => monthly_saved += monthly,
                    (Direction::In, true) => {}
                    (Direction::Out, false) => monthly_out += monthly,
                    (Direction::In, false) => monthly_in += monthly,
                }
            }
            report.series.push(series.into_owned());
        }
        report.monthly_out = Money::from_minor_i128(monthly_out, currency)?;
        report.monthly_in = Money::from_minor_i128(monthly_in, currency)?;
        report.monthly_saved = Money::from_minor_i128(monthly_saved, currency)?;
        Ok(report)
    }

    /// The transactions of the series `key` stands for (see
    /// [`SeriesKey`]), oldest first; empty if there is none.
    pub fn series_transactions(&self, key: &SeriesKey) -> Vec<u64> {
        find_series(self.recurring.iter().map(|d| &d.series), key)
            .map(|index| self.recurring[index].series.transactions.clone())
            .unwrap_or_default()
    }

    /// The recurring payment transaction `id` belongs to, if any.
    pub fn series_of_transaction(&self, id: u64) -> Option<&RecurringSeries> {
        self.series_of.get(&id).map(|&index| &self.recurring[index as usize].series)
    }

    /// What "Mark as Recurring…" proposes for `transactions` (one payee's
    /// payments in one direction and currency): the series the latest
    /// belongs to, else the latest amount and a cadence guessed from
    /// their dates (monthly for one).
    pub fn recurring_proposal(&self, transactions: &[&Transaction]) -> Result<RecurringProposal, ProposalError> {
        let latest = transactions.iter().max_by_key(|tx| (tx.booking_date, tx.id)).ok_or(ProposalError::NoPayee)?;
        let payee = payee_key(latest).filter(|_| latest.amount.minor() != 0).ok_or(ProposalError::NoPayee)?;
        let direction = if latest.amount.minor() > 0 { Direction::In } else { Direction::Out };
        let currency = latest.amount.currency();
        let same = |tx: &&&Transaction| {
            tx.amount.currency() == currency
                && (tx.amount.minor() > 0) == (direction == Direction::In)
                && tx.amount.minor() != 0
                && payee_key(tx).as_ref() == Some(&payee)
        };
        if !transactions.iter().all(|tx| same(&tx)) {
            return Err(ProposalError::Mixed);
        }
        let name: String = latest.counterparty.trim().chars().take(MAX_PAYER_NAME_LEN).collect();
        let name = if name.is_empty() { payee_text(&payee) } else { name };
        let amount = latest.amount.checked_abs().map_err(|_| ProposalError::NoPayee)?;
        if let Some(index) = self.series_of.get(&latest.id) {
            let detected = &self.recurring[*index as usize];
            let series = &detected.series;
            return Ok(RecurringProposal {
                key: series.manual.as_ref().map_or_else(
                    || SeriesKey { payee, direction, amount: series.expected_amount },
                    |manual| manual.key.clone(),
                ),
                name: series.name.clone(),
                cadence: series.cadence,
                last_date: series.last_date,
                recent_days: detected.recent_days.clone(),
                current: Some((series.cadence, series.next_date)),
                transaction: series.manual.as_ref().map_or(latest.id, |manual| manual.transaction),
                existing: series.manual.clone(),
            });
        }
        let mut dates: Vec<Date> = transactions.iter().map(|tx| tx.booking_date).collect();
        dates.sort_unstable();
        dates.dedup();
        let mut gaps: Vec<i128> = dates.windows(2).map(|pair| i128::from(pair[0].days_until(pair[1]))).collect();
        let cadence = median(&mut gaps).map_or(Cadence::Monthly, |gap| Cadence::nearest(gap as i64));
        let recent_days: Vec<u32> = dates.iter().rev().take(MAX_TYPICAL_DAY_PAYMENTS).map(|d| d.day()).collect();
        Ok(RecurringProposal {
            key: SeriesKey { payee, direction, amount },
            name,
            cadence,
            last_date: latest.booking_date,
            recent_days,
            current: None,
            transaction: latest.id,
            existing: None,
        })
    }
}

/// Why transactions can't be marked as one recurring payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalError {
    /// None given, or the latest names no payee or has no amount.
    NoPayee,
    /// They have different payees, directions or currencies.
    Mixed,
}

/// What "Mark as Recurring…" starts with (see
/// [`Analysis::recurring_proposal`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecurringProposal {
    /// Payee, direction and the expected amount (for a series marked
    /// before, its key as stored).
    pub key: SeriesKey,
    /// The payee as the bank wrote it.
    pub name: String,
    /// The proposed cadence.
    pub cadence: Cadence,
    /// The latest payment's date.
    pub last_date: Date,
    /// The days of the month of the latest payments, the latest first.
    recent_days: Vec<u32>,
    /// The series' cadence and next date, for one already detected.
    current: Option<(Cadence, Date)>,
    /// The payment to mark it on.
    pub transaction: u64,
    /// The user's settings, for a series marked by hand before.
    pub existing: Option<ManualRecurring>,
}

impl RecurringProposal {
    /// The next payment by `cadence` after the latest one, as detection
    /// expects it.
    pub fn following(&self, cadence: Cadence) -> Date {
        next_after(cadence, self.typical_day(cadence), self.last_date)
    }

    /// The typical day of the month of the payments for `cadence`.
    fn typical_day(&self, cadence: Cadence) -> u32 {
        let count = cadence.typical_day_payments().min(self.recent_days.len());
        typical_day(&self.recent_days[..count]).unwrap_or(self.last_date.day())
    }

    /// The next payment to propose by `cadence` as of `today`: the
    /// series' own if it has this cadence, else the one following the
    /// latest payment; moved on by whole cadences to today at the
    /// earliest (the user marks a payment that still runs).
    pub fn proposed_next(&self, cadence: Cadence, today: Date) -> Date {
        let mut next = match self.current {
            Some((current, next)) if current == cadence => next,
            _ => self.following(cadence),
        };
        // Bounded: weekly steps over the four years looked back, and more.
        for _ in 0..1_000 {
            if next >= today {
                break;
            }
            next = next_after(cadence, self.typical_day(cadence), next);
        }
        next
    }

    /// What to store as the user's next date when they chose `chosen` with
    /// `cadence`: nothing if it is the one following the latest payment,
    /// so the series keeps following its payments.
    pub fn next_setting(&self, cadence: Cadence, chosen: Date) -> Option<Date> {
        (chosen != self.following(cadence)).then_some(chosen)
    }

    /// The settings to store for `cadence`, the expected `amount` (a
    /// magnitude in the key's currency) and the `next` date chosen.
    pub fn manual(&self, cadence: Cadence, amount: Money, next: Date) -> ManualRecurring {
        ManualRecurring {
            key: SeriesKey { amount, ..self.key.clone() },
            cadence,
            next: self.next_setting(cadence, next),
            transaction: self.transaction,
            earlier: self.existing.as_ref().map(|existing| existing.earlier.clone()).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests;
