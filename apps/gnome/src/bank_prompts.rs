/* bank_prompts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Dialogs for the questions a bank operation asks (PIN, TAN, confirmations,
// choices), one `AdwAlertDialog` each. What they say, and the order and
// PIN contexts they restate, are `kontofux_app::bank_prompts`.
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
// result of the bank's payee check never have a default response, so Enter
// can't approve them by accident.
//
// A decoupled approval stays open while the backend asks the bank whether
// the user approved; the backend closes it once the bank has the approval.
// "Check Now" asks at once, "Cancel" gives up (for an order, that leaves
// its fate unknown, and the dialog says so).
//
// A TAN or approval says what the operation was doing when the bank asked
// for it ("Fetching statements for Giro"), as the app names it. One for the
// statements or a list of held orders a synchronization fetches along offers
// "Skip" beside "Cancel": the synchronization goes on without them, and they
// are fetched another day. Escape still cancels.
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
//
// Before a trusted recipient is changed or removed the bank may want a TAN
// just for its list. That question restates no order and says what it is for.

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::prompt::text_fits;
use kontofux_banking::{
    Answer, DecoupledPrompt, PayeeCheck, PayeeVerificationPrompt, Prompt, Secret, SecretPrompt, TanChallenge, TanPrompt,
};
use kontofux_core::{Money, PayeeVerification};

use crate::application::KontofuxApplication;
use crate::flicker::{self, FlickerView};
use crate::plain_text;
use crate::tan_image::TanImageView;
use crate::widgets::boxed_list;
use kontofux_app::bank_progress::BeforeOrder;
use kontofux_app::bank_prompts::{
    before_order_hint, decoupled_texts, link_texts, manual_entry_items, order_rows, payee_dialog, payee_finding,
    payee_finding_stands_out, secret_texts, skip_hint, tan_instructions, tan_medium_text, OrderContext, PinContext,
    RememberOffer,
};

/// Response id of declining; also the close response of most dialogs.
const CANCEL: &str = "cancel";
const CONTINUE: &str = "continue";
const CHECK_NOW: &str = "check-now";
const SKIP: &str = "skip";
const GO_ON: &str = "go-on";

/// A boxed list of read-only rows (title, value), values plain text.
fn detail_list(rows: &[(String, String)]) -> gtk::ListBox {
    let list = boxed_list();
    for (title, value) in rows {
        let row = plain_text::action_row(title, "");
        crate::iban_text::set_subtitle(&row, &kontofux_app::iban_text::IbanText::detect(value));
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
    section.append(&detail_list(&order_rows(order, &amount_text(parent, order.amount()), None)));
    let hint = text_label(&gettext(
        "Compare this with what your TAN device or banking app shows. If anything differs, cancel.",
    ));
    hint.add_css_class("dim-label");
    section.append(&hint);
    section
}

/// An amount in the user's number format (with the currency); empty for none.
fn amount_text(parent: &gtk::Widget, amount: Option<Money>) -> String {
    let Some(amount) = amount else { return String::new() };
    match application_of(parent) {
        Some(app) => kontofux_app::payment_form::format_amount(app.settings(), amount),
        None => format!("{} {}", amount.to_plain_string(), amount.currency().as_str()),
    }
}

/// Asks `prompt` in a dialog on `parent` and waits for the answer.
/// `order` is what the operation sends, if anything (see
/// [`OrderContext`]; not where the bank asks before the order, for the list
/// the order is compared with), `purpose` what a TAN is for, `pin` whose PIN it
/// may ask for ([`PinContext`]).
/// `register` gets the dialog before it is shown, so the caller can close
/// it when the question becomes moot (then the answer is `Cancel`).
pub(crate) async fn ask(
    parent: &gtk::Widget,
    prompt: &Prompt,
    order: Option<&OrderContext>,
    purpose: Purpose<'_>,
    pin: Option<&PinContext>,
    link: Option<&str>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    match prompt {
        Prompt::Secret(prompt) => ask_secret_with(parent, prompt, pin, None, register).await.0,
        Prompt::Tan(prompt) => ask_tan(parent, prompt, order, purpose, register).await,
        Prompt::Decoupled(prompt) => ask_decoupled(parent, prompt, order, purpose, register).await,
        Prompt::PayeeVerification(prompt) => ask_payee(parent, prompt, order, register).await,
        // A plugin connection's credential bundle (an API key and private
        // key) is entered in the connection's settings, where it can be
        // read from its file, never typed into a question during an
        // operation: one the app couldn't answer from what is stored ends
        // the operation, and the stored one stays.
        Prompt::Credential(_) => Answer::Cancel,
        Prompt::OpenLink(prompt) => match link {
            Some(address) => ask_open_link(parent, prompt.link, address, register).await,
            None => Answer::Cancel,
        },
        // The sign-in window is no question: the bank service runs it
        // (`BankShell::start_sign_in_window`) and never asks it here.
        Prompt::SignIn(_) => Answer::Cancel,
    }
}

/// Offers to open a plugin's page `link` at `address` (from its approval)
/// in the browser: opened, the answer is `Approved`.
async fn ask_open_link(
    parent: &gtk::Widget,
    link: kontofux_banking::plugin::PluginLink,
    address: &str,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let (heading, body, open) = link_texts(link, address);
    let dialog = alert(&heading, &body);
    dialog.add_response(CANCEL, &gettext("_Cancel"));
    dialog.add_response(CONTINUE, &open);
    dialog.set_response_appearance(CONTINUE, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CONTINUE));
    dialog.set_close_response(CANCEL);
    register(dialog.upcast_ref());
    if dialog.choose_future(parent).await != CONTINUE {
        return Answer::Cancel;
    }
    let window = parent.root().and_downcast::<gtk::Window>();
    match gtk::UriLauncher::new(address).launch_future(window.as_ref()).await {
        Ok(()) => Answer::Approved,
        Err(e) => {
            log::warn!("Could not open the plugin's page: {e}");
            Answer::Cancel
        }
    }
}

/// What a TAN or approval is for.
#[derive(Clone, Copy)]
pub(crate) struct Purpose<'a> {
    /// What the operation was doing.
    pub(crate) step: Option<&'a str>,
    /// It comes before an order, and isn't about it.
    pub(crate) before_order: Option<BeforeOrder>,
}

/// What a TAN or approval is for, and what skipping it does where it may be
/// skipped; `None` if there is nothing to say.
fn step_section(Purpose { step, before_order }: Purpose<'_>, skippable: bool) -> Option<gtk::Box> {
    if step.is_none() && before_order.is_none() && !skippable {
        return None;
    }
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if let Some(step) = step {
        let label = text_label(step);
        label.set_selectable(false);
        label.add_css_class("heading");
        section.append(&label);
    }
    if let Some(before) = before_order {
        let hint = text_label(&before_order_hint(before));
        hint.set_selectable(false);
        section.append(&hint);
    }
    if skippable {
        let hint = text_label(&skip_hint());
        hint.set_selectable(false);
        hint.add_css_class("dim-label");
        section.append(&hint);
    }
    Some(section)
}

/// "Skip", where the question may be skipped: between "Cancel" and the
/// answering response, which the caller adds next.
fn add_skip_response(dialog: &adw::AlertDialog, skippable: bool) {
    if skippable {
        dialog.add_response(SKIP, &gettext("_Skip"));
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

/// "Cancel" (and "Skip" where the question may be skipped) plus a
/// suggested, default "Continue" that is enabled only while the input is
/// valid.
fn add_continue_responses(dialog: &adw::AlertDialog, skippable: bool) {
    dialog.add_response(CANCEL, &gettext("_Cancel"));
    add_skip_response(dialog, skippable);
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
    let texts = secret_texts(pin);
    let dialog = alert(&texts.heading, &texts.body);
    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    entry.set_activates_default(true);
    entry.update_property(&[gtk::accessible::Property::Label(&texts.entry)]);
    validate_while_typing(&dialog, &entry, prompt.min_len, prompt.max_len, prompt.numeric);
    focus_when_shown(&entry);
    let remember = offer.map(|offer| {
        let check = gtk::CheckButton::with_mnemonic(&texts.remember);
        check.set_active(offer.remember);
        check
    });
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if offer.is_some_and(|offer| offer.stored_rejected) {
        content.append(&notice(&texts.stored_rejected));
    }
    content.append(&entry);
    if let Some(check) = &remember {
        // What remembering means, visible rather than in a tooltip.
        let explanation = text_label(&texts.remember_explanation);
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
    add_continue_responses(&dialog, false);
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
    purpose: Purpose<'_>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let (heading, instructions) = tan_instructions(&prompt.challenge);
    let dialog = alert(&heading, &instructions);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    if let Some(section) = step_section(purpose, prompt.skippable) {
        content.append(&section);
    }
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
    add_continue_responses(&dialog, prompt.skippable);
    register(dialog.upcast_ref());

    let response = dialog.choose_future(parent).await;
    let tan = crate::secure_text::take_text(&entry);
    if let (Some(app), Some(view)) = (app, flicker) {
        app.core().set_flicker_settings(view.settings());
    }
    match response.as_str() {
        CONTINUE => Answer::Secret(Secret::from(tan)),
        SKIP => Answer::Skip,
        _ => Answer::Cancel,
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
    let finding = payee_finding(check.result.as_ref());
    if payee_finding_stands_out(check.result.as_ref()) {
        section.append(&notice(&finding));
    } else {
        section.append(&text_label(&finding));
    }
    if !check.detail.trim().is_empty() {
        let detail = text_label(&check.detail);
        detail.add_css_class("dim-label");
        section.append(&detail);
    }
    section
}

async fn ask_decoupled(
    parent: &gtk::Widget,
    prompt: &DecoupledPrompt,
    order: Option<&OrderContext>,
    purpose: Purpose<'_>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let (heading, instructions, warning) = decoupled_texts(prompt, order.is_some());
    let dialog = alert(&heading, &instructions);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    if let Some(section) = step_section(purpose, prompt.skippable) {
        content.append(&section);
    }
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
    add_skip_response(&dialog, prompt.skippable);
    dialog.add_response(CHECK_NOW, &gettext("Check _Now"));
    dialog.set_response_appearance(CHECK_NOW, adw::ResponseAppearance::Suggested);
    // No default: a stray Enter must neither check, skip nor cancel.
    dialog.set_default_response(None);
    dialog.set_close_response(CANCEL);
    register(dialog.upcast_ref());

    match dialog.choose_future(parent).await.as_str() {
        CHECK_NOW => Answer::CheckNow,
        SKIP => Answer::Skip,
        _ => Answer::Cancel,
    }
}

/// The bank wants the result of its Verification of Payee confirmed: only an
/// explicit "Send Anyway" goes on, or "Continue" for a verified match.
/// Cancelling is the safe choice and closing the dialog means cancelling;
/// nothing is the default.
async fn ask_payee(
    parent: &gtk::Widget,
    prompt: &PayeeVerificationPrompt,
    order: Option<&OrderContext>,
    register: impl FnOnce(&adw::Dialog),
) -> Answer {
    let result = prompt.check.result.as_ref();
    let texts = payee_dialog(prompt);
    let dialog = alert(&texts.heading, &texts.body);
    let details = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(order) = order {
        // The name the user entered next to the account holder's, with the
        // payment it is about.
        let mut rows = order_rows(order, &amount_text(parent, order.amount()), Some(&gettext("You Entered")));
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
    dialog.add_response(GO_ON, &texts.go_on);
    let appearance =
        if texts.warns { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested };
    dialog.set_response_appearance(GO_ON, appearance);
    dialog.set_default_response(None);
    dialog.set_close_response(CANCEL);
    register(dialog.upcast_ref());

    if dialog.choose_future(parent).await == GO_ON {
        Answer::Approved
    } else {
        Answer::Cancel
    }
}
