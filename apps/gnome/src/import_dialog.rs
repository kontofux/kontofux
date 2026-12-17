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
//    code + account number), or "New Account" on a first import; several
//    or no matches are left to the user — never guessed. A preview counts
//    new entries, duplicates and pending entries replaced, computed on a
//    worker thread from a snapshot of the account.
// 4. Import: the same merge as a bank sync (`Database::import_transactions`),
//    one new account per account named, then save and a summary toast that
//    offers to undo it.
//
// The rules and texts of these steps are `kontofux_app::import_dialog`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_banking::{BankErrorKind, FileFormat, RequestProblem, Response};
use kontofux_banking_app::import as file_import;
use kontofux_core::{Database, ImportSummary, ParsedStatement};

use crate::application::KontofuxApplication;
use crate::bank_setup::{action_button, page};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::dates::{self};
use kontofux_app::import_dialog::{
    add_summary, apply_import, changed_nothing, create_account_from_statement, format_name, group_description,
    group_statements, hint_text, initial_choice, preview_text, read_limited, result_text, statement_title, target_at,
    target_position, Target,
};

fn combo_items(accounts: &[(u64, String)]) -> gtk::StringList {
    let items = gtk::StringList::new(&[&gettext("Do Not Import")]);
    for (_, label) in accounts {
        items.append(label);
    }
    items.append(&gettext("New Account"));
    items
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
    combo: adw::ComboRow,
    preview: adw::ActionRow,
    /// Increased on every selection change, so a late preview result for an
    /// earlier selection is dropped.
    generation: Rc<Cell<u64>>,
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
    statements: RefCell<Vec<ParsedStatement>>,
    /// Indices into `statements`, one group per account (see
    /// [`group_statements`]); `rows` has one entry per group.
    groups: RefCell<Vec<Vec<usize>>>,
    rows: RefCell<Vec<StatementRows>>,
}

