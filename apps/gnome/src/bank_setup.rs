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
//
// What the assistant checks, decides and says is `kontofux_app::bank_setup`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{
    BankDirectoryEntry, ConnectionProtocol, LoginInfo, LoginStatus, RemoteAccount, SetupRequest, SetupResponse,
    TanMediumInfo,
};
use kontofux_banking_app::login_states;
use kontofux_core::fints::{self, FinTsInputError};
use kontofux_core::{
    AccountType, BackendId, BankAccount, ConnectionKind, Database, FinTsPinTan, LinkDecision, PinStorage, SwitchStart,
};

use crate::application::KontofuxApplication;
use crate::iban_text;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::widgets::{alert, close_alert, mark_invalid, release_focus_within};
use kontofux_app::bank_service::ProgressScope;
use kontofux_app::bank_service::{BankFailure, Counterpart};
use kontofux_app::bank_setup::{
    account_title, accounts_not_linked_text, bank_code_of, bank_input_problem_text, connection_of, decisions,
    input_problem_text, is_depot, link_candidates, pin_login, pin_summary, preselected_medium, preselected_method,
    row_choices, tan_media_of, tan_method_label, tan_method_title, Choice, InputField, SetupStep,
};
use kontofux_app::change::Change;
use kontofux_app::iban_text::{IbanText, Piece};
use kontofux_app::source_switch::{self, NewConnection, SwitchQuestion};

mod plugin;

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
    show_failure_for(parent, heading, failure, Counterpart::Bank);
}

