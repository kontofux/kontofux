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

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking::{BankErrorKind, FileFormat, RequestProblem, Response};
use kontofux_banking_app::import as file_import;
use kontofux_core::{
    sepa, AccountType, Currency, Database, ImportAccountMatch, ImportSummary, Money, ParsedStatement,
    MAX_IMPORT_FILE_LEN,
};

use crate::application::KontofuxApplication;
use crate::bank_service;
use crate::bank_setup::{action_button, page};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::dates::{self, format_date};

/// Where a statement goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Skip,
    Existing(u64),
    /// A new account made from the statement's own details.
    NewAccount,
}

/// Why the user has to choose the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hint {
    SeveralMatch,
    NoneMatches,
    NotIdentified,
}

/// The preselected target for a match result, and a hint if the user must
/// decide. Only a unique match is preselected, and a new account for a
/// statement that names its account while there are no accounts at all
/// (a first import).
pub(crate) fn initial_choice(found: &ImportAccountMatch, has_accounts: bool) -> (Target, Option<Hint>) {
    match found {
        ImportAccountMatch::Matched(id) => (Target::Existing(*id), None),
        ImportAccountMatch::Ambiguous(_) => (Target::Skip, Some(Hint::SeveralMatch)),
        ImportAccountMatch::NoMatch if !has_accounts => (Target::NewAccount, None),
        ImportAccountMatch::NoMatch => (Target::Skip, Some(Hint::NoneMatches)),
        ImportAccountMatch::NoIdentifier => (Target::Skip, Some(Hint::NotIdentified)),
    }
}

/// The account a statement names, comparable between statements: its IBAN,
/// else bank code and account number (leading zeros ignored). `None` if it
/// names none.
fn account_key(statement: &ParsedStatement) -> Option<String> {
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    if let Some(iban) = non_empty(&statement.iban) {
        return Some(format!("iban:{}", sepa::normalize_iban(iban)));
    }
    match (non_empty(&statement.bank_code), non_empty(&statement.account_number)) {
        (Some(code), Some(number)) => Some(format!("account:{code}/{}", number.trim_start_matches('0'))),
        _ => None,
    }
}

