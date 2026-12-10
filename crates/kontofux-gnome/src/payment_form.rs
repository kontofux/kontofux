/* payment_form.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The input rows shared by the transfer and standing order forms — payee,
// IBAN (formatted in groups of four, with the bank looked up in the bank
// directory where possible), BIC, amount, purpose, reference, dates and
// the standing order schedule — and the translated texts for what the
// SEPA checks (`kontofux_core::sepa`) find wrong. Everything entered is
// checked again by `kontofux_core::PaymentOrder::validate_draft`, through
// `validate_input`, which both forms use; the rows only help while typing.
//
// The recipient can be chosen from the user's accounts instead of typed
// (`recipient_picker`), and an IBAN typed that belongs to one of them is
// named below the Recipient heading. The IBAN of the account the money
// leaves from (the form's sender) is refused.
//
// The rows never change what the user entered behind their back: a BIC the
// app filled in from the bank directory, and a name it filled in for a
// recognised IBAN, are removed again when the IBAN changes (what the user
// typed stays), and changing a standing order keeps the bank's execution day
// and interval even where the form's own choices don't include them.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_core::recipients::{self, RecipientChoice};
use kontofux_core::sepa::{self, AmountError, DateError, IbanError, ScheduleError, TextError};
use kontofux_core::{
    generate_end_to_end_reference, Currency, Date, Money, NumberFormat, ParseMoneyError, PaymentDraft, PaymentOrder,
    PaymentOrderKind, PaymentProblem, PaymentRules, StandingOrderChangeRules, StandingOrderPeriod,
    StandingOrderSchedule, Timestamp,
};

use crate::amount_entry::{amount_error_message, connect_amount_formatting, parse_amount_text};
use crate::application::KontofuxApplication;
use crate::dates;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::recipient_picker::{self, FillFocus, RecipientPicker};
use crate::widgets::{is_marked_invalid, mark_invalid};

// ---------------------------------------------------------------------------
// Texts
// ---------------------------------------------------------------------------

/// A character for a message: quoted, or named if invisible.
fn character(c: char) -> String {
    match c {
        ' ' => gettext("a space"),
        c if c.is_control() || c.is_whitespace() => gettext("an invisible character"),
        // Translators: a character quoted in a message, e.g. “é”.
        c => gettext("“{c}”").replace("{c}", &c.to_string()),
    }
}

/// A text field of a payment form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextField {
    PayeeName,
    Purpose,
    Reference,
}

/// Whole sentences per field: languages inflect the field's name
/// differently in each sentence.
fn text_problem(error: TextError, field: TextField) -> String {
    match (error, field) {
        (TextError::Empty, TextField::PayeeName) => gettext("Enter the recipient's name."),
        (TextError::Empty, TextField::Purpose) => gettext("Enter a purpose."),
        (TextError::Empty, TextField::Reference) => gettext("Enter a reference or leave the field empty."),
        (TextError::TooLong { max }, field) => {
            let n = max as u32;
            match field {
                TextField::PayeeName => ngettext(
                    "The recipient's name may have at most {max} character.",
                    "The recipient's name may have at most {max} characters.",
                    n,
                ),
                TextField::Purpose => ngettext(
                    "The purpose may have at most {max} character.",
                    "The purpose may have at most {max} characters.",
                    n,
                ),
                TextField::Reference => ngettext(
                    "The reference may have at most {max} character.",
                    "The reference may have at most {max} characters.",
                    n,
                ),
            }
            .replace("{max}", &max.to_string())
        }
        (TextError::InvalidCharacter(c), field) => {
            let sentence = match field {
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::PayeeName => {
                    gettext("The recipient's name contains {char}, which SEPA payments don't allow.")
                }
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::Purpose => gettext("The purpose contains {char}, which SEPA payments don't allow."),
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::Reference => gettext("The reference contains {char}, which references don't allow."),
            };
            sentence.replace("{char}", &character(c))
        }
        (TextError::Reserved, _) => gettext("A reference must not start with “/”, contain “//”, or be “NOTPROVIDED”."),
    }
}

fn date_problem(error: DateError) -> String {
    match error {
        DateError::NotInFuture => gettext("The date must be tomorrow or later."),
        DateError::TooFarAhead => gettext("The date may be at most a year ahead."),
        DateError::EndsBeforeStart => gettext("The last execution must not be before the first."),
        DateError::EndTooFarAhead => gettext("The last execution may be at most 50 years ahead."),
        DateError::NotOnExecutionDay => gettext("The first execution must fall on the day of execution."),
        DateError::NotInSchedule => gettext("The last execution must be a day on which the standing order runs."),
    }
}

/// What is wrong with an IBAN, in the user's words.
pub(crate) fn iban_problem(error: IbanError) -> String {
    match error {
        IbanError::Empty => gettext("Enter the recipient's IBAN."),
        IbanError::InvalidCharacters => gettext("An IBAN consists of letters and digits only."),
        IbanError::NotSepaCountry => gettext("This IBAN is not from a country that takes part in SEPA."),
        IbanError::WrongLength { expected } => ngettext(
            "An IBAN from this country has {n} character.",
            "An IBAN from this country has {n} characters.",
            expected as u32,
        )
        .replace("{n}", &expected.to_string()),
        IbanError::Checksum => gettext("The IBAN's check digits don't match. Please check it for typos."),
    }
}

/// What is wrong, in the user's words.
pub(crate) fn problem_text(problem: PaymentProblem) -> String {
    match problem {
        PaymentProblem::PayeeName(error) => text_problem(error, TextField::PayeeName),
        PaymentProblem::PayeeIban(error) => iban_problem(error),
        PaymentProblem::PayeeBic(_) => gettext("The BIC is not valid. Leave it empty if you don't know it."),
        PaymentProblem::Amount(error) => match error {
            AmountError::NotPositive => gettext("Enter an amount greater than zero."),
            AmountError::NotEuro => gettext("SEPA payments are made in euro."),
            AmountError::TooLarge => gettext("The amount is too large for a SEPA payment."),
        },
        PaymentProblem::Purpose(error) => text_problem(error, TextField::Purpose),
        PaymentProblem::EndToEndReference(error) => text_problem(error, TextField::Reference),
        PaymentProblem::ExecutionDate(error) => date_problem(error),
        PaymentProblem::Schedule(error) => match error {
            ScheduleError::Cycle => gettext("Choose a valid interval."),
            ScheduleError::ExecutionDay => gettext("Choose a valid day of execution."),
            ScheduleError::MissingFirstExecution => gettext("Choose the date of the first execution."),
            ScheduleError::FirstExecution(error) | ScheduleError::LastExecution(error) => date_problem(error),
        },
        PaymentProblem::InstantUnavailable => gettext("Your bank connection doesn't offer instant transfers."),
        PaymentProblem::DatedUnavailable => gettext("Your bank connection doesn't offer scheduled transfers."),
        PaymentProblem::DateNotAllowed => gettext("Instant transfers and standing orders have no execution date."),
        PaymentProblem::DateRequired => gettext("Choose the date of the transfer."),
        PaymentProblem::NotEntered => gettext("This order can't be entered here."),
    }
}

/// The name of a weekday, 1 = Monday.
fn weekday_name(day: u8) -> String {
    match day {
        1 => gettext("Monday"),
        2 => gettext("Tuesday"),
        3 => gettext("Wednesday"),
        4 => gettext("Thursday"),
        5 => gettext("Friday"),
        6 => gettext("Saturday"),
        _ => gettext("Sunday"),
    }
}

/// The day of the month a monthly standing order runs on, in words.
fn month_day_name(day: u8) -> String {
    match day {
        sepa::LAST_DAY_OF_MONTH => gettext("the last day"),
        sepa::SECOND_TO_LAST_DAY_OF_MONTH => gettext("the second-to-last day"),
        sepa::THIRD_TO_LAST_DAY_OF_MONTH => gettext("the third-to-last day"),
        // Translators: a day of the month, e.g. "day 15".
        day => gettext("day {day}").replace("{day}", &day.to_string()),
    }
}

/// When a standing order runs, e.g. "Every month on day 1".
pub(crate) fn schedule_text(schedule: &StandingOrderSchedule) -> String {
    let cycle = u32::from(schedule.cycle);
    match schedule.period {
        StandingOrderPeriod::Monthly => {
            // Translators: {day} is e.g. "day 15" or "the last day".
            ngettext("Every month on {day}", "Every {n} months on {day}", cycle)
                .replace("{n}", &cycle.to_string())
                .replace("{day}", &month_day_name(schedule.execution_day))
        }
        StandingOrderPeriod::Weekly => {
            // Translators: {day} is a weekday.
            ngettext("Every week on {day}", "Every {n} weeks on {day}", cycle)
                .replace("{n}", &cycle.to_string())
                .replace("{day}", &weekday_name(schedule.execution_day))
        }
    }
}

/// An amount with its currency, in the user's number format.
pub(crate) fn format_amount(app: &KontofuxApplication, amount: Money) -> String {
    format!("{} {}", app.settings().format_money(amount), crate::i18n::currency_symbol(amount.currency().as_str()))
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn entry_row(title: &str, text: &str) -> adw::EntryRow {
    let row = plain_text::entry_row(title);
    row.set_text(text);
    // Pressing Enter moves on; it never submits a payment.
    row
}

/// Calls `on_leave` whenever the keyboard focus leaves `row`.
fn on_focus_leave(row: &impl IsA<gtk::Widget>, on_leave: impl Fn() + 'static) {
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| on_leave());
    row.add_controller(focus);
}

/// The account a payment form sends from, as far as the payee rows care.
#[derive(Default)]
struct Sender {
    id: Option<u64>,
    /// Its IBANs (normalised): none of them is a valid payee.
    ibans: Vec<String>,
}

/// The payee, amount and purpose rows of a payment form.
pub(crate) struct PayeeFields {
    app: glib::WeakRef<KontofuxApplication>,
    /// The Recipient group: the picker is its header suffix, and its
    /// description names the account behind the IBAN entered.
    payee: adw::PreferencesGroup,
    picker: RecipientPicker,
    sender: RefCell<Sender>,
    pub(crate) name: adw::EntryRow,
    pub(crate) iban: adw::EntryRow,
    /// The recipient's bank from the bank directory; shown once known.
    pub(crate) bank: adw::ActionRow,
    pub(crate) bic: adw::EntryRow,
    pub(crate) amount: adw::EntryRow,
    pub(crate) purpose: adw::EntryRow,
    pub(crate) reference: adw::EntryRow,
    /// How the amount is shown and read.
    format: NumberFormat,
    /// The bank code last looked up, so each is looked up once.
    looked_up: RefCell<Option<String>>,
    /// The BIC the app filled in (from the bank directory or a recipient),
    /// while the BIC row still holds it.
    auto_bic: RefCell<Option<String>>,
    /// The name the app filled in for a recognised IBAN, while the name row
    /// still holds it.
    auto_name: RefCell<Option<String>>,
}

/// Whether a row's `text` is the one the app filled in (`auto`), so that
/// it goes when the IBAN changes; what the user typed stays.
fn is_auto_filled(text: &str, auto: Option<&str>) -> bool {
    auto.is_some_and(|auto| auto == text.trim())
}

/// The BIC to fill in after a lookup found `found` for the IBAN's bank:
/// only into an empty row.
fn bic_to_fill(text: &str, found: Option<&str>) -> Option<String> {
    found.filter(|_| text.trim().is_empty()).map(str::to_owned)
}

/// What a payment form's input is wrong in: the texts to show (one per
/// line), the problems for marking rows, whether the amount couldn't be
/// read at all, and whether the payee is the account sending.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FormProblems {
    pub(crate) texts: Vec<String>,
    pub(crate) problems: Vec<PaymentProblem>,
    pub(crate) amount_unparsable: bool,
    pub(crate) payee_is_sender: bool,
}

/// Why an amount didn't parse, with an example in the user's format.
fn amount_problem_text(error: ParseMoneyError, format: NumberFormat) -> String {
    let not_a_number = gettext("Enter the amount as a number, for example {example}.");
    amount_error_message(error, &not_a_number, format, Currency::EUR)
}

/// Turns what a payment form holds into a validated order of `kind` from
/// `account_id`, executed on `execution_date` (`None`: as soon as
/// possible), or says what is wrong. The transfer and standing order forms
/// both go through here.
pub(crate) fn validate_input(
    input: PayeeInput,
    kind: PaymentOrderKind,
    account_id: u64,
    execution_date: Option<Date>,
    rules: PaymentRules,
    format: NumberFormat,
    now: Timestamp,
) -> Result<PaymentOrder, FormProblems> {
    let amount_problem = input.amount.err().map(|error| amount_problem_text(error, format));
    let payee_is_sender = recipient_picker::is_sender_iban(&input.sender_ibans, &input.iban);
    let draft = PaymentDraft {
        account_id,
        kind,
        payee_name: input.name,
        payee_iban: input.iban,
        payee_bic: input.bic,
        amount: input.amount.unwrap_or(Money::zero(Currency::EUR)),
        purpose: input.purpose,
        end_to_end_reference: input.reference,
        requested_execution_date: execution_date,
    };
    match PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, now) {
        Ok(order) if amount_problem.is_none() && !payee_is_sender => Ok(order),
        result => {
            let problems = result.err().unwrap_or_default();
            let mut texts: Vec<String> = problems.iter().map(|p| problem_text(*p)).collect();
            let amount_unparsable = amount_problem.is_some();
            if let Some(amount_problem) = amount_problem {
                // "Not positive" says less than "not a number".
                let not_positive = problem_text(PaymentProblem::Amount(AmountError::NotPositive));
                texts.retain(|text| *text != not_positive);
                texts.insert(0, amount_problem);
            }
            if payee_is_sender {
                texts.push(recipient_picker::same_account_text());
            }
            Err(FormProblems { texts, problems, amount_unparsable, payee_is_sender })
        }
    }
}

/// Shows `found` in a form: the texts in `label`, the rows marked.
pub(crate) fn show_form_problems(
    label: &gtk::Label,
    fields: &PayeeFields,
    schedule: Option<&ScheduleFields>,
    found: &FormProblems,
) {
    fields.mark(found);
    if let Some(schedule) = schedule {
        schedule.mark(&found.problems);
    }
    show_problems(label, &found.texts);
    // The first row to correct, in the order the form shows them.
    let rows = fields.rows().into_iter().chain(schedule.map(ScheduleFields::rows).unwrap_or_default());
    if let Some(row) = rows.into_iter().find(is_marked_invalid) {
        row.grab_focus();
    }
}

/// What the payee rows hold.
pub(crate) struct PayeeInput {
    pub(crate) name: String,
    pub(crate) iban: String,
    pub(crate) bic: Option<String>,
    /// Why the amount isn't a valid amount, if it isn't.
    pub(crate) amount: Result<Money, ParseMoneyError>,
    pub(crate) purpose: String,
    pub(crate) reference: Option<String>,
    /// The sending account's IBANs (normalised), which the payee's must
    /// not be.
    pub(crate) sender_ibans: Vec<String>,
}

/// Initial values of the payee rows.
#[derive(Default)]
pub(crate) struct PayeeValues {
    pub(crate) name: String,
    pub(crate) iban: String,
    pub(crate) bic: Option<String>,
    pub(crate) amount: Option<Money>,
    pub(crate) purpose: String,
    pub(crate) reference: Option<String>,
}

impl PayeeFields {
    /// The rows of a payment from the account `sender` (see
    /// [`Self::set_sender`]), holding `values`.
    pub(crate) fn new(app: &KontofuxApplication, values: PayeeValues, sender: Option<u64>) -> Rc<Self> {
        let format = app.settings().number_format();
        let amount_text = values.amount.map(|amount| format.format_amount(amount)).unwrap_or_default();
        let fields = Rc::new_cyclic(|weak: &Weak<Self>| Self {
            app: app.downgrade(),
            payee: adw::PreferencesGroup::new(),
            picker: recipient_picker_of(weak),
            sender: RefCell::new(Sender::default()),
            name: entry_row(&gettext("Recipient"), &values.name),
            iban: entry_row(&gettext("IBAN"), &sepa::format_iban(&values.iban)),
            bank: plain_text::action_row(&gettext("Bank"), ""),
            bic: entry_row(&gettext("BIC (Optional)"), values.bic.as_deref().unwrap_or_default()),
            amount: entry_row(&gettext("Amount in Euro"), &amount_text),
            purpose: entry_row(&gettext("Purpose"), &values.purpose),
            reference: entry_row(
                &gettext("End-to-End Reference (Optional)"),
                values.reference.as_deref().unwrap_or_default(),
            ),
            format,
            looked_up: RefCell::new(None),
            auto_bic: RefCell::new(None),
            auto_name: RefCell::new(None),
        });
        fields.payee.set_plain_title(&gettext("Recipient"));
        fields.payee.set_header_suffix(Some(&fields.picker.button));
        fields.bank.set_subtitle_selectable(true);
        fields.bank.set_visible(false);
        fields.bank.add_css_class("property");
        fields.amount.set_input_purpose(gtk::InputPurpose::Number);
        connect_amount_formatting(&fields.amount, format, || Some(Currency::EUR));
        fields.iban.set_input_hints(gtk::InputHints::UPPERCASE_CHARS | gtk::InputHints::NO_SPELLCHECK);
        fields.bic.set_input_hints(gtk::InputHints::UPPERCASE_CHARS | gtk::InputHints::NO_SPELLCHECK);
        fields.reference.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        fields.purpose.set_max_length(sepa::MAX_PURPOSE_LEN as i32);
        fields.name.set_max_length(sepa::MAX_NAME_LEN as i32);
        fields.reference.set_max_length(sepa::MAX_END_TO_END_LEN as i32);

        // Clear an error mark as soon as the user edits the row.
        for row in [&fields.name, &fields.iban, &fields.bic, &fields.amount, &fields.purpose, &fields.reference] {
            row.connect_changed(|row| mark_invalid(row, false));
        }
        let weak = Rc::downgrade(&fields);
        fields.iban.connect_changed(move |_| {
            if let Some(fields) = weak.upgrade() {
                fields.iban_changed();
            }
        });
        let weak = Rc::downgrade(&fields);
        let app = app.downgrade();
        on_focus_leave(&fields.iban, move || {
            if let (Some(fields), Some(app)) = (weak.upgrade(), app.upgrade()) {
                fields.iban_left(&app);
            }
        });
        fields.set_sender(sender);
        fields
    }

    /// Sends from the account `sender` from now on: it isn't offered as a
    /// recipient, and its IBAN is refused as the payee's.
    pub(crate) fn set_sender(&self, sender: Option<u64>) {
        let ibans = match (self.app.upgrade(), sender) {
            (Some(app), Some(id)) => app
                .session()
                .as_ref()
                .map(|session| recipients::account_ibans(&session.database, id))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        self.sender.replace(Sender { id: sender, ibans });
        self.update_known_recipient();
    }

    /// The recipients the picker offers now.
    fn recipient_choices(&self) -> Vec<RecipientChoice> {
        let Some(app) = self.app.upgrade() else { return Vec::new() };
        let session = app.session();
        let sender = self.sender.borrow().id;
        session.as_ref().map(|session| recipients::recipient_choices(&session.database, sender)).unwrap_or_default()
    }

    /// The recipient the IBAN entered belongs to, if it is one the picker
    /// offers.
    fn known_recipient(&self) -> Option<RecipientChoice> {
        let app = self.app.upgrade()?;
        let session = app.session();
        let sender = self.sender.borrow().id;
        recipients::known_recipient(&session.as_ref()?.database, sender, &self.iban.text())
    }

    /// Names the account behind the IBAN entered, if it is one of the
    /// user's, below the Recipient heading.
    fn update_known_recipient(&self) {
        let is_sender = recipient_picker::is_sender_iban(&self.sender.borrow().ibans, &self.iban.text());
        let known = if is_sender { None } else { self.known_recipient() };
        self.payee.set_plain_description(&recipient_picker::recipient_description(known.as_ref(), is_sender));
    }

    /// Fills the recipient rows with `choice` (see
    /// [`recipient_picker::fill_plan`]), looks its bank up and moves on to
    /// the first row left to fill in.
    pub(crate) fn choose(self: &Rc<Self>, choice: &RecipientChoice) {
        let plan = recipient_picker::fill_plan(&self.purpose.text(), choice);
        self.auto_name.replace(None);
        // First: changing the IBAN removes what was filled in for the old
        // one.
        self.iban.set_text(&plan.iban);
        self.name.set_text(&plan.name);
        self.bic.set_text(&plan.bic);
        self.auto_bic.replace(Some(plan.bic).filter(|bic| !bic.is_empty()));
        if let Some(purpose) = plan.purpose {
            self.purpose.set_text(&purpose);
        }
        if let Some(app) = self.app.upgrade() {
            self.iban_left(&app);
        }
        let row = match plan.focus {
            FillFocus::Name => self.name.downgrade(),
            FillFocus::Amount => self.amount.downgrade(),
        };
        // After the popover gave the focus back to its button.
        glib::idle_add_local_once(move || {
            if let Some(row) = row.upgrade() {
                row.grab_focus();
            }
        });
    }

    /// The IBAN changed: what was looked up or filled in for the old one no
    /// longer applies. A BIC or name the app filled in goes (what the user
    /// typed stays); leaving the row looks the bank up again.
    fn iban_changed(&self) {
        let auto = self.auto_bic.take();
        if is_auto_filled(&self.bic.text(), auto.as_deref()) {
            self.bic.set_text("");
        }
        let auto = self.auto_name.take();
        if is_auto_filled(&self.name.text(), auto.as_deref()) {
            self.name.set_text("");
        }
        self.bank.set_visible(false);
        self.looked_up.replace(None);
        self.update_known_recipient();
    }

    /// Fills the name (and an empty BIC) in for a typed IBAN of one of the
    /// user's accounts, if the name row is empty.
    fn recognize_iban(&self) {
        let known = self.known_recipient();
        let Some(fill) = recipient_picker::recognized_fill(&self.name.text(), &self.bic.text(), known.as_ref()) else {
            return;
        };
        self.name.set_text(&fill.name);
        self.auto_name.replace(Some(fill.name));
        if let Some(bic) = fill.bic {
            self.bic.set_text(&bic);
            self.auto_bic.replace(Some(bic));
        }
    }

    /// Formats a valid IBAN and looks up its bank (German IBANs only).
    fn iban_left(self: &Rc<Self>, app: &KontofuxApplication) {
        let text = self.iban.text();
        if text.trim().is_empty() {
            return;
        }
        let Ok(iban) = sepa::validate_iban(&text) else {
            mark_invalid(&self.iban, true);
            return;
        };
        let formatted = sepa::format_iban(&iban);
        if text != formatted {
            self.iban.set_text(&formatted);
        }
        self.recognize_iban();
        let Some(bank_code) = sepa::german_bank_code(&iban) else {
            self.bank.set_visible(false);
            return;
        };
        if self.looked_up.borrow().as_deref() == Some(bank_code.as_str()) || app.bank_service().is_busy() {
            return;
        }
        self.looked_up.replace(Some(bank_code.clone()));
        let weak = Rc::downgrade(self);
        let app = app.clone();
        glib::spawn_future_local(async move {
            // A quick local query: a payment check started meanwhile waits
            // for it instead of failing as busy.
            let entry = crate::bank_service::lookup_bank(&app, "de", &bank_code).await.unwrap_or_else(|failure| {
                log::info!("Bank lookup failed: {failure}");
                None
            });
            let Some(fields) = weak.upgrade() else {
                return;
            };
            // The IBAN may have changed meanwhile.
            let current = sepa::german_bank_code(&fields.iban.text());
            match entry.filter(|_| current.as_deref() == Some(bank_code.as_str())) {
                Some(entry) => {
                    let bic = entry.bic.as_deref().and_then(|bic| sepa::validate_bic(bic).ok());
                    let name = entry.name.unwrap_or_default();
                    let subtitle = match &bic {
                        Some(bic) if !name.is_empty() => format!("{name} · {bic}"),
                        Some(bic) => bic.clone(),
                        None => name,
                    };
                    fields.bank.set_subtitle(&subtitle);
                    fields.bank.set_visible(!subtitle.is_empty());
                    if let Some(bic) = bic_to_fill(&fields.bic.text(), bic.as_deref()) {
                        fields.bic.set_text(&bic);
                        fields.auto_bic.replace(Some(bic));
                    }
                }
                None => fields.bank.set_visible(false),
            }
        });
    }

    /// The rows in a preferences group each: payee, amount and purpose.
    pub(crate) fn groups(&self) -> Vec<adw::PreferencesGroup> {
        let payee = self.payee.clone();
        payee.add(&self.name);
        payee.add(&self.iban);
        payee.add(&self.bank);
        payee.add(&self.bic);
        let payment = adw::PreferencesGroup::new();
        payment.set_plain_title(&gettext("Payment"));
        payment.add(&self.amount);
        payment.add(&self.purpose);
        payment.add(&self.reference);
        vec![payee, payment]
    }

    pub(crate) fn input(&self) -> PayeeInput {
        let optional = |text: glib::GString| Some(text.trim().to_owned()).filter(|t| !t.is_empty());
        PayeeInput {
            name: self.name.text().to_string(),
            iban: self.iban.text().to_string(),
            bic: optional(self.bic.text()),
            amount: parse_amount_text(self.format, &self.amount.text(), Currency::EUR),
            purpose: self.purpose.text().to_string(),
            reference: optional(self.reference.text()),
            sender_ibans: self.sender.borrow().ibans.clone(),
        }
    }

    /// How the amount is shown and read.
    pub(crate) fn number_format(&self) -> NumberFormat {
        self.format
    }

    /// Lets only what `rules` allow a change of a standing order to touch
    /// be edited; the order's end-to-end reference stays as the bank has
    /// it.
    pub(crate) fn restrict(&self, rules: &StandingOrderChangeRules) {
        self.name.set_sensitive(rules.payee_name);
        self.iban.set_sensitive(rules.payee_account);
        self.bic.set_sensitive(rules.payee_account);
        // Choosing a recipient replaces name and account.
        self.picker.button.set_sensitive(rules.payee_name && rules.payee_account);
        self.amount.set_sensitive(rules.amount);
        self.purpose.set_sensitive(rules.purpose);
        self.reference.set_sensitive(false);
    }

    /// The input rows in the order the form shows them.
    fn rows(&self) -> Vec<gtk::Widget> {
        [&self.name, &self.iban, &self.bic, &self.amount, &self.purpose, &self.reference]
            .into_iter()
            .map(|row| row.clone().upcast())
            .collect()
    }

    /// Marks the rows `found` is about.
    fn mark(&self, found: &FormProblems) {
        mark_invalid(&self.amount, found.amount_unparsable);
        if found.payee_is_sender {
            mark_invalid(&self.iban, true);
        }
        for problem in &found.problems {
            let row = match problem {
                PaymentProblem::PayeeName(_) => &self.name,
                PaymentProblem::PayeeIban(_) => &self.iban,
                PaymentProblem::PayeeBic(_) => &self.bic,
                PaymentProblem::Amount(_) => &self.amount,
                PaymentProblem::Purpose(_) => &self.purpose,
                PaymentProblem::EndToEndReference(_) => &self.reference,
                _ => continue,
            };
            mark_invalid(row, true);
        }
    }
}

/// The recipient picker of the rows `fields` will be: its handlers hold
/// them weakly.
fn recipient_picker_of(fields: &Weak<PayeeFields>) -> RecipientPicker {
    let choices = fields.clone();
    let chosen = fields.clone();
    RecipientPicker::new(
        move || choices.upgrade().map(|fields| fields.recipient_choices()).unwrap_or_default(),
        move |choice| {
            if let Some(fields) = chosen.upgrade() {
                fields.choose(&choice);
            }
        },
    )
}

/// Turns a picked day into the one a [`DateRow`] takes.
type DateAdjustment = Box<dyn Fn(Date) -> Date>;

/// Told a [`DateRow`]'s new date.
type DateListener = Box<dyn Fn(Option<Date>)>;

/// A row to pick a date in a calendar; optionally it can be left empty.
pub(crate) struct DateRow {
    pub(crate) row: adw::ActionRow,
    button: gtk::MenuButton,
    calendar: gtk::Calendar,
    date: Cell<Option<Date>>,
    empty_text: String,
    /// Turns a picked day into the one the row takes (see
    /// [`Self::set_adjust`]).
    adjust: RefCell<Option<DateAdjustment>>,
    /// Told the new date whenever it changes.
    on_changed: RefCell<Option<DateListener>>,
}

impl DateRow {
    /// `empty_text` is shown while no date is set; with `clearable`, a
    /// button removes the date again.
    pub(crate) fn new(title: &str, date: Option<Date>, empty_text: &str, clearable: bool) -> Rc<Self> {
        let calendar = gtk::Calendar::new();
        let popover = gtk::Popover::new();
        popover.set_child(Some(&calendar));
        let button = gtk::MenuButton::new();
        button.set_popover(Some(&popover));
        button.set_valign(gtk::Align::Center);
        button.add_css_class("flat");
        button.update_property(&[gtk::accessible::Property::Label(title)]);
        let row = plain_text::action_row(title, "");
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        let this = Rc::new(Self {
            row,
            button,
            calendar,
            date: Cell::new(None),
            empty_text: empty_text.to_owned(),
            adjust: RefCell::new(None),
            on_changed: RefCell::new(None),
        });
        if clearable {
            let clear = gtk::Button::from_icon_name("edit-clear-symbolic");
            clear.set_valign(gtk::Align::Center);
            clear.add_css_class("flat");
            clear.set_tooltip_text(Some(&gettext("Remove Date")));
            clear.update_property(&[gtk::accessible::Property::Label(&gettext("Remove Date"))]);
            let weak = Rc::downgrade(&this);
            clear.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_date(None);
                }
            });
            this.row.add_suffix(&clear);
        }
        this.set_date(date);
        let weak = Rc::downgrade(&this);
        this.calendar.connect_day_selected(move |calendar| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let picked = dates::from_glib(&calendar.date());
            let adjusted = picked.map(|date| this.adjusted(date));
            if adjusted == picked {
                this.date.set(picked);
                this.update_label();
                this.notify_changed();
            } else {
                // Selects the adjusted day, which comes back here once.
                this.set_date(adjusted);
            }
            mark_invalid(&this.row, false);
        });
        this
    }

    /// Makes every picked day go through `adjust` (e.g. to the next day a
    /// standing order runs on), so the row only ever holds days it allows.
    pub(crate) fn set_adjust(&self, adjust: impl Fn(Date) -> Date + 'static) {
        self.adjust.replace(Some(Box::new(adjust)));
    }

    fn adjusted(&self, date: Date) -> Date {
        self.adjust.borrow().as_ref().map_or(date, |adjust| adjust(date))
    }

    /// Applies the adjustment again to the date already set (its rule
    /// changed).
    pub(crate) fn readjust(&self) {
        if let Some(date) = self.date.get() {
            let adjusted = self.adjusted(date);
            if adjusted != date {
                self.set_date(Some(adjusted));
            }
        }
    }

    pub(crate) fn date(&self) -> Option<Date> {
        self.date.get()
    }

    pub(crate) fn set_date(&self, date: Option<Date>) {
        self.date.set(date);
        if let Some(time) = date.and_then(dates::to_glib) {
            self.calendar.select_day(&time);
        }
        self.update_label();
        self.notify_changed();
    }

    /// Calls `f` with the date whenever it changes (and right away).
    pub(crate) fn connect_changed(&self, f: impl Fn(Option<Date>) + 'static) {
        f(self.date.get());
        self.on_changed.replace(Some(Box::new(f)));
    }

    fn notify_changed(&self) {
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f(self.date.get());
        }
    }

    fn update_label(&self) {
        let text = self.date.get().map(dates::format_date).unwrap_or_else(|| self.empty_text.clone());
        self.button.set_label(&text);
    }
}

/// The schedule rows of a standing order.
pub(crate) struct ScheduleFields {
    pub(crate) period: adw::ComboRow,
    pub(crate) cycle: adw::SpinRow,
    pub(crate) day: adw::ComboRow,
    pub(crate) first: Rc<DateRow>,
    pub(crate) last: Rc<DateRow>,
    /// The schedule of the standing order being changed, if any: its day
    /// and interval are offered even where the form's choices lack them.
    existing: Option<StandingOrderSchedule>,
    /// The execution days the day row offers now: (FinTS value, label).
    days: RefCell<Vec<(u8, String)>>,
}

/// A warning for an execution date on which SEPA payments aren't settled
/// (a weekend or a TARGET closing day): the bank then carries the order
/// out on another day. Only a hint: banks accept such dates.
pub(crate) fn business_day_hint(date: Option<Date>) -> Option<String> {
    date.filter(|date| !date.is_sepa_business_day()).map(|_| {
        gettext("This is a weekend or bank holiday: your bank may carry the order out on the next business day.")
    })
}

/// The execution days offered for `period`: (FinTS value, label).
pub(crate) fn execution_days(period: StandingOrderPeriod) -> Vec<(u8, String)> {
    match period {
        StandingOrderPeriod::Weekly => (1..=7).map(|day| (day, weekday_name(day))).collect(),
        StandingOrderPeriod::Monthly => (1..=30)
            .map(|day| (day, day.to_string()))
            .chain([
                (sepa::THIRD_TO_LAST_DAY_OF_MONTH, gettext("Third-to-Last Day of the Month")),
                (sepa::SECOND_TO_LAST_DAY_OF_MONTH, gettext("Second-to-Last Day of the Month")),
                (sepa::LAST_DAY_OF_MONTH, gettext("Last Day of the Month")),
            ])
            .collect(),
    }
}

/// The execution days to offer for `period`, with `existing` (the day the
/// bank has for the order being changed) added if the standard choices
/// lack it — so the form never shows another day than the bank's.
pub(crate) fn day_options(period: StandingOrderPeriod, existing: Option<u8>) -> Vec<(u8, String)> {
    let mut days = execution_days(period);
    if let Some(day) = existing.filter(|day| !days.iter().any(|(value, _)| value == day)) {
        let label = match period {
            StandingOrderPeriod::Weekly => weekday_name(day),
            StandingOrderPeriod::Monthly if day <= 31 => day.to_string(),
            StandingOrderPeriod::Monthly => month_day_name(day),
        };
        days.push((day, label));
    }
    days
}

/// The largest interval the interval row offers for `period`: the usual
/// limit, or the bank's interval of the order being changed if larger.
pub(crate) fn cycle_limit(period: StandingOrderPeriod, existing: Option<u8>) -> u8 {
    let usual = match period {
        StandingOrderPeriod::Monthly => 12,
        StandingOrderPeriod::Weekly => 52,
    };
    existing.map_or(usual, |cycle| cycle.max(usual))
}

fn period_at(index: u32) -> StandingOrderPeriod {
    if index == 1 {
        StandingOrderPeriod::Weekly
    } else {
        StandingOrderPeriod::Monthly
    }
}

impl ScheduleFields {
    /// `existing`: the schedule of a standing order being changed (its
    /// first execution stays as the bank has it).
    pub(crate) fn new(existing: Option<&StandingOrderSchedule>) -> Rc<Self> {
        let period = plain_text::combo_row(&gettext("Frequency"));
        period.set_model(Some(&gtk::StringList::new(&[&gettext("Monthly"), &gettext("Weekly")])));
        let initial = existing.cloned().unwrap_or(StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 1,
            first_execution: None,
            last_execution: None,
        });
        let upper = cycle_limit(initial.period, existing.map(|schedule| schedule.cycle));
        let cycle = plain_text::spin_row(&gettext("Interval"), 1.0, f64::from(upper), 1.0);
        let day = plain_text::combo_row(&gettext("Day of Execution"));
        let first = DateRow::new(&gettext("First Execution"), None, &gettext("Choose a Date"), false);
        let last = DateRow::new(&gettext("Last Execution (Optional)"), None, &gettext("Until Cancelled"), true);
        let fields = Rc::new(Self {
            period,
            cycle,
            day,
            first,
            last,
            existing: existing.cloned(),
            days: RefCell::new(Vec::new()),
        });

        fields.period.set_selected(u32::from(initial.period == StandingOrderPeriod::Weekly));
        fields.update_for_period(Some(initial.execution_day));
        fields.cycle.set_value(f64::from(initial.cycle));
        fields.first.set_date(initial.first_execution);
        fields.last.set_date(initial.last_execution);
        // A running order keeps its first execution date.
        fields.first.row.set_sensitive(existing.is_none());
        let first_row = fields.first.row.downgrade();
        fields.first.connect_changed(move |date| {
            if let Some(row) = first_row.upgrade() {
                row.set_subtitle(&business_day_hint(date).unwrap_or_default());
            }
        });

        let weak = Rc::downgrade(&fields);
        fields.period.connect_selected_notify(move |_| {
            if let Some(fields) = weak.upgrade() {
                fields.update_for_period(None);
                fields.first.readjust();
                fields.last.readjust();
            }
        });
        let weak = Rc::downgrade(&fields);
        fields.day.connect_selected_notify(move |_| {
            if let Some(fields) = weak.upgrade() {
                fields.first.readjust();
                fields.last.readjust();
            }
        });
        let weak = Rc::downgrade(&fields);
        fields.cycle.connect_value_notify(move |_| {
            if let Some(fields) = weak.upgrade() {
                fields.last.readjust();
            }
        });
        if existing.is_none() {
            // FinTS: a new order's first execution is one of its execution
            // days; the form proposes the next one rather than refusing.
            let weak = Rc::downgrade(&fields);
            fields
                .first
                .set_adjust(move |date| weak.upgrade().map_or(date, |fields| fields.first_execution_from(date)));
        }
        // FinTS: the last execution is a date the schedule results in; the
        // form proposes the nearest one rather than refusing.
        let weak = Rc::downgrade(&fields);
        fields.last.set_adjust(move |date| weak.upgrade().map_or(date, |fields| fields.last_execution_near(date)));
        fields
    }

    /// The first execution day of the schedule as entered on or after
    /// `date`.
    fn first_execution_from(&self, date: Date) -> Date {
        let schedule = self.schedule();
        sepa::next_execution_date(schedule.period, schedule.execution_day, date).unwrap_or(date)
    }

    /// The schedule's execution date nearest to `date` (see
    /// [`sepa::scheduled_date_near`]).
    fn last_execution_near(&self, date: Date) -> Date {
        let schedule = self.schedule();
        sepa::scheduled_date_near(
            schedule.period,
            schedule.cycle,
            schedule.execution_day,
            schedule.first_execution,
            date,
        )
        .unwrap_or(date)
    }

    fn update_for_period(&self, keep_day: Option<u8>) {
        let period = period_at(self.period.selected());
        // The bank's own day and interval, for the period it has them in.
        let existing = self.existing.as_ref().filter(|schedule| schedule.period == period);
        let days = day_options(period, existing.map(|schedule| schedule.execution_day));
        let labels: Vec<&str> = days.iter().map(|(_, label)| label.as_str()).collect();
        let index = keep_day.and_then(|day| days.iter().position(|(value, _)| *value == day)).unwrap_or(0);
        // The list first, so the day row's notification sees the new one.
        self.days.replace(days.clone());
        self.day.set_model(Some(&gtk::StringList::new(&labels)));
        self.day.set_selected(index as u32);
        let subtitle = match period {
            StandingOrderPeriod::Monthly => gettext("Number of months between executions"),
            StandingOrderPeriod::Weekly => gettext("Number of weeks between executions"),
        };
        self.cycle.adjustment().set_upper(f64::from(cycle_limit(period, existing.map(|schedule| schedule.cycle))));
        self.cycle.set_subtitle(&subtitle);
    }

    /// Lets only what `rules` allow a change of a standing order to touch
    /// be edited (the first execution never changes here).
    pub(crate) fn restrict(&self, rules: &StandingOrderChangeRules) {
        self.period.set_sensitive(rules.period);
        self.cycle.set_sensitive(rules.cycle);
        self.day.set_sensitive(rules.execution_day);
        self.last.row.set_sensitive(rules.last_execution);
    }

    pub(crate) fn group(&self) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("Schedule"));
        group.add(&self.period);
        group.add(&self.cycle);
        group.add(&self.day);
        group.add(&self.first.row);
        group.add(&self.last.row);
        group
    }

    pub(crate) fn schedule(&self) -> StandingOrderSchedule {
        let period = period_at(self.period.selected());
        let execution_day = self.days.borrow().get(self.day.selected() as usize).map_or(0, |(day, _)| *day);
        StandingOrderSchedule {
            period,
            cycle: self.cycle.value().round().clamp(0.0, 255.0) as u8,
            execution_day,
            first_execution: self.first.date(),
            last_execution: self.last.date(),
        }
    }

    /// The input rows in the order the form shows them.
    fn rows(&self) -> Vec<gtk::Widget> {
        vec![
            self.period.clone().upcast(),
            self.cycle.clone().upcast(),
            self.day.clone().upcast(),
            self.first.row.clone().upcast(),
            self.last.row.clone().upcast(),
        ]
    }

    pub(crate) fn mark(&self, problems: &[PaymentProblem]) {
        for problem in problems {
            if let PaymentProblem::Schedule(error) = problem {
                let row: &gtk::Widget = match error {
                    ScheduleError::Cycle => self.cycle.upcast_ref(),
                    ScheduleError::ExecutionDay => self.day.upcast_ref(),
                    ScheduleError::MissingFirstExecution | ScheduleError::FirstExecution(_) => {
                        self.first.row.upcast_ref()
                    }
                    ScheduleError::LastExecution(_) => self.last.row.upcast_ref(),
                };
                mark_invalid(row, true);
            }
        }
    }
}

/// A label listing problems, for the top of a form. Its accessible name is
/// its text, so screen readers read the problems themselves.
pub(crate) fn problems_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_use_markup(false);
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.add_css_class("error");
    label.set_visible(false);
    label
}

/// Shows `problems` (one per line) in `label`, or hides it. New problems
/// are announced to assistive technology and scrolled into view.
pub(crate) fn show_problems(label: &gtk::Label, problems: &[String]) {
    let text = problems.join("\n");
    label.set_text(&text);
    label.set_visible(!problems.is_empty());
    if problems.is_empty() {
        return;
    }
    label.announce(&text, gtk::AccessibleAnnouncementPriority::High);
    // The label is at the top of the form's scrolled content.
    if let Some(scroller) = label.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>() {
        scroller.vadjustment().set_value(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_dates_off_business_days_get_a_hint() {
        let day = |y, m, d| Date::new(y, m, d);
        // A Saturday, Good Friday 2026 and Christmas.
        for date in [day(2026, 5, 9), day(2026, 4, 3), day(2026, 12, 25)] {
            assert!(business_day_hint(date).is_some_and(|hint| hint.contains("next business day")), "{date:?}");
        }
        assert_eq!(business_day_hint(day(2026, 5, 8)), None);
        assert_eq!(business_day_hint(None), None);
    }

    #[test]
    fn every_problem_has_a_message() {
        let problems = [
            PaymentProblem::PayeeName(TextError::Empty),
            PaymentProblem::PayeeName(TextError::TooLong { max: 70 }),
            PaymentProblem::PayeeName(TextError::InvalidCharacter('é')),
            PaymentProblem::PayeeIban(IbanError::Checksum),
            PaymentProblem::PayeeIban(IbanError::WrongLength { expected: 22 }),
            PaymentProblem::PayeeIban(IbanError::NotSepaCountry),
            PaymentProblem::Amount(AmountError::NotPositive),
            PaymentProblem::Purpose(TextError::Empty),
            PaymentProblem::EndToEndReference(TextError::Reserved),
            PaymentProblem::ExecutionDate(DateError::NotInFuture),
            PaymentProblem::Schedule(ScheduleError::MissingFirstExecution),
            PaymentProblem::InstantUnavailable,
            PaymentProblem::DatedUnavailable,
            PaymentProblem::DateNotAllowed,
        ];
        let texts: Vec<String> = problems.iter().map(|p| problem_text(*p)).collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!text.is_empty());
            assert!(!texts[..index].contains(text), "{text}");
        }
        assert_eq!(problem_text(problems[1]), "The recipient's name may have at most 70 characters.");
        assert_eq!(problem_text(problems[2]), "The recipient's name contains “é”, which SEPA payments don't allow.");
        assert_eq!(problem_text(problems[4]), "An IBAN from this country has 22 characters.");
    }

    #[test]
    fn invisible_characters_are_named() {
        assert_eq!(character(' '), "a space");
        assert_eq!(character('\t'), "an invisible character");
        assert_eq!(character('@'), "“@”");
    }

    fn schedule(period: StandingOrderPeriod, cycle: u8, day: u8) -> StandingOrderSchedule {
        StandingOrderSchedule { period, cycle, execution_day: day, first_execution: None, last_execution: None }
    }

    #[test]
    fn schedules_read_naturally() {
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Monthly, 1, 15)), "Every month on day 15");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Monthly, 3, 99)), "Every 3 months on the last day");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Weekly, 1, 5)), "Every week on Friday");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Weekly, 2, 1)), "Every 2 weeks on Monday");
    }

    #[test]
    fn execution_days_follow_fints() {
        let monthly = execution_days(StandingOrderPeriod::Monthly);
        assert_eq!(monthly.len(), 33);
        assert!(monthly.iter().any(|d| d.0 == sepa::THIRD_TO_LAST_DAY_OF_MONTH));
        assert_eq!(monthly.first().map(|d| d.0), Some(1));
        assert_eq!(monthly.last().map(|d| d.0), Some(sepa::LAST_DAY_OF_MONTH));
        let weekly: Vec<u8> = execution_days(StandingOrderPeriod::Weekly).iter().map(|d| d.0).collect();
        assert_eq!(weekly, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn an_auto_filled_bic_goes_with_the_iban_but_a_typed_one_stays() {
        // Filled in for bank A, then the IBAN changed to bank B.
        assert!(is_auto_filled("BYLADEM1001", Some("BYLADEM1001")));
        assert!(is_auto_filled(" BYLADEM1001 ", Some("BYLADEM1001")));
        // The user typed their own, or edited the one filled in.
        assert!(!is_auto_filled("COBADEFFXXX", None));
        assert!(!is_auto_filled("COBADEFFXXX", Some("BYLADEM1001")));
        // The same for a name filled in for a recognised IBAN.
        assert!(is_auto_filled("Erika Mustermann", Some("Erika Mustermann")));
        assert!(!is_auto_filled("Erika Musterfrau", Some("Erika Mustermann")));
        // A lookup fills only an empty row.
        assert_eq!(bic_to_fill("", Some("BYLADEM1001")).as_deref(), Some("BYLADEM1001"));
        assert_eq!(bic_to_fill("  ", Some("BYLADEM1001")).as_deref(), Some("BYLADEM1001"));
        assert_eq!(bic_to_fill("COBADEFFXXX", Some("BYLADEM1001")), None);
        assert_eq!(bic_to_fill("", None), None);
    }

    #[test]
    fn the_banks_own_day_and_interval_are_kept_when_changing_an_order() {
        let monthly = StandingOrderPeriod::Monthly;
        for day in [31, sepa::THIRD_TO_LAST_DAY_OF_MONTH, sepa::SECOND_TO_LAST_DAY_OF_MONTH, 15] {
            let days = day_options(monthly, Some(day));
            assert_eq!(days.iter().filter(|(value, _)| *value == day).count(), 1, "{day}");
        }
        assert_eq!(day_options(monthly, Some(31)).last().map(|(day, label)| (*day, label.as_str())), Some((31, "31")));
        assert_eq!(day_options(monthly, None), execution_days(monthly));
        assert_eq!(day_options(monthly, Some(15)), execution_days(monthly), "already offered");
        assert_eq!(cycle_limit(monthly, Some(24)), 24);
        assert_eq!(cycle_limit(monthly, Some(3)), 12);
        assert_eq!(cycle_limit(StandingOrderPeriod::Weekly, None), 52);
    }

    fn input(amount: Result<Money, ParseMoneyError>) -> PayeeInput {
        PayeeInput {
            name: "Erika Mustermann".into(),
            iban: "DE02 1203 0000 0000 2020 51".into(),
            bic: None,
            amount,
            purpose: "Rent".into(),
            reference: None,
            sender_ibans: vec!["DE89370400440532013000".into()],
        }
    }

    fn rules() -> PaymentRules {
        PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: false, dated_transfers: false }
    }

    #[test]
    fn form_input_becomes_a_validated_order() {
        let amount = Money::from_minor(12_345, Currency::EUR);
        let order = validate_input(
            input(Ok(amount)),
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap();
        assert_eq!((order.account_id(), order.amount(), order.payee_iban()), (4, amount, "DE02120300000000202051"));
    }

    #[test]
    fn an_unreadable_amount_is_explained_once_and_first() {
        let unreadable = Err(ParseMoneyError::Invalid);
        let found = validate_input(
            PayeeInput { name: String::new(), ..input(unreadable) },
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap_err();
        assert!(found.amount_unparsable);
        assert_eq!(found.texts.len(), 2, "{:?}", found.texts);
        assert!(found.texts[0].contains("as a number"), "{:?}", found.texts);
        assert!(!found.texts.contains(&problem_text(PaymentProblem::Amount(AmountError::NotPositive))));
        assert!(found.problems.contains(&PaymentProblem::PayeeName(TextError::Empty)));
        // A valid draft with an unreadable amount is no order either.
        let found = validate_input(
            input(Err(ParseMoneyError::Invalid)),
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap_err();
        assert_eq!(found.texts.len(), 1);
    }

    #[test]
    fn a_payment_to_the_sending_account_is_refused() {
        let to = |iban: &str| {
            validate_input(
                PayeeInput { iban: iban.into(), ..input(Ok(Money::from_minor(100, Currency::EUR))) },
                PaymentOrderKind::Transfer,
                4,
                None,
                rules(),
                NumberFormat::default(),
                Timestamp(0),
            )
        };

        let found = to("de89 3704 0044 0532 0130 00").unwrap_err();

        assert!(found.payee_is_sender);
        assert_eq!(found.texts, ["This is the account the money leaves from."]);
        assert!(found.problems.is_empty());
        assert!(to("DE02 1203 0000 0000 2020 51").is_ok(), "another account");
    }
}
