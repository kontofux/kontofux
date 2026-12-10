/* bank_prompts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Dialogs for the questions a bank operation asks (PIN, TAN, confirmations,
// choices), one `AdwAlertDialog` each.
//
// Everything shown comes from the bank or the banking backend and is
// untrusted: it is always displayed as plain text (labels, rows and dialog
// texts with markup off; underscores in button labels escaped so they
// aren't mnemonics). The protocol has already made sure such text holds no
// control or invisible formatting characters, and that headings and labels
// are single, bounded lines (`kontofux_banking::display`). Secrets are read
// from their entry once, into wiped memory, and the entry is cleared right
// away.
//
// The PIN dialog is worded by Kontofux and names the connection from the
// app's own data (`PinContext`); the backend's text only appears below, as
// its message. "Remember PIN" explains in plain sight what it means.
//
// Closing a dialog (Escape) cancels the question, which cancels the
// operation — except for a plain message with a single button, where it
// just acknowledges it. Dangerous confirmations, decoupled approvals and the
// bank's payee warning never have a default response, so Enter can't
// approve them by accident.
//
// A decoupled approval stays open while the backend asks the bank whether
// the user approved; the backend closes it once the bank has the approval.
// "Check Now" asks at once, "Cancel" gives up (for an order, that leaves
// its fate unknown, and the dialog says so).
//
// TAN dialogs bring Kontofux's own instructions for each kind of challenge
// (text, manual chipTAN, flicker code, image) and show the bank's message
// below them. chipTAN codes always come with their start code and details
// for manual entry; the flicker code's size and speed are remembered.
//
// When the operation sends an order (a payment, a standing order, a change,
// suspension or deletion of an order the bank holds), the TAN,
// approval and payee warning dialogs restate what is being authorised —
// payee, IBAN, amount, execution — from the app's own order
// (`OrderContext`, built from the request the app sent, never from what
// the helper says), so the user can compare it with the TAN device or
// banking app, and the name they entered with the account holder's.

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::prompt::text_fits;
use kontofux_banking::{
    Answer, ConnectionRef, DecoupledPrompt, OrderRequest, PayeeCheck, PayeeVerificationPrompt, PaymentKind, Prompt,
    Request, Secret, SecretPrompt, TanChallenge, TanPrompt,
};
use kontofux_core::{
    ConnectionKind, Date, HeldPayment, Money, PayeeVerification, StandingOrderSchedule, StandingOrderSuspension,
};

use crate::application::KontofuxApplication;
use crate::flicker::{self, FlickerView};
use crate::plain_text;
use crate::tan_image::TanImageView;

/// Response id of declining; also the close response of most dialogs.
const CANCEL: &str = "cancel";
const CONTINUE: &str = "continue";
const CHECK_NOW: &str = "check-now";
const SEND_ANYWAY: &str = "send-anyway";

/// What an operation's order is, as the app sent it: the trusted facts the
/// dialogs that authorise it restate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrderContext {
    pub(crate) action: OrderAction,
    pub(crate) payee_name: String,
    /// Normalized.
    pub(crate) payee_iban: String,
    pub(crate) amount: Money,
    pub(crate) execution: Execution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderAction {
    Transfer,
    InstantTransfer,
    NewStandingOrder,
    ChangeStandingOrder,
    SuspendStandingOrder(StandingOrderSuspension),
    DeleteStandingOrder,
    ChangeScheduledTransfer,
    DeleteScheduledTransfer,
}

/// When the order is executed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Execution {
    AsSoonAsPossible,
    On(Date),
    Schedule(StandingOrderSchedule),
}

impl OrderContext {
    /// The order `request` sends, if it sends one.
    pub(crate) fn of(request: &Request) -> Option<Self> {
        let Request::SubmitOrder { order, .. } = request else { return None };
        let held = |action, payment: &HeldPayment, execution| Self {
            action,
            payee_name: payment.payee_name.clone(),
            payee_iban: payment.payee_iban.clone(),
            amount: payment.amount,
            execution,
        };
        Some(match order {
            OrderRequest::Transfer(payment) | OrderRequest::ChangeScheduled { order: payment, .. } => Self {
                action: match (order, payment.kind) {
                    (OrderRequest::ChangeScheduled { .. }, _) => OrderAction::ChangeScheduledTransfer,
                    (_, PaymentKind::Instant) => OrderAction::InstantTransfer,
                    _ => OrderAction::Transfer,
                },
                payee_name: payment.payee_name.clone(),
                payee_iban: payment.payee_iban.clone(),
                amount: payment.amount,
                execution: match payment.kind {
                    PaymentKind::Scheduled(date) => Execution::On(date),
                    PaymentKind::Standard | PaymentKind::Instant => Execution::AsSoonAsPossible,
                },
            },
            OrderRequest::StandingOrder(standing) | OrderRequest::ChangeStandingOrder { order: standing, .. } => Self {
                action: if matches!(order, OrderRequest::StandingOrder(_)) {
                    OrderAction::NewStandingOrder
                } else {
                    OrderAction::ChangeStandingOrder
                },
                payee_name: standing.payee_name.clone(),
                payee_iban: standing.payee_iban.clone(),
                amount: standing.amount,
                execution: Execution::Schedule(standing.schedule.clone()),
            },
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
        })
    }
}

/// The rows restating `order` (title, value); `amount` is its amount as
/// the user's number format shows it. With `entered_name_title`, the payee
/// row is titled that way (the payee warning compares it with the account
/// holder's name).
pub(crate) fn order_rows(
    order: &OrderContext,
    amount: &str,
    entered_name_title: Option<&str>,
) -> Vec<(String, String)> {
    let action = match order.action {
        OrderAction::Transfer => gettext("Transfer"),
        OrderAction::InstantTransfer => gettext("Instant transfer"),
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
    };
    let execution = match &order.execution {
        Execution::AsSoonAsPossible => (gettext("Execution"), gettext("As soon as possible")),
        Execution::On(date) => (gettext("Execution"), crate::dates::format_date(*date)),
        Execution::Schedule(schedule) => {
            let mut text = crate::payment_form::schedule_text(schedule);
            if let Some(first) = schedule.first_execution {
                text =
                    format!("{text} · {}", gettext("from {date}").replace("{date}", &crate::dates::format_date(first)));
            }
            (gettext("Schedule"), text)
        }
    };
    vec![
        (gettext("Order"), action),
        (entered_name_title.map_or_else(|| gettext("Recipient"), str::to_owned), order.payee_name.clone()),
        (gettext("IBAN"), kontofux_core::sepa::normalize_iban(&order.payee_iban)),
        (gettext("Amount"), amount.to_owned()),
        execution,
    ]
}

/// Which executions a suspension skips, as part of a sentence.
pub(crate) fn suspension_text(suspension: StandingOrderSuspension) -> String {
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

/// A boxed list of read-only rows (title, value), values plain text.
fn detail_list(rows: &[(String, String)]) -> gtk::ListBox {
    let list = boxed_list();
    for (title, value) in rows {
        let row = plain_text::action_row(title, "");
        crate::iban_text::set_subtitle(&row, &crate::iban_text::IbanText::detect(value));
        row.add_css_class("property");
        row.set_subtitle_selectable(true);
        list.append(&row);
    }
    list
}

/// "You are authorising" with the order's rows, and the advice to compare
/// them with what the TAN device or banking app shows.
fn authorising_section(parent: &gtk::Widget, order: &OrderContext) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let heading = gtk::Label::new(Some(&gettext("You Are Authorising")));
    heading.add_css_class("caption-heading");
    heading.set_xalign(0.0);
    section.append(&heading);
    section.append(&detail_list(&order_rows(order, &amount_text(parent, order.amount), None)));
    let hint = text_label(&gettext(
        "Compare this with what your TAN device or banking app shows. If anything differs, cancel.",
    ));
    hint.add_css_class("dim-label");
    section.append(&hint);
    section
}

/// Whose PIN an operation's PIN dialog asks for: the operation's bank
/// connection as the app knows it, never what the helper says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinContext {
    /// The connection's name in Kontofux, if it has one yet.
    pub(crate) name: Option<String>,
    pub(crate) bank_code: String,
    pub(crate) login_name: String,
}

impl PinContext {
    /// The context of `connection` (named `name` in Kontofux, if known).
    pub(crate) fn of(connection: &ConnectionRef, name: Option<&str>) -> Self {
        let ConnectionKind::FinTsPinTan(login) = &connection.kind;
        Self {
            name: name.map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned),
            bank_code: login.bank_code.clone(),
            login_name: login.user_id.clone(),
        }
    }
}

/// The heading and body of a PIN dialog, in Kontofux's own words: whose
/// PIN it is. (No other secret is ever asked for: a backend can't put the
/// question for, say, the database password into a dialog of Kontofux's.)
pub(crate) fn pin_texts(context: Option<&PinContext>) -> (String, String) {
    match context {
        Some(context) => {
            let whose = match &context.name {
                Some(name) => gettext("The online banking PIN for “{connection}”.").replace("{connection}", name),
                None => gettext("The online banking PIN for this bank connection."),
            };
            let login = gettext("Bank code {bank_code} · Login name {login_name}")
                .replace("{bank_code}", &context.bank_code)
                .replace("{login_name}", &context.login_name);
            (gettext("Enter PIN"), format!("{whose}\n{login}"))
        }
        None => (gettext("Enter PIN"), gettext("The PIN of your online banking login.")),
    }
}

/// An amount in the user's number format (with the currency).
fn amount_text(parent: &gtk::Widget, amount: Money) -> String {
    match application_of(parent) {
        Some(app) => crate::payment_form::format_amount(&app, amount),
        None => format!("{} {}", amount.to_plain_string(), amount.currency().as_str()),
    }
}

/// Asks `prompt` in a dialog on `parent` and waits for the answer.
/// `order` is what the operation sends, if anything (see
/// [`OrderContext`]), `pin` whose PIN it may ask for ([`PinContext`]).
/// `register` gets the dialog before it is shown, so the caller can close
/// it when the question becomes moot (then the answer is `Cancel`).
pub(crate) async fn ask(
    parent: &gtk::Widget,
    prompt: &Prompt,
    order: Option<&OrderContext>,
    pin: Option<&PinContext>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    match prompt {
        Prompt::Secret(prompt) => ask_secret_with(parent, prompt, pin, None, register).await.0,
        Prompt::Tan(prompt) => ask_tan(parent, prompt, order, register).await,
        Prompt::Decoupled(prompt) => ask_decoupled(parent, prompt, order, register).await,
        Prompt::PayeeVerification(prompt) => ask_payee(parent, prompt, order, register).await,
    }
}

/// An alert with Kontofux's `heading` and `text`, as plain text.
fn alert(heading: &str, text: &str) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.set_body(text);
    dialog
}

/// "Cancel" plus a suggested, default "Continue" that is enabled only while
/// the input is valid.
fn add_continue_responses(dialog: &adw::AlertDialog) {
    dialog.add_response(CANCEL, &gettext("_Cancel"));
    dialog.add_response(CONTINUE, &gettext("_Continue"));
    dialog.set_response_appearance(CONTINUE, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CONTINUE));
    dialog.set_close_response(CANCEL);
    dialog.set_response_enabled(CONTINUE, false);
}

/// Enables "Continue" while the entry's text fits the limits.
fn validate_while_typing(
    dialog: &adw::AlertDialog,
    entry: &impl IsA<gtk::Editable>,
    min: u32,
    max: u32,
    numeric: bool,
) {
    let dialog = dialog.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(dialog) = dialog.upgrade() {
            // Without copying: the text may be a PIN or TAN.
            let fits = crate::secure_text::with_text(entry, |text| text_fits(text, min, max, numeric));
            dialog.set_response_enabled(CONTINUE, fits);
        }
    });
}

/// A label for bank text: plain, wrapping, selectable.
fn text_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_use_markup(false);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_selectable(true);
    label
}

/// Moves the keyboard focus into `widget` once it is shown.
fn focus_when_shown(widget: &impl IsA<gtk::Widget>) {
    widget.connect_map(|widget| {
        widget.grab_focus();
    });
}

/// The "Remember PIN" choice offered with a PIN prompt of a bank
/// connection (see `kontofux_banking_app::remembered_pin`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RememberOffer {
    /// The box starts checked.
    pub(crate) remember: bool,
    /// The bank has just rejected the stored PIN (now deleted): say so.
    pub(crate) stored_rejected: bool,
}

/// Asks for a connection's PIN with "Remember PIN"; returns the answer and
/// whether the box was checked.
pub(crate) async fn ask_pin(
    parent: &gtk::Widget,
    prompt: &SecretPrompt,
    pin: Option<&PinContext>,
    offer: RememberOffer,
    register: impl FnOnce(&adw::Dialog),
) -> (Answer, bool) {
    ask_secret_with(parent, prompt, pin, Some(offer), register).await
}

async fn ask_secret_with(
    parent: &gtk::Widget,
    prompt: &SecretPrompt,
    pin: Option<&PinContext>,
    offer: Option<RememberOffer>,
    register: impl FnOnce(&adw::Dialog),
) -> (Answer, bool) {
    let (heading, body) = pin_texts(pin);
    let dialog = alert(&heading, &body);
    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    entry.set_activates_default(true);
    entry.update_property(&[gtk::accessible::Property::Label(&gettext("PIN"))]);
    validate_while_typing(&dialog, &entry, prompt.min_len, prompt.max_len, prompt.numeric);
    focus_when_shown(&entry);
    let remember = offer.map(|offer| {
        let check = gtk::CheckButton::with_mnemonic(&gettext("_Remember PIN"));
        check.set_active(offer.remember);
        check
    });
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if offer.is_some_and(|offer| offer.stored_rejected) {
        content.append(&notice(&gettext(
            "Your bank did not accept the stored PIN, so it has been deleted. Please enter the PIN.",
        )));
    }
    content.append(&entry);
    if let Some(check) = &remember {
        // What remembering means, visible rather than in a tooltip.
        let explanation = text_label(&gettext(
            "The PIN is kept in your encrypted database, as safe as its password, and entered for you next time. TANs are never stored.",
        ));
        explanation.set_selectable(false);
        explanation.add_css_class("dim-label");
        explanation.add_css_class("caption");
        check.update_relation(&[gtk::accessible::Relation::DescribedBy(&[explanation.upcast_ref()])]);
        let remember_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        remember_box.append(check);
        remember_box.append(&explanation);
        content.append(&remember_box);
    }
    if !prompt.text.trim().is_empty() {
        // The backend's own wording, below Kontofux's.
        content.append(&bank_message(&prompt.text, false));
    }
    dialog.set_extra_child(Some(&content));
    add_continue_responses(&dialog);
    register(dialog.upcast_ref());

    let response = dialog.choose_future(parent).await;
    let secret = crate::secure_text::take_text(&entry);
    let remember = remember.is_some_and(|check| check.is_active());
    if response == CONTINUE {
        (Answer::Secret(Secret::from(secret)), remember)
    } else {
        (Answer::Cancel, remember)
    }
}

/// The dialog's heading and instructions for a kind of challenge: Kontofux
/// words every challenge itself; the bank's text follows below.
fn tan_instructions(challenge: &TanChallenge) -> (String, String) {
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
pub(crate) fn manual_entry_items(code: &FlickerCode) -> Vec<(String, Option<String>)> {
    let mut items = vec![(gettext("Start Code"), Some(code.start_code().to_owned()))];
    for (index, element) in code.data_elements().iter().enumerate() {
        // Translators: {} is the number of a detail to type into a chipTAN
        // generator (1 to 3).
        let label = gettext("Detail {}").replace("{}", &(index + 1).to_string());
        items.push((label, Some(element.value().to_owned()).filter(|value| !value.is_empty())));
    }
    items
}

/// Rows with the start code and details to type in, values prominent and
/// selectable.
fn manual_entry_rows(code: &FlickerCode) -> Vec<adw::ActionRow> {
    manual_entry_items(code)
        .into_iter()
        .map(|(label, value)| {
            let row = plain_text::action_row(&label, value.as_deref().unwrap_or("–"));
            row.add_css_class("property");
            row.set_subtitle_selectable(true);
            row
        })
        .collect()
}

fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list
}

/// The bank's text under a small heading, selectable.
fn bank_message(text: &str, prominent: bool) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let heading = gtk::Label::new(Some(&gettext("Message from Your Bank")));
    heading.add_css_class("caption-heading");
    heading.set_xalign(0.0);
    let label = text_label(text);
    if prominent {
        label.add_css_class("title-4");
    }
    section.append(&heading);
    section.append(&label);
    section
}

fn notice(text: &str) -> gtk::Widget {
    let label = text_label(text);
    label.add_css_class("warning");
    label.upcast()
}

/// The application, for the user's settings.
fn application_of(widget: &gtk::Widget) -> Option<KontofuxApplication> {
    widget.root()?.downcast::<gtk::Window>().ok()?.application()?.downcast().ok()
}

async fn ask_tan(
    parent: &gtk::Widget,
    prompt: &TanPrompt,
    order: Option<&OrderContext>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let (heading, instructions) = tan_instructions(&prompt.challenge);
    let dialog = alert(&heading, &instructions);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    if let Some(order) = order {
        content.append(&authorising_section(parent, order));
    }
    let app = application_of(parent);
    let mut flicker = None;
    // The parsed code; the prompt was validated, so it parses.
    let parse = |code: &str| FlickerCode::from_payload(code).ok();
    match &prompt.challenge {
        TanChallenge::Flicker { code } => {
            if let Some(code) = parse(code) {
                let settings = app.as_ref().map(|app| app.settings().flicker).unwrap_or_default();
                // Never start flashing by itself when animations are
                // reduced: the user starts it.
                let view = FlickerView::new(&code, settings, flicker::animations_enabled());
                content.append(view.widget());
                let manual = plain_text::expander_row(
                    &gettext("Enter Manually Instead"),
                    &gettext("If your TAN generator can't read the flicker code"),
                );
                for row in manual_entry_rows(&code) {
                    manual.add_row(&row);
                }
                let list = boxed_list();
                list.append(&manual);
                content.append(&list);
                flicker = Some(view);
                dialog.set_prefer_wide_layout(true);
            }
        }
        TanChallenge::ChipTanManual { code: Some(code) } => {
            if let Some(code) = parse(code) {
                let list = boxed_list();
                for row in manual_entry_rows(&code) {
                    list.append(&row);
                }
                content.append(&list);
            }
        }
        TanChallenge::Image(image) => {
            content.append(TanImageView::new(image.clone()).widget());
            dialog.set_prefer_wide_layout(true);
        }
        TanChallenge::Text | TanChallenge::ChipTanManual { code: None } | TanChallenge::Unsupported => {}
    }
    if !prompt.text.trim().is_empty() {
        // Without a code, the bank's text is what the user types in.
        let prominent = matches!(prompt.challenge, TanChallenge::ChipTanManual { code: None });
        content.append(&bank_message(&prompt.text, prominent));
    }
    if matches!(prompt.challenge, TanChallenge::Unsupported) {
        content.append(&notice(&gettext("Kontofux can't show the challenge itself.")));
    }
    if let Some(medium) = &prompt.medium {
        content.append(&text_label(&tan_medium_text(medium)));
    }
    if let Some(check) = &prompt.payee_check {
        content.append(&payee_check_section(check));
    }
    // TANs are single-use, so they may be visible while typed.
    let entry = gtk::Entry::new();
    entry.set_activates_default(true);
    entry.set_input_purpose(if prompt.numeric { gtk::InputPurpose::Digits } else { gtk::InputPurpose::FreeForm });
    entry.set_placeholder_text(Some(&gettext("TAN")));
    entry.update_property(&[gtk::accessible::Property::Label(&gettext("TAN"))]);
    validate_while_typing(&dialog, &entry, prompt.min_len, prompt.max_len, prompt.numeric);
    focus_when_shown(&entry);
    content.append(&entry);
    dialog.set_extra_child(Some(&content));
    add_continue_responses(&dialog);
    register(dialog.upcast_ref());

    let response = dialog.choose_future(parent).await;
    let tan = crate::secure_text::take_text(&entry);
    if let (Some(app), Some(view)) = (app, flicker) {
        app.set_flicker_settings(view.settings());
    }
    if response == CONTINUE {
        Answer::Secret(Secret::from(tan))
    } else {
        Answer::Cancel
    }
}

/// Which TAN medium to use, in Kontofux's words; the medium's name is the
/// bank's.
pub(crate) fn tan_medium_text(medium: &str) -> String {
    gettext("Use your TAN medium “{medium}”.").replace("{medium}", medium)
}

/// What the bank's payee check found, in one sentence.
pub(crate) fn payee_finding(result: Option<&PayeeVerification>) -> String {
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
        None => gettext("Your bank checked the payee name."),
    }
}

/// The payee check that came with a challenge: the finding, and the
/// bank's own words about it.
fn payee_check_section(check: &PayeeCheck) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let heading = gtk::Label::new(Some(&gettext("Verification of Payee")));
    heading.add_css_class("caption-heading");
    heading.set_xalign(0.0);
    section.append(&heading);
    section.append(&text_label(&payee_finding(check.result.as_ref())));
    if !check.detail.trim().is_empty() {
        let detail = text_label(&check.detail);
        detail.add_css_class("dim-label");
        section.append(&detail);
    }
    section
}

/// The heading, instructions and (for an order) the warning of a
/// decoupled-approval dialog.
pub(crate) fn decoupled_texts(prompt: &DecoupledPrompt, sends_order: bool) -> (String, String, Option<String>) {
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

async fn ask_decoupled(
    parent: &gtk::Widget,
    prompt: &DecoupledPrompt,
    order: Option<&OrderContext>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let (heading, instructions, warning) = decoupled_texts(prompt, order.is_some());
    let dialog = alert(&heading, &instructions);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    if prompt.automatic {
        let waiting = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        waiting.set_halign(gtk::Align::Center);
        waiting.append(&adw::Spinner::new());
        let label = gtk::Label::new(Some(&gettext("Waiting for your approval…")));
        label.add_css_class("dim-label");
        waiting.append(&label);
        content.append(&waiting);
    }
    if let Some(order) = order {
        content.append(&authorising_section(parent, order));
    }
    if let Some(check) = &prompt.payee_check {
        content.append(&payee_check_section(check));
    }
    if !prompt.text.trim().is_empty() {
        content.append(&bank_message(&prompt.text, false));
    }
    if let Some(warning) = warning {
        content.append(&notice(&warning));
    }
    if content.first_child().is_some() {
        dialog.set_extra_child(Some(&content));
    }
    dialog.add_response(CANCEL, &gettext("_Cancel"));
    dialog.add_response(CHECK_NOW, &gettext("Check _Now"));
    dialog.set_response_appearance(CHECK_NOW, adw::ResponseAppearance::Suggested);
    // No default: a stray Enter must neither check nor cancel.
    dialog.set_default_response(None);
    dialog.set_close_response(CANCEL);
    register(dialog.upcast_ref());

    if dialog.choose_future(parent).await == CHECK_NOW {
        Answer::CheckNow
    } else {
        Answer::Cancel
    }
}

/// The heading and explanation of a payee warning, by what the bank found.
pub(crate) fn payee_warning_texts(result: Option<&PayeeVerification>) -> (String, String) {
    let (heading, finding) = match result {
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
        Some(PayeeVerification::Match) => (
            gettext("Confirm the Payee"),
            gettext("The name you entered matches the account holder, but your bank asks you to confirm it."),
        ),
        None => (gettext("Check the Payee"), gettext("Your bank's check of the payee name found a problem.")),
    };
    let warning = gettext(
        "If you send the payment anyway, the money may go to someone you didn't intend, and you may not get it back. Your bank no longer bears this risk.",
    );
    (heading, format!("{finding}\n\n{warning}"))
}

/// The bank's Verification of Payee objected: only an explicit "Send
/// Anyway" continues. Cancelling is the safe choice and closing the dialog
/// means cancelling; nothing is the default.
async fn ask_payee(
    parent: &gtk::Widget,
    prompt: &PayeeVerificationPrompt,
    order: Option<&OrderContext>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let result = prompt.check.result.as_ref();
    let (heading, body) = payee_warning_texts(result);
    let dialog = alert(&heading, &body);
    let details = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(order) = order {
        // The name the user entered next to the account holder's, with the
        // payment it is about.
        let mut rows = order_rows(order, &amount_text(parent, order.amount), Some(&gettext("You Entered")));
        if let Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) = result {
            rows.insert(2, (gettext("Account Holder at the Bank"), name.clone()));
        }
        details.append(&detail_list(&rows));
        dialog.set_prefer_wide_layout(true);
    } else if let Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) = result {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let caption = gtk::Label::new(Some(&gettext("Name of the Account Holder")));
        caption.add_css_class("caption-heading");
        caption.set_xalign(0.0);
        let value = text_label(name);
        value.add_css_class("title-4");
        section.append(&caption);
        section.append(&value);
        details.append(&section);
    }
    // The bank's words about the result, then its notice about sending
    // anyway: both as the bank wrote them.
    let bank_text: Vec<&str> = [prompt.check.detail.as_str(), prompt.bank_message.as_str()]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .collect();
    if !bank_text.is_empty() {
        details.append(&bank_message(&bank_text.join("\n\n"), false));
    }
    if details.first_child().is_some() {
        dialog.set_extra_child(Some(&details));
    }
    dialog.add_response(CANCEL, &gettext("_Cancel Payment"));
    dialog.add_response(SEND_ANYWAY, &gettext("_Send Anyway"));
    dialog.set_response_appearance(SEND_ANYWAY, adw::ResponseAppearance::Destructive);
    dialog.set_default_response(None);
    dialog.set_close_response(CANCEL);
    register(dialog.upcast_ref());

    if dialog.choose_future(parent).await == SEND_ANYWAY {
        Answer::Approved
    } else {
        Answer::Cancel
    }
}

#[cfg(test)]
mod tests {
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
            },
            conversions: vec![],
            recipe: vec![1],
        };
        Request::SubmitOrder { connection: connection(), order: OrderRequest::Transfer(payment), prepared }
    }

    #[test]
    fn the_order_is_restated_from_the_request_the_app_sent() {
        let order = OrderContext::of(&payment_request(None)).unwrap();
        let rows = order_rows(&order, "123,45 €", None);
        let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(
            values,
            ["Transfer", "Erika Mustermann", "DE02120300000000202051", "123,45 €", "As soon as possible"]
        );
        let dated = OrderContext::of(&payment_request(Some(Date::new(2026, 12, 1).unwrap()))).unwrap();
        assert_eq!(dated.execution, Execution::On(Date::new(2026, 12, 1).unwrap()));
        // The payee warning titles the name as the user's own entry.
        let rows = order_rows(&order, "123,45 €", Some("You Entered"));
        assert_eq!(rows[1], ("You Entered".to_owned(), "Erika Mustermann".to_owned()));
        assert_eq!(OrderContext::of(&Request::Capabilities), None);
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
            },
            conversions: vec![],
            recipe: vec![],
        };
        let request = Request::SubmitOrder { connection, order, prepared };
        let context = OrderContext::of(&request).unwrap();
        assert_eq!(context.action, OrderAction::DeleteStandingOrder);
        assert_eq!(context.execution, Execution::Schedule(schedule));
        let rows = order_rows(&context, "123,45 €", None);
        assert_eq!(rows.last().unwrap().1, "Every month on day 15");
    }

    #[test]
    fn suspensions_say_which_executions_are_skipped() {
        assert_eq!(suspension_text(StandingOrderSuspension::Executions(1)), "the next execution");
        assert_eq!(suspension_text(StandingOrderSuspension::Executions(3)), "the next 3 executions");
        let until = StandingOrderSuspension::Until(Date::new(2027, 3, 1).unwrap());
        assert!(suspension_text(until).starts_with("every execution until "));
        let order = OrderContext {
            action: OrderAction::SuspendStandingOrder(StandingOrderSuspension::Executions(2)),
            payee_name: "Erika".into(),
            payee_iban: "DE02120300000000202051".into(),
            amount: Money::from_minor(1, kontofux_core::Currency::EUR),
            execution: Execution::AsSoonAsPossible,
        };
        assert!(order_rows(&order, "0,01 €", None)[0].1.contains("the next 2 executions"));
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

    #[test]
    fn every_payee_finding_has_its_own_heading_and_the_risk_is_always_explained() {
        let results = [
            Some(PayeeVerification::NoMatch),
            Some(PayeeVerification::CloseMatch { suggested_name: None }),
            Some(PayeeVerification::NotPossible),
            Some(PayeeVerification::NoDeviationReported),
            Some(PayeeVerification::Match),
            None,
        ];
        let texts: Vec<(String, String)> = results.iter().map(|r| payee_warning_texts(r.as_ref())).collect();
        for (index, (heading, body)) in texts.iter().enumerate() {
            assert!(!texts[..index].iter().any(|(other, _)| other == heading), "{heading}");
            assert!(body.contains("may go to someone"), "{body}");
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
        DecoupledPrompt { text: String::new(), polls_left, automatic, retry, payee_check: None }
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
        let context = PinContext::of(&connection, Some("Sparkasse "));
        assert_eq!(context.name.as_deref(), Some("Sparkasse"));
        let (heading, body) = pin_texts(Some(&context));
        assert_eq!(heading, "Enter PIN");
        assert_eq!(body, "The online banking PIN for “Sparkasse”.\nBank code 12030000 · Login name login");
        // Before the connection has a name (during setup).
        let unnamed = PinContext::of(&connection, Some("  "));
        assert!(pin_texts(Some(&unnamed)).1.starts_with("The online banking PIN for this"));
    }
}