/// The statements of a file grouped by the account they name, in file
/// order (statements naming no account stay alone): a file often holds one
/// statement per day of the same account, which takes one choice.
pub(crate) fn group_statements(statements: &[ParsedStatement]) -> Vec<Vec<usize>> {
    let mut groups: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        let key = account_key(statement);
        match groups.iter_mut().find(|(group_key, _)| key.is_some() && *group_key == key) {
            Some((_, members)) => members.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    groups.into_iter().map(|(_, members)| members).collect()
}

/// Adds `summary` to `total`.
fn add_summary(total: &mut ImportSummary, summary: &ImportSummary) {
    total.imported += summary.imported;
    total.skipped_duplicates += summary.skipped_duplicates;
    total.completed += summary.completed;
    total.skipped_entries += summary.skipped_entries;
    total.replaced_pending += summary.replaced_pending;
    total.reconciled_payments += summary.reconciled_payments;
    total.payments_executed_despite += summary.payments_executed_despite;
}

/// Imports each statement into its target (`targets[i]` for
/// `statements[i]`). "New Account" creates one account per account the
/// statements name, not one per statement: statements of an account that
/// this import already created go into it.
pub(crate) fn apply_import(
    db: &mut Database,
    statements: &[ParsedStatement],
    targets: &[Target],
    today: kontofux_core::Date,
    now: kontofux_core::Timestamp,
) -> ImportSummary {
    let mut created: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut total = ImportSummary::default();
    for (statement, target) in statements.iter().zip(targets) {
        let account_id = match *target {
            Target::Skip => continue,
            Target::Existing(id) if db.account(id).is_some() => id,
            Target::Existing(_) => continue,
            Target::NewAccount => match account_key(statement) {
                Some(key) => *created.entry(key).or_insert_with(|| create_account_from_statement(db, statement)),
                None => create_account_from_statement(db, statement),
            },
        };
        add_summary(&mut total, &db.import_transactions(statement, account_id, today, now));
    }
    total
}

fn hint_text(hint: Hint) -> String {
    match hint {
        Hint::SeveralMatch => gettext("Several accounts match this statement. Choose one."),
        Hint::NoneMatches => gettext("No account matches this statement. Choose one or create a new account."),
        Hint::NotIdentified => gettext("The file doesn't name the account. Choose one."),
    }
}

/// The combo row position of `target` (see `combo_items`).
pub(crate) fn target_position(target: Target, accounts: &[(u64, String)]) -> u32 {
    match target {
        Target::Skip => 0,
        Target::Existing(id) => accounts.iter().position(|(a, _)| *a == id).map_or(0, |i| i as u32 + 1),
        Target::NewAccount => accounts.len() as u32 + 1,
    }
}

/// The target at combo row position `position`.
pub(crate) fn target_at(position: u32, accounts: &[(u64, String)]) -> Target {
    match position as usize {
        0 => Target::Skip,
        i if i <= accounts.len() => Target::Existing(accounts[i - 1].0),
        _ => Target::NewAccount,
    }
}

fn combo_items(accounts: &[(u64, String)]) -> gtk::StringList {
    let items = gtk::StringList::new(&[&gettext("Do Not Import")]);
    for (_, label) in accounts {
        items.append(label);
    }
    items.append(&gettext("New Account"));
    items
}

/// What an import into an existing account would do.
pub(crate) fn preview_text(summary: &ImportSummary) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = vec![
        ngettext("{n} new entry", "{n} new entries", count(summary.imported))
            .replace("{n}", &summary.imported.to_string()),
        ngettext("{n} already imported", "{n} already imported", count(summary.skipped_duplicates))
            .replace("{n}", &summary.skipped_duplicates.to_string()),
    ];
    if summary.completed > 0 {
        parts.push(completed_text(summary.completed));
    }
    if summary.replaced_pending > 0 {
        parts.push(
            ngettext("{n} pending entry replaced", "{n} pending entries replaced", count(summary.replaced_pending))
                .replace("{n}", &summary.replaced_pending.to_string()),
        );
    }
    if summary.skipped_entries > 0 {
        parts.push(skipped_text(summary.skipped_entries));
    }
    if summary.reconciled_payments > 0 {
        parts.push(
            ngettext("{n} sent payment recognised", "{n} sent payments recognised", count(summary.reconciled_payments))
                .replace("{n}", &summary.reconciled_payments.to_string()),
        );
    }
    parts.join(" · ")
}

/// How many stored transactions learned something the bank says about
/// them.
pub(crate) fn completed_text(completed: usize) -> String {
    // Translators: {n} transactions that were there already.
    ngettext(
        "{n} completed with more details",
        "{n} completed with more details",
        u32::try_from(completed).unwrap_or(u32::MAX),
    )
    .replace("{n}", &completed.to_string())
}

/// How many entries of a file were not importable.
fn skipped_text(skipped: usize) -> String {
    ngettext(
        "{n} entry skipped (no booking or no date)",
        "{n} entries skipped (no booking or no date)",
        u32::try_from(skipped).unwrap_or(u32::MAX),
    )
    .replace("{n}", &skipped.to_string())
}

/// Whether an import left every transaction as it was.
fn changed_nothing(total: &ImportSummary) -> bool {
    total.imported == 0 && total.replaced_pending == 0 && total.completed == 0
}

/// The result of the whole import, for a toast.
pub(crate) fn result_text(total: &ImportSummary) -> String {
    if changed_nothing(total) {
        let nothing = gettext("Nothing new to import");
        return match total.skipped_entries {
            0 => nothing,
            skipped => format!("{nothing} · {}", skipped_text(skipped)),
        };
    }
    // Translators: e.g. "Imported: 12 new entries · 3 already imported".
    gettext("Imported: {summary}").replace("{summary}", &preview_text(total))
}

fn format_name(format: FileFormat) -> &'static str {
    match format {
        FileFormat::Camt => "camt",
        FileFormat::Mt940 => "MT940",
        FileFormat::Mt942 => "MT942",
    }
}