impl Import {
    fn new(app: &KontofuxApplication, window: &KontofuxWindow) -> Self {
        let accounts: Vec<(u64, String)> = app
            .session()
            .as_ref()
            .map(|session| {
                session
                    .database
                    .account_groups
                    .iter()
                    .flat_map(|group| group.accounts.iter().map(|a| (a.id, format!("{} ({})", a.name, group.name))))
                    .collect()
            })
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
        match read {
            Ok(Response::Imported(file)) if file.accounts.is_empty() => {
                self.show_error(&gettext("The file contains no statements."));
            }
            Ok(Response::Imported(file)) => {
                let format = file.format;
                self.set_busy(false);
                self.show_statements(&app, format, file_import::to_parsed_statements(file));
            }
            Ok(_) => self.show_error(&gettext("The bank helper did not respond correctly.")),
            Err(kontofux_app::bank_service::BankFailure::Bank(error))
                if error.problem == Some(RequestProblem::UnknownFormat) =>
            {
                self.set_busy(false);
                self.ask_format(data);
            }
            Err(kontofux_app::bank_service::BankFailure::Bank(error))
                if error.kind == BankErrorKind::InvalidRequest =>
            {
                log::warn!("Could not read a statement file: {error}");
                self.show_error(&match format {
                    Some(format) => {
                        gettext("The file is not a valid {format} statement.").replace("{format}", format_name(format))
                    }
                    None => gettext("The file is not a valid bank statement."),
                });
            }
            Err(kontofux_app::bank_service::BankFailure::Bank(error)) if error.kind == BankErrorKind::Unsupported => {
                log::warn!("Could not read a statement file: {error}");
                self.show_error(&gettext("Kontofux can't import this kind of statement file."));
            }
            Err(failure) => self.show_error(&failure.user_message()),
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
        {
            let session = app.session();
            let Some(session) = session.as_ref() else {
                return;
            };
            let has_accounts = session.database.account_groups.iter().any(|group| !group.accounts.is_empty());
            for members in &groups {
                let members: Vec<&ParsedStatement> = members.iter().map(|&i| &statements[i]).collect();
                let first = members[0];
                let group = plain_text::preferences_group(
                    &statement_title(first, rows.len()),
                    &group_description(&members, format),
                );
                let combo = plain_text::combo_row(&gettext("Import Into"));
                combo.set_model(Some(&combo_items(&self.accounts)));
                let (target, hint) = initial_choice(&session.database.match_import_account(first), has_accounts);
                combo.set_selected(target_position(target, &self.accounts));
                if let Some(hint) = hint {
                    combo.set_subtitle(&hint_text(hint));
                }
                let preview = plain_text::action_row(&gettext("Preview"), "");
                group.add(&combo);
                group.add(&preview);
                content.add(&group);
                rows.push(StatementRows { combo, preview, generation: Rc::new(Cell::new(0)) });
            }
        }
        self.statements.replace(statements);
        self.groups.replace(groups);
        self.rows.replace(rows);
        for index in 0..self.rows.borrow().len() {
            self.update_preview(index);
            let weak = Rc::downgrade(self);
            let button = import_button.downgrade();
            self.rows.borrow()[index].combo.connect_selected_notify(move |_| {
                if let Some(import) = weak.upgrade() {
                    import.update_preview(index);
                    if let Some(button) = button.upgrade() {
                        button.set_sensitive(import.has_targets());
                    }
                }
            });
        }
        import_button.set_sensitive(self.has_targets());
        let weak = Rc::downgrade(self);
        import_button.connect_clicked(move |_| {
            if let Some(import) = weak.upgrade() {
                import.apply();
            }
        });
        self.navigation.push(&page(&gettext("Statements"), &content, Some(&import_button)));
    }

    /// The target of each statement (each takes its group's choice).
    fn targets(&self) -> Vec<Target> {
        let mut targets = vec![Target::Skip; self.statements.borrow().len()];
        for (members, row) in self.groups.borrow().iter().zip(self.rows.borrow().iter()) {
            let target = target_at(row.combo.selected(), &self.accounts);
            for &index in members {
                targets[index] = target;
            }
        }
        targets
    }

    fn has_targets(&self) -> bool {
        self.targets().iter().any(|target| *target != Target::Skip)
    }

    /// Recomputes the preview of the statements of group `index` off the
    /// main thread.
    fn update_preview(self: &Rc<Self>, index: usize) {
        let rows = self.rows.borrow();
        let row = &rows[index];
        let generation = row.generation.get() + 1;
        row.generation.set(generation);
        let statements: Vec<ParsedStatement> = {
            let all = self.statements.borrow();
            self.groups.borrow()[index].iter().map(|&i| all[i].clone()).collect()
        };
        // What the statements are imported into: a copy of the chosen
        // account, or a new account like the import would create.
        let (mut snapshot, account_id) = match target_at(row.combo.selected(), &self.accounts) {
            Target::Skip => {
                row.preview.set_subtitle(&gettext("Will not be imported"));
                return;
            }
            Target::NewAccount => {
                let mut db = Database::default();
                let id = create_account_from_statement(&mut db, &statements[0]);
                (db, id)
            }
            Target::Existing(id) => {
                let snapshot = self
                    .app
                    .upgrade()
                    .and_then(|app| app.session().as_ref().and_then(|session| session.database.account_snapshot(id)));
                let Some(snapshot) = snapshot else {
                    return;
                };
                (snapshot, id)
            }
        };
        row.preview.set_subtitle(&gettext("Checking for duplicates…"));
        let preview = row.preview.downgrade();
        let current = Rc::clone(&row.generation);
        glib::spawn_future_local(async move {
            let today = dates::today();
            let summary = gio::spawn_blocking(move || {
                let mut total = ImportSummary::default();
                for statement in &statements {
                    let now = kontofux_core::Timestamp::now();
                    add_summary(&mut total, &snapshot.import_transactions(statement, account_id, today, now));
                }
                total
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
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let targets = self.targets();
        let statements = self.statements.borrow();
        let today = dates::today();
        let imported = app.core().with_backup(kontofux_core::BackupReason::BeforeImport, |core| {
            core.mutate_with_undo(Change::Ledger, |db| {
                Ok::<_, std::convert::Infallible>(apply_import(
                    db,
                    &statements,
                    &targets,
                    today,
                    kontofux_core::Timestamp::now(),
                ))
            })
        });
        let Some(Ok((total, token))) = imported else {
            return;
        };
        if changed_nothing(&total) {
            // Nothing worth undoing: don't keep the copy for it.
            app.core().forget_undo(token);
            window.show_toast(&result_text(&total));
        } else {
            window.show_undo_toast(&result_text(&total), token);
        }
        self.dialog.close();
        crate::payment_orders_view::warn_executed_despite(&window, total.payments_executed_despite);
    }
}
