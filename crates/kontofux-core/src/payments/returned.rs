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
    text.map(str::trim).filter(|text| !text.is_empty() && *text != sepa::NOT_PROVIDED)
}

/// Whether two texts don't contradict each other: the same, or one is
/// unknown.
fn agree(one: Option<&str>, other: Option<&str>) -> bool {
    told(one).zip(told(other)).is_none_or(|(one, other)| one == other)
}

/// What tells one direct debit from another.
struct DebitData<'a> {
    booked_on: Date,
    /// Positive.
    amount: Money,
    creditor_iban: Option<&'a str>,
    reference: Option<&'a str>,
    mandate: Option<&'a str>,
}

impl<'a> DebitData<'a> {
    fn of_listed(debit: &'a ReturnableDebit) -> Self {
        Self {
            booked_on: debit.details.booked_on,
            amount: debit.payment.amount,
            creditor_iban: Some(&debit.payment.payee_iban),
            reference: debit.payment.end_to_end_reference.as_deref(),
            mandate: debit.details.mandate_reference.as_deref(),
        }
    }

    fn of_order(order: &'a PaymentOrder, debit: &'a ReturnedDebit) -> Self {
        Self {
            booked_on: debit.booked_on,
            amount: order.amount,
            creditor_iban: Some(&order.payee_iban),
            reference: Some(&order.end_to_end_reference),
            mandate: debit.mandate_reference.as_deref(),
        }
    }

    /// `None` for a transaction that took no money.
    fn of_booking(tx: &'a Transaction) -> Option<Self> {
        let amount = tx.amount.checked_neg().ok().filter(|amount| amount.minor() > 0)?;
        Some(Self {
            booked_on: tx.booking_date,
            amount,
            creditor_iban: tx.counterparty_iban.as_deref(),
            reference: tx.end_to_end_reference.as_deref(),
            mandate: tx.mandate_reference.as_deref(),
        })
    }

    /// Whether both may be the same debit: the same day and amount, and
    /// nothing both name differs.
    fn may_be(&self, other: &DebitData<'_>) -> bool {
        self.booked_on == other.booked_on
            && self.amount == other.amount
            && agree(self.creditor_iban, other.creditor_iban)
            && agree(self.reference, other.reference)
            && agree(self.mandate, other.mandate)
    }
}

/// How a return relates to a direct debit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Returns {
    /// It returns this one, as far as anyone can tell.
    This,
    /// It returned one with the same data, which the bank called otherwise.
    Alike,
    Another,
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

    /// How the order, the return of `own`, relates to the debit `other` with
    /// the bank's id `id`.
    fn returns(&self, own: &ReturnedDebit, id: Option<&str>, other: &DebitData<'_>) -> Returns {
        let data = DebitData::of_order(self, own);
        match (told(own.bank_id.as_deref()), told(id)) {
            (Some(own), Some(id)) if own == id && data.booked_on == other.booked_on => Returns::This,
            _ if !data.may_be(other) => Returns::Another,
            (Some(_), Some(_)) => Returns::Alike,
            _ => Returns::This,
        }
    }
}

impl Database {
    /// Whether the bank lets the user return direct debits of the account, by
    /// its last report. Never tried to see.
    pub fn offers_debit_returns(&self, account_id: u64) -> bool {
        let services = self.account_link(account_id).and_then(|link| link.services);
        services.is_some_and(|services| services.offers_debit_returns())
    }

    /// The return of `debit` the user sent before that stands in the way of
    /// another: the bank carried it out or may have. `listed` is the bank's
    /// list with the debit: a return of one with the same data under another
    /// id counts too, unless the list still has that one.
    pub fn earlier_return(
        &self,
        account_id: u64,
        debit: &ReturnableDebit,
        listed: &[ReturnableDebit],
    ) -> Option<&PaymentOrder> {
        let relation = |order: &PaymentOrder, own: &ReturnedDebit, debit: &ReturnableDebit| {
            order.returns(own, debit.details.bank_id.as_deref(), &DebitData::of_listed(debit))
        };
        self.payment_orders().filter(|order| order.account_id == account_id).find(|order| {
            order.standing_return().is_some_and(|own| match relation(order, own, debit) {
                Returns::This => true,
                Returns::Alike => !listed.iter().any(|other| relation(order, own, other) == Returns::This),
                Returns::Another => false,
            })
        })
    }

    /// Whether `order` returns a direct debit another order returned, or may
    /// have.
    pub fn is_returned_again(&self, order: &PaymentOrder) -> bool {
        let PaymentOrderKind::DirectDebitReturn(debit) = &order.kind else { return false };
        let data = DebitData::of_order(order, debit);
        self.payment_orders.iter().filter(|stored| stored.account_id == order.account_id).any(|stored| {
            stored
                .standing_return()
                .is_some_and(|own| stored.returns(own, debit.bank_id.as_deref(), &data) == Returns::This)
        })
    }

