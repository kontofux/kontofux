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
// - What was paid to the card since the statement day lowers the bill, and so
//   does what is ordered to be paid to it up to the debit. A payment is the
//   bill itself, though the amount differs, if it is at least half of what is
//   left to pay and booked or pending from the debit day on (or from the banking
//   day before it), or a standing order of any day up to the next statement.
//   What isn't paid then is on the next bill, and so is a bill that isn't
//   booked though its account was read `WAIT_DAYS` after its day.
// - Accounts are read at different times, and book on different days. What the
//   card owes is known up to the day it was read; a payment counts from the day
//   the card shows it, one only its account shows counts there already, and one
//   only the card shows is still expected on the account it is paid from until
//   that would show it.
// - A bill whose debit came back is owed again: from the day its money is back
//   on the account it is on the card like a purchase, and so on the next bill
//   made up. Nobody knows when the bank tries again, but a card that shows the
//   return has it in its balance from then on; so each card counts it once, in
//   the same bill. What was only ordered to be returned changes nothing yet.
// - The bills found among the account's past payments (`Analysis::pays_card`)
//   are neither recurring payments nor everyday spending then, and the card's
//   own balance isn't money at hand: its bills count instead. A card without
//   any bill, paid or foreseen, counts with its balance as every other.

use std::collections::{HashMap, HashSet};

use super::aggregate::money;
use super::analysis::{Analysis, Counterpart, Row, ScopePlan, NONE};
use super::forecast::{Accounts, EverydayRates};
use super::periods::Period;
use super::planned::PlannedSource;
use super::recurring::about_the_amount;
use super::salary::{add_months, banking_day_on_or_after, banking_day_on_or_before, month_day};
use super::scope::ReportScope;
use super::transfers::PAIR_WINDOW_DAYS;
use crate::payments::may_give_back;
use crate::{AccountType, CardPayment, Database, Date, Money, MoneyError, Repayment};

/// So long after its day a bill that isn't booked is still expected.
const WAIT_DAYS: i64 = 10;
/// A payment so long before the debit day may be the bill.
const EARLY_DAYS: i64 = 1;
/// Bills debited so long before the ones waited for are looked at, too: a
/// payment to one of them is no payment to a later one.
const EARLIER_DAYS: i64 = 62;
/// The next bill of a card is debited within so many days, whatever its days.
const PREVIEW_DAYS: i64 = 70;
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
    /// That of a card paid like this, if its bills can be foreseen.
    fn of(payment: CardPayment) -> Option<BillCycle> {
        let (statement_day, debit_day) = payment.days().filter(|_| payment.repayment == Repayment::InFull)?;
        Some(BillCycle { statement_day, debit_day })
    }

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

/// What is known of a credit card's bills if it is paid in a certain way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardBillPreview {
    /// The analysis doesn't have the accounts, or the card not as one, yet.
    NotKnown,
    /// Its bills can't be foreseen then.
    Impossible,
    /// The day and amount (above zero) of the next debit, `None` if none is
    /// expected, and whether earlier ones are there.
    Bills { next: Option<(Date, Money)>, earlier: EarlierBills },
}

/// The past bills of a credit card on the account it is paid from: what isn't
/// recognised counts beside those foreseen, as everyday spending or a recurring
/// payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlierBills {
    /// Some were found, or there can't be any yet.
    Found,
    /// None was found, but there are some that may be another card's.
    Unclear,
    /// None was found, though there should be one.
    Missing,
}