/// A statement's title: its account holder, IBAN, account number, or
/// ordinal.
fn statement_title(statement: &ParsedStatement, index: usize) -> String {
    statement
        .account_name
        .clone()
        .or_else(|| statement.iban.clone())
        .or_else(|| {
            statement.account_number.as_ref().map(|number| match &statement.bank_code {
                Some(code) => format!("{code} / {number}"),
                None => number.clone(),
            })
        })
        .unwrap_or_else(|| gettext("Statement {n}").replace("{n}", &(index + 1).to_string()))
}

/// Format, entry count and date range of a statement.
fn statement_description(statement: &ParsedStatement, format: FileFormat) -> String {
    let mut parts = vec![format_name(format).to_owned()];
    if statement.account_name.is_some() {
        if let Some(iban) = &statement.iban {
            parts.push(iban.clone());
        }
    }
    let count = statement.transactions.len();
    parts.push(
        ngettext("{n} entry", "{n} entries", u32::try_from(count).unwrap_or(u32::MAX))
            .replace("{n}", &count.to_string()),
    );
    let first = statement.transactions.iter().map(|t| t.booking_date).min();
    let last = statement.transactions.iter().map(|t| t.booking_date).max();
    if let (Some(first), Some(last)) = (first, last) {
        // Translators: a range of dates, e.g. "01.05.2026 – 31.05.2026".
        parts.push(
            gettext("{first} – {last}").replace("{first}", &format_date(first)).replace("{last}", &format_date(last)),
        );
    }
    parts.join(" · ")
}

