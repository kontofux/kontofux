/* payments.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Outgoing payments: checking what the user entered, the lifecycle of a
//! [`PaymentOrder`], and matching sent orders with the bookings a later
//! sync or statement import brings.
//!
//! Money leaves the account here, so the rules are strict:
//!
//! - A [`PaymentOrder`] is made only by [`PaymentOrder::validate_draft`]
//!   (or read back from the database), and what the user reviewed — payee,
//!   IBAN, BIC, amount, purpose, reference, dates, schedule — can't be
//!   changed afterwards: the fields are private, and the only changes are
//!   the id reserved before the review ([`Database::reserve_payment_order_id`],
//!   so the banking backend can name the order in its own record) and the
//!   lifecycle below. What is sent is therefore exactly what was validated.
//! - An order is stored as [`PaymentOrderState::Sending`] — with its
//!   end-to-end reference — and saved *before* it is handed to the bank. A crash or a lost connection
//!   therefore always leaves a visible record ([`Database::recover_interrupted_payments`]
//!   turns a leftover `Sending` into `Unknown`).
//! - Nothing here ever sends or re-sends anything. An order whose outcome
//!   is unknown stays [`PaymentOrderState::Unknown`] until a booking with
//!   its end-to-end reference shows it was executed
//!   ([`Database::reconcile_payment_orders`]) or the user resolves it.
//!   [`Database::similar_orders`] finds what the user should be reminded of
//!   before sending a similar order.
//! - Every state change goes through [`PaymentOrderState::can_become`]
//!   and is recorded in the order's history, whose last entry is the
//!   order's state.

mod exemption;
mod instant;
mod login_orders;
mod returned;
mod trusted;
pub(crate) use returned::may_give_back;

pub use exemption::ExemptionList;
pub use instant::InstantReport;
pub use login_orders::{LoginOrder, LoginOrderRefusal};
pub use trusted::TrustedPayeeList;

use serde::{Deserialize, Serialize};

use crate::database::Database;
use crate::held_orders::HeldKind;
use crate::model::{
    Date, HeldPayment, InstantStatus, PayeeVerification, PaymentOrderEvent, PaymentOrderKind, PaymentOrderState,
    StandingOrderSchedule, StandingOrderSuspension, Timestamp,
};
use crate::sepa::{self, AmountError, BicError, DateError, IbanError, ScheduleError, TextError};
use crate::Transaction;
use kontofux_model::extras::{keys, Scope};
use kontofux_model::money::Money;
use kontofux_model::BankExtras;

/// Prefix of the end-to-end references Kontofux generates.
const REFERENCE_PREFIX: &str = "KFX";
/// Hex digits after the prefix of a generated reference.
const REFERENCE_DIGITS: usize = 24;

/// The account id of an order that is for none (ids start at 1).
const NO_ACCOUNT: u64 = 0;

/// Whether `reference` has the form [`generate_end_to_end_reference`]
/// gives (`KFX` and 24 upper-case hex digits). A reference the user typed
/// may start with `KFX` too (e.g. "KFX-2026-1"); only the full form is
/// taken as unique to its order.
pub(crate) fn is_generated_reference(reference: &str) -> bool {
    reference.strip_prefix(REFERENCE_PREFIX).is_some_and(|digits| {
        digits.len() == REFERENCE_DIGITS && digits.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
    })
}

/// What the user entered for a payment, before it is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentDraft {
    pub account_id: u64,
    pub kind: PaymentOrderKind,
    pub payee_name: String,
    pub payee_iban: String,
    /// Empty or `None`: no BIC (SEPA payments in the EEA don't need one).
    pub payee_bic: Option<String>,
    pub amount: Money,
    pub purpose: String,
    /// `None`: Kontofux generates one.
    pub end_to_end_reference: Option<String>,
    /// `None`: execute as soon as possible.
    pub requested_execution_date: Option<Date>,
}

/// What the bank connection supports, as far as checking a draft goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaymentRules {
    pub today: Date,
    pub instant_transfers: bool,
    pub dated_transfers: bool,
}

/// Something wrong with a [`PaymentDraft`], by field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentProblem {
    PayeeName(TextError),
    PayeeIban(IbanError),
    PayeeBic(BicError),
    Amount(AmountError),
    Purpose(TextError),
    EndToEndReference(TextError),
    ExecutionDate(DateError),
    Schedule(ScheduleError),
    /// The bank connection doesn't offer instant transfers.
    InstantUnavailable,
    /// The bank connection doesn't offer scheduled transfers.
    DatedUnavailable,
    /// Instant transfers and standing orders have no execution date.
    DateNotAllowed,
    /// A changed transfer on a later date needs its date.
    DateRequired,
    /// Suspensions and deletions of orders the bank holds aren't entered
    /// ([`PaymentOrder::for_held_order`] makes them), nor are returns of
    /// direct debits ([`PaymentOrder::for_returned_debit`]), changes of the
    /// trusted payees ([`PaymentOrder::for_trusted_payee`]) or orders on
    /// exemption orders ([`PaymentOrder::for_exemption`]).
    NotEntered,
}

/// A refused change to a payment order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentOrderError {
    UnknownOrder(u64),
    UnknownAccount(u64),
    /// The connection of an order given to a login doesn't exist, or an
    /// order for no account names none.
    UnknownConnection,
    /// Only validated orders are stored (and sent).
    NotValidated,
    /// Another stored order already uses this end-to-end reference.
    DuplicateReference,
    /// Another stored order already has the id reserved for this one.
    IdTaken,
    /// The direct debit is being returned, was returned, or may have been
    /// ([`Database::earlier_return`]).
    AlreadyReturned,
    /// Another order comes to the same, and nobody knows whether it was
    /// carried out ([`Database::open_login_order`]).
    SameOrderOpen,
    InvalidTransition {
        from: PaymentOrderState,
        to: PaymentOrderState,
    },
    /// Orders whose outcome is open (sending, unknown) can't be removed.
    StillOpen,
}

impl std::fmt::Display for PaymentOrderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownOrder(id) => write!(f, "no payment order {id}"),
            Self::UnknownAccount(id) => write!(f, "no account {id}"),
            Self::UnknownConnection => f.write_str("no bank connection for the order"),
            Self::NotValidated => f.write_str("only validated orders are stored"),
            Self::DuplicateReference => f.write_str("the end-to-end reference is already used"),
            Self::IdTaken => f.write_str("the reserved id is already used"),
            Self::AlreadyReturned => f.write_str("the direct debit is returned already, or may be"),
            Self::SameOrderOpen => f.write_str("an order that comes to the same is still open"),
            Self::InvalidTransition { from, to } => write!(f, "a payment order can't go from {from:?} to {to:?}"),
            Self::StillOpen => f.write_str("the payment order's outcome is still open"),
        }
    }
}

impl std::error::Error for PaymentOrderError {}

impl PaymentOrderState {
    /// Whether an order in this state may move to `next`:
    ///
    /// ```text
    /// Draft ⇄ Validated → Sending → Accepted | Rejected | NotSent | Unknown | Cancelled
    ///   ↘        ↘                  Unknown → Accepted | Cancelled
    ///    Cancelled  Cancelled       Rejected | NotSent | Cancelled → Accepted
    /// ```
    ///
    /// An order can never go back to `Sending`: nothing is ever sent twice.
    /// `Accepted` is final. `Rejected`, `NotSent` and `Cancelled` say that
    /// nothing was executed; only a booking that proves the opposite
    /// ([`Database::reconcile_payment_orders`]) still turns them into
    /// `Accepted`, and the order then reports the contradiction
    /// ([`PaymentOrder::executed_despite`]).
    pub fn can_become(&self, next: &PaymentOrderState) -> bool {
        use PaymentOrderState::*;
        matches!(
            (self, next),
            (Draft, Validated | Cancelled)
                | (Validated, Draft | Sending | Cancelled)
                | (Sending, Accepted | Rejected { .. } | NotSent { .. } | Unknown | Cancelled)
                | (Unknown, Accepted | Cancelled)
                | (Rejected { .. } | NotSent { .. } | Cancelled, Accepted)
        )
    }

    /// Whether the order is settled: nothing is pending for it.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Accepted | Self::Rejected { .. } | Self::NotSent { .. } | Self::Cancelled)
    }

    /// Whether the outcome of a sent order is still open.
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Sending | Self::Unknown)
    }

    /// Whether the order says nothing was executed.
    fn is_unsuccessful(&self) -> bool {
        matches!(self, Self::Rejected { .. } | Self::NotSent { .. } | Self::Cancelled)
    }
}

/// A fresh end-to-end reference: `KFX` and 24 random hex digits (96 bits),
/// so references never repeat in practice and can identify the booking.
pub fn generate_end_to_end_reference() -> String {
    let mut random = [0u8; 12];
    getrandom::fill(&mut random).expect("the operating system's random generator failed");
    let mut reference = String::from(REFERENCE_PREFIX);
    for byte in random {
        reference.push_str(&format!("{byte:02X}"));
    }
    reference
}

/// An outgoing payment (transfer or standing order) created in Kontofux.
///
/// Made only by [`PaymentOrder::validate_draft`] or read from the database;
/// its content can't change afterwards (see the module documentation).
/// Part of the on-disk format: the fields are encoded in this order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredPaymentOrder")]
pub struct PaymentOrder {
    id: u64,
    account_id: u64,
    kind: PaymentOrderKind,
    payee_name: String,
    payee_iban: String,
    payee_bic: Option<String>,
    amount: Money,
    purpose: String,
    end_to_end_reference: String,
    requested_execution_date: Option<Date>,
    payee_verification: Option<PayeeVerification>,
    payee_warning_accepted: bool,
    /// Where an instant transfer stood when the bank last said.
    instant_status: Option<InstantStatus>,
    matched_transaction_id: Option<u64>,
    created_at: Timestamp,
    /// Every state the order went through, oldest first; never empty. The
    /// last entry is the current state.
    history: Vec<PaymentOrderEvent>,
    /// What else the bank said about the order (its identification, …).
    extras: BankExtras,
}

impl std::fmt::Debug for PaymentOrder {
    /// Never whom the user pays and what, nor their tax data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaymentOrder")
            .field("id", &self.id)
            .field("account_id", &self.account_id)
            .finish_non_exhaustive()
    }
}

/// [`PaymentOrder`] as decoded, before its invariants are checked.
#[derive(Deserialize)]
pub(crate) struct StoredPaymentOrder {
    pub(crate) id: u64,
    pub(crate) account_id: u64,
    pub(crate) kind: PaymentOrderKind,
    pub(crate) payee_name: String,
    pub(crate) payee_iban: String,
    pub(crate) payee_bic: Option<String>,
    pub(crate) amount: Money,
    pub(crate) purpose: String,
    pub(crate) end_to_end_reference: String,
    pub(crate) requested_execution_date: Option<Date>,
    pub(crate) payee_verification: Option<PayeeVerification>,
    pub(crate) payee_warning_accepted: bool,
    /// Where an instant transfer stood when the bank last said.
    pub(crate) instant_status: Option<InstantStatus>,
    pub(crate) matched_transaction_id: Option<u64>,
    pub(crate) created_at: Timestamp,
    pub(crate) history: Vec<PaymentOrderEvent>,
    pub(crate) extras: BankExtras,
}

impl TryFrom<StoredPaymentOrder> for PaymentOrder {
    type Error = &'static str;

    fn try_from(stored: StoredPaymentOrder) -> Result<Self, Self::Error> {
        if stored.history.is_empty() {
            return Err("a payment order without history");
        }
        Ok(Self {
            id: stored.id,
            account_id: stored.account_id,
            kind: stored.kind,
            payee_name: stored.payee_name,
            payee_iban: stored.payee_iban,
            payee_bic: stored.payee_bic,
            amount: stored.amount,
            purpose: stored.purpose,
            end_to_end_reference: stored.end_to_end_reference,
            requested_execution_date: stored.requested_execution_date,
            payee_verification: stored.payee_verification,
            payee_warning_accepted: stored.payee_warning_accepted,
            instant_status: stored.instant_status,
            matched_transaction_id: stored.matched_transaction_id,
            created_at: stored.created_at,
            history: stored.history,
            extras: stored.extras,
        })
    }
}

impl PaymentOrder {
    /// Checks a draft and turns it into a validated order (id 0 until it is
    /// stored), or lists everything wrong with it. `end_to_end_reference`
    /// is used if the user didn't choose one (see
    /// [`generate_end_to_end_reference`]).
    pub fn validate_draft(
        draft: &PaymentDraft,
        rules: PaymentRules,
        generated_reference: impl FnOnce() -> String,
        now: Timestamp,
    ) -> Result<PaymentOrder, Vec<PaymentProblem>> {
        let mut problems = Vec::new();
        let mut check = |result: Result<(), PaymentProblem>| {
            if let Err(problem) = result {
                problems.push(problem);
            }
        };

        let payee_name = sepa::validate_name(&draft.payee_name).map_err(PaymentProblem::PayeeName);
        let payee_iban = sepa::validate_iban(&draft.payee_iban).map_err(PaymentProblem::PayeeIban);
        let payee_bic = match draft.payee_bic.as_deref().map(str::trim).filter(|bic| !bic.is_empty()) {
            Some(bic) => sepa::validate_bic(bic).map(Some).map_err(PaymentProblem::PayeeBic),
            None => Ok(None),
        };
        let amount = sepa::validate_amount(draft.amount).map_err(PaymentProblem::Amount);
        let purpose = sepa::validate_purpose(&draft.purpose).map_err(PaymentProblem::Purpose);
        let reference = match draft.end_to_end_reference.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            Some(reference) => {
                sepa::validate_end_to_end_reference(reference).map(Some).map_err(PaymentProblem::EndToEndReference)
            }
            None => Ok(None),
        };
        check(payee_name.as_ref().map(|_| ()).map_err(|p| *p));
        check(payee_iban.as_ref().map(|_| ()).map_err(|p| *p));
        check(payee_bic.as_ref().map(|_| ()).map_err(|p| *p));
        check(amount.map(|_| ()));
        check(purpose.as_ref().map(|_| ()).map_err(|p| *p));
        check(reference.as_ref().map(|_| ()).map_err(|p| *p));
        check(check_kind(draft, rules));

        if !problems.is_empty() {
            return Err(problems);
        }
        let (Ok(payee_name), Ok(payee_iban), Ok(payee_bic), Ok(amount), Ok(purpose), Ok(reference)) =
            (payee_name, payee_iban, payee_bic, amount, purpose, reference)
        else {
            unreachable!("every error was collected above");
        };
        // The bank knows the BIC of the accounts it takes internal transfers
        // to, and refuses another one than its own.
        let payee_bic = payee_bic.filter(|_| draft.kind != PaymentOrderKind::InternalTransfer);
        Ok(PaymentOrder {
            id: 0,
            account_id: draft.account_id,
            kind: draft.kind.clone(),
            payee_name,
            payee_iban,
            payee_bic,
            amount,
            purpose,
            end_to_end_reference: reference.unwrap_or_else(generated_reference),
            requested_execution_date: draft.requested_execution_date,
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

    /// The order that suspends or deletes an order the bank holds: `kind`
    /// is [`PaymentOrderKind::StandingOrderSuspension`],
    /// [`PaymentOrderKind::StandingOrderDeletion`] or
    /// [`PaymentOrderKind::ScheduledTransferDeletion`]. Its payee, amount,
    /// texts and date are the held order's as the bank listed them, for the
    /// user to see what goes; nothing of them is sent but the backend's
    /// reference of the order. Validated, like an order
    /// [`PaymentOrder::validate_draft`] made.
    ///
    /// # Errors
    ///
    /// [`PaymentProblem::NotEntered`] for any other kind, or a suspension
    /// no bank can be asked for; [`PaymentProblem::ExecutionDate`] for a
    /// dated deletion or a suspension until a date, if the date isn't after
    /// `today` or is too far ahead.
    pub fn for_held_order(
        account_id: u64,
        kind: PaymentOrderKind,
        today: Date,
        now: Timestamp,
    ) -> Result<PaymentOrder, PaymentProblem> {
        let (payment, date): (&HeldPayment, Option<Date>) = match &kind {
            PaymentOrderKind::StandingOrderSuspension { held, suspension } if suspension.is_valid() => {
                if let StandingOrderSuspension::Until(date) = suspension {
                    sepa::validate_execution_date(*date, today).map_err(PaymentProblem::ExecutionDate)?;
                }
                (&held.payment, None)
            }
            PaymentOrderKind::StandingOrderDeletion { held, effective } => {
                if let Some(date) = effective {
                    sepa::validate_execution_date(*date, today).map_err(PaymentProblem::ExecutionDate)?;
                }
                (&held.payment, None)
            }
            PaymentOrderKind::ScheduledTransferDeletion { held } => (&held.payment, Some(held.execution_date)),
            _ => return Err(PaymentProblem::NotEntered),
        };
        let payment = payment.clone();
        Ok(PaymentOrder {
            id: 0,
            account_id,
            kind,
            payee_name: payment.payee_name,
            payee_iban: payment.payee_iban,
            payee_bic: payment.payee_bic,
            amount: payment.amount,
            purpose: payment.purpose,
            end_to_end_reference: payment.end_to_end_reference.unwrap_or_else(|| sepa::NOT_PROVIDED.to_owned()),
            requested_execution_date: date,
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

    /// The id in the database; 0 until the order is stored, or an id was
    /// reserved for it ([`Database::reserve_payment_order_id`]).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The [`crate::Account`] the money leaves from; 0 for an order that is
    /// for none ([`Self::is_without_account`]).
    pub fn account_id(&self) -> u64 {
        self.account_id
    }

    pub fn kind(&self) -> &PaymentOrderKind {
        &self.kind
    }

    pub fn payee_name(&self) -> &str {
        &self.payee_name
    }

    /// Normalized: upper case, no spaces.
    pub fn payee_iban(&self) -> &str {
        &self.payee_iban
    }

    pub fn payee_bic(&self) -> Option<&str> {
        self.payee_bic.as_deref()
    }

    /// Always positive; the direction is implied.
    pub fn amount(&self) -> Money {
        self.amount
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    /// SEPA end-to-end reference, fixed before sending so the order can be
    /// matched against the resulting booking. Unique among Kontofux's
    /// orders unless the user chose it.
    pub fn end_to_end_reference(&self) -> &str {
        &self.end_to_end_reference
    }

    /// `None`: as soon as possible.
    pub fn requested_execution_date(&self) -> Option<Date> {
        self.requested_execution_date
    }

    /// The bank's Verification of Payee result, once known.
    pub fn payee_verification(&self) -> Option<&PayeeVerification> {
        self.payee_verification.as_ref()
    }

    /// The user chose to send although the bank warned that the payee name
    /// doesn't (fully) match the account.
    pub fn payee_warning_accepted(&self) -> bool {
        self.payee_warning_accepted
    }

    /// Where an instant transfer stood after the bank accepted it: `Failed`
    /// means the money never moved, although the order is `Accepted`.
    pub fn instant_status(&self) -> Option<InstantStatus> {
        self.instant_status
    }

    /// What else the bank said about the order.
    pub fn extras(&self) -> &BankExtras {
        &self.extras
    }

    /// The booking this order resulted in, once a sync or import found it.
    pub fn matched_transaction_id(&self) -> Option<u64> {
        self.matched_transaction_id
    }

    pub fn created_at(&self) -> Timestamp {
        self.created_at
    }

    /// Every state the order went through, oldest first.
    pub fn history(&self) -> &[PaymentOrderEvent] {
        &self.history
    }

    /// When it was last handed to the bank; of one a restore settled before
    /// that ([`Database::settle_after_restore`]) when that was.
    pub(crate) fn sent_at(&self) -> Timestamp {
        let sent = self.history.iter().rev().find(|event| event.state == PaymentOrderState::Sending);
        sent.or(self.history.last()).map_or(self.created_at, |event| event.at)
    }

    /// The current state: the last entry of the history.
    pub fn state(&self) -> &PaymentOrderState {
        &self.history.last().expect("a payment order's history is never empty").state
    }

    /// The standing order schedule, for standing order kinds: the one the
    /// order sets up, or that of the order it suspends or deletes.
    pub fn schedule(&self) -> Option<&StandingOrderSchedule> {
        match &self.kind {
            PaymentOrderKind::StandingOrder(schedule) | PaymentOrderKind::StandingOrderChange { schedule, .. } => {
                Some(schedule)
            }
            PaymentOrderKind::StandingOrderSuspension { held, .. }
            | PaymentOrderKind::StandingOrderDeletion { held, .. } => Some(&held.schedule),
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => None,
        }
    }

    /// The list of orders the account's bank holds that the order may
    /// change, once it is sent.
    fn changes_held_orders(&self) -> Option<HeldKind> {
        match &self.kind {
            PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. } => Some(HeldKind::StandingOrders),
            PaymentOrderKind::ScheduledTransferChange { .. } | PaymentOrderKind::ScheduledTransferDeletion { .. } => {
                Some(HeldKind::ScheduledTransfers)
            }
            PaymentOrderKind::Transfer | PaymentOrderKind::InternalTransfer => {
                self.requested_execution_date.map(|_| HeldKind::ScheduledTransfers)
            }
            PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => None,
        }
    }

    /// Whether the order is a single transfer (not a standing order, not a
    /// change of an order the bank holds, not several transfers).
    pub fn is_transfer(&self) -> bool {
        match &self.kind {
            PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer | PaymentOrderKind::InternalTransfer => true,
            PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. }
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => false,
        }
    }

    /// Whether the order pays someone: one or several transfers, a standing
    /// order or a change of either (not a suspension, a deletion, the return
    /// of a direct debit or an order without a payment).
    pub fn pays(&self) -> bool {
        match &self.kind {
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. } => true,
            PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => false,
        }
    }

    /// The connection of an order given to a login rather than for an
    /// account ([`PaymentOrderKind::Other`]).
    pub fn login_connection(&self) -> Option<u64> {
        match &self.kind {
            PaymentOrderKind::Other(other) => other.connection_id,
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. }
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_) => None,
        }
    }

    /// Whether the order was given to a login rather than for an account
    /// ([`PaymentOrderKind::Other`]), also when that login's connection is
    /// gone.
    pub fn is_for_login(&self) -> bool {
        matches!(self.kind, PaymentOrderKind::Other(_))
    }

    /// Whether the order names no account: only one without a payment may.
    pub fn is_without_account(&self) -> bool {
        self.account_id == NO_ACCOUNT && self.is_for_login()
    }

    /// Whether removing the account `account_id` removes the order: not one
    /// given to a login, which stays without the account (also when its
    /// connection was removed before).
    pub(crate) fn goes_with_account(&self, account_id: u64) -> bool {
        self.account_id == account_id && !self.is_for_login()
    }

    /// The bookings the payments of a collective order were matched with.
    pub(crate) fn collective_matches(&self) -> impl Iterator<Item = u64> + '_ {
        let payments = match &self.kind {
            PaymentOrderKind::CollectiveTransfer { payments, .. } => payments.as_slice(),
            _ => &[],
        };
        payments.iter().filter_map(|payment| payment.matched_transaction_id)
    }

    /// The booking of the direct debit the order returns, if known.
    pub(crate) fn returned_transaction(&self) -> Option<u64> {
        match &self.kind {
            PaymentOrderKind::DirectDebitReturn(debit) => debit.transaction,
            _ => None,
        }
    }

    /// Everything the order pays: one payment, or each of several; nothing
    /// for one that doesn't pay.
    fn payments(&self) -> Vec<Paid<'_>> {
        match &self.kind {
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::InternalTransfer => vec![Paid {
                name: &self.payee_name,
                iban: &self.payee_iban,
                bic: self.payee_bic.as_deref(),
                amount: self.amount,
                booking: self.matched_transaction_id,
            }],
            // The one booking of the total pays nobody in particular.
            PaymentOrderKind::CollectiveTransfer { payments, .. } => payments
                .iter()
                .map(|one| Paid {
                    name: &one.payment.payee_name,
                    iban: &one.payment.payee_iban,
                    bic: one.payment.payee_bic.as_deref(),
                    amount: one.payment.amount,
                    booking: one.matched_transaction_id,
                })
                .collect(),
            PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => Vec::new(),
        }
    }

    /// The order the bank holds that this order acts on, if any.
    fn held_target(&self) -> Option<HeldTarget<'_>> {
        match &self.kind {
            PaymentOrderKind::StandingOrderChange { held, .. }
            | PaymentOrderKind::StandingOrderSuspension { held, .. }
            | PaymentOrderKind::StandingOrderDeletion { held, .. } => {
                Some(HeldTarget::StandingOrder(&held.backend_ref))
            }
            PaymentOrderKind::ScheduledTransferChange { held }
            | PaymentOrderKind::ScheduledTransferDeletion { held } => {
                Some(HeldTarget::ScheduledTransfer(&held.backend_ref))
            }
            PaymentOrderKind::Transfer
            | PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::StandingOrder(_)
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => None,
        }
    }

    /// Whether this order sets up an order the bank then holds as `target`
    /// says (a standing order, a transfer on a later date): its id isn't
    /// known to Kontofux.
    fn sets_up(&self, target: HeldTarget<'_>) -> bool {
        match &self.kind {
            PaymentOrderKind::StandingOrder(_) => matches!(target, HeldTarget::StandingOrder(_)),
            PaymentOrderKind::Transfer => {
                matches!(target, HeldTarget::ScheduledTransfer(_)) && self.requested_execution_date.is_some()
            }
            PaymentOrderKind::InstantTransfer
            | PaymentOrderKind::StandingOrderChange { .. }
            | PaymentOrderKind::StandingOrderSuspension { .. }
            | PaymentOrderKind::StandingOrderDeletion { .. }
            | PaymentOrderKind::ScheduledTransferChange { .. }
            | PaymentOrderKind::ScheduledTransferDeletion { .. }
            | PaymentOrderKind::InternalTransfer
            | PaymentOrderKind::CollectiveTransfer { .. }
            | PaymentOrderKind::DirectDebitReturn(_)
            | PaymentOrderKind::Other(_) => false,
        }
    }

    /// If the order was recorded as not executed (rejected, not sent,
    /// cancelled) and a booking later proved it was executed: that earlier
    /// state. The user must be told — they may have sent it again.
    pub fn executed_despite(&self) -> Option<&PaymentOrderState> {
        let [.., before, last] = self.history.as_slice() else { return None };
        (last.state == PaymentOrderState::Accepted && before.state.is_unsuccessful()).then_some(&before.state)
    }

    /// Moves the order to `next` and records it, if the lifecycle allows
    /// it (see [`PaymentOrderState::can_become`]).
    fn transition(&mut self, next: PaymentOrderState, at: Timestamp) -> Result<(), PaymentOrderError> {
        if !self.state().can_become(&next) {
            return Err(PaymentOrderError::InvalidTransition { from: self.state().clone(), to: next });
        }
        self.history.push(PaymentOrderEvent { at, state: next });
        Ok(())
    }

    /// Whether this order acts on the order the bank holds that `stored`
    /// set up or acted on before, so that it may carry the same end-to-end
    /// reference: this changes, suspends or deletes an order the bank
    /// holds, `stored` is of the same account, and if `stored` acted on a
    /// held order too, on the same one. A creation doesn't know the bank's
    /// id; its reference, generated for it alone, is what the bank's order
    /// carries.
    fn acts_on_same_held_order(&self, stored: &PaymentOrder) -> bool {
        let Some(target) = self.held_target() else { return false };
        self.account_id == stored.account_id
            && match stored.held_target() {
                Some(stored_target) => stored_target == target,
                None => stored.sets_up(target),
            }
    }

    /// Whether `other` is about the same payment as far as a double payment
    /// goes: both pay, from the same account, to the same IBAN, the same
    /// amount. Of several transfers in one order, any.
    fn resembles(&self, other: &PaymentOrder) -> bool {
        let others = other.payments();
        self.account_id == other.account_id
            && self.payments().iter().any(|paid| others.iter().any(|other| paid.resembles(other)))
    }

    /// Whether the order carries the end-to-end reference of someone else's
    /// payment: the direct debit it returns.
    fn has_foreign_reference(&self) -> bool {
        matches!(self.kind, PaymentOrderKind::DirectDebitReturn(_))
    }
}

/// One payment of an order, and its booking once that is known.
struct Paid<'a> {
    name: &'a str,
    iban: &'a str,
    bic: Option<&'a str>,
    amount: Money,
    booking: Option<u64>,
}

impl Paid<'_> {
    /// The same amount to the same IBAN; two without one aren't the same.
    fn resembles(&self, other: &Paid<'_>) -> bool {
        !self.iban.is_empty() && self.iban == other.iban && self.amount == other.amount
    }

    /// Whether `tx`, the booking, says who it went to as well as the order
    /// does, or keeps it already.
    fn is_known_to(&self, tx: &Transaction) -> bool {
        let same_iban = |iban: &str| sepa::normalize_iban(iban) == self.iban;
        let said = !tx.counterparty.trim().is_empty()
            && tx.counterparty_iban.as_deref().is_some_and(same_iban)
            && (self.bic.is_none() || tx.counterparty_bic.is_some());
        said || tx.extras.text(keys::ORDER_PAYEE_IBAN).is_some()
    }
}

/// The order the bank holds that an order acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldTarget<'a> {
    StandingOrder(&'a str),
    ScheduledTransfer(&'a str),
}

/// The kind-specific rules: instant/dated availability, dates, schedules.
fn check_kind(draft: &PaymentDraft, rules: PaymentRules) -> Result<(), PaymentProblem> {
    match &draft.kind {
        PaymentOrderKind::Transfer => match draft.requested_execution_date {
            Some(_) if !rules.dated_transfers => Err(PaymentProblem::DatedUnavailable),
            Some(date) => {
                sepa::validate_execution_date(date, rules.today).map(|_| ()).map_err(PaymentProblem::ExecutionDate)
            }
            None => Ok(()),
        },
        PaymentOrderKind::ScheduledTransferChange { .. } => match draft.requested_execution_date {
            Some(date) => {
                sepa::validate_execution_date(date, rules.today).map(|_| ()).map_err(PaymentProblem::ExecutionDate)
            }
            None => Err(PaymentProblem::DateRequired),
        },
        PaymentOrderKind::StandingOrderSuspension { .. }
        | PaymentOrderKind::StandingOrderDeletion { .. }
        | PaymentOrderKind::ScheduledTransferDeletion { .. }
        | PaymentOrderKind::DirectDebitReturn(_)
        // Not entered yet: Kontofux only keeps those of a later version.
        | PaymentOrderKind::CollectiveTransfer { .. }
        | PaymentOrderKind::Other(_) => Err(PaymentProblem::NotEntered),
        PaymentOrderKind::InstantTransfer if !rules.instant_transfers => Err(PaymentProblem::InstantUnavailable),
        PaymentOrderKind::InstantTransfer
        | PaymentOrderKind::InternalTransfer
        | PaymentOrderKind::StandingOrder(_)
        | PaymentOrderKind::StandingOrderChange { .. }
            if draft.requested_execution_date.is_some() =>
        {
            Err(PaymentProblem::DateNotAllowed)
        }
        PaymentOrderKind::InstantTransfer | PaymentOrderKind::InternalTransfer => Ok(()),
        PaymentOrderKind::StandingOrder(schedule) => {
            sepa::validate_schedule(schedule, rules.today, true).map_err(PaymentProblem::Schedule)
        }
        PaymentOrderKind::StandingOrderChange { schedule, effective, .. } => {
            sepa::validate_schedule(schedule, rules.today, false).map_err(PaymentProblem::Schedule)?;
            match effective {
                Some(date) => {
                    sepa::validate_execution_date(*date, rules.today).map(|_| ()).map_err(PaymentProblem::ExecutionDate)
                }
                None => Ok(()),
            }
        }
    }
}

/// What the bank (or the attempt to reach it) said about a sent order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentOutcome {
    /// `Accepted`, `Rejected`, `NotSent`, `Unknown` or `Cancelled`.
    pub state: PaymentOrderState,
    pub payee_verification: Option<PayeeVerification>,
    pub payee_warning_accepted: bool,
    /// Where an instant transfer stands, if the bank said (only with
    /// `Accepted`).
    pub instant_status: Option<InstantStatus>,
    /// What else the bank said about the order.
    pub extras: BankExtras,
}

/// What [`Database::reconcile_payment_orders`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciliation {
    /// The orders matched with their booking now.
    pub matched: Vec<u64>,
    /// Those of them that were recorded as not executed (see
    /// [`PaymentOrder::executed_despite`]): the user must be warned.
    pub executed_despite: Vec<u64>,
}

/// How long after an accepted order a similar one is worth a reminder.
const RECENT_ORDER_SECONDS: i64 = 24 * 60 * 60;

impl Database {
    /// The stored payment orders, newest first.
    pub fn payment_orders(&self) -> impl Iterator<Item = &PaymentOrder> {
        self.payment_orders.iter().rev()
    }

    pub fn payment_order(&self, id: u64) -> Option<&PaymentOrder> {
        self.payment_orders.iter().find(|order| order.id == id)
    }

    /// Reserves the id `order` will be stored under, so the banking backend
    /// can name the order before it is stored (the backend's record of
    /// orders, see `kontofux_banking_app::orders`). Only for a validated
    /// order; an order that has one keeps it. Returns the id.
    pub fn reserve_payment_order_id(&mut self, order: &mut PaymentOrder) -> Result<u64, PaymentOrderError> {
        if *order.state() != PaymentOrderState::Validated {
            return Err(PaymentOrderError::NotValidated);
        }
        if order.id == 0 {
            order.id = crate::database::allocate_id(
                &mut self.next_ids.payment_order,
                self.payment_orders.iter().map(|o| o.id),
            );
        }
        Ok(order.id)
    }

    /// Whether `order` can't be stored for its end-to-end reference: it has
    /// the form of a generated one, which must identify its booking, and a
    /// stored order has it. A reference the user chose (e.g. an invoice
    /// number) may repeat. A change, suspension or deletion of an order the
    /// bank holds keeps the reference the bank has for it, and the return of
    /// a direct debit has the debit's.
    pub fn is_reference_taken(&self, order: &PaymentOrder) -> bool {
        order.end_to_end_reference.starts_with(REFERENCE_PREFIX)
            && !order.has_foreign_reference()
            && self.payment_orders.iter().filter(|stored| !stored.has_foreign_reference()).any(|stored| {
                stored.end_to_end_reference == order.end_to_end_reference && !order.acts_on_same_held_order(stored)
            })
    }

    /// Stores a validated order as `Sending` (it is about to be sent) and
    /// returns its id: the one reserved for it, else a new one. The caller
    /// must save the database before sending.
    pub fn add_payment_order(&mut self, mut order: PaymentOrder, at: Timestamp) -> Result<u64, PaymentOrderError> {
        if *order.state() != PaymentOrderState::Validated {
            return Err(PaymentOrderError::NotValidated);
        }
        let connection = order.login_connection().and_then(|id| self.bank_connection(id));
        if order.is_for_login() && connection.is_none() {
            return Err(PaymentOrderError::UnknownConnection);
        }
        if !order.is_without_account() && self.account(order.account_id).is_none() {
            return Err(PaymentOrderError::UnknownAccount(order.account_id));
        }
        if order.id != 0 && self.payment_orders.iter().any(|stored| stored.id == order.id) {
            return Err(PaymentOrderError::IdTaken);
        }
        if self.is_reference_taken(&order) {
            return Err(PaymentOrderError::DuplicateReference);
        }
        if self.is_returned_again(&order) {
            return Err(PaymentOrderError::AlreadyReturned);
        }
        if self.open_login_order(&order).is_some() {
            return Err(PaymentOrderError::SameOrderOpen);
        }
        order.transition(PaymentOrderState::Sending, at)?;
        if order.id == 0 {
            order.id = crate::database::allocate_id(
                &mut self.next_ids.payment_order,
                self.payment_orders.iter().map(|o| o.id),
            );
        }
        let id = order.id;
        self.payment_orders.push(order);
        self.outdate_lists_changed_by(id);
        Ok(id)
    }

    /// Marks the list of held orders outdated that the order `id` may have
    /// changed. Nothing takes that back when the bank refuses the order: what
    /// else made the list outdated isn't kept, and the next one read is right
    /// either way.
    fn outdate_lists_changed_by(&mut self, id: u64) {
        let changed = self.payment_order(id).and_then(|order| Some((order.account_id, order.changes_held_orders()?)));
        if let Some((account_id, kind)) = changed {
            self.outdate_held_orders(account_id, kind);
        }
    }

    fn payment_order_mut(&mut self, id: u64) -> Result<&mut PaymentOrder, PaymentOrderError> {
        self.payment_orders.iter_mut().find(|order| order.id == id).ok_or(PaymentOrderError::UnknownOrder(id))
    }

    /// Records what happened to a sent order.
    pub fn record_payment_outcome(
        &mut self,
        id: u64,
        outcome: PaymentOutcome,
        at: Timestamp,
    ) -> Result<(), PaymentOrderError> {
        let order = self.payment_order_mut(id)?;
        if *order.state() != PaymentOrderState::Sending {
            return Err(PaymentOrderError::InvalidTransition { from: order.state().clone(), to: outcome.state });
        }
        order.transition(outcome.state, at)?;
        if outcome.payee_verification.is_some() {
            order.payee_verification = outcome.payee_verification;
        }
        order.payee_warning_accepted |= outcome.payee_warning_accepted;
        if *order.state() == PaymentOrderState::Accepted {
            order.instant_status = outcome.instant_status;
        }
        order.extras = order.extras.updated(Scope::Order, &outcome.extras);
        // Again: a sync may have read the list meanwhile, before the bank had
        // the order.
        if matches!(order.state(), PaymentOrderState::Accepted | PaymentOrderState::Unknown) {
            self.outdate_lists_changed_by(id);
        }
        Ok(())
    }

    /// The user checked their account: an order with an unknown outcome
    /// was `executed` (→ `Accepted`) or not (→ `Cancelled`).
    pub fn resolve_unknown_payment(&mut self, id: u64, executed: bool, at: Timestamp) -> Result<(), PaymentOrderError> {
        let order = self.payment_order_mut(id)?;
        let next = if executed { PaymentOrderState::Accepted } else { PaymentOrderState::Cancelled };
        if *order.state() != PaymentOrderState::Unknown {
            return Err(PaymentOrderError::InvalidTransition { from: order.state().clone(), to: next });
        }
        order.transition(next, at)
    }

    /// The banking backend reports that the bank accepted the order: an
    /// order whose outcome was open (sending, unknown) or that was recorded
    /// as not executed becomes `Accepted`. Returns whether it changed (an
    /// accepted order stays as it is); the order then reports a former "not
    /// executed" ([`PaymentOrder::executed_despite`]).
    pub fn confirm_payment_accepted(&mut self, id: u64, at: Timestamp) -> Result<bool, PaymentOrderError> {
        let order = self.payment_order_mut(id)?;
        if *order.state() == PaymentOrderState::Accepted {
            return Ok(false);
        }
        order.transition(PaymentOrderState::Accepted, at)?;
        self.outdate_lists_changed_by(id);
        Ok(true)
    }

    /// The banking backend reports that the outcome of an order being sent
    /// is in doubt: `Sending` becomes `Unknown`.
    pub fn record_payment_in_doubt(&mut self, id: u64, at: Timestamp) -> Result<(), PaymentOrderError> {
        let order = self.payment_order_mut(id)?;
        if *order.state() != PaymentOrderState::Sending {
            return Err(PaymentOrderError::InvalidTransition {
                from: order.state().clone(),
                to: PaymentOrderState::Unknown,
            });
        }
        order.transition(PaymentOrderState::Unknown, at)?;
        self.outdate_lists_changed_by(id);
        Ok(())
    }

    /// The transfer that transaction `transaction_id` booked, if it was sent
    /// with Kontofux and its booking recognised
    /// ([`Self::reconcile_payment_orders`]).
    pub fn payment_order_booked_by(&self, transaction_id: u64) -> Option<&PaymentOrder> {
        self.payment_orders.iter().find(|order| order.matched_transaction_id == Some(transaction_id))
    }

    /// Removes a finished order from the history. The transaction it was
    /// matched with keeps who it went to, and where an instant transfer
    /// stood.
    pub fn remove_payment_order(&mut self, id: u64) -> Result<(), PaymentOrderError> {
        let order = self.payment_order_mut(id)?;
        if !order.state().is_final() {
            return Err(PaymentOrderError::StillOpen);
        }
        self.keep_payees(|order| order.id == id);
        self.keep_instant_statuses(|order| order.id == id);
        self.payment_orders.retain(|order| order.id != id);
        Ok(())
    }

    /// Removes the payment orders of an account that is removed. Their
    /// transactions stay if the user moved them to another account. An order
    /// given to a login stays, without the account.
    pub(crate) fn remove_payment_orders_of(&mut self, account_id: u64) {
        self.keep_payees(|order| order.goes_with_account(account_id));
        self.keep_instant_statuses(|order| order.goes_with_account(account_id));
        self.payment_orders.retain(|order| !order.goes_with_account(account_id));
        for order in self.payment_orders.iter_mut().filter(|order| order.account_id == account_id) {
            order.account_id = NO_ACCOUNT;
        }
    }

    /// Takes a removed connection out of the orders given to its login: they
    /// stay, as the record of what the user ordered.
    pub(crate) fn forget_connection_in_orders(&mut self, connection_id: u64) {
        for order in &mut self.payment_orders {
            if let PaymentOrderKind::Other(other) = &mut order.kind {
                other.connection_id = other.connection_id.filter(|id| *id != connection_id);
            }
        }
    }

    /// Keeps the payee of each matched order that `select` accepts with its
    /// transaction (`keys::ORDER_PAYEE_NAME`, …), as the bank often doesn't
    /// say who a transfer went to and the order can go. Nothing where the
    /// bank does say it.
    fn keep_payees(&mut self, select: impl Fn(&PaymentOrder) -> bool) {
        let matched = self.payment_orders.iter().filter(|order| select(order));
        let payees: std::collections::HashMap<u64, Paid<'_>> =
            matched.flat_map(PaymentOrder::payments).filter_map(|payment| Some((payment.booking?, payment))).collect();
        if payees.is_empty() {
            return;
        }
        let lacks_payee = |tx: &Transaction| payees.get(&tx.id).is_some_and(|payee| !payee.is_known_to(tx));
        for tx in self.transactions.filter_mut(lacks_payee) {
            if let Some(payee) = payees.get(&tx.id) {
                let mut extras = tx.extras.edit();
                extras
                    .text(keys::ORDER_PAYEE_NAME, payee.name)
                    .text(keys::ORDER_PAYEE_IBAN, payee.iban)
                    .text(keys::ORDER_PAYEE_BIC, payee.bic);
                tx.extras = extras.build();
            }
        }
    }

    /// The account's payment orders, for a snapshot of it.
    pub(crate) fn payment_orders_of(&self, account_id: u64) -> Vec<PaymentOrder> {
        self.payment_orders.iter().filter(|order| order.account_id == account_id).cloned().collect()
    }

    /// Orders left in `Sending` — the app stopped while sending them — get
    /// an unknown outcome. Call once after unlocking, before anything is
    /// sent. Returns their ids.
    pub fn recover_interrupted_payments(&mut self, at: Timestamp) -> Vec<u64> {
        let mut recovered = Vec::new();
        for order in self.payment_orders.iter_mut().filter(|order| *order.state() == PaymentOrderState::Sending) {
            if order.transition(PaymentOrderState::Unknown, at).is_ok() {
                recovered.push(order.id);
            }
        }
        for id in &recovered {
            self.outdate_lists_changed_by(*id);
        }
        recovered
    }

    /// After a restore of a backup: every order that is not final (being
    /// entered, ready to send, being sent) may have been sent since the
    /// backup was made, in the history the restore replaced, so its
    /// outcome becomes unknown: it is never sent (again) automatically, and
    /// a later synchronization finds its booking or the user settles it. The
    /// lists of the orders the banks hold are outdated for the same reason.
    /// Returns how many orders changed.
    pub fn settle_after_restore(&mut self, at: Timestamp) -> usize {
        self.outdate_all_held_orders();
        let mut settled = 0;
        for order in self.payment_orders.iter_mut().filter(|order| settled_by_a_restore(order.state())) {
            // Outside the lifecycle on purpose: an order that was ready to
            // send may have been sent in the lost history.
            order.history.push(PaymentOrderEvent { at, state: PaymentOrderState::Unknown });
            settled += 1;
        }
        settled
    }

    /// How many orders [`Self::settle_after_restore`] would change: those
    /// not final whose outcome is not unknown already.
    pub fn orders_settled_by_a_restore(&self) -> usize {
        self.payment_orders().filter(|order| settled_by_a_restore(order.state())).count()
    }

    /// The stored orders the user should be reminded of before sending
    /// `order`: same account, payee IBAN and amount, and either still open
    /// (sending, unknown outcome; of any age) or accepted in the 24 hours
    /// before `now` (but an instant transfer that failed: no money moved).
    /// Sending it may pay twice. Newest first.
    pub fn similar_orders(&self, order: &PaymentOrder, now: Timestamp) -> Vec<&PaymentOrder> {
        self.payment_orders()
            .filter(|stored| stored.id != order.id && stored.resembles(order))
            .filter(|stored| match stored.state() {
                PaymentOrderState::Sending | PaymentOrderState::Unknown => true,
                PaymentOrderState::Accepted => {
                    stored.instant_status != Some(InstantStatus::Failed)
                        && now.0.saturating_sub(stored.created_at.0) <= RECENT_ORDER_SECONDS
                }
                _ => false,
            })
            .collect()
    }

    /// Matches sent transfers of `account_id` with their bookings: a booked
    /// entry of that account with the order's end-to-end reference and the
    /// negated amount, booked no earlier than the day before the order was
    /// created, that no other order claims — and only if exactly one entry
    /// fits. A matched order with an unknown outcome becomes `Accepted` (it
    /// was executed). The entry keeps the order's payee where the bank doesn't
    /// name it.
    ///
    /// Orders recorded as not executed (rejected, not sent, cancelled) are
    /// matched too if their reference is one Kontofux generated (it can
    /// only be theirs): the booking proves they were executed after all, so
    /// they become `Accepted` and are reported in
    /// [`Reconciliation::executed_despite`].
    ///
    /// A reference the user chose may be shared by a retry. Accepted orders
    /// are matched first, and an order with an unknown outcome is left to
    /// the user while another order that may have been executed shares its
    /// reference and amount: the booking may be the other one's.
    pub fn reconcile_payment_orders(&mut self, account_id: u64, at: Timestamp) -> Reconciliation {
        let claimed: Vec<u64> = self.payment_orders.iter().filter_map(|order| order.matched_transaction_id).collect();
        let candidates: Vec<usize> = (0..self.payment_orders.len())
            .filter(|&index| {
                let order = &self.payment_orders[index];
                let generated = is_generated_reference(&order.end_to_end_reference);
                order.account_id == account_id
                    && order.is_transfer()
                    && order.matched_transaction_id.is_none()
                    && match order.state() {
                        PaymentOrderState::Accepted => true,
                        PaymentOrderState::Unknown => generated || !self.shares_reference(index),
                        state => generated && state.is_unsuccessful(),
                    }
            })
            .collect();
        // Accepted orders first: with a shared reference, they are the ones
        // that were executed.
        let (accepted, others): (Vec<usize>, Vec<usize>) = candidates
            .into_iter()
            .partition(|&index| *self.payment_orders[index].state() == PaymentOrderState::Accepted);

        let mut matched: Vec<(usize, u64)> = Vec::new();
        for index in accepted.into_iter().chain(others) {
            let order = &self.payment_orders[index];
            let Ok(expected) = order.amount.checked_neg() else { continue };
            let earliest = date_of(order.created_at).add_days(-1);
            let mut fitting = self.transactions.iter().filter(|tx| {
                tx.account_id == account_id
                    && tx.status.is_booked()
                    && tx.amount == expected
                    && tx.booking_date >= earliest
                    && tx.end_to_end_reference.as_deref().map(str::trim) == Some(order.end_to_end_reference.as_str())
                    && !claimed.contains(&tx.id)
                    && !matched.iter().any(|(_, tx_id)| *tx_id == tx.id)
            });
            if let (Some(tx), None) = (fitting.next(), fitting.next()) {
                matched.push((index, tx.id));
            }
        }

        let mut result = Reconciliation::default();
        for (index, transaction_id) in matched {
            let order = &mut self.payment_orders[index];
            order.matched_transaction_id = Some(transaction_id);
            if *order.state() != PaymentOrderState::Accepted {
                // Unknown, Rejected, NotSent and Cancelled may all become
                // Accepted (see `can_become`).
                let _ = order.transition(PaymentOrderState::Accepted, at);
                if order.executed_despite().is_some() {
                    result.executed_despite.push(order.id);
                }
            }
            result.matched.push(order.id);
        }
        self.keep_payees(|order| result.matched.contains(&order.id));
        result.matched.extend(self.match_returned_debits(account_id, at));
        result
    }

    /// Whether another unmatched transfer of the same account that may have
    /// been executed (sending, unknown, accepted) has the same reference
    /// and amount as the order at `index`.
    fn shares_reference(&self, index: usize) -> bool {
        let order = &self.payment_orders[index];
        self.payment_orders.iter().enumerate().any(|(other_index, other)| {
            other_index != index
                && other.account_id == order.account_id
                && other.is_transfer()
                && other.matched_transaction_id.is_none()
                && other.end_to_end_reference == order.end_to_end_reference
                && other.amount == order.amount
                && matches!(
                    other.state(),
                    PaymentOrderState::Sending | PaymentOrderState::Unknown | PaymentOrderState::Accepted
                )
        })
    }

    /// Forgets the bookings an order names if `removed` says they were
    /// removed: the one it was matched with, those of a collective order's
    /// payments, and that of a direct debit it returned.
    pub(crate) fn unmatch_payment_orders(&mut self, removed: impl Fn(u64) -> bool) {
        let forget = |named: &mut Option<u64>| *named = named.filter(|id| !removed(*id));
        for order in &mut self.payment_orders {
            forget(&mut order.matched_transaction_id);
            match &mut order.kind {
                PaymentOrderKind::CollectiveTransfer { payments, .. } => {
                    payments.iter_mut().for_each(|payment| forget(&mut payment.matched_transaction_id));
                }
                PaymentOrderKind::DirectDebitReturn(debit) => forget(&mut debit.transaction),
                PaymentOrderKind::Transfer
                | PaymentOrderKind::InstantTransfer
                | PaymentOrderKind::StandingOrder(_)
                | PaymentOrderKind::StandingOrderChange { .. }
                | PaymentOrderKind::StandingOrderSuspension { .. }
                | PaymentOrderKind::StandingOrderDeletion { .. }
                | PaymentOrderKind::ScheduledTransferChange { .. }
                | PaymentOrderKind::ScheduledTransferDeletion { .. }
                | PaymentOrderKind::InternalTransfer
                | PaymentOrderKind::Other(_) => {}
            }
        }
    }

    /// Names the direct debit `old` that orders return as `new`.
    pub(crate) fn rename_returned_debit(&mut self, old: u64, new: u64) {
        for order in &mut self.payment_orders {
            if let PaymentOrderKind::DirectDebitReturn(debit) = &mut order.kind {
                debit.transaction = debit.transaction.map(|id| if id == old { new } else { id });
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl PaymentOrder {
    /// The same order as one of another kind (that no form enters yet), for
    /// `account_id`.
    pub fn with_kind_for_tests(self, kind: PaymentOrderKind, account_id: u64) -> Self {
        PaymentOrder { kind, account_id, ..self }
    }
}

/// The UTC calendar day of a timestamp.
pub(crate) fn date_of(timestamp: Timestamp) -> Date {
    Date::from_day_number(timestamp.0.div_euclid(86_400))
}

#[cfg(test)]
impl PaymentOrder {
    /// Moves the order to another account, whether it exists or not (the
    /// consistency report's tests).
    pub(crate) fn set_account_for_tests(&mut self, account_id: u64) {
        self.account_id = account_id;
    }

    /// Gives an order for a login to another connection, whether it exists
    /// or not.
    pub(crate) fn set_connection_for_tests(&mut self, connection_id: u64) {
        let PaymentOrderKind::Other(other) = &mut self.kind else { panic!("{self:?}") };
        other.connection_id = Some(connection_id);
    }

    /// Matches the first payment of a collective order with a transaction,
    /// whether it exists or not.
    pub(crate) fn set_collective_match_for_tests(&mut self, transaction_id: u64) {
        let PaymentOrderKind::CollectiveTransfer { payments, .. } = &mut self.kind else { panic!("{self:?}") };
        payments[0].matched_transaction_id = Some(transaction_id);
    }

    /// Matches the order with a transaction, whether it exists or not.
    pub(crate) fn set_matched_for_tests(&mut self, transaction_id: Option<u64>) {
        self.matched_transaction_id = transaction_id;
    }

    /// An order with every field set and the given history, for the format
    /// guard (`schema::tests::sample_database`); the orders' ids spread
    /// them over every instant status (and none).
    pub(crate) fn sample(
        id: u64,
        kind: PaymentOrderKind,
        payee_verification: Option<PayeeVerification>,
        history: Vec<PaymentOrderEvent>,
    ) -> Self {
        Self {
            id,
            account_id: 1,
            kind,
            payee_name: "Payee".to_string(),
            payee_iban: "DE00500000000098760002".to_string(),
            payee_bic: Some("DEMODEFFXXX".to_string()),
            amount: Money::from_minor(1_000, crate::Currency::EUR),
            purpose: "Invoice 1".to_string(),
            end_to_end_reference: "KFX-E2E-1".to_string(),
            requested_execution_date: Some(Date::new(2026, 5, 6).unwrap()),
            payee_verification,
            payee_warning_accepted: true,
            instant_status: [
                None,
                Some(InstantStatus::Executed),
                Some(InstantStatus::InProcess),
                Some(InstantStatus::Failed),
            ][(id % 4) as usize],
            matched_transaction_id: Some(4),
            created_at: Timestamp(1_780_000_000),
            history,
            extras: {
                let mut extras = BankExtras::builder();
                extras.text(keys::ORDER_ID, (id == 5).then_some("ORDER-1"));
                extras.build()
            },
        }
    }

    pub(crate) fn without_extras(self) -> Self {
        Self { extras: BankExtras::default(), ..self }
    }
}

/// Whether a restore makes the outcome of an order in this state unknown.
fn settled_by_a_restore(state: &PaymentOrderState) -> bool {
    !state.is_final() && *state != PaymentOrderState::Unknown
}

#[cfg(test)]
mod tests;
