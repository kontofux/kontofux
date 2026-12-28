/* payments/returned.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Returning direct debits ([`PaymentOrderKind::DirectDebitReturn`]): the
//! order made from the debit the bank listed, which booking is the debit's,
//! and that no debit is returned twice.
//!
//! A return is sent once. While one is on its way, accepted, or its outcome
//! unknown, the same debit isn't returned again
//! ([`Database::earlier_return`], checked once more when an order is stored).
//! What shows that one of unknown outcome was carried out is the bank's list,
//! which says so of the debit ([`Database::confirm_listed_returns`]), or the
//! money coming back ([`Database::reconcile_payment_orders`]). That the list
//! doesn't say so proves nothing: the bank may only be slow.

use super::{date_of, PaymentOrder};
use crate::database::Database;
use crate::model::{
    Date, HeldPayment, PaymentOrderEvent, PaymentOrderKind, PaymentOrderState, ReturnedDebit, Timestamp,
};
use crate::{sepa, Transaction};
use kontofux_model::extras::keys;
use kontofux_model::{BankExtras, DebitDetails, Money, NotReturnable, ReturnReason, ReturnableDebit};

/// The business transaction code of a booked SEPA direct debit.
const DEBIT_CODE: &str = "105";
/// That of one under the rules for companies.
const COMPANY_DEBIT_CODE: &str = "104";

/// A reference that says something: not empty, not the word for none.
fn told(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty() && !text.eq_ignore_ascii_case(sepa::NOT_PROVIDED))
}

/// How two texts of a debit are compared.
///
/// A bank may write the same reference with other blanks or in another case
/// from one list or booking to the next. Whatever makes a debit *possibly* the
/// same is therefore compared loosely: more is refused as returned already,
/// and more counts as another explanation of money coming back. What settles
/// an outcome must hold in the exact comparison as well: there a difference
/// only leaves the outcome unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compared {
    Loosely,
    Exactly,
}

impl Compared {
    fn same(self, one: &str, other: &str) -> bool {
        let plain = |text: &str| -> String {
            text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
        };
        one == other || self == Self::Loosely && plain(one) == plain(other)
    }

    /// Whether two texts don't contradict each other: the same, or one is
    /// unknown.
    fn agree(self, one: Option<&str>, other: Option<&str>) -> bool {
        told(one).zip(told(other)).is_none_or(|(one, other)| self.same(one, other))
    }

    /// Whether two texts are both known and the same.
    fn both(self, one: Option<&str>, other: Option<&str>) -> bool {
        told(one).zip(told(other)).is_some_and(|(one, other)| self.same(one, other))
    }
}

/// How many days after the day announced for it a debit may be booked.
const LATE_DAYS: i64 = 5;
/// How long a debit can come back at most, in days: 13 months.
const RETURNABLE_DAYS: i64 = 400;

/// What tells one direct debit from another.
struct DebitData<'a> {
    booked_on: Date,
    /// Positive.
    amount: Money,
    /// Normalized.
    creditor_iban: Option<String>,
    reference: Option<&'a str>,
    mandate: Option<&'a str>,
    creditor_id: Option<&'a str>,
}

impl<'a> DebitData<'a> {
    fn of_listed(debit: &'a ReturnableDebit) -> Self {
        Self {
            booked_on: debit.details.booked_on,
            amount: debit.payment.amount,
            creditor_iban: Some(sepa::normalize_iban(&debit.payment.payee_iban)),
            reference: debit.payment.end_to_end_reference.as_deref(),
            mandate: debit.details.mandate_reference.as_deref(),
            creditor_id: debit.details.creditor_id.as_deref(),
        }
    }

    fn of_order(order: &'a PaymentOrder, debit: &'a ReturnedDebit) -> Self {
        Self {
            booked_on: debit.booked_on,
            amount: order.amount,
            creditor_iban: Some(sepa::normalize_iban(&order.payee_iban)),
            reference: Some(&order.end_to_end_reference),
            mandate: debit.mandate_reference.as_deref(),
            creditor_id: debit.creditor_id.as_deref(),
        }
    }

    /// `None` for a transaction that took no money.
    fn of_booking(tx: &'a Transaction) -> Option<Self> {
        let amount = tx.amount.checked_neg().ok().filter(|amount| amount.minor() > 0)?;
        Some(Self { amount, ..Self::of_credit(tx) })
    }

    /// What a booking says of the debit whose money it gives back.
    fn of_credit(tx: &'a Transaction) -> Self {
        Self {
            booked_on: tx.booking_date,
            amount: tx.amount,
            creditor_iban: tx.counterparty_iban.as_deref().map(sepa::normalize_iban),
            reference: tx.end_to_end_reference.as_deref(),
            mandate: tx.mandate_reference.as_deref(),
            creditor_id: tx.creditor_id.as_deref(),
        }
    }

    /// Whether both may be about the same debit, whatever their days: the
    /// same amount, and nothing both name differs.
    fn agrees(&self, other: &DebitData<'_>, compared: Compared) -> bool {
        self.amount == other.amount
            && compared.agree(self.creditor_iban.as_deref(), other.creditor_iban.as_deref())
            && compared.agree(self.reference, other.reference)
            && compared.agree(self.mandate, other.mandate)
            && compared.agree(self.creditor_id, other.creditor_id)
    }

    /// Whether both may be the same debit.
    fn may_be(&self, other: &DebitData<'_>) -> bool {
        self.booked_on == other.booked_on && self.agrees(other, Compared::Loosely)
    }

    /// Whether both name the same creditor, reference or mandate.
    fn shares_a_name(&self, other: &DebitData<'_>) -> bool {
        let both = |one, other| Compared::Loosely.both(one, other);
        both(self.creditor_iban.as_deref(), other.creditor_iban.as_deref())
            || both(self.creditor_id, other.creditor_id)
            || both(self.reference, other.reference)
            || both(self.mandate, other.mandate)
    }
}

/// Whether `credit` is money the bank gives back that may be that of `debit`:
/// a booked return or reversal of its amount, not before it, that names nothing
/// else than it.
pub(crate) fn may_give_back(credit: &Transaction, debit: &Transaction) -> bool {
    credit.account_id == debit.account_id
        && credit.status.is_booked()
        && credit.is_return_or_reversal()
        && (debit.booking_date..=debit.booking_date.add_days(RETURNABLE_DAYS)).contains(&credit.booking_date)
        && DebitData::of_booking(debit)
            .is_some_and(|debit| debit.agrees(&DebitData::of_credit(credit), Compared::Loosely))
}

impl PaymentOrder {
    /// The return of `debit`, which the bank listed for `account_id`, for
    /// `reason`; `transaction` is the debit's booking, if known. Everything
    /// it says of the debit is what the bank listed. Validated, like an order
    /// [`PaymentOrder::validate_draft`] made.
    ///
    /// # Errors
    ///
    /// Why the debit can't be returned.
    pub fn for_returned_debit(
        account_id: u64,
        debit: &ReturnableDebit,
        reason: ReturnReason,
        transaction: Option<u64>,
        now: Timestamp,
    ) -> Result<PaymentOrder, NotReturnable> {
        debit.check_returnable()?;
        let ReturnableDebit { payment, details, .. } = debit.clone();
        let mut more = BankExtras::builder();
        more.put(keys::VALUE_DATE, details.value_date);
        Ok(PaymentOrder {
            id: 0,
            account_id,
            kind: PaymentOrderKind::DirectDebitReturn(ReturnedDebit {
                transaction,
                booked_on: details.booked_on,
                booked_time: details.booked_time,
                bank_id: details.bank_id,
                transaction_code: details.transaction_code,
                mandate_reference: details.mandate_reference,
                creditor_id: details.creditor_id,
                reason: Some(reason.code().to_owned()),
                details: more.build(),
            }),
            payee_name: payment.payee_name,
            payee_iban: payment.payee_iban,
            payee_bic: payment.payee_bic,
            amount: payment.amount,
            purpose: payment.purpose,
            end_to_end_reference: payment.end_to_end_reference.unwrap_or_default(),
            requested_execution_date: None,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            matched_transaction_id: None,
            created_at: now,
            history: vec![
                PaymentOrderEvent { at: now, state: PaymentOrderState::Draft },
                PaymentOrderEvent { at: now, state: PaymentOrderState::Validated },
            ],
            extras: BankExtras::default(),
        })
    }

    /// The direct debit the order returns, as the bank listed it, and why;
    /// `None` for any other order, and for one without a reason this version
    /// knows.
    pub fn debit_to_return(&self) -> Option<(HeldPayment, DebitDetails, ReturnReason)> {
        let PaymentOrderKind::DirectDebitReturn(debit) = &self.kind else { return None };
        let reason = ReturnReason::from_code(debit.reason.as_deref()?)?;
        let payment = HeldPayment {
            payee_name: self.payee_name.clone(),
            payee_iban: self.payee_iban.clone(),
            payee_bic: self.payee_bic.clone(),
            amount: self.amount,
            purpose: self.purpose.clone(),
            end_to_end_reference: Some(self.end_to_end_reference.clone()).filter(|reference| !reference.is_empty()),
        };
        let details = DebitDetails {
            booked_on: debit.booked_on,
            booked_time: debit.booked_time,
            bank_id: debit.bank_id.clone(),
            transaction_code: debit.transaction_code.clone(),
            mandate_reference: debit.mandate_reference.clone(),
            creditor_id: debit.creditor_id.clone(),
            value_date: debit.details.get(keys::VALUE_DATE),
        };
        Some((payment, details, reason))
    }

    /// The direct debit of a return the bank carried out or may have.
    fn standing_return(&self) -> Option<&ReturnedDebit> {
        let stands = matches!(
            self.state(),
            PaymentOrderState::Sending | PaymentOrderState::Unknown | PaymentOrderState::Accepted
        );
        match &self.kind {
            PaymentOrderKind::DirectDebitReturn(debit) if stands => Some(debit),
            _ => None,
        }
    }

    /// Whether the order, the return of `own`, may have returned the debit
    /// `other`: nothing they say of it differs. The bank's ids don't count
    /// here: some banks number each list anew, so another id proves no other
    /// debit, and the same id no same one. A debit only announced when it was
    /// returned, also for that very day, may be booked some days later.
    fn may_return(&self, own: &ReturnedDebit, other: &DebitData<'_>) -> bool {
        let announced = own.booked_on >= date_of(self.created_at);
        let apart = (other.booked_on.day_number() - own.booked_on.day_number()).abs();
        (apart == 0 || announced && apart <= LATE_DAYS)
            && DebitData::of_order(self, own).agrees(other, Compared::Loosely)
    }
}

impl Database {
    /// Whether the bank lets the user return direct debits of the account, by
    /// its last report. Never tried to see.
    pub fn offers_debit_returns(&self, account_id: u64) -> bool {
        let services = self.account_link(account_id).and_then(|link| link.services);
        services.is_some_and(|services| services.offers_debit_returns())
    }

    /// The return that stands in the way of returning the debit `other` of the
    /// account: the bank carried it out or may have, and it may have been of
    /// this debit. That it was of another with the same data can't be told,
    /// so it stands in the way of that, too: a debit not returned is the
    /// smaller harm than one returned twice. Of an account kept twice, each
    /// copy's returns count for both.
    fn standing_return_of(&self, account_id: u64, other: &DebitData<'_>) -> Option<&PaymentOrder> {
        let account = self.bank_account_of(account_id);
        self.payment_orders()
            .filter(|order| order.standing_return().is_some_and(|own| order.may_return(own, other)))
            .find(|order| self.bank_account_of(order.account_id) == account)
    }

    /// The return the user sent before that stands in the way of returning
    /// `debit`, one the bank listed for the account: of this debit, or of one
    /// with the same data.
    pub fn earlier_return(&self, account_id: u64, debit: &ReturnableDebit) -> Option<&PaymentOrder> {
        self.standing_return_of(account_id, &DebitData::of_listed(debit))
    }

    /// Whether `order` returns a direct debit another order returned, or may
    /// have ([`Self::earlier_return`]).
    pub fn is_returned_again(&self, order: &PaymentOrder) -> bool {
        let PaymentOrderKind::DirectDebitReturn(debit) = &order.kind else { return false };
        self.standing_return_of(order.account_id, &DebitData::of_order(order, debit)).is_some()
    }

    /// The return of the transaction's direct debit that the bank carried out
    /// or may have, if the user sent one from Kontofux, also from another
    /// copy of the account.
    pub fn return_of_booking(&self, transaction_id: u64) -> Option<&PaymentOrder> {
        let named = |order: &&PaymentOrder| {
            order.standing_return().is_some_and(|debit| debit.transaction == Some(transaction_id))
        };
        self.payment_orders().find(named).or_else(|| {
            let tx = self.transactions.iter().find(|tx| tx.id == transaction_id)?;
            self.standing_return_of(tx.account_id, &DebitData::of_booking(tx)?)
        })
    }

    /// Whether the transaction may be a direct debit its payer can return:
    /// what the bank's list says about it decides.
    pub fn is_returnable_debit(&self, transaction_id: u64) -> bool {
        self.transactions.iter().find(|tx| tx.id == transaction_id).is_some_and(|tx| {
            let code = tx.transaction_code.as_deref().map(str::trim).unwrap_or_default();
            tx.status.is_booked()
                && tx.amount.minor() < 0
                && !tx.is_return_or_reversal()
                && code != COMPANY_DEBIT_CODE
                && (code == DEBIT_CODE || told(tx.mandate_reference.as_deref()).is_some())
        })
    }

    /// The debit of the bank's list for the account that is the transaction:
    /// `None` unless exactly one fits, and fits no other booking
    /// ([`Self::booking_of_debit`]). The list may lack the right one.
    pub fn listed_debit_of<'a>(
        &self,
        transaction_id: u64,
        listed: &'a [ReturnableDebit],
    ) -> Option<&'a ReturnableDebit> {
        let tx = self.transactions.iter().find(|tx| tx.id == transaction_id)?;
        let booking = DebitData::of_booking(tx)?;
        let debit = only(listed.iter().filter(|debit| booking.may_be(&DebitData::of_listed(debit))))?;
        (self.booking_of_debit(tx.account_id, debit) == Some(transaction_id)).then_some(debit)
    }

    /// The booking of a listed debit of the account: `None` unless exactly
    /// one fits, and both name the same creditor, reference or mandate.
    pub fn booking_of_debit(&self, account_id: u64, debit: &ReturnableDebit) -> Option<u64> {
        let data = DebitData::of_listed(debit);
        let bookings = self.transactions.iter().filter(|tx| {
            tx.account_id == account_id
                && tx.status.is_booked()
                && DebitData::of_booking(tx).is_some_and(|booking| booking.may_be(&data))
        });
        let tx = only(bookings)?;
        let named = Compared::Loosely.both(Some(&tx.counterparty), Some(&debit.payment.payee_name));
        (named || DebitData::of_booking(tx)?.shares_a_name(&data)).then_some(tx.id)
    }

    /// Takes note of what `listed`, the bank's complete list for the account,
    /// says about the returns whose outcome isn't known: one whose debit it
    /// lists as returned was carried out. Only where that debit is the only
    /// one that fits the order, and the order the only return that fits it;
    /// not if the bank calls the debit otherwise now, or names an earlier day
    /// than the order's, or neither an id nor a day: it may be another one
    /// then. That a debit isn't listed as returned says nothing. Returns
    /// whether anything changed.
    pub fn confirm_listed_returns(&mut self, account_id: u64, listed: &[ReturnableDebit], at: Timestamp) -> bool {
        let account = self.bank_account_of(account_id);
        let returns: Vec<(&PaymentOrder, &ReturnedDebit)> = self
            .payment_orders
            .iter()
            .filter(|order| self.bank_account_of(order.account_id) == account)
            .filter_map(|order| Some((order, order.standing_return()?)))
            .collect();
        let fits = |(order, own): &(&PaymentOrder, &ReturnedDebit), debit: &ReturnableDebit| {
            order.may_return(own, &DebitData::of_listed(debit))
        };
        let was_returned = |entry: &(&PaymentOrder, &ReturnedDebit)| {
            let debit = only(listed.iter().filter(|debit| fits(entry, debit)))?;
            only(returns.iter().filter(|entry| fits(entry, debit)))?;
            let (own, id) = (entry.1.bank_id.as_deref(), debit.details.bank_id.as_deref());
            let by_this_order = match debit.returned_on {
                Some(day) => Compared::Exactly.agree(own, id) && day >= date_of(entry.0.created_at),
                None => Compared::Exactly.both(own, id),
            };
            let exactly = DebitData::of_order(entry.0, entry.1).agrees(&DebitData::of_listed(debit), Compared::Exactly);
            (debit.returned && by_this_order && exactly).then_some(entry.0.id)
        };
        let confirmed: Vec<u64> = returns
            .iter()
            .filter(|(order, _)| *order.state() == PaymentOrderState::Unknown)
            .filter_map(was_returned)
            .collect();
        confirmed.into_iter().filter(|&id| self.confirm_payment_accepted(id, at) == Ok(true)).count() > 0
    }

    /// Matches the returns of direct debits of the account with the bookings
    /// of the money coming back: one the bank marks as a return, of the same
    /// amount, booked no earlier than the day before the order was made, with
    /// the debit's reference or mandate and nothing that contradicts it, that
    /// no other order claims. Only where one booking fits one order and no
    /// other, and no other debit could have come back
    /// ([`Self::another_may_come_back`]): a creditor often debits the same
    /// amount, and may use the same reference each time. A booking with only
    /// the mandate needs the account's bookings as far back as a debit can
    /// come back: before the first one there may be another. One with an
    /// unknown outcome was carried out then. Returns the orders matched.
    pub(super) fn match_returned_debits(&mut self, account_id: u64, at: Timestamp) -> Vec<u64> {
        let account = self.bank_account_of(account_id);
        let at_the_bank = |id: u64| self.bank_account_of(id) == account;
        let open: Vec<(usize, &ReturnedDebit)> = self
            .payment_orders
            .iter()
            .enumerate()
            .filter(|(_, order)| at_the_bank(order.account_id) && order.matched_transaction_id.is_none())
            .filter(|(_, order)| *order.state() != PaymentOrderState::Sending)
            .filter_map(|(index, order)| Some((index, order.standing_return()?)))
            .collect();
        if !open.iter().any(|(index, _)| self.payment_orders[*index].account_id == account_id) {
            return Vec::new();
        }
        let claimed: Vec<u64> = self.payment_orders.iter().filter_map(|order| order.matched_transaction_id).collect();
        // What another copy of the account has of them.
        let claimed_there: Vec<DebitData<'_>> = self
            .transactions
            .iter()
            .filter(|tx| tx.account_id != account_id && at_the_bank(tx.account_id) && claimed.contains(&tx.id))
            .map(DebitData::of_credit)
            .collect();
        let comes_back = |tx: &Transaction, (index, debit): &(usize, &ReturnedDebit), compared: Compared| {
            let order = &self.payment_orders[*index];
            let (data, credit) = (DebitData::of_order(order, debit), DebitData::of_credit(tx));
            tx.account_id == account_id
                && tx.status.is_booked()
                && data.agrees(&credit, compared)
                && (compared.both(data.reference, credit.reference) || compared.both(data.mandate, credit.mandate))
                && tx.booking_date >= date_of(order.created_at).add_days(-1)
                && tx.is_return_or_reversal()
                && !claimed.contains(&tx.id)
                && !claimed_there.iter().any(|there| there.may_be(&credit))
        };
        let has_bookings_since = |day: Date| {
            let mut booked = self.transactions.iter().filter(|tx| tx.account_id == account_id && tx.status.is_booked());
            booked.any(|tx| tx.booking_date <= day)
        };
        let matched: Vec<(usize, u64)> = open
            .iter()
            .filter(|(index, _)| self.payment_orders[*index].account_id == account_id)
            .filter_map(|entry| {
                let tx = only(self.transactions.iter().filter(|tx| comes_back(tx, entry, Compared::Loosely)))?;
                only(open.iter().filter(|entry| comes_back(tx, entry, Compared::Loosely)))?;
                let order = &self.payment_orders[entry.0];
                let clear = comes_back(tx, entry, Compared::Exactly)
                    && (Compared::Exactly.both(Some(&order.end_to_end_reference), tx.end_to_end_reference.as_deref())
                        || has_bookings_since(tx.booking_date.add_days(-RETURNABLE_DAYS)))
                    && !self.another_may_come_back(order, entry.1, tx);
                clear.then_some((entry.0, tx.id))
            })
            .collect();
        matched
            .into_iter()
            .map(|(index, transaction_id)| {
                let order = &mut self.payment_orders[index];
                order.matched_transaction_id = Some(transaction_id);
                if *order.state() == PaymentOrderState::Unknown {
                    // Always allowed (see `can_become`).
                    let _ = order.transition(PaymentOrderState::Accepted, at);
                }
                order.id
            })
            .collect()
    }

    /// Whether the money `credit` gives back may be that of another debit than
    /// `own`, which `order` returned: another booking of the same creditor,
    /// mandate or reference that nothing in `credit` rules out.
    fn another_may_come_back(&self, order: &PaymentOrder, own: &ReturnedDebit, credit: &Transaction) -> bool {
        let account = self.bank_account_of(order.account_id);
        let (data, back) = (DebitData::of_order(order, own), DebitData::of_credit(credit));
        let days = credit.booking_date.add_days(-RETURNABLE_DAYS)..=credit.booking_date;
        let possible = self.transactions.iter().filter(|tx| {
            self.bank_account_of(tx.account_id) == account
                && tx.status.is_booked()
                && days.contains(&tx.booking_date)
                && !tx.is_return_or_reversal()
                && DebitData::of_booking(tx)
                    .is_some_and(|debit| debit.agrees(&back, Compared::Loosely) && debit.shares_a_name(&data))
        });
        // The debit itself, once in each copy of the account.
        let mut seen = Vec::new();
        for tx in possible {
            let is_own = own.transaction == Some(tx.id)
                || DebitData::of_booking(tx).is_some_and(|debit| order.may_return(own, &debit));
            if !is_own || seen.contains(&tx.account_id) {
                return true;
            }
            seen.push(tx.account_id);
        }
        false
    }
}

/// The only item of `items`; `None` if there are others or none.
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    match (items.next(), items.next()) {
        (Some(item), None) => Some(item),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