    /// The return of the transaction's direct debit that the bank carried
    /// out or may have, if the user sent one from Kontofux.
    pub fn return_of_booking(&self, transaction_id: u64) -> Option<&PaymentOrder> {
        self.payment_orders()
            .find(|order| order.standing_return().is_some_and(|debit| debit.transaction == Some(transaction_id)))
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
    /// `None` unless exactly one fits.
    pub fn listed_debit_of<'a>(
        &self,
        transaction_id: u64,
        listed: &'a [ReturnableDebit],
    ) -> Option<&'a ReturnableDebit> {
        let booking = DebitData::of_booking(self.transactions.iter().find(|tx| tx.id == transaction_id)?)?;
        only(listed.iter().filter(|debit| booking.may_be(&DebitData::of_listed(debit))))
    }

    /// The booking of a listed debit of the account: `None` unless exactly
    /// one fits.
    pub fn booking_of_debit(&self, account_id: u64, debit: &ReturnableDebit) -> Option<u64> {
        let data = DebitData::of_listed(debit);
        let bookings = self.transactions.iter().filter(|tx| {
            tx.account_id == account_id
                && tx.status.is_booked()
                && DebitData::of_booking(tx).is_some_and(|booking| booking.may_be(&data))
        });
        only(bookings).map(|tx| tx.id)
    }

    /// Takes note of what the bank's list says about the returns whose
    /// outcome isn't known: one whose debit it lists as returned was carried
    /// out. Returns whether anything changed.
    pub fn confirm_listed_returns(&mut self, account_id: u64, listed: &[ReturnableDebit], at: Timestamp) -> bool {
        let returned = |order: &PaymentOrder, own: &ReturnedDebit| {
            listed.iter().filter(|debit| debit.returned).any(|debit| {
                let data = DebitData::of_listed(debit);
                order.returns(own, debit.details.bank_id.as_deref(), &data) == Returns::This
            })
        };
        let confirmed: Vec<u64> = self
            .payment_orders
            .iter()
            .filter(|order| order.account_id == account_id && *order.state() == PaymentOrderState::Unknown)
            .filter(|order| order.standing_return().is_some_and(|own| returned(order, own)))
            .map(PaymentOrder::id)
            .collect();
        confirmed.into_iter().filter(|&id| self.confirm_payment_accepted(id, at) == Ok(true)).count() > 0
    }

    /// Matches the returns of direct debits of the account with the bookings
    /// of the money coming back: one the bank marks as a return, of the same
    /// amount, booked no earlier than the day before the order was made, with
    /// the debit's reference or mandate, that no other order claims. Only
    /// where one booking fits one order and no other: a creditor often debits
    /// the same amount. One with an unknown outcome was carried out then.
    /// Returns the orders matched.
    pub(super) fn match_returned_debits(&mut self, account_id: u64, at: Timestamp) -> Vec<u64> {
        let open: Vec<(usize, &ReturnedDebit)> = self
            .payment_orders
            .iter()
            .enumerate()
            .filter(|(_, order)| order.account_id == account_id && order.matched_transaction_id.is_none())
            .filter(|(_, order)| *order.state() != PaymentOrderState::Sending)
            .filter_map(|(index, order)| Some((index, order.standing_return()?)))
            .collect();
        if open.is_empty() {
            return Vec::new();
        }
        let claimed: Vec<u64> = self.payment_orders.iter().filter_map(|order| order.matched_transaction_id).collect();
        let comes_back = |tx: &Transaction, (index, debit): &(usize, &ReturnedDebit)| {
            let order = &self.payment_orders[*index];
            let same = |one: Option<&str>, other: Option<&str>| told(one).is_some_and(|one| told(other) == Some(one));
            tx.account_id == account_id
                && tx.status.is_booked()
                && tx.amount == order.amount
                && tx.booking_date >= date_of(order.created_at).add_days(-1)
                && tx.is_return_or_reversal()
                && (same(Some(&order.end_to_end_reference), tx.end_to_end_reference.as_deref())
                    || same(debit.mandate_reference.as_deref(), tx.mandate_reference.as_deref()))
                && !claimed.contains(&tx.id)
        };
        let matched: Vec<(usize, u64)> = open
            .iter()
            .filter_map(|entry| {
                let tx = only(self.transactions.iter().filter(|tx| comes_back(tx, entry)))?;
                only(open.iter().filter(|entry| comes_back(tx, entry)))?;
                Some((entry.0, tx.id))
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
