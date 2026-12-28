/* card_bills.rs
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

// The bills of credit cards the forecast (`outlook`) foresees on the account
// they are paid from (design: docs/architecture.md, "Reports engine").
//
// - A card has bills to foresee if the user said on which days they are made
//   up and debited, they are paid in full, and from a checking account in the
//   card's currency.
// - A bill is what is owed at the end of its statement day. Up to that day:
//   what is owed today and what the card usually spends until then. After it:
//   the balance of that day. What is bought later is on the next bill.
// - A card whose bank never books its payments has no balance to trace back:
//   its bills are the purchases between two statement days.
// - What was or will be paid to the card since the statement day lowers the
//   bill. It is the bill itself, though the amount differs, if it is booked or
//   pending from the debit day on (or from the banking day before it) and at
//   least half of what is left to pay. A standing order to the card is it on
//   any day and of any amount. What isn't paid then is on the next bill, and
//   so is a bill that `WAIT_DAYS` after its day still isn't booked.
// - Accounts are read at different times. What the card owes is known up to
//   the day it was read; a payment only one of both accounts shows yet counts
//   on the other one, too, and one only the card shows is still expected on
//   the account it is paid from until that would show it.
// - The bills found among the account's past payments (`Analysis::pays_card`)
//   are neither recurring payments nor everyday spending then, and the card's
//   own balance isn't money at hand: its bills count instead. A card without
//   any bill, paid or foreseen, counts with its balance as every other.

use std::collections::HashSet;

use super::analysis::{Analysis, Counterpart, Row, ScopePlan, NONE};
use super::forecast::{Accounts, EverydayRates};
use super::periods::Period;
use super::planned::PlannedSource;
use super::salary::{add_months, banking_day_on_or_after, banking_day_on_or_before, month_day};
use super::scope::ReportScope;
use super::transfers::PAIR_WINDOW_DAYS;
use crate::payments::date_of;
use crate::{AccountType, Database, Date, Repayment};

/// So long after its day a bill that isn't booked is still expected.
const WAIT_DAYS: i64 = 10;
/// A payment so long before the debit day may be the bill.
const EARLY_DAYS: i64 = 1;
/// Bills debited so long before the ones waited for are looked at, too: a
/// payment to one of them is no payment to a later one.
const EARLIER_DAYS: i64 = 62;
/// More bills than any two periods and [`EARLIER_DAYS`] have; it only guards
/// odd dates.
const MAX_BILLS: i64 = 60;

/// The days of the month a card's bills are made up and debited on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BillCycle {
    pub statement_day: u8,
    pub debit_day: u8,
}

/// The days of one bill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BillDays {
    /// The statement day of the bill before.
    previous: Date,
    /// What is owed at its end is the bill.
    statement: Date,
    /// The banking day it is debited on.
    debit: Date,
    /// A payment from this day on can be the bill.
    earliest: Date,
    /// The statement day of the bill after.
    next: Date,
}

impl BillCycle {
    /// The bill made up in the month `offset` months after that of `date`.
    fn bill(self, date: Date, offset: i64) -> BillDays {
        let day_in = |offset: i64, day: u8| {
            let (year, month) = add_months(i64::from(date.year()), date.month(), offset);
            month_day(year, month, u32::from(day))
        };
        // A debit day up to the statement day is one of the month after.
        let debited = offset + i64::from(self.debit_day <= self.statement_day);
        let day = day_in(debited, self.debit_day);
        BillDays {
            previous: day_in(offset - 1, self.statement_day),
            statement: day_in(offset, self.statement_day),
            debit: banking_day_on_or_after(day),
            earliest: day.add_days(-EARLY_DAYS).min(banking_day_on_or_before(day)),
            next: day_in(offset + 1, self.statement_day),
        }
    }

    /// The bills debited from `from` to `to`, oldest first.
    fn debited(self, from: Date, to: Date) -> impl Iterator<Item = BillDays> {
        (-2..MAX_BILLS)
            .map(move |offset| self.bill(from, offset))
            .skip_while(move |bill| bill.debit < from)
            .take_while(move |bill| bill.debit <= to)
    }

    /// The first bill debited after `date`.
    fn debited_after(self, date: Date) -> Option<BillDays> {
        (-2..MAX_BILLS).map(|offset| self.bill(date, offset)).find(|bill| bill.debit > date)
    }
}

/// A credit card whose bills can be foreseen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LinkedCard {
    /// Index into `Analysis::accounts`.
    pub card: u32,
    /// The account its bills are paid from, likewise.
    pub payer: u32,
    pub cycle: BillCycle,
    pub name: String,
}

impl LinkedCard {
    /// The cards of `database` with all that takes; `index_of` gives an
    /// account's index.
    pub(super) fn all(database: &Database, index_of: impl Fn(u64) -> Option<u32>) -> Vec<LinkedCard> {
        let linked = |account: &crate::Account| {
            let payment = account.card_payment().filter(|payment| payment.repayment == Repayment::InFull)?;
            let (statement_day, debit_day) = payment.days()?;
            let payer = database.reference_account(account.id).filter(|payer| {
                payer.account_type == AccountType::Checking && payer.currency() == account.currency()
            })?;
            Some(LinkedCard {
                card: index_of(account.id)?,
                payer: index_of(payer.id)?,
                cycle: BillCycle { statement_day, debit_day },
                name: account.name.clone(),
            })
        };
        database.accounts().filter_map(linked).collect()
    }
}

/// A bill to come. Its amount is above zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CardBill {
    pub statement: Date,
    pub debit: Date,
    /// Minor units: what is on it already…
    pub so_far: i128,
    /// … and what the card usually spends until the statement day.
    pub until_then: i128,
}

impl CardBill {
    pub(super) fn amount(&self) -> i128 {
        self.so_far + self.until_then
    }
}

/// A card whose bills count, instead of its balance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BilledCard {
    /// Indexes into `Analysis::accounts`: the card, and the account it is at
    /// its bank.
    pub card: u32,
    pub bank: u32,
    pub payer: u32,
    pub name: String,
    pub bills: Vec<CardBill>,
    /// What is bought after the first day is debited on the second one, after
    /// the forecast's end.
    pub later: Option<(Date, Date)>,
    /// The recurring payments that are its bills, as indexes into
    /// `Analysis::recurring`.
    pub series: HashSet<usize>,
}

/// Money paid to a card, or to be paid to it.
#[derive(Debug, Clone, Copy)]
struct Paid {
    day: Date,
    /// Minor units, above zero.
    amount: i128,
    by: PaidBy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaidBy {
    /// An entry the bank shows.
    Entry,
    /// A standing order, whether it has run or will: it replaces the bill.
    StandingOrder,
    /// Another order that isn't booked yet.
    Order,
}

/// All that is paid to a card.
struct Payments {
    /// By day.
    all: Vec<Paid>,
    /// Those of them the card's balance doesn't have yet. Below zero are those
    /// it has already, but the account they are paid from doesn't show.
    to_come: Vec<Paid>,
}

impl Analysis {
    /// Foresees the bills paid from one of `accounts`: a card with any no
    /// longer counts among them.
    pub(super) fn foresee_card_bills(&self, accounts: &mut Accounts) {
        let bank_of = |account: u32| self.bank_accounts[account as usize];
        for linked in &self.linked_cards {
            // Of a card kept twice the copy its bank was asked for last.
            let rank = |linked: &LinkedCard| (self.last_read[linked.card as usize], linked.card);
            let newer = |other: &LinkedCard| bank_of(other.card) == bank_of(linked.card) && rank(other) > rank(linked);
            if self.linked_cards.iter().any(newer) {
                continue;
            }
            let counts = |account: &u32| {
                bank_of(*account) == bank_of(linked.payer) && self.counts(*account, accounts.currency, accounts)
            };
            let Some(payer) = (0..).take(self.accounts.len()).find(counts) else { continue };
            let bank = bank_of(linked.card);
            if let Some(bills) = self.bills_to_come(linked, payer, accounts) {
                let name = linked.name.clone();
                let later = linked.cycle.debited_after(accounts.filter.plan.next.end);
                let later = later.map(|bill| (bill.previous, bill.debit));
                let series = self.bill_series(bank, bank_of(payer));
                accounts.cards.push(BilledCard { card: linked.card, bank, payer, name, bills, later, series });
            }
        }
        for card in &accounts.cards {
            for (index, bank) in self.bank_accounts.iter().enumerate() {
                if *bank == card.bank {
                    accounts.spendable[index] = false;
                    accounts.among[index] = false;
                }
            }
        }
    }

    /// Whether `row` pays a bill of the card that is account `card` at its
    /// bank: a transfer to it, or a bill whose text can only mean it.
    pub(super) fn pays_card(&self, row: &Row, card: u32) -> bool {
        let is_card = |account: u32| self.bank_accounts[account as usize] == card;
        row.amount < 0
            && match row.counterpart {
                Counterpart::Account(account) => is_card(account),
                Counterpart::Other(_) => false,
                Counterpart::None | Counterpart::Unknown => {
                    self.bill_cards.get(row.bill as usize).is_some_and(|(cards, named)| {
                        *named && !cards.is_empty() && cards.iter().all(|&account| is_card(account))
                    })
                }
            }
    }

    /// The recurring payments from the account that is `payer` at its bank
    /// whose latest payment pays a bill of `card`.
    fn bill_series(&self, card: u32, payer: u32) -> HashSet<usize> {
        let bills = self.rows.iter().filter(|row| row.series != NONE && self.pays_card(row, card));
        let bills = bills.filter(|row| self.bank_accounts[row.account as usize] == payer);
        bills
            .filter(|row| {
                let series = &self.recurring[row.series as usize].series;
                series.transactions.last() == Some(&row.transaction)
            })
            .map(|row| row.series as usize)
            .collect()
    }

    /// The day up to which `account` is known: the last its bank was asked on,
    /// today for one kept by hand or from files.
    fn known_to(&self, account: u32) -> Date {
        self.last_read[account as usize].map_or(self.today, |read| date_of(read).min(self.today))
    }

    /// The bills of `linked` debited from the account `payer` up to the end of
    /// the next period; `None` if none was paid lately and none is to come.
    fn bills_to_come(&self, linked: &LinkedCard, payer: u32, accounts: &Accounts) -> Option<Vec<CardBill>> {
        let card = linked.card as usize;
        let info = self.account_info[card].filter(|info| info.balance.currency() == accounts.currency)?;
        let today = self.today;
        let plan = accounts.filter.plan;
        let end = plan.next.end;
        let payments = self.payments_to_card(linked.card, payer, accounts);
        let known_to = self.known_to(linked.card);
        let rates = self.card_rates(linked.card, plan);
        let usual = |days: i64| rates.as_ref().map_or(0, |rates| rates.spent(days.max(0)).1);
        // What is owed is a balance below zero.
        let pending_by = |day: Date| {
            let pending = self.card_rows(linked.card, accounts).filter(move |row| row.pending && row.booked <= day);
            pending.map(|row| -i128::from(row.amount)).sum::<i128>()
        };
        let now = -i128::from(info.balance.minor());
        // Where nothing says what the balance was, it is what the entries
        // since leave: a card's first bill has all it owed before them.
        let owed_after = |day: Date| {
            let known = self.traces[card].as_ref().and_then(|trace| trace.at_end_of(day));
            known.map_or_else(
                || {
                    let since = self.card_rows(linked.card, accounts).filter(|row| !row.pending && row.booked > day);
                    now + since.map(|row| i128::from(row.amount)).sum::<i128>()
                },
                |balance| -balance,
            )
        };
        let mut bills = Vec::new();
        let mut any_paid = false;
        // The part of what is owed that earlier bills will have paid.
        let (mut billed, mut billed_usual) = (0, 0);
        // Payments up to this day were for earlier bills.
        let mut used = Date::MIN;
        let from = today.add_days(-WAIT_DAYS - EARLIER_DAYS);
        for days in linked.cycle.debited(from, end) {
            let before = |date: Date| payments.to_come.iter().filter(move |paid| paid.day <= date);
            let to_come: i128 = before(days.statement).map(|paid| paid.amount).sum();
            let silent = !self.books_payments[card] && self.account_earliest[card].is_some_and(|e| e <= days.previous);
            let (owed, estimate) = if silent {
                let bought = self.bought(linked.card, days.previous, days.statement, accounts);
                (bought, usual(known_to.max(days.previous).days_until(days.statement)))
            } else {
                let booked = if days.statement >= known_to { now } else { owed_after(days.statement) };
                let owed = booked + pending_by(days.statement) - to_come - billed;
                (owed, usual(known_to.days_until(days.statement)) - billed_usual)
            };

            let since = used.max(days.statement);
            let until = days.debit.add_days(WAIT_DAYS);
            let for_it = payments.all.iter().filter(|paid| {
                let last = if paid.by == PaidBy::StandingOrder { until.max(days.next) } else { until };
                paid.day > since && paid.day <= last
            });
            let mut left = owed + estimate;
            let mut paid_on = None;
            for paid in for_it {
                let is_bill = match paid.by {
                    PaidBy::StandingOrder => true,
                    PaidBy::Entry => paid.day >= days.earliest && paid.amount * 2 >= left,
                    PaidBy::Order => false,
                };
                left -= paid.amount;
                paid_on = Some(paid.day).filter(|_| is_bill || left <= 0);
                if is_bill {
                    break;
                }
            }
            if let Some(day) = paid_on {
                any_paid = true;
                used = day;
                continue;
            }
            // A credit isn't debited; it stays for the next bill.
            if left <= 0 || until < today {
                continue;
            }
            billed += left - estimate;
            billed_usual += estimate;
            let so_far = (left - estimate).clamp(0, left);
            bills.push(CardBill { statement: days.statement, debit: days.debit, so_far, until_then: left - so_far });
        }
        (any_paid || !bills.is_empty()).then_some(bills)
    }

    /// The entries of `card` in the currency of `accounts`.
    fn card_rows<'a>(&'a self, card: u32, accounts: &Accounts) -> impl Iterator<Item = &'a Row> + 'a {
        let currency = accounts.currency;
        self.rows.iter().filter(move |row| row.account == card && row.currency == currency)
    }

    /// What was bought with `card` after `from`, up to `to`, less refunds.
    fn bought(&self, card: u32, from: Date, to: Date, accounts: &Accounts) -> i128 {
        self.card_rows(card, accounts)
            .filter(|row| row.booked > from && row.booked <= to && !self.is_card_payment(row))
            .map(|row| -i128::from(row.amount))
            .sum()
    }

    /// What `card` spends per day, over its complete periods of `plan`.
    fn card_rates(&self, card: u32, plan: &ScopePlan) -> Option<EverydayRates> {
        let mut filter = self.filter(ReportScope::Account(self.accounts[card as usize]));
        filter.plan = plan;
        let currency = self.account_info[card as usize]?.balance.currency();
        let spent = |period: &Period| -> i128 {
            let rows = self.rows_between(period.start, period.end).iter();
            rows.filter(|row| row.account == card && row.currency == currency && !self.is_card_payment(row))
                .map(|row| -i128::from(row.amount))
                .sum::<i128>()
                .max(0)
        };
        let index = plan.periods.len().saturating_sub(1);
        let days = self.today.days_until(plan.next.end).max(1);
        EverydayRates::over(&filter.complete_before(index), days, spent)
    }

    /// What was paid to `card`, from `payer` or as the card shows it, and what
    /// was ordered from `payer` to be paid to it.
    fn payments_to_card(&self, card: u32, payer: u32, accounts: &Accounts) -> Payments {
        let bank = self.bank_accounts[card as usize];
        let from_payer = self
            .rows
            .iter()
            .filter(|row| row.account == payer && row.currency == accounts.currency && self.pays_card(row, bank))
            .map(|row| {
                let ordered = self.planned.regular.contains(&row.transaction);
                let by = if ordered { PaidBy::StandingOrder } else { PaidBy::Entry };
                Paid { day: row.booked, amount: -i128::from(row.amount), by }
            });
        let mut all: Vec<Paid> = from_payer.collect();
        // Those the card doesn't show, by which its balance is too low yet.
        let mut to_come = all.clone();
        let mut not_debited = Vec::new();
        for row in self.card_rows(card, accounts).filter(|row| self.is_card_payment(row)) {
            let shown = Paid { day: row.booked, amount: i128::from(row.amount), by: PaidBy::Entry };
            let same =
                |paid: &Paid| paid.amount == shown.amount && paid.day.days_until(shown.day).abs() <= PAIR_WINDOW_DAYS;
            if let Some(position) = to_come.iter().position(same) {
                to_come.remove(position);
            } else if self.known_to(payer) >= shown.day.add_days(PAIR_WINDOW_DAYS) {
                // Paid from elsewhere.
                all.push(shown);
            } else {
                not_debited.push(Paid { amount: -shown.amount, ..shown });
            }
        }
        // An older one the card never showed won't come any more.
        let recent = self.known_to(card).add_days(-WAIT_DAYS);
        to_come.retain(|paid| paid.day >= recent);
        to_come.extend(not_debited);
        for planned in &self.planned.payments {
            let to_card = planned.counterpart.account();
            if planned.account == payer
                && planned.currency == accounts.currency
                && self.bank_accounts.get(to_card as usize) == Some(&bank)
            {
                let by = match planned.source {
                    PlannedSource::StandingOrder { .. } => PaidBy::StandingOrder,
                    PlannedSource::ScheduledTransfer | PlannedSource::Order(_) => PaidBy::Order,
                };
                let ordered = Paid { day: planned.date, amount: -i128::from(planned.amount), by };
                all.push(ordered);
                to_come.push(ordered);
            }
        }
        all.sort_by_key(|paid| paid.day);
        Payments { all, to_come }
    }
}

#[cfg(test)]
mod tests;
