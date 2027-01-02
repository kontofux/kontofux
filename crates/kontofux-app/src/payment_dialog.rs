/* payment_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What sending a payment order decides and says (the GNOME app's
// `payment_dialog` is the dialog): whether payments are offered at all,
// how sending ended and what the result says. A request that never
// reached a helper sent nothing; any other failure leaves the outcome
// open, and an outcome that isn't certain is shown as "unknown" — never
// as failed or done — with the advice to check with the bank.

use std::collections::HashSet;

use kontofux_banking::{BankErrorKind, Capabilities, PaymentOutcome, RequestProblem, Response};
use kontofux_banking_app::payments::{BeginError, Delivery};
use kontofux_core::extras::keys;
use kontofux_core::recipients::sends_transfers;
use kontofux_core::{
    Database, NotSentReason, OtherOrderKind, PayeeVerification, PaymentOrder, PaymentOrderError, PaymentOrderKind,
    PaymentOrderState, Settings,
};

use crate::bank_prompts::payee_finding_stands_out;
use crate::bank_service::{request_problem_text, BankFailure};
use crate::dates::format_timestamp;
use crate::detail_row::DetailTexts;
use crate::i18n::gettext;
use crate::instant_status::InstantTransferStatus;
use crate::order_review::begin_error_text;
use crate::payment_form::format_amount;
use crate::payment_orders_view::{not_sent_text, order_title, state_label};

/// What the user wants to do, for the availability check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentFeature {
    Transfers,
    StandingOrders,
    /// Setting up, changing, suspending and deleting standing orders.
    StandingOrderChanges,
    /// Listing, changing and deleting transfers on a later date.
    ScheduledTransfers,
    /// Listing direct debits that can be returned, and returning them.
    DebitReturns,
    /// Listing the recipients a login trusts, and changing that list.
    TrustedPayees,
    /// Listing the exemption orders of a login, and changing them.
    ExemptionOrders,
}

/// Why payments aren't offered, if they aren't.
pub fn unavailable_reason(capabilities: &Capabilities, feature: PaymentFeature) -> Option<String> {
    let offered = match feature {
        PaymentFeature::Transfers => capabilities.operations.transfers,
        PaymentFeature::StandingOrders => capabilities.operations.standing_orders,
        PaymentFeature::StandingOrderChanges => {
            capabilities.operations.standing_orders && capabilities.operations.standing_order_changes
        }
        PaymentFeature::ScheduledTransfers => capabilities.operations.dated_transfers,
        PaymentFeature::DebitReturns => capabilities.operations.debit_returns,
        PaymentFeature::TrustedPayees => capabilities.operations.trusted_payees,
        PaymentFeature::ExemptionOrders => capabilities.operations.exemption_orders,
    };
    if offered {
        return None;
    }
    let pays = !matches!(
        feature,
        PaymentFeature::DebitReturns | PaymentFeature::TrustedPayees | PaymentFeature::ExemptionOrders
    );
    // What pays nobody needs no check of a name.
    Some(if !capabilities.verification_of_payee && pays {
        // Translators: {backend} is the name of the banking backend.
        gettext(
            "Sending money requires Verification of Payee, which checks the recipient's name with the bank. The banking backend of this installation ({backend}) doesn't support it, so Kontofux can only fetch balances, transactions and statements here.",
        )
        .replace("{backend}", &capabilities.backend_name)
    } else {
        gettext("The banking backend of this installation doesn't offer this yet.")
    })
}

/// The accounts a new transfer can be sent from (id, name, IBAN), in the
/// sidebar's order: those that send transfers ([`sends_transfers`]), as for
/// the "+" button.
pub fn sender_accounts(database: &Database) -> Vec<(u64, String, Option<String>)> {
    let accounts = database.account_groups.iter().flat_map(|group| &group.accounts);
    accounts
        .filter(|account| sends_transfers(database, account.id))
        .map(|account| {
            let iban = database.account_link(account.id).and_then(|link| link.iban.clone());
            (account.id, account.name.clone(), iban)
        })
        .collect()
}

/// Why no sender is selected in a new transfer opened from the account
/// `requested`: it sends no transfers. `None` if it does, or none was
/// requested.
pub fn cannot_send_text(database: &Database, requested: Option<u64>) -> Option<String> {
    let account = database.account(requested?)?;
    // Translators: {account} is the name of an account.
    (!sends_transfers(database, account.id))
        .then(|| gettext("Transfers can't be sent from “{account}”.").replace("{account}", &account.name))
}

/// What is missing in a new transfer whose sender the user hasn't chosen.
pub fn no_sender_text() -> String {
    gettext("Choose the account to send the money from.")
}

/// One similar order, for the reminder, e.g. "12,34 € to Erika on
/// 16.11.2026, 14:05: Outcome unknown".
pub fn similar_order_line(amount: &str, order: &PaymentOrder) -> String {
    // Translators: {amount} e.g. "12,34 €", {payee} a name, {date} when it
    // was created, {state} e.g. "Outcome unknown".
    gettext("{amount} to {payee} on {date}: {state}")
        .replace("{amount}", amount)
        .replace("{payee}", &order_title(order))
        .replace("{date}", &format_timestamp(order.created_at()))
        .replace("{state}", &state_label(order.state()))
}

/// How sending ended, for the result page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendResult {
    /// The order's recorded outcome, with what the backend reported.
    Recorded {
        state: PaymentOrderState,
        outcome: Option<PaymentOutcome>,
        payee: PayeeResult,
        /// Where an accepted instant transfer stands.
        instant_status: Option<InstantTransferStatus>,
    },
    /// Not sent: the order couldn't be stored or saved first.
    NotStored(String),
    /// An internal transfer, not sent: its bank doesn't offer them for the
    /// payee any more ([`kontofux_banking_app::payments::BeginError::NotInternal`]).
    NotInternal,
    /// A return, not sent: the debit was returned before, or may have been
    /// ([`kontofux_core::PaymentOrderError::AlreadyReturned`]).
    AlreadyReturned,
    /// Not sent: nobody knows what became of an earlier order that comes to
    /// the same ([`kontofux_core::PaymentOrderError::SameOrderOpen`]).
    SameOrderOpen,
}

/// A request that never reached a helper sent nothing (the failure says
/// why); any other failure leaves the outcome open.
pub fn delivery_of(result: Result<Response, BankFailure>) -> (Delivery, Option<BankFailure>) {
    match result {
        Ok(response) => (Delivery::Answered(response), None),
        Err(failure) if failure.sent_nothing() => (Delivery::NotStarted, Some(failure)),
        // A send is never stopped for taking long (only quick local queries
        // are); should it be, its outcome is just as unknown.
        Err(_) => (Delivery::Failed, None),
    }
}

/// What was sent, for the result page.
#[derive(Clone, PartialEq, Eq)]
pub struct OrderSummary {
    pub amount: String,
    pub payee: String,
    pub subject: PaymentSubject,
}

// What the user pays, and tax data, is in no log.
impl std::fmt::Debug for OrderSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderSummary").field("subject", &self.subject).finish_non_exhaustive()
    }
}

impl OrderSummary {
    pub fn of(settings: Settings, order: &PaymentOrder) -> Self {
        Self {
            amount: format_amount(settings, order.amount()),
            payee: match (order.payee_name(), order.kind()) {
                // Translators: as in "the direct debit of 12,50 € by the creditor".
                ("", PaymentOrderKind::DirectDebitReturn(_)) => gettext("the creditor"),
                // Translators: as in "no longer trusts the recipient".
                ("", PaymentOrderKind::Other(_)) => gettext("the recipient"),
                (name, _) => name.to_owned(),
            },
            subject: PaymentSubject::of(order.kind()),
        }
    }
}

/// What a result is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentSubject {
    Transfer,
    StandingOrder,
    StandingOrderChange,
    StandingOrderSuspension,
    StandingOrderDeletion,
    ScheduledTransferChange,
    ScheduledTransferDeletion,
    DebitReturn,
    TrustedPayeeAddition,
    TrustedPayeeChange,
    TrustedPayeeRemoval,
    ExemptionOrder,
    ExemptionOrderChange,
    ExemptionOrderDeletion,
    /// Any other order.
    Other,
}

impl PaymentSubject {
    pub fn of(kind: &PaymentOrderKind) -> Self {
        match kind {
            PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer | PaymentOrderKind::InternalTransfer => {
                Self::Transfer
            }
            PaymentOrderKind::StandingOrder(_) => Self::StandingOrder,
            PaymentOrderKind::StandingOrderChange { .. } => Self::StandingOrderChange,
            PaymentOrderKind::StandingOrderSuspension { .. } => Self::StandingOrderSuspension,
            PaymentOrderKind::StandingOrderDeletion { .. } => Self::StandingOrderDeletion,
            PaymentOrderKind::ScheduledTransferChange { .. } => Self::ScheduledTransferChange,
            PaymentOrderKind::ScheduledTransferDeletion { .. } => Self::ScheduledTransferDeletion,
            PaymentOrderKind::DirectDebitReturn(_) => Self::DebitReturn,
            PaymentOrderKind::Other(other) => match other.kind() {
                Some(OtherOrderKind::TrustedPayeeAddition) => Self::TrustedPayeeAddition,
                Some(OtherOrderKind::TrustedPayeeChange) => Self::TrustedPayeeChange,
                Some(OtherOrderKind::TrustedPayeeRemoval) => Self::TrustedPayeeRemoval,
                Some(OtherOrderKind::ExemptionOrderCreation) => Self::ExemptionOrder,
                Some(OtherOrderKind::ExemptionOrderChange) => Self::ExemptionOrderChange,
                Some(OtherOrderKind::ExemptionOrderRemoval) => Self::ExemptionOrderDeletion,
                None => Self::Other,
            },
            PaymentOrderKind::CollectiveTransfer { .. } => Self::Other,
        }
    }
}

/// What a result page says about an order of one subject.
struct SubjectTexts {
    /// The bank accepted it: title, and text with {amount} and {payee}.
    accepted_title: String,
    accepted: String,
    not_sent_title: String,
    refused_title: String,
    /// That nothing happened at the bank.
    nothing: String,
    /// The outcome is unknown: what to do.
    unknown: String,
}

fn trusted_unknown() -> String {
    gettext(
        "Kontofux can't tell whether your bank has carried out the order. Fetch the list of trusted recipients again to check before you send it again.",
    )
}

fn exemption_unknown() -> String {
    gettext(
        "Kontofux can't tell whether your bank has carried out the order. Fetch the list of exemption orders again to check before you send it again.",
    )
}

// Translators (all below): {amount} e.g. "12,50 €", {payee} a name.
fn subject_texts(subject: PaymentSubject) -> SubjectTexts {
    let unchanged = || gettext("Nothing was changed at your bank.");
    let texts =
        |accepted_title: String, accepted: String, not_sent_title: String, refused_title: String, unknown: String| {
            SubjectTexts { accepted_title, accepted, not_sent_title, refused_title, nothing: unchanged(), unknown }
        };
    match subject {
        PaymentSubject::Transfer => SubjectTexts {
            accepted_title: gettext("Transfer Sent"),
            accepted: gettext("Your bank accepted the transfer of {amount} to {payee}. It can't be undone."),
            not_sent_title: gettext("Transfer Not Sent"),
            refused_title: gettext("Transfer Not Executed"),
            nothing: gettext("No money was sent."),
            unknown: gettext(
                "Kontofux can't tell whether your bank executed the transfer. Don't send it again: check with your bank first, in its online banking or on your statement. Kontofux recognizes the transfer when its booking arrives; record what you found in Payment Orders.",
            ),
        },
        PaymentSubject::StandingOrder => texts(
            gettext("Standing Order Sent"),
            gettext("Your bank accepted the standing order of {amount} to {payee}."),
            gettext("Standing Order Not Sent"),
            gettext("Standing Order Not Set Up"),
            gettext(
                "Kontofux can't tell whether your bank received the standing order. Check with your bank, or fetch the standing orders again, before you send it again.",
            ),
        ),
        PaymentSubject::StandingOrderChange => texts(
            gettext("Standing Order Changed"),
            gettext("Your bank accepted the change of the standing order to {payee} ({amount})."),
            gettext("Change Not Sent"),
            gettext("Standing Order Not Changed"),
            gettext(
                "Kontofux can't tell whether your bank changed the standing order. Fetch the standing orders again to check before you change it again.",
            ),
        ),
        PaymentSubject::StandingOrderSuspension => texts(
            gettext("Standing Order Suspended"),
            gettext("Your bank accepted the suspension of the standing order to {payee} ({amount})."),
            gettext("Suspension Not Sent"),
            gettext("Standing Order Not Suspended"),
            gettext(
                "Kontofux can't tell whether your bank suspended the standing order. Fetch the standing orders again to check before you suspend it again.",
            ),
        ),
        PaymentSubject::StandingOrderDeletion => texts(
            gettext("Standing Order Deleted"),
            gettext("Your bank accepted the deletion of the standing order to {payee} ({amount})."),
            gettext("Deletion Not Sent"),
            gettext("Standing Order Not Deleted"),
            gettext(
                "Kontofux can't tell whether your bank deleted the standing order. Fetch the standing orders again to check.",
            ),
        ),
        PaymentSubject::ScheduledTransferChange => texts(
            gettext("Transfer Changed"),
            gettext("Your bank accepted the change of the scheduled transfer to {payee} ({amount})."),
            gettext("Change Not Sent"),
            gettext("Transfer Not Changed"),
            gettext(
                "Kontofux can't tell whether your bank changed the scheduled transfer. Fetch the scheduled transfers again to check before you change it again.",
            ),
        ),
        PaymentSubject::ScheduledTransferDeletion => texts(
            gettext("Transfer Deleted"),
            gettext("Your bank accepted the deletion of the scheduled transfer to {payee} ({amount}). It won't be executed."),
            gettext("Deletion Not Sent"),
            gettext("Transfer Not Deleted"),
            gettext(
                "Kontofux can't tell whether your bank deleted the scheduled transfer. Fetch the scheduled transfers again to check.",
            ),
        ),
        PaymentSubject::DebitReturn => texts(
            gettext("Return Accepted"),
            gettext("Your bank accepted the return of the direct debit of {amount} by {payee}. The money comes back to your account; what you owe {payee}, you still owe."),
            gettext("Return Not Sent"),
            gettext("Direct Debit Not Returned"),
            gettext(
                "It isn't known whether your bank has carried this out. Check with your bank before sending it again, then record what you found in Payment Orders.",
            ),
        ),
        PaymentSubject::TrustedPayeeAddition => texts(
            gettext("Recipient Trusted"),
            gettext("Your bank accepted {payee} as a trusted recipient."),
            gettext("Order Not Sent"),
            gettext("Recipient Not Trusted"),
            trusted_unknown(),
        ),
        PaymentSubject::TrustedPayeeChange => texts(
            gettext("Trusted Recipient Changed"),
            gettext("Your bank accepted the change of the trusted recipient {payee}."),
            gettext("Change Not Sent"),
            gettext("Trusted Recipient Not Changed"),
            trusted_unknown(),
        ),
        PaymentSubject::TrustedPayeeRemoval => texts(
            gettext("Trusted Recipient Removed"),
            gettext("Your bank accepted the removal and no longer trusts {payee}."),
            gettext("Removal Not Sent"),
            gettext("Trusted Recipient Not Removed"),
            trusted_unknown(),
        ),
        PaymentSubject::ExemptionOrder => texts(
            gettext("Exemption Order Submitted"),
            gettext("Your bank accepted the exemption order of {amount} a year."),
            gettext("Order Not Sent"),
            gettext("Exemption Order Not Accepted"),
            exemption_unknown(),
        ),
        PaymentSubject::ExemptionOrderChange => texts(
            gettext("Exemption Order Changed"),
            gettext("Your bank accepted the change of the exemption order to {amount} a year."),
            gettext("Change Not Sent"),
            gettext("Exemption Order Not Changed"),
            exemption_unknown(),
        ),
        PaymentSubject::ExemptionOrderDeletion => texts(
            gettext("Exemption Order Deleted"),
            gettext("Your bank accepted the deletion of the exemption order of {amount} a year."),
            gettext("Deletion Not Sent"),
            gettext("Exemption Order Not Deleted"),
            exemption_unknown(),
        ),
        PaymentSubject::Other => texts(
            gettext("Order Sent"),
            gettext("Your bank accepted the order."),
            gettext("Order Not Sent"),
            gettext("Order Not Executed"),
            gettext(
                "Kontofux can't tell whether your bank executed the order. Check with your bank before you send it again.",
            ),
        ),
    }
}

/// Whether `result` failed because the bank's record holds orders nobody
/// checked yet: the user goes to Payment Orders.
pub fn blocked_by_unsettled_orders(result: &SendResult) -> bool {
    matches!(
        result,
        SendResult::Recorded { outcome: Some(PaymentOutcome::NotSent(error)), .. }
            if error.kind == BankErrorKind::OrdersUnsettled
    )
}

/// The row right below the result page's title: whether an instant transfer
/// arrived. `None` for any other order. What a failure means says the text.
pub fn result_status(result: &SendResult) -> Option<DetailTexts> {
    match result {
        SendResult::Recorded { instant_status, .. } => instant_status.map(InstantTransferStatus::result_row),
        SendResult::NotStored(_)
        | SendResult::NotInternal
        | SendResult::AlreadyReturned
        | SendResult::SameOrderOpen => None,
    }
}

/// The result page's icon, title and text.
pub fn result_texts(summary: &OrderSummary, result: &SendResult) -> (&'static str, String, String) {
    let texts = subject_texts(summary.subject);
    let nothing = &texts.nothing;
    match result {
        SendResult::NotStored(reason) => ("dialog-error-symbolic", texts.not_sent_title, format!("{reason} {nothing}")),
        // Not "nothing was changed at your bank": the earlier order may have.
        SendResult::AlreadyReturned | SendResult::SameOrderOpen => {
            let refused = BeginError::Order(match result {
                SendResult::SameOrderOpen => PaymentOrderError::SameOrderOpen,
                _ => PaymentOrderError::AlreadyReturned,
            });
            ("dialog-error-symbolic", texts.not_sent_title, begin_error_text(&refused).unwrap_or_default())
        }
        SendResult::NotInternal => {
            let reason = request_problem_text(RequestProblem::NotAnInternalRecipient);
            ("dialog-error-symbolic", texts.not_sent_title, format!("{reason} {nothing}"))
        }
        SendResult::Recorded { state, outcome, instant_status, .. } => match state {
            PaymentOrderState::Accepted if *instant_status == Some(InstantTransferStatus::Failed) => (
                "dialog-warning-symbolic",
                gettext("Instant Transfer Failed"),
                // Translators: {amount} e.g. "12,50 €", {payee} a name.
                gettext(
                    "Your bank accepted the instant transfer of {amount} to {payee}, but reports that it failed afterwards: the money should come back to your account. Check your account before you send it again.",
                )
                .replace("{amount}", &summary.amount)
                .replace("{payee}", &summary.payee),
            ),
            PaymentOrderState::Accepted => (
                "object-select-symbolic",
                texts.accepted_title,
                texts.accepted.replace("{amount}", &summary.amount).replace("{payee}", &summary.payee),
            ),
            PaymentOrderState::Cancelled => (
                "process-stop-symbolic",
                gettext("Cancelled"),
                format!("{} {nothing}", gettext("It was cancelled before it was authorized.")),
            ),
            PaymentOrderState::Rejected { reason } => (
                "dialog-error-symbolic",
                texts.refused_title,
                with_bank_message(format!("{} {nothing}", gettext("Your bank refused it.")), reason.as_deref()),
            ),
            PaymentOrderState::NotSent { reason, bank_message } => {
                // The backend's error says more (e.g. what to change) than
                // the reason recorded with the order.
                let why = match outcome {
                    Some(PaymentOutcome::NotSent(error)) => BankFailure::Bank(error.clone()).user_message(),
                    _ => not_sent_text(*reason),
                };
                (
                    "dialog-error-symbolic",
                    texts.not_sent_title,
                    with_bank_message(format!("{why} {nothing}"), bank_message.as_deref()),
                )
            }
            // `Unknown`, and anything unexpected: never "failed", never
            // "done".
            _ => ("dialog-warning-symbolic", gettext("Outcome Unknown"), texts.unknown),
        },
    }
}

/// `text`, followed by what the bank said, if anything.
pub(crate) fn with_bank_message(text: String, bank_message: Option<&str>) -> String {
    match bank_message {
        Some(message) => format!("{text}\n\n{}\n{message}", gettext("Message from the bank:")),
        None => text,
    }
}

/// What came of the bank's payee check of an order, for the result page and
/// Payment Orders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PayeeResult {
    pub verification: Option<PayeeVerification>,
    /// The user confirmed what the bank wanted confirmed.
    pub confirmed: bool,
    /// The bank answered the check, but its result couldn't be read.
    pub unreadable: bool,
}

impl PayeeResult {
    /// Right after sending.
    pub fn of_outcome(outcome: &kontofux_core::PaymentOutcome) -> Self {
        Self {
            verification: outcome.payee_verification.clone(),
            confirmed: outcome.payee_warning_accepted,
            unreadable: outcome.extras.has(keys::PAYEE_CHECK_UNREADABLE),
        }
    }

    /// Of a stored order.
    pub fn of_order(order: &PaymentOrder) -> Self {
        Self {
            verification: order.payee_verification().cloned(),
            confirmed: order.payee_warning_accepted(),
            unreadable: order.extras().has(keys::PAYEE_CHECK_UNREADABLE),
        }
    }

    /// Whether the user sent the order against a warning. Up to 0.0.8, a
    /// match the bank wanted confirmed was recorded as one, too.
    fn sent_anyway(&self) -> bool {
        self.confirmed && self.verification != Some(PayeeVerification::Match)
    }

    /// Whether the bank answered a check at all. An order confirmed without
    /// any result is one whose result couldn't be read: up to 0.0.8 nothing
    /// else recorded that.
    fn was_checked(&self) -> bool {
        self.verification.is_some() || self.unreadable || self.confirmed
    }

    /// Whether the text has to stand out.
    pub fn stands_out(&self) -> bool {
        self.was_checked() && (self.sent_anyway() || payee_finding_stands_out(self.verification.as_ref()))
    }

    /// What the check found and whether the user sent the order anyway;
    /// `None` if the bank checked nothing.
    pub fn text(&self) -> Option<String> {
        let found = match &self.verification {
            Some(PayeeVerification::Match) => gettext("The payee name matched the account."),
            Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) => {
                gettext("The payee name almost matched; the account holder is “{name}”.").replace("{name}", name)
            }
            Some(PayeeVerification::CloseMatch { suggested_name: None }) => gettext("The payee name almost matched."),
            Some(PayeeVerification::NoMatch) => gettext("The payee name did not match the account."),
            Some(PayeeVerification::NotPossible) => gettext("The payee name could not be checked."),
            Some(PayeeVerification::NoDeviationReported) => {
                gettext("Your bank reported no deviation of the payee name, but did not confirm it.")
            }
            None if self.was_checked() => {
                gettext("Your bank checked the payee name, but Kontofux couldn't read the result.")
            }
            None => return None,
        };
        Some(if self.sent_anyway() { format!("{found} {}", gettext("You chose to send it anyway.")) } else { found })
    }
}

/// Whether the result page of an order of `kind` offers "Correct and Try
/// Again", back to the form: for a new transfer that is recorded as
/// cancelled, rejected or not sent. Never where the bank may have executed it
/// (unknown, accepted, an instant transfer that failed afterwards), and not
/// while orders nobody checked block every new one.
pub fn offers_correction(kind: &PaymentOrderKind, result: &SendResult) -> bool {
    let new_transfer = matches!(
        kind,
        PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer | PaymentOrderKind::InternalTransfer
    );
    let nothing_sent = match result {
        SendResult::Recorded { state, .. } => match state {
            PaymentOrderState::Cancelled | PaymentOrderState::Rejected { .. } => true,
            PaymentOrderState::NotSent { reason, .. } => *reason != NotSentReason::OrdersUnsettled,
            _ => false,
        },
        SendResult::NotStored(_) | SendResult::AlreadyReturned | SendResult::SameOrderOpen => false,
        SendResult::NotInternal => true,
    };
    new_transfer && nothing_sent && !blocked_by_unsettled_orders(result)
}

/// Whether the form proposes a normal transfer after an order of `kind`: after
/// an internal one its bank refused or doesn't take to that account. The user
/// reviews and sends the normal one like any other. Not after a refused TAN,
/// which says nothing about the order.
pub fn proposes_normal_transfer(kind: &PaymentOrderKind, result: &SendResult) -> bool {
    let not_taken = match result {
        SendResult::NotInternal => true,
        SendResult::Recorded { outcome: Some(PaymentOutcome::Rejected { over_tan, .. }), .. } => !over_tan,
        SendResult::Recorded { outcome: Some(PaymentOutcome::NotSent(error)), .. } => {
            error.problem == Some(RequestProblem::NotAnInternalRecipient)
        }
        SendResult::Recorded { .. }
        | SendResult::NotStored(_)
        | SendResult::AlreadyReturned
        | SendResult::SameOrderOpen => false,
    };
    *kind == PaymentOrderKind::InternalTransfer && not_taken
}

/// How a transfer may be carried out other than at once: an instant transfer,
/// or on a chosen date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionChoices {
    pub instant: bool,
    pub date: bool,
}

impl ExecutionChoices {
    /// What the form shows of what the bank offers (`self`), with an
    /// `internal` transfer or an `instant` one switched on: an internal one is
    /// neither instant nor on a date, an instant one has no date.
    pub fn shown(self, internal: bool, instant: bool) -> Self {
        let shown = Self { instant: self.instant && !internal, date: self.date && !internal };
        Self { date: shown.date && !(shown.instant && instant), ..shown }
    }
}

/// When New Transfer offers "Internal Transfer", and when it switches it on
/// by itself: as soon as sender and payee allow it
/// (`kontofux_core::recipients::offers_internal_transfer`). After that the
/// switch is the user's, until another sender or payee is entered; it isn't
/// switched on again for a pair it was switched off for.
#[derive(Default)]
pub struct InternalOffer {
    /// The sender and the payee's IBAN the switch was last set for.
    offered_for: Option<(u64, String)>,
    /// Those it was switched off for: by the user, or as the bank didn't take
    /// one.
    switched_off: HashSet<(u64, String)>,
}

/// What becomes of the switch "Internal Transfer".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalSwitch {
    Hidden,
    Shown { on: bool },
}

impl InternalOffer {
    /// The switch after a change of the form, now with this sender and payee
    /// if they allow an internal transfer; `None`: it stays as it is. It isn't
    /// switched on over what the user chose already (`chose_execution`: an
    /// instant transfer or a date), which it would discard.
    pub fn update(&mut self, allowed: Option<(u64, String)>, chose_execution: bool) -> Option<InternalSwitch> {
        if allowed == self.offered_for {
            return None;
        }
        let on = allowed.as_ref().map(|pair| !chose_execution && !self.switched_off.contains(pair));
        self.offered_for = allowed;
        Some(on.map_or(InternalSwitch::Hidden, |on| InternalSwitch::Shown { on }))
    }

    /// The switch was turned `on` or off for the sender and payee it was last
    /// set for.
    pub fn switched(&mut self, on: bool) {
        let Some(pair) = &self.offered_for else { return };
        if on {
            self.switched_off.remove(pair);
        } else {
            self.switched_off.insert(pair.clone());
        }
    }
}

/// Whether the result page offers to save the payee to the address book:
/// after the bank accepted the transfer, for a payee that is neither one
/// of the user's accounts nor in the address book already
/// (`is_new_payee`).
pub fn offers_save(result: &SendResult, is_new_payee: bool) -> bool {
    is_new_payee && matches!(result, SendResult::Recorded { state: PaymentOrderState::Accepted, .. })
}

#[cfg(test)]
mod tests {
    use kontofux_banking::{BankError, ComponentVersion, SupportedOperations, SupportedTanKinds};
    use kontofux_core::{BackendId, NotSentReason, PaymentRules, Timestamp};

    use super::*;
    use crate::detail_row::StatusMark;

    fn capabilities(vop: bool, operations: SupportedOperations) -> Capabilities {
        Capabilities {
            backend: BackendId::new("example").unwrap(),
            backend_name: "Example Banking".into(),
            components: vec![ComponentVersion { name: "example".into(), version: "1.0".into() }],
            protocols: vec![],
            verification_of_payee: vop,
            operations,
            tan_kinds: SupportedTanKinds::default(),
        }
    }

    #[test]
    fn without_payee_verification_the_reason_names_the_backend() {
        let reading = SupportedOperations { standing_orders: true, ..SupportedOperations::default() };
        let reason = unavailable_reason(&capabilities(false, reading), PaymentFeature::Transfers).unwrap();
        assert!(reason.contains("Example Banking") && reason.contains("Verification of Payee"), "{reason}");
        assert_eq!(unavailable_reason(&capabilities(false, reading), PaymentFeature::StandingOrders), None);
        let changing = PaymentFeature::StandingOrderChanges;
        assert!(unavailable_reason(&capabilities(true, reading), changing).is_some(), "only their list");
        let changes = SupportedOperations { standing_order_changes: true, ..reading };
        assert_eq!(unavailable_reason(&capabilities(true, changes), changing), None);
        let trusting = PaymentFeature::TrustedPayees;
        let reason = unavailable_reason(&capabilities(false, reading), trusting).unwrap();
        assert!(!reason.contains("Verification of Payee"), "{reason}");
        let lists = SupportedOperations { trusted_payees: true, ..reading };
        assert_eq!(unavailable_reason(&capabilities(false, lists), trusting), None);
        let paying = SupportedOperations { transfers: true, ..reading };
        assert_eq!(unavailable_reason(&capabilities(true, paying), PaymentFeature::Transfers), None);
    }

    #[test]
    fn only_requests_that_never_started_count_as_not_sent() {
        for failure in [
            BankFailure::Busy,
            BankFailure::Locked,
            BankFailure::Unavailable("no helper".into()),
            BankFailure::DemoBankOnly,
            BankFailure::DemoOnly,
            BankFailure::NoSandbox,
            // Regression: these exits before the request was sent recorded
            // the order as unknown.
            BankFailure::CancelledBeforeStart,
            BankFailure::OtherBackend,
            BankFailure::StateMismatch("state of another login".into()),
            BankFailure::NoPluginHost,
            // An order to a plugin connection is refused before anything
            // starts.
            BankFailure::NotForPlugins,
        ] {
            // The reason it didn't start is kept for the message.
            assert_eq!(delivery_of(Err(failure.clone())), (Delivery::NotStarted, Some(failure)));
        }
        assert_eq!(delivery_of(Err(BankFailure::Interrupted("lost".into()))), (Delivery::Failed, None));
        assert_eq!(delivery_of(Err(BankFailure::NotResponding)), (Delivery::Failed, None), "the outcome stays unknown");
        // A cancelled operation may have reached the bank.
        assert_eq!(delivery_of(Err(BankFailure::Bank(BankError::cancelled()))), (Delivery::Failed, None));
        let response = Response::StandingOrders(kontofux_banking::HeldListing::all(vec![]));
        assert_eq!(delivery_of(Ok(response.clone())), (Delivery::Answered(response), None));
    }

    fn summary() -> OrderSummary {
        summary_of(PaymentSubject::Transfer)
    }

    fn summary_of(subject: PaymentSubject) -> OrderSummary {
        OrderSummary { amount: "12,34 €".into(), payee: "Erika".into(), subject }
    }

    fn recorded(state: PaymentOrderState, outcome: Option<PaymentOutcome>) -> SendResult {
        SendResult::Recorded { state, outcome, payee: PayeeResult::default(), instant_status: None }
    }

    fn instant(status: InstantTransferStatus) -> SendResult {
        SendResult::Recorded {
            state: PaymentOrderState::Accepted,
            outcome: Some(PaymentOutcome::Accepted),
            payee: PayeeResult::default(),
            instant_status: Some(status),
        }
    }

    #[test]
    fn only_an_accepted_transfer_to_a_new_payee_offers_saving_it() {
        let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
        let unknown = recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown));
        let rejected = recorded(PaymentOrderState::Rejected { reason: None }, None);
        let not_sent = recorded(not_sent(NotSentReason::Network, None), None);
        for (result, is_new_payee, expected) in [
            (&accepted, true, true),
            (&instant(InstantTransferStatus::Received), true, true),
            (&accepted, false, false),
            (&unknown, true, false),
            (&rejected, true, false),
            (&not_sent, true, false),
            (&SendResult::NotStored("disk full".into()), true, false),
        ] {
            assert_eq!(offers_save(result, is_new_payee), expected, "{result:?} {is_new_payee}");
        }
    }

    #[test]
    fn an_outcome_in_doubt_is_never_shown_as_failed_or_done() {
        let (icon, title, text) =
            result_texts(&summary(), &recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown)));
        assert_eq!((icon, title.as_str()), ("dialog-warning-symbolic", "Outcome Unknown"));
        assert!(text.contains("check with your bank") && text.contains("Don't send it again"), "{text}");
        for word in ["sent", "accepted", "failed", "refused", "No money"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
    }

    #[test]
    fn an_instant_transfer_says_where_it_stands() {
        for (status, value) in [
            (InstantTransferStatus::Received, "Received by Payee"),
            (InstantTransferStatus::NotConfirmed, "Not Confirmed Yet"),
            (InstantTransferStatus::NotReported, "Not Reported by Bank"),
        ] {
            let result = instant(status);
            let row = result_status(&result).unwrap();
            assert_eq!((row.title.as_str(), row.value.text.as_str()), ("Instant Transfer Status", value));
            // The row says it, not one more sentence.
            let (_, title, text) = result_texts(&summary(), &result);
            assert_eq!(title, "Transfer Sent");
            assert!(text.ends_with("It can't be undone."), "{text}");
        }
        let failed = instant(InstantTransferStatus::Failed);
        let row = result_status(&failed).unwrap();
        assert_eq!((row.value.text.as_str(), row.mark), ("Failed", Some(StatusMark::Failed)));
        let (icon, title, text) = result_texts(&summary(), &failed);
        assert_eq!((icon, title.as_str()), ("dialog-warning-symbolic", "Instant Transfer Failed"));
        assert!(text.contains("come back"), "{text}");
    }

    #[test]
    fn only_an_instant_transfer_has_a_status_row() {
        for result in [
            recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted)),
            recorded(PaymentOrderState::Unknown, None),
            SendResult::NotStored("disk full".into()),
        ] {
            assert_eq!(result_status(&result), None, "{result:?}");
        }
    }

    #[test]
    fn too_many_unsettled_orders_lead_to_payment_orders() {
        let error = BankError::new(BankErrorKind::OrdersUnsettled, "record full");
        let state = PaymentOrderState::NotSent { reason: NotSentReason::OrdersUnsettled, bank_message: None };
        let result = recorded(state, Some(PaymentOutcome::NotSent(error)));
        assert!(blocked_by_unsettled_orders(&result));
        let (_, title, text) = result_texts(&summary(), &result);
        assert_eq!(title, "Transfer Not Sent");
        assert!(text.contains("Payment Orders") && text.contains("No money was sent"), "{text}");
        assert!(!blocked_by_unsettled_orders(&recorded(PaymentOrderState::Unknown, None)));
    }

    #[test]
    fn every_kind_of_order_has_its_own_result_and_says_nothing_changed_when_nothing_did() {
        let subjects = [
            PaymentSubject::Transfer,
            PaymentSubject::StandingOrder,
            PaymentSubject::StandingOrderChange,
            PaymentSubject::StandingOrderSuspension,
            PaymentSubject::StandingOrderDeletion,
            PaymentSubject::ScheduledTransferChange,
            PaymentSubject::ScheduledTransferDeletion,
        ];
        let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
        let unknown = recorded(PaymentOrderState::Unknown, None);
        let mut titles = Vec::new();
        for subject in subjects {
            let (_, title, text) = result_texts(&summary_of(subject), &accepted);
            assert!(text.contains("12,34 €") && text.contains("Erika"), "{subject:?}: {text}");
            titles.push(title);
            let (_, title, text) = result_texts(&summary_of(subject), &unknown);
            assert_eq!(title, "Outcome Unknown");
            assert!(text.contains("can't tell"), "{subject:?}: {text}");
            let (_, _, text) = result_texts(&summary_of(subject), &recorded(PaymentOrderState::Cancelled, None));
            assert!(text.contains("No money was sent") || text.contains("Nothing was changed"), "{text}");
        }
        // One that may pay nobody, or several.
        let (_, title, text) = result_texts(&summary_of(PaymentSubject::Other), &accepted);
        assert!(!text.contains("Erika"), "{text}");
        titles.push(title);
        let (_, _, text) = result_texts(&summary_of(PaymentSubject::Other), &unknown);
        assert!(text.contains("can't tell"), "{text}");
        let mut distinct = titles.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), titles.len(), "{titles:?}");
    }

    #[test]
    fn every_outcome_has_its_own_result() {
        let results = [
            recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted)),
            recorded(PaymentOrderState::Cancelled, Some(PaymentOutcome::Cancelled)),
            recorded(PaymentOrderState::Rejected { reason: Some("9010 abgelehnt".into()) }, None),
            recorded(PaymentOrderState::Unknown, None),
            SendResult::NotStored("Not stored.".into()),
            recorded(not_sent(NotSentReason::Network, None), None),
        ];
        // Not stored and not sent are both "not sent"; their texts differ.
        let titles: Vec<(String, String)> = results
            .iter()
            .map(|r| {
                let (_, title, text) = result_texts(&summary(), r);
                (title, text)
            })
            .collect();
        for (index, title) in titles.iter().enumerate() {
            assert!(!titles[..index].contains(title), "{title:?}");
        }
        let (_, _, accepted) = result_texts(&summary(), &results[0]);
        assert!(accepted.contains("12,34 €") && accepted.contains("Erika") && accepted.contains("can't be undone"));
        let (_, _, rejected) = result_texts(&summary(), &results[2]);
        assert!(rejected.contains("9010 abgelehnt") && rejected.contains("No money was sent"));
        let (_, _, unknown) = result_texts(&summary(), &results[3]);
        assert!(unknown.contains("Don't send it again"));
    }

    fn not_sent(reason: NotSentReason, bank_message: Option<&str>) -> PaymentOrderState {
        PaymentOrderState::NotSent { reason, bank_message: bank_message.map(Into::into) }
    }

    #[test]
    fn a_failure_before_sending_says_why_and_that_nothing_was_sent() {
        let error = BankError::new(BankErrorKind::BadCredentials, "9942");
        let state = not_sent(NotSentReason::BadCredentials, Some("9942 PIN falsch"));
        let result = recorded(state.clone(), Some(PaymentOutcome::NotSent(error)));
        let (_, title, text) = result_texts(&summary(), &result);
        assert_eq!(title, "Transfer Not Sent");
        assert!(text.contains("PIN") && text.contains("No money was sent"), "{text}");
        assert!(text.contains("9942 PIN falsch"), "{text}");
        // Without the backend's error, the recorded reason speaks.
        let (_, _, text) = result_texts(&summary_of(PaymentSubject::StandingOrder), &recorded(state, None));
        assert!(text.contains("did not accept the PIN") && text.contains("Nothing was changed"), "{text}");
    }

    #[test]
    fn similar_orders_are_listed_with_their_state() {
        let draft = kontofux_core::PaymentDraft {
            account_id: 1,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: kontofux_core::Money::from_minor(1_234, kontofux_core::Currency::EUR),
            purpose: "Rent".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules {
            today: kontofux_core::Date::new(2026, 11, 16).unwrap(),
            instant_transfers: false,
            dated_transfers: false,
        };
        let order = PaymentOrder::validate_draft(&draft, rules, || "KFX1".into(), Timestamp(1_794_830_400)).unwrap();
        let line = similar_order_line("12,34 €", &order);
        assert!(line.starts_with("12,34 € to Erika Mustermann on ") && line.ends_with(": Checked"), "{line}");
    }

    fn payee(verification: Option<PayeeVerification>, confirmed: bool, unreadable: bool) -> PayeeResult {
        PayeeResult { verification, confirmed, unreadable }
    }

    #[test]
    fn the_payee_check_is_reported_and_sending_anyway_stands_out() {
        let unchecked = payee(None, false, false);
        assert_eq!((unchecked.text(), unchecked.stands_out()), (None, false));
        let close = PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) };
        for verification in [
            close,
            PayeeVerification::CloseMatch { suggested_name: None },
            PayeeVerification::NoMatch,
            PayeeVerification::NotPossible,
            PayeeVerification::NoDeviationReported,
        ] {
            let sent = payee(Some(verification.clone()), true, false);
            assert!(sent.text().unwrap().ends_with("You chose to send it anyway."), "{sent:?}");
            assert!(sent.stands_out(), "{sent:?}");
            let found = payee(Some(verification.clone()), false, false);
            assert!(!found.text().unwrap().contains("anyway"), "{found:?}");
            assert_eq!(found.stands_out(), verification != PayeeVerification::NoDeviationReported, "{found:?}");
        }
        let close = PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) };
        assert!(payee(Some(close), true, false).text().unwrap().contains("“Erika Musterfrau”"));
    }

    /// Regression: "You chose to send it anyway" after a match, which 0.0.8
    /// also recorded for orders that are in the database.
    #[test]
    fn a_confirmed_match_was_not_sent_anyway() {
        for confirmed in [false, true] {
            let result = payee(Some(PayeeVerification::Match), confirmed, false);
            assert_eq!(result.text().unwrap(), "The payee name matched the account.");
            assert!(!result.stands_out());
        }
    }

    /// Regression: the check was left out, or only "You chose to send it
    /// anyway" remained of it, also in orders 0.0.8 recorded.
    #[test]
    fn a_result_that_could_not_be_read_is_never_left_out() {
        let unread = "Your bank checked the payee name, but Kontofux couldn't read the result.";
        let anyway = format!("{unread} You chose to send it anyway.");
        for (result, text) in [
            (payee(None, false, true), unread),
            (payee(None, true, true), anyway.as_str()),
            (payee(None, true, false), anyway.as_str()),
        ] {
            assert_eq!(result.text().as_deref(), Some(text));
            assert!(result.stands_out(), "{result:?}");
        }
    }

    /// The result page and Payment Orders later say the same about it.
    #[test]
    fn an_unreadable_payee_check_is_kept_with_the_order() {
        let mut database = kontofux_core::Database::empty();
        let eur = kontofux_core::Currency::EUR;
        let zero = kontofux_core::Money::zero(eur);
        let account_id =
            database.add_account("Bank", "Main Account".into(), kontofux_core::AccountType::Checking, zero);
        let draft = kontofux_core::PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: kontofux_core::Money::from_minor(1_234, eur),
            purpose: "Rent".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules {
            today: kontofux_core::Date::new(2026, 12, 16).unwrap(),
            instant_transfers: false,
            dated_transfers: false,
        };
        let now = Timestamp(1_797_400_000);
        for unreadable in [true, false] {
            let reference = || format!("KFX{unreadable}");
            let order = PaymentOrder::validate_draft(&draft, rules, reference, now).unwrap();
            let id = database.add_payment_order(order, now).unwrap();
            let mut extras = kontofux_core::BankExtras::builder();
            extras.mark(keys::PAYEE_CHECK_UNREADABLE, unreadable);
            let outcome = kontofux_core::PaymentOutcome {
                state: PaymentOrderState::Accepted,
                payee_verification: None,
                payee_warning_accepted: false,
                instant_status: None,
                extras: extras.build(),
            };
            let shown = PayeeResult::of_outcome(&outcome);
            database.record_payment_outcome(id, outcome, now).unwrap();
            assert_eq!(shown, payee(None, false, unreadable));
            assert_eq!(PayeeResult::of_order(database.payment_order(id).unwrap()), shown);
        }
    }

    #[test]
    fn an_internal_transfer_is_proposed_once_per_payee_and_never_over_a_date() {
        use InternalSwitch::{Hidden, Shown};
        let savings = || Some((1, "DE02120300000000202051".to_owned()));
        let joint = || Some((1, "DE89370400440532013000".to_owned()));
        let mut offer = InternalOffer::default();
        assert_eq!(offer.update(None, false), None, "hidden from the start");
        assert_eq!(offer.update(savings(), false), Some(Shown { on: true }));
        assert_eq!(offer.update(savings(), false), None, "the user's choice from now on");
        assert_eq!(offer.update(joint(), false), Some(Shown { on: true }));
        assert_eq!(offer.update(None, false), Some(Hidden));
        assert_eq!(offer.update(joint(), true), Some(Shown { on: false }), "a date would be lost");
        assert_eq!(offer.update(joint(), false), None);
    }

    #[test]
    fn an_internal_transfer_switched_off_stays_off_for_that_payee() {
        use InternalSwitch::{Hidden, Shown};
        let savings = || Some((1, "DE02120300000000202051".to_owned()));
        let joint = || Some((1, "DE89370400440532013000".to_owned()));
        let mut offer = InternalOffer::default();
        offer.switched(false);
        assert_eq!(offer.update(savings(), false), Some(Shown { on: true }), "nothing was switched off yet");
        offer.switched(false);
        assert_eq!(offer.update(joint(), false), Some(Shown { on: true }));
        assert_eq!(offer.update(savings(), false), Some(Shown { on: false }));
        assert_eq!(offer.update(None, false), Some(Hidden));
        offer.switched(true);
        assert_eq!(offer.update(savings(), false), Some(Shown { on: false }));
        offer.switched(true);
        assert_eq!(offer.update(joint(), false), Some(Shown { on: true }));
        assert_eq!(offer.update(savings(), false), Some(Shown { on: true }), "switched on again");
    }

    #[test]
    fn an_internal_transfer_is_neither_instant_nor_on_a_date() {
        let choices = |instant, date| ExecutionChoices { instant, date };
        for (offered, internal, instant, shown) in [
            (choices(true, true), false, false, choices(true, true)),
            (choices(true, true), false, true, choices(true, false)),
            (choices(true, true), true, false, choices(false, false)),
            (choices(true, true), true, true, choices(false, false)),
            (choices(false, true), false, true, choices(false, true)),
            (choices(true, false), false, false, choices(true, false)),
            (choices(false, false), false, false, choices(false, false)),
        ] {
            assert_eq!(offered.shown(internal, instant), shown, "{offered:?} {internal} {instant}");
        }
    }

    /// The earlier return may have changed something at the bank.
    #[test]
    fn a_return_refused_as_a_second_one_doesnt_say_that_nothing_changed() {
        let summary =
            OrderSummary { amount: "1 €".into(), payee: "Max".into(), subject: PaymentSubject::DebitReturn };
        let (_, title, text) = result_texts(&summary, &SendResult::AlreadyReturned);
        assert_eq!(title, "Return Not Sent");
        assert!(text.contains("accepted already") && !text.contains("Nothing was changed"), "{text}");
        let (_, _, unknown) = result_texts(&summary, &recorded(PaymentOrderState::Unknown, None));
        assert!(unknown.contains("before sending it again"), "{unknown}");
    }

    /// Nobody knows whether the earlier order was carried out, so nothing says
    /// that nothing was changed.
    #[test]
    fn the_same_trusted_recipient_order_again_says_what_stands_in_its_way() {
        let (_, title, text) =
            result_texts(&summary_of(PaymentSubject::TrustedPayeeRemoval), &SendResult::SameOrderOpen);
        assert_eq!(title, "Removal Not Sent");
        assert!(text.contains("it isn't known") && text.contains("Nothing was sent now"), "{text}");
        assert!(!text.contains("Nothing was changed"), "{text}");
        assert!(!offers_correction(&PaymentOrderKind::Transfer, &SendResult::SameOrderOpen));
        assert!(!proposes_normal_transfer(&PaymentOrderKind::InternalTransfer, &SendResult::SameOrderOpen));
    }

    #[test]
    fn a_trusted_recipients_result_says_who_it_is_and_what_to_do_in_doubt() {
        let subjects = [
            PaymentSubject::TrustedPayeeAddition,
            PaymentSubject::TrustedPayeeChange,
            PaymentSubject::TrustedPayeeRemoval,
        ];
        for subject in subjects {
            let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
            let (_, _, text) = result_texts(&summary_of(subject), &accepted);
            assert!(text.contains("Erika") && !text.contains("12,34"), "{text}");
            let unknown = recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown));
            let (_, title, text) = result_texts(&summary_of(subject), &unknown);
            assert_eq!(title, "Outcome Unknown");
            assert!(text.contains("Fetch the list of trusted recipients again"), "{text}");
            let changed = BankError::invalid_request(RequestProblem::ListedEntryChanged, "x");
            let changed = recorded(not_sent(NotSentReason::Refused, None), Some(PaymentOutcome::NotSent(changed)));
            let (_, _, text) = result_texts(&summary_of(subject), &changed);
            assert!(text.contains("no longer has the entry") && text.contains("Nothing was changed"), "{text}");
        }
    }

    #[test]
    fn an_exemption_orders_result_says_its_amount_and_what_to_do_in_doubt() {
        let subjects = [
            PaymentSubject::ExemptionOrder,
            PaymentSubject::ExemptionOrderChange,
            PaymentSubject::ExemptionOrderDeletion,
        ];
        for subject in subjects {
            let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
            let (_, _, text) = result_texts(&summary_of(subject), &accepted);
            assert!(text.contains("12,34") && !text.contains("Erika"), "{text}");
            let unknown = recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown));
            let (_, title, text) = result_texts(&summary_of(subject), &unknown);
            assert_eq!(title, "Outcome Unknown");
            assert!(text.contains("Fetch the list of exemption orders again"), "{text}");
        }
        let printed = format!("{:?}", summary_of(PaymentSubject::ExemptionOrder));
        assert!(!printed.contains("12,34"), "{printed}");
    }

    #[test]
    fn only_an_internal_transfer_the_bank_doesnt_take_leads_to_a_normal_one() {
        let internal = PaymentOrderKind::InternalTransfer;
        let not_sent_because =
            |error| recorded(not_sent(NotSentReason::Refused, None), Some(PaymentOutcome::NotSent(error)));
        let refused = not_sent_because(BankError::invalid_request(RequestProblem::NotAnInternalRecipient, "x"));
        let summary = OrderSummary { amount: "1 €".into(), payee: "Max".into(), subject: PaymentSubject::Transfer };
        for not_taken in [&refused, &SendResult::NotInternal] {
            let (_, title, text) = result_texts(&summary, not_taken);
            assert_eq!(title, "Transfer Not Sent");
            assert!(text.contains("normal transfer") && text.contains("No money was sent."), "{text}");
        }
        let rejected = |over_tan| {
            let outcome = PaymentOutcome::Rejected { reason: None, over_tan };
            recorded(PaymentOrderState::Rejected { reason: None }, Some(outcome))
        };
        for not_taken in [refused, SendResult::NotInternal, rejected(false)] {
            assert!(proposes_normal_transfer(&internal, &not_taken), "{not_taken:?}");
            assert!(offers_correction(&internal, &not_taken), "{not_taken:?}");
            assert!(!proposes_normal_transfer(&PaymentOrderKind::Transfer, &not_taken), "{not_taken:?}");
        }
        for other in [
            rejected(true),
            recorded(PaymentOrderState::Cancelled, Some(PaymentOutcome::Cancelled)),
            not_sent_because(BankError::invalid_request(RequestProblem::NotAccepted, "x")),
            recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown)),
        ] {
            assert!(!proposes_normal_transfer(&internal, &other), "{other:?}");
        }
    }

    #[test]
    fn correcting_is_offered_only_where_a_new_transfer_was_not_sent() {
        let cancelled = recorded(PaymentOrderState::Cancelled, Some(PaymentOutcome::Cancelled));
        let rejected = recorded(PaymentOrderState::Rejected { reason: None }, None);
        let not_sent_network = recorded(not_sent(NotSentReason::Network, None), None);
        for kind in [PaymentOrderKind::Transfer, PaymentOrderKind::InstantTransfer, PaymentOrderKind::InternalTransfer]
        {
            for result in [&cancelled, &rejected, &not_sent_network] {
                assert!(offers_correction(&kind, result), "{kind:?} {result:?}");
            }
            let unsettled = BankError::new(BankErrorKind::OrdersUnsettled, "record full");
            for result in [
                recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown)),
                // The outcome is the recorded one, whatever the helper said.
                recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Cancelled)),
                recorded(PaymentOrderState::Sending, None),
                recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted)),
                recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Cancelled)),
                instant(InstantTransferStatus::Failed),
                instant(InstantTransferStatus::Received),
                recorded(not_sent(NotSentReason::OrdersUnsettled, None), None),
                recorded(not_sent(NotSentReason::Other, None), Some(PaymentOutcome::NotSent(unsettled))),
                SendResult::NotStored("disk full".into()),
            ] {
                assert!(!offers_correction(&kind, &result), "{kind:?} {result:?}");
            }
        }
        let schedule = kontofux_core::StandingOrderSchedule {
            period: kontofux_core::StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 1,
            first_execution: None,
            last_execution: None,
        };
        assert!(!offers_correction(&PaymentOrderKind::StandingOrder(schedule), &cancelled), "only New Transfer has it");
    }
}
