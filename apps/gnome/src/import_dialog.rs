/* import_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Import Transactions from File": one dialog for camt and MT940/MT942 files.
//
// 1. Choose a file. It is read on a worker thread (at most
//    `MAX_IMPORT_FILE_LEN`).
// 2. The bank helper process reads it (the file is untrusted, so it is
//    never parsed in the app), in the format it recognises from the
//    content; only if it can't does the user choose the format and the
//    helper reads it again as that, see `kontofux_banking_app::import`.
// 3. Per account the file's statements name (several statements of one
//    account, e.g. one per day, take one choice), the account they go to:
//    preselected only when exactly one account matches (IBAN, else bank
//    code + account number), else "Create New Account" where the file names
//    an account; several matches, or none named, are left to the user —
//    never guessed. A new account's name, type and group are prefilled and
//    can be changed; the bank's name, looked up offline by its bank code,
//    arrives later and fills in only what the user hasn't typed. A preview
//    counts new entries, duplicates and pending entries replaced, computed
//    on a worker thread from a snapshot of the account.
// 4. Import: the same merge as a bank sync (`Database::import_transactions`),
//    the new accounts and their groups included, as one change with one
//    backup (`App::import_statements`), then a summary toast that offers to
//    undo it. Nothing is created before.
//
// The rules and texts of these steps are `kontofux_app::import_dialog`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_banking::FileFormat;
use kontofux_banking_app::import as file_import;
use kontofux_core::{AccountType, Database, DuplicateDecisions, ImportAccountMatch, ImportRecord, ParsedStatement};

use crate::application::KontofuxApplication;
use crate::bank_setup::{action_button, page};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::mark_invalid;
use crate::KontofuxWindow;
use kontofux_app::account_dialog::ACCOUNT_TYPES;
use kontofux_app::amount_entry::parse_amount_text;
use kontofux_app::dates::{self};
use kontofux_app::import_dialog::{
    apply_import, choice_at, choice_position, currency_hint, draft_problem_text, format_name, group_description,
    group_statements, hint, hint_text, import_accounts, initial_choice, offered_match, preview_import, preview_text,
    read_limited, read_outcome, result_text, statement_title, Choice, FileAccount, ImportPlan, NewAccountDraft,
    ReadOutcome, Target,
};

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
    /// Increased on every selection change, so a late preview result for an
    /// earlier selection is dropped.
    generation: Rc<Cell<u64>>,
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
    fn rows(&self) -> [gtk::Widget; 7] {
        [
            self.name.clone().upcast(),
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

    /// The new account as filled in; marks what is missing or wrong.
    fn draft(&self, format: kontofux_core::NumberFormat) -> Option<NewAccountDraft> {
        let groups = self.groups();
        let selected = self.group.selected() as usize;
        let group = groups.get(selected).cloned().unwrap_or_else(|| self.new_group.text().trim().to_owned());
        let account_type = new_account_types().get(self.account_type.selected() as usize).copied();
        let text = self.balance.text();
        let balance = (!self.details.has_balance && !text.trim().is_empty())
            .then(|| parse_amount_text(format, &text, self.details.currency()));
        let draft = NewAccountDraft {
            name: self.name.text().trim().to_owned(),
            account_type: account_type.unwrap_or(AccountType::Checking),
            group,
            balance: balance.and_then(Result::ok),
            details: self.details.clone(),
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
    navigation: adw::NavigationView,
    choose: gtk::Button,
    spinner: adw::Spinner,
    error: gtk::Label,
    /// Accounts offered, `(id, "Name (Group)")`.
    accounts: Vec<(u64, String)>,
    /// The groups a new account can go into.
    account_groups: Vec<String>,
    number_format: kontofux_core::NumberFormat,
    import_button: RefCell<Option<gtk::Button>>,
    /// The chosen file's name, for the record of the import.
    file_name: RefCell<String>,
    /// What the import of the file read is recorded as.
    record: RefCell<Option<ImportRecord>>,
    statements: RefCell<Vec<ParsedStatement>>,
    /// Indices into `statements`, one group per account (see
    /// [`group_statements`]); `rows` has one entry per group.
    groups: RefCell<Vec<Vec<usize>>>,
    rows: RefCell<Vec<StatementRows>>,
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
        let spinner = adw::Spinner::new();
        spinner.set_visible(false);
        let error = gtk::Label::new(None);
        error.set_wrap(true);
        error.set_use_markup(false);
        error.add_css_class("error");
        error.set_visible(false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&choose);
        content.append(&spinner);
        content.append(&error);
        let status = adw::StatusPage::builder()
            .icon_name("document-open-symbolic")
            .title(gettext("Import Transactions from File"))
            .child(&content)
            .build();
        status.set_plain_description(&gettext(
            "Choose a file from your bank: CAMT (XML), MT940 or MT942. Entries already in Kontofux are skipped.",
        ));
        let navigation = adw::NavigationView::new();
        navigation.add(&page(&gettext("Import"), &status, None));
        let dialog = adw::Dialog::builder()
            .title(gettext("Import Transactions from File"))
            .content_width(560)
            .content_height(600)
            .child(&navigation)
            .build();

        Self {
            app: app.downgrade(),
            window: window.downgrade(),
            dialog,
            navigation,
            choose,
            spinner,
            error,
            accounts,
            account_groups,
            number_format: app.settings().number_format(),
            import_button: RefCell::default(),
            file_name: RefCell::default(),
            record: RefCell::default(),
            statements: RefCell::default(),
            groups: RefCell::default(),
            rows: RefCell::default(),
        }
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.choose.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                glib::spawn_future_local(async move { import.choose_file().await });
            }
        });
    }

    fn set_busy(&self, busy: bool) {
        self.choose.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        if busy {
            self.error.set_visible(false);
        }
    }

    fn show_error(&self, message: &str) {
        self.set_busy(false);
        self.error.set_label(message);
        self.error.set_visible(true);
    }

    async fn choose_file(self: Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("Bank Statement Files")));
        for pattern in ["*.xml", "*.XML", "*.sta", "*.STA", "*.mt940", "*.940", "*.942", "*.txt", "*.TXT"] {
            filter.add_pattern(pattern);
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
        self.read(None, data).await;
    }

    /// The format couldn't be recognised: the user chooses.
    fn ask_format(self: &Rc<Self>, data: Vec<u8>) {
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
        let data = RefCell::new(Some(data));
        next.connect_clicked(move |_| {
            let (Some(import), Some(data)) = (weak.upgrade(), data.take()) else {
                return;
            };
            let format = formats[combo.selected() as usize % formats.len()];
            import.navigation.pop();
            import.set_busy(true);
            glib::spawn_future_local(async move { import.read(Some(format), data).await });
        });
    }

    /// Has the bank helper read `data`, as `format` or in the format it
    /// recognises; asks the user for the format if it recognises none.
    async fn read(self: Rc<Self>, format: Option<FileFormat>, data: Vec<u8>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let capabilities = match app.bank_service().capabilities().await {
            Ok(capabilities) => capabilities,
            Err(failure) => return self.show_error(&failure.user_message()),
        };
        if !capabilities.operations.import_files {
            return self.show_error(&gettext("Statement files can't be read on this system."));
        }
        // The data is kept in case the user has to name the format.
        let read = app.bank_service().run(file_import::request(format, data.clone())).await;
        match read_outcome(format, read) {
            ReadOutcome::Statements(file) => {
                let format = file.format;
                let file_name = self.file_name.borrow().clone();
                *self.record.borrow_mut() =
                    Some(ImportRecord { file_name, format: file_import::import_format(format), profile: None });
                self.set_busy(false);
                self.show_statements(&app, format, file_import::to_parsed_statements(file));
            }
            ReadOutcome::AskFormat => {
                self.set_busy(false);
                self.ask_format(data);
            }
            ReadOutcome::Failed(text) => self.show_error(&text),
        }
    }

    fn show_statements(
        self: &Rc<Self>,
        app: &KontofuxApplication,
        format: FileFormat,
        statements: Vec<ParsedStatement>,
    ) {
        let content = adw::PreferencesPage::new();
        let import_button = action_button(&gettext("_Import"));
        let groups = group_statements(&statements);
        let mut rows = Vec::with_capacity(groups.len());
        let mut names: Vec<String> = Vec::new();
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
                let combo = plain_text::combo_row(&gettext("Import Into"));
                combo.set_model(Some(&combo_items(&self.accounts)));
                let found = offered_match(session.database.match_import_account(first), &self.accounts);
                let choice = initial_choice(&found);
                combo.set_selected(choice_position(choice, &self.accounts));
                let details = FileAccount::of(&members);
                let draft = NewAccountDraft::suggested(&session.database, details.clone(), None, &names);
                names.push(draft.name.clone());
                let new_account = self.new_account_rows(details);
                new_account.fill(&draft);
                let preview = plain_text::action_row(&gettext("Preview"), "");
                group.add(&combo);
                for row in new_account.rows() {
                    group.add(&row);
                }
                group.add(&preview);
                content.add(&group);
                rows.push(StatementRows { found, combo, new_account, preview, generation: Rc::new(Cell::new(0)) });
            }
        }
        self.statements.replace(statements);
        self.groups.replace(groups);
        self.rows.replace(rows);
        self.import_button.replace(Some(import_button.clone()));
        for index in 0..self.rows.borrow().len() {
            self.choice_changed(index);
            let weak = Rc::downgrade(self);
            self.rows.borrow()[index].combo.connect_selected_notify(move |_| {
                if let Some(import) = weak.upgrade() {
                    import.choice_changed(index);
                }
            });
            self.connect_new_account(index);
        }
        let weak = Rc::downgrade(self);
        import_button.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                import.apply();
            }
        });
        self.navigation.push(&page(&gettext("Statements"), &content, Some(&import_button)));
    }

    /// The (hidden) fields of a new account for the account `details`.
    fn new_account_rows(&self, details: FileAccount) -> NewAccountRows {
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
            taken_over: plain_text::action_row(&gettext("Taken from the File"), &details.summary()),
            details,
            name: plain_text::entry_row(&gettext("Name")),
            account_type,
            group,
            new_group: plain_text::entry_row(&gettext("New Group Name")),
            no_balance,
            balance,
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
        crate::amount_entry::connect_amount_formatting(&fields.balance, self.number_format, {
            let currency = fields.details.currency();
            move || Some(currency)
        });
    }

    /// Shows what goes with the choice of group `index`: its hint, the fields
    /// of a new account, the preview, the Import button.
    fn choice_changed(self: &Rc<Self>, index: usize) {
        {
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
        self.update_preview(index);
        self.update_button();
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

    /// The import as the page stands; `None` if something isn't filled in
    /// right.
    fn plan(&self) -> Option<ImportPlan> {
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
        let record = self.record.borrow().clone()?;
        let plan = ImportPlan::new(self.statements.borrow().clone(), self.groups.borrow().clone(), targets, record);
        let ready = self.app.upgrade().and_then(|app| app.with_database(|db| plan.is_ready_in(db)));
        (complete && ready == Some(true)).then_some(plan)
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
        let ready = self.plan().is_some();
        if let Some(button) = self.import_button.borrow().as_ref() {
            button.set_sensitive(ready);
        }
    }

    /// Recomputes the preview of the statements of group `index` off the
    /// main thread.
    fn update_preview(self: &Rc<Self>, index: usize) {
        let rows = self.rows.borrow();
        let row = &rows[index];
        let generation = row.generation.get() + 1;
        row.generation.set(generation);
        let statements: Vec<(usize, ParsedStatement)> = {
            let all = self.statements.borrow();
            self.groups.borrow()[index].iter().map(|&i| (i, all[i].clone())).collect()
        };
        let Some(record) = self.record.borrow().clone() else { return };
        // What the statements are imported into: a copy of the chosen
        // account, or a new account like the import would create.
        let target = match choice_at(row.combo.selected(), &self.accounts) {
            Choice::Skip => {
                row.preview.set_subtitle(&gettext("Will not be imported"));
                return;
            }
            Choice::NewAccount => None,
            Choice::Existing(id) => {
                let snapshot =
                    self.app.upgrade().and_then(|app| app.with_database(|db| db.account_snapshot(id)).flatten());
                let Some(snapshot) = snapshot else {
                    return;
                };
                Some((snapshot, id))
            }
        };
        let details = row.new_account.details.clone();
        row.preview.set_subtitle(&gettext("Checking for duplicates…"));
        let preview = row.preview.downgrade();
        let current = Rc::clone(&row.generation);
        glib::spawn_future_local(async move {
            let today = dates::today();
            let summary = gio::spawn_blocking(move || {
                let now = kontofux_core::Timestamp::now();
                // Until the user can decide about possible duplicates, every
                // one is imported (and counted as such).
                let decisions = DuplicateDecisions::default();
                match target {
                    Some((mut snapshot, account_id)) => {
                        preview_import(&mut snapshot, &statements, account_id, &decisions, today, now).summary
                    }
                    None => {
                        let mut empty = Database::default();
                        let draft = NewAccountDraft::suggested(&empty, details, None, &[]);
                        let all = vec![(0..statements.len()).collect()];
                        let statements = statements.into_iter().map(|(_, statement)| statement).collect();
                        let plan = ImportPlan::new(statements, all, vec![Target::New(draft)], record);
                        apply_import(&mut empty, &plan, today, now).summary
                    }
                }
            })
            .await;
            if let (Ok(summary), Some(preview)) = (summary, preview.upgrade()) {
                if current.get() == generation {
                    preview.set_subtitle(&preview_text(&summary));
                }
            }
        });
    }

    fn apply(&self) {
        let (Some(app), Some(window), Some(plan)) = (self.app.upgrade(), self.window.upgrade(), self.plan()) else {
            return;
        };
        let Some((result, undo)) = app.core().import_statements(&plan, dates::today()) else {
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
