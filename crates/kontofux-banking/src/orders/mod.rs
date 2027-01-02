/* orders/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders: what the app asks a backend to send, the order the backend
//! prepared for review, and what became of it (docs/architecture.md,
//! "Payments").
//!
//! Every order goes in two steps. [`crate::Request::PrepareOrder`] lets the
//! backend check the order and write it as it would be sent, offline: the
//! [`PreparedOrder`] says what will be sent ([`OrderSummary`]) and which
//! texts are sent other than written ([`FieldConversion`], e.g. "ü" as "ue").
//! The user reviews that; [`crate::Request::SubmitOrder`] then carries the
//! prepared order back, and the backend sends exactly it.
//!
//! Orders are transfers, standing orders and actions on the orders the bank
//! holds (changing, suspending or deleting a standing order, changing or
//! deleting a transfer on a later date, see [`crate::held`]); each names
//! the held order as the bank listed it. So does the return of a direct
//! debit ([`crate::Request::ListReturnableDebits`]).
//!
//! An order on the payees a login trusts
//! ([`crate::Request::ListTrustedPayees`]) pays nothing and belongs to the
//! login, not to an account. It names the entry it changes or removes by
//! everything the bank listed about it; right before such an order is sent,
//! the backend reads the list again, and sends it only if the entry is still
//! there unchanged ([`RequestProblem::ListedEntryChanged`](crate::RequestProblem)).
//! An exemption order ([`crate::Request::ListExemptionOrders`]) is one of the
//! login, too, and a change or deletion is held to the list in the same way.
//!
//! The app can't read the prepared order's `recipe` (the backend's own
//! bytes), so both sides hold it to the request with one rule,
//! [`PreparedOrder::check_describes`]: the app before the review page, the
//! backend again before it sends. A prepared order that doesn't describe
//! the order the app stored is never sent.

mod describe;
mod validation;

use kontofux_model::{
    BankExtras, Date, DebitDetails, ExemptionChange, HeldPayment, HeldStandingOrder, HeldTransfer, Money,
    PayeeVerification, ReturnReason, StandingOrderSchedule, StandingOrderSuspension, TrustedPayeeOrder,
};
use serde::{Deserialize, Serialize};

use crate::error::BankError;
use crate::prompt::Progress;
use crate::types::AccountRef;

/// The most orders a backend may report it keeps track of for one login.
pub const MAX_TRACKED_ORDERS: usize = 256;

/// The most entries the app may name to settle in one request.
pub const MAX_SETTLED_ORDERS: usize = MAX_TRACKED_ORDERS;

/// Largest prepared order the backend may hand out, in bytes. A single
/// transfer is a few hundred bytes.
pub const MAX_RECIPE_LEN: usize = 1 << 20;

/// How a transfer is executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentKind {
    /// A SEPA credit transfer, as soon as possible.
    Standard,
    /// A SEPA instant credit transfer.
    Instant,
    /// A SEPA credit transfer executed on this date.
    Scheduled(Date),
    /// A transfer to one of the accounts the bank keeps as recipients for the
    /// account, usually the user's own at the same bank ("SEPA-Übertrag"), as
    /// soon as possible. Never sent as anything else.
    Internal,
}

/// A single outgoing SEPA credit transfer.
///
/// Its fields follow the SEPA rules of [`kontofux_model::sepa`]; the
/// service refuses a request that doesn't.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentRequest {
    /// Kontofux's `PaymentOrder` id: the backend keeps it with the order,
    /// so the app recognises the order among the backend's tracked orders
    /// ([`kontofux_model::TrackedOrder::order_ref`]), and echoes it in the
    /// result.
    pub order_ref: u64,
    pub account: AccountRef,
    pub kind: PaymentKind,
    pub payee_name: String,
    /// Normalized (no spaces, upper case).
    pub payee_iban: String,
    pub payee_bic: Option<String>,
    /// Always positive, in euro.
    pub amount: Money,
    pub purpose: String,
    pub end_to_end_reference: String,
}

/// A SEPA standing order as it is to be: a new one, or what a held one is
/// changed to. Its fields follow the SEPA rules like a
/// [`PaymentRequest`]'s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingOrderRequest {
    /// Kontofux's `PaymentOrder` id, as for a [`PaymentRequest`].
    pub order_ref: u64,
    pub account: AccountRef,
    pub payee_name: String,
    /// Normalized (no spaces, upper case).
    pub payee_iban: String,
    pub payee_bic: Option<String>,
    /// Always positive, in euro.
    pub amount: Money,
    pub purpose: String,
    pub end_to_end_reference: String,
    /// A new order needs its first execution.
    pub schedule: StandingOrderSchedule,
}

/// An order the app asks a backend to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderRequest {
    Transfer(PaymentRequest),
    /// A new standing order.
    StandingOrder(StandingOrderRequest),
    /// Changes the standing order the bank listed as `held` to `order`:
    /// from its next execution, or from the execution on `effective` on
    /// where the bank allows dated changes.
    ChangeStandingOrder {
        held: HeldStandingOrder,
        order: StandingOrderRequest,
        effective: Option<Date>,
    },
    /// Skips executions of the standing order the bank listed as `held`.
    SuspendStandingOrder {
        order_ref: u64,
        account: AccountRef,
        held: HeldStandingOrder,
        suspension: StandingOrderSuspension,
    },
    /// Deletes the standing order the bank listed as `held`: at once, or
    /// from the execution on `effective` on where the bank allows dated
    /// deletions.
    DeleteStandingOrder {
        order_ref: u64,
        account: AccountRef,
        held: HeldStandingOrder,
        effective: Option<Date>,
    },
    /// Changes the transfer on a later date the bank listed as `held` to
    /// `order`, whose kind is [`PaymentKind::Scheduled`].
    ChangeScheduled {
        held: HeldTransfer,
        order: PaymentRequest,
    },
    /// Deletes the transfer on a later date the bank listed as `held`.
    DeleteScheduled {
        order_ref: u64,
        account: AccountRef,
        held: HeldTransfer,
    },
    /// Returns a direct debit: the money comes back. `payment` and `details`
    /// are the debit's as the bank listed it.
    ReturnDebit {
        order_ref: u64,
        account: AccountRef,
        payment: HeldPayment,
        details: DebitDetails,
        reason: ReturnReason,
    },
    /// Adds, changes or removes an entry of the payees the login trusts.
    TrustedPayee {
        order_ref: u64,
        order: TrustedPayeeOrder,
    },
    /// Submits, changes or deletes an exemption order.
    Exemption {
        order_ref: u64,
        order: ExemptionChange,
        /// How many entries of the bank's list were the order it changes or
        /// deletes when the user reviewed it: as many go with it. 0 for a new
        /// one.
        listed_times: u32,
    },
}

impl OrderRequest {
    /// The app's reference of the order.
    pub fn order_ref(&self) -> u64 {
        match self {
            Self::Transfer(payment) | Self::ChangeScheduled { order: payment, .. } => payment.order_ref,
            Self::StandingOrder(order) | Self::ChangeStandingOrder { order, .. } => order.order_ref,
            Self::SuspendStandingOrder { order_ref, .. }
            | Self::DeleteStandingOrder { order_ref, .. }
            | Self::DeleteScheduled { order_ref, .. }
            | Self::ReturnDebit { order_ref, .. }
            | Self::TrustedPayee { order_ref, .. }
            | Self::Exemption { order_ref, .. } => *order_ref,
        }
    }

    /// The account the order is for; `None` for an order of the login.
    pub fn account(&self) -> Option<&AccountRef> {
        Some(match self {
            Self::Transfer(payment) | Self::ChangeScheduled { order: payment, .. } => &payment.account,
            Self::StandingOrder(order) | Self::ChangeStandingOrder { order, .. } => &order.account,
            Self::SuspendStandingOrder { account, .. }
            | Self::DeleteStandingOrder { account, .. }
            | Self::DeleteScheduled { account, .. }
            | Self::ReturnDebit { account, .. } => account,
            Self::TrustedPayee { .. } | Self::Exemption { .. } => return None,
        })
    }

    /// The list of the bank the backend reads before it sends the order, to see
    /// that the entry it names is unchanged, as the step it reports for it;
    /// `None` if it reads none. The bank may want a TAN for the list alone,
    /// before the order's.
    pub fn compared_list(&self) -> Option<Progress> {
        match self {
            Self::TrustedPayee { order, .. } => order.entry().map(|_| Progress::TrustedPayees),
            Self::Exemption { order, .. } => order.held().map(|_| Progress::ExemptionOrders),
            Self::Transfer(_)
            | Self::StandingOrder(_)
            | Self::ChangeStandingOrder { .. }
            | Self::SuspendStandingOrder { .. }
            | Self::DeleteStandingOrder { .. }
            | Self::ChangeScheduled { .. }
            | Self::DeleteScheduled { .. }
            | Self::ReturnDebit { .. } => None,
        }
    }

    /// What the order does, as a prepared order of it says
    /// ([`OrderSummary::kind`]).
    pub fn kind(&self) -> OrderKind {
        match self {
            Self::Transfer(payment) => OrderKind::Transfer(payment.kind),
            Self::StandingOrder(order) => OrderKind::StandingOrder(order.schedule.clone()),
            Self::ChangeStandingOrder { order, effective, .. } => {
                OrderKind::ChangeStandingOrder { schedule: order.schedule.clone(), effective: *effective }
            }
            Self::SuspendStandingOrder { suspension, .. } => OrderKind::SuspendStandingOrder(*suspension),
            Self::DeleteStandingOrder { effective, .. } => OrderKind::DeleteStandingOrder { effective: *effective },
            Self::ChangeScheduled { order, .. } => match order.kind {
                PaymentKind::Scheduled(date) => OrderKind::ChangeScheduled(date),
                // Refused by validation; never describes a change.
                other => OrderKind::Transfer(other),
            },
            Self::DeleteScheduled { .. } => OrderKind::DeleteScheduled,
            Self::ReturnDebit { details, reason, .. } => {
                OrderKind::ReturnDebit { details: details.clone(), reason: *reason }
            }
            Self::TrustedPayee { order, .. } => OrderKind::TrustedPayee(Box::new(order.clone())),
            Self::Exemption { order, .. } => OrderKind::Exemption(Box::new(order.clone())),
        }
    }
}

/// What an order does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderKind {
    Transfer(PaymentKind),
    /// A new standing order on this schedule.
    StandingOrder(StandingOrderSchedule),
    /// A standing order changed to this schedule, from the next execution
    /// or from the one on `effective` on.
    ChangeStandingOrder {
        schedule: StandingOrderSchedule,
        effective: Option<Date>,
    },
    SuspendStandingOrder(StandingOrderSuspension),
    /// A standing order deleted at once, or from the execution on
    /// `effective` on.
    DeleteStandingOrder {
        effective: Option<Date>,
    },
    /// A transfer on a later date changed to this date.
    ChangeScheduled(Date),
    DeleteScheduled,
    /// Returns the direct debit with these details.
    ReturnDebit {
        details: DebitDetails,
        reason: ReturnReason,
    },
    /// Changes the payees the login trusts.
    TrustedPayee(Box<TrustedPayeeOrder>),
    /// Submits, changes or deletes an exemption order.
    Exemption(Box<ExemptionChange>),
}

impl OrderKind {
    /// Whether the order sends a payment the backend wrote (a transfer, a
    /// new or changed standing order or transfer on a later date): its
    /// texts may be sent other than written. A suspension, a deletion or the
    /// return of a direct debit only names what the bank holds, and an entry
    /// of the trusted payees or an exemption order says what the user wrote or
    /// nothing is sent.
    pub fn sends_payment(&self) -> bool {
        !matches!(
            self,
            Self::SuspendStandingOrder(_)
                | Self::DeleteStandingOrder { .. }
                | Self::DeleteScheduled
                | Self::ReturnDebit { .. }
                | Self::TrustedPayee(_)
                | Self::Exemption(_)
        )
    }
}

/// A text of an order the backend may send other than written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OrderField {
    /// The account holder's name, as the bank keeps it.
    OrderingName,
    PayeeName,
    Purpose,
    /// The user's name for an entry of the trusted payees.
    EntryName,
}

/// A text that will be sent other than written: converted to the
/// character set every bank accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldConversion {
    pub field: OrderField,
    /// As written.
    pub original: String,
    /// As it will be sent.
    pub sent: String,
}

/// What a prepared order will send: for a suspension or deletion, the
/// order the bank holds that it names; for the return of a direct debit, the
/// debit, with its creditor as payee; for an order on the trusted payees, the
/// payee trusted from then on or no longer, with an amount of zero; for an
/// exemption order, no payee and the amount exempted from then on or no longer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderSummary {
    pub kind: OrderKind,
    /// The IBAN of the account the money leaves, if the backend knows it;
    /// `None` for an order of the login.
    pub account_iban: Option<String>,
    /// The account holder's name as it will be sent (for a suspension or
    /// deletion: as the held order names it, where the backend knows it).
    /// Empty for an order of the login.
    pub ordering_name: String,
    pub payee_name: String,
    pub payee_iban: String,
    /// The BIC of the payee's bank as it will be sent; `None`: none is.
    pub payee_bic: Option<String>,
    pub amount: Money,
    /// The purpose as it will be sent.
    pub purpose: String,
    /// The end-to-end reference as it will be sent; `None`: none is.
    pub end_to_end_reference: Option<String>,
    /// What the bank charges for the order, where it says so beforehand.
    /// `None` doesn't mean that it is free.
    pub price: Option<Money>,
}

impl std::fmt::Debug for OrderSummary {
    /// Without payee, texts and amounts: what the user pays, and tax data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderSummary").field("kind", &self.kind).finish_non_exhaustive()
    }
}

/// An order the backend checked and wrote, ready to be reviewed and then
/// submitted: nothing was sent.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedOrder {
    pub summary: OrderSummary,
    /// Every text that will be sent other than written; empty if all are
    /// sent as written.
    pub conversions: Vec<FieldConversion>,
    /// The backend's own form of the prepared order, opaque to the app,
    /// which carries it back unchanged with [`crate::Request::SubmitOrder`].
    /// It holds the user's payment data; never empty.
    pub recipe: Vec<u8>,
}

impl std::fmt::Debug for PreparedOrder {
    /// Without the recipe's bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedOrder")
            .field("summary", &self.summary)
            .field("conversions", &self.conversions)
            .field("recipe_len", &self.recipe.len())
            .finish()
    }
}

impl PreparedOrder {
    /// The conversion of `field`, if it is sent other than written.
    pub fn conversion(&self, field: OrderField) -> Option<&FieldConversion> {
        self.conversions.iter().find(|conversion| conversion.field == field)
    }
}

/// What happened to an order handed to the bank. Only
/// [`PaymentOutcome::Unknown`] leaves open whether the bank executed it;
/// the others are certain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentOutcome {
    /// The bank accepted it.
    Accepted,
    /// The bank refused it; nothing was executed. `reason` is the bank's
    /// message (plain text). `over_tan`: it refused the TAN or the approval,
    /// not the order itself.
    Rejected { reason: Option<String>, over_tan: bool },
    /// It never reached the bank: a check failed, the bank couldn't be
    /// reached, the login was refused. Nothing was executed; the error says
    /// why.
    NotSent(BankError),
    /// The user stopped it before authorizing it (declined the PIN, TAN or
    /// the payee warning); nothing was executed.
    Cancelled,
    /// It may or may not have been executed (the connection dropped after
    /// sending, the answer couldn't be read, an approval was given up, the
    /// operation was stopped while the order was on its way). Never retried
    /// automatically: the user checks the account.
    Unknown,
}

pub use kontofux_model::InstantStatus;

/// What happened to one [`OrderRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderResult {
    pub order_ref: u64,
    pub outcome: PaymentOutcome,
    /// The bank's Verification of Payee result, if it reported one.
    pub payee_verification: Option<PayeeVerification>,
    /// The user chose to go on despite the bank's payee warning
    /// ([`crate::Prompt::PayeeVerification`]). The client sets it from the
    /// user's own answer, whatever the backend says.
    pub payee_warning_accepted: bool,
    /// For an accepted instant transfer: where it stood when the backend
    /// last asked.
    pub instant_status: Option<InstantStatus>,
    /// What else the bank said about the order
    /// ([`Scope::Order`](kontofux_model::extras::Scope::Order)).
    pub extras: BankExtras,
}

#[cfg(test)]
pub(crate) mod tests;
