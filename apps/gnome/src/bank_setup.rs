/* bank_setup.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The "Add Bank Connection" assistant, and the forms it shares with the
// Bank Connections dialog (`bank_connections`).
//
// An `AdwDialog` with an `AdwNavigationView`, one page per step (GNOME HIG
// assistant pattern): bank code → login data → connecting (PIN/TAN prompts
// come from `bank_service`) → TAN method → TAN medium (where the method
// needs one) → accounts → summary; which step follows is what the login's
// status asks for. Each step that needs the banking backend is one request
// to the bank helper (`bank_service::setup`); its updated backend state is
// stored by the bank service right away. Nothing but that state is added
// to the database before the summary is confirmed; the state of a login
// created for an abandoned setup is removed again when the dialog closes.
//
// While connecting, the assistant shows the progress on its own page (no
// progress dialog on top of it, see `bank_service::ProgressScope`).
//
// The PIN dialogs of the new login offer "Remember PIN". The assistant
// keeps that choice and, once the bank accepted a PIN, the PIN itself (in
// wiped memory) for the steps that follow; the connection gets it when it
// is stored. A PIN is never stored for a login the bank didn't accept.
//
// Everything the bank reports (bank names, TAN method names, account names)
// is shown as plain text. User input is checked with the FinTS rules of
// `kontofux_core::fints` while it is typed; what is wrong is said below the
// rows (and to assistive technology), not only shown in colour.
//
// Closures connected to the assistant's widgets hold weak references to
// what owns those widgets, so a closed dialog's pages (and the forms they
// keep) are freed.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{
    BankDirectoryEntry, BankErrorKind, ConnectionProtocol, ConnectionRef, LoginInfo, LoginStatus, RemoteAccount,
    SetupRequest, SetupResponse, TanMediumInfo, TanMethodInfo,
};
use kontofux_banking_app::login_states;
use kontofux_banking_app::remembered_pin::PinKeeper;
use kontofux_core::fints::{self, FinTsInputError};
use kontofux_core::sepa::{self, IbanError};
use kontofux_core::{
    AccountType, BackendId, BankAccount, ConnectionKind, Database, FinTsPinTan, LinkDecision, LinkProposal, PinStorage,
};

use crate::application::KontofuxApplication;
use crate::bank_service::{self, ProgressScope};
use crate::iban_text;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::widgets::{alert, close_alert, mark_invalid, release_focus_within};
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::iban_text::{IbanText, Piece};

// ---------------------------------------------------------------------------
// Small building blocks
// ---------------------------------------------------------------------------

/// A read-only row; title and subtitle may come from the bank, so they are
/// never parsed as markup.
pub(crate) fn plain_row(title: &str, subtitle: Option<&str>) -> adw::ActionRow {
    let row = plain_text::action_row(title, "");
    if let Some(subtitle) = subtitle.filter(|s| !s.is_empty()) {
        iban_text::set_subtitle(&row, &IbanText::detect(subtitle));
        row.set_subtitle_selectable(true);
    }
    row
}

/// A navigation page with a header bar (and `action` at its end) around
/// `content`.
pub(crate) fn page(title: &str, content: &impl IsA<gtk::Widget>, action: Option<&gtk::Button>) -> adw::NavigationPage {
    let header = adw::HeaderBar::new();
    if let Some(action) = action {
        header.pack_end(action);
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(content));
    adw::NavigationPage::new(&toolbar, title)
}

/// A suggested-action header button.
pub(crate) fn action_button(label: &str) -> gtk::Button {
    let button = gtk::Button::with_mnemonic(label);
    button.add_css_class("suggested-action");
    button
}

/// Keeps `button` sensitive only while `ready(form)` holds; the returned
/// closure re-checks and is meant for the form's change notifications. It
/// holds neither strongly: the form's widgets keep it.
pub(crate) fn sensitive_while<F: 'static>(
    form: &Rc<F>,
    button: &gtk::Button,
    ready: impl Fn(&F) -> bool + Clone + 'static,
) -> impl Fn() + Clone + 'static {
    let (form, button) = (Rc::downgrade(form), button.downgrade());
    move || {
        if let (Some(form), Some(button)) = (form.upgrade(), button.upgrade()) {
            button.set_sensitive(ready(&form));
        }
    }
}

/// Which login field an input check is about, for its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputField {
    LoginName,
    CustomerId,
    ServerAddress,
    TanMedium,
}

/// What is wrong with the input in `field`, as a whole sentence.
pub(crate) fn input_problem_text(error: FinTsInputError, field: InputField) -> String {
    match (error, field) {
        (FinTsInputError::Empty, InputField::LoginName) => gettext("Enter your login name."),
        (FinTsInputError::Empty, InputField::ServerAddress) => gettext("Enter the bank’s FinTS server address."),
        (FinTsInputError::Empty, _) => gettext("This field must not be empty."),
        (FinTsInputError::BankCodeNotEightDigits, _) => {
            gettext("Enter your bank’s 8-digit bank code or your German IBAN.")
        }
        (FinTsInputError::NotHttps, _) => gettext(
            "The server address must start with https://. Kontofux only connects to banks over encrypted connections.",
        ),
        (FinTsInputError::MalformedUrl, _) => {
            gettext("This is not a valid server address. Copy it exactly from your bank’s website, without spaces.")
        }
        (FinTsInputError::TooLong, InputField::LoginName) => gettext("The login name is too long."),
        (FinTsInputError::TooLong, InputField::CustomerId) => gettext("The customer ID is too long."),
        (FinTsInputError::TooLong, InputField::ServerAddress) => gettext("The server address is too long."),
        (FinTsInputError::TooLong, InputField::TanMedium) => gettext("The name of the TAN medium is too long."),
        (FinTsInputError::InvalidCharacters, InputField::LoginName) => {
            gettext("The login name contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::CustomerId) => {
            gettext("The customer ID contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::ServerAddress) => {
            gettext("The server address contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::TanMedium) => {
            gettext("The name of the TAN medium contains characters that are not allowed.")
        }
    }
}

/// Why the first row of the assistant doesn't identify a bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BankInputError {
    /// Neither a bank code nor an IBAN.
    NotABankCode,
    Iban(IbanError),
    /// An IBAN of a bank outside Germany: FinTS is German.
    NotGerman,
}

/// The bank code the user identified their bank with: the code itself
/// (spaces allowed) or a German IBAN, which contains it.
pub(crate) fn bank_code_of(input: &str) -> Result<String, BankInputError> {
    if let Ok(code) = fints::normalize_bank_code(input) {
        return Ok(code);
    }
    let compact = sepa::normalize_iban(input);
    if !compact.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(BankInputError::NotABankCode);
    }
    let iban = sepa::validate_iban(&compact).map_err(BankInputError::Iban)?;
    sepa::german_bank_code(&iban).ok_or(BankInputError::NotGerman)
}

/// What is wrong with the first row, as a whole sentence.
pub(crate) fn bank_input_problem_text(error: BankInputError) -> String {
    match error {
        BankInputError::NotABankCode => gettext("Enter your bank’s 8-digit bank code or your German IBAN."),
        BankInputError::Iban(IbanError::Checksum) => {
            gettext("The IBAN's check digits don't match. Please check it for typos.")
        }
        BankInputError::Iban(_) => gettext("This is not a valid IBAN. Check it, or enter your bank’s bank code."),
        BankInputError::NotGerman => {
            gettext("Kontofux connects to German banks only. Enter the IBAN or bank code of a German account.")
        }
    }
}

/// Entry rows checked while they are typed into, with what is wrong said
/// below their group (one line per invalid row) and given to assistive
/// technology as each row's description.
#[derive(Clone)]
struct InputProblems {
    label: gtk::Label,
    rows: Rc<RefCell<Vec<CheckedRow>>>,
}

/// What is wrong with a row's text, if anything.
type ProblemCheck = Box<dyn Fn(&str) -> Option<String>>;

struct CheckedRow {
    row: glib::WeakRef<adw::EntryRow>,
    problem: ProblemCheck,
}

impl InputProblems {
    /// Puts the problems below the rows of `group`.
    fn new(group: &adw::PreferencesGroup) -> Self {
        let label = gtk::Label::new(None);
        label.set_use_markup(false);
        label.set_wrap(true);
        label.set_xalign(0.0);
        label.set_margin_top(12);
        label.add_css_class("error");
        label.set_visible(false);
        // Not a row: shown after the group's list.
        group.add(&label);
        Self { label, rows: Rc::default() }
    }

    /// A row whose text, if any, must pass `check`.
    fn fints_entry<T: 'static>(
        &self,
        title: &str,
        text: &str,
        field: InputField,
        check: fn(&str) -> Result<T, FinTsInputError>,
    ) -> adw::EntryRow {
        self.entry(title, text, move |text| {
            if text.trim().is_empty() {
                return None;
            }
            check(text).err().map(|error| input_problem_text(error, field))
        })
    }

    /// A row checked by `problem`.
    fn entry(&self, title: &str, text: &str, problem: impl Fn(&str) -> Option<String> + 'static) -> adw::EntryRow {
        let row = plain_text::entry_row(title);
        row.set_text(text);
        self.rows.borrow_mut().push(CheckedRow { row: row.downgrade(), problem: Box::new(problem) });
        let problems = self.clone();
        row.connect_changed(move |_| problems.update());
        self.update();
        row
    }

    fn update(&self) {
        let mut texts = Vec::new();
        for checked in self.rows.borrow().iter() {
            let Some(row) = checked.row.upgrade() else { continue };
            let problem = (checked.problem)(&row.text());
            mark_invalid(&row, problem.is_some());
            match &problem {
                Some(text) => row.update_property(&[gtk::accessible::Property::Description(text)]),
                None => row.reset_property(gtk::AccessibleProperty::Description),
            }
            texts.extend(problem);
        }
        self.label.set_text(&texts.join("\n"));
        self.label.set_visible(!texts.is_empty());
    }
}

/// Tells the user why a bank operation failed: the translated reason and,
/// if the bank said something, its words (plain text).
pub(crate) fn show_failure(parent: &impl IsA<gtk::Widget>, heading: &str, failure: &BankFailure) {
    let dialog = close_alert(heading, &failure.user_message());
    if let Some(message) = failure.bank_message() {
        dialog.set_extra_child(Some(&bank_message_label(message)));
    }
    dialog.present(Some(parent));
}

/// "Message from the bank: …" as a wrapping, selectable plain-text label.
pub(crate) fn bank_message_label(message: &str) -> gtk::Label {
    // Translators: shown above a message the bank sent, e.g. "9942 PIN falsch".
    let label = gtk::Label::new(Some(&format!("{}\n{message}", gettext("Message from the bank:"))));
    label.set_use_markup(false);
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label
}

// ---------------------------------------------------------------------------
// TAN methods
// ---------------------------------------------------------------------------

/// How a TAN method is listed: the bank's name, or its number.
pub(crate) fn tan_method_title(method: &TanMethodInfo) -> String {
    tan_method_label(method.function, method.name.as_deref())
}

/// The bank's name of TAN method `function`, or its number if it has none.
pub(crate) fn tan_method_label(function: u32, name: Option<&str>) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        // Translators: {} is a FinTS security function number, e.g. 942.
        None => gettext("TAN method {}").replace("{}", &function.to_string()),
    }
}

/// The method pre-selected in the form: the current one, else the only
/// one.
fn preselected_method(methods: &[TanMethodInfo], current: Option<u32>) -> Option<u32> {
    current
        .filter(|current| methods.iter().any(|m| m.function == *current))
        .or_else(|| (methods.len() == 1).then(|| methods[0].function))
}

/// Choosing a TAN method (radio rows).
pub(crate) struct TanMethodForm {
    pub(crate) widget: adw::PreferencesPage,
    choices: Vec<(u32, gtk::CheckButton)>,
}

impl TanMethodForm {
    pub(crate) fn new(login: &LoginInfo, current: Option<u32>) -> Self {
        let widget = adw::PreferencesPage::new();
        if login.tan_methods.is_empty() {
            // Nothing to choose: the bank reported no method for this login.
            let empty = adw::StatusPage::new();
            empty.set_icon_name(Some("dialog-warning-symbolic"));
            empty.set_title(&gettext("No TAN Methods"));
            empty.set_plain_description(&gettext(
                "Your bank reported no TAN method for this login, so Kontofux can’t confirm anything with it. Check in your bank’s online banking that a TAN method is set up, then try again.",
            ));
            let group = adw::PreferencesGroup::new();
            group.add(&empty);
            widget.add(&group);
            return Self { widget, choices: Vec::new() };
        }
        let methods = adw::PreferencesGroup::new();
        methods.set_plain_title(&gettext("TAN Method"));
        methods.set_plain_description(&gettext("How you confirm orders and logins with your bank."));
        let preselected = preselected_method(&login.tan_methods, current);
        let mut choices: Vec<(u32, gtk::CheckButton)> = Vec::new();
        for method in &login.tan_methods {
            let check = gtk::CheckButton::new();
            if let Some((_, first)) = choices.first() {
                check.set_group(Some(first));
            }
            check.set_active(preselected == Some(method.function));
            let row = plain_row(&tan_method_title(method), None);
            if method.name.is_some() {
                row.set_subtitle(&method.function.to_string());
            }
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            methods.add(&row);
            choices.push((method.function, check));
        }
        widget.add(&methods);
        Self { widget, choices }
    }

    /// The chosen method; `None` while nothing is chosen.
    pub(crate) fn selection(&self) -> Option<u32> {
        self.choices.iter().find(|(_, check)| check.is_active()).map(|(function, _)| *function)
    }

    /// Whether the bank offers any method to choose.
    pub(crate) fn has_methods(&self) -> bool {
        !self.choices.is_empty()
    }

    /// Calls `f` whenever the selection may have changed. `f` must not hold
    /// the form strongly (see [`sensitive_while`]).
    pub(crate) fn connect_changed(&self, f: impl Fn() + Clone + 'static) {
        for (_, check) in &self.choices {
            let f = f.clone();
            check.connect_toggled(move |_| f());
        }
    }
}

/// The medium pre-selected in the form: the current one, else the only
/// active one.
fn preselected_medium<'a>(media: &'a [TanMediumInfo], current: Option<&str>) -> Option<&'a str> {
    let active: Vec<&TanMediumInfo> = media.iter().filter(|medium| medium.active).collect();
    current
        .and_then(|current| media.iter().find(|medium| medium.name == current))
        .or(match active.as_slice() {
            [only] => Some(*only),
            _ => None,
        })
        .map(|medium| medium.name.as_str())
}

/// Choosing the TAN medium of a method that needs one: a medium the bank
/// listed (radio rows), or a name typed in (some banks list none, or take
/// a name such as "Alle Geräte").
pub(crate) struct TanMediumForm {
    pub(crate) widget: adw::PreferencesPage,
    choices: Vec<(String, gtk::CheckButton)>,
    other: gtk::CheckButton,
    name: adw::EntryRow,
}

impl TanMediumForm {
    /// `media` as the bank listed them (possibly none), `current` the
    /// medium chosen before.
    pub(crate) fn new(media: &[TanMediumInfo], current: Option<&str>) -> Self {
        let widget = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("TAN Medium"));
        group.set_plain_description(&if media.is_empty() {
            gettext(
                "Your TAN method needs the device your bank sends TANs to. Your bank did not list your devices: enter the name it is registered under.",
            )
        } else {
            gettext("Your TAN method needs the device your bank sends TANs to.")
        });
        let preselected = preselected_medium(media, current);
        let other = gtk::CheckButton::new();
        let mut choices = Vec::new();
        for medium in media.iter().filter(|medium| medium.active).chain(media.iter().filter(|medium| !medium.active)) {
            let check = gtk::CheckButton::new();
            check.set_group(Some(&other));
            check.set_active(preselected == Some(medium.name.as_str()));
            let subtitle = (!medium.active).then(|| gettext("Not active"));
            let row = plain_row(&medium.name, subtitle.as_deref());
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            group.add(&row);
            choices.push((medium.name.clone(), check));
        }
        let typed = current.filter(|current| !media.iter().any(|medium| medium.name == *current));
        let name = InputProblems::new(&group).fints_entry(
            &gettext("Other Device Name"),
            typed.unwrap_or_default(),
            InputField::TanMedium,
            fints::normalize_tan_medium,
        );
        name.add_prefix(&other);
        other.set_active(preselected.is_none());
        // Typing a name chooses it.
        let weak = other.downgrade();
        name.connect_changed(move |_| {
            if let Some(other) = weak.upgrade() {
                other.set_active(true);
            }
        });
        group.add(&name);
        widget.add(&group);
        Self { widget, choices, other, name }
    }

    /// The chosen medium's name; `None` while nothing valid is chosen.
    pub(crate) fn selection(&self) -> Option<String> {
        if self.other.is_active() {
            return fints::normalize_tan_medium(&self.name.text()).ok().flatten();
        }
        self.choices.iter().find(|(_, check)| check.is_active()).map(|(name, _)| name.clone())
    }

    /// Calls `f` whenever the selection may have changed. `f` must not hold
    /// the form strongly (see [`sensitive_while`]).
    pub(crate) fn connect_changed(&self, f: impl Fn() + Clone + 'static) {
        for check in self.choices.iter().map(|(_, check)| check).chain([&self.other]) {
            let f = f.clone();
            check.connect_toggled(move |_| f());
        }
        self.name.connect_changed(move |_| f());
    }
}

/// The TAN media the bank listed for choosing one, from the result of a
/// [`SetupRequest::ListTanMedia`]. A bank that doesn't offer the list, or
/// refuses it, leaves the user to type the name: no media then.
pub(crate) fn tan_media_of(result: Result<SetupResponse, BankFailure>) -> Result<Vec<TanMediumInfo>, BankFailure> {
    match result {
        Ok(SetupResponse::TanMedia(media)) => Ok(media),
        Ok(_) => Err(BankFailure::Interrupted("unexpected response".into())),
        Err(BankFailure::Bank(error)) if matches!(error.kind, BankErrorKind::Unsupported | BankErrorKind::Rejected) => {
            log::info!("The bank did not list the TAN media: {error}");
            Ok(Vec::new())
        }
        Err(failure) => Err(failure),
    }
}

// ---------------------------------------------------------------------------
// Account linking
// ---------------------------------------------------------------------------

/// One option for a bank account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Several Kontofux accounts match; the user must choose.
    Undecided,
    New,
    Skip,
    Existing(u64),
}

/// The options for a bank account with `proposal`, given the Kontofux
/// accounts it could be linked to (`candidates`, unlinked), and the one to
/// preselect.
pub(crate) fn row_choices(proposal: &LinkProposal, candidates: &[u64]) -> (Vec<Choice>, usize) {
    let mut choices = Vec::new();
    if matches!(proposal, LinkProposal::Ambiguous(_)) {
        choices.push(Choice::Undecided);
    }
    choices.extend([Choice::New, Choice::Skip]);
    choices.extend(candidates.iter().map(|id| Choice::Existing(*id)));
    if let LinkProposal::Linked(id) = proposal {
        if !candidates.contains(id) {
            choices.push(Choice::Existing(*id));
        }
    }
    let wanted = match proposal {
        LinkProposal::Linked(id) | LinkProposal::Match(id) => Choice::Existing(*id),
        LinkProposal::Ambiguous(_) => Choice::Undecided,
        LinkProposal::New => Choice::New,
    };
    let selected = choices.iter().position(|choice| *choice == wanted).unwrap_or(0);
    (choices, selected)
}

/// A name for a new Kontofux account made from a bank account.
pub(crate) fn account_title(account: &BankAccount) -> String {
    account
        .name
        .clone()
        .or_else(|| account.iban.clone())
        .or_else(|| account.account_number.clone())
        .unwrap_or_else(|| gettext("Bank Account"))
}

/// Whether the bank reports `account` as a securities account.
fn is_depot(account: &BankAccount) -> bool {
    account.account_type == Some(AccountType::Depot)
}

/// The group a new Kontofux account made from `account` goes to: a
/// securities account to "Investments", any other to the connection's
/// `group`.
pub(crate) fn new_account_group(account: &BankAccount, group: &str) -> String {
    if is_depot(account) {
        gettext("Investments")
    } else {
        group.to_owned()
    }
}

/// Which of the unlinked Kontofux accounts `unlinked` (id, type, whether it
/// has transactions) `account` may be linked to: a securities account only
/// to a securities account or to one without transactions (which becomes
/// one, see `Database::link_bank_accounts`); another account not to a
/// securities account.
pub(crate) fn link_candidates(account: &BankAccount, unlinked: &[(u64, AccountType, bool)]) -> Vec<u64> {
    let depot = is_depot(account);
    unlinked
        .iter()
        .filter(|(_, account_type, has_transactions)| {
            let target_is_depot = *account_type == AccountType::Depot;
            if depot {
                target_is_depot || !has_transactions
            } else {
                !target_is_depot
            }
        })
        .map(|(id, ..)| *id)
        .collect()
}

/// What the user chose for every bank account, as link decisions; `None`
/// while one is undecided or two would link the same Kontofux account.
pub(crate) fn decisions(
    accounts: &[BankAccount],
    chosen: &[Choice],
    group: &str,
) -> Option<Vec<(BankAccount, LinkDecision)>> {
    let mut targets = Vec::new();
    accounts
        .iter()
        .zip(chosen)
        .map(|(account, choice)| {
            let decision = match choice {
                Choice::Undecided => return None,
                Choice::New => {
                    LinkDecision::Create { group: new_account_group(account, group), name: account_title(account) }
                }
                Choice::Skip => LinkDecision::Skip,
                Choice::Existing(id) => {
                    if targets.contains(id) {
                        return None;
                    }
                    targets.push(*id);
                    LinkDecision::Link(*id)
                }
            };
            Some((account.clone(), decision))
        })
        .collect()
}

/// Choosing what to do with each account the bank reported.
pub(crate) struct AccountLinkForm {
    pub(crate) widget: adw::PreferencesPage,
    accounts: Vec<BankAccount>,
    rows: Vec<(adw::ComboRow, Vec<Choice>)>,
}

impl AccountLinkForm {
    /// `connection_id` is the stored connection, `None` during setup.
    pub(crate) fn new(database: &Database, connection_id: Option<u64>, remote: &[RemoteAccount]) -> Self {
        let accounts: Vec<BankAccount> = remote.iter().map(RemoteAccount::to_bank_account).collect();
        let proposals = database.propose_account_links(connection_id, &accounts);
        let with_transactions: std::collections::HashSet<u64> =
            database.transactions.iter().map(|transaction| transaction.account_id).collect();
        let unlinked: Vec<(u64, AccountType, bool)> = database
            .account_groups
            .iter()
            .flat_map(|group| &group.accounts)
            .filter(|account| database.account_link(account.id).is_none())
            .map(|account| (account.id, account.account_type, with_transactions.contains(&account.id)))
            .collect();
        let name_of = |id: u64| database.account(id).map(|account| account.name.clone()).unwrap_or_default();

        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("Accounts"));
        group.set_plain_description(&gettext(
            "Add each account to Kontofux, link it to an account you already have, or leave it out.",
        ));
        let mut rows = Vec::new();
        for (account, proposal) in accounts.iter().zip(&proposals) {
            let (choices, selected) = row_choices(proposal, &link_candidates(account, &unlinked));
            let labels: Vec<String> = choices
                .iter()
                .map(|choice| match choice {
                    Choice::Undecided => gettext("Choose…"),
                    Choice::New => gettext("Add as New Account"),
                    Choice::Skip => gettext("Don’t Add"),
                    // Translators: {} is the name of an existing account.
                    Choice::Existing(id) => gettext("Link to “{}”").replace("{}", &name_of(*id)),
                })
                .collect();
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let row = plain_text::combo_row("");
            iban_text::set_title(&row, &IbanText::detect(&account_title(account)));
            let kind = is_depot(account).then(|| gettext("Securities Account"));
            let details: Vec<Piece> = [
                kind.map(Piece::Text),
                account.iban.clone().map(Piece::Iban),
                account.account_number.clone().filter(|_| account.iban.is_none()).map(Piece::Text),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !details.is_empty() {
                iban_text::set_subtitle(&row, &IbanText::join(details, " · "));
            }
            row.set_model(Some(&gtk::StringList::new(&label_refs)));
            row.set_selected(selected as u32);
            group.add(&row);
            rows.push((row, choices));
        }
        let widget = adw::PreferencesPage::new();
        if accounts.is_empty() {
            let empty = adw::StatusPage::new();
            empty.set_icon_name(Some("folder-symbolic"));
            empty.set_title(&gettext("No Accounts"));
            empty.set_plain_description(&gettext("The bank reported no accounts for this login."));
            let empty_group = adw::PreferencesGroup::new();
            empty_group.add(&empty);
            widget.add(&empty_group);
        } else {
            widget.add(&group);
        }
        Self { widget, accounts, rows }
    }

    fn chosen(&self) -> Vec<Choice> {
        self.rows
            .iter()
            .map(|(row, choices)| choices.get(row.selected() as usize).copied().unwrap_or(Choice::Undecided))
            .collect()
    }

    /// The decisions, `None` while incomplete or contradictory.
    pub(crate) fn decisions(&self, group: &str) -> Option<Vec<(BankAccount, LinkDecision)>> {
        decisions(&self.accounts, &self.chosen(), group)
    }

    /// Calls `f` whenever a choice changed. `f` must not hold the form
    /// strongly (see [`sensitive_while`]).
    pub(crate) fn connect_changed(&self, f: impl Fn() + Clone + 'static) {
        for (row, _) in &self.rows {
            let f = f.clone();
            row.connect_selected_notify(move |_| f());
        }
    }
}

// ---------------------------------------------------------------------------
// The assistant
// ---------------------------------------------------------------------------

/// What the user entered on the login page.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoginData {
    name: String,
    settings: FinTsPinTan,
}

/// The "Add Bank Connection" assistant.
pub(crate) struct Assistant {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: adw::Dialog,
    navigation: adw::NavigationView,
    backend: RefCell<Option<BackendId>>,
    bank_code: RefCell<String>,
    bank: RefCell<Option<BankDirectoryEntry>>,
    /// Pages kept for rewinding the navigation after connecting.
    bank_page: RefCell<Option<adw::NavigationPage>>,
    login_page: RefCell<Option<adw::NavigationPage>>,
    /// The login data and the backend's login created for it (if any).
    login_data: RefCell<Option<LoginData>>,
    created: RefCell<Option<LoginInfo>>,
    /// The login after choosing its TAN method.
    login: RefCell<Option<LoginInfo>>,
    /// "Remember PIN" for the created login, with its PIN once the bank
    /// accepted it.
    pin: RefCell<PinStorage>,
    accounts: RefCell<Vec<RemoteAccount>>,
    busy: Cell<bool>,
    finished: Cell<bool>,
    /// Closed while a request was running: clean up when it ends.
    abandoned: Cell<bool>,
}

/// Opens the assistant on `parent` and returns its dialog. Needs the
/// unlocked database.
pub(crate) fn present(app: &KontofuxApplication, parent: &impl IsA<gtk::Widget>) -> Option<adw::Dialog> {
    if app.session().is_none() {
        return None;
    }
    let navigation = adw::NavigationView::new();
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Add Bank Connection"));
    dialog.set_content_width(520);
    dialog.set_content_height(640);
    dialog.set_child(Some(&navigation));

    let assistant = Rc::new(Assistant {
        app: app.downgrade(),
        dialog: dialog.clone(),
        navigation,
        backend: RefCell::default(),
        bank_code: RefCell::default(),
        bank: RefCell::default(),
        bank_page: RefCell::default(),
        login_page: RefCell::default(),
        login_data: RefCell::default(),
        created: RefCell::default(),
        login: RefCell::default(),
        pin: RefCell::default(),
        accounts: RefCell::default(),
        busy: Cell::new(false),
        finished: Cell::new(false),
        abandoned: Cell::new(false),
    });
    let first = assistant.bank_code_page();
    assistant.navigation.add(&first);
    assistant.bank_page.replace(Some(first));

    let weak = Rc::downgrade(&assistant);
    // The closure keeps the assistant alive as long as the dialog exists.
    let keep = RefCell::new(Some(Rc::clone(&assistant)));
    dialog.connect_closed(move |_| {
        if let Some(assistant) = weak.upgrade() {
            assistant.on_closed();
        }
        keep.borrow_mut().take();
    });
    dialog.present(Some(parent));
    Some(dialog)
}

impl Assistant {
    fn app(&self) -> Option<KontofuxApplication> {
        self.app.upgrade()
    }

    /// Runs one setup request, marking the assistant busy meanwhile. `None`
    /// if the assistant was closed meanwhile (the caller just stops).
    async fn request(self: &Rc<Self>, request: SetupRequest) -> Option<Result<SetupResponse, BankFailure>> {
        let app = self.app()?;
        if self.abandoned.get() {
            self.remove_created_login();
            return None;
        }
        // A step of several requests (see `look_up`) stays busy throughout.
        let was_busy = self.busy.replace(true);
        let creates = matches!(request, SetupRequest::CreateLogin { .. });
        let result = match (&request, pin_login(&request)) {
            // Looked up once per app run.
            (SetupRequest::LookupBank { country, bank_code }, _) => {
                bank_service::lookup_bank(&app, country, bank_code).await.map(SetupResponse::Bank)
            }
            (_, Some(login)) => {
                let keeper = PinKeeper::new(login, self.pin.take());
                // The name the user gave the connection, for the PIN dialog.
                let name = self.login_data.borrow().as_ref().map(|data| data.name.clone());
                let (result, keeper) = bank_service::setup_with_pin(&app, request, keeper, name).await;
                self.pin.replace(keeper.storage().clone());
                result
            }
            (_, None) => bank_service::setup(&app, request).await,
        };
        if creates && result.is_ok() {
            // A PIN accepted for an earlier login is not this one's; the
            // wish to remember stays.
            let mut pin = self.pin.borrow_mut();
            if pin.stored().is_some() {
                *pin = PinStorage::Pending;
            }
        }
        self.busy.set(was_busy);
        if self.abandoned.get() {
            // A login created just before the dialog closed is removed too.
            if let (true, Ok(SetupResponse::Login(login))) = (creates, &result) {
                self.created.replace(Some(login.clone()));
            }
            self.remove_created_login();
            return None;
        }
        Some(result)
    }

    fn on_closed(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        if self.busy.get() {
            self.abandoned.set(true);
            if let Some(app) = self.app() {
                app.bank_service().cancel();
            }
        } else {
            self.remove_created_login();
        }
    }

    /// Removes the login of an unfinished setup: its backend state, kept in
    /// the database (a state left behind by a crash is removed when the
    /// database is opened next, see `kontofux_banking_app::login_states`).
    fn remove_created_login(self: &Rc<Self>) {
        let (Some(login), Some(app), Some(backend)) = (self.created.take(), self.app(), self.backend.borrow().clone())
        else {
            return;
        };
        app.try_mutate(Change::Hidden, |database| {
            let removable = !login_states::is_in_use(database, &backend, &login.backend_ref);
            match removable && database.remove_backend_state(&backend, &login.backend_ref) {
                true => Ok(()),
                false => Err(()),
            }
        });
    }

    // -- Step 1: bank code ---------------------------------------------------

    fn bank_code_page(self: &Rc<Self>) -> adw::NavigationPage {
        let next = action_button(&gettext("_Next"));
        next.set_sensitive(false);
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("Your Bank"));
        group.set_plain_description(&gettext(
            "Enter your bank’s 8-digit bank code (Bankleitzahl), or the IBAN of one of your accounts there. You find both in your online banking or on your bank statements.",
        ));
        let entry = InputProblems::new(&group).entry(&gettext("Bank Code or IBAN"), "", |text| {
            if text.trim().is_empty() {
                return None;
            }
            bank_code_of(text).err().map(bank_input_problem_text)
        });
        entry.set_input_hints(gtk::InputHints::UPPERCASE_CHARS | gtk::InputHints::NO_SPELLCHECK);
        iban_text::connect_entry(&entry, kontofux_app::iban_text::starts_like_iban);
        group.add(&entry);
        let content = adw::PreferencesPage::new();
        content.add(&group);

        let button = next.downgrade();
        entry.connect_changed(move |entry| {
            if let Some(button) = button.upgrade() {
                button.set_sensitive(bank_code_of(&entry.text()).is_ok());
            }
        });
        let weak = Rc::downgrade(self);
        let start = move |entry: &adw::EntryRow, button: &gtk::Button| {
            let (Some(assistant), Ok(code)) = (weak.upgrade(), bank_code_of(&entry.text())) else {
                return;
            };
            if assistant.busy.get() {
                return;
            }
            let button = button.clone();
            glib::spawn_future_local(async move { assistant.look_up(code, &button).await });
        };
        let (entry_for_button, start_for_button) = (entry.downgrade(), start.clone());
        next.connect_clicked(move |button| {
            if let Some(entry) = entry_for_button.upgrade() {
                start_for_button(&entry, button);
            }
        });
        let button = next.downgrade();
        entry.connect_entry_activated(move |entry| {
            if let Some(button) = button.upgrade() {
                start(entry, &button);
            }
        });
        page(&gettext("Add Bank Connection"), &content, Some(&next))
    }

    /// Checks that bank connections can be set up at all, then looks the
    /// bank up. Busy throughout, so a second Enter doesn't start another.
    async fn look_up(self: &Rc<Self>, bank_code: String, button: &gtk::Button) {
        if self.busy.replace(true) {
            return;
        }
        button.set_sensitive(false);
        self.look_up_bank(bank_code).await;
        self.busy.set(false);
        button.set_sensitive(true);
    }

    async fn look_up_bank(self: &Rc<Self>, bank_code: String) {
        let Some(app) = self.app() else {
            return;
        };
        // Up to four quick requests: one progress dialog if they take long.
        let _progress = ProgressScope::dialog(&app);
        // The backend must support FinTS login setup at all.
        let capabilities = bank_service::capabilities(&app).await;
        let supported = match &capabilities {
            Ok(caps) => caps.operations.setup && caps.protocols.contains(&ConnectionProtocol::FinTsPinTan),
            Err(_) => false,
        };
        if !supported {
            let failure = capabilities.err().unwrap_or(BankFailure::Unavailable("no FinTS setup".into()));
            show_failure(&self.dialog, &gettext("Bank Connections Are Not Available"), &failure);
            return;
        }
        self.backend.replace(capabilities.ok().map(|caps| caps.backend));

        let request = SetupRequest::LookupBank { country: "de".into(), bank_code: bank_code.clone() };
        let Some(result) = self.request(request).await else {
            return;
        };
        let bank = match result {
            Ok(SetupResponse::Bank(bank)) => bank,
            Ok(_) => None,
            Err(failure) => {
                // The directory is a convenience; continue without it.
                log::warn!("Bank lookup failed: {failure}");
                None
            }
        };
        self.bank_code.replace(bank_code);
        self.bank.replace(bank);
        let login_page = self.login_data_page();
        self.navigation.push(&login_page);
        self.login_page.replace(Some(login_page));
    }

    // -- Step 2: login data --------------------------------------------------

    fn login_data_page(self: &Rc<Self>) -> adw::NavigationPage {
        let bank = self.bank.borrow().clone();
        let bank_code = self.bank_code.borrow().clone();
        let content = adw::PreferencesPage::new();
        content.add(&bank_group(bank.as_ref(), &bank_code));
        let (login_group, rows) = login_group(bank.as_ref(), &bank_code);
        content.add(&login_group);

        let next = action_button(&gettext("_Connect"));
        let read = rows.reader(bank_code, bank.as_ref().and_then(|b| b.bic.clone()));
        let update = {
            let (next, read) = (next.downgrade(), read.clone());
            move || {
                if let Some(next) = next.upgrade() {
                    next.set_sensitive(read().is_some());
                }
            }
        };
        update();
        for row in rows.all() {
            let update = update.clone();
            row.connect_changed(move |_| update());
        }
        let weak = Rc::downgrade(self);
        next.connect_clicked(move |_| {
            if let (Some(assistant), Some(data)) = (weak.upgrade(), read()) {
                if !assistant.busy.get() {
                    glib::spawn_future_local(async move { assistant.connect(data).await });
                }
            }
        });
        page(&gettext("Login"), &content, Some(&next))
    }

    // -- Step 3: connecting --------------------------------------------------

    async fn connect(self: &Rc<Self>, data: LoginData) {
        let Some(app) = self.app() else {
            return;
        };
        let connecting = Connecting::new();
        self.navigation.push(&connecting.page);

        // No progress dialog on top of this page.
        let progress = {
            let detail = connecting.detail.downgrade();
            Rc::new(ProgressScope::inline(&app, move |text| {
                if let Some(detail) = detail.upgrade() {
                    detail.set_text(text);
                }
            }))
        };
        let weak = Rc::downgrade(&progress);
        connecting.cancel.connect_clicked(move |button| {
            if let Some(progress) = weak.upgrade() {
                button.set_sensitive(false);
                progress.cancel();
            }
        });
        let result = match self.create_and_activate(&data).await {
            None => return,
            Some(Ok(login)) => self.proceed(login).await,
            Some(Err(failure)) => Some(Err((SetupStep::Connect, failure))),
        };
        drop(progress);
        let Some(result) = result else {
            return;
        };
        connecting.page.set_can_pop(true);
        match result {
            Ok(next) => {
                let pages: Vec<adw::NavigationPage> =
                    [self.bank_page.borrow().clone(), self.login_page.borrow().clone()]
                        .into_iter()
                        .flatten()
                        .chain([next])
                        .collect();
                self.navigation.replace(&pages);
            }
            Err((step, failure)) => self.show_connect_failure(&connecting, step, &failure, data),
        }
    }

    /// Turns the connecting page into the failure of `step`, with a way to
    /// try again with `data`.
    fn show_connect_failure(
        self: &Rc<Self>,
        connecting: &Connecting,
        step: SetupStep,
        failure: &BankFailure,
        data: LoginData,
    ) {
        let status = &connecting.status;
        // The Cancel button usually has the focus; it is freed when the
        // connection attempt returns.
        release_focus_within(&connecting.running);
        status.set_child(gtk::Widget::NONE);
        status.set_paintable(gtk::gdk::Paintable::NONE);
        status.set_icon_name(Some("dialog-warning-symbolic"));
        status.set_title(&step.failure_heading());
        status.set_plain_description(&failure.user_message());
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        if let Some(message) = failure.bank_message() {
            content.append(&bank_message_label(message));
        }
        let retry = gtk::Button::with_mnemonic(&gettext("_Try Again"));
        retry.add_css_class("pill");
        retry.add_css_class("suggested-action");
        retry.set_halign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(assistant) = weak.upgrade() {
                assistant.navigation.pop();
                let data = data.clone();
                glib::spawn_future_local(async move { assistant.connect(data).await });
            }
        });
        content.append(&retry);
        status.set_child(Some(&content));
        retry.grab_focus();
    }

    /// Creates the backend's login for `data` (replacing one created for
    /// other data) and activates it with the bank.
    async fn create_and_activate(self: &Rc<Self>, data: &LoginData) -> Option<Result<LoginInfo, BankFailure>> {
        let existing = self.created.borrow().clone();
        let reuse = existing.is_some() && self.login_data.borrow().as_ref() == Some(data);
        let login = if reuse {
            existing.expect("checked above")
        } else {
            // A login created for other data is replaced.
            self.remove_created_login();
            let create = SetupRequest::CreateLogin {
                name: data.name.clone(),
                kind: ConnectionKind::FinTsPinTan(data.settings.clone()),
            };
            match self.request(create).await? {
                Ok(SetupResponse::Login(login)) => {
                    self.created.replace(Some(login.clone()));
                    self.login_data.replace(Some(data.clone()));
                    login
                }
                Ok(_) => return Some(Err(BankFailure::Interrupted("unexpected response".into()))),
                Err(failure) => return Some(Err(failure)),
            }
        };
        let activate = SetupRequest::ActivateLogin { connection: connection_of(&login) };
        Some(match self.request(activate).await? {
            Ok(SetupResponse::Login(login)) => {
                self.created.replace(Some(login.clone()));
                Ok(login)
            }
            Ok(_) => Err(BankFailure::Interrupted("unexpected response".into())),
            Err(failure) => Err(failure),
        })
    }

    // -- Step 4: TAN method and medium ----------------------------------------

    /// The step the login's setup needs next (see [`LoginStatus`]): the
    /// TAN method, its medium, or, once the login is ready, its accounts.
    /// `None` if the assistant was closed meanwhile.
    async fn proceed(
        self: &Rc<Self>,
        login: LoginInfo,
    ) -> Option<Result<adw::NavigationPage, (SetupStep, BankFailure)>> {
        self.created.replace(Some(login.clone()));
        Some(match login.status {
            // No method to choose yet is the bank reporting none: the
            // method page says so.
            LoginStatus::ChooseTanMethod | LoginStatus::Synchronize => Ok(self.tan_method_page(&login)),
            LoginStatus::ChooseTanMedium => {
                let media =
                    tan_media_of(self.request(SetupRequest::ListTanMedia { connection: connection_of(&login) }).await?);
                media
                    .map(|media| self.tan_medium_page(&login, &media))
                    .map_err(|failure| (SetupStep::ListTanMedia, failure))
            }
            LoginStatus::Ready => {
                self.login.replace(Some(login.clone()));
                let refresh = SetupRequest::RefreshAccounts { connection: connection_of(&login) };
                match self.request(refresh).await? {
                    Ok(SetupResponse::Accounts(accounts)) => {
                        self.accounts.replace(accounts);
                        self.accounts_page().ok_or((SetupStep::FetchAccounts, BankFailure::Locked))
                    }
                    Ok(_) => Err((SetupStep::FetchAccounts, BankFailure::Interrupted("unexpected response".into()))),
                    Err(failure) => Err((SetupStep::FetchAccounts, failure)),
                }
            }
        })
    }

    fn tan_method_page(self: &Rc<Self>, login: &LoginInfo) -> adw::NavigationPage {
        let ConnectionKind::FinTsPinTan(settings) = &login.kind;
        let current = settings.tan_method.as_ref().map(|method| method.function);
        let form = Rc::new(TanMethodForm::new(login, current));
        let next = action_button(&gettext("_Next"));
        let update = sensitive_while(&form, &next, |form: &TanMethodForm| form.selection().is_some());
        update();
        form.connect_changed(update);
        let weak = Rc::downgrade(self);
        let page = page(&gettext("TAN Method"), &form.widget, Some(&next));
        if !form.has_methods() {
            // The header's back button leads out of the dead end.
            next.set_visible(false);
        }
        let page_for_click = page.downgrade();
        next.connect_clicked(move |button| {
            let (Some(assistant), Some(page)) = (weak.upgrade(), page_for_click.upgrade()) else {
                return;
            };
            if let Some(method) = form.selection().filter(|_| !assistant.busy.get()) {
                let button = button.clone();
                glib::spawn_future_local(async move { assistant.choose(method, None, &button, &page).await });
            }
        });
        page
    }

    fn tan_medium_page(self: &Rc<Self>, login: &LoginInfo, media: &[TanMediumInfo]) -> adw::NavigationPage {
        let ConnectionKind::FinTsPinTan(settings) = &login.kind;
        let method = settings.tan_method.as_ref().map(|method| method.function);
        let form = Rc::new(TanMediumForm::new(media, settings.tan_medium.as_deref()));
        let next = action_button(&gettext("_Next"));
        let update = sensitive_while(&form, &next, |form: &TanMediumForm| form.selection().is_some());
        update();
        form.connect_changed(update);
        let weak = Rc::downgrade(self);
        let page = page(&gettext("TAN Medium"), &form.widget, Some(&next));
        let page_for_click = page.downgrade();
        next.connect_clicked(move |button| {
            let (Some(assistant), Some(page), Some(method)) = (weak.upgrade(), page_for_click.upgrade(), method) else {
                return;
            };
            if let Some(medium) = form.selection().filter(|_| !assistant.busy.get()) {
                let button = button.clone();
                glib::spawn_future_local(async move { assistant.choose(method, Some(medium), &button, &page).await });
            }
        });
        page
    }

    /// Chooses the TAN `method` (with `medium`, where it needs one), then
    /// goes on with what the login needs next.
    async fn choose(
        self: &Rc<Self>,
        method: u32,
        medium: Option<String>,
        button: &gtk::Button,
        page: &adw::NavigationPage,
    ) {
        let Some(login) = self.created.borrow().clone() else {
            return;
        };
        let Some(app) = self.app() else {
            return;
        };
        button.set_sensitive(false);
        page.set_can_pop(false);
        // The choice and what follows in one progress dialog.
        let progress = ProgressScope::dialog(&app);
        let select = SetupRequest::SelectTanMethod { connection: connection_of(&login), method, medium };
        let result = match self.request(select).await {
            None => return,
            Some(Ok(SetupResponse::Login(login))) => self.proceed(login).await,
            Some(Ok(_)) => Some(Err((SetupStep::SetTanMethod, BankFailure::Interrupted("unexpected response".into())))),
            Some(Err(failure)) => Some(Err((SetupStep::SetTanMethod, failure))),
        };
        drop(progress);
        let Some(result) = result else {
            return;
        };
        button.set_sensitive(true);
        page.set_can_pop(true);
        match result {
            Ok(next) => self.navigation.push(&next),
            Err((step, failure)) => show_failure(&self.dialog, &step.failure_heading(), &failure),
        }
    }

    // -- Step 5: accounts ----------------------------------------------------

    fn connection_name(&self) -> String {
        self.login_data.borrow().as_ref().map(|data| data.name.clone()).unwrap_or_default()
    }

    fn accounts_page(self: &Rc<Self>) -> Option<adw::NavigationPage> {
        let app = self.app()?;
        let form = {
            let session = app.session();
            Rc::new(AccountLinkForm::new(&session.as_ref()?.database, None, &self.accounts.borrow()))
        };
        let next = action_button(&gettext("_Next"));
        let group = self.connection_name();
        let update = {
            let group = group.clone();
            sensitive_while(&form, &next, move |form: &AccountLinkForm| form.decisions(&group).is_some())
        };
        update();
        form.connect_changed(update);
        let weak = Rc::downgrade(self);
        let form_for_click = Rc::clone(&form);
        next.connect_clicked(move |_| {
            if let (Some(assistant), Some(decisions)) = (weak.upgrade(), form_for_click.decisions(&group)) {
                let summary = assistant.summary_page(decisions);
                assistant.navigation.push(&summary);
            }
        });
        Some(page(&gettext("Accounts"), &form.widget, Some(&next)))
    }

    // -- Step 6: summary -----------------------------------------------------

    fn summary_page(self: &Rc<Self>, decisions: Vec<(BankAccount, LinkDecision)>) -> adw::NavigationPage {
        let login = self.login.borrow().clone();
        let content = adw::PreferencesPage::new();
        let connection_group = adw::PreferencesGroup::new();
        connection_group.set_plain_title(&self.connection_name());
        if let Some(login) = &login {
            let ConnectionKind::FinTsPinTan(settings) = &login.kind;
            connection_group.add(&plain_row(&gettext("Bank Code"), Some(&settings.bank_code)));
            connection_group.add(&plain_row(&gettext("FinTS Server Address"), Some(&settings.server_url)));
            connection_group.add(&plain_row(&gettext("Login Name"), Some(&settings.user_id)));
            if let Some(method) = &settings.tan_method {
                let label = tan_method_label(method.function, method.name.as_deref());
                connection_group.add(&plain_row(&gettext("TAN Method"), Some(&label)));
            }
            if let Some(medium) = &settings.tan_medium {
                connection_group.add(&plain_row(&gettext("TAN Medium"), Some(medium)));
            }
        }
        connection_group.add(&plain_row(&gettext("PIN"), Some(&pin_summary(&self.pin.borrow()))));
        content.add(&connection_group);

        let accounts_group = adw::PreferencesGroup::new();
        accounts_group.set_plain_title(&gettext("Accounts"));
        let names = self.app().and_then(|app| {
            let session = app.session();
            let database = &session.as_ref()?.database;
            Some(
                decisions
                    .iter()
                    .map(|(_, d)| match d {
                        LinkDecision::Link(id) => database.account(*id).map(|a| a.name.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        for (index, (account, decision)) in decisions.iter().enumerate() {
            let what = match decision {
                LinkDecision::Create { .. } => gettext("Added as a new account"),
                LinkDecision::Skip => gettext("Not added"),
                LinkDecision::Link(_) => {
                    let name = names.as_ref().and_then(|n| n[index].clone()).unwrap_or_default();
                    // Translators: {} is the name of an existing account.
                    gettext("Linked to “{}”").replace("{}", &name)
                }
            };
            accounts_group.add(&plain_row(&account_title(account), Some(&what)));
        }
        if !decisions.is_empty() {
            content.add(&accounts_group);
        }

        let finish = action_button(&gettext("_Add Connection"));
        let weak = Rc::downgrade(self);
        finish.connect_clicked(move |_| {
            if let Some(assistant) = weak.upgrade() {
                assistant.finish(&decisions);
            }
        });
        page(&gettext("Summary"), &content, Some(&finish))
    }

    /// Stores the connection and its account links (once, however often
    /// the button is activated).
    fn finish(self: &Rc<Self>, decisions: &[(BankAccount, LinkDecision)]) {
        let (Some(app), Some(login), Some(backend)) =
            (self.app(), self.login.borrow().clone(), self.backend.borrow().clone())
        else {
            return;
        };
        if self.finished.replace(true) {
            return;
        }
        let name = self.connection_name();
        let mut kind = login.kind.clone();
        let ConnectionKind::FinTsPinTan(settings) = &mut kind;
        if settings.bic.is_none() {
            settings.bic = self.bank.borrow().as_ref().and_then(|bank| bank.bic.clone());
        }
        let backend_ref = login.backend_ref.clone();
        let pin = self.pin.borrow().clone();
        let result = app.try_mutate(Change::Ledger, |database| {
            let id = database.add_bank_connection(name, kind, backend, Some(backend_ref));
            if let Some(connection) = database.bank_connection_mut(id) {
                connection.pin = pin;
            }
            let linked = database.link_bank_accounts(id, decisions).inspect_err(|_| {
                database.remove_bank_connection(id);
            })?;
            kontofux_banking_app::reference::preset_all(database, id);
            Ok::<_, kontofux_core::LinkError>(linked)
        });
        match result {
            Some(Ok(_)) => {
                self.created.take();
                self.pin.take();
                self.dialog.close();
            }
            Some(Err(error)) => {
                self.finished.set(false);
                log::error!("Could not store the bank connection: {error}");
                alert(&self.dialog, &gettext("Could Not Add the Connection"), &accounts_not_linked_text());
            }
            None => self.finished.set(false),
        }
    }
}

/// The step of the assistant a request belongs to, for naming a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupStep {
    Connect,
    SetTanMethod,
    ListTanMedia,
    FetchAccounts,
}

impl SetupStep {
    fn failure_heading(self) -> String {
        match self {
            SetupStep::Connect => gettext("Could Not Connect"),
            SetupStep::SetTanMethod => gettext("Could Not Set the TAN Method"),
            SetupStep::ListTanMedia => gettext("Could Not List the TAN Media"),
            SetupStep::FetchAccounts => gettext("Could Not Fetch the Accounts"),
        }
    }
}

/// Linking accounts failed in the database (not at the bank).
pub(crate) fn accounts_not_linked_text() -> String {
    gettext("The accounts could not be linked. Nothing was changed.")
}

/// What the summary says will happen with the PIN.
fn pin_summary(pin: &PinStorage) -> String {
    if pin.is_on() {
        gettext("Remembered in the encrypted database")
    } else {
        gettext("Asked for every time")
    }
}

/// The login of a setup step that may ask for its PIN (it contacts the
/// bank), whose PIN prompts offer "Remember PIN".
fn pin_login(request: &SetupRequest) -> Option<String> {
    match request {
        SetupRequest::ActivateLogin { connection }
        | SetupRequest::ListTanMedia { connection }
        | SetupRequest::RefreshAccounts { connection } => connection.backend_ref.clone(),
        _ => None,
    }
}

/// The reference the backend needs for a login.
pub(crate) fn connection_of(login: &LoginInfo) -> ConnectionRef {
    ConnectionRef { kind: login.kind.clone(), backend_ref: Some(login.backend_ref.clone()) }
}

/// The page shown while the assistant connects: what the backend reports,
/// and Cancel.
struct Connecting {
    page: adw::NavigationPage,
    status: adw::StatusPage,
    /// What the backend is doing, as the progress dialog would say it.
    detail: gtk::Label,
    cancel: gtk::Button,
    running: gtk::Box,
}

impl Connecting {
    fn new() -> Self {
        let status = adw::StatusPage::new();
        status.set_title(&gettext("Connecting to Your Bank…"));
        status.set_plain_description(&gettext("Your bank may ask for your PIN and a TAN."));
        status.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&status))));
        let detail = gtk::Label::new(None);
        detail.set_use_markup(false);
        detail.set_wrap(true);
        detail.set_justify(gtk::Justification::Center);
        detail.add_css_class("dim-label");
        let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
        cancel.add_css_class("pill");
        cancel.set_halign(gtk::Align::Center);
        let running = gtk::Box::new(gtk::Orientation::Vertical, 18);
        running.append(&detail);
        running.append(&cancel);
        status.set_child(Some(&running));
        let page = page(&gettext("Connecting"), &status, None);
        page.set_can_pop(false);
        Self { page, status, detail, cancel, running }
    }
}

/// What the assistant knows of the bank: from the directory, or only its
/// code.
fn bank_group(bank: Option<&BankDirectoryEntry>, bank_code: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_plain_title(&gettext("Bank"));
    match bank {
        Some(entry) => {
            let name = entry.name.clone().unwrap_or_else(|| bank_code.to_owned());
            group.add(&plain_row(&name, entry.location.as_deref()));
            group.add(&plain_row(&gettext("Bank Code"), Some(bank_code)));
            if let Some(bic) = &entry.bic {
                group.add(&plain_row(&gettext("BIC"), Some(bic)));
            }
            if entry.server_url.is_none() {
                group.set_plain_description(&gettext(
                    "The bank directory names no FinTS server for this bank. If your bank offers FinTS, enter its server address from its website below.",
                ));
            }
        }
        None => {
            group.set_plain_description(&gettext(
                "This bank code is not in the bank directory. Check it, or enter the bank’s FinTS server address from its website below.",
            ));
            group.add(&plain_row(&gettext("Bank Code"), Some(bank_code)));
        }
    }
    group
}

/// The rows of the login data, checked while the user types.
struct LoginRows {
    name: adw::EntryRow,
    user: adw::EntryRow,
    customer: adw::EntryRow,
    server: adw::EntryRow,
}

/// The login data's group and its rows, prefilled from the directory.
fn login_group(bank: Option<&BankDirectoryEntry>, bank_code: &str) -> (adw::PreferencesGroup, LoginRows) {
    let group = adw::PreferencesGroup::new();
    group.set_plain_title(&gettext("Online Banking Login"));
    group.set_plain_description(&gettext(
        "Use the login name (Anmeldename or Benutzerkennung) of your online banking. Your PIN is asked for when Kontofux connects and is only stored if you choose “Remember PIN”.",
    ));
    let default_name = bank.and_then(|b| b.name.clone()).unwrap_or_else(|| {
        // Translators: default connection name; {} is a bank code.
        gettext("Bank {}").replace("{}", bank_code)
    });
    let problems = InputProblems::new(&group);
    let name = problems.entry(&gettext("Connection Name"), &default_name, |text| {
        text.trim().is_empty().then(|| gettext("Enter a name for the connection."))
    });
    let user = problems.fints_entry(&gettext("Login Name"), "", InputField::LoginName, fints::normalize_login_id);
    let customer = problems.fints_entry(
        &gettext("Customer ID (Optional)"),
        "",
        InputField::CustomerId,
        fints::normalize_optional_login_id,
    );
    let server_url = bank.and_then(|b| b.server_url.clone()).unwrap_or_default();
    let server = problems.fints_entry(
        &gettext("FinTS Server Address"),
        &server_url,
        InputField::ServerAddress,
        fints::normalize_server_url,
    );
    server.set_input_purpose(gtk::InputPurpose::Url);
    let rows = LoginRows { name, user, customer, server };
    for row in rows.all() {
        group.add(row);
    }
    (group, rows)
}

impl LoginRows {
    fn all(&self) -> [&adw::EntryRow; 4] {
        [&self.name, &self.user, &self.customer, &self.server]
    }

    /// Reads the login data while every row holds a valid entry. Holds the
    /// rows weakly: their own handlers call it.
    fn reader(&self, bank_code: String, bic: Option<String>) -> impl Fn() -> Option<LoginData> + Clone + 'static {
        let (name, user, customer, server) =
            (self.name.downgrade(), self.user.downgrade(), self.customer.downgrade(), self.server.downgrade());
        move || {
            let (name, user, customer, server) =
                (name.upgrade()?, user.upgrade()?, customer.upgrade()?, server.upgrade()?);
            let name = name.text().trim().to_owned();
            if name.is_empty() {
                return None;
            }
            Some(LoginData {
                name,
                settings: FinTsPinTan {
                    bank_code: bank_code.clone(),
                    bic: bic.clone(),
                    server_url: fints::normalize_server_url(&server.text()).ok()?,
                    user_id: fints::normalize_login_id(&user.text()).ok()?,
                    customer_id: fints::normalize_optional_login_id(&customer.text()).ok()?,
                    tan_method: None,
                    tan_medium: None,
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_steps_that_contact_the_bank_offer_remember_pin() {
        let login = LoginInfo {
            backend_ref: "7".into(),
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "user".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            tan_methods: vec![],
            status: LoginStatus::Ready,
        };
        let connection = || connection_of(&login);
        for online in [
            SetupRequest::ActivateLogin { connection: connection() },
            SetupRequest::ListTanMedia { connection: connection() },
            SetupRequest::RefreshAccounts { connection: connection() },
        ] {
            assert_eq!(pin_login(&online).as_deref(), Some("7"), "{online:?}");
        }
        let offline = [
            SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() },
            SetupRequest::ReadLogin { connection: connection() },
            SetupRequest::SelectTanMethod { connection: connection(), method: 942, medium: None },
            SetupRequest::CreateLogin { name: "Bank".into(), kind: login.kind.clone() },
        ];
        for request in offline {
            assert_eq!(pin_login(&request), None, "{request:?}");
        }
    }

    #[test]
    fn every_input_problem_has_its_own_sentence() {
        let errors = [
            FinTsInputError::Empty,
            FinTsInputError::BankCodeNotEightDigits,
            FinTsInputError::NotHttps,
            FinTsInputError::MalformedUrl,
            FinTsInputError::TooLong,
            FinTsInputError::InvalidCharacters,
        ];
        let fields = [InputField::LoginName, InputField::CustomerId, InputField::ServerAddress, InputField::TanMedium];
        for field in fields {
            let texts: Vec<String> = errors.iter().map(|error| input_problem_text(*error, field)).collect();
            for (index, text) in texts.iter().enumerate() {
                assert!(text.ends_with('.'), "{field:?}: {text}");
                assert!(!texts[..index].contains(text), "{field:?}: {text}");
            }
        }
        assert!(input_problem_text(FinTsInputError::NotHttps, InputField::ServerAddress).contains("https://"));
    }

    #[test]
    fn a_bank_is_identified_by_its_code_or_a_german_iban() {
        assert_eq!(bank_code_of("120 300 00"), Ok("12030000".into()));
        assert_eq!(bank_code_of("DE02 1203 0000 0000 2020 51"), Ok("12030000".into()));
        assert_eq!(bank_code_of("de02120300000000202051"), Ok("12030000".into()));
        assert_eq!(bank_code_of("1203000"), Err(BankInputError::NotABankCode));
        assert_eq!(bank_code_of("DE02120300000000202052"), Err(BankInputError::Iban(IbanError::Checksum)));
        assert_eq!(bank_code_of("AT611904300234573201"), Err(BankInputError::NotGerman));
        let texts = [
            bank_input_problem_text(BankInputError::NotABankCode),
            bank_input_problem_text(BankInputError::Iban(IbanError::Checksum)),
            bank_input_problem_text(BankInputError::Iban(IbanError::InvalidCharacters)),
            bank_input_problem_text(BankInputError::NotGerman),
        ];
        for (index, text) in texts.iter().enumerate() {
            assert!(!texts[..index].contains(text), "{text}");
        }
    }

    #[test]
    fn the_summary_says_whether_the_pin_is_stored() {
        assert_ne!(pin_summary(&PinStorage::Off), pin_summary(&PinStorage::Pending));
    }

    #[test]
    fn a_failed_step_is_named() {
        assert_eq!(SetupStep::SetTanMethod.failure_heading(), "Could Not Set the TAN Method");
        assert_eq!(SetupStep::FetchAccounts.failure_heading(), "Could Not Fetch the Accounts");
        assert_eq!(SetupStep::ListTanMedia.failure_heading(), "Could Not List the TAN Media");
    }

    fn method(function: u32, name: Option<&str>) -> TanMethodInfo {
        TanMethodInfo { function, name: name.map(Into::into), medium_required: false }
    }

    fn medium(name: &str, active: bool) -> TanMediumInfo {
        TanMediumInfo { name: name.into(), active }
    }

    #[test]
    fn the_current_or_only_active_tan_medium_is_preselected() {
        let media = [medium("Alte Karte", false), medium("Handy", true)];
        assert_eq!(preselected_medium(&media, Some("Alte Karte")), Some("Alte Karte"));
        assert_eq!(preselected_medium(&media, None), Some("Handy"), "the only active one");
        assert_eq!(preselected_medium(&media, Some("Typed")), Some("Handy"));
        let two = [medium("Handy", true), medium("Tablet", true)];
        assert_eq!(preselected_medium(&two, None), None, "the user chooses");
        assert_eq!(preselected_medium(&[], None), None);
    }

    #[test]
    fn media_the_bank_wont_list_leave_the_name_to_the_user() {
        let refused = |kind| Err(BankFailure::Bank(kontofux_banking::BankError::new(kind, "x")));
        assert_eq!(tan_media_of(refused(BankErrorKind::Unsupported)).unwrap(), []);
        assert_eq!(tan_media_of(refused(BankErrorKind::Rejected)).unwrap(), []);
        assert!(tan_media_of(refused(BankErrorKind::BadCredentials)).is_err(), "a refused PIN stops");
        assert!(tan_media_of(refused(BankErrorKind::Cancelled)).is_err());
        let listed = tan_media_of(Ok(SetupResponse::TanMedia(vec![medium("Handy", true)])));
        assert_eq!(listed.unwrap(), [medium("Handy", true)]);
    }

    #[test]
    fn tan_methods_are_named_by_the_bank_or_by_number() {
        assert_eq!(tan_method_title(&method(942, Some("pushTAN 2.0"))), "pushTAN 2.0");
        assert_eq!(tan_method_title(&method(942, Some("  "))), "TAN method 942");
        assert_eq!(tan_method_title(&method(912, None)), "TAN method 912");
    }

    #[test]
    fn the_current_or_only_tan_method_is_preselected() {
        let methods = [method(942, None), method(912, None)];
        assert_eq!(preselected_method(&methods, Some(912)), Some(912));
        assert_eq!(preselected_method(&methods, Some(999)), None);
        assert_eq!(preselected_method(&methods, None), None);
        assert_eq!(preselected_method(&methods[..1], None), Some(942));
    }

    #[test]
    fn choices_follow_the_proposal() {
        let (choices, selected) = row_choices(&LinkProposal::Match(7), &[3, 7]);
        assert_eq!(choices, [Choice::New, Choice::Skip, Choice::Existing(3), Choice::Existing(7)]);
        assert_eq!(choices[selected], Choice::Existing(7));

        let (choices, selected) = row_choices(&LinkProposal::New, &[3]);
        assert_eq!(choices[selected], Choice::New);

        let (choices, selected) = row_choices(&LinkProposal::Ambiguous(vec![3, 7]), &[3, 7]);
        assert_eq!(choices[selected], Choice::Undecided);

        // An already linked account isn't among the unlinked candidates.
        let (choices, selected) = row_choices(&LinkProposal::Linked(9), &[3]);
        assert_eq!(choices.last(), Some(&Choice::Existing(9)));
        assert_eq!(choices[selected], Choice::Existing(9));
    }

    fn account(name: Option<&str>, iban: Option<&str>) -> BankAccount {
        BankAccount { name: name.map(Into::into), iban: iban.map(Into::into), ..BankAccount::default() }
    }

    #[test]
    fn decisions_need_every_account_decided_and_distinct_targets() {
        let accounts = [account(Some("Giro"), None), account(None, Some("DE02120300000000202051"))];
        let decided = decisions(&accounts, &[Choice::New, Choice::Existing(4)], "Bank").unwrap();
        assert_eq!(decided[0].1, LinkDecision::Create { group: "Bank".into(), name: "Giro".into() });
        assert_eq!(decided[1].1, LinkDecision::Link(4));
        assert!(decisions(&accounts, &[Choice::Undecided, Choice::Skip], "Bank").is_none());
        assert!(decisions(&accounts, &[Choice::Existing(4), Choice::Existing(4)], "Bank").is_none());
        assert_eq!(decisions(&[], &[], "Bank"), Some(vec![]));
    }

    #[test]
    fn a_new_securities_account_goes_to_investments() {
        let depot = BankAccount { account_type: Some(AccountType::Depot), ..account(Some("Depot"), None) };
        let decided = decisions(std::slice::from_ref(&depot), &[Choice::New], "Bank").unwrap();
        assert_eq!(decided[0].1, LinkDecision::Create { group: "Investments".into(), name: "Depot".into() });
        assert_eq!(new_account_group(&account(Some("Giro"), None), "Bank"), "Bank");
    }

    #[test]
    fn a_securities_account_links_only_to_one_or_to_an_account_without_transactions() {
        let unlinked = [
            (1, AccountType::Checking, true),
            (2, AccountType::Checking, false),
            (3, AccountType::Depot, false),
            (4, AccountType::Savings, true),
        ];
        let depot = BankAccount { account_type: Some(AccountType::Depot), ..BankAccount::default() };
        let giro = BankAccount { account_type: Some(AccountType::Checking), ..BankAccount::default() };
        let unknown = BankAccount::default();

        assert_eq!(link_candidates(&depot, &unlinked), [2, 3]);
        assert_eq!(link_candidates(&giro, &unlinked), [1, 2, 4], "not to a securities account");
        assert_eq!(link_candidates(&unknown, &unlinked), [1, 2, 4]);
    }

    #[test]
    fn new_accounts_are_named_after_the_bank_account() {
        assert_eq!(account_title(&account(Some("Tagesgeld"), Some("DE1"))), "Tagesgeld");
        assert_eq!(account_title(&account(None, Some("DE1"))), "DE1");
        assert_eq!(account_title(&account(None, None)), "Bank Account");
    }

    /// The rows of the order review, of Payment Orders and of the bank's
    /// questions.
    #[test]
    fn a_row_breaks_words_only_where_it_has_no_room() {
        crate::display_test::with_gtk(|| {
            let reference = "KFX2026121108154711ABCDEFGHIJKLMNOP";
            let values = [
                ("From Account", "Main Account"),
                ("Recipient", "Erika Mustermann"),
                ("IBAN", "DE02120300000000202051"),
                ("IBAN", "MT84MALT011000012345MTLCAST001S"),
                ("BIC", "BYLADEM1001"),
                ("Amount", "1.234.567,89 €"),
                ("End-to-End Reference", reference),
                ("First Execution", "31.12.2026"),
                ("Purpose", "Rechnung 4711 vom 3. Dezember, vielen Dank für die gute Zusammenarbeit"),
            ];
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                for (title, value) in values {
                    for title in [title, crate::display_test::german(title).unwrap_or(title)] {
                        let row = plain_row(title, Some(value));
                        row.add_css_class("property");
                        for room in [328, 420, 600, 900] {
                            let needless = crate::display_test::needless_breaks(&row, room);
                            assert!(needless.is_empty(), "{scale}, {title}, {room}: {needless:?}");
                        }
                    }
                }
            }
        });
    }
}