/// The same for an operation of a connection to `counterpart`.
pub(crate) fn show_failure_for(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    failure: &BankFailure,
    counterpart: Counterpart,
) {
    let dialog = close_alert(heading, &failure.user_message_for(counterpart));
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

// ---------------------------------------------------------------------------
// Account linking
// ---------------------------------------------------------------------------

/// Choosing what to do with each account the bank reported. An account
/// another connection keeps up to date gets a group of its own that asks
/// which should keep it up to date (`kontofux_app::source_switch`).
pub(crate) struct AccountLinkForm {
    pub(crate) widget: adw::PreferencesPage,
    accounts: Vec<BankAccount>,
    rows: Vec<(adw::ComboRow, Vec<Choice>)>,
    /// How a switch of each account that may switch starts.
    starts: HashMap<u64, SwitchStart>,
}

impl AccountLinkForm {
    /// `connection_id` is the stored connection, `None` during setup;
    /// `source` its name.
    pub(crate) fn new(database: &Database, connection_id: Option<u64>, remote: &[RemoteAccount], source: &str) -> Self {
        let today = kontofux_app::dates::today();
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

        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("Accounts"));
        group.set_plain_description(&gettext(
            "Add each account to Kontofux, link it to an account you already have, or leave it out.",
        ));
        let mut in_group = 0;
        let mut conflicts = Vec::new();
        let mut rows = Vec::new();
        let mut starts = HashMap::new();
        for (account, proposal) in accounts.iter().zip(&proposals) {
            let switchable = source_switch::switchable(database, connection_id, account, proposal);
            for id in &switchable {
                starts.insert(*id, database.default_switch_start(*id, today));
            }
            let (choices, selected) = row_choices(proposal, &link_candidates(account, &unlinked), &switchable);
            let labels: Vec<String> =
                choices.iter().map(|choice| source_switch::choice_label(database, *choice, source)).collect();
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
            let refusals = source_switch::refusals(database, connection_id, account, proposal);
            match source_switch::conflict_texts(database, proposal, source, &refusals) {
                Some(texts) => {
                    let conflict = adw::PreferencesGroup::new();
                    conflict.set_plain_title(&texts.title);
                    conflict.set_plain_description(&texts.description);
                    conflict.add(&row);
                    conflicts.push(conflict);
                }
                None => {
                    group.add(&row);
                    in_group += 1;
                }
            }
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
            if in_group > 0 {
                widget.add(&group);
            }
            for conflict in &conflicts {
                widget.add(conflict);
            }
        }
        Self { widget, accounts, rows, starts }
    }

    fn chosen(&self) -> Vec<Choice> {
        self.rows
            .iter()
            .map(|(row, choices)| choices.get(row.selected() as usize).copied().unwrap_or(Choice::Undecided))
            .collect()
    }

    /// The decisions, `None` while incomplete or contradictory.
    pub(crate) fn decisions(&self, group: &str) -> Option<Vec<(BankAccount, LinkDecision)>> {
        let start = |id: u64| self.starts.get(&id).copied().unwrap_or(SwitchStart::Continue);
        decisions(&self.accounts, &self.chosen(), group, start)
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

/// Asks before each switch among `decisions` to the connection named
/// `source` of `kind` what the account loses, and for an account whose
/// source never fetched anything the first day to add bookings for. The
/// decisions with those days; `None` if the user cancelled one.
pub(crate) async fn confirm_switches(
    parent: &impl IsA<gtk::Widget>,
    app: &KontofuxApplication,
    mut decisions: Vec<(BankAccount, LinkDecision)>,
    source: &str,
    kind: &ConnectionKind,
) -> Option<Vec<(BankAccount, LinkDecision)>> {
    for (_, decision) in &mut decisions {
        let LinkDecision::Switch { account, start } = decision else {
            continue;
        };
        let question = app.with_database(|database| SwitchQuestion::of(database, *account, source, kind, *start))??;
        let dialog = adw::AlertDialog::new(Some(&question.heading), Some(&question.body));
        let calendar = question.first_day.map(|day| {
            let calendar = gtk::Calendar::new();
            if let Some(date) = crate::dates::to_glib(day) {
                calendar.select_day(&date);
            }
            calendar.update_property(&[gtk::accessible::Property::Label(&source_switch::first_day_label())]);
            calendar
        });
        dialog.set_extra_child(calendar.as_ref());
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("switch", &question.confirm);
        dialog.set_response_appearance("switch", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(parent).await != "switch" {
            return None;
        }
        let picked = calendar.and_then(|calendar| crate::dates::from_glib(&calendar.date()));
        *start = question.start(picked);
    }
    Some(decisions)
}

/// Offers to undo the switch `linked` made, on the main window.
pub(crate) fn offer_undo(
    app: &KontofuxApplication,
    linked: &source_switch::Linked,
    decisions: &[(BankAccount, LinkDecision)],
) {
    let Some(token) = linked.undo else {
        return;
    };
    let switched = decisions.iter().filter(|(_, decision)| matches!(decision, LinkDecision::Switch { .. })).count();
    if let Some(window) = app.active_window().and_downcast::<crate::KontofuxWindow>() {
        window.show_undo_toast(&source_switch::switched_text(switched), token);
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
    /// The choice between FinTS and the plugins, if offered.
    choice_page: RefCell<Option<adw::NavigationPage>>,
    /// The connection being set up through a plugin, if it is one.
    plugin: RefCell<Option<plugin::PluginSetup>>,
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
    /// The question before a switch is open (see `confirm_switches`).
    confirming: Cell<bool>,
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
        choice_page: RefCell::default(),
        plugin: RefCell::default(),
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
        confirming: Cell::new(false),
        finished: Cell::new(false),
        abandoned: Cell::new(false),
    });
    if plugin::offers_plugins(app) {
        // FinTS or one of the plugins (listed once their bundles are read).
        let choice = assistant.choice_page();
        assistant.navigation.add(&choice);
        assistant.choice_page.replace(Some(choice));
    } else {
        let first = assistant.bank_code_page();
        assistant.navigation.add(&first);
        assistant.bank_page.replace(Some(first));
    }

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
        // A plugin's secret in memory goes once its approval changed.
        self.keep_plugin_secret(&app);
        let result = match (&request, pin_login(&request)) {
            // Looked up once per app run.
            (SetupRequest::LookupBank { country, bank_code }, _) => {
                app.bank_service().lookup_bank(country.clone(), bank_code.clone()).await.map(SetupResponse::Bank)
            }
            (_, Some(_)) => {
                // The name the user gave the connection, for the PIN dialog.
                let name = Some(self.connection_name()).filter(|name| !name.is_empty());
                let (result, storage) = app.bank_service().setup_with_pin(request, self.pin.take(), name).await;
                self.pin.replace(storage);
                result
            }
            (_, None) => app.bank_service().setup(request).await,
        };
        if creates && result.is_ok() && self.plugin.borrow().is_none() {
            // A PIN accepted for an earlier login is not this one's; the
            // wish to remember stays. (A plugin's credentials were entered
            // for exactly this login.)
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
        app.core().try_mutate(Change::Hidden, |database| {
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
        let _progress = ProgressScope::dialog(app.bank_service());
        // The backend must support FinTS login setup at all.
        let capabilities = app.bank_service().capabilities().await;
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
            let status = move |text: String| {
                if let Some(detail) = detail.upgrade() {
                    detail.set_text(&text);
                }
            };
            Rc::new(ProgressScope::inline(app.bank_service(), Rc::new(status)))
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
                let pages: Vec<adw::NavigationPage> = [
                    self.choice_page.borrow().clone(),
                    self.bank_page.borrow().clone(),
                    self.login_page.borrow().clone(),
                ]
                .into_iter()
                .flatten()
                .chain([next])
                .collect();
                self.navigation.replace(&pages);
            }
            Err((step, failure)) => self.show_connect_failure(&connecting, step, &failure, move |assistant| {
                let data = data.clone();
                glib::spawn_future_local(async move { assistant.connect(data).await });
            }),
        }
    }

    /// Turns the connecting page into the failure of `step`, with a way to
    /// try again (`retry`, after the page is gone).
    fn show_connect_failure(
        self: &Rc<Self>,
        connecting: &Connecting,
        step: SetupStep,
        failure: &BankFailure,
        retry: impl Fn(Rc<Self>) + 'static,
    ) {
        let status = &connecting.status;
        // The Cancel button usually has the focus; it is freed when the
        // connection attempt returns.
        release_focus_within(&connecting.running);
        status.set_child(gtk::Widget::NONE);
        status.set_paintable(gtk::gdk::Paintable::NONE);
        status.set_icon_name(Some("dialog-warning-symbolic"));
        status.set_title(&step.failure_heading());
        let counterpart = if self.plugin.borrow().is_some() { Counterpart::Provider } else { Counterpart::Bank };
        status.set_plain_description(&failure.user_message_for(counterpart));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        if let Some(message) = failure.bank_message() {
            content.append(&bank_message_label(message));
        }
        let retry_button = gtk::Button::with_mnemonic(&gettext("_Try Again"));
        retry_button.add_css_class("pill");
        retry_button.add_css_class("suggested-action");
        retry_button.set_halign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        let try_again = retry;
        retry_button.connect_clicked(move |_| {
            if let Some(assistant) = weak.upgrade() {
                assistant.navigation.pop();
                try_again(assistant);
            }
        });
        content.append(&retry_button);
        status.set_child(Some(&content));
        retry_button.grab_focus();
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
                login: None,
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
        let current = login.kind.fints().and_then(|settings| settings.tan_method.as_ref()).map(|m| m.function);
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
        let settings = login.kind.fints();
        let method = settings.and_then(|settings| settings.tan_method.as_ref()).map(|method| method.function);
        let form = Rc::new(TanMediumForm::new(media, settings.and_then(|settings| settings.tan_medium.as_deref())));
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
        let progress = ProgressScope::dialog(app.bank_service());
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
        if let Some(setup) = self.plugin.borrow().as_ref() {
            return setup.name.clone();
        }
        self.login_data.borrow().as_ref().map(|data| data.name.clone()).unwrap_or_default()
    }

    fn accounts_page(self: &Rc<Self>) -> Option<adw::NavigationPage> {
        let app = self.app()?;
        let form = {
            let session = app.session();
            Rc::new(AccountLinkForm::new(
                &session.as_ref()?.database,
                None,
                &self.accounts.borrow(),
                &self.connection_name(),
            ))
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
        if let Some(settings) = login.as_ref().and_then(|login| login.kind.fints()) {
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
        match self.plugin.borrow().as_ref() {
            Some(setup) => setup.add_summary_rows(&connection_group, &self.pin.borrow()),
            None => connection_group.add(&plain_row(&gettext("PIN"), Some(&pin_summary(&self.pin.borrow())))),
        }
        content.add(&connection_group);

        let accounts_group = adw::PreferencesGroup::new();
        accounts_group.set_plain_title(&gettext("Accounts"));
        let texts = self.app().and_then(|app| {
            app.with_database(|database| {
                decisions
                    .iter()
                    .map(|(_, decision)| source_switch::summary_text(database, decision))
                    .collect::<Vec<_>>()
            })
        });
        for (index, (account, _)) in decisions.iter().enumerate() {
            let what = texts.as_ref().and_then(|texts| texts.get(index)).cloned();
            accounts_group.add(&plain_row(&account_title(account), what.as_deref()));
        }
        if !decisions.is_empty() {
            content.add(&accounts_group);
        }

        let finish = action_button(&gettext("_Add Connection"));
        let weak = Rc::downgrade(self);
        finish.connect_clicked(move |_| {
            let Some(assistant) = weak.upgrade() else {
                return;
            };
            if assistant.confirming.replace(true) {
                return;
            }
            let decisions = decisions.clone();
            glib::spawn_future_local(async move {
                let confirmed = assistant.confirm_switches(decisions).await;
                assistant.confirming.set(false);
                if let Some(decisions) = confirmed {
                    assistant.finish(&decisions);
                }
            });
        });
        page(&gettext("Summary"), &content, Some(&finish))
    }

    /// Asks before the switches among `decisions` (see
    /// [`confirm_switches`]).
    async fn confirm_switches(
        self: &Rc<Self>,
        decisions: Vec<(BankAccount, LinkDecision)>,
    ) -> Option<Vec<(BankAccount, LinkDecision)>> {
        let app = self.app()?;
        let kind = self.login.borrow().as_ref()?.kind.clone();
        confirm_switches(&self.dialog, &app, decisions, &self.connection_name(), &kind).await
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
        if let Some(settings) = kind.fints_mut().filter(|settings| settings.bic.is_none()) {
            settings.bic = self.bank.borrow().as_ref().and_then(|bank| bank.bic.clone());
        }
        let backend_ref = login.backend_ref.clone();
        self.keep_plugin_secret(&app);
        let pin = self.pin.borrow().clone();
        let credentials = self.plugin.borrow().as_ref().map(|setup| setup.credentials);
        if let Some(credentials) = credentials {
            let finishable = app.core().with_database(|database| {
                kontofux_app::plugin_setup::may_finish(database, &kind, &backend_ref, credentials)
            });
            if finishable != Some(true) {
                self.finished.set(false);
                alert(&self.dialog, &gettext("Could Not Add the Connection"), &plugin::changed_text());
                return;
            }
        }
        let connection = NewConnection { name, kind, backend, backend_ref, pin };
        match source_switch::add_connection(app.core(), connection, decisions) {
            Some(Ok((_, linked))) => {
                self.created.take();
                self.pin.take();
                self.dialog.close();
                offer_undo(&app, &linked, decisions);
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
        Self::with_texts(&gettext("Connecting to Your Bank…"), &gettext("Your bank may ask for your PIN and a TAN."))
    }

    fn with_texts(title: &str, description: &str) -> Self {
        let status = adw::StatusPage::new();
        status.set_title(title);
        status.set_plain_description(description);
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
