/* planned.rs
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

// The payments the user ordered and the banks still have to make, for the
// forecast (design: docs/architecture.md, "Reports engine"): the transfers
// on a later date and the standing orders the banks list, and the orders
// sent with Kontofux that no list and no balance shows yet.
//
// A payment must never be missing here without a word, and never be there
// twice. So each has one source, the first of these that knows it:
//
// 1. An entry of the account, booked or pending. It takes the place of one
//    payment: the one with its reference, else the one to its payee of
//    exactly its amount, around that one's day (`settle`).
// 2. The bank's list of transfers on a later date, 3. that of standing
//    orders.
// 4. An order sent after the list was read. It is laid over the list for
//    this calculation, never written into it. One whose outcome isn't known
//    counts on the careful side: a payment that may have been ordered
//    counts, one that may have been taken back still does, and of a change
//    the dearer form does.
// 5. A recurring payment found in the history. One that is a listed standing
//    order gives way to it, and a single payment of it to a transfer the
//    user ordered (`Plans::replaces`).
//
// A list read later than an order decides about it, except where it proves
// nothing: an order that an incomplete list doesn't show stays, and so does a
// transfer whose day has come, since banks drop it from the list before its
// booking arrives. An accepted change or deletion that applies after the list
// was read is still laid over it, and an order that is gone is remembered:
// its recurring payment would seem to go on otherwise.
//
// Everything here is per account; which accounts a forecast covers, and so
// which payments stay among them, is decided there.

mod awaited;

use std::collections::{HashMap, HashSet};

pub(crate) use awaited::awaited_transfers;

use super::analysis::Counterpart;
use super::model::{Cadence, Direction, PayeeKey};
use super::recurring::{about_the_amount, payee_key, Detected, LOOKAHEAD_DAYS, MAX_LATE_DAYS};
use super::salary::{banking_day_on_or_after, banking_day_on_or_before, month_day, name_key};
use super::transfers::{OwnIbans, TransferCounterpart};
use super::usual::{MAX_USUAL_PERIODS, SEASON_PERIODS};
use crate::extras::keys;
use crate::payments::{date_of, is_generated_reference};
use crate::sepa::{executions_between, normalize_iban, rhythm_between, NOT_PROVIDED};
use crate::{
    Currency, Database, Date, HeldKind, HeldList, HeldPayment, HeldStandingOrder, InstantStatus, ListedStandingOrder,
    ListedTransfer, Money, PaymentOrder, PaymentOrderKind, PaymentOrderState, StandingOrderPeriod,
    StandingOrderSchedule, StandingOrderSuspension, Timestamp, Transaction,
};

/// An entry may be booked this many days before the day of its payment…
const EARLY_DAYS: i64 = 1;
/// … and this many after it: over the longest run of holidays.
const BOOKED_WITHIN_DAYS: i64 = 5;
/// How far back a standing order's payments may be missing if the bank wasn't
/// asked for the account since: a balance as old as two months says little.
const MAX_UNREAD_DAYS: i64 = 62;
/// How far back the past payments of a standing order are looked for: the
/// periods everyday spending is estimated from, and two more.
const PAST_DAYS: i64 = (MAX_USUAL_PERIODS + SEASON_PERIODS + 2) as i64 * 31;

/// How sure a payment to come is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Certainty {
    /// As far as anyone can tell.
    Expected,
    /// It follows from an order whose outcome isn't known: it may not come,
    /// or in another form.
    OutcomeUnknown,
    /// The bank says that the standing order is suspended, but not
    /// readably for how long.
    SuspensionUnclear,
}

/// Who knows of a payment to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlannedSource {
    /// A transfer on a later date.
    ScheduledTransfer,
    /// An execution of a standing order: every `cycle` weeks or months.
    StandingOrder { period: StandingOrderPeriod, cycle: u8 },
    /// An order sent with Kontofux, by id, to be carried out at once.
    Order(u64),
}

/// A payment the user ordered that has no entry yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Planned {
    /// Index into `Analysis::accounts`.
    pub account: u32,
    /// Its day; before today if it is late.
    pub date: Date,
    /// Minor units, below zero.
    pub amount: i64,
    pub currency: Currency,
    pub name: String,
    pub counterpart: Counterpart,
    pub source: PlannedSource,
    pub certainty: Certainty,
}

/// A bank's list the payments come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ListUsed {
    /// Index into `Analysis::accounts`.
    pub account: u32,
    pub kind: HeldKind,
    pub at: Timestamp,
    pub complete: bool,
    pub outdated: bool,
}

/// What the user ordered, and what of the recurring payments and of the
/// everyday spending it is.
#[derive(Debug, Default)]
pub(super) struct Plans {
    pub payments: Vec<Planned>,
    /// By account and index into `Analysis::recurring`: the payments of the
    /// series due from this day on are those of a standing order.
    replaced_series: HashMap<(u32, usize), Date>,
    /// Single payments of a series that are one the user ordered.
    replaced_payments: HashSet<(u32, usize, Date)>,
    /// Past payments of the standing orders, by transaction.
    pub regular: HashSet<u64>,
    pub lists: Vec<ListUsed>,
    /// The accounts with a list that never came although it was asked for.
    pub list_missing: Vec<u32>,
}

impl Plans {
    /// Whether the payment of series `index` due on `date` is another of
    /// those of `account`: one of [`Self::payments`], or an entry. `account`
    /// is the copy that counts of the account the series is on.
    pub(super) fn replaces(&self, account: u32, index: usize, date: Date) -> bool {
        self.replaced_series.get(&(account, index)).is_some_and(|from| date >= *from)
            || self.replaced_payments.contains(&(account, index, date))
    }
}

/// What the plans are made from.
pub(super) struct Source<'a> {
    pub database: &'a Database,
    pub today: Date,
    /// The last day looked at.
    pub until: Date,
    pub ibans: &'a OwnIbans,
    /// Per account in `Analysis::accounts`, by index: its id and the day of
    /// its earliest entry.
    pub accounts: &'a [u64],
    /// The index of the account each is at the bank.
    pub banks: &'a [u32],
    /// The indexes of the accounts outside Kontofux by id.
    pub other_accounts: &'a HashMap<u64, u32>,
    pub earliest: &'a [Option<Date>],
    pub series: &'a [Detected],
}

impl Source<'_> {
    /// Whether the account is kept more than once.
    fn has_copies(&self, account: u32) -> bool {
        let bank = self.banks[account as usize];
        self.banks.iter().filter(|other| **other == bank).count() > 1
    }

    /// The user's account `iban` is, seen from `account_id`.
    fn counterpart(&self, iban: &str, account_id: u64) -> Counterpart {
        match self.ibans.counterpart_of(iban, account_id) {
            None => Counterpart::None,
            Some(TransferCounterpart::Account(id)) => {
                let index = (0..).zip(self.accounts).find(|(_, account)| **account == id);
                index.map_or(Counterpart::Unknown, |(index, _)| Counterpart::Account(index))
            }
            Some(TransferCounterpart::OtherAccount(id)) => {
                self.other_accounts.get(&id).map_or(Counterpart::Unknown, |&index| Counterpart::Other(index))
            }
            Some(TransferCounterpart::Unknown) => Counterpart::Unknown,
        }
    }
}

/// Who a payment goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Payee {
    /// Normalised.
    iban: Option<String>,
    /// [`name_key`].
    name: String,
}

impl Payee {
    fn new(iban: &str, name: &str) -> Payee {
        Payee { iban: Some(normalize_iban(iban)).filter(|iban| !iban.is_empty()), name: name_key(name) }
    }

    /// By IBAN; by name only where one of them has none.
    fn is(&self, other: &Payee) -> bool {
        match (&self.iban, &other.iban) {
            (Some(own), Some(other)) => own == other,
            _ => !self.name.is_empty() && self.name == other.name,
        }
    }

    /// Whether a series of transfers goes to it. One of direct debits
    /// doesn't: nobody ordered these.
    fn is_of(&self, series: &PayeeKey) -> bool {
        match series {
            PayeeKey::Iban(iban) => self.iban.as_ref() == Some(iban),
            PayeeKey::Name(name) => self.name == *name,
            PayeeKey::Mandate { .. } => false,
        }
    }
}

/// `reference` if it says anything.
fn told_reference(reference: Option<&str>) -> Option<String> {
    reference.map(str::trim).filter(|text| !text.is_empty() && *text != NOT_PROVIDED).map(str::to_owned)
}

/// The minor units of a payment of `amount`: below zero.
fn paid(amount: Money) -> i64 {
    -amount.minor().saturating_abs()
}

/// The certainty of a payment by an order, `in_doubt` if its outcome isn't
/// known.
fn certainty(in_doubt: bool) -> Certainty {
    if in_doubt {
        Certainty::OutcomeUnknown
    } else {
        Certainty::Expected
    }
}

/// Executions of a standing order that are left out, or pay another amount.
#[derive(Debug, Clone, Copy)]
struct Skip {
    from: Date,
    end: StandingOrderSuspension,
    yearly: bool,
    /// What is paid instead of nothing.
    amount: Option<Money>,
}

impl Skip {
    /// Whether the execution of `schedule` on `day` is one of them.
    fn covers(&self, schedule: &StandingOrderSchedule, day: Date) -> bool {
        let shifted = |date: Date, years: i64| match years {
            0 => date,
            _ => month_day(i64::from(date.year()) + years, date.month(), date.day()),
        };
        let within = |years: i64| {
            let from = shifted(self.from, years);
            day >= from
                && match self.end {
                    StandingOrderSuspension::Until(until) => day <= shifted(until, years),
                    // It is one of the first `count` since then.
                    StandingOrderSuspension::Executions(count) => {
                        let count = usize::from(count);
                        executions_between(schedule, from, day).take(count + 1).count() <= count
                    }
                }
        };
        let years = i64::from(day.year()) - i64::from(self.from.year());
        // One that began last year may reach over New Year.
        within(0) || (self.yearly && ((years > 0 && within(years)) || (years > 1 && within(years - 1))))
    }
}

/// What a standing order pays, for some time.
#[derive(Debug, Clone)]
struct Form {
    payee: Payee,
    name: String,
    /// As sent, for the other side of a transfer.
    iban: String,
    reference: Option<String>,
    amount: Money,
    schedule: StandingOrderSchedule,
    skips: Vec<Skip>,
    /// It applies from this day on…
    from: Date,
    /// … and up to the day before this one.
    before: Option<Date>,
}

impl Form {
    fn new(payment: &HeldPayment, schedule: &StandingOrderSchedule) -> Form {
        Form {
            payee: Payee::new(&payment.payee_iban, &payment.payee_name),
            name: payment.payee_name.clone(),
            iban: payment.payee_iban.clone(),
            reference: told_reference(payment.end_to_end_reference.as_deref()),
            amount: payment.amount,
            schedule: schedule.clone(),
            skips: Vec::new(),
            from: Date::MIN,
            before: None,
        }
    }

    /// Whether it pays what `other` does. The first and last execution don't
    /// tell orders apart: some banks name the next one.
    fn is(&self, other: &Form) -> bool {
        self.amount == other.amount && self.has_rhythm_of(other) && self.payee.is(&other.payee)
    }

    fn has_rhythm_of(&self, other: &Form) -> bool {
        let rhythm = |form: &Form| (form.schedule.period, form.schedule.cycle, form.schedule.execution_day);
        rhythm(self) == rhythm(other)
    }

    /// Whether a recurring payment last made on `day` may be it. One that ended
    /// has to have made that payment: what was paid otherwise, or since, goes
    /// on without it.
    fn may_be_paid_on(&self, day: Date) -> bool {
        self.before.is_none() || self.has_execution_booked_on(day)
    }

    /// Whether an entry of `day` may be one of its executions. The first one
    /// the bank names doesn't matter: it may be the next.
    fn has_execution_booked_on(&self, day: Date) -> bool {
        let (from, to) = (day.add_days(-BOOKED_WITHIN_DAYS), day.add_days(BOOKED_WITHIN_DAYS));
        rhythm_between(&self.schedule, from.max(self.from), self.last_day(to))
            .any(|execution| (self.earliest_entry(execution)..=execution.add_days(BOOKED_WITHIN_DAYS)).contains(&day))
    }

    /// Its last day before `to`, both inclusive.
    fn last_day(&self, to: Date) -> Date {
        self.before.map_or(to, |before| to.min(before.add_days(-1)))
    }

    /// What it pays from `from` to `to`, by day.
    fn executions(&self, from: Date, to: Date) -> impl Iterator<Item = (Date, Money)> + '_ {
        executions_between(&self.schedule, from.max(self.from), self.last_day(to))
            .filter_map(|day| Some((day, self.amount_on(day)?)))
    }

    /// What the execution on `day` pays; `None` if it is left out.
    fn amount_on(&self, day: Date) -> Option<Money> {
        let mut amount = self.amount;
        for skip in self.skips.iter().filter(|skip| skip.covers(&self.schedule, day)) {
            let instead = skip.amount?;
            // One in another currency can't be right: the order counts.
            if instead.currency() == amount.currency() {
                amount = instead;
            }
        }
        Some(amount)
    }

    /// Whether an entry for the execution on `day` may come before the day
    /// before it: at a month's end banks pay on the banking day before.
    fn earliest_entry(&self, day: Date) -> Date {
        let month_end = self.schedule.period == StandingOrderPeriod::Monthly && self.schedule.execution_day >= 97;
        let early = day.add_days(-EARLY_DAYS);
        if month_end {
            early.min(banking_day_on_or_before(day))
        } else {
            early
        }
    }
}

/// A standing order: what it pays, one form after the other.
#[derive(Debug, Clone)]
struct Agreement {
    /// Never empty.
    forms: Vec<Form>,
    /// What it paid before a change, or pays if an order whose outcome isn't
    /// known ended the other way: its entry may have that amount.
    other_amounts: Vec<Money>,
    certainty: Certainty,
    /// An order sent with Kontofux made it what it is: it wasn't changed at
    /// the bank since.
    set_up_here: bool,
}

impl Agreement {
    fn new(form: Form, certainty: Certainty) -> Agreement {
        Agreement { forms: vec![form], other_amounts: Vec::new(), certainty, set_up_here: false }
    }

    /// `order` as the bank listed it on `read`.
    fn listed(order: &ListedStandingOrder, read: Date) -> Agreement {
        let mut form = Form::new(&order.payment, &order.schedule);
        let mut certainty = Certainty::Expected;
        if let Some(suspension) = &order.suspension {
            match suspension.end {
                Some(end) => form.skips.push(Skip {
                    from: suspension.from.unwrap_or(read),
                    end,
                    yearly: suspension.yearly,
                    amount: suspension.amount,
                }),
                None => certainty = Certainty::SuspensionUnclear,
            }
        }
        Agreement::new(form, certainty)
    }

    /// Ends it: nothing is paid from `day` on.
    fn end(&mut self, day: Date) {
        for form in &mut self.forms {
            form.before = Some(form.before.map_or(day, |before| before.min(day)));
        }
    }

    /// It with `form` in place of its last one from `day` on.
    fn changed(&self, mut form: Form, day: Date) -> Agreement {
        let mut changed = self.clone();
        form.from = day;
        if let Some(last) = self.forms.last() {
            form.skips.clone_from(&last.skips);
        }
        changed.end(day);
        changed.forms.push(form);
        changed
    }

    /// Puts what `former` paid before it was changed into this one on `day`
    /// in front.
    fn follows(&mut self, mut former: Agreement, day: Date) {
        former.end(day);
        self.other_amounts.extend(former.amounts());
        for form in &mut self.forms {
            form.from = form.from.max(day);
        }
        former.forms.append(&mut self.forms);
        self.forms = former.forms;
    }

    fn executions(&self, from: Date, to: Date) -> impl Iterator<Item = (&Form, Date, Money)> + '_ {
        self.forms.iter().flat_map(move |form| form.executions(from, to).map(move |(day, amount)| (form, day, amount)))
    }

    /// What it pays from `from` to `to`, in minor units.
    fn outflow(&self, from: Date, to: Date) -> i128 {
        self.executions(from, to).map(|(_, _, amount)| i128::from(amount.minor())).sum()
    }

    fn amounts(&self) -> impl Iterator<Item = Money> + '_ {
        self.forms.iter().map(|form| form.amount).chain(self.other_amounts.iter().copied())
    }

    /// The day of its first execution as the bank or its order names it.
    fn first_execution(&self) -> Option<Date> {
        self.forms.first().and_then(|form| form.schedule.first_execution)
    }

    /// The day it pays from, as far as that is known.
    fn first_day(&self) -> Option<Date> {
        let from = self.forms.first().map(|form| form.from).filter(|from| *from != Date::MIN);
        self.first_execution().max(from)
    }
}

/// Where the standing order an order sent on `day` names as `form` is among
/// `agreements`; among several, the one that began on the same day. The bank
/// lists one that changes later as it was, so that is a name of it, too.
fn position_of(agreements: &[Agreement], form: &Form, day: Date) -> Option<usize> {
    let is = |agreement: &Agreement| agreement.forms.last().is_some_and(|last| last.is(form));
    let same_start = |agreement: &Agreement| agreement.first_execution() == form.schedule.first_execution;
    let changes_later = |agreement: &Agreement| {
        agreement.forms.iter().any(|one| one.before.is_some_and(|before| before > day) && one.is(form))
    };
    let position = |is: &dyn Fn(&Agreement) -> bool| agreements.iter().position(is);
    position(&|agreement| is(agreement) && same_start(agreement))
        .or_else(|| position(&is))
        .or_else(|| position(&changes_later))
}

/// A transfer on a later date.
#[derive(Debug, Clone)]
struct Dated {
    payee: Payee,
    name: String,
    iban: String,
    reference: Option<String>,
    amount: Money,
    date: Date,
    other_amounts: Vec<Money>,
    certainty: Certainty,
    /// It comes from the bank's list.
    listed: bool,
    /// The bank still had it when the list was read: its day hadn't come.
    current: bool,
    /// An order sent with Kontofux is known to be it.
    claimed: bool,
    /// The entry that booked it.
    booking: Option<u64>,
}

impl Dated {
    fn new(payment: &HeldPayment, date: Date, certainty: Certainty) -> Dated {
        Dated {
            payee: Payee::new(&payment.payee_iban, &payment.payee_name),
            name: payment.payee_name.clone(),
            iban: payment.payee_iban.clone(),
            reference: told_reference(payment.end_to_end_reference.as_deref()),
            amount: payment.amount,
            date,
            other_amounts: Vec::new(),
            certainty,
            listed: false,
            current: false,
            claimed: false,
            booking: None,
        }
    }

    /// It as a payment of `account`.
    fn candidate(&self, account: u32, counterpart: Counterpart, source: PlannedSource) -> Candidate {
        Candidate {
            planned: Planned {
                account,
                date: self.date,
                amount: paid(self.amount),
                currency: self.amount.currency(),
                name: self.name.clone(),
                counterpart,
                source,
                certainty: self.certainty,
            },
            payee: self.payee.clone(),
            reference: self.reference.clone(),
            amounts: std::iter::once(self.amount).chain(self.other_amounts.iter().copied()).map(paid).collect(),
            or_about: false,
            earliest: self.date.add_days(-EARLY_DAYS),
            latest_by_reference: self.date.add_days(MAX_LATE_DAYS),
            latest: self.date.add_days(BOOKED_WITHIN_DAYS),
            booking: self.booking,
            settled: false,
        }
    }

    fn is(&self, other: &Dated) -> bool {
        self.date == other.date && self.amount == other.amount && self.payee.is(&other.payee)
    }

    /// Whether the bank's transfer is the one ordered as `order`: also by a
    /// reference no other transfer has.
    fn is_ordered_as(&self, order: &Dated) -> bool {
        let same_reference = self.reference.is_some() && self.reference == order.reference;
        (same_reference && self.reference.as_deref().is_some_and(is_generated_reference)) || self.is(order)
    }
}

/// A payment to come before it is known whether an entry is it already.
#[derive(Debug, Clone)]
struct Candidate {
    planned: Planned,
    payee: Payee,
    reference: Option<String>,
    /// What its entry may amount to, in minor units, below zero.
    amounts: Vec<i64>,
    /// An entry of about one of these is it too: banks change what a standing
    /// order pays without saying what it paid before.
    or_about: bool,
    /// The first day of its entry, and the last ones: with its reference,
    /// and without.
    earliest: Date,
    latest_by_reference: Date,
    latest: Date,
    booking: Option<u64>,
    settled: bool,
}

/// An entry of an account, as the payments are compared with it.
#[derive(Debug, Clone)]
struct Entry {
    transaction: u64,
    date: Date,
    amount: i64,
    currency: Currency,
    payee: Payee,
    reference: Option<String>,
    /// An order sent with Kontofux was booked by it: it is that payment and
    /// no other.
    ordered: bool,
}

impl Entry {
    fn new(tx: &Transaction, order: Option<&HeldPayment>) -> Entry {
        let told = |text: Option<&str>| text.map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        let iban = told(tx.counterparty_iban.as_deref())
            .or_else(|| told(tx.extras.text(keys::LEARNED_IBAN)))
            .or_else(|| told(tx.extras.text(keys::ORDER_PAYEE_IBAN)))
            .or_else(|| order.map(|order| order.payee_iban.clone()));
        let name = told(Some(&tx.counterparty)).or_else(|| told(tx.extras.text(keys::ORDER_PAYEE_NAME)));
        Entry {
            transaction: tx.id,
            date: tx.booking_date,
            amount: tx.amount.minor(),
            currency: tx.amount.currency(),
            payee: Payee::new(iban.as_deref().unwrap_or_default(), name.as_deref().unwrap_or_default()),
            reference: told_reference(tx.end_to_end_reference.as_deref()),
            ordered: order.is_some(),
        }
    }

    /// Whether it pays about `amount`.
    fn is_about(&self, amount: Money) -> bool {
        let expected = i128::from(amount.minor()).abs();
        let apart = (i128::from(self.amount).abs() - expected).abs();
        amount.currency() == self.currency && about_the_amount(apart, expected, self.currency)
    }
}

/// How an entry shows which payment it is, the surest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Evidence {
    Order,
    Reference,
    Payee,
    AboutTheAmount,
}

/// Why `entry` may be `candidate`, if so.
fn evidence(candidate: &Candidate, entry: &Entry) -> Option<Evidence> {
    if candidate.booking.is_some() || entry.ordered {
        return (candidate.booking == Some(entry.transaction)).then_some(Evidence::Order);
    }
    if entry.currency != candidate.planned.currency || entry.amount >= 0 || entry.date < candidate.earliest {
        return None;
    }
    let same_amount = candidate.amounts.contains(&entry.amount);
    let same_reference = candidate.reference.is_some() && candidate.reference == entry.reference;
    // Two standing orders can share a reference the user chose, so it isn't
    // enough; one made by Kontofux is.
    let generated = same_reference && candidate.reference.as_deref().is_some_and(is_generated_reference);
    if same_reference && (same_amount || generated) && entry.date <= candidate.latest_by_reference {
        return Some(Evidence::Reference);
    }
    if entry.date > candidate.latest || !candidate.payee.is(&entry.payee) {
        return None;
    }
    let about = |amount: &i64| {
        let apart = (i128::from(entry.amount) - i128::from(*amount)).abs();
        about_the_amount(apart, i128::from(*amount).abs(), entry.currency)
    };
    if same_amount {
        Some(Evidence::Payee)
    } else {
        (candidate.or_about && candidate.amounts.iter().any(about)).then_some(Evidence::AboutTheAmount)
    }
}

/// Marks the candidates that are an entry already. One entry is one payment:
/// the surest pairs come first, then the nearest in time.
fn settle(candidates: &mut [Candidate], entries: &[Entry]) {
    let mut pairs: Vec<(Evidence, i64, Date, usize, usize)> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        for (position, entry) in entries.iter().enumerate() {
            if let Some(evidence) = evidence(candidate, entry) {
                let distance = candidate.planned.date.days_until(entry.date).abs();
                pairs.push((evidence, distance, candidate.planned.date, index, position));
            }
        }
    }
    pairs.sort_unstable();
    let mut used = vec![false; entries.len()];
    for (_, _, _, index, position) in pairs {
        if !candidates[index].settled && !used[position] {
            candidates[index].settled = true;
            used[position] = true;
        }
    }
}

/// A payment that is no recurring one, but may be one of a series.
struct Single {
    payee: Payee,
    /// For an entry: how recurring payments name its payee.
    key: Option<PayeeKey>,
    amount: i64,
    currency: Currency,
    date: Date,
}

impl Plans {
    pub(super) fn new(source: &Source) -> Plans {
        let mut plans = Plans::default();
        let database = source.database;
        let index_of: HashMap<u64, u32> = (0..).zip(source.accounts).map(|(index, &id)| (id, index)).collect();
        // By the account at the bank: which copy an order was sent from makes
        // no difference to the money.
        let mut orders: HashMap<u32, Vec<&PaymentOrder>> = HashMap::new();
        for order in database.payment_orders.iter() {
            if let Some(&index) = index_of.get(&order.account_id()) {
                orders.entry(source.banks[index as usize]).or_default().push(order);
            }
        }
        for orders in orders.values_mut() {
            orders.sort_by_key(|order| (order.sent_at(), order.id()));
        }
        let mut accounts: Vec<AccountPlan> = Vec::new();
        for account in database.accounts() {
            let Some(&index) = index_of.get(&account.id) else { continue };
            let orders = orders.get(&source.banks[index as usize]).map_or(&[][..], Vec::as_slice);
            accounts.push(AccountPlan::new(source, account.id, index, orders));
        }
        let position_of: HashMap<u64, usize> =
            accounts.iter().enumerate().map(|(position, plan)| (plan.account_id, position)).collect();
        let bookings = bookings(database);
        let past = source.today.add_days(-PAST_DAYS);
        let looked_ahead = source.today.add_days(LOOKAHEAD_DAYS);
        for tx in database.transactions.iter().filter(|tx| tx.booking_date >= past) {
            let Some(plan) = position_of.get(&tx.account_id).map(|&position| &mut accounts[position]) else { continue };
            // Further ahead than recurring payments are looked for, it may be
            // one of them.
            if tx.booking_date > looked_ahead && tx.booking_date <= source.until {
                plan.singles.push(Single {
                    payee: Entry::new(tx, None).payee,
                    key: payee_key(tx),
                    amount: tx.amount.minor(),
                    currency: tx.amount.currency(),
                    date: tx.booking_date,
                });
            }
            if tx.amount.minor() < 0 && plan.has_orders() {
                plan.entries.push(Entry::new(tx, bookings.get(&tx.id)));
            }
        }
        for mut plan in accounts {
            plan.entries.sort_by_key(|entry| (entry.date, entry.transaction));
            plan.anchor_rhythms(source.today);
            let bank = source.banks[plan.account as usize];
            let series: Vec<(usize, &Detected)> = source
                .series
                .iter()
                .enumerate()
                .filter(|(_, one)| one.series.is_reliable() && source.banks[one.account as usize] == bank)
                .collect();
            plan.find_changes_at_the_bank(&series);
            plan.mark_past_payments(source.today, &mut plans.regular);
            let mut candidates = plan.candidates(source);
            let recent = plan.read_until.add_days(-(MAX_LATE_DAYS + 2 * BOOKED_WITHIN_DAYS));
            let before = plan.entries.partition_point(|entry| entry.date < recent);
            // An order's own entry may be older.
            let ordered = plan.entries[..before].iter().filter(|entry| entry.ordered);
            let entries: Vec<Entry> = ordered.chain(&plan.entries[before..]).cloned().collect();
            settle(&mut candidates, &entries);
            for candidate in candidates {
                // Counted from when its entry could have arrived: nothing can
                // be missing that the bank wasn't asked for.
                let waited_for = plan.read_until <= candidate.planned.date.add_days(MAX_LATE_DAYS);
                let counts = !candidate.settled && waited_for && candidate.planned.date <= source.until;
                let single = !matches!(candidate.planned.source, PlannedSource::StandingOrder { .. });
                // One that isn't counted itself takes the place of nothing.
                if single && (counts || candidate.settled) {
                    plan.singles.push(Single {
                        payee: candidate.payee,
                        key: None,
                        amount: candidate.planned.amount,
                        currency: candidate.planned.currency,
                        date: candidate.planned.date,
                    });
                }
                if counts {
                    plans.payments.push(candidate.planned);
                }
            }
            plans.replace_by_standing_orders(plan.account, &plan.agreements, &series);
            plans.stop_receiving(source, &plan);
            plans.replace_by_singles(source, plan.account, &plan.singles, &series);
            plans.lists.append(&mut plan.lists);
            if plan.list_missing {
                plans.list_missing.push(plan.account);
            }
        }
        plans
    }

    /// A series that is a standing order gives way to it: same payee,
    /// direction, currency and rhythm, about the same amount. One each, the
    /// nearest amount first. What was paid after the order had ended isn't it.
    fn replace_by_standing_orders(&mut self, account: u32, agreements: &[Agreement], series: &[(usize, &Detected)]) {
        let mut pairs: Vec<(i128, usize, usize)> = Vec::new();
        for (position, agreement) in agreements.iter().enumerate() {
            for (order, (_, detected)) in series.iter().enumerate() {
                let fits = |form: &Form| {
                    form.payee.is_of(&detected.series.key.payee)
                        && cadence(&form.schedule) == detected.series.cadence
                        && form.may_be_paid_on(detected.series.last_date)
                };
                if detected.series.key.direction != Direction::Out || !agreement.forms.iter().any(fits) {
                    continue;
                }
                let apart = agreement.amounts().filter_map(|amount| amount_apart(detected, amount)).min();
                pairs.extend(apart.map(|apart| (apart, position, order)));
            }
        }
        for (position, order) in one_each(pairs) {
            let (index, detected) = series[order];
            // What was due well before the order's first execution, the
            // order doesn't pay.
            let from = agreements[position].first_day();
            let from = from.map_or(Date::MIN, |first| first.add_days(-same_payment_days(detected)));
            self.replaced_series.insert((account, index), from);
        }
    }

    /// What a standing order to another of the user's accounts doesn't pay
    /// (any more), that one doesn't get: the payments of the recurring payment
    /// there that no sure execution of the order is about.
    fn stop_receiving(&mut self, source: &Source, plan: &AccountPlan) {
        let bank = |account: u32| source.banks[account as usize];
        let mut pairs: Vec<(i128, usize, usize)> = Vec::new();
        for (position, agreement) in plan.agreements.iter().enumerate() {
            for (index, detected) in source.series.iter().enumerate() {
                let from_here =
                    matches!(detected.counterpart, Counterpart::Account(from) if bank(from) == bank(plan.account));
                if !from_here || detected.series.key.direction != Direction::In || !detected.series.is_reliable() {
                    continue;
                }
                let goes_there = |form: &Form| {
                    cadence(&form.schedule) == detected.series.cadence
                        && form.may_be_paid_on(detected.series.last_date)
                        && matches!(source.counterpart(&form.iban, plan.account_id),
                            Counterpart::Account(to) if bank(to) == bank(detected.account))
                };
                if agreement.forms.iter().any(goes_there) {
                    let apart = agreement.amounts().filter_map(|amount| amount_apart(detected, amount)).min();
                    pairs.extend(apart.map(|apart| (apart, position, index)));
                }
            }
        }
        for (position, index) in one_each(pairs) {
            let (agreement, detected) = (&plan.agreements[position], &source.series[index]);
            let most = same_payment_days(detected);
            for due in detected.due(source.today, source.until) {
                let comes = agreement.certainty == Certainty::Expected
                    && agreement
                        .executions(due.add_days(-most), due.add_days(most))
                        .any(|(_, _, amount)| amount_apart(detected, amount).is_some());
                if !comes {
                    let copies = (0..).zip(source.banks).filter(|(_, of)| **of == bank(detected.account));
                    self.replaced_payments.extend(copies.map(|(account, _)| (account, index, due)));
                }
            }
        }
    }

    /// One payment of a series that is one of `singles` gives way to it: same
    /// payee, direction and currency, about the same amount. One each, the
    /// nearest day first.
    fn replace_by_singles(&mut self, source: &Source, account: u32, singles: &[Single], series: &[(usize, &Detected)]) {
        let mut pairs: Vec<(i64, i128, usize, usize, Date)> = Vec::new();
        for (position, single) in singles.iter().enumerate() {
            let direction = if single.amount > 0 { Direction::In } else { Direction::Out };
            for &(index, detected) in series {
                let same_payee = single.payee.is_of(&detected.series.key.payee)
                    || single.key.as_ref() == Some(&detected.series.key.payee);
                if !same_payee || detected.series.key.direction != direction {
                    continue;
                }
                let Some(apart) = amount_apart(detected, Money::from_minor(single.amount, single.currency)) else {
                    continue;
                };
                let most = same_payment_days(detected);
                for due in detected.due(source.today, source.until) {
                    let distance = due.days_until(single.date).abs();
                    if distance <= most && !self.replaces(account, index, due) {
                        pairs.push((distance, apart, position, index, due));
                    }
                }
            }
        }
        pairs.sort_unstable();
        let mut taken = vec![false; singles.len()];
        for (_, _, position, index, due) in pairs {
            if !taken[position] && self.replaced_payments.insert((account, index, due)) {
                taken[position] = true;
            }
        }
    }
}

/// Of pairs of a standing order and a series, by how far apart they are, those
/// that belong together: one each, the nearest first.
fn one_each(mut pairs: Vec<(i128, usize, usize)>) -> Vec<(usize, usize)> {
    pairs.sort_unstable();
    let (mut orders, mut series) = (HashSet::new(), HashSet::new());
    let free = |&(_, order, one): &(i128, usize, usize)| {
        let free = !orders.contains(&order) && !series.contains(&one);
        if free {
            orders.insert(order);
            series.insert(one);
        }
        free
    };
    pairs.into_iter().filter(free).map(|(_, order, one)| (order, one)).collect()
}

/// How far `amount` is from what the series expects, signs aside; `None` if
/// it is no payment of it.
fn amount_apart(detected: &Detected, amount: Money) -> Option<i128> {
    let expected = detected.series.expected_amount;
    if amount.currency() != expected.currency() {
        return None;
    }
    let reference = i128::from(expected.minor()).abs();
    let apart = (i128::from(amount.minor()).abs() - reference).abs();
    about_the_amount(apart, reference, expected.currency()).then_some(apart)
}

/// How far from the day a series expects a payment on it may come and still
/// be that one: less than half its rhythm.
fn same_payment_days(detected: &Detected) -> i64 {
    detected.series.cadence.grace_days().min(MAX_LATE_DAYS)
}

/// How often the schedule pays, as recurring payments say it.
fn cadence(schedule: &StandingOrderSchedule) -> Cadence {
    let cycle = i64::from(schedule.cycle);
    Cadence::nearest(match schedule.period {
        StandingOrderPeriod::Weekly => 7 * cycle,
        StandingOrderPeriod::Monthly => (cycle * 3_044 + 50) / 100,
    })
}

/// The payment of a sent order, by the entry that booked it.
fn bookings(database: &Database) -> HashMap<u64, HeldPayment> {
    let mut bookings = HashMap::new();
    for order in database.payment_orders.iter() {
        if let Some(transaction) = order.matched_transaction_id() {
            bookings.insert(transaction, payment_of(order));
        }
        if let PaymentOrderKind::CollectiveTransfer { payments, .. } = order.kind() {
            for one in payments {
                if let Some(transaction) = one.matched_transaction_id {
                    bookings.insert(transaction, one.payment.clone());
                }
            }
        }
    }
    bookings
}

/// What `order` pays.
fn payment_of(order: &PaymentOrder) -> HeldPayment {
    HeldPayment {
        payee_name: order.payee_name().to_owned(),
        payee_iban: order.payee_iban().to_owned(),
        payee_bic: None,
        amount: order.amount(),
        purpose: String::new(),
        end_to_end_reference: Some(order.end_to_end_reference().to_owned()),
    }
}

/// Whether the outcome of a sent order is in doubt; `None` for one that
/// wasn't sent or not executed.
fn doubt(order: &PaymentOrder) -> Option<bool> {
    match order.state() {
        PaymentOrderState::Accepted => Some(false),
        PaymentOrderState::Sending | PaymentOrderState::Unknown => Some(true),
        PaymentOrderState::Draft
        | PaymentOrderState::Validated
        | PaymentOrderState::Rejected { .. }
        | PaymentOrderState::NotSent { .. }
        | PaymentOrderState::Cancelled => None,
    }
}

/// The standing order an order names as `held`, from the day on it is known to
/// pay its payee: that of its first execution if one of the `earlier` orders
/// set it up, or that of its change from another payee.
fn as_named(held: &HeldStandingOrder, earlier: &[&PaymentOrder]) -> Form {
    let named = Form::new(&held.payment, &held.schedule);
    let mut form = named.clone();
    let mut from = Date::MIN;
    for order in earlier.iter().rev().filter(|order| doubt(order) == Some(false)) {
        let next_day = date_of(order.sent_at()).add_days(1);
        match order.kind() {
            PaymentOrderKind::StandingOrder(schedule) if form.is(&Form::new(&payment_of(order), schedule)) => {
                from = schedule.first_execution.unwrap_or(next_day);
                break;
            }
            PaymentOrderKind::StandingOrderChange { held, schedule, effective }
                if form.is(&Form::new(&payment_of(order), schedule)) =>
            {
                form = Form::new(&held.payment, &held.schedule);
                if !form.payee.is(&named.payee) {
                    from = effective.unwrap_or(next_day);
                    break;
                }
            }
            _ => {}
        }
    }
    Form { from, ..named }
}

/// When a bank's list was read, and whether it shows everything.
#[derive(Debug, Clone, Copy)]
struct Reading {
    at: Timestamp,
    complete: bool,
}

/// What the user ordered on one account.
struct AccountPlan {
    account_id: u64,
    /// Index into `Analysis::accounts`.
    account: u32,
    /// When the bank was last asked for the account.
    last_sync: Option<Timestamp>,
    /// The last day an entry could have arrived: that day, or today if there
    /// is no bank to ask.
    read_until: Date,
    /// The account is kept more than once.
    has_copies: bool,
    agreements: Vec<Agreement>,
    transfers: Vec<Dated>,
    /// Orders to be carried out at once that no balance shows yet, with the
    /// order.
    immediate: Vec<(u64, Dated)>,
    lists: Vec<ListUsed>,
    /// Reading a list failed, and there is no older one.
    list_missing: bool,
    /// Its entries with money out, by day.
    entries: Vec<Entry>,
    /// Payments that may be one of a recurring series.
    singles: Vec<Single>,
}

impl AccountPlan {
    fn new(source: &Source, account_id: u64, account: u32, orders: &[&PaymentOrder]) -> AccountPlan {
        let last_sync = source.database.account_link(account_id).and_then(|link| link.last_sync);
        let mut plan = AccountPlan {
            account_id,
            account,
            last_sync,
            read_until: last_sync.map_or(source.today, |read| date_of(read).min(source.today)),
            has_copies: source.has_copies(account),
            agreements: Vec::new(),
            transfers: Vec::new(),
            immediate: Vec::new(),
            lists: Vec::new(),
            list_missing: false,
            entries: Vec::new(),
            singles: Vec::new(),
        };
        // Of an account kept twice one list counts: its own, else the latest
        // of its copies.
        let mut copies = if plan.has_copies { source.database.twins_of(account_id) } else { Vec::new() };
        copies.retain(|&copy| copy != account_id);
        copies.insert(0, account_id);

        let lists = copies.iter().map(|&copy| (copy, source.database.held_standing_orders(copy)));
        let (reading, listed) = plan.read(source.database, HeldKind::StandingOrders, lists.collect());
        plan.agreements =
            reading.map_or_else(Vec::new, |r| listed.iter().map(|o| Agreement::listed(o, date_of(r.at))).collect());
        plan.lay_over_standing_orders(source, reading, orders);

        let lists = copies.iter().map(|&copy| (copy, source.database.held_scheduled_transfers(copy)));
        let (reading, listed) = plan.read(source.database, HeldKind::ScheduledTransfers, lists.collect());
        plan.transfers = listed.iter().map(|transfer| listed_transfer(transfer, reading)).collect();
        plan.lay_over_transfers(source, reading, orders);
        plan.add_immediate(source, orders);
        plan
    }

    /// Whether anything was ordered on it.
    fn has_orders(&self) -> bool {
        !self.agreements.is_empty() || !self.transfers.is_empty() || !self.immediate.is_empty()
    }

    /// The entry that booked an order, if it is one of this account: another
    /// copy's says nothing about this one's balance.
    fn own_booking(&self, source: &Source, transaction: Option<u64>) -> Option<u64> {
        if !self.has_copies {
            return transaction;
        }
        let booked = source.database.transaction(transaction?)?;
        (booked.account_id == self.account_id).then_some(booked.id)
    }

    /// The orders of the first of `lists` (each with its account) if it was
    /// read, else of the one read last, and what is known of it.
    fn read<'a, T>(
        &mut self,
        database: &Database,
        kind: HeldKind,
        lists: Vec<(u64, HeldList<'a, T>)>,
    ) -> (Option<Reading>, &'a [T]) {
        let failed_since = |account: u64| database.held_orders_attempt(account, kind).1 > 0;
        let failed = lists.iter().any(|(account, _)| failed_since(*account));
        let read_at = |list: &HeldList<'a, T>| match list {
            HeldList::NeverRead => None,
            HeldList::Read { at, .. } => Some(*at),
        };
        let mut lists = lists.into_iter();
        let own = lists.next().filter(|(_, own)| read_at(own).is_some());
        match own.or_else(|| lists.max_by_key(|(_, list)| read_at(list))) {
            None | Some((_, HeldList::NeverRead)) => {
                self.list_missing |= failed;
                (None, &[])
            }
            Some((account, HeldList::Read { orders, at, complete, outdated })) => {
                let outdated = outdated || failed_since(account);
                self.lists.push(ListUsed { account: self.account, kind, at, complete, outdated });
                (Some(Reading { at, complete }), orders)
            }
        }
    }

    /// Lays the standing orders set up, changed, suspended and deleted since
    /// the list was read over it, in the order they were sent. Of those sent
    /// before, the list decides, but it can't say
    ///
    /// - what an accepted change or deletion does on a day after it was read,
    /// - who an order that is gone or changed paid before: its recurring
    ///   payment would seem to go on without it,
    /// - if it is incomplete, anything of an order it doesn't show.
    fn lay_over_standing_orders(&mut self, source: &Source, list: Option<Reading>, orders: &[&PaymentOrder]) {
        self.add_former_amounts(source.today, orders);
        let listed = self.agreements.len();
        // Those of the list no order was found to have made yet.
        let mut unclaimed = vec![true; listed];
        let decided = list.map_or(0, |list| orders.partition_point(|order| order.sent_at() <= list.at));
        let (before, since) = orders.split_at(decided);
        for (sent, order) in before.iter().enumerate() {
            self.lay_over(source, order, &orders[..sent], list, listed, &mut unclaimed);
        }
        if list.is_some_and(|list| list.complete) {
            self.keep_what_is_gone(listed);
        }
        for (sent, order) in since.iter().enumerate() {
            self.lay_over(source, order, &orders[..decided + sent], None, listed, &mut unclaimed);
        }
    }

    /// Lays one order over the first `listed` agreements, those of the bank's
    /// list, and what other orders made; `earlier`: those sent before it;
    /// `list`: it was read since.
    fn lay_over(
        &mut self,
        source: &Source,
        order: &PaymentOrder,
        earlier: &[&PaymentOrder],
        list: Option<Reading>,
        listed: usize,
        unclaimed: &mut [bool],
    ) {
        let Some(in_doubt) = doubt(order) else { return };
        let payment = payment_of(order);
        // An execution on the day it was sent ran before.
        let next_day = date_of(order.sent_at()).add_days(1);
        // The bank has the order `known`, and nothing is to change after the
        // day it said so; or nobody knows whether the order was carried out,
        // and the bank has none like it.
        let decided = |known: Option<usize>, effective: Option<Date>| {
            list.is_some_and(|list| match known.filter(|&known| known < listed) {
                Some(_) => effective.is_none_or(|day| day <= date_of(list.at)),
                None => in_doubt && list.complete,
            })
        };
        match order.kind() {
            PaymentOrderKind::StandingOrder(schedule) => {
                let mut form = Form::new(&payment, schedule);
                form.from = schedule.first_execution.unwrap_or(next_day);
                if let Some(list) = list {
                    let shown = (0..listed).find(|&at| unclaimed[at] && self.agreements[at].forms[0].is(&form));
                    if let Some(at) = shown {
                        unclaimed[at] = false;
                        self.agreements[at].set_up_here = true;
                        // In doubt it may be an older one like it.
                        if !in_doubt {
                            self.agreements[at].forms[0].from = form.from;
                        }
                    }
                    // A bank may list it from the next day on only.
                    let too_early = !in_doubt && date_of(list.at) <= date_of(order.sent_at());
                    if shown.is_some() || list.complete && !too_early {
                        return;
                    }
                }
                self.agreements.push(Agreement { set_up_here: true, ..Agreement::new(form, certainty(in_doubt)) });
            }
            PaymentOrderKind::StandingOrderChange { held, schedule, effective } => {
                let (old, new) = (as_named(held, earlier), Form::new(&payment, schedule));
                let day = effective.unwrap_or(next_day);
                let known = position_of(&self.agreements, &old, date_of(order.sent_at()));
                if list.is_some() {
                    let is_new = |agreement: &Agreement| agreement.forms.last().is_some_and(|last| last.is(&new));
                    let shown =
                        |free: bool| (0..listed).find(|&at| unclaimed[at] == free && is_new(&self.agreements[at]));
                    if let Some(at) = shown(true).or_else(|| shown(false)) {
                        // With both on the list there may be two orders: it
                        // knows best.
                        if known.is_none_or(|known| known >= listed) {
                            let former = known.map(|known| self.agreements.remove(known));
                            if std::mem::take(&mut unclaimed[at]) {
                                let former = former.unwrap_or_else(|| Agreement::new(old, Certainty::Expected));
                                self.agreements[at].follows(former, day);
                                self.agreements[at].set_up_here = true;
                            }
                        }
                        return;
                    }
                }
                if decided(known, *effective) {
                    return;
                }
                let agreement = self.agreement_mut(known, old);
                let changed = agreement.changed(new, day);
                if in_doubt {
                    // The dearer one; an entry may be either.
                    let other_amounts = agreement.amounts().chain(changed.amounts()).collect();
                    let paid = |agreement: &Agreement| agreement.outflow(source.today, source.until);
                    if paid(&changed) > paid(agreement) {
                        *agreement = changed;
                    }
                    agreement.other_amounts = other_amounts;
                    agreement.certainty = Certainty::OutcomeUnknown;
                } else {
                    *agreement = changed;
                }
            }
            PaymentOrderKind::StandingOrderSuspension { held, suspension } => {
                let old = as_named(held, earlier);
                let known = position_of(&self.agreements, &old, date_of(order.sent_at()));
                if decided(known, None) || (known.is_none() && list.is_some_and(|list| list.complete)) {
                    return;
                }
                let agreement = self.agreement_mut(known, old);
                if in_doubt {
                    agreement.certainty = Certainty::OutcomeUnknown;
                } else {
                    let skip = Skip { from: next_day, end: *suspension, yearly: false, amount: None };
                    agreement.forms.iter_mut().for_each(|form| form.skips.push(skip));
                }
            }
            PaymentOrderKind::StandingOrderDeletion { held, effective } => {
                let old = as_named(held, earlier);
                let known = position_of(&self.agreements, &old, date_of(order.sent_at()));
                if decided(known, *effective) {
                    return;
                }
                let agreement = self.agreement_mut(known, old);
                if in_doubt {
                    agreement.certainty = Certainty::OutcomeUnknown;
                } else {
                    agreement.end(effective.unwrap_or(next_day));
                }
            }
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => {}
        }
    }

    /// Of the orders that aren't among the first `listed`, those of a complete
    /// list, only what they paid before is left (but one set up on the day the
    /// list was read, which it may not show yet, stays): one deleted pays until the
    /// day it was deleted for, even if the bank no longer shows it, and of one
    /// that was changed what it paid to others before. If the payee stayed,
    /// its recurring payment counts on: the bank may only write the order
    /// another way.
    fn keep_what_is_gone(&mut self, listed: usize) {
        for mut gone in self.agreements.split_off(listed) {
            if !gone.set_up_here && gone.forms.last().is_some_and(|last| last.before.is_none()) {
                let last = gone.forms.pop();
                let paid = |payee: &Payee| {
                    let mut listed = self.agreements.iter().flat_map(|listed| &listed.forms).chain(&last);
                    listed.any(|form| form.payee.is(payee))
                };
                gone.forms.retain(|form| !paid(&form.payee));
            }
            if !gone.forms.is_empty() {
                self.agreements.push(gone);
            }
        }
    }

    /// Adds to the listed standing orders what they paid before they were
    /// changed with Kontofux: past entries and the recurring payment have
    /// that amount.
    fn add_former_amounts(&mut self, today: Date, orders: &[&PaymentOrder]) {
        let since = today.add_days(-PAST_DAYS);
        for agreement in &mut self.agreements {
            let Some(mut form) = agreement.forms.first().cloned() else { continue };
            for order in orders.iter().rev().filter(|order| date_of(order.sent_at()) >= since) {
                let PaymentOrderKind::StandingOrderChange { held, schedule, .. } = order.kind() else { continue };
                if doubt(order).is_some() && form.is(&Form::new(&payment_of(order), schedule)) {
                    form = Form::new(&held.payment, &held.schedule);
                    agreement.other_amounts.push(form.amount);
                }
            }
        }
    }

    /// The standing order at `known`; without one, `form` as an order named
    /// it: no list shows it.
    fn agreement_mut(&mut self, known: Option<usize>, form: Form) -> &mut Agreement {
        let index = known.unwrap_or_else(|| {
            self.agreements.push(Agreement::new(form, Certainty::Expected));
            self.agreements.len() - 1
        });
        &mut self.agreements[index]
    }

    /// Lays the transfers on a later date sent, changed and deleted since the
    /// list was read over it. Those sent before stay where the list can't
    /// tell: it is incomplete, or was read when the transfer's day had come.
    /// An accepted one stays until it is booked, whatever the list says.
    fn lay_over_transfers(&mut self, source: &Source, list: Option<Reading>, orders: &[&PaymentOrder]) {
        for order in orders {
            let Some(in_doubt) = doubt(order) else { continue };
            let decided = list.is_some_and(|list| order.sent_at() <= list.at);
            // The list would show a transfer on `date` if the bank had it.
            // The day it was read on is one in UTC, so the next may have been
            // it.
            let would_show =
                |date: Date| decided && list.is_some_and(|list| list.complete && date_of(list.at).add_days(1) < date);
            let dated = |date| Dated::new(&payment_of(order), date, certainty(in_doubt));
            match order.kind() {
                PaymentOrderKind::Transfer | PaymentOrderKind::InternalTransfer => {
                    let Some(date) = order.requested_execution_date() else { continue };
                    let mut transfer = dated(date);
                    transfer.booking = self.own_booking(source, order.matched_transaction_id());
                    if let Some(shown) = self.claim(|shown| decided && shown.is_ordered_as(&transfer)) {
                        shown.booking = transfer.booking;
                    } else if transfer.booking.is_some() || !in_doubt || !would_show(date) {
                        self.transfers.push(transfer);
                    }
                }
                PaymentOrderKind::ScheduledTransferChange { held } => {
                    let Some(date) = order.requested_execution_date() else { continue };
                    let new = dated(date);
                    let old = Dated::new(&held.payment, held.execution_date, Certainty::Expected);
                    // The order that sent it may have been found to be it by
                    // the reference both have.
                    let shown = decided
                        && (self.claim(|shown| shown.is(&new)).is_some()
                            || self
                                .transfers
                                .iter()
                                .any(|shown| shown.listed && shown.reference == new.reference && shown.is(&new)));
                    if shown {
                        self.transfers.retain(|transfer| transfer.current || !transfer.is(&old));
                        continue;
                    }
                    if decided && self.shows(&old) || in_doubt && would_show(date) {
                        continue;
                    }
                    let known = self.transfers.iter().position(|transfer| transfer.is(&old));
                    let old = known.map_or(old, |index| self.transfers.remove(index));
                    self.transfers.push(if in_doubt { dearer(old, new, source.until) } else { new });
                }
                PaymentOrderKind::ScheduledTransferDeletion { held } => {
                    let old = Dated::new(&held.payment, held.execution_date, certainty(in_doubt));
                    if decided && self.shows(&old) {
                        continue;
                    }
                    match self.transfers.iter().position(|transfer| transfer.is(&old)) {
                        Some(index) if in_doubt => self.transfers[index].certainty = Certainty::OutcomeUnknown,
                        Some(index) => {
                            self.transfers.remove(index);
                        }
                        None if in_doubt && !would_show(held.execution_date) => self.transfers.push(old),
                        None => {}
                    }
                }
                PaymentOrderKind::InstantTransfer
                | PaymentOrderKind::StandingOrder(_)
                | PaymentOrderKind::StandingOrderChange { .. }
                | PaymentOrderKind::StandingOrderSuspension { .. }
                | PaymentOrderKind::StandingOrderDeletion { .. }
                | PaymentOrderKind::CollectiveTransfer { .. }
                | PaymentOrderKind::DirectDebitReturn(_)
                | PaymentOrderKind::Other(_) => {}
            }
        }
    }

    /// Whether the bank still had `transfer` when its list was read.
    fn shows(&self, transfer: &Dated) -> bool {
        self.transfers.iter().any(|shown| shown.current && shown.is(transfer))
    }

    /// The first listed transfer that `is` it and no other order was found
    /// to be, which it now is.
    fn claim(&mut self, is: impl Fn(&Dated) -> bool) -> Option<&mut Dated> {
        let shown = self.transfers.iter_mut().find(|shown| shown.listed && !shown.claimed && is(shown))?;
        shown.claimed = true;
        Some(shown)
    }

    /// Adds the transfers to be carried out at once that the account's
    /// balance doesn't show yet: it was read before they were sent, or, where
    /// the bank books on the next banking day, isn't of a later day than that
    /// one, on which it may have been read before the booking. An entry
    /// settles them earlier.
    fn add_immediate(&mut self, source: &Source, orders: &[&PaymentOrder]) {
        let balance_date = source.database.account(self.account_id).and_then(|account| account.balance_date);
        for order in orders {
            let Some(in_doubt) = doubt(order) else { continue };
            let sent = order.sent_at();
            let day = date_of(sent);
            let booking = self.own_booking(source, order.matched_transaction_id());
            let (at_once, payments): (bool, Vec<(HeldPayment, Option<u64>)>) = match order.kind() {
                PaymentOrderKind::Transfer if order.requested_execution_date().is_none() => {
                    (false, vec![(payment_of(order), booking)])
                }
                PaymentOrderKind::InternalTransfer if order.requested_execution_date().is_none() => {
                    (true, vec![(payment_of(order), booking)])
                }
                // The money of a failed one comes back.
                PaymentOrderKind::InstantTransfer if order.instant_status() == Some(InstantStatus::Failed) => continue,
                PaymentOrderKind::InstantTransfer => (true, vec![(payment_of(order), booking)]),
                // Booked together: each of them is.
                PaymentOrderKind::CollectiveTransfer { .. } if booking.is_some() => continue,
                PaymentOrderKind::CollectiveTransfer { instant, payments, .. } => {
                    let booking = |one: Option<u64>| self.own_booking(source, one);
                    (*instant, payments.iter().map(|one| (one.payment.clone(), booking(one.matched_transaction_id))).collect())
                }
                PaymentOrderKind::Transfer
                | PaymentOrderKind::InternalTransfer
                | PaymentOrderKind::StandingOrder(_)
                | PaymentOrderKind::StandingOrderChange { .. }
                | PaymentOrderKind::StandingOrderSuspension { .. }
                | PaymentOrderKind::StandingOrderDeletion { .. }
                | PaymentOrderKind::ScheduledTransferChange { .. }
                | PaymentOrderKind::ScheduledTransferDeletion { .. }
                // Counts once the money is back.
                | PaymentOrderKind::DirectDebitReturn(_)
                | PaymentOrderKind::Other(_) => continue,
            };
            let booked_by = banking_day_on_or_after(day.add_days(1));
            let in_balance = self.last_sync.is_some_and(|read| {
                let read_on = date_of(read);
                let balance_of = balance_date.map_or(read_on, |balance| balance.min(read_on));
                read > sent && (at_once || balance_of > booked_by)
            });
            if in_balance {
                continue;
            }
            for (payment, booking) in payments {
                let transfer = Dated { booking, ..Dated::new(&payment, day, certainty(in_doubt)) };
                self.immediate.push((order.id(), transfer));
            }
        }
    }

    /// Gives the standing orders that run every few weeks or months but
    /// whose first execution the bank doesn't say a day to count from: that
    /// of their latest payment, else the next day they may run on.
    fn anchor_rhythms(&mut self, today: Date) {
        for form in self.agreements.iter_mut().flat_map(|agreement| &mut agreement.forms) {
            if form.schedule.first_execution.is_some() || form.schedule.cycle < 2 {
                continue;
            }
            let latest =
                self.entries.iter().rev().find(|entry| {
                    entry.date <= today && entry.amount == paid(form.amount) && form.payee.is(&entry.payee)
                });
            let from = latest.map_or(today, |entry| entry.date.add_days(-BOOKED_WITHIN_DAYS));
            form.schedule.first_execution = rhythm_between(&form.schedule, from, from.add_days(62)).next();
        }
    }

    /// Finds the standing orders changed at the bank: it doesn't say what they
    /// paid before, and a recurring payment of quite another amount would
    /// count beside them. One is the only reliable `series` to its payee,
    /// with its rhythm and about its day, whatever the amount, if it is the
    /// only order to that payee, which only a complete list tells. Not one
    /// known to be new, or that paid its own amount beside the series: that
    /// would hide a payment.
    fn find_changes_at_the_bank(&mut self, series: &[(usize, &Detected)]) {
        if !self.lists.iter().any(|list| list.kind == HeldKind::StandingOrders && list.complete) {
            return;
        }
        for index in 0..self.agreements.len() {
            let agreement = &self.agreements[index];
            let Some(form) = agreement.forms.first().filter(|_| !agreement.set_up_here) else { continue };
            let mut to_payee = series
                .iter()
                .map(|(_, detected)| &detected.series)
                .filter(|series| series.key.direction == Direction::Out && form.payee.is_of(&series.key.payee));
            let (Some(series), None) = (to_payee.next(), to_payee.next()) else { continue };
            let expected = series.expected_amount;
            if series.cadence != cadence(&form.schedule) || expected.currency() != form.amount.currency() {
                continue;
            }
            let last = series.last_date;
            let around = last.add_days(-BOOKED_WITHIN_DAYS)..=last.add_days(BOOKED_WITHIN_DAYS);
            let on_its_day = rhythm_between(&form.schedule, *around.start(), *around.end())
                .any(|day| (form.earliest_entry(day)..=day.add_days(BOOKED_WITHIN_DAYS)).contains(&last));
            let pays = |other: &Agreement| other.forms.iter().any(|one| one.payee.is(&form.payee));
            let others = self.agreements.iter().enumerate().any(|(other, one)| other != index && pays(one));
            if !on_its_day || others {
                continue;
            }
            let until_then = self.entries.iter().filter(|entry| entry.date <= *around.end());
            let to_payee: Vec<&Entry> = until_then.filter(|entry| form.payee.is(&entry.payee)).collect();
            // The latest of the series may be the first of the new amount.
            let alone = to_payee.iter().filter(|entry| around.contains(&entry.date)).count() == 1;
            let beside =
                to_payee.iter().any(|entry| entry.is_about(form.amount) && !(alone && around.contains(&entry.date)));
            if !beside {
                self.agreements[index].other_amounts.push(expected);
            }
        }
    }

    /// Adds the past payments of the standing orders to `regular`: about one
    /// of their amounts, around a day they run on, one entry each.
    fn mark_past_payments(&self, today: Date, regular: &mut HashSet<u64>) {
        if self.agreements.is_empty() {
            return;
        }
        let mut by_iban: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (position, entry) in self.entries.iter().enumerate().filter(|(_, entry)| entry.date <= today) {
            if let Some(iban) = &entry.payee.iban {
                by_iban.entry(iban).or_default().push(position);
            } else {
                by_name.entry(&entry.payee.name).or_default().push(position);
            }
        }
        let forms =
            self.agreements.iter().flat_map(|agreement| agreement.forms.iter().map(move |form| (agreement, form)));
        for (agreement, form) in forms {
            let iban = form.payee.iban.as_deref().and_then(|iban| by_iban.get(iban));
            let paid: Vec<&Entry> = iban
                .into_iter()
                .chain(by_name.get(form.payee.name.as_str()))
                .flatten()
                .map(|&position| &self.entries[position])
                .filter(|entry| form.payee.is(&entry.payee))
                .filter(|entry| agreement.amounts().any(|amount| entry.is_about(amount)))
                .collect();
            // Some banks name the next execution as the first.
            let from = today.add_days(-PAST_DAYS).max(form.from);
            for day in rhythm_between(&form.schedule, from, form.last_day(today)) {
                let around = form.earliest_entry(day)..=day.add_days(BOOKED_WITHIN_DAYS);
                let nearest = paid
                    .iter()
                    .filter(|entry| around.contains(&entry.date) && !regular.contains(&entry.transaction))
                    .min_by_key(|entry| (day.days_until(entry.date).abs(), entry.transaction));
                if let Some(entry) = nearest {
                    regular.insert(entry.transaction);
                }
            }
        }
    }

    /// Everything the account pays by order, from those that may be late on.
    fn candidates(&self, source: &Source) -> Vec<Candidate> {
        let account = self.account;
        let counterpart = |iban: &str| source.counterpart(iban, self.account_id);
        let mut candidates = Vec::new();
        // Before the account's first entry nobody can say what was paid.
        let from = self.read_until.add_days(-(MAX_LATE_DAYS + BOOKED_WITHIN_DAYS));
        let from = from.max(source.today.add_days(-MAX_UNREAD_DAYS));
        let from = from.max(source.earliest[account as usize].unwrap_or(source.today));
        for agreement in &self.agreements {
            let amounts: Vec<i64> = agreement.amounts().map(paid).collect();
            for (form, day, amount) in agreement.executions(from, source.until) {
                let latest = day.add_days(BOOKED_WITHIN_DAYS);
                let mut amounts = amounts.clone();
                amounts.push(paid(amount));
                candidates.push(Candidate {
                    planned: Planned {
                        account,
                        date: day,
                        amount: paid(amount),
                        currency: amount.currency(),
                        name: form.name.clone(),
                        counterpart: counterpart(&form.iban),
                        source: PlannedSource::StandingOrder {
                            period: form.schedule.period,
                            cycle: form.schedule.cycle,
                        },
                        certainty: agreement.certainty,
                    },
                    payee: form.payee.clone(),
                    reference: form.reference.clone(),
                    amounts,
                    or_about: true,
                    earliest: form.earliest_entry(day),
                    latest_by_reference: latest,
                    latest,
                    booking: None,
                    settled: false,
                });
            }
        }
        let transfers = self.transfers.iter().map(|transfer| (PlannedSource::ScheduledTransfer, transfer));
        let immediate = self.immediate.iter().map(|(order, transfer)| (PlannedSource::Order(*order), transfer));
        candidates.extend(
            transfers
                .chain(immediate)
                .map(|(known_by, transfer)| transfer.candidate(account, counterpart(&transfer.iban), known_by)),
        );
        candidates
    }
}

/// `transfer` as the bank listed it; `reading`: when.
fn listed_transfer(transfer: &ListedTransfer, reading: Option<Reading>) -> Dated {
    let mut dated = Dated::new(&transfer.payment, transfer.execution_date, Certainty::Expected);
    dated.listed = true;
    // One whose day had come may only be kept until its booking arrives.
    dated.current = reading.is_some_and(|reading| date_of(reading.at) < dated.date);
    dated
}

/// Of a transfer and what a change of unknown outcome made of it, the one
/// that costs more up to `until`; its entry may be either.
fn dearer(old: Dated, new: Dated, until: Date) -> Dated {
    let paid = |transfer: &Dated| if transfer.date <= until { transfer.amount.minor() } else { 0 };
    let (mut kept, other) = if paid(&new) > paid(&old) { (new, old) } else { (old, new) };
    kept.other_amounts.push(other.amount);
    kept.other_amounts.extend(other.other_amounts);
    kept.certainty = Certainty::OutcomeUnknown;
    kept
}

#[cfg(test)]
pub(super) mod tests;