/// What a booking gave back of a card's bill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReturnedBill {
    /// Index of the bill in `Analysis::rows`.
    pub bill: usize,
    /// The day the money came back.
    pub day: Date,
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
            let cycle = BillCycle::of(account.card_payment()?)?;
            let payer = database.reference_account(account.id).filter(|payer| {
                payer.account_type == AccountType::Checking && payer.currency() == account.currency()
            })?;
            Some(LinkedCard {
                card: index_of(account.id)?,
                payer: index_of(payer.id)?,
                cycle,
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
    /// Its day on the account it is paid from.
    day: Date,
    /// Its day on the card, if that shows it.
    on_card: Option<Date>,
    /// Minor units, above zero.
    amount: i128,
    /// An entry shows it; else it is only ordered.
    booked: bool,
    /// By a standing order.
    standing: bool,
}

/// All that is paid to a card.
struct Payments {
    /// By day.
    all: Vec<Paid>,
    /// Those of them the card's balance doesn't have yet. Below zero are those
    /// it has already, but the account they are paid from doesn't show.
    to_come: Vec<Paid>,
    /// What came back of them: the day and the amount, above zero.
    returned: Vec<(Date, i128)>,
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
            if let Some(bills) = self.bills_to_come(linked, payer, accounts, accounts.filter.plan.next.end) {
                let name = linked.name.clone();
                let later = linked.cycle.debited_after(accounts.filter.plan.next.end);
                let later = later.map(|bill| (bill.previous, bill.debit));
                let series = self.bill_series(bank, bank_of(payer), accounts);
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
    pub(super) fn pays_card(&self, row: &Row, card: u32, accounts: &Accounts) -> bool {
        let is_card = |account: u32| self.bank_accounts[account as usize] == card;
        row.amount < 0
            && match row.counterpart {
                Counterpart::Account(account) => is_card(account),
                Counterpart::Other(_) => false,
                Counterpart::None | Counterpart::Unknown => {
                    self.bill_cards.get(row.bill as usize).is_some_and(|(cards, named)| {
                        *named && !cards.is_empty() && cards.iter().all(|&account| is_card(account))
                    }) || accounts.shared_bills.get(&row.transaction) == Some(&card)
                }
            }
    }

    /// Which card each bill pays whose text could mean several: one with a bill
    /// of about that day, first one of about the amount of its purchases, then
    /// the nearest in time and in amount. If a card it could mean isn't foreseen,
    /// only one of about the amount. Each of a card's bills is paid once.
    pub(super) fn share_bills(&self, linked_cards: &[LinkedCard]) -> HashMap<u64, u32> {
        let bank_of = |account: u32| self.bank_accounts[account as usize];
        let mut fitting = Vec::new();
        for row in self.rows.iter().filter(|row| row.amount < 0 && row.bill != NONE) {
            if !matches!(row.counterpart, Counterpart::None | Counterpart::Unknown) {
                continue;
            }
            let (cards, named) = &self.bill_cards[row.bill as usize];
            let linked = |card: u32| {
                let of_card = |linked: &&LinkedCard| {
                    bank_of(linked.card) == bank_of(card) && bank_of(linked.payer) == bank_of(row.account)
                };
                linked_cards.iter().find(of_card)
            };
            let possible: Vec<&LinkedCard> = cards.iter().filter_map(|&card| linked(card)).collect();
            if *named && cards.len() < 2 {
                continue;
            }
            let all_foreseen = possible.len() == cards.len();
            for linked in possible {
                for days in linked.cycle.debited(row.booked.add_days(-WAIT_DAYS), row.booked.add_days(WAIT_DAYS)) {
                    if row.booked < days.earliest || row.booked > days.debit.add_days(WAIT_DAYS) {
                        continue;
                    }
                    let since = self.rows_between(days.previous.add_days(1), days.statement).iter();
                    let of_card = since.filter(|one| one.account == linked.card && one.currency == row.currency);
                    let bought = of_card.filter(|row| !self.is_card_payment(row));
                    let bought: i128 = bought.map(|row| -i128::from(row.amount)).sum();
                    let apart = (bought + i128::from(row.amount)).abs();
                    let late = days.debit.days_until(row.booked).abs();
                    let other = bought <= 0 || !about_the_amount(apart, bought, row.currency);
                    if all_foreseen || !other {
                        fitting.push((other, late, apart, row.transaction, bank_of(linked.card), days.statement));
                    }
                }
            }
        }
        fitting.sort_unstable();
        let mut paid = HashMap::new();
        let mut used = HashSet::new();
        for (_, _, _, transaction, card, statement) in fitting {
            if !paid.contains_key(&transaction) && used.insert((card, statement)) {
                paid.insert(transaction, card);
            }
        }
        paid
    }

    /// The recurring payments from the account that is `payer` at its bank
    /// whose latest payment pays a bill of `card`.
    fn bill_series(&self, card: u32, payer: u32, accounts: &Accounts) -> HashSet<usize> {
        let bills = self.rows.iter().filter(|row| row.series != NONE && self.pays_card(row, card, accounts));
        let bills = bills.filter(|row| self.bank_accounts[row.account as usize] == payer);
        bills
            .filter(|row| {
                let series = &self.recurring[row.series as usize].series;
                series.transactions.last() == Some(&row.transaction)
            })
            .map(|row| row.series as usize)
            .collect()
    }

    /// What the bills of the account `card` are like if they are paid from the
    /// account `payer` as `payment` says, whatever is stored.
    pub fn card_bill_preview(
        &self,
        card: u64,
        payer: u64,
        payment: CardPayment,
    ) -> Result<CardBillPreview, MoneyError> {
        let info_of = |id: u64| {
            let index = self.accounts.iter().position(|account| *account == id)?;
            Some((u32::try_from(index).ok()?, self.account_info[index]?))
        };
        let (Some((card, info)), Some((from, paying))) = (info_of(card), info_of(payer)) else {
            return Ok(CardBillPreview::NotKnown);
        };
        if info.account_type != AccountType::CreditCard {
            return Ok(CardBillPreview::NotKnown);
        }
        let currency = info.balance.currency();
        let foreseen = paying.account_type == AccountType::Checking && paying.balance.currency() == currency;
        let (Some(cycle), true) = (BillCycle::of(payment), foreseen) else { return Ok(CardBillPreview::Impossible) };
        let Some(mut accounts) = self.forecast_accounts(ReportScope::Account(payer)) else {
            return Ok(CardBillPreview::Impossible);
        };

        // Which bills are this card's depends on what is known of the others.
        let mut cards: Vec<LinkedCard> = self.linked_cards.iter().filter(|other| other.card != card).cloned().collect();
        cards.push(LinkedCard { card, payer: from, cycle, name: String::new() });
        let linked = &cards[cards.len() - 1];
        let shared_bills = self.share_bills(&cards);
        accounts.shared_bills = &shared_bills;
        accounts.currency = currency;
        let end = self.today.add_days(PREVIEW_DAYS);
        let bills = self.bills_to_come(linked, from, &accounts, end).unwrap_or_default();
        let next = bills.first().map(|bill| money(bill.amount(), currency).map(|amount| (bill.debit, amount)));
        Ok(CardBillPreview::Bills { next: next.transpose()?, earlier: self.earlier_bills(linked, &accounts) })
    }

    /// Whether the account of `linked` shows any of its bills. There should be
    /// one if something was bought for a bill both accounts were known for.
    fn earlier_bills(&self, linked: &LinkedCard, accounts: &Accounts) -> EarlierBills {
        if self.paid_by(linked.payer, linked.card, accounts).next().is_some() {
            return EarlierBills::Found;
        }
        let earliest = |account: u32| self.account_earliest[account as usize];
        let (Some(card), Some(payer)) = (earliest(linked.card), earliest(linked.payer)) else {
            return EarlierBills::Found;
        };
        let to = self.known_to[linked.payer as usize].add_days(-WAIT_DAYS);
        let shown = self.shown_payments(linked.card, linked.payer, accounts);
        let should_be_there = linked.cycle.debited(to.add_days(-EARLIER_DAYS), to).any(|days| {
            card.max(payer) <= days.previous
                && self.bought(linked.card, days.previous, days.statement, accounts, &shown) > 0
        });
        let may_be_its = |row: &Row| {
            let of_payer = row.account == linked.payer && !accounts.shared_bills.contains_key(&row.transaction);
            let cards = self.bill_cards.get(row.bill as usize).filter(|_| of_payer);
            cards.is_some_and(|(cards, _)| cards.len() > 1 && cards.contains(&linked.card))
        };
        match should_be_there {
            false => EarlierBills::Found,
            true if self.rows.iter().any(may_be_its) => EarlierBills::Unclear,
            true => EarlierBills::Missing,
        }
    }

    /// The bills of `linked` debited from the account `payer` up to `end`;
    /// `None` if none was paid lately and none is to come.
    fn bills_to_come(&self, linked: &LinkedCard, payer: u32, accounts: &Accounts, end: Date) -> Option<Vec<CardBill>> {
        let card = linked.card as usize;
        let info = self.account_info[card].filter(|info| info.balance.currency() == accounts.currency)?;
        let plan = accounts.filter.plan;
        let shown = self.shown_payments(linked.card, payer, accounts);
        let shows = self.shows_payments(linked.card, payer, accounts);
        let payments = self.payments_to_card(linked.card, payer, accounts, &shown);
        let known_to = self.known_to[card];
        let rates = self.card_rates(linked.card, plan, &shown);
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
        let from = self.today.add_days(-WAIT_DAYS - EARLIER_DAYS);
        for days in linked.cycle.debited(from, end) {
            let silent = !shows && self.account_earliest[card].is_some_and(|earliest| earliest <= days.previous);
            let (owed, estimate) = if silent {
                let bought = self.bought(linked.card, days.previous, days.statement, accounts, &shown);
                // Paid again if the same was paid since, but not by the bill
                // before this one.
                let again = |back: &&(Date, i128)| {
                    !payments.all.iter().any(|paid| {
                        let since = paid.day >= back.0 && paid.day <= days.statement && paid.day != used;
                        since && paid.booked && paid.amount == back.1
                    })
                };
                let back = payments.returned.iter().filter(|(day, _)| *day > days.previous && *day <= days.statement);
                let bought = bought + back.filter(again).map(|(_, amount)| amount).sum::<i128>();
                (bought, usual(known_to.max(days.previous).days_until(days.statement)))
            } else {
                let booked = if days.statement >= known_to { now } else { owed_after(days.statement) };
                let before = payments.to_come.iter().filter(|paid| paid.day <= days.statement);
                let to_come: i128 = before.map(|paid| paid.amount).sum();
                let owed = booked + pending_by(days.statement) - to_come - billed;
                (owed, usual(known_to.days_until(days.statement)) - billed_usual)
            };

            let until = days.debit.add_days(WAIT_DAYS);
            let since = used.max(days.statement);
            let mut left = owed + estimate;
            if !silent {
                // One for an earlier bill, or from before the statement day,
                // that the card shows only after it is still owed that day.
                let later = payments.all.iter().filter(|paid| {
                    paid.day <= since && paid.on_card.unwrap_or(paid.day) > days.statement && paid.day <= until
                });
                left -= later.map(|paid| paid.amount).sum::<i128>();
            }
            let mut paid_on = None;
            // One the card showed first, up to the statement day, isn't owed.
            let open = |paid: &&Paid| silent || paid.on_card.is_none_or(|day| day > days.statement);
            for paid in payments.all.iter().filter(|paid| paid.day > since).filter(open) {
                let last = if paid.standing { until.max(days.next) } else { until };
                let is_bill = paid.day <= last
                    && paid.amount * 2 >= left
                    && (paid.standing || (paid.booked && paid.day >= days.earliest));
                // What is only ordered doesn't stop a debit before its day.
                let lowers = paid.day <= if paid.booked { until } else { days.debit };
                if !is_bill && !lowers {
                    continue;
                }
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
            // A credit isn't debited; it stays for the next bill. A bill can't
            // be missing on an account that wasn't read since.
            if left <= 0 || until < self.known_to[payer as usize] {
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

    /// What was bought with `card` after `from`, up to `to`, less refunds, but
    /// not `payments`.
    fn bought(&self, card: u32, from: Date, to: Date, accounts: &Accounts, payments: &HashSet<u64>) -> i128 {
        self.card_rows(card, accounts)
            .filter(|row| row.booked > from && row.booked <= to && !payments.contains(&row.transaction))
            .map(|row| -i128::from(row.amount))
            .sum()
    }

    /// What `card` spends per day, over its complete periods of `plan`, without
    /// `payments` to it.
    fn card_rates(&self, card: u32, plan: &ScopePlan, payments: &HashSet<u64>) -> Option<EverydayRates> {
        let mut filter = self.filter(ReportScope::Account(self.accounts[card as usize]));
        filter.plan = plan;
        let currency = self.account_info[card as usize]?.balance.currency();
        let spent = |period: &Period| -> i128 {
            let rows = self.rows_between(period.start, period.end).iter();
            rows.filter(|row| row.account == card && row.currency == currency && !payments.contains(&row.transaction))
                .map(|row| -i128::from(row.amount))
                .sum::<i128>()
                .max(0)
        };
        let index = plan.periods.len().saturating_sub(1);
        let days = self.today.days_until(plan.next.end).max(1);
        EverydayRates::over(&filter.complete_before(index), days, spent)
    }

    /// The entries of `payer` that pay `card`.
    fn paid_by<'a>(&'a self, payer: u32, card: u32, accounts: &'a Accounts) -> impl Iterator<Item = &'a Row> + 'a {
        let bank = self.bank_accounts[card as usize];
        let of_payer = self.rows.iter().filter(move |row| row.account == payer && row.currency == accounts.currency);
        of_payer.filter(move |row| self.pays_card(row, bank, accounts))
    }

    /// Which bookings gave back which card's bill. If several bills fit, it is
    /// the last one before; each comes back once.
    pub(super) fn find_returned_bills(&self, database: &Database) -> HashMap<u64, ReturnedBill> {
        let of_card = |row: &Row| match row.counterpart {
            Counterpart::Account(account) => {
                self.account_info[account as usize].is_some_and(|info| info.account_type == AccountType::CreditCard)
            }
            _ => row.bill != NONE,
        };
        let bills = self.rows.iter().enumerate().filter(|(_, row)| row.amount < 0 && !row.pending && of_card(row));
        let bills: HashMap<u64, usize> = bills.map(|(index, row)| (row.transaction, index)).collect();
        let transactions = || database.transactions.iter();
        let mut paid: Vec<_> = transactions().filter_map(|tx| Some((tx, *bills.get(&tx.id)?))).collect();
        paid.sort_by_key(|(tx, _)| std::cmp::Reverse((tx.booking_date, tx.id)));
        let mut credits: Vec<_> =
            transactions().filter(|tx| tx.amount.minor() > 0 && tx.is_return_or_reversal()).collect();
        credits.sort_by_key(|tx| (tx.booking_date, tx.id));
        let mut returned = HashMap::new();
        for credit in credits {
            if let Some(index) = paid.iter().position(|(debit, _)| may_give_back(credit, debit)) {
                let (_, bill) = paid.remove(index);
                returned.insert(credit.id, ReturnedBill { bill, day: credit.booking_date });
            }
        }
        returned
    }

    /// The payments from `payer` to `card` that came back, and on which day.
    fn returned_to(&self, payer: u32, card: u32, accounts: &Accounts) -> Vec<(&Row, Date)> {
        let bank = self.bank_accounts[card as usize];
        let returned = self.returned_bills.values().map(|back| (&self.rows[back.bill], back.day));
        returned
            .filter(|(row, _)| row.account == payer && row.currency == accounts.currency)
            .filter(|(row, _)| self.pays_card(row, bank, accounts))
            .collect()
    }

    /// The entries of `card` that are payments to it: known as such, or of the
    /// amount and about the day of one from `payer`, whatever their text; and
    /// those that took one back.
    fn shown_payments(&self, card: u32, payer: u32, accounts: &Accounts) -> HashSet<u64> {
        let from_payer: Vec<&Row> = self.paid_by(payer, card, accounts).collect();
        let returned = self.returned_to(payer, card, accounts);
        let is_payment = |row: &&Row| {
            row.amount > 0 && (self.is_card_payment(row) || from_payer.iter().any(|paid| is_same_payment(paid, row)))
                || returned.iter().any(|(paid, day)| takes_back(row, paid, *day))
        };
        self.card_rows(card, accounts).filter(is_payment).map(|row| row.transaction).collect()
    }

    /// Whether `card` shows what is paid to it: at least half of the payments
    /// from `payer` it could show. A single one may be a refund that happens to
    /// have the amount of a bill, also where the two were taken for a transfer.
    /// Without any from `payer`, whether it has one known as such.
    fn shows_payments(&self, card: u32, payer: u32, accounts: &Accounts) -> bool {
        let first = self.account_earliest[card as usize].unwrap_or(self.today);
        let last = self.known_to[card as usize].add_days(-PAIR_WINDOW_DAYS);
        let expected = self.paid_by(payer, card, accounts).filter(|paid| (first..=last).contains(&paid.booked));
        let (mut shown, mut all) = (0, 0);
        for paid in expected {
            all += 1;
            shown += usize::from(self.card_rows(card, accounts).any(|row| is_same_payment(paid, row)));
        }
        if all == 0 {
            self.books_payments[card as usize]
        } else {
            shown * 2 >= all
        }
    }

    /// What was paid to `card`, from `payer` or as the card shows it (`shown`),
    /// and what was ordered from `payer` to be paid to it.
    fn payments_to_card(&self, card: u32, payer: u32, accounts: &Accounts, shown: &HashSet<u64>) -> Payments {
        let bank = self.bank_accounts[card as usize];
        let from_payer = self.paid_by(payer, card, accounts).map(|row| Paid {
            day: row.booked,
            on_card: None,
            amount: -i128::from(row.amount),
            booked: true,
            standing: self.planned.regular.contains(&row.transaction),
        });
        let mut all: Vec<Paid> = from_payer.collect();
        let mut not_debited = Vec::new();
        for row in self.card_rows(card, accounts).filter(|row| row.amount > 0 && shown.contains(&row.transaction)) {
            let (day, amount) = (row.booked, i128::from(row.amount));
            let same = |paid: &&mut Paid| {
                paid.on_card.is_none() && paid.amount == amount && paid.day.days_until(day).abs() <= PAIR_WINDOW_DAYS
            };
            let on_card = Paid { day, on_card: Some(day), amount, booked: true, standing: false };
            if let Some(paid) = all.iter_mut().find(same) {
                paid.on_card = Some(day);
            } else if self.known_to[payer as usize] >= day.add_days(PAIR_WINDOW_DAYS) {
                // Paid from elsewhere.
                all.push(on_card);
            } else {
                not_debited.push(Paid { amount: -amount, ..on_card });
            }
        }
        // Those the card doesn't show, by which its balance is too low yet. An
        // older one it never showed won't come any more.
        let recent = self.known_to[card as usize].add_days(-WAIT_DAYS);
        let mut to_come: Vec<Paid> =
            all.iter().filter(|paid| paid.on_card.is_none() && paid.day >= recent).copied().collect();
        to_come.extend(not_debited);
        // Nor does it show yet that one came back.
        let returned = self.returned_to(payer, card, accounts);
        for (row, day) in returned.iter().filter(|(_, day)| *day >= recent) {
            let amount = -i128::from(row.amount);
            let known = all.iter().any(|paid| {
                paid.day == row.booked && paid.amount == amount && (paid.on_card.is_some() || paid.day >= recent)
            });
            if known && !self.card_rows(card, accounts).any(|one| takes_back(one, row, *day)) {
                to_come.push(Paid { day: *day, on_card: None, amount: -amount, booked: true, standing: false });
            }
        }
        let returned = returned.into_iter().map(|(row, day)| (day, -i128::from(row.amount))).collect();
        for planned in &self.planned.payments {
            let to_card = planned.counterpart.account();
            if planned.account == payer
                && planned.currency == accounts.currency
                && self.bank_accounts.get(to_card as usize) == Some(&bank)
            {
                let ordered = Paid {
                    day: planned.date,
                    on_card: None,
                    amount: -i128::from(planned.amount),
                    booked: false,
                    standing: matches!(planned.source, PlannedSource::StandingOrder { .. }),
                };
                all.push(ordered);
                to_come.push(ordered);
            }
        }
        all.sort_by_key(|paid| paid.day);
        Payments { all, to_come, returned }
    }
}

/// Whether `row` on a card takes back the payment `paid`, whose money its
/// account had again on `day`.
fn takes_back(row: &Row, paid: &Row, day: Date) -> bool {
    row.amount == paid.amount && day.days_until(row.booked).abs() <= PAIR_WINDOW_DAYS
}

/// Whether `row` on a card can be the payment `paid` of its account.
fn is_same_payment(paid: &Row, row: &Row) -> bool {
    row.amount > 0
        && i128::from(paid.amount) == -i128::from(row.amount)
        && paid.booked.days_until(row.booked).abs() <= PAIR_WINDOW_DAYS
}

#[cfg(test)]
mod tests;
