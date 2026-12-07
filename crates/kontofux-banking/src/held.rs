/* held.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders a bank holds for an account, as it lists them: standing
//! orders ([`crate::Request::ListStandingOrders`]) and transfers on a later
//! date ([`crate::Request::ListScheduledTransfers`]). Changing, suspending
//! or deleting one is an order ([`crate::OrderRequest`]) that names it as
//! listed ([`StandingOrder::held`], [`ScheduledTransfer::held`]).
//!
//! What a bank lists is bounded, but not held to the rules for new orders:
//! the bank may know older or other forms, and deleting such an order must
//! still be possible.

use kontofux_model::{Availability, Date, HeldPayment, HeldStandingOrder, HeldTransfer, StandingOrderSchedule};
use serde::{Deserialize, Serialize};

use crate::types::{positive, AccountRef};
use crate::validate::{self, Validate};

/// A standing order the bank holds, as it lists it: as it is executed
/// next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingOrder {
    pub account: AccountRef,
    /// The backend's reference of the order (opaque); `None` if the bank
    /// listed it without an id: such an order can't be changed, suspended
    /// or deleted.
    pub backend_ref: Option<String>,
    pub payment: HeldPayment,
    pub schedule: StandingOrderSchedule,
    /// The bank reports a suspension of the order in effect.
    pub suspended: bool,
    /// Whether the bank lets this order be changed, suspended or deleted
    /// (where it doesn't say, it decides when asked).
    pub change: Availability,
    pub suspend: Availability,
    pub delete: Availability,
}

impl StandingOrder {
    /// The order as a change, suspension or deletion names it; `None`
    /// without the backend's reference.
    pub fn held(&self) -> Option<HeldStandingOrder> {
        Some(HeldStandingOrder {
            backend_ref: self.backend_ref.clone()?,
            payment: self.payment.clone(),
            schedule: self.schedule.clone(),
        })
    }
}

/// A transfer on a later date the bank holds, not yet executed, as it
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTransfer {
    pub account: AccountRef,
    /// The backend's reference of the transfer (opaque); `None` if the bank
    /// listed it without an id: such a transfer can't be changed or
    /// deleted.
    pub backend_ref: Option<String>,
    pub payment: HeldPayment,
    pub execution_date: Date,
    /// Whether the bank lets this transfer be changed or deleted.
    pub change: Availability,
    pub delete: Availability,
}

impl ScheduledTransfer {
    /// The transfer as a change or deletion names it; `None` without the
    /// backend's reference.
    pub fn held(&self) -> Option<HeldTransfer> {
        Some(HeldTransfer {
            backend_ref: self.backend_ref.clone()?,
            payment: self.payment.clone(),
            execution_date: self.execution_date,
        })
    }
}

fn opt_held_ref(field: &'static str, reference: &Option<String>) -> validate::Result {
    reference.as_deref().map_or(Ok(()), |reference| validate::held_ref(field, reference))
}

/// A payment as the bank lists it: bounded only.
pub(crate) fn held_payment(field: &'static str, payment: &HeldPayment) -> validate::Result {
    validate::short(field, &payment.payee_name)?;
    validate::short(field, &payment.payee_iban)?;
    validate::opt_short(field, &payment.payee_bic)?;
    positive(field, &payment.amount)?;
    validate::short(field, &payment.purpose)?;
    validate::opt_short(field, &payment.end_to_end_reference)
}

impl Validate for StandingOrder {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        opt_held_ref("standing_order.backend_ref", &self.backend_ref)?;
        held_payment("standing_order.payment", &self.payment)?;
        self.schedule.validate()
    }
}

impl Validate for ScheduledTransfer {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        opt_held_ref("scheduled_transfer.backend_ref", &self.backend_ref)?;
        held_payment("scheduled_transfer.payment", &self.payment)
    }
}
