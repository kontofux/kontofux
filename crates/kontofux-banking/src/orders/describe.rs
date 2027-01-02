/* orders/describe.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The one rule that holds a prepared order to the order the app stores:
//! what was reviewed is what is sent.

use kontofux_model::{Currency, ExemptionChange, HeldPayment, Money, TrustedPayeeOrder};

use super::{OrderField, OrderRequest, PreparedOrder};

/// What an order pays, as written: what its prepared order must send.
struct Written<'a> {
    payee_name: &'a str,
    payee_iban: &'a str,
    payee_bic: Option<&'a str>,
    amount: Money,
    purpose: &'a str,
    end_to_end_reference: Option<&'a str>,
}

impl<'a> Written<'a> {
    fn of(order: &'a OrderRequest) -> Self {
        match order {
            OrderRequest::Transfer(payment) | OrderRequest::ChangeScheduled { order: payment, .. } => Self {
                payee_name: &payment.payee_name,
                payee_iban: &payment.payee_iban,
                payee_bic: payment.payee_bic.as_deref(),
                amount: payment.amount,
                purpose: &payment.purpose,
                end_to_end_reference: Some(&payment.end_to_end_reference),
            },
            OrderRequest::StandingOrder(order) | OrderRequest::ChangeStandingOrder { order, .. } => Self {
                payee_name: &order.payee_name,
                payee_iban: &order.payee_iban,
                payee_bic: order.payee_bic.as_deref(),
                amount: order.amount,
                purpose: &order.purpose,
                end_to_end_reference: Some(&order.end_to_end_reference),
            },
            OrderRequest::SuspendStandingOrder { held, .. } | OrderRequest::DeleteStandingOrder { held, .. } => {
                Self::held(&held.payment)
            }
            OrderRequest::DeleteScheduled { held, .. } => Self::held(&held.payment),
            OrderRequest::ReturnDebit { payment, .. } => Self::held(payment),
            OrderRequest::TrustedPayee { order, .. } => Self::trusted(order),
            OrderRequest::Exemption { order, .. } => Self::exemption(order),
        }
    }

    /// The payee trusted from then on, or no longer. What the bank didn't say
    /// of an entry is empty; its id, its name and what it said before are in
    /// the kind of the order.
    fn trusted(order: &'a TrustedPayeeOrder) -> Self {
        let (name, iban, bic) = match order {
            TrustedPayeeOrder::Add(details) | TrustedPayeeOrder::Change { details, .. } => {
                (Some(&details.name), Some(&details.iban), &details.bic)
            }
            TrustedPayeeOrder::Remove(entry) => (entry.name.as_ref(), entry.iban.as_ref(), &entry.bic),
        };
        Self {
            payee_name: name.map_or("", String::as_str),
            payee_iban: iban.map_or("", String::as_str),
            payee_bic: bic.as_deref(),
            amount: Money::zero(Currency::EUR),
            purpose: "",
            end_to_end_reference: None,
        }
    }

    /// The amount exempted from then on, or no longer; everything else is in the
    /// kind of the order.
    fn exemption(order: &ExemptionChange) -> Self {
        Self {
            payee_name: "",
            payee_iban: "",
            payee_bic: None,
            amount: order.amount(),
            purpose: "",
            end_to_end_reference: None,
        }
    }

    fn held(payment: &'a HeldPayment) -> Self {
        Self {
            payee_name: &payment.payee_name,
            payee_iban: &payment.payee_iban,
            payee_bic: payment.payee_bic.as_deref(),
            amount: payment.amount,
            purpose: &payment.purpose,
            end_to_end_reference: payment.end_to_end_reference.as_deref(),
        }
    }
}

impl PreparedOrder {
    /// Checks that this prepared order does `order` and nothing else: the
    /// same kind of order (with its date, schedule or suspension), for the
    /// same account, to the same payee, IBAN and BIC, the same amount and
    /// end-to-end reference, and the payee's name and the purpose as
    /// written or as their conversions say;
    /// each conversion says what it changed. A suspension or deletion
    /// names the held order, and the return of a direct debit the debit,
    /// exactly as the bank listed it, converting nothing; an order on the
    /// trusted payees or the exemption orders names the entry as listed and
    /// says what the user wrote.
    /// The error names what doesn't fit (for the log).
    ///
    /// # Errors
    ///
    /// What doesn't fit, if anything.
    pub fn check_describes(&self, order: &OrderRequest) -> Result<(), &'static str> {
        let summary = &self.summary;
        let kind = order.kind();
        ensure_fits(summary.kind == kind, "the kind of order, its date or schedule")?;
        let of_account = match order.account() {
            Some(account) => account.iban.is_none() || summary.account_iban == account.iban,
            None => summary.account_iban.is_none() && summary.ordering_name.is_empty(),
        };
        ensure_fits(of_account, "the account the order is for")?;
        let written = Written::of(order);
        ensure_fits(summary.payee_iban == written.payee_iban, "the payee's IBAN")?;
        ensure_fits(summary.payee_bic.as_deref() == written.payee_bic, "the payee's BIC")?;
        ensure_fits(summary.amount == written.amount, "the amount")?;
        ensure_fits(
            summary.end_to_end_reference.as_deref() == written.end_to_end_reference,
            "the end-to-end reference",
        )?;
        if !kind.sends_payment() {
            ensure_fits(self.conversions.is_empty(), "a conversion of an order that sends no payment")?;
        }
        let mut fields: Vec<OrderField> = self.conversions.iter().map(|conversion| conversion.field).collect();
        fields.sort_unstable();
        fields.dedup();
        ensure_fits(fields.len() == self.conversions.len(), "a text converted twice")?;
        ensure_fits(
            self.conversions.iter().all(|conversion| conversion.original != conversion.sent),
            "a conversion that changes nothing",
        )?;
        ensure_fits(self.sends(OrderField::PayeeName, written.payee_name, &summary.payee_name), "the payee's name")?;
        ensure_fits(self.sends(OrderField::Purpose, written.purpose, &summary.purpose), "the purpose")?;
        ensure_fits(
            self.conversion(OrderField::OrderingName).is_none_or(|conversion| conversion.sent == summary.ordering_name),
            "the account holder's name",
        )
    }

    /// Whether `written` is sent as `sent`: unchanged, or as the conversion
    /// of `field` says.
    fn sends(&self, field: OrderField, written: &str, sent: &str) -> bool {
        match self.conversion(field) {
            Some(conversion) => conversion.original == written && conversion.sent == sent,
            None => written == sent,
        }
    }
}

fn ensure_fits(fits: bool, what: &'static str) -> Result<(), &'static str> {
    if fits {
        Ok(())
    } else {
        Err(what)
    }
}
