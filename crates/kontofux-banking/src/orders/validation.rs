/* orders/validation.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The service's and the client's checks of orders, prepared orders and
//! results: what the app sends follows the SEPA rules, what the bank listed
//! is bounded.

use kontofux_model::extras::Scope;
use kontofux_model::{
    sepa, Currency, ExemptionChange, HeldStandingOrder, HeldTransfer, Money, StandingOrderSuspension, TrustedPayeeOrder,
};

use super::{
    FieldConversion, OrderKind, OrderRequest, OrderResult, OrderSummary, PaymentKind, PaymentOutcome, PaymentRequest,
    PreparedOrder, StandingOrderRequest, MAX_RECIPE_LEN,
};
use crate::held::{debit_payment, held_payment};
use crate::types::{payee_verification, positive, sepa_details, sepa_payee};
use crate::validate::{self, ensure, Validate};

fn end_to_end_reference(field: &'static str, reference: &str) -> validate::Result {
    ensure(sepa::validate_end_to_end_reference(reference).as_deref() == Ok(reference), field, "invalid")
}

impl Validate for PaymentRequest {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        sepa_payee("payment.payee", &self.payee_name, &self.payee_iban, &self.payee_bic)?;
        sepa_details("payment.details", &self.amount, &self.purpose)?;
        end_to_end_reference("payment.end_to_end_reference", &self.end_to_end_reference)
    }
}

impl Validate for StandingOrderRequest {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        sepa_payee("standing_order.payee", &self.payee_name, &self.payee_iban, &self.payee_bic)?;
        sepa_details("standing_order.details", &self.amount, &self.purpose)?;
        end_to_end_reference("standing_order.end_to_end_reference", &self.end_to_end_reference)?;
        self.schedule.validate()
    }
}

impl Validate for HeldStandingOrder {
    fn validate(&self) -> validate::Result {
        validate::held_ref("held.backend_ref", &self.backend_ref)?;
        held_payment("held.payment", &self.payment)?;
        self.schedule.validate()
    }
}

impl Validate for HeldTransfer {
    fn validate(&self) -> validate::Result {
        validate::held_ref("held.backend_ref", &self.backend_ref)?;
        held_payment("held.payment", &self.payment)
    }
}

fn suspension(suspension: &StandingOrderSuspension) -> validate::Result {
    ensure(suspension.is_valid(), "suspension", "out of range")
}

impl Validate for TrustedPayeeOrder {
    fn validate(&self) -> validate::Result {
        ensure(self.is_valid(), "trusted_payee", "an entry that can't be named or sent")
    }
}

impl Validate for ExemptionChange {
    fn validate(&self) -> validate::Result {
        ensure(self.is_valid(), "exemption_order", "can't be named or declared")
    }
}

impl Validate for OrderRequest {
    fn validate(&self) -> validate::Result {
        match self {
            Self::Transfer(payment) => payment.validate(),
            Self::StandingOrder(order) => {
                order.validate()?;
                ensure(order.schedule.first_execution.is_some(), "standing_order.schedule", "no first execution")
            }
            Self::ChangeStandingOrder { held, order, .. } => {
                held.validate()?;
                order.validate()
            }
            Self::SuspendStandingOrder { account, held, suspension: skipped, .. } => {
                account.validate()?;
                held.validate()?;
                suspension(skipped)
            }
            Self::DeleteStandingOrder { account, held, .. } => {
                account.validate()?;
                held.validate()
            }
            Self::ChangeScheduled { held, order } => {
                held.validate()?;
                order.validate()?;
                ensure(matches!(order.kind, PaymentKind::Scheduled(_)), "scheduled.kind", "not on a later date")
            }
            Self::DeleteScheduled { account, held, .. } => {
                account.validate()?;
                held.validate()
            }
            Self::ReturnDebit { account, payment, details, .. } => {
                account.validate()?;
                debit_payment(payment)?;
                details.validate()?;
                ensure(!details.is_business_to_business(), "debit.transaction_code", "not returnable")
            }
            Self::TrustedPayee { order, .. } => order.validate(),
            Self::Exemption { order, listed_times, .. } => {
                order.validate()?;
                ensure((*listed_times > 0) == order.held().is_some(), "exemption_order.listed_times", "doesn't fit")
            }
        }
    }
}

impl Validate for FieldConversion {
    fn validate(&self) -> validate::Result {
        validate::short("conversion.original", &self.original)?;
        validate::short("conversion.sent", &self.sent)
    }
}

impl Validate for OrderSummary {
    fn validate(&self) -> validate::Result {
        validate::opt_short("summary.account_iban", &self.account_iban)?;
        validate::short("summary.ordering_name", &self.ordering_name)?;
        validate::short("summary.payee_name", &self.payee_name)?;
        validate::short("summary.payee_iban", &self.payee_iban)?;
        validate::opt_short("summary.payee_bic", &self.payee_bic)?;
        match &self.kind {
            OrderKind::TrustedPayee(_) => {
                ensure(self.amount == Money::zero(Currency::EUR), "summary.amount", "for an order that pays nothing")?;
            }
            OrderKind::Exemption(order) => {
                ensure(self.amount == order.amount(), "summary.amount", "not the one exempted")?;
            }
            _ => positive("summary.amount", &self.amount)?,
        }
        validate::short("summary.purpose", &self.purpose)?;
        validate::opt_short("summary.end_to_end_reference", &self.end_to_end_reference)?;
        if let Some(price) = &self.price {
            validate::money("summary.price", price)?;
            ensure(price.minor() >= 0, "summary.price", "negative")?;
        }
        match &self.kind {
            OrderKind::StandingOrder(schedule) | OrderKind::ChangeStandingOrder { schedule, .. } => schedule.validate(),
            OrderKind::SuspendStandingOrder(skipped) => suspension(skipped),
            OrderKind::ReturnDebit { details, .. } => details.validate(),
            OrderKind::TrustedPayee(order) => order.validate(),
            OrderKind::Exemption(order) => order.validate(),
            _ => Ok(()),
        }
    }
}

impl Validate for PreparedOrder {
    fn validate(&self) -> validate::Result {
        self.summary.validate()?;
        validate::items("prepared.conversions", &self.conversions, validate::MAX_CHOICES)?;
        ensure(self.recipe.len() <= MAX_RECIPE_LEN, "prepared.recipe", "too large")?;
        ensure(!self.recipe.is_empty(), "prepared.recipe", "missing")
    }
}

impl Validate for PaymentOutcome {
    fn validate(&self) -> validate::Result {
        match self {
            PaymentOutcome::Rejected { reason, .. } => validate::opt_long("payment.reason", reason),
            PaymentOutcome::NotSent(error) => error.validate(),
            PaymentOutcome::Accepted | PaymentOutcome::Cancelled | PaymentOutcome::Unknown => Ok(()),
        }
    }
}

impl Validate for OrderResult {
    fn validate(&self) -> validate::Result {
        self.outcome.validate()?;
        ensure(
            self.instant_status.is_none() || self.outcome == PaymentOutcome::Accepted,
            "order_result.instant_status",
            "for an order the bank didn't accept",
        )?;
        payee_verification("order_result.suggested_name", &self.payee_verification)?;
        validate::extras("order_result.extras", &self.extras, Scope::Order)
    }
}
