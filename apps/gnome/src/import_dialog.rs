/* import_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Import Transactions from File": one dialog for every file format.
//
// 1. Choose a file. It is read on a worker thread (at most
//    `MAX_IMPORT_FILE_LEN`), then by the bank helper process (the file is
//    untrusted, so it is never parsed in the app), in the format it
//    recognises from the content; only if it can't does the user choose
//    the format and the helper reads it again as that, see
//    `kontofux_banking_app::import`. "Reading…" can be cancelled (its
//    answer is then dropped). A QIF file whose dates leave the order of day
//    and month open is read again in the order the user chooses.
// 2. A table file (CSV) goes to the "Columns" page first
//    (`crate::import_columns`): how it was recognised, the user's changes,
//    a live preview; then every row is mapped on a worker into one
//    statement. A saved profile of the user is chosen again for its file.
// 3. Per account the file's statements name (several statements of one
//    account, e.g. one per day, take one choice), the account they go to:
//    preselected only when exactly one account matches (IBAN, else bank
//    code + account number; for a table without an IBAN the account its
//    profile's last file went into), else "Create New Account" where the
//    file names an account; several matches, or none named, are left to the
//    user — never guessed. A new account's name, type and group are
//    prefilled and can be changed; the bank's name, looked up offline by its
//    bank code, arrives later and fills in only what the user hasn't typed.
//    A file whose amounts name no currency (QIF, a table without a currency
//    column) is read again in the chosen account's currency.
// 4. A preview per account (every statement going into it together, as the
//    import pairs them) counts new entries, those already there and
//    possible duplicates of other sources' bookings, computed on a worker
//    thread from a snapshot of the account; the possible duplicates are
//    reviewed on a page of their own (`crate::import_duplicates`).
// 5. Import: the same merge as a bank sync, the new accounts and their
//    groups and a profile to save included, as one change with one backup
//    (`App::import_statements`), then a summary toast that offers to undo
//    it. Nothing is created before.
//
// The rules and texts of these steps are `kontofux_app::import_dialog` and
// `kontofux_app::import_table`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_banking::{FileFormat, ReadHints};
use kontofux_banking_app::import as file_import;
use kontofux_core::{
    AccountType, Currency, Database, ImportAccountMatch, ImportFormat, ImportRecord, ParsedStatement,
    PossibleDuplicate, Settings,
};

use crate::application::KontofuxApplication;
use crate::bank_setup::{action_button, page};
use crate::import_columns::{ColumnsCallbacks, ColumnsPage};
use crate::import_profiles::ProfilesPage;
use crate::item_list::fill;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::mark_invalid;
use crate::KontofuxWindow;
use kontofux_app::account_dialog::ACCOUNT_TYPES;
use kontofux_app::amount_entry::parse_amount_text;
use kontofux_app::dates::{self};
use kontofux_app::import_dialog::{
    apply_import, choice_at, choice_position, currency_hint, date_order_choices, date_order_text, draft_problem_text,
    duplicate_pairs, duplicates_text, format_name, group_description, group_statements, hint, hint_text,
    import_accounts, initial_choice, offered_match, preview_text, preview_with_choices, read_limited, read_outcome,
    rereading_text, result_text, statement_title, table_choice, Choice, CurrencyReading, DuplicateChoices,
    DuplicatePair, FileAccount, ImportPlan, NewAccountDraft, ProfileSave, ReadOutcome, ReadToken, StatementPages,
    Target,
};
use kontofux_app::import_history::import_format_name;
use kontofux_app::import_table::{unreadable_text, TableImport};

fn combo_items(accounts: &[(u64, String)]) -> gtk::StringList {
    let items = gtk::StringList::new(&[&gettext("Do Not Import"), &gettext("Create New Account")]);
    for (_, label) in accounts {
        items.append(label);
    }
    items
}

/// The types a new account may have: any that holds transactions.
fn new_account_types() -> Vec<AccountType> {
    ACCOUNT_TYPES.iter().map(|(account_type, _)| *account_type).filter(|t| *t != AccountType::Depot).collect()
}

/// Opens the import dialog.
pub(crate) fn present(window: &KontofuxWindow) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    if app.session().is_none() {
        return;
    }
    let import = Rc::new(Import::new(&app, window));
    import.connect();
    crate::widgets::keep_until_closed(&import.dialog, Rc::clone(&import));
    import.dialog.present(Some(window));
}

/// The controls of one account's statements on the mapping page.
struct StatementRows {
    /// Which existing accounts match.
    found: ImportAccountMatch,
    combo: adw::ComboRow,
    new_account: NewAccountRows,
    preview: adw::ActionRow,
    /// Opens the review of the possible duplicates of the account chosen.
    duplicates: adw::ActionRow,
}

/// Where the file came from and how it was read, to read it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A structured file that names its currency (camt, MT94x, OFX).
    Statements,
    /// A QIF file: its amounts are in the currency it was read with.
    Qif,
    /// A table file, mapped on the "Columns" page.
    Table,
}

/// What a preview of the statements going into one account found.
struct AccountPreview {
    found: Vec<PossibleDuplicate>,
    pairs: Vec<DuplicatePair>,
}

/// The fields of a new account, shown while "Create New Account" is chosen.
struct NewAccountRows {
    details: FileAccount,
    name: adw::EntryRow,
    account_type: adw::ComboRow,
    /// The existing groups, then "New Group…".
    group: adw::ComboRow,
    new_group: adw::EntryRow,
    taken_over: adw::ActionRow,
    /// Why to give a balance, where the file has none.
    no_balance: adw::ActionRow,
    balance: adw::EntryRow,
    /// The new account's currency, where the file names none (QIF, a table
    /// without a currency column): its amounts are read in it.
    currency: adw::EntryRow,
    chooses_currency: bool,
    /// The user typed a name, or a group's: the bank's name, arriving later,
    /// doesn't overwrite it.
    name_typed: Rc<Cell<bool>>,
    group_chosen: Rc<Cell<bool>>,
    /// The fields are being filled in by the dialog, not by the user.
    filling: Rc<Cell<bool>>,
    /// The bank was looked up (or is being).
    looked_up: Cell<bool>,
}

impl NewAccountRows {
    fn rows(&self) -> [gtk::Widget; 8] {
        [
            self.name.clone().upcast(),
            self.currency.clone().upcast(),
            self.account_type.clone().upcast(),
            self.group.clone().upcast(),
            self.new_group.clone().upcast(),
            self.taken_over.clone().upcast(),
            self.no_balance.clone().upcast(),
            self.balance.clone().upcast(),
        ]
    }

    fn show(&self, shown: bool) {
        for row in self.rows() {
            row.set_visible(shown);
        }
        if shown {
            self.currency.set_visible(self.chooses_currency);
            self.new_group.set_visible(self.group.selected() as usize == self.groups().len());
            self.no_balance.set_visible(!self.details.has_balance);
            self.balance.set_visible(!self.details.has_balance);
        }
    }

    /// The names of the existing groups, as `group` lists them.
    fn groups(&self) -> Vec<String> {
        let model = self.group.model().and_downcast::<gtk::StringList>();
        let count = model.as_ref().map_or(0, |model| model.n_items().saturating_sub(1));
        (0..count).filter_map(|i| model.as_ref().and_then(|m| m.string(i)).map(String::from)).collect()
    }

    /// Fills the fields with `draft`, except what the user typed.
    fn fill(&self, draft: &NewAccountDraft) {
        self.filling.set(true);
        if !self.name_typed.get() {
            self.name.set_text(&draft.name);
        }
        if !self.group_chosen.get() {
            let groups = self.groups();
            match groups.iter().position(|group| *group == draft.group) {
                Some(index) => self.group.set_selected(index as u32),
                None => {
                    self.group.set_selected(groups.len() as u32);
                    self.new_group.set_text(&draft.group);
                }
            }
        }
        self.filling.set(false);
        self.show(self.name.get_visible());
    }

    /// The currency chosen for the new account: the file's own where it
    /// names one; `None` while the code typed is none.
    fn currency(&self) -> Option<Currency> {
        match self.chooses_currency {
            true => kontofux_app::amount_entry::parse_currency(&self.currency.text()),
            false => Some(self.details.currency()),
        }
    }

    /// The new account as filled in; marks what is missing or wrong.
    fn draft(&self, format: kontofux_core::NumberFormat) -> Option<NewAccountDraft> {
        let currency = self.currency();
        mark_invalid(&self.currency, currency.is_none());
        let currency = currency?;
        let details = FileAccount { currency: Some(currency), ..self.details.clone() };
        let groups = self.groups();
        let selected = self.group.selected() as usize;
        let group = groups.get(selected).cloned().unwrap_or_else(|| self.new_group.text().trim().to_owned());
        let account_type = new_account_types().get(self.account_type.selected() as usize).copied();
        let text = self.balance.text();
        let balance =
            (!self.details.has_balance && !text.trim().is_empty()).then(|| parse_amount_text(format, &text, currency));
        let draft = NewAccountDraft {
            name: self.name.text().trim().to_owned(),
            account_type: account_type.unwrap_or(AccountType::Checking),
            group,
            balance: balance.and_then(Result::ok),
            details,
        };
        let problem = draft.problem();
        mark_invalid(&self.name, problem == Some(kontofux_app::import_dialog::DraftProblem::NoName));
        mark_invalid(&self.new_group, problem == Some(kontofux_app::import_dialog::DraftProblem::NoGroup));
        let wrong_balance = balance.is_some_and(|balance| balance.is_err());
        mark_invalid(&self.balance, wrong_balance);
        self.name.set_tooltip_text(problem.map(draft_problem_text).as_deref());
        (problem.is_none() && !wrong_balance).then_some(draft)
    }
}

struct Import {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    navigation: adw::NavigationView,
    choose: gtk::Button,
    profiles_button: gtk::Button,
    cancel: gtk::Button,
    spinner: adw::Spinner,
    error: gtk::Label,
    /// Accounts offered, `(id, "Name (Group)")`.
    accounts: Vec<(u64, String)>,
    /// The groups a new account can go into.
    account_groups: Vec<String>,
    number_format: kontofux_core::NumberFormat,
    settings: Settings,
    import_button: RefCell<Option<gtk::Button>>,
    /// The chosen file's name, for the record of the import.
    file_name: RefCell<String>,
    /// The file's content, to read it again with other hints.
    data: RefCell<Option<Rc<Vec<u8>>>>,
    /// What the file was last read with.
    hints: Cell<ReadHints>,
    /// Increased when a reading starts or is cancelled: an answer to an
    /// earlier one is dropped.
    reading: Cell<u64>,
    /// Detection's better hints were tried (only once per file).
    reread_tried: Cell<bool>,
    source: Cell<Source>,
    /// What the import of the file read is recorded as.
    record: RefCell<Option<ImportRecord>>,
    statements: RefCell<Vec<ParsedStatement>>,
    /// Indices into `statements`, one group per account (see
    /// [`group_statements`]); `rows` has one entry per group.
    groups: RefCell<Vec<Vec<usize>>>,
    rows: RefCell<Vec<StatementRows>>,
    /// A table file's mapping, to map it again in an account's currency.
    table: RefCell<Option<TableImport>>,
    /// What the import does with the user's import profiles.
    profile_save: RefCell<Option<ProfileSave>>,
    /// Rows of a table file that can't be read.
    unreadable: Cell<usize>,
    /// A table's rows are being mapped after "Continue": another click does
    /// nothing.
    mapping: Cell<bool>,
    /// Which file of the dialog is shown (counted), so that an answer to a
    /// reading of an earlier one is dropped.
    files: Cell<u64>,
    /// Numbers the Statements pages, so a reading for one left is dropped.
    pages: RefCell<StatementPages>,
    /// The currency the statements shown are read in, and a reading in
    /// another one under way (Import waits for it).
    currency: RefCell<Option<CurrencyReading>>,
    /// The review of possible duplicates shown: its account and its list.
    review: RefCell<Option<(u64, gio::ListStore)>>,
    columns: RefCell<Option<Rc<ColumnsPage>>>,
    profiles: RefCell<Option<Rc<ProfilesPage>>>,
    /// The last preview of each existing account chosen.
    previews: RefCell<HashMap<u64, AccountPreview>>,
    choices: Rc<RefCell<DuplicateChoices>>,
    /// Increased on every change of the choices, so a late preview result
    /// for earlier ones is dropped.
    generation: Rc<Cell<u64>>,
    /// Previews of existing accounts not done yet: Import waits for them.
    pending: Cell<usize>,
    /// Increased on every switch of the review of possible duplicates.
    toggles: Cell<u64>,
}

impl Import {
    fn new(app: &KontofuxApplication, window: &KontofuxWindow) -> Self {
        let (accounts, account_groups) = app
            .with_database(|db| (import_accounts(db), db.account_groups.iter().map(|g| g.name.clone()).collect()))
            .unwrap_or_default();

        let choose = gtk::Button::with_mnemonic(&gettext("_Choose File…"));
        choose.add_css_class("pill");
        choose.add_css_class("suggested-action");
        choose.set_halign(gtk::Align::Center);
        let profiles_button = gtk::Button::with_mnemonic(&gettext("Import _Profiles"));
        profiles_button.add_css_class("pill");
        profiles_button.set_halign(gtk::Align::Center);
        let spinner = adw::Spinner::new();
        spinner.set_visible(false);
        let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
        cancel.set_halign(gtk::Align::Center);
        cancel.set_visible(false);
        let error = gtk::Label::new(None);
        error.set_wrap(true);
        error.set_use_markup(false);
        error.add_css_class("error");
        error.set_visible(false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&choose);
        content.append(&profiles_button);
        content.append(&spinner);
        content.append(&cancel);
        content.append(&error);
        let status = adw::StatusPage::builder()
            .icon_name("document-open-symbolic")
            .title(gettext("Import Transactions from File"))
            .child(&content)
            .build();
        status.set_plain_description(&gettext(
            "Choose a file from your bank: CSV, CAMT (XML), MT940, MT942, OFX or QIF. Entries already in Kontofux are skipped.",
        ));
        let navigation = adw::NavigationView::new();
        navigation.add(&page(&gettext("Import"), &status, None));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&navigation));
        let dialog = adw::Dialog::builder()
            .title(gettext("Import Transactions from File"))
            .content_width(560)
            .content_height(640)
            .child(&toasts)
            .build();

        Self {
            app: app.downgrade(),
            window: window.downgrade(),
            dialog,
            toasts,
            navigation,
            choose,
            profiles_button,
            cancel,
            spinner,
            error,
            accounts,
            account_groups,
            number_format: app.settings().number_format(),
            settings: app.settings(),
            import_button: RefCell::default(),
            file_name: RefCell::default(),
            data: RefCell::default(),
            hints: Cell::default(),
            reading: Cell::new(0),
            reread_tried: Cell::new(false),
            source: Cell::new(Source::Statements),
            record: RefCell::default(),
            statements: RefCell::default(),
            groups: RefCell::default(),
            rows: RefCell::default(),
            table: RefCell::default(),
            profile_save: RefCell::default(),
            unreadable: Cell::new(0),
            mapping: Cell::new(false),
            files: Cell::new(0),
            pages: RefCell::default(),
            currency: RefCell::default(),
            review: RefCell::default(),
            columns: RefCell::default(),
            profiles: RefCell::default(),
            previews: RefCell::default(),
            choices: Rc::default(),
            generation: Rc::default(),
            pending: Cell::new(0),
            toggles: Cell::new(0),
        }
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.choose.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                glib::spawn_future_local(async move { import.choose_file().await });
            }
        });
        let weak = Rc::downgrade(self);
        self.profiles_button.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                import.show_profiles();
            }
        });
        let weak = Rc::downgrade(self);
        self.cancel.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                // The helper's answer, when it comes, is dropped.
                import.reading.set(import.reading.get() + 1);
                import.set_busy(false);
            }
        });
    }

    fn set_busy(&self, busy: bool) {
        self.choose.set_sensitive(!busy);
        self.profiles_button.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        self.cancel.set_visible(busy);
        if busy {
            self.error.set_visible(false);
        }
    }

    fn show_error(&self, message: &str) {
        self.set_busy(false);
        self.error.set_label(message);
        self.error.set_visible(true);
    }

    fn show_profiles(self: &Rc<Self>) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else { return };
        let profiles = ProfilesPage::new(&app, &window, &self.toasts);
        self.navigation.push(&profiles.page);
        self.profiles.replace(Some(profiles));
    }

    async fn choose_file(self: Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("Bank Statement Files")));
        let patterns = ["csv", "tsv", "txt", "xml", "sta", "mt940", "940", "942", "ofx", "qfx", "qif", "zip"];
        for pattern in patterns {
            filter.add_pattern(&format!("*.{pattern}"));
            filter.add_pattern(&format!("*.{}", pattern.to_uppercase()));
        }
        let all = gtk::FileFilter::new();
        all.set_name(Some(&gettext("All Files")));
        all.add_pattern("*");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        filters.append(&all);
        let file_dialog = gtk::FileDialog::builder()
            .title(gettext("Choose Statement File"))
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let parent = self.dialog.root().and_downcast::<gtk::Window>();
        let Ok(file) = file_dialog.open_future(parent.as_ref()).await else {
            return;
        };
        let Some(path) = file.path() else {
            self.show_error(&gettext("Only local files can be imported."));
            return;
        };
        *self.file_name.borrow_mut() =
            path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        self.set_busy(true);
        let data = gio::spawn_blocking(move || read_limited(&path))
            .await
            .unwrap_or_else(|_| Err("worker thread panicked".into()));
        let data = match data {
            Ok(data) => data,
            Err(e) => {
                log::warn!("Could not read a statement file: {e}");
                self.show_error(&gettext("The file could not be read."));
                return;
            }
        };
        self.data.replace(Some(Rc::new(data)));
        self.hints.set(ReadHints::default());
        self.reread_tried.set(false);
        // Whatever was under way for the file before is no longer wanted.
        self.files.set(self.files.get() + 1);
        self.currency.replace(None);
        self.mapping.set(false);
        self.read(None).await;
    }

    /// The format couldn't be recognised, or the user says a table is a
    /// statement file: the user chooses.
    fn ask_format(self: &Rc<Self>) {
        let formats = [FileFormat::Camt, FileFormat::Mt940, FileFormat::Mt942];
        let combo = plain_text::combo_row(&gettext("File Format"));
        combo.set_model(Some(&gtk::StringList::new(&formats.map(format_name))));
        let group = plain_text::preferences_group(
            "",
            &gettext("The file's format could not be recognised. If you know it, choose it."),
        );
        group.add(&combo);
        let content = adw::PreferencesPage::new();
        content.add(&group);
        let next = action_button(&gettext("_Continue"));
        self.navigation.push(&page(&gettext("File Format"), &content, Some(&next)));
        let weak = Rc::downgrade(self);
        next.connect_clicked(move |_| {
            let Some(import) = weak.upgrade() else {
                return;
            };
            let format = formats[combo.selected() as usize % formats.len()];
            import.navigation.pop_to_page(&import.start_page());
            glib::spawn_future_local(async move { import.read(Some(format)).await });
        });
    }

    /// A QIF file's dates leave the order of day and month open: the user
    /// chooses it, and the file is read again so.
    fn ask_date_order(self: &Rc<Self>) {
        let choices = date_order_choices();
        let combo = plain_text::combo_row(&gettext("Order of Day and Month"));
        let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
        combo.set_model(Some(&gtk::StringList::new(&labels)));
        let group = plain_text::preferences_group("", &date_order_text());
        group.add(&combo);
        let content = adw::PreferencesPage::new();
        content.add(&group);
        let next = action_button(&gettext("_Continue"));
        self.navigation.push(&page(&gettext("Dates"), &content, Some(&next)));
        let weak = Rc::downgrade(self);
        next.connect_clicked(move |_| {
            let Some(import) = weak.upgrade() else { return };
            let order = choices.get(combo.selected() as usize).map(|(order, _)| *order);
            import.hints.set(ReadHints { date_order: order, ..import.hints.get() });
            import.navigation.pop_to_page(&import.start_page());
            glib::spawn_future_local(async move { import.read(None).await });
        });
    }

    fn start_page(&self) -> adw::NavigationPage {
        self.navigation.navigation_stack().item(0).and_downcast::<adw::NavigationPage>().expect("the start page")
    }

    /// Has the bank helper read the file, as `format` or in the format it
    /// recognises, with the hints so far; asks the user for the format if it
    /// recognises none.
    async fn read(self: Rc<Self>, format: Option<FileFormat>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some(data) = self.data.borrow().clone() else { return };
        let reading = self.reading.get() + 1;
        self.reading.set(reading);
        self.set_busy(true);
        let capabilities = match app.bank_service().capabilities().await {
            Ok(capabilities) => capabilities,
            Err(failure) => return self.show_error(&failure.user_message()),
        };
        if !capabilities.operations.import_files {
            return self.show_error(&gettext("Statement files can't be read on this system."));
        }
        let hints = self.hints.get();
        let read = app.bank_service().run(file_import::request_with_hints(format, hints, data.to_vec())).await;
        if self.reading.get() != reading {
            return;
        }
        match read_outcome(format, read) {
            ReadOutcome::Statements(file) => {
                let format = file.format;
                let file_name = self.file_name.borrow().clone();
                *self.record.borrow_mut() =
                    Some(ImportRecord { file_name, format: file_import::import_format(format), profile: None });
                self.source.set(if format == FileFormat::Qif { Source::Qif } else { Source::Statements });
                self.table.replace(None);
                self.profile_save.replace(None);
                self.unreadable.set(0);
                self.set_busy(false);
                self.show_statements(&app, format_name(format), file_import::to_parsed_statements(file));
            }
            ReadOutcome::Table(table) => {
                let saved = app.with_database(|db| db.import_profiles().to_vec()).unwrap_or_default();
                let import = TableImport::new(table, hints, &saved, None, dates::today());
                if let Some(better) = import.better_hints().filter(|_| !self.reread_tried.replace(true)) {
                    // Once: the encoding of the profile it matched, another
                    // delimiter where nothing was found.
                    self.hints.set(better);
                    glib::spawn_future_local(async move { self.read(None).await });
                    return;
                }
                self.set_busy(false);
                self.show_columns(import);
            }
            ReadOutcome::AskFormat => {
                self.set_busy(false);
                self.ask_format();
            }
            ReadOutcome::AskDateOrder => {
                self.set_busy(false);
                self.ask_date_order();
            }
            ReadOutcome::Failed(text) => self.show_error(&text),
        }
    }

    fn show_columns(self: &Rc<Self>, import: TableImport) {
        let callbacks = ColumnsCallbacks {
            reread: Box::new({
                let weak = Rc::downgrade(self);
                move |hints| {
                    let Some(import) = weak.upgrade() else { return };
                    import.hints.set(hints);
                    import.navigation.pop_to_page(&import.start_page());
                    glib::spawn_future_local(async move { import.read(None).await });
                }
            }),
            other_format: Box::new({
                let weak = Rc::downgrade(self);
                move || {
                    if let Some(import) = weak.upgrade() {
                        import.navigation.pop_to_page(&import.start_page());
                        import.ask_format();
                    }
                }
            }),
            next: Box::new({
                let weak = Rc::downgrade(self);
                move |table, profile| {
                    if let Some(import) = weak.upgrade() {
                        glib::spawn_future_local(async move { import.map_table(table, profile).await });
                    }
                }
            }),
        };
        let columns = ColumnsPage::new(import, self.settings, callbacks);
        self.navigation.push(&columns.page);
        self.columns.replace(Some(columns));
    }

    /// Maps every row of the table on a worker, then shows where its
    /// statement goes.
    async fn map_table(self: Rc<Self>, table: TableImport, profile: Option<ProfileSave>) {
        let Some(app) = self.app.upgrade() else { return };
        // A second click while the rows are being mapped does nothing.
        if self.mapping.replace(true) {
            return;
        }
        let files = self.files.get();
        let columns = self.columns.borrow().clone();
        if let Some(columns) = &columns {
            columns.set_busy(true);
        }
        let job = table.job();
        let mapped = gio::spawn_blocking(move || job.run()).await;
        self.mapping.set(false);
        if let Some(columns) = &columns {
            columns.set_busy(false);
        }
        if self.files.get() != files {
            return;
        }
        let mapped = match mapped {
            Ok(Ok(mapped)) => mapped,
            Ok(Err(problem)) => {
                let text = kontofux_app::import_table::mapping_problem_text(problem);
                return crate::widgets::alert(&self.dialog, &gettext("Columns"), &text);
            }
            Err(_) => return,
        };
        let file_name = self.file_name.borrow().clone();
        *self.record.borrow_mut() =
            Some(ImportRecord { file_name, format: ImportFormat::Csv, profile: table.profile_used() });
        self.source.set(Source::Table);
        self.unreadable.set(mapped.unreadable.len());
        self.table.replace(Some(table));
        self.profile_save.replace(profile);
        self.show_statements(&app, import_format_name(ImportFormat::Csv), vec![mapped.statement]);
    }

    fn show_statements(self: &Rc<Self>, app: &KontofuxApplication, format: &str, statements: Vec<ParsedStatement>) {
        let content = adw::PreferencesPage::new();
        let import_button = action_button(&gettext("_Import"));
        let groups = group_statements(&statements);
        let mut rows = Vec::with_capacity(groups.len());
        let mut names: Vec<String> = Vec::new();
        let reading = {
            let mut pages = self.pages.borrow_mut();
            match (self.source.get(), self.table.borrow().as_ref()) {
                (Source::Table, Some(table)) => pages.page(table.names_currency(), table.currency()),
                (Source::Qif, _) => pages.page(false, self.hints.get().currency.unwrap_or(Currency::EUR)),
                _ => pages.page(true, Currency::EUR),
            }
        };
        // A new account's currency is chosen only where one group's
        // statements are read again in it; with several, each new account
        // takes the file's.
        let chooses_currency = reading.chooses_currency() && groups.len() == 1;
        let last_account = self.table.borrow().as_ref().and_then(TableImport::saved_profile).and_then(|id| {
            app.with_database(|db| db.import_profile(id).and_then(|saved| saved.last_account)).flatten()
        });
        {
            let session = app.session();
            let Some(session) = session.as_ref() else {
                return;
            };
            for members in &groups {
                let members: Vec<&ParsedStatement> = members.iter().map(|&i| &statements[i]).collect();
                let first = members[0];
                let group = plain_text::preferences_group(
                    &statement_title(first, rows.len()),
                    &group_description(&members, format),
                );
                if let Some(text) = unreadable_text(self.unreadable.get()) {
                    let unreadable = plain_text::action_row(&text, "");
                    unreadable.add_css_class("warning");
                    unreadable.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
                    group.add(&unreadable);
                }
                let combo = plain_text::combo_row(&gettext("Import Into"));
                combo.set_model(Some(&combo_items(&self.accounts)));
                let found = offered_match(session.database.match_import_account(first), &self.accounts);
                let choice = match self.source.get() {
                    Source::Table => table_choice(&found, last_account, &self.accounts),
                    _ => initial_choice(&found),
                };
                combo.set_selected(choice_position(choice, &self.accounts));
                let details = FileAccount::of(&members);
                let draft = NewAccountDraft::suggested(&session.database, details.clone(), None, &names);
                names.push(draft.name.clone());
                let new_account = self.new_account_rows(details, &reading, chooses_currency);
                new_account.fill(&draft);
                let preview = plain_text::action_row(&gettext("Preview"), "");
                let duplicates = plain_text::action_row(&gettext("Possible Duplicates"), "");
                duplicates.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                duplicates.set_activatable(true);
                duplicates.set_visible(false);
                group.add(&combo);
                for row in new_account.rows() {
                    group.add(&row);
                }
                group.add(&preview);
                group.add(&duplicates);
                content.add(&group);
                rows.push(StatementRows { found, combo, new_account, preview, duplicates });
            }
        }
        self.statements.replace(statements);
        self.groups.replace(groups);
        self.rows.replace(rows);
        self.currency.replace(Some(reading));
        self.review.replace(None);
        self.previews.replace(HashMap::new());
        self.choices.replace(DuplicateChoices::default());
        self.import_button.replace(Some(import_button.clone()));
        for index in 0..self.rows.borrow().len() {
            self.show_choice(index);
            let weak = Rc::downgrade(self);
            self.rows.borrow()[index].combo.connect_selected_notify(move |_| {
                if let Some(import) = weak.upgrade() {
                    import.choice_changed(index);
                }
            });
            let weak = Rc::downgrade(self);
            self.rows.borrow()[index].duplicates.connect_activated(move |_| {
                if let Some(import) = weak.upgrade() {
                    import.review_duplicates(index);
                }
            });
            self.connect_new_account(index);
        }
        // A preselected account in another currency is followed too.
        self.read_in_account_currency();
        self.update_previews();
        self.update_button();
        let weak = Rc::downgrade(self);
        import_button.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                import.apply();
            }
        });
        self.navigation.push(&page(&gettext("Statements"), &content, Some(&import_button)));
    }

    /// The (hidden) fields of a new account for the account `details`.
    fn new_account_rows(
        &self,
        details: FileAccount,
        reading: &CurrencyReading,
        chooses_currency: bool,
    ) -> NewAccountRows {
        let currency = plain_text::entry_row(&gettext("Currency"));
        currency.set_text(reading.currency().as_str());
        let account_type = plain_text::combo_row(&gettext("Type"));
        let types: Vec<String> = new_account_types()
            .iter()
            .filter_map(|t| ACCOUNT_TYPES.iter().find(|(known, _)| known == t))
            .map(|(_, label)| gettext(*label))
            .collect();
        account_type.set_model(Some(&gtk::StringList::new(&types.iter().map(String::as_str).collect::<Vec<_>>())));
        let group = plain_text::combo_row(&gettext("Group"));
        let mut labels: Vec<&str> = self.account_groups.iter().map(String::as_str).collect();
        let new_group_label = gettext("New Group…");
        labels.push(&new_group_label);
        group.set_model(Some(&gtk::StringList::new(&labels)));
        let no_balance = plain_text::action_row(
            &gettext("No Balance in the File"),
            &gettext("Without the account’s current balance it starts at 0, and its balance and its history are off by the difference. You can also enter it later."),
        );
        let balance = plain_text::entry_row(&gettext("Current Balance (Optional)"));
        balance.set_input_purpose(gtk::InputPurpose::Number);
        NewAccountRows {
            // Without a currency the file doesn't name: it is chosen.
            taken_over: plain_text::action_row(
                &gettext("Taken from the File"),
                &FileAccount { currency: details.currency.filter(|_| !chooses_currency), ..details.clone() }.summary(),
            ),
            details,
            name: plain_text::entry_row(&gettext("Name")),
            account_type,
            group,
            new_group: plain_text::entry_row(&gettext("New Group Name")),
            no_balance,
            balance,
            currency,
            chooses_currency,
            name_typed: Rc::default(),
            group_chosen: Rc::default(),
            filling: Rc::default(),
            looked_up: Cell::new(false),
        }
    }

    /// Notes what the user changes about the new account of group `index`.
    fn connect_new_account(self: &Rc<Self>, index: usize) {
        let rows = self.rows.borrow();
        let fields = &rows[index].new_account;
        let changed = {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(import) = weak.upgrade() {
                    import.update_button();
                }
            }
        };
        let (typed, filling, on_change) = (Rc::clone(&fields.name_typed), Rc::clone(&fields.filling), changed.clone());
        fields.name.connect_changed(move |_| {
            typed.set(typed.get() || !filling.get());
            on_change();
        });
        let (chosen, filling, on_change) =
            (Rc::clone(&fields.group_chosen), Rc::clone(&fields.filling), changed.clone());
        let new_group = fields.new_group.downgrade();
        let group_count = self.account_groups.len() as u32;
        fields.group.connect_selected_notify(move |group| {
            chosen.set(chosen.get() || !filling.get());
            if let Some(new_group) = new_group.upgrade() {
                new_group.set_visible(group.selected() == group_count);
            }
            on_change();
        });
        let (chosen, filling, on_change) =
            (Rc::clone(&fields.group_chosen), Rc::clone(&fields.filling), changed.clone());
        fields.new_group.connect_changed(move |_| {
            chosen.set(chosen.get() || !filling.get());
            on_change();
        });
        let on_change = changed;
        fields.balance.connect_changed(move |_| on_change());
        let weak = Rc::downgrade(self);
        fields.currency.connect_changed(move |_| {
            if let Some(import) = weak.upgrade() {
                import.read_in_account_currency();
                import.update_previews();
                import.update_button();
            }
        });
        // In the currency chosen for the account (the file's where it names
        // one).
        crate::amount_entry::connect_amount_formatting(&fields.balance, self.number_format, {
            let (chosen, chooses, own) =
                (fields.currency.downgrade(), fields.chooses_currency, fields.details.currency());
            move || match chooses {
                true => chosen.upgrade().and_then(|row| kontofux_app::amount_entry::parse_currency(&row.text())),
                false => Some(own),
            }
        });
    }

    /// Looks the bank of group `index` up by its bank code (offline) and
    /// names the new account and its group after it, where the user didn't.
    /// A lookup that fails changes nothing, and is tried again when "Create
    /// New Account" is chosen again (a synchronization refuses it as busy).
    /// An answer for rows another file replaced meanwhile is dropped.
    async fn look_up_bank(self: Rc<Self>, index: usize, bank_code: String) {
        let Some(app) = self.app.upgrade() else { return };
        let asked_for = self.rows.borrow().get(index).map(|row| row.new_account.name.clone());
        let looked_up = app.bank_service().lookup_bank("de".into(), bank_code).await;
        let rows = self.rows.borrow();
        let Some(fields) = rows.get(index).map(|row| &row.new_account) else { return };
        if asked_for.as_ref() != Some(&fields.name) {
            return;
        }
        let bank = match looked_up {
            Ok(entry) => entry.and_then(|entry| entry.name),
            Err(failure) => {
                log::debug!("The bank of an imported account could not be looked up: {failure}");
                fields.looked_up.set(false);
                None
            }
        };
        let Some(bank) = bank else { return };
        let taken: Vec<String> = (0..rows.len())
            .filter(|&other| {
                other != index && choice_at(rows[other].combo.selected(), &self.accounts) == Choice::NewAccount
            })
            .map(|other| rows[other].new_account.name.text().trim().to_owned())
            .collect();
        let draft = app.with_database(|db| NewAccountDraft::suggested(db, fields.details.clone(), Some(&bank), &taken));
        if let Some(draft) = draft {
            fields.fill(&draft);
        }
        drop(rows);
        self.update_button();
    }

    /// Shows what goes with the choice of group `index`, then reads the
    /// file again in the account's currency if need be, and previews.
    fn choice_changed(self: &Rc<Self>, index: usize) {
        self.show_choice(index);
        self.read_in_account_currency();
        self.update_previews();
        self.update_button();
    }

    /// Shows what goes with the choice of group `index`: its hint and the
    /// fields of a new account (looking its bank up).
    fn show_choice(self: &Rc<Self>, index: usize) {
        let rows = self.rows.borrow();
        let row = &rows[index];
        let choice = choice_at(row.combo.selected(), &self.accounts);
        let hint = hint(&row.found, choice).or_else(|| self.currency_hint(index, choice));
        let hint = hint.map(|hint| hint_text(&hint, &self.accounts));
        row.combo.set_subtitle(hint.as_deref().unwrap_or_default());
        row.new_account.show(choice == Choice::NewAccount);
        if choice == Choice::NewAccount && !row.new_account.looked_up.replace(true) {
            if let Some(code) = row.new_account.details.bank_code() {
                let weak = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    if let Some(import) = weak.upgrade() {
                        import.look_up_bank(index, code).await;
                    }
                });
            }
        }
    }

    /// The currency the only group's target wants its amounts in: an
    /// existing account's, or the one chosen for a new account.
    fn target_currency(&self) -> Option<Currency> {
        let rows = self.rows.borrow();
        let [only] = &rows[..] else { return None };
        match choice_at(only.combo.selected(), &self.accounts) {
            Choice::Skip => None,
            Choice::Existing(id) => {
                self.app.upgrade().and_then(|app| app.with_database(|db| db.account(id).map(|a| a.currency())))?
            }
            Choice::NewAccount => only.new_account.currency(),
        }
    }

    /// A file whose amounts name no currency (QIF, a table without a
    /// currency column) going into an account in another currency than it
    /// was read in: reads (QIF) or maps (table) it again in that one
    /// (`CurrencyReading`). Import waits, the preview says so.
    fn read_in_account_currency(self: &Rc<Self>) {
        let target = self.target_currency();
        let Some(token) = self.currency.borrow_mut().as_mut().and_then(|reading| reading.follow(target)) else {
            return;
        };
        for row in self.rows.borrow().iter() {
            row.preview.set_subtitle(&rereading_text(token.currency));
        }
        let import = Rc::clone(self);
        match self.source.get() {
            Source::Statements => {}
            Source::Qif => {
                glib::spawn_future_local(async move { import.read_qif_again(token).await });
            }
            Source::Table => {
                let Some(mut table) = self.table.borrow().clone() else { return };
                table.set_currency(token.currency);
                let job = table.job();
                glib::spawn_future_local(async move {
                    let mapped = gio::spawn_blocking(move || job.run()).await;
                    match mapped {
                        Ok(Ok(mapped)) if import.reading_done(token) => {
                            import.table.replace(Some(table));
                            import.replace_statements(vec![mapped.statement]);
                        }
                        Ok(Ok(_)) => {}
                        _ => import.reading_failed(token),
                    }
                    import.update_button();
                });
            }
        }
    }

    /// Whether the reading `token` is the one to show.
    fn reading_done(&self, token: ReadToken) -> bool {
        self.currency.borrow_mut().as_mut().is_some_and(|reading| reading.finished(token))
    }

    fn reading_failed(self: &Rc<Self>, token: ReadToken) {
        if let Some(reading) = self.currency.borrow_mut().as_mut() {
            reading.failed(token);
        }
        log::warn!("A file could not be read again in another currency");
        self.update_previews();
    }

    async fn read_qif_again(self: Rc<Self>, token: ReadToken) {
        let (Some(app), Some(data)) = (self.app.upgrade(), self.data.borrow().clone()) else { return };
        let hints = ReadHints { currency: Some(token.currency), ..self.hints.get() };
        let read = app.bank_service().run(file_import::request_with_hints(None, hints, data.to_vec())).await;
        match read_outcome(None, read) {
            ReadOutcome::Statements(file) => {
                if self.reading_done(token) {
                    self.hints.set(hints);
                    self.replace_statements(file_import::to_parsed_statements(file));
                }
            }
            _ => self.reading_failed(token),
        }
        self.update_button();
    }

    /// The statements of the file read again: kept if they are as many.
    fn replace_statements(self: &Rc<Self>, statements: Vec<ParsedStatement>) {
        if statements.len() == self.statements.borrow().len() {
            self.statements.replace(statements);
            for index in 0..self.rows.borrow().len() {
                self.show_choice(index);
            }
        }
        self.update_previews();
    }

    /// Previews every account chosen off the main thread: for an existing
    /// one, the statements of every group going into it together (as the
    /// import pairs them with its bookings), with the user's choices about
    /// possible duplicates.
    fn update_previews(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let (Some(app), Some(record)) = (self.app.upgrade(), self.record.borrow().clone()) else { return };
        if let Some(currency) = self.currency.borrow().as_ref().filter(|reading| reading.is_reading()) {
            // Previewed once the file is read again.
            for row in self.rows.borrow().iter() {
                row.preview.set_subtitle(&rereading_text(currency.currency()));
            }
            return;
        }
        let rows = self.rows.borrow();
        let all = self.statements.borrow();
        let groups = self.groups.borrow();
        let mut accounts: Vec<(u64, Vec<usize>)> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            match choice_at(row.combo.selected(), &self.accounts) {
                Choice::Skip => {
                    row.preview.set_subtitle(&gettext("Will not be imported"));
                    row.duplicates.set_visible(false);
                }
                Choice::NewAccount => {
                    row.duplicates.set_visible(false);
                    let statements: Vec<ParsedStatement> = groups[index].iter().map(|&i| all[i].clone()).collect();
                    self.preview_new_account(row, statements, record.clone(), generation);
                }
                Choice::Existing(id) => match accounts.iter_mut().find(|(account, _)| *account == id) {
                    Some((_, members)) => members.push(index),
                    None => accounts.push((id, vec![index])),
                },
            }
        }
        self.previews.borrow_mut().retain(|id, _| accounts.iter().any(|(account, _)| account == id));
        self.pending.set(accounts.len());
        for (id, members) in accounts {
            let Some(snapshot) = app.with_database(|db| db.account_snapshot(id)).flatten() else {
                self.pending.set(self.pending.get() - 1);
                continue;
            };
            let statements: Vec<(usize, ParsedStatement)> =
                members.iter().flat_map(|&g| groups[g].iter().map(|&i| (i, all[i].clone()))).collect();
            let shown: Vec<(glib::WeakRef<adw::ActionRow>, glib::WeakRef<adw::ActionRow>)> = members
                .iter()
                .map(|&g| {
                    rows[g].preview.set_subtitle(&gettext("Checking for duplicates…"));
                    (rows[g].preview.downgrade(), rows[g].duplicates.downgrade())
                })
                .collect();
            let known = self.previews.borrow().get(&id).map(|preview| preview.found.clone()).unwrap_or_default();
            let choices = self.choices.borrow().clone();
            let settings = self.settings;
            let weak = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let today = dates::today();
                let worked = gio::spawn_blocking(move || {
                    let now = kontofux_core::Timestamp::now();
                    let result = preview_with_choices(&snapshot, &statements, id, &choices, &known, today, now);
                    let pairs = duplicate_pairs(&statements, &snapshot, &result.possible_duplicates, settings);
                    (result.summary, result.possible_duplicates, pairs)
                })
                .await;
                let Some(import) = weak.upgrade() else { return };
                if import.generation.get() != generation {
                    return;
                }
                import.pending.set(import.pending.get().saturating_sub(1));
                if let Ok((summary, found, pairs)) = worked {
                    let text = preview_text(&summary);
                    let duplicates = (!found.is_empty()).then(|| duplicates_text(&found, &import.choices.borrow()));
                    for (preview, duplicates_row) in &shown {
                        if let Some(preview) = preview.upgrade() {
                            preview.set_subtitle(&text);
                        }
                        if let Some(row) = duplicates_row.upgrade() {
                            row.set_visible(duplicates.is_some());
                            row.set_subtitle(duplicates.as_deref().unwrap_or_default());
                        }
                    }
                    // The review shown keeps its rows where they are alike.
                    if let Some((_, store)) = import.review.borrow().as_ref().filter(|(account, _)| *account == id) {
                        fill(store, pairs.clone(), false);
                    }
                    import.previews.borrow_mut().insert(id, AccountPreview { found, pairs });
                }
                import.update_button();
            });
        }
    }

    /// Previews the statements of a group going into a new account, as the
    /// import would create it.
    fn preview_new_account(
        &self,
        row: &StatementRows,
        statements: Vec<ParsedStatement>,
        record: ImportRecord,
        generation: u64,
    ) {
        row.preview.set_subtitle(&gettext("Checking for duplicates…"));
        // In the currency chosen for it, as the import creates it.
        let details = FileAccount { currency: row.new_account.currency(), ..row.new_account.details.clone() };
        let preview = row.preview.downgrade();
        let current = Rc::clone(&self.generation);
        glib::spawn_future_local(async move {
            let today = dates::today();
            let summary = gio::spawn_blocking(move || {
                let now = kontofux_core::Timestamp::now();
                let mut empty = Database::default();
                let draft = NewAccountDraft::suggested(&empty, details, None, &[]);
                let all = vec![(0..statements.len()).collect()];
                let plan = ImportPlan::new(statements, all, vec![Target::New(draft)], record);
                apply_import(&mut empty, &plan, today, now).summary
            })
            .await;
            if let (Ok(summary), Some(preview)) = (summary, preview.upgrade()) {
                if current.get() == generation {
                    preview.set_subtitle(&preview_text(&summary));
                }
            }
        });
    }

    /// Opens the review of the possible duplicates of the account group
    /// `index` goes into.
    fn review_duplicates(self: &Rc<Self>, index: usize) {
        let Some(Choice::Existing(id)) =
            self.rows.borrow().get(index).map(|row| choice_at(row.combo.selected(), &self.accounts))
        else {
            return;
        };
        let Some(pairs) = self.previews.borrow().get(&id).map(|preview| preview.pairs.clone()) else { return };
        let name = self.accounts.iter().find(|(account, _)| *account == id).map(|(_, name)| name.clone());
        let weak = Rc::downgrade(self);
        let review = crate::import_duplicates::Review {
            choices: Rc::clone(&self.choices),
            changed: Rc::new(move || {
                if let Some(import) = weak.upgrade() {
                    import.duplicates_changed();
                }
            }),
        };
        let (page, store) = crate::import_duplicates::review_page(&name.unwrap_or_default(), pairs, review);
        self.review.replace(Some((id, store)));
        self.navigation.push(&page);
    }

    /// After a switch of the review: the counts now, the preview once the
    /// switching pauses.
    fn duplicates_changed(self: &Rc<Self>) {
        {
            let rows = self.rows.borrow();
            let previews = self.previews.borrow();
            for row in rows.iter() {
                if let Choice::Existing(id) = choice_at(row.combo.selected(), &self.accounts) {
                    if let Some(preview) = previews.get(&id).filter(|preview| !preview.found.is_empty()) {
                        row.duplicates.set_subtitle(&duplicates_text(&preview.found, &self.choices.borrow()));
                    }
                }
            }
        }
        let toggles = self.toggles.get() + 1;
        self.toggles.set(toggles);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            if let Some(import) = weak.upgrade().filter(|import| import.toggles.get() == toggles) {
                import.update_previews();
            }
        });
    }

    /// Calls `f` with the import as the page stands; `None` if something
    /// isn't filled in right, or a preview or a reading isn't done. The
    /// statements (of up to 200 000 rows) are moved into the plan and back,
    /// never copied.
    fn with_plan<R>(&self, f: impl FnOnce(&ImportPlan) -> R) -> Option<R> {
        let reading = self.currency.borrow().as_ref().is_some_and(CurrencyReading::is_reading);
        if self.pending.get() > 0 || self.mapping.get() || reading {
            return None;
        }
        let rows = self.rows.borrow();
        let mut complete = true;
        let targets = rows
            .iter()
            .map(|row| match choice_at(row.combo.selected(), &self.accounts) {
                Choice::Skip => Target::Skip,
                Choice::Existing(id) => Target::Existing(id),
                Choice::NewAccount => match row.new_account.draft(self.number_format) {
                    Some(draft) => Target::New(draft),
                    None => {
                        complete = false;
                        Target::Skip
                    }
                },
            })
            .collect();
        drop(rows);
        let record = self.record.borrow().clone()?;
        let mut plan = ImportPlan::new(self.statements.take(), self.groups.borrow().clone(), targets, record);
        let found: Vec<PossibleDuplicate> =
            self.previews.borrow().values().flat_map(|preview| preview.found.iter().copied()).collect();
        plan.decisions = self.choices.borrow().decisions(&found);
        plan.profile = self.profile_save.borrow().clone();
        let ready = self.app.upgrade().and_then(|app| app.with_database(|db| plan.is_ready_in(db)));
        let result = (complete && ready == Some(true)).then(|| f(&plan));
        self.statements.replace(plan.statements);
        result
    }

    /// The hint that the account `choice` of group `index` is in another
    /// currency than the group's amounts.
    fn currency_hint(&self, index: usize, choice: Choice) -> Option<kontofux_app::import_dialog::Hint> {
        let Choice::Existing(id) = choice else { return None };
        let account = self.app.upgrade()?.with_database(|db| db.account(id).map(|account| account.currency()))??;
        let statements = self.statements.borrow();
        let groups = self.groups.borrow();
        let members: Vec<&ParsedStatement> = groups.get(index)?.iter().filter_map(|&i| statements.get(i)).collect();
        currency_hint(&members, account)
    }

    fn update_button(&self) {
        let ready = self.with_plan(|_| ()).is_some();
        if let Some(button) = self.import_button.borrow().as_ref() {
            button.set_sensitive(ready);
        }
    }

    fn apply(&self) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let Some(Some((result, undo))) = self.with_plan(|plan| app.core().import_statements(plan, dates::today()))
        else {
            return;
        };
        match undo {
            Some(token) => window.show_undo_toast(&result_text(&result), token),
            None => window.show_toast(&result_text(&result)),
        }
        self.dialog.close();
        crate::payment_orders_view::warn_executed_despite(&window, result.summary.payments_executed_despite);
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{Currency, Money, NumberFormat};

    use super::*;

    /// The fields of a new account offering the groups "Bank" and "Wallet",
    /// as the dialog makes them, for an account the file names by IBAN.
    fn fields(has_balance: bool) -> NewAccountRows {
        let account_type = plain_text::combo_row("Type");
        let types: Vec<&str> = new_account_types().iter().map(|_| "type").collect();
        account_type.set_model(Some(&gtk::StringList::new(&types)));
        let group = plain_text::combo_row("Group");
        group.set_model(Some(&gtk::StringList::new(&["Bank", "Wallet", "New Group…"])));
        let details = FileAccount {
            iban: Some("DE89370400440532013000".into()),
            currency: Some(Currency::EUR),
            has_balance,
            ..FileAccount::default()
        };
        NewAccountRows {
            taken_over: plain_text::action_row("", ""),
            details,
            name: plain_text::entry_row("Name"),
            account_type,
            group,
            new_group: plain_text::entry_row("New Group Name"),
            no_balance: plain_text::action_row("", ""),
            balance: plain_text::entry_row("Balance"),
            currency: plain_text::entry_row("Currency"),
            chooses_currency: false,
            name_typed: Rc::default(),
            group_chosen: Rc::default(),
            filling: Rc::default(),
            looked_up: Cell::new(false),
        }
    }

    fn draft(name: &str, group: &str) -> NewAccountDraft {
        let details = FileAccount::default();
        NewAccountDraft {
            name: name.into(),
            group: group.into(),
            ..NewAccountDraft::suggested(&Database::default(), details, None, &[])
        }
    }

    #[test]
    fn securities_accounts_are_not_offered_for_transactions() {
        assert!(!new_account_types().contains(&AccountType::Depot));
        assert_eq!(new_account_types()[0], AccountType::Checking, "preselected");
    }

    #[test]
    fn the_bank_s_name_arriving_later_fills_in_only_what_the_user_left() {
        crate::display_test::with_gtk(|| {
            let fields = fields(true);
            fields.show(true);
            fields.fill(&draft("DE89 3704 0044 0532 0130 00", "Imported Accounts"));
            assert_eq!(fields.group.selected(), 2, "a new group");
            assert!(fields.new_group.get_visible() && !fields.balance.get_visible());
            // As connected by the dialog: the user types.
            fields.name_typed.set(true);
            fields.name.set_text("Giro");

            fields.fill(&draft("Commerzbank", "Bank"));

            assert_eq!(fields.name.text(), "Giro");
            assert_eq!((fields.group.selected(), fields.new_group.get_visible()), (0, false), "an existing group");
            let made = fields.draft(NumberFormat::default()).unwrap();
            assert_eq!((made.name.as_str(), made.group.as_str(), made.balance), ("Giro", "Bank", None));
        });
    }

    #[test]
    fn what_is_missing_or_wrong_is_marked_and_keeps_the_account_from_being_made() {
        crate::display_test::with_gtk(|| {
            let fields = fields(false);
            fields.fill(&draft("Giro", "New Bank"));
            assert!(fields.balance.get_visible(), "the file has no balance");
            let format = NumberFormat::default();
            assert_eq!(fields.draft(format).unwrap().balance, None, "it is optional");

            fields.balance.set_text("1.234,5x");
            assert!(fields.draft(format).is_none());
            assert!(crate::widgets::is_marked_invalid(&fields.balance));
            fields.balance.set_text("-1.234,50");
            assert_eq!(fields.draft(format).unwrap().balance, Some(Money::from_minor(-123_450, Currency::EUR)));
            assert!(!crate::widgets::is_marked_invalid(&fields.balance));

            fields.name.set_text("  ");
            assert!(fields.draft(format).is_none());
            assert!(crate::widgets::is_marked_invalid(&fields.name));
            fields.name.set_text("Giro");
            fields.new_group.set_text("");
            assert!(fields.draft(format).is_none());
            assert!(crate::widgets::is_marked_invalid(&fields.new_group));
        });
    }
}