/// Format, statement count, entry count and date range of a group of
/// statements of one account.
fn group_description(statements: &[&ParsedStatement], format: FileFormat) -> String {
    let [single] = statements else {
        let mut parts = vec![format_name(format).to_owned()];
        if let Some(first) = statements.first() {
            if first.account_name.is_some() {
                if let Some(iban) = &first.iban {
                    parts.push(iban.clone());
                }
            }
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        parts.push(
            ngettext("{n} statement", "{n} statements", count(statements.len()))
                .replace("{n}", &statements.len().to_string()),
        );
        let entries: usize = statements.iter().map(|s| s.transactions.len()).sum();
        parts.push(ngettext("{n} entry", "{n} entries", count(entries)).replace("{n}", &entries.to_string()));
        let dates = || statements.iter().flat_map(|s| s.transactions.iter().map(|t| t.booking_date));
        if let (Some(first), Some(last)) = (dates().min(), dates().max()) {
            parts.push(
                gettext("{first} – {last}")
                    .replace("{first}", &format_date(first))
                    .replace("{last}", &format_date(last)),
            );
        }
        return parts.join(" · ");
    };
    statement_description(single, format)
}

/// Creates an account from a statement's own details (in the "Imported
/// Accounts" group; the user can move it later).
fn create_account_from_statement(db: &mut Database, statement: &ParsedStatement) -> u64 {
    let name = statement
        .account_name
        .clone()
        .or_else(|| statement.iban.clone())
        .or_else(|| statement.account_number.clone())
        .unwrap_or_else(|| gettext("Imported Account"));
    let currency = statement
        .closing_balance
        .map(Money::currency)
        .or_else(|| statement.currency.as_deref().and_then(|c| Currency::new(c.trim()).ok()))
        .or_else(|| statement.transactions.first().map(|t| t.amount.currency()))
        .unwrap_or(Currency::EUR);
    let id = db.add_account(&gettext("Imported Accounts"), name, AccountType::Checking, Money::zero(currency));
    if let Some(account) = db.account_mut(id) {
        account.iban = statement.iban.as_deref().map(sepa::normalize_iban);
        account.bic = statement.bic.clone();
        account.bank_code = statement.bank_code.clone();
        account.account_number = statement.account_number.clone();
    }
    id
}

/// Reads a file of at most [`MAX_IMPORT_FILE_LEN`] bytes.
fn read_limited(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    file.take(MAX_IMPORT_FILE_LEN as u64 + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() > MAX_IMPORT_FILE_LEN {
        return Err(gettext("The file is too large."));
    }
    Ok(data)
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
        let capabilities = match bank_service::capabilities(&app).await {
            Ok(capabilities) => capabilities,
            Err(failure) => return self.show_error(&failure.user_message()),
        };
        if !capabilities.operations.import_files {
            return self.show_error(&gettext("Statement files can't be read on this system."));
        }
        // The data is kept in case the user has to name the format.
        let read = bank_service::run(&app, file_import::request(format, data.clone())).await;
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
            Err(bank_service::BankFailure::Bank(error)) if error.problem == Some(RequestProblem::UnknownFormat) => {
                self.set_busy(false);
                self.ask_format(data);
            }
            Err(bank_service::BankFailure::Bank(error)) if error.kind == BankErrorKind::InvalidRequest => {
                log::warn!("Could not read a statement file: {error}");
                self.show_error(&match format {
                    Some(format) => {
                        gettext("The file is not a valid {format} statement.").replace("{format}", format_name(format))
                    }
                    None => gettext("The file is not a valid bank statement."),
                });
            }
            Err(bank_service::BankFailure::Bank(error)) if error.kind == BankErrorKind::Unsupported => {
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
        let imported = app.mutate_with_undo(Change::Ledger, |db| {
            Ok::<_, std::convert::Infallible>(apply_import(
                db,
                &statements,
                &targets,
                today,
                kontofux_core::Timestamp::now(),
            ))
        });
        let Some(Ok((total, token))) = imported else {
            return;
        };
        if changed_nothing(&total) {
            // Nothing worth undoing: don't keep the copy for it.
            app.forget_undo(token);
            window.show_toast(&result_text(&total));
        } else {
            window.show_undo_toast(&result_text(&total), token);
        }
        self.dialog.close();
        crate::payment_orders_view::warn_executed_despite(&window, total.payments_executed_despite);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> Vec<(u64, String)> {
        vec![(4, "Giro (Bank)".into()), (9, "Savings (Bank)".into())]
    }

    #[test]
    fn only_a_unique_match_is_preselected() {
        assert_eq!(initial_choice(&ImportAccountMatch::Matched(4), true), (Target::Existing(4), None));
        assert_eq!(
            initial_choice(&ImportAccountMatch::Ambiguous(vec![4, 9]), true),
            (Target::Skip, Some(Hint::SeveralMatch))
        );
        assert_eq!(initial_choice(&ImportAccountMatch::NoMatch, true), (Target::Skip, Some(Hint::NoneMatches)));
        assert_eq!(initial_choice(&ImportAccountMatch::NoIdentifier, true), (Target::Skip, Some(Hint::NotIdentified)));
    }

    #[test]
    fn a_first_import_preselects_a_new_account_for_identified_statements() {
        assert_eq!(initial_choice(&ImportAccountMatch::NoMatch, false), (Target::NewAccount, None));
        assert_eq!(
            initial_choice(&ImportAccountMatch::NoIdentifier, false),
            (Target::Skip, Some(Hint::NotIdentified)),
            "nothing to name the account after"
        );
    }

    fn daily_statement(iban: Option<&str>, day: u32, purpose: &str) -> ParsedStatement {
        ParsedStatement {
            iban: iban.map(Into::into),
            transactions: vec![kontofux_core::Transaction {
                purpose: purpose.into(),
                amount: Money::from_minor(-500, Currency::EUR),
                booking_date: kontofux_core::Date::new(2026, 5, day).unwrap(),
                ..kontofux_core::Transaction::default()
            }],
            ..ParsedStatement::default()
        }
    }

    #[test]
    fn statements_of_one_account_are_grouped() {
        let statements = [
            daily_statement(Some("DE89370400440532013000"), 1, "a"),
            daily_statement(None, 1, "b"),
            daily_statement(Some("DE89 3704 0044 0532 0130 00"), 2, "c"),
            daily_statement(None, 2, "d"),
            daily_statement(Some("DE02120300000000202051"), 2, "e"),
        ];

        assert_eq!(group_statements(&statements), [vec![0, 2], vec![1], vec![3], vec![4]]);
    }

    #[test]
    fn new_account_for_several_statements_of_one_account_creates_one_account() {
        let mut db = Database::default();
        let statements = [
            daily_statement(Some("DE89370400440532013000"), 1, "rent"),
            daily_statement(Some("DE89370400440532013000"), 2, "power"),
        ];
        let today = kontofux_core::Date::new(2026, 11, 16).unwrap();

        let summary = apply_import(
            &mut db,
            &statements,
            &[Target::NewAccount, Target::NewAccount],
            today,
            kontofux_core::Timestamp(0),
        );

        let accounts: Vec<u64> = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id).collect();
        assert_eq!(accounts.len(), 1);
        assert_eq!(summary.imported, 2);
        assert!(db.transactions.iter().all(|tx| tx.account_id == accounts[0]));
    }

    #[test]
    fn new_account_never_reuses_an_account_the_import_did_not_create() {
        let mut db = Database::default();
        let existing = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.account_mut(existing).unwrap().iban = Some("DE89370400440532013000".into());
        let statements = [daily_statement(Some("DE89370400440532013000"), 1, "rent")];
        let today = kontofux_core::Date::new(2026, 11, 16).unwrap();

        apply_import(&mut db, &statements, &[Target::NewAccount], today, kontofux_core::Timestamp(0));

        assert_eq!(db.account_groups.iter().flat_map(|g| &g.accounts).count(), 2, "the user asked for a new one");
        assert!(db.transactions.iter().all(|tx| tx.account_id != existing));
    }

    #[test]
    fn combo_positions_round_trip() {
        let accounts = accounts();
        for target in [Target::Skip, Target::Existing(4), Target::Existing(9), Target::NewAccount] {
            assert_eq!(target_at(target_position(target, &accounts), &accounts), target);
        }
        assert_eq!(target_position(Target::Existing(77), &accounts), 0, "a vanished account is not chosen");
    }

    #[test]
    fn previews_and_results_count_what_happens() {
        let summary = ImportSummary {
            imported: 3,
            skipped_duplicates: 1,
            completed: 0,
            replaced_pending: 0,
            skipped_entries: 0,
            reconciled_payments: 0,
            payments_executed_despite: 0,
            balance_updated: true,
        };
        assert_eq!(preview_text(&summary), "3 new entries · 1 already imported");
        let with_pending = ImportSummary { replaced_pending: 2, ..summary };
        assert!(preview_text(&with_pending).ends_with("2 pending entries replaced"));
        let with_skipped = ImportSummary { skipped_entries: 1, ..summary };
        assert!(preview_text(&with_skipped).ends_with("1 entry skipped (no booking or no date)"));
        let with_payment = ImportSummary { reconciled_payments: 1, ..summary };
        assert!(preview_text(&with_payment).ends_with("1 sent payment recognised"));
        let completing = ImportSummary { imported: 0, skipped_duplicates: 4, completed: 2, ..summary };
        assert_eq!(
            result_text(&completing),
            "Imported: 0 new entries · 4 already imported · 2 completed with more details"
        );
        assert_eq!(result_text(&ImportSummary::default()), "Nothing new to import");
        assert!(result_text(&summary).starts_with("Imported: 3 new entries"));
    }

    #[test]
    fn new_accounts_take_the_statements_details() {
        let mut db = Database::default();
        let statement = ParsedStatement {
            bank_code: Some("12030000".into()),
            account_number: Some("202051".into()),
            currency: Some("CHF".into()),
            ..ParsedStatement::default()
        };
        let id = create_account_from_statement(&mut db, &statement);
        let account = db.account(id).unwrap();
        assert_eq!(account.name, "202051");
        assert_eq!(account.bank_code.as_deref(), Some("12030000"));
        assert_eq!(account.currency().as_str(), "CHF");
        assert_eq!(statement_title(&statement, 0), "12030000 / 202051");
    }
}
