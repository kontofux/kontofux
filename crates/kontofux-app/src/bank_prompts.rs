/* bank_prompts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the questions of a bank operation say (PIN, TAN, approvals, the
// payee warning), in Kontofux's own words; the GNOME app's `bank_prompts`
// shows them in dialogs, with the bank's text below as plain text.
//
// The PIN question names the connection from the app's own data
// (`PinContext`), never from what the helper says. When the operation
// sends an order, the TAN, approval and payee warning questions restate
// what is being authorised — payee, IBAN, amount, execution — from the
// app's own order (`OrderContext`, built from the request the app sent),
// so the user can compare it with the TAN device or banking app, and the
// name they entered with the account holder's.

use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::plugin::PluginLink;
use kontofux_banking::{
    ConnectionRef, DecoupledPrompt, OrderRequest, PayeeVerificationPrompt, PaymentKind, Request, TanChallenge,
};
use kontofux_core::{
    ConnectionKind, Date, ExemptionChange, HeldPayment, Money, PayeeVerification, PaymentOrder, StandingOrderSchedule,
    StandingOrderSuspension, TrustedPayeeOrder,
};

use crate::bank_progress::BeforeOrder;
use crate::exemption_orders::{self, ShowAmount};
use crate::i18n::{gettext, ngettext};
use crate::trusted_payees;

/// What an operation's order is, as the app sent it: the trusted facts the
/// dialogs that authorise it restate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderContext {
    Payment(PaymentFacts),
    /// Pays nothing.
    TrustedPayee(TrustedPayeeOrder),
    /// Pays nothing either; its amount is one exempted from tax.
    Exemption {
        change: ExemptionChange,
        /// The bank code of the institution that holds it, if that isn't the
        /// login's bank.
        elsewhere: Option<String>,
    },
}

/// A payment, or an action on one the bank holds or booked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentFacts {
    pub action: OrderAction,
    pub payee_name: String,
    /// Normalized.
    pub payee_iban: String,
    pub amount: Money,
    pub execution: Execution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderAction {
    Transfer,
    InstantTransfer,
    InternalTransfer,
    NewStandingOrder,
    ChangeStandingOrder,
    SuspendStandingOrder(StandingOrderSuspension),
    DeleteStandingOrder,
    ChangeScheduledTransfer,
    DeleteScheduledTransfer,
    /// The payee is the debit's creditor.
    ReturnDebit,
}

/// When the order is executed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Execution {
    AsSoonAsPossible,
    On(Date),
    Schedule(StandingOrderSchedule),
    /// Nothing is executed on a day: the direct debit to return was booked
    /// then.
    Booked(Date),
}

impl OrderContext {
    /// The order `request` sends, if it sends one; `stored` finds the app's own
    /// record of it by its id.
    pub fn of(request: &Request, stored: impl FnOnce(u64) -> Option<PaymentOrder>) -> Option<Self> {
        let Request::SubmitOrder { order, .. } = request else { return None };
        let held = |action, payment: &HeldPayment, execution| PaymentFacts {
            action,
            payee_name: payment.payee_name.clone(),
            payee_iban: payment.payee_iban.clone(),
            amount: payment.amount,
            execution,
        };
        Some(Self::Payment(match order {
            OrderRequest::Transfer(payment) | OrderRequest::ChangeScheduled { order: payment, .. } => PaymentFacts {
                action: match (order, payment.kind) {
                    (OrderRequest::ChangeScheduled { .. }, _) => OrderAction::ChangeScheduledTransfer,
                    (_, PaymentKind::Instant) => OrderAction::InstantTransfer,
                    (_, PaymentKind::Internal) => OrderAction::InternalTransfer,
                    (_, PaymentKind::Standard | PaymentKind::Scheduled(_)) => OrderAction::Transfer,
                },
                payee_name: payment.payee_name.clone(),
                payee_iban: payment.payee_iban.clone(),
                amount: payment.amount,
                execution: match payment.kind {
                    PaymentKind::Scheduled(date) => Execution::On(date),
                    PaymentKind::Standard | PaymentKind::Instant | PaymentKind::Internal => Execution::AsSoonAsPossible,
                },
            },
            OrderRequest::StandingOrder(standing) | OrderRequest::ChangeStandingOrder { order: standing, .. } => {
                PaymentFacts {
                    action: if matches!(order, OrderRequest::StandingOrder(_)) {
                        OrderAction::NewStandingOrder
                    } else {
                        OrderAction::ChangeStandingOrder
                    },
                    payee_name: standing.payee_name.clone(),
                    payee_iban: standing.payee_iban.clone(),
                    amount: standing.amount,
                    execution: Execution::Schedule(standing.schedule.clone()),
                }
            }
            OrderRequest::SuspendStandingOrder { held: standing, suspension, .. } => held(
                OrderAction::SuspendStandingOrder(*suspension),
                &standing.payment,
                Execution::Schedule(standing.schedule.clone()),
            ),
            OrderRequest::DeleteStandingOrder { held: standing, .. } => held(
                OrderAction::DeleteStandingOrder,
                &standing.payment,
                Execution::Schedule(standing.schedule.clone()),
            ),
            OrderRequest::DeleteScheduled { held: transfer, .. } => {
                held(OrderAction::DeleteScheduledTransfer, &transfer.payment, Execution::On(transfer.execution_date))
            }
            OrderRequest::ReturnDebit { payment, details, .. } => {
                held(OrderAction::ReturnDebit, payment, Execution::Booked(details.booked_on))
            }
            OrderRequest::TrustedPayee { order, .. } => return Some(Self::TrustedPayee(order.clone())),
            OrderRequest::Exemption { order_ref, order, .. } => {
                let elsewhere = stored(*order_ref).and_then(|order| order.exemption_elsewhere().map(str::to_owned));
                return Some(Self::Exemption { change: order.clone(), elsewhere });
            }
        }))
    }
}

/// The rows restating `order` (title, value), its amounts as `show` writes
/// them: in the user's number format. With `entered_name_title`, the payee
/// row is titled that way (the payee warning compares it with the account
/// holder's name).
pub fn order_rows(order: &OrderContext, show: ShowAmount, entered_name_title: Option<&str>) -> Vec<(String, String)> {
    let named = |kind: String, details: Vec<(String, String)>| {
        std::iter::once((gettext("Order"), kind)).chain(details).collect::<Vec<_>>()
    };
    let order = match order {
        OrderContext::Payment(order) => order,
        OrderContext::TrustedPayee(order) => {
            return named(trusted_payees::kind_label(order), trusted_payees::detail_rows(order));
        }
        OrderContext::Exemption { change, elsewhere } => {
            let rows = exemption_orders::detail_rows(change, elsewhere.as_deref(), show);
            return named(exemption_orders::kind_label(change), rows);
        }
    };
    let action = match order.action {
        OrderAction::Transfer => gettext("Transfer"),
        OrderAction::InstantTransfer => gettext("Instant transfer"),
        OrderAction::InternalTransfer => gettext("Internal transfer"),
        OrderAction::NewStandingOrder => gettext("New standing order"),
        OrderAction::ChangeStandingOrder => gettext("Standing order change"),
        OrderAction::SuspendStandingOrder(suspension) => {
            // Translators: {skipped} says which executions are skipped,
            // e.g. "the next 2 executions".
            gettext("Suspension of a standing order: {skipped}").replace("{skipped}", &suspension_text(suspension))
        }
        OrderAction::DeleteStandingOrder => gettext("Deletion of a standing order"),
        OrderAction::ChangeScheduledTransfer => gettext("Change of a scheduled transfer"),
        OrderAction::DeleteScheduledTransfer => gettext("Deletion of a scheduled transfer"),
        OrderAction::ReturnDebit => gettext("Return of a direct debit"),
    };
    let execution = match &order.execution {
        Execution::AsSoonAsPossible => (gettext("Execution"), gettext("As soon as possible")),
        Execution::On(date) => (gettext("Execution"), crate::dates::format_date(*date)),
        Execution::Booked(date) => (gettext("Booking Date"), crate::dates::format_date(*date)),
        Execution::Schedule(schedule) => {
            let mut text = crate::payment_form::schedule_text(schedule);
            if let Some(first) = schedule.first_execution {
                text =
                    format!("{text} · {}", gettext("from {date}").replace("{date}", &crate::dates::format_date(first)));
            }
            (gettext("Schedule"), text)
        }
    };
    let name_title = match (entered_name_title, order.action) {
        (Some(title), _) => title.to_owned(),
        (None, OrderAction::ReturnDebit) => gettext("Creditor"),
        (None, _) => gettext("Recipient"),
    };
    vec![
        (gettext("Order"), action),
        (name_title, order.payee_name.clone()),
        (gettext("IBAN"), kontofux_core::sepa::normalize_iban(&order.payee_iban)),
        (gettext("Amount"), show(order.amount)),
        execution,
    ]
}

/// Which executions a suspension skips, as part of a sentence.
pub fn suspension_text(suspension: StandingOrderSuspension) -> String {
    match suspension {
        StandingOrderSuspension::Executions(count) => {
            ngettext("the next execution", "the next {n} executions", u32::from(count))
                .replace("{n}", &count.to_string())
        }
        StandingOrderSuspension::Until(date) => {
            gettext("every execution until {date}").replace("{date}", &crate::dates::format_date(date))
        }
    }
}

/// Whose PIN an operation's PIN dialog asks for: the operation's bank
/// connection as the app knows it, never what the helper says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinContext {
    /// The connection's name in Kontofux, if it has one yet.
    pub name: Option<String>,
    pub login: PinLogin,
}

/// The login whose secret a dialog asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinLogin {
    /// A FinTS login: its online banking PIN.
    FinTs { bank_code: String, login_name: String },
    /// A plugin's login: the password of the service it uses.
    Plugin { plugin: String },
}

impl PinContext {
    /// The context of `connection` (named `name` in Kontofux, if known).
    pub fn of(connection: &ConnectionRef, name: Option<&str>) -> Option<Self> {
        Some(Self::of_kind(&connection.kind, name))
    }

    /// The context of a login of `kind` (a connection's, or one being set
    /// up), named `name` in Kontofux, if known.
    pub fn of_kind(kind: &ConnectionKind, name: Option<&str>) -> Self {
        let login = match kind {
            ConnectionKind::FinTsPinTan(login) => {
                PinLogin::FinTs { bank_code: login.bank_code.clone(), login_name: login.user_id.clone() }
            }
            ConnectionKind::Plugin(login) => PinLogin::Plugin { plugin: login.plugin.to_string() },
        };
        Self { name: clean_name(name), login }
    }

    /// The context of a login of the plugin `plugin`.
    pub fn of_plugin(plugin: &kontofux_core::plugin::PluginId, name: Option<&str>) -> Self {
        Self { name: clean_name(name), login: PinLogin::Plugin { plugin: plugin.to_string() } }
    }
}

fn clean_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned)
}

/// The "Remember PIN" choice offered with a PIN prompt of a bank
/// connection (see `kontofux_banking_app::remembered_pin`).
#[derive(Debug, Clone, Copy)]
pub struct RememberOffer {
    /// The box starts checked.
    pub remember: bool,
    /// The bank has just rejected the stored PIN (now deleted): say so.
    pub stored_rejected: bool,
}

/// What a PIN (or password) dialog says, in Kontofux's own words: whose
/// secret it is, and what remembering it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretTexts {
    pub heading: String,
    pub body: String,
    /// The accessible label of the entry.
    pub entry: String,
    /// The "Remember" check box (with a mnemonic).
    pub remember: String,
    /// What remembering means.
    pub remember_explanation: String,
    /// The stored secret was just rejected (and deleted).
    pub stored_rejected: String,
}

/// The texts of a PIN dialog (a plugin's: a password dialog): whose secret
/// it is. (No other secret is ever asked for: a backend can't put the
/// question for, say, the database password into a dialog of Kontofux's.)
pub fn secret_texts(context: Option<&PinContext>) -> SecretTexts {
    if let Some(PinContext { name, login: PinLogin::Plugin { plugin } }) = context {
        let body = match name {
            Some(name) => {
                gettext("The password the plugin “{plugin}” uses for “{connection}”.").replace("{connection}", name)
            }
            None => gettext("The password the plugin “{plugin}” uses for this connection."),
        }
        .replace("{plugin}", plugin);
        return SecretTexts {
            heading: gettext("Enter Password"),
            body,
            entry: gettext("Password"),
            remember: gettext("_Remember Password"),
            remember_explanation: gettext(
                "The password is kept in your encrypted database, as safe as its password, and given to this connection's plugin only.",
            ),
            stored_rejected: gettext(
                "The service did not accept the stored password, so it has been deleted. Please enter the password.",
            ),
        };
    }
    let body = match context {
        Some(PinContext { name, login: PinLogin::FinTs { bank_code, login_name } }) => {
            let whose = match name {
                Some(name) => gettext("The online banking PIN for “{connection}”.").replace("{connection}", name),
                None => gettext("The online banking PIN for this bank connection."),
            };
            let login = gettext("Bank code {bank_code} · Login name {login_name}")
                .replace("{bank_code}", bank_code)
                .replace("{login_name}", login_name);
            format!("{whose}\n{login}")
        }
        _ => gettext("The PIN of your online banking login."),
    };
    SecretTexts {
        heading: gettext("Enter PIN"),
        body,
        entry: gettext("PIN"),
        remember: gettext("_Remember PIN"),
        remember_explanation: gettext(
            "The PIN is kept in your encrypted database, as safe as its password, and entered for you next time. TANs are never stored.",
        ),
        stored_rejected: gettext(
            "Your bank did not accept the stored PIN, so it has been deleted. Please enter the PIN.",
        ),
    }
}

/// What the dialog says that offers to open a plugin's page `link` at
/// `address` (the approval's): its heading, body and the label of its
/// "Open" response.
pub fn link_texts(link: PluginLink, address: &str) -> (String, String, String) {
    let why = match link {
        PluginLink::Renew => gettext("The plugin asks you to renew your consent with its service on this page:"),
        PluginLink::Revoke => gettext("The plugin asks you to open the page where you revoke your consent:"),
        PluginLink::Help => gettext("The plugin asks you to open its help page:"),
    };
    (gettext("Open Page?"), format!("{why}\n{address}"), gettext("_Open"))
}

/// The dialog's heading and instructions for a kind of challenge: Kontofux
/// words every challenge itself; the bank's text follows below.
pub fn tan_instructions(challenge: &TanChallenge) -> (String, String) {
    match challenge {
        TanChallenge::Text => (gettext("Enter TAN"), gettext("Enter the TAN you received from your bank.")),
        TanChallenge::ChipTanManual { .. } => (
            gettext("Enter TAN from Your TAN Generator"),
            gettext(
                "Insert your bank card into the TAN generator and press “TAN”. Enter the start code and the other details from your bank, then type the TAN the generator displays.",
            ),
        ),
        TanChallenge::Flicker { .. } => (
            gettext("Scan the Flicker Code"),
            gettext(
                "Insert your bank card into the TAN generator, press “F”, and hold it against the flicker code with its arrows pointing at the triangles. Then type the TAN the generator displays.",
            ),
        ),
        TanChallenge::Image { .. } => (
            gettext("Scan the Image"),
            gettext("Scan the image with your banking app or TAN reader, then type the TAN it displays."),
        ),
        TanChallenge::Unsupported => (
            gettext("Enter TAN"),
            gettext("Kontofux can't show this kind of TAN challenge. Follow your bank's instructions below, or cancel."),
        ),
    }
}

/// What to type into a TAN generator by hand: the start code, then each
/// data element (`None` for an empty one), with their labels.
pub fn manual_entry_items(code: &FlickerCode) -> Vec<(String, Option<String>)> {
    let mut items = vec![(gettext("Start Code"), Some(code.start_code().to_owned()))];
    for (index, element) in code.data_elements().iter().enumerate() {
        // Translators: {} is the number of a detail to type into a chipTAN
        // generator (1 to 3).
        let label = gettext("Detail {}").replace("{}", &(index + 1).to_string());
        items.push((label, Some(element.value().to_owned()).filter(|value| !value.is_empty())));
    }
    items
}

/// What skipping a TAN or approval that may be skipped (the statements and
/// lists of orders a synchronization fetches along) does.
pub fn skip_hint() -> String {
    gettext("If you skip it, the synchronization goes on without this and asks again on the next day you synchronize.")
}

/// What a TAN or approval the bank wants before an order is for, while the order
/// waits to be sent (`before_order` of the bank service's `Question`).
pub fn before_order_hint(before: BeforeOrder) -> String {
    match before {
        BeforeOrder::Login => gettext("This is only for logging in, which your bank wants confirmed before Kontofux sends your order. If your bank shows an order here, cancel."),
        BeforeOrder::TrustedPayees => gettext("This is only for reading the list of trusted recipients, which Kontofux checks before it sends your order. If your bank shows an order here, cancel."),
        BeforeOrder::ExemptionOrders => gettext("This is only for reading the list of exemption orders, which Kontofux checks before it sends your order. If your bank shows an order here, cancel."),
    }
}

/// Which TAN medium to use, in Kontofux's words; the medium's name is the
/// bank's.
pub fn tan_medium_text(medium: &str) -> String {
    gettext("Use your TAN medium “{medium}”.").replace("{medium}", medium)
}

/// What the bank's payee check found, in one sentence.
pub fn payee_finding(result: Option<&PayeeVerification>) -> String {
    match result {
        Some(PayeeVerification::Match) => gettext("The payee name matches the account."),
        Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) => {
            gettext("The payee name almost matches; the account holder is “{name}”.").replace("{name}", name)
        }
        Some(PayeeVerification::CloseMatch { suggested_name: None }) => gettext("The payee name almost matches."),
        Some(PayeeVerification::NoMatch) => gettext("The payee name does not match the account."),
        Some(PayeeVerification::NotPossible) => gettext("The payee name could not be checked."),
        Some(PayeeVerification::NoDeviationReported) => {
            gettext("Your bank reported no deviation of the payee name, but did not confirm it.")
        }
        None => gettext("Your bank checked the payee name, but Kontofux couldn't read the result."),
    }
}

/// Whether what the payee check found has to stand out: everything but a
/// match and "no deviation reported", which is no match, but no sign of a
/// problem either. A result that couldn't be read is one the user must notice.
pub fn payee_finding_stands_out(result: Option<&PayeeVerification>) -> bool {
    !matches!(result, Some(PayeeVerification::Match | PayeeVerification::NoDeviationReported))
}

/// The heading, instructions and (for an order) the warning of a
/// decoupled-approval dialog.
pub fn decoupled_texts(prompt: &DecoupledPrompt, sends_order: bool) -> (String, String, Option<String>) {
    let mut instructions = match (prompt.retry, prompt.automatic) {
        (false, true) => gettext(
            "Open your banking app and approve the request there. Kontofux notices the approval by itself; choose “Check Now” if you don't want to wait.",
        ),
        (false, false) => {
            gettext("Open your banking app and approve the request there. Then choose “Check Now”.")
        }
        (true, true) => gettext(
            "Your bank hasn't received the approval yet. Approve the request in your banking app; Kontofux keeps checking.",
        ),
        (true, false) => gettext(
            "Your bank hasn't received the approval yet. Approve the request in your banking app, then choose “Check Now” again.",
        ),
    };
    if let Some(left) = prompt.polls_left {
        let checks = ngettext("Your bank allows {n} more check.", "Your bank allows {n} more checks.", left)
            .replace("{n}", &left.to_string());
        instructions = format!("{instructions}\n\n{checks}");
    }
    let warning = sends_order.then(|| {
        gettext(
            "If you cancel now, Kontofux can't tell whether your bank carries out the order: you may have approved it already. Check your account before sending it again.",
        )
    });
    (gettext("Approve in Your Banking App"), instructions, warning)
}

/// The dialog in which the user confirms the result of the bank's payee
/// check, or cancels the payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeeDialog {
    pub heading: String,
    pub body: String,
    /// The label of the response that goes on, with its mnemonic.
    pub go_on: String,
    /// Going on is a deliberate choice against a warning: styled as
    /// destructive.
    pub warns: bool,
}

/// The dialog for `prompt`, by what the bank found: a warning, except for a
/// verified match the bank only wants confirmed.
pub fn payee_dialog(prompt: &PayeeVerificationPrompt) -> PayeeDialog {
    let (heading, finding) = match &prompt.check.result {
        Some(PayeeVerification::Match) => (
            gettext("Payee Name Matches"),
            gettext("The name you entered matches the account holder. Your bank asks you to confirm this before the payment goes on."),
        ),
        Some(PayeeVerification::NoMatch) => (
            gettext("Payee Name Does Not Match"),
            gettext("The name you entered does not match the holder of the account with this IBAN."),
        ),
        Some(PayeeVerification::CloseMatch { .. }) => (
            gettext("Payee Name Almost Matches"),
            gettext("The name you entered is similar to, but not the same as, the name of the account holder."),
        ),
        Some(PayeeVerification::NotPossible) => (
            gettext("Payee Could Not Be Checked"),
            gettext("The recipient's bank could not check whether the name matches the account."),
        ),
        Some(PayeeVerification::NoDeviationReported) => (
            gettext("Payee Name Not Confirmed"),
            gettext("Your bank reported no deviation of the payee name, but did not confirm that it matches."),
        ),
        None => (
            gettext("Result of Payee Check Unknown"),
            gettext("Your bank checked the payee name, but Kontofux couldn't read the result. The name may match the account or not."),
        ),
    };
    if !prompt.is_warning() {
        return PayeeDialog { heading, body: finding, go_on: gettext("_Continue"), warns: false };
    }
    let warning = match &prompt.check.result {
        // Nobody knows of a problem: who bears the risk isn't known either.
        None => gettext(
            "Check the name and the IBAN again before you send the payment. If they don't belong together, the money may go to someone you didn't intend, and you may not get it back.",
        ),
        Some(_) => gettext(
            "If you send the payment anyway, the money may go to someone you didn't intend, and you may not get it back. Your bank no longer bears this risk.",
        ),
    };
    PayeeDialog { heading, body: format!("{finding}\n\n{warning}"), go_on: gettext("_Send Anyway"), warns: true }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{ExemptionList, HeldExemptionOrder, MaritalStatus};

    use super::*;

    fn payment(date: Option<Date>) -> kontofux_banking::PaymentRequest {
        kontofux_banking::PaymentRequest {
            order_ref: 1,
            account: kontofux_banking::AccountRef::default(),
            kind: date.map_or(PaymentKind::Standard, PaymentKind::Scheduled),
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, kontofux_core::Currency::EUR),
            purpose: "Rent".into(),
            end_to_end_reference: "KFX1".into(),
        }
    }

    fn connection() -> kontofux_banking::ConnectionRef {
        kontofux_banking::ConnectionRef {
            kind: kontofux_core::ConnectionKind::FinTsPinTan(kontofux_core::FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "login".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: None,
        }
    }

    fn payment_request(date: Option<Date>) -> Request {
        let payment = payment(date);
        let prepared = kontofux_banking::PreparedOrder {
            summary: kontofux_banking::OrderSummary {
                kind: kontofux_banking::OrderKind::Transfer(payment.kind),
                account_iban: None,
                ordering_name: "Max".into(),
                payee_name: payment.payee_name.clone(),
                payee_iban: payment.payee_iban.clone(),
                payee_bic: payment.payee_bic.clone(),
                amount: payment.amount,
                purpose: payment.purpose.clone(),
                end_to_end_reference: Some(payment.end_to_end_reference.clone()),
                price: None,
            },
            conversions: vec![],
            recipe: vec![1],
        };
        Request::SubmitOrder { connection: connection(), order: OrderRequest::Transfer(payment), prepared }
    }

    #[test]
    fn the_order_is_restated_from_the_request_the_app_sent() {
        let order = OrderContext::of(&payment_request(None), |_| None).unwrap();
        let rows = order_rows(&order, &|_| "123,45 €".to_owned(), None);
        let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(
            values,
            ["Transfer", "Erika Mustermann", "DE02120300000000202051", "123,45 €", "As soon as possible"]
        );
        let dated = OrderContext::of(&payment_request(Some(Date::new(2026, 12, 1).unwrap())), |_| None).unwrap();
        let OrderContext::Payment(dated) = dated else { panic!("a payment") };
        assert_eq!(dated.execution, Execution::On(Date::new(2026, 12, 1).unwrap()));
        // The payee warning titles the name as the user's own entry.
        let rows = order_rows(&order, &|_| "123,45 €".to_owned(), Some("You Entered"));
        assert_eq!(rows[1], ("You Entered".to_owned(), "Erika Mustermann".to_owned()));
        assert_eq!(OrderContext::of(&Request::Capabilities, |_| None), None);
    }

    #[test]
    fn a_standing_order_deletion_is_restated_with_its_schedule() {
        let (connection, payment) = (connection(), payment(None));
        let schedule = StandingOrderSchedule {
            period: kontofux_core::StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 15,
            first_execution: None,
            last_execution: None,
        };
        let held = kontofux_core::HeldStandingOrder {
            backend_ref: "STO-1".into(),
            payment: HeldPayment {
                payee_name: payment.payee_name,
                payee_iban: payment.payee_iban,
                payee_bic: None,
                amount: payment.amount,
                purpose: payment.purpose,
                end_to_end_reference: None,
            },
            schedule: schedule.clone(),
        };
        let order = OrderRequest::DeleteStandingOrder { order_ref: 1, account: payment.account, held, effective: None };
        let prepared = kontofux_banking::PreparedOrder {
            summary: kontofux_banking::OrderSummary {
                kind: order.kind(),
                account_iban: None,
                ordering_name: String::new(),
                payee_name: "Erika Mustermann".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: Money::from_minor(12_345, kontofux_core::Currency::EUR),
                purpose: "Rent".into(),
                end_to_end_reference: None,
                price: None,
            },
            conversions: vec![],
            recipe: vec![],
        };
        let request = Request::SubmitOrder { connection, order, prepared };
        let context = OrderContext::of(&request, |_| None).unwrap();
        let OrderContext::Payment(facts) = &context else { panic!("a payment") };
        assert_eq!(
            (facts.action, &facts.execution),
            (OrderAction::DeleteStandingOrder, &Execution::Schedule(schedule))
        );
        let rows = order_rows(&context, &|_| "123,45 €".to_owned(), None);
        assert_eq!(rows.last().unwrap().1, "Every month on day 15");
    }

    /// Approving a return, the user sees whose debit of which day it is, not
    /// a payment to anyone.
    #[test]
    fn a_return_is_restated_with_its_creditor_and_booking_day() {
        let day = Date::new(2026, 12, 15).unwrap();
        let order = OrderContext::Payment(PaymentFacts {
            action: OrderAction::ReturnDebit,
            payee_name: "Stadtwerke".into(),
            payee_iban: "DE02120300000000202051".into(),
            amount: Money::from_minor(7_800, kontofux_core::Currency::EUR),
            execution: Execution::Booked(day),
        });
        let rows = order_rows(&order, &|_| "78,00 €".to_owned(), None);
        assert_eq!(rows[0].1, "Return of a direct debit");
        assert_eq!(rows[1], ("Creditor".to_owned(), "Stadtwerke".to_owned()));
        assert_eq!(rows[4], ("Booking Date".to_owned(), crate::dates::format_date(day)));
    }

    /// Nothing is paid, and nothing says so; what the TAN is for, and for
    /// whom, does.
    #[test]
    fn an_order_on_a_trusted_recipient_is_restated_without_an_amount() {
        let [entry, _] = kontofux_core::offline_demo::trusted_payees();
        let order = OrderContext::TrustedPayee(TrustedPayeeOrder::Remove(entry.clone()));
        let rows = order_rows(&order, &|_| "0,00 €".to_owned(), None);
        assert_eq!(rows[0], ("Order".to_owned(), "Trusted recipient removal".to_owned()));
        assert!(rows.contains(&("Recipient".to_owned(), entry.name.unwrap())));
        assert!(rows.contains(&("IBAN".to_owned(), entry.iban.unwrap())));
        assert!(!rows.iter().any(|(title, value)| title == "Amount" || value.contains("0,00")), "{rows:?}");
    }

    /// Everything the order tells the bank, also the amount it replaces.
    #[test]
    fn an_exemption_order_is_restated_with_what_it_declares() {
        let entry = kontofux_core::offline_demo::exemption_orders(Date::new(2027, 1, 2).unwrap()).remove(0);
        let held = entry.held().unwrap();
        let details = kontofux_core::ExemptionDetails {
            amount: Money::from_minor(100, kontofux_core::Currency::EUR),
            valid_from: held.valid_from,
            valid_to: None,
            marital_status: held.marital_status.unwrap(),
            partner_consent: false,
        };
        let change = ExemptionChange::Change { held, details };
        let order = OrderRequest::Exemption { order_ref: 1, order: change.clone(), listed_times: 2 };
        let prepared = kontofux_banking::PreparedOrder {
            summary: kontofux_banking::OrderSummary {
                kind: order.kind(),
                account_iban: None,
                ordering_name: String::new(),
                payee_name: String::new(),
                payee_iban: String::new(),
                payee_bic: None,
                amount: change.amount(),
                purpose: String::new(),
                end_to_end_reference: None,
                price: None,
            },
            conversions: vec![],
            recipe: vec![],
        };
        let request = Request::SubmitOrder { connection: connection(), order, prepared };
        let order = OrderContext::of(&request, |_| None).unwrap();
        assert!(order == OrderContext::Exemption { change: change.clone(), elsewhere: None });
        let show = |amount: Money| amount.to_plain_string();
        let rows = order_rows(&order, &show, None);
        assert_eq!(rows[0], ("Order".to_owned(), "Exemption order change".to_owned()));
        assert_eq!(rows[1..], exemption_orders::detail_rows(&change, None, &show));
        assert!(rows.contains(&("Amount Before".to_owned(), "400.00".to_owned())));
        assert!(!format!("{order:?}").contains("400"));

        // Where it is held is the app's own record, not the request's.
        let entries = kontofux_core::offline_demo::exemption_orders(Date::new(2027, 1, 2).unwrap());
        let held = HeldExemptionOrder { marital_status: Some(MaritalStatus::Single), ..entries[2].held().unwrap() };
        let deletion = ExemptionChange::Delete { held, partner_consent: false };
        let list = Some(ExemptionList { entries: &entries, complete: true });
        let stored = PaymentOrder::for_exemption(1, &deletion, list, kontofux_core::Timestamp(0)).unwrap();
        let order = OrderContext::of(&request, |id| (id == 1).then_some(stored)).unwrap();
        let rows = order_rows(&order, &show, None);
        assert_eq!(rows[1], ("Held At".to_owned(), "Another institution, bank code 87654321".to_owned()));
    }

    #[test]
    fn suspensions_say_which_executions_are_skipped() {
        assert_eq!(suspension_text(StandingOrderSuspension::Executions(1)), "the next execution");
        assert_eq!(suspension_text(StandingOrderSuspension::Executions(3)), "the next 3 executions");
        let until = StandingOrderSuspension::Until(Date::new(2027, 3, 1).unwrap());
        assert!(suspension_text(until).starts_with("every execution until "));
        let order = OrderContext::Payment(PaymentFacts {
            action: OrderAction::SuspendStandingOrder(StandingOrderSuspension::Executions(2)),
            payee_name: "Erika".into(),
            payee_iban: "DE02120300000000202051".into(),
            amount: Money::from_minor(1, kontofux_core::Currency::EUR),
            execution: Execution::AsSoonAsPossible,
        });
        assert!(order_rows(&order, &|_| "0,01 €".to_owned(), None)[0].1.contains("the next 2 executions"));
    }

    #[test]
    fn manual_entry_lists_the_start_code_then_the_details() {
        let code = FlickerCode::from_challenge("039870110490631098765432100812345678041,00").unwrap();
        let items = manual_entry_items(&code);
        let values: Vec<Option<&str>> = items.iter().map(|(_, value)| value.as_deref()).collect();
        assert_eq!(values, [Some("1049063"), Some("9876543210"), Some("12345678"), Some("1,00")]);
        assert_eq!(items[0].0, "Start Code");
        assert_eq!(items[3].0, "Detail 3");
    }

    #[test]
    fn empty_details_have_no_value() {
        let code = FlickerCode::new(vec![0x01], "1234", &["", "5"]).unwrap();
        let values: Vec<Option<String>> = manual_entry_items(&code).into_iter().map(|(_, value)| value).collect();
        assert_eq!(values, [Some("1234".into()), None, Some("5".into())]);
    }

    #[test]
    fn every_challenge_kind_has_its_own_instructions() {
        let kinds = [
            TanChallenge::Text,
            TanChallenge::ChipTanManual { code: None },
            TanChallenge::Flicker { code: String::new() },
            TanChallenge::Image(kontofux_banking::image::TanImage::new(1, 1, vec![0; 4]).unwrap()),
        ];
        let instructions: Vec<String> = kinds.iter().map(|kind| tan_instructions(kind).1).collect();
        for (index, text) in instructions.iter().enumerate() {
            assert!(!text.is_empty());
            assert!(!instructions[..index].contains(text), "{text}");
        }
    }

    fn dialog_for(result: Option<PayeeVerification>) -> PayeeDialog {
        payee_dialog(&PayeeVerificationPrompt {
            bank_message: String::new(),
            check: kontofux_banking::PayeeCheck { result, detail: String::new() },
        })
    }

    #[test]
    fn everything_but_a_match_is_a_warning_that_explains_the_risk() {
        let results = [
            (Some(PayeeVerification::NoMatch), "Payee Name Does Not Match"),
            (Some(PayeeVerification::CloseMatch { suggested_name: None }), "Payee Name Almost Matches"),
            (Some(PayeeVerification::NotPossible), "Payee Could Not Be Checked"),
            (Some(PayeeVerification::NoDeviationReported), "Payee Name Not Confirmed"),
            (None, "Result of Payee Check Unknown"),
        ];
        for (result, heading) in results {
            let dialog = dialog_for(result);
            assert_eq!((dialog.heading.as_str(), dialog.go_on.as_str()), (heading, "_Send Anyway"));
            assert!(dialog.warns && dialog.body.contains("may go to someone"), "{dialog:?}");
        }
    }

    /// Regression: a match the bank wanted confirmed was shown with the
    /// warning and the red button of a mismatch.
    #[test]
    fn a_match_the_bank_wants_confirmed_is_no_warning() {
        let dialog = dialog_for(Some(PayeeVerification::Match));
        assert_eq!((dialog.heading.as_str(), dialog.go_on.as_str()), ("Payee Name Matches", "_Continue"));
        assert!(!dialog.warns);
        for word in ["anyway", "risk", "may go to someone"] {
            assert!(!dialog.body.contains(word), "{word}: {}", dialog.body);
        }
    }

    /// Regression: a result Kontofux couldn't read was shown as "found a
    /// problem", or not at all.
    #[test]
    fn a_result_that_can_t_be_read_is_said_to_be_just_that() {
        let texts = [dialog_for(None).body, payee_finding(None)];
        for text in texts {
            assert!(text.contains("couldn't read the result"), "{text}");
            for word in ["problem", "does not match", "no longer bears"] {
                assert!(!text.contains(word), "{word}: {text}");
            }
        }
    }

    #[test]
    fn a_finding_the_user_must_notice_stands_out_beside_a_tan() {
        for (result, stands_out) in [
            (Some(PayeeVerification::Match), false),
            (Some(PayeeVerification::NoDeviationReported), false),
            (Some(PayeeVerification::CloseMatch { suggested_name: None }), true),
            (Some(PayeeVerification::NoMatch), true),
            (Some(PayeeVerification::NotPossible), true),
            (None, true),
        ] {
            assert_eq!(payee_finding_stands_out(result.as_ref()), stands_out, "{result:?}");
        }
    }

    #[test]
    fn every_payee_finding_has_its_own_sentence_naming_the_account_holder() {
        let results = [
            Some(PayeeVerification::Match),
            Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) }),
            Some(PayeeVerification::CloseMatch { suggested_name: None }),
            Some(PayeeVerification::NoMatch),
            Some(PayeeVerification::NotPossible),
            Some(PayeeVerification::NoDeviationReported),
            None,
        ];
        let findings: Vec<String> = results.iter().map(|result| payee_finding(result.as_ref())).collect();
        for (index, finding) in findings.iter().enumerate() {
            assert!(!findings[..index].contains(finding), "{finding}");
        }
        assert!(findings[1].contains("“Erika Musterfrau”"));
    }

    #[test]
    fn the_tan_medium_is_named_as_the_bank_names_it() {
        assert_eq!(tan_medium_text("Mein Handy"), "Use your TAN medium “Mein Handy”.");
    }

    fn approval(automatic: bool, retry: bool, polls_left: Option<u32>) -> DecoupledPrompt {
        DecoupledPrompt { text: String::new(), polls_left, automatic, retry, payee_check: None, skippable: false }
    }

    #[test]
    fn the_approval_dialog_says_who_checks_and_whether_the_bank_has_it_yet() {
        let texts: Vec<String> = [(true, false), (false, false), (true, true), (false, true)]
            .into_iter()
            .map(|(automatic, retry)| decoupled_texts(&approval(automatic, retry, None), false).1)
            .collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!texts[..index].contains(text), "{text}");
        }
        assert!(texts[0].contains("by itself") && texts[2].contains("keeps checking"));
        assert!(texts[2].starts_with("Your bank hasn't received the approval yet"));
    }

    #[test]
    fn the_approval_dialog_names_the_checks_left_and_warns_about_an_order() {
        let (_, text, warning) = decoupled_texts(&approval(true, false, Some(3)), false);
        assert!(text.ends_with("Your bank allows 3 more checks."), "{text}");
        assert_eq!(warning, None);
        let (_, _, warning) = decoupled_texts(&approval(true, false, None), true);
        assert!(warning.unwrap().contains("can't tell whether your bank carries out the order"));
    }

    #[test]
    fn the_pin_dialog_names_the_connection_from_the_apps_data() {
        let connection = connection();
        let context = PinContext::of(&connection, Some("Sparkasse ")).unwrap();
        assert_eq!(context.name.as_deref(), Some("Sparkasse"));
        let texts = secret_texts(Some(&context));
        assert_eq!(texts.heading, "Enter PIN");
        assert_eq!(texts.body, "The online banking PIN for “Sparkasse”.\nBank code 12030000 · Login name login");
        assert_eq!(texts.remember, "_Remember PIN");
        // Before the connection has a name (during setup).
        let unnamed = PinContext::of(&connection, Some("  ")).unwrap();
        assert!(secret_texts(Some(&unnamed)).body.starts_with("The online banking PIN for this"));
    }

    /// A plugin's login is asked for its service's password, naming the
    /// plugin and the connection from the app's data, never a PIN.
    #[test]
    fn a_plugin_s_password_dialog_names_its_plugin_and_connection() {
        use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
        let login = PluginLogin {
            plugin: PluginId::new("example-service").unwrap(),
            signer: SignerId::from_bytes([1; 32]),
            settings: PluginSettings::default(),
        };
        let connection = ConnectionRef { kind: ConnectionKind::Plugin(login), backend_ref: Some("p1.x".into()) };

        let texts = secret_texts(PinContext::of(&connection, Some("Card")).as_ref());

        assert_eq!(texts.heading, "Enter Password");
        assert_eq!(texts.body, "The password the plugin “example-service” uses for “Card”.");
        assert_eq!((texts.entry.as_str(), texts.remember.as_str()), ("Password", "_Remember Password"));
        assert!(!texts.stored_rejected.contains("PIN") && !texts.remember_explanation.contains("PIN"));
        let unnamed = secret_texts(PinContext::of(&connection, None).as_ref());
        assert_eq!(unnamed.body, "The password the plugin “example-service” uses for this connection.");
    }
}
