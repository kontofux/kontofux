/* payment.rs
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

//! The parts of an outgoing payment a banking backend sends and reports
//! back: standing order schedules, the bank's Verification of Payee
//! result, the orders the bank holds (standing orders, transfers on a
//! later date) as it lists them and the rules for changing them.
//! Persisted with payment orders and sent between app and helper.

use serde::{Deserialize, Serialize};

use crate::date::Date;
use crate::money::Money;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StandingOrderPeriod {
    Weekly,
    Monthly,
}

/// When a standing order executes: every `cycle` weeks/months on
/// `execution_day` (FinTS semantics: weekday 1 (Monday) to 7, or day of
/// month 1 to 30, 97 to 99 meaning the third-, second- and last day of the
/// month; see `sepa::validate_schedule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingOrderSchedule {
    pub period: StandingOrderPeriod,
    pub cycle: u8,
    pub execution_day: u8,
    pub first_execution: Option<Date>,
    pub last_execution: Option<Date>,
}

/// Result of the bank's Verification of Payee check for a payment order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PayeeVerification {
    Match,
    /// The name nearly matched; the bank suggested the registered name.
    CloseMatch {
        suggested_name: Option<String>,
    },
    NoMatch,
    /// The payee's bank could not perform the check.
    NotPossible,
    /// The bank reported no deviation, but no single result either: it may
    /// not compare names yet. Not a verified match.
    NoDeviationReported,
}

/// Where an instant transfer stands after the bank accepted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstantStatus {
    /// The money is on the payee's account.
    Executed,
    /// Still being processed when the backend stopped asking.
    InProcess,
    /// It failed after the bank had accepted it: the money comes back.
    Failed,
}

/// What an order the bank holds pays, as the bank lists it: the payee, the
/// amount and the texts as they were sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldPayment {
    pub payee_name: String,
    /// Normalized (no spaces, upper case).
    pub payee_iban: String,
    pub payee_bic: Option<String>,
    /// Always positive.
    pub amount: Money,
    pub purpose: String,
    pub end_to_end_reference: Option<String>,
}

/// A standing order the bank holds, as it listed it: what a change,
/// suspension or deletion of it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldStandingOrder {
    /// The backend's reference of the order, opaque to the app: what the
    /// backend needs to name the order to the bank.
    pub backend_ref: String,
    pub payment: HeldPayment,
    pub schedule: StandingOrderSchedule,
}

/// A transfer on a later date the bank holds, as it listed it: what a
/// change or deletion of it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldTransfer {
    /// The backend's reference of the transfer, as for a
    /// [`HeldStandingOrder`].
    pub backend_ref: String,
    pub payment: HeldPayment,
    pub execution_date: Date,
}

/// The most executions of a standing order one suspension may skip.
pub const MAX_SUSPENDED_EXECUTIONS: u8 = 99;

/// Which executions of a standing order a suspension skips, from the next
/// one on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StandingOrderSuspension {
    /// The next `n` executions (1 to [`MAX_SUSPENDED_EXECUTIONS`]).
    Executions(u8),
    /// Every execution up to and including this date.
    Until(Date),
}

impl StandingOrderSuspension {
    /// Whether the suspension is one a bank can be asked for.
    pub fn is_valid(self) -> bool {
        match self {
            Self::Executions(count) => (1..=MAX_SUSPENDED_EXECUTIONS).contains(&count),
            Self::Until(_) => true,
        }
    }
}

/// A part of a standing order a change may touch, where the bank says
/// which it lets change ([`StandingOrderChangeRules`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StandingOrderPart {
    PayeeName,
    /// The payee's IBAN and BIC.
    PayeeAccount,
    Amount,
    Purpose,
    FirstExecution,
    /// Weekly or monthly.
    Period,
    /// Every how many weeks or months.
    Cycle,
    ExecutionDay,
    LastExecution,
}

/// What the bank lets a change of a standing order touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingOrderChangeRules {
    pub payee_name: bool,
    pub payee_account: bool,
    pub amount: bool,
    pub purpose: bool,
    pub first_execution: bool,
    pub period: bool,
    pub cycle: bool,
    pub execution_day: bool,
    pub last_execution: bool,
}

impl StandingOrderChangeRules {
    /// Whether the bank lets a change touch `part`.
    pub fn allows(&self, part: StandingOrderPart) -> bool {
        match part {
            StandingOrderPart::PayeeName => self.payee_name,
            StandingOrderPart::PayeeAccount => self.payee_account,
            StandingOrderPart::Amount => self.amount,
            StandingOrderPart::Purpose => self.purpose,
            StandingOrderPart::FirstExecution => self.first_execution,
            StandingOrderPart::Period => self.period,
            StandingOrderPart::Cycle => self.cycle,
            StandingOrderPart::ExecutionDay => self.execution_day,
            StandingOrderPart::LastExecution => self.last_execution,
        }
    }

    /// The first part a change of `held` to `payment` on `schedule` touches
    /// that the bank doesn't let change, if any.
    pub fn refused_part(
        &self,
        held: &HeldStandingOrder,
        payment: &HeldPayment,
        schedule: &StandingOrderSchedule,
    ) -> Option<StandingOrderPart> {
        self.refused_payment_part(&held.payment, payment).or_else(|| {
            let (before, now) = (&held.schedule, schedule);
            let changed = [
                (StandingOrderPart::FirstExecution, before.first_execution != now.first_execution),
                (StandingOrderPart::Period, before.period != now.period),
                (StandingOrderPart::Cycle, before.cycle != now.cycle),
                (StandingOrderPart::ExecutionDay, before.execution_day != now.execution_day),
                (StandingOrderPart::LastExecution, before.last_execution != now.last_execution),
            ];
            self.first_refused(changed)
        })
    }

    /// The first part of what a standing order pays that a change from
    /// `before` to `now` touches and the bank doesn't let change, if any.
    pub fn refused_payment_part(&self, before: &HeldPayment, now: &HeldPayment) -> Option<StandingOrderPart> {
        let changed = [
            (StandingOrderPart::PayeeName, before.payee_name != now.payee_name),
            (StandingOrderPart::PayeeAccount, before.payee_iban != now.payee_iban || before.payee_bic != now.payee_bic),
            (StandingOrderPart::Amount, before.amount != now.amount),
            (StandingOrderPart::Purpose, before.purpose != now.purpose),
        ];
        self.first_refused(changed)
    }

    fn first_refused<const N: usize>(&self, changed: [(StandingOrderPart, bool); N]) -> Option<StandingOrderPart> {
        changed.into_iter().find(|(part, changed)| *changed && !self.allows(*part)).map(|(part, _)| part)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::Currency;

    fn held() -> HeldStandingOrder {
        HeldStandingOrder {
            backend_ref: "STO-1".into(),
            payment: HeldPayment {
                payee_name: "Hausverwaltung".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: Money::from_minor(75_000, Currency::EUR),
                purpose: "Miete".into(),
                end_to_end_reference: None,
            },
            schedule: StandingOrderSchedule {
                period: StandingOrderPeriod::Monthly,
                cycle: 1,
                execution_day: 1,
                first_execution: Date::new(2026, 1, 1),
                last_execution: None,
            },
        }
    }

    fn only(part: StandingOrderPart) -> StandingOrderChangeRules {
        let all = StandingOrderChangeRules {
            payee_name: false,
            payee_account: false,
            amount: false,
            purpose: false,
            first_execution: false,
            period: false,
            cycle: false,
            execution_day: false,
            last_execution: false,
        };
        match part {
            StandingOrderPart::Amount => StandingOrderChangeRules { amount: true, ..all },
            StandingOrderPart::ExecutionDay => StandingOrderChangeRules { execution_day: true, ..all },
            _ => all,
        }
    }

    #[test]
    fn a_change_may_touch_only_what_the_bank_lets_change() {
        let held = held();
        let mut payment = held.payment.clone();
        payment.amount = Money::from_minor(78_000, Currency::EUR);
        let rules = only(StandingOrderPart::Amount);
        assert_eq!(rules.refused_part(&held, &payment, &held.schedule), None);

        let mut schedule = held.schedule.clone();
        schedule.execution_day = 15;
        assert_eq!(rules.refused_part(&held, &payment, &schedule), Some(StandingOrderPart::ExecutionDay));
        assert_eq!(only(StandingOrderPart::ExecutionDay).refused_part(&held, &held.payment, &schedule), None);

        payment.payee_bic = Some("BYLADEM1001".into());
        assert_eq!(rules.refused_part(&held, &payment, &held.schedule), Some(StandingOrderPart::PayeeAccount));
    }

    #[test]
    fn the_payment_parts_are_checked_on_their_own() {
        let held = held();
        let mut payment = held.payment.clone();
        payment.purpose = "Miete und Garage".into();
        let rules = only(StandingOrderPart::Amount);
        assert_eq!(rules.refused_payment_part(&held.payment, &payment), Some(StandingOrderPart::Purpose));
        payment.purpose = held.payment.purpose.clone();
        payment.amount = Money::from_minor(1, Currency::EUR);
        assert_eq!(rules.refused_payment_part(&held.payment, &payment), None);
    }

    #[test]
    fn a_suspension_skips_one_to_ninety_nine_executions() {
        assert!(!StandingOrderSuspension::Executions(0).is_valid());
        assert!(StandingOrderSuspension::Executions(1).is_valid());
        assert!(StandingOrderSuspension::Executions(99).is_valid());
        assert!(!StandingOrderSuspension::Executions(100).is_valid());
    }
}
