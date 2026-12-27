/* held.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders a bank holds as it lists them: standing orders and transfers
//! on a later date, with what the bank lets the user do with each. The app
//! keeps the last list of an account in its database, so every type here is
//! part of the on-disk format.
//!
//! `Debug` shows what an order is and when it runs, never whom it pays or
//! what for: these are other people's names and account numbers, and logs
//! and panics print it.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::date::Date;
use crate::extras::BankExtras;
use crate::money::Money;
use crate::payment::{HeldPayment, HeldStandingOrder, HeldTransfer, StandingOrderSchedule, StandingOrderSuspension};
use crate::services::Availability;

/// A standing order as the bank lists it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedStandingOrder {
    pub payment: HeldPayment,
    pub schedule: StandingOrderSchedule,
    /// The bank says that it is suspended.
    pub suspension: Option<ListedSuspension>,
    /// Whether the bank lets this order be changed, suspended and deleted.
    pub change: Availability,
    pub suspend: Availability,
    pub delete: Availability,
    /// The backend's reference of the order (opaque); `None` if the bank
    /// listed it without an id: such an order can't be changed, suspended
    /// or deleted. A kept list has none: an order is found again in a fresh
    /// list before anything is done with it.
    pub backend_ref: Option<String>,
    /// What else the bank said about it.
    pub extras: BankExtras,
}

/// The executions of a standing order the bank leaves out for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedSuspension {
    /// It comes back every year.
    pub yearly: bool,
    /// The first day left out; `None`: from the next execution on.
    pub from: Option<Date>,
    /// How long; `None` where that couldn't be read: the order then counts
    /// as executed.
    pub end: Option<StandingOrderSuspension>,
    /// What is paid meanwhile instead of nothing.
    pub amount: Option<Money>,
}

/// A transfer on a later date as the bank lists it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedTransfer {
    pub payment: HeldPayment,
    pub execution_date: Date,
    /// Whether the bank lets this transfer be changed and deleted.
    pub change: Availability,
    pub delete: Availability,
    /// As for a [`ListedStandingOrder`].
    pub backend_ref: Option<String>,
    /// What else the bank said about it.
    pub extras: BankExtras,
}

impl ListedStandingOrder {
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

impl ListedTransfer {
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

impl fmt::Debug for ListedStandingOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedStandingOrder")
            .field("schedule", &self.schedule)
            .field("suspension", &self.suspension)
            .field("change", &self.change)
            .field("suspend", &self.suspend)
            .field("delete", &self.delete)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ListedTransfer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedTransfer")
            .field("execution_date", &self.execution_date)
            .field("change", &self.change)
            .field("delete", &self.delete)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::Currency;
    use crate::payment::StandingOrderPeriod;

    #[test]
    fn debug_output_names_no_payee() {
        let payment = HeldPayment {
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: Some("BYLADEM1001".into()),
            amount: Money::from_minor(75_000, Currency::EUR),
            purpose: "Unterhalt".into(),
            end_to_end_reference: Some("KFX-REF".into()),
        };
        let standing = ListedStandingOrder {
            payment: payment.clone(),
            schedule: StandingOrderSchedule {
                period: StandingOrderPeriod::Monthly,
                cycle: 1,
                execution_day: 15,
                first_execution: None,
                last_execution: None,
            },
            suspension: None,
            change: Availability::Offered,
            suspend: Availability::NotOffered,
            delete: Availability::BankDecides,
            backend_ref: Some("STO-1".into()),
            extras: BankExtras::default(),
        };
        let transfer = ListedTransfer {
            payment,
            execution_date: Date::new(2026, 5, 20).unwrap(),
            change: Availability::Offered,
            delete: Availability::Offered,
            backend_ref: Some("CSE-1".into()),
            extras: BankExtras::default(),
        };
        let shown = format!("{standing:?} {transfer:?}");
        assert!(shown.contains("execution_day: 15") && shown.contains("execution_date"), "{shown}");
        for secret in ["Erika", "DE02", "BYLADEM", "75", "Unterhalt", "KFX", "STO-1", "CSE-1"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
    }
}
