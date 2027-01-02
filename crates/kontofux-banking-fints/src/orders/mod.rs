/* orders/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders in two steps (docs/architecture.md, "Payments"): [`prepare`]
//! lets the library check an order and write it as it would be sent,
//! offline; [`submit`] sends exactly the order the user reviewed.
//!
//! Orders are transfers (standard, instant, on a later date, internal), standing
//! orders, and actions on the orders the bank holds (`held`): changing,
//! suspending or deleting a standing order, changing or deleting a
//! transfer on a later date, the held order named as the bank listed it; and
//! the return of a direct debit (`returned`), and the orders on the payees the
//! login trusts (`trusted`) and on its exemption orders (`exemption`).
//! The bank's rules are applied before the review: lead days, the rhythms
//! and days it allows, what a change of a standing order may touch.
//!
//! The prepared order travels through the app as the library's bytes
//! (`PreparedOrder::to_bytes`). Before sending, they are read back
//! and held to what the user reviewed and to the order the app stored
//! ([`kontofux_banking::PreparedOrder::check_describes`]): anything else is
//! never sent. The library's summary is everything its document sends
//! (the payee's BIC and the end-to-end reference included), so nothing of
//! the bytes is taken on trust. The library refuses an order prepared under other bank
//! parameters (`Stale`: review again).
//!
//! The library writes the order's intent to its record before the order
//! leaves; the store makes that write durable in the app first (a refused
//! checkpoint sends nothing). What became of the order follows the
//! library's fate of it, and the record has the last word: an order the
//! record holds as in doubt is never reported as failed or not sent
//! (`settled_outcome`). An accepted instant transfer is asked about until
//! it is final, for a bounded time (`instant`).
//!
//! An internal transfer goes only to an account the bank names as recipient:
//! the library asks for these right before sending it. Where the bank names
//! another, or none without a TAN, nothing is sent, and the user decides
//! about a normal transfer.
//!
//! Before a trusted payee or an exemption order is changed or removed, the
//! bank's list is read again in the same dialog and compared with what the user
//! saw (`trusted`, `exemption`).

mod convert;
mod exemption;
mod held;
pub mod instant;
mod returned;
mod trusted;

use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::{
    BankError, BankErrorKind, Event, FieldConversion, Operation, OrderField, OrderKind, OrderRequest, OrderResult,
    OrderSummary, PaymentKind, PaymentOutcome, PreparedOrder, Progress, RequestProblem,
};
use kontofux_fints_banking::ops::{
    AddTrustedPayee, ChangeExemptionOrder, ChangeTrustedPayee, CreateExemptionOrder, CreateStandingOrder,
    CreditTransfer, DeleteExemptionOrder, DeleteScheduledTransfer, DeleteStandingOrder, InternalTransfer,
    ModifyScheduledTransfer, ModifyStandingOrder, Operation as Call, RemoveTrustedPayee, ReturnDirectDebit,
    ScheduledTransfer, SuspendStandingOrder,
};
use kontofux_fints_banking::{Field, OrderId, OrderKind as BankKind, OrderReceipt, Request, Speed};
use kontofux_model::extras::keys;
use kontofux_model::{BankExtras, ExemptionChange, HeldPayment, Money, TrackedStatus, TrustedPayeeOrder};

use crate::access::Connector;
use crate::challenge::{CheckedPayment, Failure};
use crate::errors::{bank_error, no_internal_transfers, order_outcome};
use crate::login::LoginOperation;
use crate::mapping;
use crate::store::Checkpoints;
use crate::tracked;
use crate::{held_ref, identity};

pub use convert::{bank_schedule, invalid, listed_schedule, ListedSchedule};
use convert::{order_ref, transfer_of, Payee};
pub use exemption::{listed_exemptions, own_bank};
pub use returned::listed_debit;
pub use trusted::{any_account, listed_payee};

/// The library's prepared order of `O`.
type BankPrepared<O> = kontofux_fints_banking::PreparedOrder<O>;

/// Prepares `order` for review: checked and written as it would be sent.
/// Nothing is sent and nothing asked.
///
/// # Errors
///
/// Why the order can't be sent as it is: the bank doesn't offer it for the
/// account ([`BankErrorKind::Unsupported`]), a field, the date or a change
/// breaks the bank's rules ([`BankErrorKind::InvalidRequest`] with the
/// problem), the record holds too many unsettled orders
/// ([`BankErrorKind::OrdersUnsettled`]), or the login isn't set up.
pub fn prepare<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    order: &OrderRequest,
) -> Result<PreparedOrder, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let prepared = prepare_in(&mut login, order);
    login.finish();
    prepared
}

fn prepare_in<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    order: &OrderRequest,
) -> Result<PreparedOrder, BankError> {
    let prepared = match order.account() {
        Some(account) => prepare_for_account(login, order, account),
        None => prepare_for_login(login, order),
    }?;
    prepared
        .check_describes(order)
        .map_err(|what| BankError::new(BankErrorKind::Backend, format!("the prepared order doesn't keep {what}")))?;
    Ok(prepared)
}

/// Prepares an order the user gives for the login, not for an account.
fn prepare_for_login<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    order: &OrderRequest,
) -> Result<PreparedOrder, BankError> {
    match order {
        OrderRequest::TrustedPayee { order_ref: reference, order } => match order {
            TrustedPayeeOrder::Add(details) => neutral(&trusted::add(login, details, *reference)?),
            TrustedPayeeOrder::Change { entry, details } => {
                neutral(&trusted::change(login, entry, details, *reference)?)
            }
            TrustedPayeeOrder::Remove(entry) => neutral(&trusted::remove(login, entry, *reference)?),
        },
        OrderRequest::Exemption { order_ref: reference, order, .. } => match order {
            ExemptionChange::Create(details) => neutral(&exemption::create(login, details, *reference)?),
            ExemptionChange::Change { held, details } => neutral(&exemption::change(login, held, details, *reference)?),
            ExemptionChange::Delete { held, partner_consent } => {
                neutral(&exemption::delete(login, held, *partner_consent, *reference)?)
            }
        },
        _ => Err(invalid("the account")),
    }
}

fn prepare_for_account<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    order: &OrderRequest,
    account: &AccountRef,
) -> Result<PreparedOrder, BankError> {
    let account = identity::resolve_account(login.bank.known_accounts(), account)?.clone();
    let bank = &mut login.bank;
    let refused = |error: kontofux_fints_banking::Error| bank_error(&error);
    match order {
        OrderRequest::Transfer(payment) => {
            let transfer = transfer_of(&Payee::of_payment(payment))?;
            match payment.kind {
                PaymentKind::Standard => {
                    neutral(&bank.prepare_transfer(&account, &transfer, Speed::Standard).map_err(refused)?)
                }
                PaymentKind::Instant => {
                    neutral(&bank.prepare_transfer(&account, &transfer, Speed::Instant).map_err(refused)?)
                }
                PaymentKind::Scheduled(date) => {
                    let date = mapping::bank_date(date).ok_or_else(|| invalid("the execution date"))?;
                    neutral(&bank.prepare_scheduled_transfer(&account, &transfer, date).map_err(refused)?)
                }
                PaymentKind::Internal => {
                    neutral(&bank.prepare_internal_transfer(&account, &transfer).map_err(refused)?)
                }
            }
        }
        OrderRequest::StandingOrder(standing) => {
            let transfer = transfer_of(&Payee::of_standing_order(standing))?;
            let schedule = bank_schedule(&standing.schedule)?;
            neutral(&bank.prepare_standing_order(&account, &transfer, schedule).map_err(refused)?)
        }
        OrderRequest::ChangeStandingOrder { held: on, order: changed, effective } => {
            neutral(&held::change_standing_order(bank, &account, on, changed, *effective)?)
        }
        OrderRequest::SuspendStandingOrder { order_ref, held: on, suspension, .. } => {
            neutral(&held::suspend_standing_order(bank, &account, on, *suspension, *order_ref)?)
        }
        OrderRequest::DeleteStandingOrder { order_ref, held: on, effective, .. } => {
            neutral(&held::delete_standing_order(bank, &account, on, *effective, *order_ref)?)
        }
        OrderRequest::ChangeScheduled { held: on, order: changed } => {
            let PaymentKind::Scheduled(date) = changed.kind else { return Err(invalid("the execution date")) };
            neutral(&held::change_scheduled(bank, &account, on, &Payee::of_payment(changed), date)?)
        }
        OrderRequest::DeleteScheduled { order_ref, held: on, .. } => {
            neutral(&held::delete_scheduled(bank, &account, on, *order_ref)?)
        }
        OrderRequest::ReturnDebit { order_ref, payment, details, reason, .. } => {
            neutral(&returned::return_debit(login, &account, (payment, details), *reason, *order_ref)?)
        }
        OrderRequest::TrustedPayee { .. } | OrderRequest::Exemption { .. } => prepare_for_login(login, order),
    }
}

/// Sends the order the user reviewed. Every outcome that is known comes
/// back as the result; see the module documentation.
pub fn submit<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    order: &OrderRequest,
    prepared: &PreparedOrder,
) -> OrderResult {
    let not_sent = |error| result(order.order_ref(), PaymentOutcome::NotSent(error));
    let reviewed = match Reviewed::read(order, prepared) {
        Ok(reviewed) => reviewed,
        Err(error) => return not_sent(error),
    };
    let mut login = match LoginOperation::open(connector, op, connection, Checkpoints::Available) {
        Ok(login) => login,
        Err(error) => return not_sent(error),
    };
    let result = send(&mut login, order, &prepared.summary, reviewed);
    login.finish();
    result
}

/// The library's prepared order, read back from what the user reviewed.
enum Reviewed {
    Now(BankPrepared<CreditTransfer>),
    Dated(BankPrepared<ScheduledTransfer>),
    Internal(BankPrepared<InternalTransfer>),
    Standing(BankPrepared<CreateStandingOrder>),
    ChangeStanding(BankPrepared<ModifyStandingOrder>),
    ChangeScheduled(BankPrepared<ModifyScheduledTransfer>),
    SuspendStanding(BankPrepared<SuspendStandingOrder>),
    DeleteStanding(BankPrepared<DeleteStandingOrder>),
    DeleteScheduled(BankPrepared<DeleteScheduledTransfer>),
    ReturnDebit(BankPrepared<ReturnDirectDebit>),
    AddTrusted(BankPrepared<AddTrustedPayee>),
    ChangeTrusted(BankPrepared<ChangeTrustedPayee>),
    RemoveTrusted(BankPrepared<RemoveTrustedPayee>),
    CreateExemption(BankPrepared<CreateExemptionOrder>),
    ChangeExemption(BankPrepared<ChangeExemptionOrder>),
    DeleteExemption(BankPrepared<DeleteExemptionOrder>),
}

impl Reviewed {
    /// Reads `prepared`'s bytes and holds them to what was reviewed and to
    /// `order`.
    fn read(order: &OrderRequest, prepared: &PreparedOrder) -> Result<Self, BankError> {
        prepared.check_describes(order).map_err(mismatch)?;
        Ok(match order {
            OrderRequest::Transfer(payment) => match payment.kind {
                PaymentKind::Standard | PaymentKind::Instant => Self::Now(read_as(order, prepared)?),
                PaymentKind::Scheduled(_) => Self::Dated(read_as(order, prepared)?),
                PaymentKind::Internal => Self::Internal(read_as(order, prepared)?),
            },
            OrderRequest::StandingOrder(_) => Self::Standing(read_as(order, prepared)?),
            OrderRequest::ChangeStandingOrder { .. } => Self::ChangeStanding(read_as(order, prepared)?),
            OrderRequest::ChangeScheduled { .. } => Self::ChangeScheduled(read_as(order, prepared)?),
            OrderRequest::SuspendStandingOrder { .. } => Self::SuspendStanding(read_as(order, prepared)?),
            OrderRequest::DeleteStandingOrder { .. } => Self::DeleteStanding(read_as(order, prepared)?),
            OrderRequest::DeleteScheduled { .. } => Self::DeleteScheduled(read_as(order, prepared)?),
            OrderRequest::ReturnDebit { .. } => Self::ReturnDebit(read_as(order, prepared)?),
            OrderRequest::TrustedPayee { order: on, .. } => match on {
                TrustedPayeeOrder::Add(_) => Self::AddTrusted(read_as(order, prepared)?),
                TrustedPayeeOrder::Change { .. } => Self::ChangeTrusted(read_as(order, prepared)?),
                TrustedPayeeOrder::Remove(_) => Self::RemoveTrusted(read_as(order, prepared)?),
            },
            OrderRequest::Exemption { order: on, .. } => match on {
                ExemptionChange::Create(_) => Self::CreateExemption(read_as(order, prepared)?),
                ExemptionChange::Change { .. } => Self::ChangeExemption(read_as(order, prepared)?),
                ExemptionChange::Delete { .. } => Self::DeleteExemption(read_as(order, prepared)?),
            },
        })
    }
}

/// The library's prepared order of `O` in `prepared`'s bytes, if it is
/// what was reviewed and belongs to `order`: recorded under its reference
/// and, for an order on a held order, acting on that one. (The summary
/// shows neither: two identical standing orders look the same.)
fn read_as<O: Prepared>(order: &OrderRequest, prepared: &PreparedOrder) -> Result<BankPrepared<O>, BankError> {
    let unreadable = |_| BankError::new(BankErrorKind::Stale, "the reviewed order can't be read; review it again");
    let read = BankPrepared::<O>::from_bytes(&prepared.recipe).map_err(unreadable)?;
    let shown = neutral(&read)?;
    if shown.summary != prepared.summary || shown.conversions != prepared.conversions {
        return Err(mismatch("what was reviewed"));
    }
    if read.order().reference() != Some(&order_ref(order.order_ref())?) {
        return Err(mismatch("its reference"));
    }
    let held = match order {
        OrderRequest::ReturnDebit { details, .. } => details.bank_id.clone(),
        OrderRequest::TrustedPayee { order, .. } => order.entry().map(|entry| entry.id.clone()),
        OrderRequest::Exemption { order, .. } => order.held().map(|held| held.id.clone()),
        order => held_backend_ref(order)
            .map(|reference| held_ref::order_id(reference).ok_or_else(|| mismatch("the held order")))
            .transpose()?,
    };
    if held.as_deref() != O::held_id(read.order()).map(OrderId::as_str) {
        return Err(mismatch("the held order"));
    }
    Ok(read)
}

/// The reference of the held order `order` acts on, if it acts on one.
fn held_backend_ref(order: &OrderRequest) -> Option<&str> {
    match order {
        OrderRequest::ChangeStandingOrder { held, .. }
        | OrderRequest::SuspendStandingOrder { held, .. }
        | OrderRequest::DeleteStandingOrder { held, .. } => Some(&held.backend_ref),
        OrderRequest::ChangeScheduled { held, .. } | OrderRequest::DeleteScheduled { held, .. } => {
            Some(&held.backend_ref)
        }
        OrderRequest::Transfer(_)
        | OrderRequest::StandingOrder(_)
        | OrderRequest::ReturnDebit { .. }
        | OrderRequest::TrustedPayee { .. }
        | OrderRequest::Exemption { .. } => None,
    }
}

fn mismatch(what: &str) -> BankError {
    BankError::new(BankErrorKind::InvalidRequest, format!("the reviewed order doesn't match the order: {what}"))
}

/// Logs in and submits `reviewed`, which sends what `summary` says.
fn send<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    order: &OrderRequest,
    summary: &OrderSummary,
    reviewed: Reviewed,
) -> OrderResult {
    let order_ref = order.order_ref();
    // What the bank asks for now is not about the order yet.
    login.op().emit(Event::Progress(Progress::LoggingIn));
    if let Err(failure) = login.log_in() {
        // Nothing of the order left: the login's failure says why.
        return result(order_ref, order_outcome(&failure));
    }
    let compared = match order {
        OrderRequest::TrustedPayee { order, .. } => order.entry().map(|entry| trusted::check_entry(login, entry)),
        OrderRequest::Exemption { order, listed_times, .. } => {
            order.held().map(|held| exemption::check_order(login, held, *listed_times))
        }
        _ => None,
    };
    if let Some(Err(outcome)) = compared {
        // Nothing of the order left here either.
        return result(order_ref, outcome);
    }
    login.op().emit(Event::Progress(Progress::Order));
    login.checks_payee_of(CheckedPayment {
        end_to_end_reference: summary.end_to_end_reference.clone(),
        payee_iban: summary.payee_iban.clone(),
    });
    let internal = matches!(reviewed, Reviewed::Internal(_));
    let submitted = match reviewed {
        Reviewed::Now(prepared) => submit_order(login, prepared),
        Reviewed::Dated(prepared) => submit_order(login, prepared),
        Reviewed::Internal(prepared) => submit_order(login, prepared),
        Reviewed::Standing(prepared) => submit_order(login, prepared),
        Reviewed::ChangeStanding(prepared) => submit_order(login, prepared),
        Reviewed::ChangeScheduled(prepared) => submit_order(login, prepared),
        Reviewed::SuspendStanding(prepared) => submit_order(login, prepared),
        Reviewed::DeleteStanding(prepared) => submit_order(login, prepared),
        Reviewed::DeleteScheduled(prepared) => submit_order(login, prepared),
        Reviewed::ReturnDebit(prepared) => submit_order(login, prepared),
        Reviewed::AddTrusted(prepared) => submit_order(login, prepared),
        Reviewed::ChangeTrusted(prepared) => submit_order(login, prepared),
        Reviewed::RemoveTrusted(prepared) => submit_order(login, prepared),
        Reviewed::CreateExemption(prepared) => submit_order(login, prepared),
        Reviewed::ChangeExemption(prepared) => submit_order(login, prepared),
        Reviewed::DeleteExemption(prepared) => submit_order(login, prepared),
    };
    let outcome = match &submitted {
        Ok(_) => PaymentOutcome::Accepted,
        Err(failure) => match order_outcome(failure) {
            PaymentOutcome::NotSent(error) if internal && no_internal_transfers(failure) => {
                let problem = RequestProblem::NotAnInternalRecipient;
                PaymentOutcome::NotSent(BankError::invalid_request(problem, error.detail))
            }
            outcome => outcome,
        },
    };
    let outcome = settled_outcome(login, order_ref, outcome);
    let receipt = submitted.ok();
    let mut status = receipt.as_ref().and_then(OrderReceipt::status);
    let instant_status = match (&receipt, order, &outcome) {
        (Some(receipt), OrderRequest::Transfer(payment), PaymentOutcome::Accepted)
            if payment.kind == PaymentKind::Instant =>
        {
            status = instant::status(login, payment, receipt);
            Some(instant::instant_of(status))
        }
        _ => None,
    };
    // An order that needed neither a TAN nor an approval brings the check
    // only with its receipt.
    if let Some(check) = receipt.as_ref().and_then(OrderReceipt::payee).filter(|_| !login.payee().is_noted()) {
        login.session().note_payee(check);
    }
    let note = login.payee();
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ORDER_ID, receipt.as_ref().and_then(OrderReceipt::order_id).map(OrderId::as_str))
        .text(keys::PROCESSING_REFERENCE, receipt.as_ref().and_then(OrderReceipt::processing_reference))
        .put(keys::PAYMENT_STATUS, status.map(instant::status_number).map(i64::from))
        .text(keys::PAYEE_CHECK_TEXT, note.text.as_str())
        .mark(keys::PAYEE_CHECK_UNREADABLE, note.unreadable);
    OrderResult {
        order_ref,
        outcome,
        payee_verification: note.result.clone(),
        payee_warning_accepted: note.confirmed,
        instant_status,
        extras: extras.build(),
    }
}

fn submit_order<C: Connector, O: Request<Value = OrderReceipt> + Call>(
    login: &mut LoginOperation<'_, C>,
    order: BankPrepared<O>,
) -> Result<OrderReceipt, Failure> {
    login.session().run(move |bank, credentials| bank.submit(credentials, order)).map(|reply| reply.into_value())
}

/// `outcome` as the library's record has it, where the record holds the
/// order: accepted, or in doubt (never reported as failed). A challenge of
/// the order still pending (the operation stopped before answering it) is
/// given up first, so the record says what that means for the order.
fn settled_outcome<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    order_ref: u64,
    outcome: PaymentOutcome,
) -> PaymentOutcome {
    if login.bank.pending_challenge().is_some() {
        if let Err(error) = login.bank.discard_challenge() {
            let detail = crate::errors::bank_error(&error).detail;
            log::warn!("a pending challenge of the order could not be given up: {detail}");
            return PaymentOutcome::Unknown;
        }
    }
    match tracked::status_of(&login.bank, order_ref) {
        Some(TrackedStatus::Accepted) => PaymentOutcome::Accepted,
        Some(TrackedStatus::InDoubt(_)) => PaymentOutcome::Unknown,
        None => outcome,
    }
}

fn result(order_ref: u64, outcome: PaymentOutcome) -> OrderResult {
    OrderResult {
        order_ref,
        outcome,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: BankExtras::default(),
    }
}

/// A kind of order the library prepares, and what it does as the app's
/// [`OrderKind`].
trait Prepared: Request<Value = OrderReceipt> + Call + Sized {
    /// The order is the login's, whatever account it names for the bank.
    const OF_LOGIN: bool = false;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind>;

    /// The bank's id of the held order the order acts on, if it acts on one.
    fn held_id(_order: &Self) -> Option<&OrderId> {
        None
    }

    /// What the order pays, or paid; `None` unless it is one payment the app
    /// can represent.
    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        let [payment] = prepared.summary().payments() else { return None };
        Some(HeldPayment {
            payee_name: payment.name().to_owned(),
            payee_iban: payment.iban().as_str().to_owned(),
            payee_bic: payment.bic().map(|bic| bic.as_str().to_owned()),
            amount: mapping::money(payment.amount())?,
            purpose: payment.purpose().unwrap_or_default().to_owned(),
            end_to_end_reference: payment.end_to_end_id().map(str::to_owned),
        })
    }

    /// What the bank charges for the order, where it says so beforehand.
    fn price(_prepared: &BankPrepared<Self>) -> Option<Money> {
        None
    }
}

impl Prepared for CreditTransfer {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        match prepared.summary().kind() {
            BankKind::Transfer => Some(OrderKind::Transfer(PaymentKind::Standard)),
            BankKind::InstantTransfer => Some(OrderKind::Transfer(PaymentKind::Instant)),
            _ => None,
        }
    }
}

impl Prepared for ScheduledTransfer {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        let date = prepared.summary().execution_date().and_then(mapping::date)?;
        Some(OrderKind::Transfer(PaymentKind::Scheduled(date)))
    }
}

impl Prepared for InternalTransfer {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        (prepared.summary().kind() == BankKind::InternalTransfer).then_some(OrderKind::Transfer(PaymentKind::Internal))
    }
}

impl Prepared for CreateStandingOrder {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        exact_schedule(prepared.order().schedule()).map(OrderKind::StandingOrder)
    }
}

impl Prepared for ModifyStandingOrder {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        let schedule = exact_schedule(prepared.order().schedule())?;
        Some(OrderKind::ChangeStandingOrder { schedule, effective: effective_date(prepared)? })
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.order().order_id()
    }
}

impl Prepared for ModifyScheduledTransfer {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        prepared.summary().execution_date().and_then(mapping::date).map(OrderKind::ChangeScheduled)
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.transfer().order_id()
    }
}

impl Prepared for SuspendStandingOrder {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        prepared.summary().suspension().and_then(held::neutral_suspension).map(OrderKind::SuspendStandingOrder)
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.order().order_id()
    }
}

impl Prepared for DeleteStandingOrder {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        Some(OrderKind::DeleteStandingOrder { effective: effective_date(prepared)? })
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.order().order_id()
    }
}

impl Prepared for DeleteScheduledTransfer {
    fn kind(_: &BankPrepared<Self>) -> Option<OrderKind> {
        Some(OrderKind::DeleteScheduled)
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.transfer().order_id()
    }
}

impl Prepared for ReturnDirectDebit {
    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        let shown = prepared.summary().debit_return()?;
        let details = returned::details_of(shown.debit())?;
        Some(OrderKind::ReturnDebit { details, reason: returned::reason_of(shown.reason()?)? })
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.debit().order_id()
    }

    /// The debit's, also of a creditor whose IBAN the bank doesn't say, for
    /// which the library names no payment.
    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        returned::payment_of(prepared.summary().debit_return()?.debit())
    }

    fn price(prepared: &BankPrepared<Self>) -> Option<Money> {
        prepared.summary().debit_return()?.price().and_then(mapping::money)
    }
}

impl Prepared for AddTrustedPayee {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        trusted::shown_order(prepared.summary()).map(|order| OrderKind::TrustedPayee(order.into()))
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        trusted::shown_order(prepared.summary()).map(trusted::payee_of)
    }
}

impl Prepared for ChangeTrustedPayee {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        trusted::shown_order(prepared.summary()).map(|order| OrderKind::TrustedPayee(order.into()))
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        Some(order.entry().id())
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        trusted::shown_order(prepared.summary()).map(trusted::payee_of)
    }
}

impl Prepared for RemoveTrustedPayee {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        trusted::shown_order(prepared.summary()).map(|order| OrderKind::TrustedPayee(order.into()))
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        Some(order.entry().id())
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        trusted::shown_order(prepared.summary()).map(trusted::payee_of)
    }
}

impl Prepared for CreateExemptionOrder {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        exemption::shown_order(prepared.summary()).map(|order| OrderKind::Exemption(order.into()))
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        exemption::shown_order(prepared.summary()).as_ref().map(exemption::amount_only)
    }
}

impl Prepared for ChangeExemptionOrder {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        exemption::shown_order(prepared.summary()).map(|order| OrderKind::Exemption(order.into()))
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.order().id()
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        exemption::shown_order(prepared.summary()).as_ref().map(exemption::amount_only)
    }
}

impl Prepared for DeleteExemptionOrder {
    const OF_LOGIN: bool = true;

    fn kind(prepared: &BankPrepared<Self>) -> Option<OrderKind> {
        exemption::shown_order(prepared.summary()).map(|order| OrderKind::Exemption(order.into()))
    }

    fn held_id(order: &Self) -> Option<&OrderId> {
        order.order().id()
    }

    fn payment(prepared: &BankPrepared<Self>) -> Option<HeldPayment> {
        exemption::shown_order(prepared.summary()).as_ref().map(exemption::amount_only)
    }
}

/// The date a prepared change or deletion of a standing order applies
/// from: `Some(None)` for its next execution or at once, `None` for a date
/// the app can't represent.
fn effective_date<O: Call>(prepared: &BankPrepared<O>) -> Option<Option<kontofux_model::Date>> {
    match prepared.summary().effective_date() {
        None => Some(None),
        Some(date) => mapping::date(date).map(Some),
    }
}

/// The app's form of a schedule the library wrote, if it is exactly that.
fn exact_schedule(
    schedule: &kontofux_fints_banking::ops::StandingOrderSchedule,
) -> Option<kontofux_model::StandingOrderSchedule> {
    listed_schedule(schedule).filter(|listed| listed.exact).map(|listed| listed.schedule)
}

/// The app's form of the library's prepared order.
fn neutral<O: Prepared>(prepared: &BankPrepared<O>) -> Result<PreparedOrder, BankError> {
    let unexpected = |what: &str| BankError::new(BankErrorKind::Backend, format!("the prepared order has {what}"));
    let summary = prepared.summary();
    let payment = O::payment(prepared).ok_or_else(|| unexpected("not one payment, or an amount out of range"))?;
    let kind = O::kind(prepared).ok_or_else(|| unexpected("another kind, date or schedule"))?;
    let conversions = prepared
        .conversions()
        .iter()
        .map(|conversion| {
            let field = match conversion.field() {
                Field::OrderingName => OrderField::OrderingName,
                Field::PayeeName => OrderField::PayeeName,
                Field::Purpose => OrderField::Purpose,
                _ => return Err(unexpected("a conversion of another field")),
            };
            Ok(FieldConversion {
                field,
                original: conversion.original().to_owned(),
                sent: conversion.sent().to_owned(),
            })
        })
        .collect::<Result<Vec<_>, BankError>>()?;
    Ok(PreparedOrder {
        summary: OrderSummary {
            kind,
            account_iban: summary.account().iban().filter(|_| !O::OF_LOGIN).map(|iban| iban.as_str().to_owned()),
            ordering_name: if O::OF_LOGIN { String::new() } else { summary.ordering_name().to_owned() },
            payee_name: payment.payee_name,
            payee_iban: payment.payee_iban,
            payee_bic: payment.payee_bic,
            amount: payment.amount,
            purpose: payment.purpose,
            end_to_end_reference: payment.end_to_end_reference,
            price: O::price(prepared),
        },
        conversions,
        recipe: prepared.to_bytes(),
    })
}
