/* salary.rs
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

// Salary detection: which regular income starts the report periods, and
// on which day it usually arrives (design: docs/architecture.md, "Reports engine").
//
// Global over all accounts, from the incoming payments of the last 18
// months (`Payment`s, built by `analysis`: report currency, checking
// accounts, no transfers between the user's own accounts, no money the
// user or the rules filed under a category that isn't income):
//
// 1. Payments are grouped by payer: by IBAN and by name without legal form
//    ("ACME GmbH" = "ACME AG"); an IBAN and a name met on one payment join
//    their groups, so an employer that changed banks stays one payer.
// 2. A payer's payments at most 10 days apart form one cycle; per cycle
//    the payment closest to the payer's typical amount is the *main*
//    payment, the others are extras (bonus, correction). Cycles below half
//    the typical amount, and off-cycle ones (less than 20 days after the
//    previous main and not within 0.7-1.5 of the typical amount), are
//    extras too, so a separate bonus never starts a period; so is one as
//    large as a salary less than 20 days after one and before the next, if
//    the payments say they are a salary.
// 3. Regular: at least 3 mains (2 with a strong signal), 80 % of gaps
//    20-45 days (or a short and a long gap making two months, as around an
//    early December salary; breaks over 75 days, a leave, don't count),
//    median gap 27-35 days, and three quarters of the latest 12 within 4
//    days of the day of the month of one of the two before (a freelancer's
//    payouts aren't). Stable: 75 % of mains within 0.7-1.5 of
//    the median of the last six (raises and bonuses pass).
// 4. Scored by signals (salary booking codes, salary words), regularity,
//    stability, share among regular incomes and history; words like
//    "Kindergeld", "Erstattung" or "Miete" count against it.
// 5. The anchor is the payer the user confirmed, else the best payer
//    that is regular, stable, has a signal or at least half of the regular
//    income, isn't rejected, and isn't mainly benefits (Kindergeld never
//    anchors on its own) or refunds, rent or interest without a salary
//    signal; one still paying (within 70 days) first. Without one in the
//    last 18 months, the 18 months before are searched, and so on, so past
//    periods keep their salaries during a long leave. Without any, periods
//    follow calendar months.
// 6. A pay-day rule (`PayDay`) fitted on the last 12 mains (the last 6
//    after a change of pay day) tells when the next salary is due and
//    fills periods where a salary is missing.

use std::collections::HashMap;

use super::model::{BuiltinCategory, PayerKey, SalaryChoice};
use super::stats::median;
use super::text::{normalize_capped, normalize_identifier, MAX_TRANSACTION_TEXT_LEN};
use crate::sepa::validate_any_iban;
use crate::{Currency, Date, Money, Transaction};

/// Longest [`PayerKey::name`], in bytes.
pub const MAX_PAYER_NAME_LEN: usize = 140;
/// Most payers the user can have said aren't their salary.
pub const MAX_REJECTED_PAYERS: usize = 100;
/// How far back detection looks (about 18 months).
const LOOKBACK_DAYS: i64 = 548;
/// Payments of one payer at most this many days apart are one cycle.
const CLUSTER_DAYS: i64 = 10;
/// Fewer days between two salaries make the later one off-cycle.
const MIN_CYCLE_DAYS: i64 = 20;
/// A payer whose last salary is older isn't active any more: a month
/// and a missed salary's grace period (see `periods`), so one late or
/// missing salary doesn't end salary periods.
const ACTIVE_DAYS: i64 = 70;
/// A longer gap between two salaries is a break (a leave), not part of
/// their rhythm.
const MAX_RHYTHM_GAP_DAYS: i64 = 75;
/// How many candidates [`SalaryAnalysis::candidates`] lists at most.
const MAX_CANDIDATES: usize = 10;
/// The typical amount is the median of this many latest mains.
const RECENT_MAINS: usize = 6;
/// The pay-day rule is fitted on this many latest mains.
const FIT_MAINS: usize = 12;

/// Name parts that are only a legal form; left out of a payer's name key.
const LEGAL_FORMS: &[&str] = &[
    "ag",
    "bv",
    "co",
    "e",
    "eg",
    "ev",
    "gbr",
    "gmbh",
    "haftungsbeschraenkt",
    "inc",
    "kg",
    "kgaa",
    "llc",
    "ltd",
    "mbh",
    "nv",
    "ohg",
    "plc",
    "sa",
    "sarl",
    "se",
    "srl",
    "ug",
    "v",
];
/// Word beginnings that name a salary or pension ("Gehaltszahlung").
const SALARY_WORDS: &[&str] =
    &["bezuege", "besoldung", "entgelt", "gehalt", "lohn", "payroll", "pension", "rente", "salary", "versorgung"];
/// Word parts of incomes that aren't a salary ("Steuererstattung").
const NOT_SALARY_WORDS: &[&str] = &["dividende", "erstattung", "miete", "rueckzahlung", "unterhalt", "zinsen"];
/// Word parts of social benefits ("Kindergeld"), which never anchor
/// periods on their own.
const BENEFIT_WORDS: &[&str] = &[
    "arbeitslosengeld",
    "buergergeld",
    "elterngeld",
    "familienkasse",
    "jobcenter",
    "kindergeld",
    "kinderzuschlag",
    "wohngeld",
];

impl PayerKey {
    /// The key of a payer with this IBAN (if it is a valid one) and name
    /// (normalised, legal form left out); `None` if neither identifies
    /// anyone.
    pub fn new(iban: Option<&str>, name: &str) -> Option<PayerKey> {
        let key = PayerKey { iban: iban.and_then(|iban| validate_any_iban(iban).ok()), name: name_key(name) };
        (key.iban.is_some() || !key.name.is_empty()).then_some(key)
    }

    /// Whether this key is one [`PayerKey::new`] makes.
    pub(crate) fn is_canonical(&self) -> bool {
        let iban_ok = self.iban.as_deref().is_none_or(|iban| validate_any_iban(iban).ok().as_deref() == Some(iban));
        iban_ok && (self.iban.is_some() || !self.name.is_empty()) && name_key(&self.name) == self.name
    }
}

/// Whether a normalised word names a salary or pension ("Gehalt").
pub(crate) fn is_salary_word(word: &str) -> bool {
    SALARY_WORDS.iter().any(|start| word.starts_with(start))
}

/// A payer's name the way payers are compared: normalised (see
/// `reports::text`), at most [`MAX_PAYER_NAME_LEN`] bytes, without legal
/// forms ("ACME Software GmbH & Co. KG" -> "acme software"); the whole
/// normalised name if it is only a legal form.
pub(crate) fn name_key(name: &str) -> String {
    let normalized = normalize_capped(name, MAX_PAYER_NAME_LEN);
    let stripped = normalized.split(' ').filter(|word| !LEGAL_FORMS.contains(word)).collect::<Vec<_>>().join(" ");
    if stripped.is_empty() {
        normalized
    } else {
        stripped
    }
}

/// What speaks for or against one incoming payment being a salary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Signals {
    /// A salary booking code (GVC 153/053, purpose code SALA/PENS), or the
    /// user filed it under Salary by hand or by rule.
    pub strong: bool,
    /// A salary word in the counterparty or purpose.
    pub keyword: bool,
    /// A refund, rent, maintenance or interest.
    pub negative: bool,
    /// A social benefit such as Kindergeld.
    pub benefit: bool,
}

impl Signals {
    /// The signals of `tx`, whose effective category has the built-in key
    /// `category` (`chosen_by_user`: by hand or by the user's rule).
    pub(crate) fn of(tx: &Transaction, category: Option<BuiltinCategory>, chosen_by_user: bool) -> Signals {
        let code = tx.transaction_code.as_deref().map(normalize_identifier);
        let purpose_code = tx.purpose_code.as_deref().map(normalize_identifier);
        let mut signals = Signals {
            strong: matches!(code.as_deref(), Some("153" | "053"))
                || matches!(purpose_code.as_deref(), Some("SALA" | "PENS"))
                || (chosen_by_user && category == Some(BuiltinCategory::Salary)),
            negative: matches!(category, Some(BuiltinCategory::Refunds | BuiltinCategory::InterestDividends)),
            benefit: category == Some(BuiltinCategory::Benefits),
            keyword: false,
        };
        for text in [&tx.counterparty, &tx.purpose] {
            let text = normalize_capped(text, MAX_TRANSACTION_TEXT_LEN);
            for word in text.split(' ') {
                signals.keyword |= SALARY_WORDS.iter().any(|w| word.starts_with(w));
                signals.negative |= NOT_SALARY_WORDS.iter().any(|w| word.contains(w));
                signals.benefit |= BENEFIT_WORDS.iter().any(|w| word.contains(w));
            }
        }
        signals
    }
}

/// An incoming payment that could be a salary (see the module
/// documentation for which ones are).
#[derive(Debug, Clone)]
pub(crate) struct Payment {
    pub transaction: u64,
    /// The booking date, at most `today` (it has arrived, as reports
    /// count it).
    pub date: Date,
    /// In minor units, above zero.
    pub amount: i64,
    pub pending: bool,
    /// The payer's IBAN, if valid.
    pub iban: Option<String>,
    /// [`name_key`] of the counterparty.
    pub name: String,
    /// The counterparty as the bank wrote it (trimmed, shortened).
    pub counterparty: String,
    pub signals: Signals,
}

impl Payment {
    /// `tx` as a possible salary payment; `None` if it isn't incoming or
    /// names no payer.
    pub(crate) fn new(tx: &Transaction, today: Date, signals: Signals) -> Option<Payment> {
        if tx.amount.minor() <= 0 {
            return None;
        }
        let iban = tx.counterparty_iban.as_deref().and_then(|iban| validate_any_iban(iban).ok());
        let name = name_key(&tx.counterparty);
        if iban.is_none() && name.is_empty() {
            return None;
        }
        Some(Payment {
            transaction: tx.id,
            date: tx.booking_date.min(today),
            amount: tx.amount.minor(),
            pending: !tx.status.is_booked(),
            iban,
            name,
            counterparty: tx.counterparty.trim().chars().take(MAX_PAYER_NAME_LEN).collect(),
            signals,
        })
    }
}

/// Which way a pay day moves when it isn't a banking day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    /// To the banking day before.
    Earlier,
    /// To the banking day after.
    Later,
}

/// When a salary usually arrives. Banking days are SEPA business days
/// (see [`Date::is_sepa_business_day`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayDay {
    /// On this day of the month (1 to 31, the last day in shorter
    /// months), moved to a banking day; day 31 with [`Shift::Earlier`] is
    /// the last banking day of the month.
    DayOfMonth { day: u8, shift: Shift },
    /// On the n-th banking day of the month (1 to 5).
    BusinessDayFromStart(u8),
    /// On the n-th last banking day of the month (1 to 5; 1 = the last).
    BusinessDayBeforeEnd(u8),
    /// No rule fits; around this day of the month (1 to 31), give or
    /// take four days.
    Approximate { median_day: u8 },
}

impl PayDay {
    /// The pay day in `month` (1 to 12) of `year`; may fall into the
    /// month before or after when moved to a banking day.
    pub fn date_in(self, year: i32, month: u32) -> Date {
        match self {
            PayDay::DayOfMonth { day, shift } => {
                let date = month_day(i64::from(year), month, u32::from(day));
                match shift {
                    Shift::Earlier => banking_day_on_or_before(date),
                    Shift::Later => banking_day_on_or_after(date),
                }
            }
            PayDay::BusinessDayFromStart(n) => {
                let mut date = banking_day_on_or_after(month_day(i64::from(year), month, 1));
                for _ in 1..n {
                    date = banking_day_on_or_after(date.add_days(1));
                }
                date
            }
            PayDay::BusinessDayBeforeEnd(n) => {
                let mut date = banking_day_on_or_before(month_day(i64::from(year), month, 31));
                for _ in 1..n {
                    date = banking_day_on_or_before(date.add_days(-1));
                }
                date
            }
            PayDay::Approximate { median_day } => month_day(i64::from(year), month, u32::from(median_day)),
        }
    }

    /// The first pay day at least 20 days after `date` (the salary after
    /// the one paid on `date`, also when that came up to 19 days early:
    /// a salary sooner after another would be off-cycle).
    pub fn next_after(self, date: Date) -> Date {
        (0..=3)
            .map(|k| self.date_in_offset(date, k))
            .find(|&candidate| date.days_until(candidate) >= MIN_CYCLE_DAYS)
            .unwrap_or_else(|| date.add_days(30))
    }

    /// The last pay day at least 20 days before `date`.
    pub fn previous_before(self, date: Date) -> Date {
        (0..=3)
            .map(|k| self.date_in_offset(date, -k))
            .find(|&candidate| candidate.days_until(date) >= MIN_CYCLE_DAYS)
            .unwrap_or_else(|| date.add_days(-30))
    }

    /// The pay day `months` months after `date`'s month.
    fn date_in_offset(self, date: Date, months: i64) -> Date {
        let (year, month) = add_months(i64::from(date.year()), date.month(), months);
        if !(i64::from(Date::MIN.year())..=i64::from(Date::MAX.year())).contains(&year) {
            return if year < i64::from(Date::MIN.year()) { Date::MIN } else { Date::MAX };
        }
        self.date_in(year as i32, month)
    }

    /// Every exact rule, in the order that wins ties: a day moved earlier
    /// (the common German rule), counted banking days, a day moved later.
    fn exact_rules() -> impl Iterator<Item = PayDay> {
        let days = |shift| (1..=31).map(move |day| PayDay::DayOfMonth { day, shift });
        days(Shift::Earlier)
            .chain((1..=5).map(PayDay::BusinessDayFromStart))
            .chain((1..=5).map(PayDay::BusinessDayBeforeEnd))
            .chain(days(Shift::Later))
    }
}

/// The pay-day rule that fits `dates` (salary dates, oldest first) best:
/// an exact rule scores 1 per date it hits and ½ per date one banking day
/// off; the best wins if it scores at least 0.6 per date, else
/// [`PayDay::Approximate`]. `None` without dates.
pub(crate) fn fit_pay_day(dates: &[Date]) -> Option<PayDay> {
    if dates.is_empty() {
        return None;
    }
    // In half points: 2 for a hit, 1 for one banking day off.
    let score = |rule: PayDay| -> usize {
        dates
            .iter()
            .map(|&date| {
                (-1..=1)
                    .map(|k| {
                        let expected = rule.date_in_offset(date, k);
                        if expected == date {
                            2
                        } else if banking_day_on_or_after(expected.add_days(1)) == date
                            || banking_day_on_or_before(expected.add_days(-1)) == date
                        {
                            1
                        } else {
                            0
                        }
                    })
                    .max()
                    .unwrap_or(0)
            })
            .sum()
    };
    let mut best: Option<(PayDay, usize)> = None;
    for rule in PayDay::exact_rules() {
        let points = score(rule);
        if best.is_none_or(|(_, best_points)| points > best_points) {
            best = Some((rule, points));
        }
    }
    match best {
        // At least 0.6 points (1.2 half points) per date.
        Some((rule, points)) if points * 10 >= dates.len() * 12 => Some(rule),
        _ => Some(PayDay::Approximate { median_day: median_day(dates) }),
    }
}

/// The median day of the month of `dates`; days early in a month count as
/// late in the month before when most dates are at a month's end.
fn median_day(dates: &[Date]) -> u8 {
    let late = dates.iter().filter(|d| d.day() >= 25).count();
    let wrap = late * 2 >= dates.len();
    let mut days: Vec<i128> =
        dates.iter().map(|d| i128::from(d.day()) + if wrap && d.day() <= 5 { 31 } else { 0 }).collect();
    let day = median(&mut days).unwrap_or(1);
    let day = if day > 31 { day - 31 } else { day };
    day.clamp(1, 31) as u8
}

/// A salary payment that starts a period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SalaryPayment {
    pub transaction: u64,
    /// Its booking date, at most the analysis day.
    pub date: Date,
    pub pending: bool,
}

/// A payer that could be the salary, for the user to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SalaryCandidate {
    /// What [`SalaryChoice`] stores to confirm or reject this payer.
    pub key: PayerKey,
    /// The payer as the bank wrote it on the latest salary.
    pub name: String,
    /// The median of the latest six salaries.
    pub typical_amount: Money,
    pub pay_day: PayDay,
    /// The date of the latest salary.
    pub last_date: Date,
    /// How many salaries (main payments) in the last 18 months.
    pub payments: usize,
    pub regular: bool,
    pub stable: bool,
    /// Paid within the last 70 days.
    pub active: bool,
    /// A salary detection would pick (apart from being rejected),
    /// preferring one still paying.
    pub eligible: bool,
    /// The user said it isn't their salary.
    pub rejected: bool,
    /// Higher is likelier a salary; only for ordering.
    pub score: i32,
}

/// The payer that anchors salary periods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SalaryAnchor {
    /// Index into [`SalaryAnalysis::candidates`].
    pub candidate: usize,
    /// Chosen by the user rather than detected.
    pub confirmed: bool,
    /// The salaries that start periods, oldest first: the anchor's over
    /// all history, before its first one those of an earlier employer.
    pub payments: Vec<SalaryPayment>,
}

/// The outcome of salary detection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SalaryAnalysis {
    /// The likeliest payers first; includes the anchor.
    pub candidates: Vec<SalaryCandidate>,
    pub anchor: Option<SalaryAnchor>,
    /// The user confirmed a payer that hasn't paid in the last 18 months.
    pub confirmed_missing: bool,
}

impl SalaryAnalysis {
    /// The anchor's candidate entry.
    pub fn anchor_candidate(&self) -> Option<&SalaryCandidate> {
        self.candidates.get(self.anchor.as_ref()?.candidate)
    }
}

/// Detects the salary among `payments` (all history, by date) as of
/// `today` (see the module documentation); amounts are in `currency`.
pub(crate) fn detect(payments: &[Payment], choice: &SalaryChoice, today: Date, currency: Currency) -> SalaryAnalysis {
    let rejected: &[PayerKey] = match choice {
        SalaryChoice::Automatic { rejected } => rejected,
        SalaryChoice::Confirmed(_) => &[],
    };
    let is_rejected = |group: &Group<'_>| rejected.iter().any(|key| group.matches(key));
    let find = |groups: &[Group<'_>]| match choice {
        SalaryChoice::Confirmed(key) => groups
            .iter()
            .position(|g| key.iban.as_ref().is_some_and(|iban| g.ibans.contains(&iban.as_str())))
            .or_else(|| groups.iter().position(|g| !key.name.is_empty() && g.names.contains(&key.name.as_str()))),
        SalaryChoice::Automatic { .. } => best_salary(groups, &is_rejected),
    };
    let confirmed = matches!(choice, SalaryChoice::Confirmed(_));

    let groups = groups_until(payments, today, today);
    let anchor = find(&groups);
    let mut order: Vec<usize> = (0..groups.len()).filter(|&i| groups[i].is_candidate() || Some(i) == anchor).collect();
    order.sort_by_key(|&i| {
        let g = &groups[i];
        (std::cmp::Reverse(g.score()), std::cmp::Reverse(g.median), std::cmp::Reverse(g.last()), i)
    });
    if let Some(anchor) = anchor {
        if order.iter().position(|&i| i == anchor).is_some_and(|position| position >= MAX_CANDIDATES) {
            order.retain(|&i| i != anchor);
            order.truncate(MAX_CANDIDATES - 1);
            order.push(anchor);
        }
    }
    order.truncate(MAX_CANDIDATES);
    let mut candidates: Vec<SalaryCandidate> =
        order.iter().map(|&i| groups[i].candidate(currency, is_rejected(&groups[i]))).collect();

    let mut anchor = anchor.map(|anchor| SalaryAnchor {
        candidate: order.iter().position(|&i| i == anchor).unwrap_or(0),
        confirmed,
        payments: history(payments, &groups[anchor], today, &is_rejected),
    });
    // The salary stopped longer ago than detection looks back (a long
    // leave): the one in the 18 months before, and so on, so past periods
    // stay anchored on the salaries that were paid.
    let mut end = today.add_days(-LOOKBACK_DAYS - 1);
    while anchor.is_none() && payments.first().is_some_and(|first| first.date <= end) {
        let groups = groups_until(payments, end, today);
        if let Some(index) = find(&groups) {
            if candidates.len() == MAX_CANDIDATES {
                candidates.pop();
            }
            candidates.push(groups[index].candidate(currency, false));
            anchor = Some(SalaryAnchor {
                candidate: candidates.len() - 1,
                confirmed,
                payments: history(payments, &groups[index], today, &is_rejected),
            });
        }
        end = end.add_days(-LOOKBACK_DAYS - 1);
    }
    SalaryAnalysis { candidates, confirmed_missing: confirmed && anchor.is_none(), anchor }
}

/// The payers of the payments in the [`LOOKBACK_DAYS`] up to `end` (at
/// most `today`), with their shares of regular income.
fn groups_until(payments: &[Payment], end: Date, today: Date) -> Vec<Group<'_>> {
    let end = end.min(today);
    let since = end.add_days(-LOOKBACK_DAYS);
    let window: Vec<&Payment> = payments.iter().filter(|p| p.date >= since && p.date <= end).collect();
    let mut groups: Vec<Group<'_>> =
        group_by_payer(&window).into_iter().map(|members| Group::new(members, today)).collect();
    let regular_total: i128 = groups.iter().filter(|g| g.regular).map(|g| g.median).sum();
    for group in &mut groups {
        let total = regular_total + if group.regular { 0 } else { group.median };
        group.share_permille = if total > 0 { group.median * 1000 / total } else { 0 };
    }
    groups
}

/// The index of the salary among `groups`: the best eligible payer that
/// isn't rejected and didn't stop before another one started, preferring
/// one still paying.
fn best_salary(groups: &[Group<'_>], is_rejected: &dyn Fn(&Group<'_>) -> bool) -> Option<usize> {
    let eligible: Vec<usize> =
        (0..groups.len()).filter(|&i| groups[i].eligible() && !is_rejected(&groups[i])).collect();
    // A payer that stopped before another started is a former employer,
    // whatever its score.
    let first = |i: usize| groups[i].mains.first().map_or(Date::MIN, |p| p.date);
    let current = eligible.iter().copied().filter(|&i| !eligible.iter().any(|&j| groups[i].last() < first(j)));
    current.max_by_key(|&i| {
        let g = &groups[i];
        (g.active, g.score(), g.median, g.last(), std::cmp::Reverse(i))
    })
}

/// Most earlier employers [`history`] chains (a bound for odd data).
const MAX_PREDECESSORS: usize = 50;

/// The salaries starting periods: `anchor`'s over all of `payments` and,
/// before its first, those of the regular salary payer of the 18 months
/// before that stopped paying before it started (a job change), and so on.
fn history(
    payments: &[Payment],
    anchor: &Group<'_>,
    today: Date,
    is_rejected: &dyn Fn(&Group<'_>) -> bool,
) -> Vec<SalaryPayment> {
    let all_mains = |group: &Group<'_>| -> Vec<&Payment> {
        let members: Vec<&Payment> = payments.iter().filter(|p| p.date <= today && group.contains(p)).collect();
        let mains = mains(&members);
        if group.signals.strong || group.signals.keyword {
            without_extras(mains)
        } else {
            mains
        }
    };
    let mut chain = all_mains(anchor);
    for _ in 0..MAX_PREDECESSORS {
        let Some(cutoff) = chain.first().map(|first| first.date.add_days(-MIN_CYCLE_DAYS)) else { break };
        // A payer still paying after the cutoff is a second income (or the
        // anchor itself), not an earlier job.
        let previous = groups_until(payments, cutoff.add_days(-1), today)
            .iter()
            .filter(|g| g.is_predecessor() && !is_rejected(g))
            .map(&all_mains)
            .filter(|mains| mains.last().is_some_and(|p| p.date < cutoff))
            .max_by_key(|mains| mains.last().map(|p| (p.date, p.transaction)));
        let Some(mut older) = previous else { break };
        older.append(&mut chain);
        chain = older;
    }
    chain.into_iter().map(|p| SalaryPayment { transaction: p.transaction, date: p.date, pending: p.pending }).collect()
}

/// One payer's payments in the detection window and what they show.
struct Group<'a> {
    /// Sorted, without duplicates.
    ibans: Vec<&'a str>,
    /// Sorted, without duplicates.
    names: Vec<&'a str>,
    /// Oldest first, at least one.
    mains: Vec<&'a Payment>,
    /// Median of the latest [`RECENT_MAINS`] mains, minor units.
    median: i128,
    regular: bool,
    stable: bool,
    active: bool,
    /// Over the latest mains: each holds if it holds for at least half.
    signals: Signals,
    /// Of all regular incomes' medians (and this one's).
    share_permille: i128,
}

impl<'a> Group<'a> {
    fn new(payments: Vec<&'a Payment>, today: Date) -> Self {
        let mut ibans: Vec<&str> = payments.iter().filter_map(|p| p.iban.as_deref()).collect();
        ibans.sort_unstable();
        ibans.dedup();
        let mut names: Vec<&str> = payments.iter().map(|p| p.name.as_str()).filter(|n| !n.is_empty()).collect();
        names.sort_unstable();
        names.dedup();
        let mut mains = mains(&payments);
        if mains.is_empty() {
            // Can't happen (the largest cycle is always kept); be safe.
            mains = payments.last().copied().into_iter().collect();
        }
        let recent = &mains[mains.len().saturating_sub(RECENT_MAINS)..];
        let typical = median(&mut recent.iter().map(|p| i128::from(p.amount)).collect::<Vec<_>>()).unwrap_or(0);
        let majority =
            |flag: fn(&Signals) -> bool| recent.iter().filter(|p| flag(&p.signals)).count() * 2 >= recent.len();
        let signals = Signals {
            strong: majority(|s| s.strong),
            keyword: majority(|s| s.keyword),
            negative: majority(|s| s.negative),
            benefit: majority(|s| s.benefit),
        };
        if signals.strong || signals.keyword {
            mains = without_extras(mains);
        }

        let gaps: Vec<i64> = mains.windows(2).map(|pair| pair[0].date.days_until(pair[1].date)).collect();
        let median_gap = median(&mut gaps.iter().map(|&gap| i128::from(gap)).collect::<Vec<_>>()).unwrap_or(0);
        let fitted: Vec<Date> = mains[mains.len().saturating_sub(FIT_MAINS)..].iter().map(|p| p.date).collect();
        let regular = mains.len() >= if signals.strong { 2 } else { 3 }
            && monthly_gaps(&gaps) * 10 >= gaps.iter().filter(|&&gap| gap <= MAX_RHYTHM_GAP_DAYS).count() * 8
            && (27..=35).contains(&median_gap)
            && on_time(&fitted);
        let stable = mains.iter().filter(|p| in_band(p.amount, typical)).count() * 4 >= mains.len() * 3;

        let last = mains.last().map_or(today, |p| p.date);
        Group {
            ibans,
            names,
            median: typical,
            regular,
            stable,
            active: last.days_until(today) <= ACTIVE_DAYS,
            signals,
            share_permille: 0,
            mains,
        }
    }

    /// Fitted on the latest mains; only for the few listed payers, as it
    /// tries every rule.
    /// After a change of the pay day, the rule the latest
    /// [`RECENT_MAINS`] mains follow.
    fn pay_day(&self) -> PayDay {
        let latest = |count: usize| -> Vec<Date> {
            self.mains[self.mains.len().saturating_sub(count)..].iter().map(|p| p.date).collect()
        };
        let fitted = fit_pay_day(&latest(FIT_MAINS));
        let recent = fit_pay_day(&latest(RECENT_MAINS));
        match (fitted, recent) {
            (Some(PayDay::Approximate { .. }), Some(rule)) if !matches!(rule, PayDay::Approximate { .. }) => rule,
            (fitted, _) => fitted.unwrap_or(PayDay::Approximate { median_day: self.last().day() as u8 }),
        }
    }

    fn last(&self) -> Date {
        self.mains.last().map_or(Date::MIN, |p| p.date)
    }

    fn contains(&self, payment: &Payment) -> bool {
        payment.iban.as_deref().is_some_and(|iban| self.ibans.binary_search(&iban).is_ok())
            || (!payment.name.is_empty() && self.names.binary_search(&payment.name.as_str()).is_ok())
    }

    fn matches(&self, key: &PayerKey) -> bool {
        key.iban.as_deref().is_some_and(|iban| self.ibans.binary_search(&iban).is_ok())
            || (!key.name.is_empty() && self.names.binary_search(&key.name.as_str()).is_ok())
    }

    /// Not a salary on its own: mainly benefits (unless named a salary,
    /// like civil servants' pay with Kindergeld), or refunds, rent,
    /// maintenance or interest without a salary signal.
    fn is_doubtful(&self) -> bool {
        let s = self.signals;
        (s.benefit && !s.keyword) || (s.negative && !s.strong && !s.keyword)
    }

    fn eligible(&self) -> bool {
        let s = self.signals;
        self.regular && self.stable && (s.strong || s.keyword || self.share_permille >= 500) && !self.is_doubtful()
    }

    /// An employer the user had before (not necessarily active).
    fn is_predecessor(&self) -> bool {
        self.regular && self.stable && (self.signals.strong || self.signals.keyword) && !self.is_doubtful()
    }

    /// Worth showing in the list to choose from.
    fn is_candidate(&self) -> bool {
        self.mains.len() >= 2 && (self.regular || self.signals.strong || self.signals.keyword)
    }

    fn score(&self) -> i32 {
        let s = self.signals;
        let mut score = 0;
        score += if s.strong { 300 } else { 0 };
        score += if s.keyword { 200 } else { 0 };
        score += if self.regular { 200 } else { 0 };
        score += if self.stable { 100 } else { 0 };
        score += (self.share_permille / 10).clamp(0, 100) as i32;
        score += (self.mains.len().min(12) * 50 / 12) as i32;
        score -= if s.negative || s.benefit { 300 } else { 0 };
        score
    }

    fn candidate(&self, currency: Currency, rejected: bool) -> SalaryCandidate {
        let latest = self.mains.last().copied();
        let iban = self.mains.iter().rev().find_map(|p| p.iban.clone());
        let name = self.mains.iter().rev().map(|p| p.name.as_str()).find(|n| !n.is_empty()).unwrap_or_default();
        SalaryCandidate {
            key: PayerKey { iban, name: name.to_string() },
            name: latest.map(|p| p.counterparty.clone()).unwrap_or_default(),
            typical_amount: Money::from_minor(i64::try_from(self.median).unwrap_or(i64::MAX), currency),
            pay_day: self.pay_day(),
            last_date: self.last(),
            payments: self.mains.len(),
            regular: self.regular,
            stable: self.stable,
            active: self.active,
            eligible: self.eligible(),
            rejected,
            score: self.score(),
        }
    }
}

/// How many of `gaps` (days between salaries, oldest first) look monthly:
/// 20 to 45 days, or a short gap next to a long one that together make
/// about two months (December's salary paid early, before Christmas),
/// or a short last gap (maybe such an early salary, judged once the next
/// one arrives). Breaks longer than [`MAX_RHYTHM_GAP_DAYS`] (a leave)
/// aren't counted, nor in the total they are compared with.
fn monthly_gaps(gaps: &[i64]) -> usize {
    let monthly = |gap: i64| (MIN_CYCLE_DAYS..=45).contains(&gap);
    let two_months = |a: i64, b: i64| !monthly(a) && !monthly(b) && (55..=70).contains(&(a + b));
    (0..gaps.len())
        .filter(|&i| gaps[i] <= MAX_RHYTHM_GAP_DAYS)
        .filter(|&i| {
            monthly(gaps[i])
                || (i > 0 && two_months(gaps[i - 1], gaps[i]))
                || gaps.get(i + 1).is_some_and(|&next| two_months(gaps[i], next))
                || (i + 1 == gaps.len() && gaps[i] < MIN_CYCLE_DAYS && (i == 0 || monthly(gaps[i - 1])))
        })
        .count()
}

/// Whether salaries on `dates` (oldest first) come at about the same
/// time of the month: at least three quarters of them within 4 days of
/// the day of the month of the salary before or the one before that (a
/// pay day that changed once, or an early December salary, pass; a
/// freelancer's payouts don't). A last salary less than 20 days after the
/// one before (maybe paid early) is judged once the next arrives.
fn on_time(dates: &[Date]) -> bool {
    let close = |a: Date, b: Date| {
        let apart = (i64::from(a.day()) - i64::from(b.day())).abs();
        apart.min(31 - apart) <= 4
    };
    let judged = match dates {
        [.., before, last] if before.days_until(*last) < MIN_CYCLE_DAYS => &dates[..dates.len() - 1],
        _ => dates,
    };
    let hits = (1..judged.len())
        .filter(|&i| close(judged[i - 1], judged[i]) || (i >= 2 && close(judged[i - 2], judged[i])))
        .count();
    hits * 4 >= judged.len().saturating_sub(1) * 3
}

/// Whether `amount` is within 0.7 to 1.5 times `reference`.
fn in_band(amount: i64, reference: i128) -> bool {
    let amount = i128::from(amount) * 10;
    amount >= reference * 7 && amount <= reference * 15
}

/// The main payments among one payer's `payments` (by date): per cycle of
/// payments at most [`CLUSTER_DAYS`] apart the one closest to the typical
/// amount, leaving out cycles below half of it and off-cycle ones (see
/// the module documentation).
fn mains<'a>(payments: &[&'a Payment]) -> Vec<&'a Payment> {
    let mut cycles: Vec<&[&'a Payment]> = Vec::new();
    let mut start = 0;
    for end in 1..=payments.len() {
        if end == payments.len() || payments[end - 1].date.days_until(payments[end].date) > CLUSTER_DAYS {
            cycles.push(&payments[start..end]);
            start = end;
        }
    }
    let maxima: Vec<i128> =
        cycles.iter().map(|cycle| cycle.iter().map(|p| i128::from(p.amount)).max().unwrap_or(0)).collect();
    let Some(reference) = median(&mut maxima[maxima.len().saturating_sub(RECENT_MAINS)..].to_vec()) else {
        return Vec::new();
    };
    let mut mains: Vec<&Payment> = Vec::new();
    for (cycle, &maximum) in cycles.iter().zip(&maxima) {
        if maximum * 2 < reference {
            continue;
        }
        let Some(&main) = cycle.iter().min_by_key(|p| (ratio_distance(p.amount, reference), p.date, p.transaction))
        else {
            continue;
        };
        let off_cycle = mains.last().is_some_and(|previous| {
            previous.date.days_until(main.date) < MIN_CYCLE_DAYS && !in_band(main.amount, reference)
        });
        if !off_cycle {
            mains.push(main);
        }
    }
    mains
}

/// `mains` without extra payments as large as a salary (a 13th one in the
/// middle of the month), for a payer whose payments say they are a salary:
/// each less than [`MIN_CYCLE_DAYS`] after one salary
/// and before the next, which are a month apart. One paid early has no
/// such next one, and where that is more than one payment in five, it is
/// the rhythm (every two weeks), not an extra.
fn without_extras(mains: Vec<&Payment>) -> Vec<&Payment> {
    let gap = |a: &Payment, b: &Payment| a.date.days_until(b.date);
    let mut kept: Vec<&Payment> = Vec::with_capacity(mains.len());
    for (index, &main) in mains.iter().enumerate() {
        let extra = kept.last().zip(mains.get(index + 1)).is_some_and(|(previous, next)| {
            gap(previous, main) < MIN_CYCLE_DAYS
                && gap(main, next) < MIN_CYCLE_DAYS
                && (27..=35).contains(&gap(previous, next))
        });
        if !extra {
            kept.push(main);
        }
    }
    if (mains.len() - kept.len()) * 5 <= mains.len() {
        kept
    } else {
        mains
    }
}

/// How far apart two positive amounts are, as their ratio (≥ 1) in
/// millionths.
fn ratio_distance(amount: i64, reference: i128) -> i128 {
    let amount = i128::from(amount);
    let (high, low) = if amount >= reference { (amount, reference) } else { (reference, amount) };
    if low <= 0 {
        i128::MAX
    } else {
        high * 1_000_000 / low
    }
}

/// Groups `payments` by payer: payments sharing an IBAN or a name are one
/// payer, transitively. Groups come in the order of their first payment;
/// each keeps its payments' order.
fn group_by_payer<'a>(payments: &[&'a Payment]) -> Vec<Vec<&'a Payment>> {
    let mut sets = DisjointSets::default();
    let mut nodes: HashMap<(bool, &str), usize> = HashMap::new();
    let mut node_of_payment = Vec::with_capacity(payments.len());
    for &payment in payments {
        let mut node = |is_iban: bool, key: &'a str| *nodes.entry((is_iban, key)).or_insert_with(|| sets.add());
        let iban = payment.iban.as_deref().map(|iban| node(true, iban));
        let name = (!payment.name.is_empty()).then(|| node(false, payment.name.as_str()));
        if let (Some(iban), Some(name)) = (iban, name) {
            sets.union(iban, name);
        }
        // `Payment::new` ensures one of them.
        node_of_payment.push(iban.or(name).unwrap_or_else(|| sets.add()));
    }
    let mut group_of_root: HashMap<usize, usize> = HashMap::new();
    let mut groups: Vec<Vec<&Payment>> = Vec::new();
    for (payment, node) in payments.iter().zip(node_of_payment) {
        let root = sets.find(node);
        let index = *group_of_root.entry(root).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[index].push(payment);
    }
    groups
}

/// Union-find over `0..n`.
#[derive(Default)]
struct DisjointSets(Vec<usize>);

impl DisjointSets {
    fn add(&mut self) -> usize {
        self.0.push(self.0.len());
        self.0.len() - 1
    }

    fn find(&mut self, mut node: usize) -> usize {
        while self.0[node] != node {
            self.0[node] = self.0[self.0[node]];
            node = self.0[node];
        }
        node
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

/// `(year, month)` moved by `months`.
pub(crate) fn add_months(year: i64, month: u32, months: i64) -> (i64, u32) {
    let index = year * 12 + i64::from(month) - 1 + months;
    (index.div_euclid(12), index.rem_euclid(12) as u32 + 1)
}

/// Day `day` of `month` in `year`, clamped to the month's last day and to
/// [`Date::MIN`]..=[`Date::MAX`].
pub(crate) fn month_day(year: i64, month: u32, day: u32) -> Date {
    let Ok(year) = i32::try_from(year) else {
        return if year < 0 { Date::MIN } else { Date::MAX };
    };
    match Date::new(year, month, 1) {
        Some(first) => first.add_days(i64::from(day.clamp(1, first.days_in_month()) - 1)),
        None if year < Date::MIN.year() => Date::MIN,
        None => Date::MAX,
    }
}

/// `date` if it is a banking day, else the banking day before.
pub(crate) fn banking_day_on_or_before(date: Date) -> Date {
    walk_to_banking_day(date, -1)
}

/// `date` if it is a banking day, else the banking day after.
pub(crate) fn banking_day_on_or_after(date: Date) -> Date {
    walk_to_banking_day(date, 1)
}

fn walk_to_banking_day(mut date: Date, step: i64) -> Date {
    // At most four days in a row are no banking days (Good Friday to
    // Easter Monday); the bound also ends the walk at `Date::MIN`/`MAX`.
    for _ in 0..10 {
        if date.is_sepa_business_day() {
            break;
        }
        date = date.add_days(step);
    }
    date
}

#[cfg(test)]
mod tests;
