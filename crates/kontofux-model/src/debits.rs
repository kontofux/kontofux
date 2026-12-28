/* debits.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Direct debits the user can return ("Lastschriftrückgabe"): as the bank
//! lists them, and why one is returned.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::date::Date;
use crate::extras::TimeOfDay;
use crate::payment::HeldPayment;

/// The business transaction code (GVC) of a debit under the rules for
/// companies ("SEPA-Firmenlastschrift"), which its payer can't return.
const B2B_CODE: &str = "104";

/// What identifies a direct debit to the bank besides the payment itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebitDetails {
    /// A day in the future for a debit the bank only announces.
    pub booked_on: Date,
    pub booked_time: Option<TimeOfDay>,
    /// The bank's identification of the debit.
    pub bank_id: Option<String>,
    /// SWIFT code, business transaction code, Primanota and text key
    /// extension, joined by `+`.
    pub transaction_code: Option<String>,
    pub mandate_reference: Option<String>,
    pub creditor_id: Option<String>,
    pub value_date: Option<Date>,
}

/// A direct debit as the bank lists it among those that can be returned.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnableDebit {
    /// The creditor as payee and the amount debited (positive). An empty
    /// name or IBAN: the bank gives none.
    pub payment: HeldPayment,
    pub details: DebitDetails,
    /// The bank lists it as returned already.
    pub returned: bool,
    /// When it was, if the bank says so.
    pub returned_on: Option<Date>,
}

/// Why the user returns a debit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReturnReason {
    /// The user gave the creditor no mandate.
    NoMandate,
    /// The user objects to a debit made under a mandate.
    Disputed,
}

/// Why a listed debit can't be returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReturnable {
    Returned,
    /// A debit under the rules for companies.
    BusinessToBusiness,
}

impl ReturnReason {
    pub const ALL: [ReturnReason; 2] = [ReturnReason::Disputed, ReturnReason::NoMandate];

    /// Its ISO 20022 code, as orders are stored with it.
    pub const fn code(self) -> &'static str {
        match self {
            ReturnReason::NoMandate => "MD01",
            ReturnReason::Disputed => "MD06",
        }
    }

    pub fn from_code(code: &str) -> Option<ReturnReason> {
        Self::ALL.into_iter().find(|reason| reason.code() == code)
    }
}

impl DebitDetails {
    /// Whether the transaction code says that the debit was made under the
    /// rules for companies.
    pub fn is_business_to_business(&self) -> bool {
        self.transaction_code.as_deref().is_some_and(|code| code.split('+').take(2).any(|part| part.trim() == B2B_CODE))
    }
}

impl ReturnableDebit {
    /// Whether the debit can still be returned, as far as the list says; the
    /// bank decides about the deadline.
    ///
    /// # Errors
    ///
    /// Why not.
    pub fn check_returnable(&self) -> Result<(), NotReturnable> {
        if self.returned {
            Err(NotReturnable::Returned)
        } else if self.details.is_business_to_business() {
            Err(NotReturnable::BusinessToBusiness)
        } else {
            Ok(())
        }
    }
}

// `Debug` is printed in logs and panics: never whom a debit paid, or its
// references.

impl fmt::Debug for DebitDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DebitDetails").field("booked_on", &self.booked_on).finish_non_exhaustive()
    }
}

impl fmt::Debug for ReturnableDebit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReturnableDebit")
            .field("details", &self.details)
            .field("returned", &self.returned)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Currency, Money};

    fn debit(code: Option<&str>) -> ReturnableDebit {
        ReturnableDebit {
            payment: HeldPayment {
                payee_name: "Sportverein".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: Money::from_minor(4_990, Currency::EUR),
                purpose: "Beitrag".into(),
                end_to_end_reference: Some("E2E-1".into()),
            },
            details: DebitDetails {
                booked_on: Date::new(2026, 12, 1).unwrap(),
                booked_time: None,
                bank_id: Some("D-1".into()),
                transaction_code: code.map(str::to_owned),
                mandate_reference: Some("MANDAT-7".into()),
                creditor_id: None,
                value_date: None,
            },
            returned: false,
            returned_on: None,
        }
    }

    #[test]
    fn returned_and_company_debits_cant_be_returned() {
        for code in [None, Some("NDDT+105"), Some("NDDT+105+104"), Some("NDDT+105+1040+104"), Some("1040"), Some("")] {
            assert_eq!(debit(code).check_returnable(), Ok(()), "{code:?}");
        }
        for code in ["NDDT+104", "NDDT+104+1234+992", "104", "+104"] {
            assert_eq!(debit(Some(code)).check_returnable(), Err(NotReturnable::BusinessToBusiness), "{code}");
        }
        let returned = ReturnableDebit { returned: true, ..debit(None) };
        assert_eq!(returned.check_returnable(), Err(NotReturnable::Returned));
    }

    #[test]
    fn reasons_keep_their_codes() {
        assert_eq!(ReturnReason::ALL.map(ReturnReason::code), ["MD06", "MD01"]);
        for reason in ReturnReason::ALL {
            assert_eq!(ReturnReason::from_code(reason.code()), Some(reason));
        }
        assert_eq!(ReturnReason::from_code("AC04"), None);
    }

    #[test]
    fn debug_says_nothing_about_the_payment() {
        let shown = format!("{:?}", debit(Some("NDDT+105")));
        for private in ["Sportverein", "DE02", "Beitrag", "E2E-1", "D-1", "MANDAT-7"] {
            assert!(!shown.contains(private), "{shown}");
        }
    }
}
