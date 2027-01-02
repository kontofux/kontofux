/* payments.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Payments, backend-neutral: which connection and bank account an
//! account's payments go through ([`target`]), the bank service requests
//! for a [`PaymentOrder`], and how a send attempt ends for the order.
//!
//! The app sends every order — a transfer, a standing order, a change,
//! suspension or deletion of an order the bank holds — in these steps
//! (docs/architecture.md, "Payments"):
//!
//! 1. [`PaymentOrder::validate_draft`] checks what the user entered (a
//!    suspension or deletion is made by [`PaymentOrder::for_held_order`]
//!    from the order the bank listed, an order on a list of the login by
//!    [`PaymentOrder::for_trusted_payee`] or [`PaymentOrder::for_exemption`]);
//!    [`prepare_request`] reserves the
//!    order's id (the backend names the order by it in its record) and asks
//!    the backend to prepare it: the backend checks it against the bank's
//!    rules (lead days, what a change may touch) and writes it as it would
//!    be sent, offline.
//! 2. [`check_prepared`] holds the prepared order to the order (it comes
//!    from the helper); the user reviews it, with every text sent other
//!    than written.
//! 3. [`begin_sending`] stores the order as `Sending`; the app saves the
//!    database *before* running the request it returns, which carries the
//!    reviewed prepared order back, checked again against the stored order.
//! 4. [`finish_sending`] records what happened. An answer from the backend
//!    that fits the order (an order result with its id) is taken as it is;
//!    anything else — an error response, a backend that panicked, the
//!    helper died or hung and was stopped, the connection broke — means the
//!    outcome is unknown, unless the request provably never reached a
//!    backend ([`Delivery::NotStarted`]). Then the backend's tracked orders
//!    are reconciled ([`crate::orders`]).
//!
//! Nothing here retries: an order can enter `Sending` only once, and the
//! app reminds the user of similar open or recent orders
//! ([`Database::similar_orders`]) before a new one is reviewed. The
//! backend's record of orders is its own safety net; the app's orders are
//! the user's.

use kontofux_core::{
    recipients, BankExtras, Database, LoginOrder, NotSentReason, PaymentOrder, PaymentOrderError, PaymentOrderKind,
    PaymentOrderState, PaymentOutcome as OrderOutcome, Timestamp,
};

use crate::orders;
use crate::sync::account_ref;
use kontofux_banking::error::BankErrorKind;
use kontofux_banking::protocol::{Request, Response};
use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::{
    OrderRequest, PaymentKind, PaymentOutcome, PaymentRequest, PreparedOrder, StandingOrderRequest,
};
use kontofux_core::StandingOrderSchedule;

/// Where an account's payments go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentTarget {
    pub connection_id: u64,
    pub connection: ConnectionRef,
    pub account: AccountRef,
}

/// Why an account can't send payments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    UnknownAccount,
    /// The account isn't linked to a bank connection.
    NotLinked,
}

/// The connection and bank account behind `account_id`.
pub fn target(database: &Database, account_id: u64) -> Result<PaymentTarget, TargetError> {
    database.account(account_id).ok_or(TargetError::UnknownAccount)?;
    let link = database.account_link(account_id).ok_or(TargetError::NotLinked)?;
    let connection = database.bank_connection(link.connection_id).ok_or(TargetError::NotLinked)?;
    Ok(PaymentTarget {
        connection_id: connection.id,
        connection: ConnectionRef { kind: connection.kind.clone(), backend_ref: connection.backend_ref.clone() },
        account: account_ref(connection, link),
    })
}

/// Where `order` goes: through its account's link ([`target`]), or, given
/// to a login rather than for an account, through that login's connection.
pub fn order_target(database: &Database, order: &PaymentOrder) -> Result<PaymentTarget, TargetError> {
    if !order.is_for_login() {
        return target(database, order.account_id());
    }
    let connection_id = order.login_connection().ok_or(TargetError::NotLinked)?;
    let connection = database.bank_connection(connection_id).ok_or(TargetError::NotLinked)?;
    let target = login_target(database, connection_id)?;
    // The bank account is named only if the order has one of this login.
    let link = database.account_link(order.account_id()).filter(|link| link.connection_id == connection_id);
    Ok(PaymentTarget { account: link.map(|link| account_ref(connection, link)).unwrap_or_default(), ..target })
}

/// Where what the user asks for the login of `connection_id` goes, without an
/// account.
pub fn login_target(database: &Database, connection_id: u64) -> Result<PaymentTarget, TargetError> {
    let connection = database.bank_connection(connection_id).ok_or(TargetError::NotLinked)?;
    Ok(PaymentTarget {
        connection_id,
        connection: ConnectionRef { kind: connection.kind.clone(), backend_ref: connection.backend_ref.clone() },
        account: AccountRef::default(),
    })
}

/// The backend's form of an order (under the id reserved or stored for
/// it).
pub fn order_request(order: &PaymentOrder, target: &PaymentTarget) -> Result<OrderRequest, BeginError> {
    let (order_ref, account) = (order.id(), target.account.clone());
    Ok(match order.kind() {
        PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer | PaymentOrderKind::InternalTransfer => {
            OrderRequest::Transfer(payment_request(order, target))
        }
        PaymentOrderKind::StandingOrder(schedule) => {
            OrderRequest::StandingOrder(standing_order_request(order, target, schedule))
        }
        PaymentOrderKind::StandingOrderChange { held, schedule, effective } => OrderRequest::ChangeStandingOrder {
            held: held.clone(),
            order: standing_order_request(order, target, schedule),
            effective: *effective,
        },
        PaymentOrderKind::StandingOrderSuspension { held, suspension } => {
            OrderRequest::SuspendStandingOrder { order_ref, account, held: held.clone(), suspension: *suspension }
        }
        PaymentOrderKind::StandingOrderDeletion { held, effective } => {
            OrderRequest::DeleteStandingOrder { order_ref, account, held: held.clone(), effective: *effective }
        }
        PaymentOrderKind::ScheduledTransferChange { held } => {
            OrderRequest::ChangeScheduled { held: held.clone(), order: payment_request(order, target) }
        }
        PaymentOrderKind::ScheduledTransferDeletion { held } => {
            OrderRequest::DeleteScheduled { order_ref, account, held: held.clone() }
        }
        PaymentOrderKind::DirectDebitReturn(_) => {
            let (payment, details, reason) = order.debit_to_return().ok_or(BeginError::Unsupported)?;
            OrderRequest::ReturnDebit { order_ref, account, payment, details, reason }
        }
        PaymentOrderKind::Other(_) => match order.login_order().ok_or(BeginError::Unsupported)? {
            LoginOrder::TrustedPayee(order) => OrderRequest::TrustedPayee { order_ref, order },
            LoginOrder::Exemption(change) => {
                OrderRequest::Exemption { order_ref, order: change, listed_times: order.exemption_listed_times() }
            }
        },
        // Never sent as something else, e.g. as a transfer.
        PaymentOrderKind::CollectiveTransfer { .. } => return Err(BeginError::Unsupported),
    })
}

/// The payment `order` makes as a single transfer: as soon as possible,
/// instant, or on its date.
fn payment_request(order: &PaymentOrder, target: &PaymentTarget) -> PaymentRequest {
    let kind = match (order.kind(), order.requested_execution_date()) {
        (PaymentOrderKind::InstantTransfer, _) => PaymentKind::Instant,
        (PaymentOrderKind::InternalTransfer, _) => PaymentKind::Internal,
        (_, Some(date)) => PaymentKind::Scheduled(date),
        (_, None) => PaymentKind::Standard,
    };
    PaymentRequest {
        order_ref: order.id(),
        account: target.account.clone(),
        kind,
        payee_name: order.payee_name().to_owned(),
        payee_iban: order.payee_iban().to_owned(),
        payee_bic: order.payee_bic().map(str::to_owned),
        amount: order.amount(),
        purpose: order.purpose().to_owned(),
        end_to_end_reference: order.end_to_end_reference().to_owned(),
    }
}

/// The standing order `order` sets up or changes to, on `schedule`.
fn standing_order_request(
    order: &PaymentOrder,
    target: &PaymentTarget,
    schedule: &StandingOrderSchedule,
) -> StandingOrderRequest {
    StandingOrderRequest {
        order_ref: order.id(),
        account: target.account.clone(),
        payee_name: order.payee_name().to_owned(),
        payee_iban: order.payee_iban().to_owned(),
        payee_bic: order.payee_bic().map(str::to_owned),
        amount: order.amount(),
        purpose: order.purpose().to_owned(),
        end_to_end_reference: order.end_to_end_reference().to_owned(),
        schedule: schedule.clone(),
    }
}

/// Why an order can't be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginError {
    Order(PaymentOrderError),
    /// The account isn't (any more) linked to a connection.
    Target(TargetError),
    /// An order needs the prepared order the user reviewed, and it must
    /// describe the order (the reason names what doesn't fit, for the log).
    NotReviewed(&'static str),
    /// The database can hold orders of this kind, but this version doesn't
    /// send them.
    Unsupported,
    /// The bank doesn't offer internal transfers for the account (any more),
    /// or the payee isn't an account of the same login.
    NotInternal,
    /// The bank doesn't let the user return direct debits of the account (any
    /// more).
    ReturnsNotOffered,
    /// The bank doesn't take this order on one of its lists from the login
    /// (any more).
    LoginOrderNotOffered,
}

/// Whether an internal transfer may go to its payee
/// ([`recipients::offers_internal_transfer`]); any other order may.
fn check_internal(database: &Database, order: &PaymentOrder) -> Result<(), BeginError> {
    let allowed = *order.kind() != PaymentOrderKind::InternalTransfer
        || recipients::offers_internal_transfer(database, order.account_id(), order.payee_iban());
    allowed.then_some(()).ok_or(BeginError::NotInternal)
}

/// Whether a direct debit may be returned: the bank offers it for the
/// account, and no other order returned it or may have. Any other order may.
fn check_return(database: &Database, order: &PaymentOrder) -> Result<(), BeginError> {
    if !matches!(order.kind(), PaymentOrderKind::DirectDebitReturn(_)) {
        return Ok(());
    }
    if !database.offers_debit_returns(order.account_id()) {
        return Err(BeginError::ReturnsNotOffered);
    }
    if database.is_returned_again(order) {
        return Err(BeginError::Order(PaymentOrderError::AlreadyReturned));
    }
    Ok(())
}

/// Whether an order on a list of the login may be given: the bank takes it from
/// the login, and no other that comes to the same may have been carried out.
/// Any other order may.
fn check_login_order(database: &Database, order: &PaymentOrder) -> Result<(), BeginError> {
    let PaymentOrderKind::Other(other) = order.kind() else { return Ok(()) };
    if order.login_order().is_none() {
        // Refused as unsupported.
        return Ok(());
    }
    let takes = |connection_id| other.kind().is_some_and(|kind| database.takes_login_order(connection_id, kind));
    if !other.connection_id.is_some_and(takes) {
        return Err(BeginError::LoginOrderNotOffered);
    }
    if database.open_login_order(order).is_some() {
        return Err(BeginError::Order(PaymentOrderError::SameOrderOpen));
    }
    Ok(())
}

/// Whether the bank and the user's earlier orders allow `order`.
fn check_allowed(database: &Database, order: &PaymentOrder) -> Result<(), BeginError> {
    check_internal(database, order)?;
    check_return(database, order)?;
    check_login_order(database, order)
}

/// Reserves `order`'s id and returns the request that prepares the
/// validated order for review.
pub fn prepare_request(database: &mut Database, order: &mut PaymentOrder) -> Result<Request, BeginError> {
    let target = order_target(database, order).map_err(BeginError::Target)?;
    check_allowed(database, order)?;
    database.reserve_payment_order_id(order).map_err(BeginError::Order)?;
    Ok(Request::PrepareOrder { connection: target.connection.clone(), order: order_request(order, &target)? })
}

/// Checks that `prepared` (from the helper) sends `order` and nothing else,
/// before the user reviews it.
pub fn check_prepared(database: &Database, order: &PaymentOrder, prepared: &PreparedOrder) -> Result<(), BeginError> {
    let target = order_target(database, order).map_err(BeginError::Target)?;
    prepared.check_describes(&order_request(order, &target)?).map_err(BeginError::NotReviewed)
}

/// Stores a validated order as `Sending` and returns its id and the
/// request that sends it — built from the stored order, which is exactly
/// the order the user reviewed, carrying `prepared`, the prepared order
/// the user reviewed, checked against it once more. The caller must save
/// the database — and wait until it is on disk — before running the
/// request.
pub fn begin_sending(
    database: &mut Database,
    order: PaymentOrder,
    prepared: PreparedOrder,
    at: Timestamp,
) -> Result<(u64, Request), BeginError> {
    let target = order_target(database, &order).map_err(BeginError::Target)?;
    if order.id() == 0 {
        return Err(BeginError::NotReviewed("no id was reserved for the order"));
    }
    check_allowed(database, &order)?;
    let request = order_request(&order, &target)?;
    prepared.check_describes(&request).map_err(BeginError::NotReviewed)?;
    let id = database.add_payment_order(order, at).map_err(BeginError::Order)?;
    let stored = database.payment_order(id).expect("just stored");
    debug_assert_eq!(order_request(stored, &target).as_ref(), Ok(&request));
    Ok((id, Request::SubmitOrder { connection: target.connection.clone(), order: request, prepared }))
}

/// How a send request ended, from the app's side.
// Built once per request and moved: boxing the answer would only add an
// allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// The backend answered.
    Answered(Response),
    /// The request never reached a backend (another operation was running,
    /// the helper couldn't be started); nothing was sent.
    NotStarted,
    /// Anything else: an error response, the helper died or the connection
    /// to it broke. Whether the bank got the order is unknown.
    Failed,
}

/// Records how sending order `order_id` ended, then reconciles the
/// backend's tracked orders (which may know better, see
/// [`crate::orders`]); returns the order's outcome as recorded.
pub fn finish_sending(
    database: &mut Database,
    order_id: u64,
    delivery: Delivery,
    at: Timestamp,
) -> Result<OrderOutcome, PaymentOrderError> {
    let order = database.payment_order(order_id).ok_or(PaymentOrderError::UnknownOrder(order_id))?;
    let target = order_target(database, order);
    let outcome = order_outcome(order, delivery);
    database.record_payment_outcome(order_id, outcome.clone(), at)?;
    if let Ok(target) = target {
        orders::reconcile(database, target.connection_id, None, at);
    }
    let order = database.payment_order(order_id).ok_or(PaymentOrderError::UnknownOrder(order_id))?;
    Ok(OrderOutcome { state: order.state().clone(), ..outcome })
}

/// What `delivery` means for `order`. An answer of the wrong kind (not an
/// order's result, another order's result) means the outcome is unknown.
fn order_outcome(order: &PaymentOrder, delivery: Delivery) -> OrderOutcome {
    let unknown = OrderOutcome {
        state: PaymentOrderState::Unknown,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: BankExtras::default(),
    };
    match delivery {
        Delivery::Answered(Response::Order(result)) if result.order_ref == order.id() => OrderOutcome {
            state: order_state(result.outcome),
            payee_verification: result.payee_verification,
            payee_warning_accepted: result.payee_warning_accepted,
            instant_status: result.instant_status,
            extras: result.extras,
        },
        Delivery::NotStarted => OrderOutcome {
            state: PaymentOrderState::NotSent { reason: NotSentReason::NotStarted, bank_message: None },
            ..unknown
        },
        // Any other answer doesn't belong to this order.
        Delivery::Answered(_) | Delivery::Failed => unknown,
    }
}

fn order_state(outcome: PaymentOutcome) -> PaymentOrderState {
    match outcome {
        PaymentOutcome::Accepted => PaymentOrderState::Accepted,
        PaymentOutcome::Rejected { reason, .. } => PaymentOrderState::Rejected { reason },
        PaymentOutcome::NotSent(error) => {
            PaymentOrderState::NotSent { reason: not_sent_reason(error.kind), bank_message: error.bank_message }
        }
        PaymentOutcome::Cancelled => PaymentOrderState::Cancelled,
        PaymentOutcome::Unknown => PaymentOrderState::Unknown,
    }
}

/// How an order that never reached the bank because of an error of `kind`
/// is recorded.
pub fn not_sent_reason(kind: BankErrorKind) -> NotSentReason {
    match kind {
        BankErrorKind::Cancelled | BankErrorKind::TimedOut => NotSentReason::Cancelled,
        BankErrorKind::Stale => NotSentReason::Stale,
        BankErrorKind::OrdersUnsettled => NotSentReason::OrdersUnsettled,
        BankErrorKind::Busy | BankErrorKind::Unavailable => NotSentReason::NotStarted,
        BankErrorKind::Network => NotSentReason::Network,
        BankErrorKind::Security => NotSentReason::Security,
        BankErrorKind::BadCredentials => NotSentReason::BadCredentials,
        BankErrorKind::AccessBlocked => NotSentReason::AccessBlocked,
        BankErrorKind::Rejected
        | BankErrorKind::TanRefused
        | BankErrorKind::ProductNotRegistered
        | BankErrorKind::TanMethodRequired
        | BankErrorKind::LoginDataChanged
        | BankErrorKind::InvalidRequest
        | BankErrorKind::Unsupported
        | BankErrorKind::NotFound => NotSentReason::Refused,
        BankErrorKind::InvalidState
        | BankErrorKind::Protocol
        | BankErrorKind::NotSaved
        | BankErrorKind::Backend
        // Plugins send no orders; should one of these ever come back for
        // an order, nothing reached the bank.
        | BankErrorKind::PluginOutdated
        | BankErrorKind::HumanCheckRequired
        | BankErrorKind::ConsentExpired
        | BankErrorKind::RateLimited
        | BankErrorKind::ServiceUnavailable => NotSentReason::Other,
    }
}

#[cfg(test)]
mod tests;
