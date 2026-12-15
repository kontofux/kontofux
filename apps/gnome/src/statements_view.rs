/* statements_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Electronic statements: the "Statements" dialog of an account, a group or
// all accounts (one list per account, open in the default viewer, save a
// copy) and "Fetch New Statements"
// (see `kontofux_banking_app::statements`). Documents are stored encrypted
// (`kontofux_core::BlobStore`); encryption, decryption and file I/O run on
// worker threads. New statements are highlighted until opened or saved.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking::Response;
use kontofux_banking_app::statements::{self, ReceivedStatement, StatementScope};
use kontofux_core::extras::keys;
use kontofux_core::{Attachment, AttachmentError, StatementInfo, Timestamp};

use crate::accounts::AccountFilter;
use crate::application::KontofuxApplication;
use crate::bank_service;
use crate::detail_row::detail_row;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::KontofuxWindow;
use kontofux_app::bank_details::plain_row;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::dates::{format_date, format_timestamp, today};
use kontofux_app::detail_row::DetailTexts;

/// How a statement is listed: by number, else period, else arrival.
pub(crate) fn statement_title(info: Option<&StatementInfo>, received: Timestamp) -> String {
    let info = info.cloned().unwrap_or_default();
    match (info.number, info.year, info.period_start, info.period_end) {
        (Some(number), Some(year), ..) => {
            // Translators: an account statement's number and year, e.g. "Statement 5/2026".
            gettext("Statement {number}/{year}")
                .replace("{number}", &number.to_string())
                .replace("{year}", &year.to_string())
        }
        (_, _, Some(start), Some(end)) => {
            // Translators: an account statement's period, e.g. "Statement 01.05.2026 – 31.05.2026".
            gettext("Statement {start} – {end}")
                .replace("{start}", &format_date(start))
                .replace("{end}", &format_date(end))
        }
        _ => {
            let created = info.extras.get(keys::CREATED_ON).map(format_date);
            // Translators: a statement without number or period, by when the
            // bank made it or it arrived.
            gettext("Statement of {date}").replace("{date}", &created.unwrap_or_else(|| format_timestamp(received)))
        }
    }
}

/// What the bank has to tell with a statement: about the closing of the
/// account, which starts the time to object to it, and about its terms.
fn notes(info: Option<&StatementInfo>) -> Vec<DetailTexts> {
    let Some(extras) = info.map(|info| &info.extras) else { return Vec::new() };
    [
        // Translators: what a bank has to say about the closing of an
        // account, with the time to object ("Informationen zum
        // Rechnungsabschluss").
        plain_row(gettext("Information on the Closing of the Account"), extras.text(keys::CLOSING_INFORMATION)),
        // Translators: what a bank says about its terms and conditions
        // ("Informationen zu Kundenbedingungen").
        plain_row(gettext("Information on the Terms and Conditions"), extras.text(keys::TERMS)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// One account a statements dialog covers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopeAccount {
    id: u64,
    name: String,
    /// The account's group in the sidebar, where the dialog covers all
    /// groups: accounts of different banks often have the same name.
    group: Option<String>,
    /// Linked to a bank: its statements can be fetched.
    linked: bool,
}

/// What a statements dialog shows: the statements of one account, of a
/// group's accounts or of all accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    filter: AccountFilter,
    title: String,
    /// The accounts covered, in the sidebar's order.
    accounts: Vec<ScopeAccount>,
}

impl Scope {
    /// The scope of `filter` in `database`; `None` if its group or account
    /// is gone.
    fn of(database: &kontofux_core::Database, filter: AccountFilter) -> Option<Self> {
        let scoped = |account: &kontofux_core::Account, group: Option<&str>| ScopeAccount {
            id: account.id,
            name: account.name.clone(),
            group: group.map(str::to_owned),
            linked: database.account_link(account.id).is_some(),
        };
        let groups = &database.account_groups;
        let (name, accounts) = match filter {
            AccountFilter::All => {
                let accounts = groups.iter().flat_map(|group| group.accounts.iter().map(move |a| (a, &group.name)));
                (None, accounts.map(|(account, group)| scoped(account, Some(group))).collect())
            }
            AccountFilter::Group(id) => {
                let group = groups.iter().find(|group| group.id == id)?;
                (Some(group.name.as_str()), group.accounts.iter().map(|account| scoped(account, None)).collect())
            }
            AccountFilter::Account(id) => {
                let found = database.account(id)?;
                (Some(found.name.as_str()), vec![scoped(found, None)])
            }
        };
        let title = match name {
            // Translators: dialog title, e.g. "Statements – Girokonto" (an account's or a group's name).
            Some(name) => gettext("Statements – {account}").replace("{account}", name),
            None => gettext("Statements"),
        };
        Some(Scope { filter, title, accounts })
    }

    /// One account: its statements are listed without a heading, and an
    /// empty list speaks of "this account".
    fn is_single_account(&self) -> bool {
        matches!(self.filter, AccountFilter::Account(_))
    }

    /// Whether "Fetch New" is offered: some account in scope is linked.
    fn offers_fetch(&self) -> bool {
        self.accounts.iter().any(|account| account.linked)
    }

    /// What "Fetch New" fetches.
    fn statement_scope(&self) -> StatementScope {
        statement_scope(self.filter)
    }

    /// What the dialog says while there are no statements.
    fn empty_description(&self) -> String {
        if self.offers_fetch() {
            gettext("Electronic statements from your bank appear here once they have been fetched.")
        } else if self.is_single_account() {
            gettext("Link this account to a bank connection to fetch its electronic statements.")
        } else {
            gettext("Link an account to a bank connection to fetch its electronic statements.")
        }
    }

    /// The heading of an account's statements, and the line below it: its
    /// name and, among all accounts, its group; nothing if the dialog is
    /// about that account alone.
    fn heading<'a>(&self, account: &'a ScopeAccount) -> (&'a str, &'a str) {
        if self.is_single_account() {
            ("", "")
        } else {
            (&account.name, account.group.as_deref().unwrap_or_default())
        }
    }
}

/// Which accounts fetching statements for the sidebar's `filter` covers.
pub(crate) fn statement_scope(filter: AccountFilter) -> StatementScope {
    match filter {
        AccountFilter::All => StatementScope::All,
        AccountFilter::Group(id) => StatementScope::Group(id),
        AccountFilter::Account(id) => StatementScope::Account(id),
    }
}

/// Opens the "Statements" dialog of `filter`: one account, a group's
/// accounts or all accounts.
pub(crate) fn present(window: &KontofuxWindow, filter: AccountFilter) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    let Some(scope) = app.session().as_ref().and_then(|session| Scope::of(&session.database, filter)) else {
        return;
    };

    let content = gtk::Box::new(gtk::Orientation::Vertical, 24);
    let empty = adw::StatusPage::builder()
        .icon_name("x-office-document-symbolic")
        .title(gettext("No Statements"))
        .vexpand(true)
        .build();
    empty.set_plain_description(&scope.empty_description());
    let clamp =
        adw::Clamp::builder().child(&content).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    let scrolled = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&scrolled, Some("list"));

    let header = adw::HeaderBar::new();
    let fetch_button = gtk::Button::with_mnemonic(&gettext("_Fetch New"));
    fetch_button.set_tooltip_text(Some(&gettext("Fetch new statements from the bank")));
    fetch_button.set_visible(scope.offers_fetch());
    header.pack_start(&fetch_button);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&toolbar));

    let dialog = adw::Dialog::builder()
        .title(scope.title.as_str())
        .content_width(520)
        .content_height(560)
        .child(&toasts)
        .build();

    let view = Rc::new(View { app: app.downgrade(), window: window.downgrade(), scope, content, stack, toasts });
    view.refresh();

    let weak = Rc::downgrade(&view);
    fetch_button.connect_clicked(move |button| {
        let Some(view) = weak.upgrade() else {
            return;
        };
        let Some(window) = view.window.upgrade() else {
            return;
        };
        button.set_sensitive(false);
        let button = button.clone();
        glib::spawn_future_local(async move {
            if let Some(fetched) = fetch_new_statements(&window, view.scope.statement_scope()).await {
                view.toasts.add_toast(plain_text::toast(&fetched.message));
            }
            view.refresh();
            button.set_sensitive(true);
        });
    });
    // The view lives as long as the dialog.
    crate::widgets::keep_until_closed(&dialog, view);
    dialog.present(Some(window));
}

struct View {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    scope: Scope,
    /// One group of rows per account with statements.
    content: gtk::Box,
    stack: gtk::Stack,
    toasts: adw::ToastOverlay,
}

impl View {
    fn refresh(self: &Rc<Self>) {
        crate::widgets::remove_children(&self.content);
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let by_account: Vec<(&ScopeAccount, Vec<Attachment>)> = match app.session().as_ref() {
            Some(session) => self
                .scope
                .accounts
                .iter()
                .filter_map(|account| {
                    let statements: Vec<Attachment> =
                        session.database.statements_of(account.id).into_iter().cloned().collect();
                    (!statements.is_empty()).then_some((account, statements))
                })
                .collect(),
            None => Vec::new(),
        };
        self.stack.set_visible_child_name(if by_account.is_empty() { "empty" } else { "list" });
        for (account, statements) in by_account {
            let (title, description) = self.scope.heading(account);
            let group = plain_text::preferences_group(title, description);
            for statement in statements {
                group.add(&self.row(statement));
            }
            self.content.append(&group);
        }
    }

    /// The row of `statement`; one the bank has something to tell with can be
    /// expanded to read it.
    fn row(self: &Rc<Self>, statement: Attachment) -> gtk::Widget {
        let title = statement_title(statement.statement.as_ref(), statement.created_at);
        // Translators: "Received <date and time> · <file size>".
        let subtitle = gettext("Received {date} · {size}")
            .replace("{date}", &format_timestamp(statement.created_at))
            .replace("{size}", &glib::format_size(statement.size));
        let notes = notes(statement.statement.as_ref());
        let suffix = gtk::Box::builder().spacing(6).build();
        if statement.statement.as_ref().is_some_and(|info| !info.viewed) {
            let badge = gtk::Label::new(Some(&gettext("New")));
            badge.add_css_class("accent");
            badge.add_css_class("caption-heading");
            badge.set_valign(gtk::Align::Center);
            suffix.append(&badge);
        }
        let open = gtk::Button::from_icon_name("document-open-symbolic");
        open.set_tooltip_text(Some(&gettext("Open")));
        open.update_property(&[gtk::accessible::Property::Label(&gettext("Open"))]);
        let save = gtk::Button::from_icon_name("document-save-as-symbolic");
        save.set_tooltip_text(Some(&gettext("Save As…")));
        save.update_property(&[gtk::accessible::Property::Label(&gettext("Save As…"))]);
        for button in [&open, &save] {
            button.set_valign(gtk::Align::Center);
            button.add_css_class("flat");
            suffix.append(button);
        }

        let weak = Rc::downgrade(self);
        let attachment = statement.clone();
        open.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let attachment = attachment.clone();
                glib::spawn_future_local(async move { view.open(attachment).await });
            }
        });
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let attachment = statement.clone();
                glib::spawn_future_local(async move { view.save_as(attachment).await });
            }
        });
        if notes.is_empty() {
            let row = plain_text::action_row(&title, &subtitle);
            row.add_suffix(&suffix);
            row.set_activatable_widget(Some(&open));
            return row.upcast();
        }
        let row = plain_text::expander_row(&title, &subtitle);
        row.add_suffix(&suffix);
        // They can be long: made when they are read first.
        let pending = RefCell::new(notes);
        row.connect_expanded_notify(move |row| {
            if row.is_expanded() {
                pending.take().iter().for_each(|texts| row.add_row(&detail_row(texts, &[])));
            }
        });
        row.upcast()
    }

    fn toast(&self, message: &str) {
        self.toasts.add_toast(plain_text::toast(message));
    }

    /// Decrypts the statement into a private temporary file and opens it
    /// with the default app.
    async fn open(self: Rc<Self>, attachment: Attachment) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let Some(dir) = crate::paths::opened_documents_dir() else {
            self.toast(&gettext("The statement could not be opened."));
            return;
        };
        if app.session().is_none() {
            return;
        }
        let (id, name) = (attachment.id, attachment.file_name.clone());
        let target = dir.clone();
        let result = gio::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
            let data = crate::paths::attachment_store().read(&attachment).map_err(|e| e.to_string())?;
            crate::documents::write_private_copy(&target, &name, &data).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|_| Err("worker thread panicked".into()));
        let path = match result {
            Ok(path) => path,
            Err(e) => {
                log::warn!("Could not open a statement: {e}");
                self.toast(&gettext("The statement could not be opened."));
                return;
            }
        };
        self.mark_viewed(&app, id);
        {
            // The viewer has the document by then (see `crate::documents`).
            let path = path.clone();
            glib::timeout_add_local_once(crate::documents::COPY_LIFETIME, move || {
                crate::documents::remove_copy(&dir, &path);
            });
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if let Err(e) = launcher.launch_future(Some(&window)).await {
            log::warn!("Could not launch a viewer for a statement: {e}");
            self.toast(&gettext("No app to show the statement was found."));
        }
    }

    /// Saves a decrypted copy where the user chooses.
    async fn save_as(self: Rc<Self>, attachment: Attachment) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let file_dialog = gtk::FileDialog::builder()
            .title(gettext("Save Statement"))
            .initial_name(crate::documents::safe_file_name(&attachment.file_name))
            .build();
        let Ok(file) = file_dialog.save_future(Some(&window)).await else {
            return;
        };
        if app.session().is_none() {
            return;
        }
        let id = attachment.id;
        let data = gio::spawn_blocking(move || crate::paths::attachment_store().read(&attachment))
            .await
            .map_err(|_| "worker thread panicked".to_string())
            .and_then(|result| result.map_err(|e| e.to_string()));
        let written = match data {
            Ok(data) => file
                .replace_contents_future(data.to_vec(), None, false, gio::FileCreateFlags::REPLACE_DESTINATION)
                .await
                .map(|_| ())
                .map_err(|(_, e)| e.to_string()),
            Err(e) => Err(e),
        };
        match written {
            Ok(()) => {
                self.mark_viewed(&app, id);
                self.toast(&gettext("Statement saved"));
            }
            Err(e) => {
                log::warn!("Could not save a statement: {e}");
                self.toast(&gettext("The statement could not be saved."));
            }
        }
    }

    /// Marks a statement as seen (no longer "New") and saves.
    fn mark_viewed(self: &Rc<Self>, app: &KontofuxApplication, id: u64) {
        let marked = app.try_mutate(Change::Sidebar, |db| if db.mark_statement_viewed(id) { Ok(()) } else { Err(()) });
        if marked == Some(Ok(())) {
            self.refresh();
        }
    }
}

/// What fetching statements brought.
pub(crate) struct Fetched {
    /// A summary for a toast.
    pub(crate) message: String,
    /// How many new statements were stored.
    pub(crate) stored: usize,
}

/// What a fetch for `scope` says when the bank offers no statements there.
fn none_offered_text(scope: StatementScope) -> String {
    match scope {
        StatementScope::Account(_) => gettext("Your bank offers no electronic statements for this account."),
        StatementScope::All | StatementScope::Group(_) => {
            gettext("No bank offers electronic statements for these accounts.")
        }
    }
}

/// Fetches new statements for `scope`; each batch is stored encrypted and
/// saved before the bank may count it as delivered ([`Receiver`]).
/// Returns a summary for a toast; failures are shown in a dialog.
pub(crate) async fn fetch_new_statements(window: &KontofuxWindow, scope: StatementScope) -> Option<Fetched> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    // What the bank sends is stored before the database may lock.
    let _unlocked = app.hold_unlocked();
    let capabilities = match bank_service::capabilities(&app).await {
        Ok(capabilities) => capabilities,
        Err(failure) => {
            crate::bank_setup::show_failure(window, &gettext("Could Not Fetch Statements"), &failure);
            return None;
        }
    };
    let plans = app.session().as_ref().map(|s| statements::plan(&s.database, scope, capabilities.operations))?;
    if plans.is_empty() {
        return Some(Fetched { message: none_offered_text(scope), stored: 0 });
    }
    let mut stored = 0usize;
    // Documents the bank offers that Kontofux can't take: they stay new
    // at the bank.
    let mut left_at_bank = 0u32;
    let mut failures: Vec<BankFailure> = Vec::new();
    let progress = bank_service::ProgressScope::dialog(&app);
    let total = plans.len();
    for (index, plan) in plans.into_iter().enumerate() {
        if progress.is_cancelled() {
            break;
        }
        let name = crate::bank_sync::connection_name(&app, plan.connection_id);
        progress.set_step(&name, index + 1, total);
        let receiver = Receiver { plan, stored: Default::default() };
        let response = bank_service::run_storing(&app, receiver.plan.request(), &receiver).await;
        stored += receiver.stored.get();
        let outcomes = match response {
            Ok(Response::Statements(results)) => {
                statements::outcomes(&receiver.plan, results).map_err(BankFailure::Bank)
            }
            Ok(_) => Err(BankFailure::Interrupted("unexpected response to a statements request".into())),
            Err(failure) => Err(failure),
        };
        match outcomes {
            Ok(outcomes) => {
                for outcome in outcomes {
                    match outcome.result {
                        Ok(result) => left_at_bank = left_at_bank.saturating_add(result.left_at_bank),
                        Err(error) => failures.push(BankFailure::Bank(error)),
                    }
                }
            }
            Err(failure) => {
                let stop = failure.is_cancelled();
                failures.push(failure);
                if stop {
                    break;
                }
            }
        }
    }
    drop(progress);
    if let Some(failure) = failures.first() {
        crate::bank_setup::show_failure(window, &gettext("Could Not Fetch All Statements"), failure);
    }
    if left_at_bank > 0 {
        show_left_at_bank(window, left_at_bank);
    }
    let message = if stored == 0 {
        gettext("No new statements")
    } else {
        ngettext("{n} new statement", "{n} new statements", u32::try_from(stored).unwrap_or(u32::MAX))
            .replace("{n}", &stored.to_string())
    };
    Some(Fetched { message, stored })
}

/// Stores the statements of one plan's request as they arrive, at its
/// checkpoints.
struct Receiver {
    plan: statements::StatementPlan,
    /// How many new statements were stored.
    stored: std::cell::Cell<usize>,
}

impl bank_service::DocumentStore for Receiver {
    fn store<'a>(
        &'a self,
        app: &'a KontofuxApplication,
        documents: Vec<(u32, kontofux_banking::Statement)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + 'a>> {
        Box::pin(async move {
            // Hashing up to hundreds of MiB of documents: not on the main
            // thread.
            let plan = self.plan.clone();
            let paired = match gio::spawn_blocking(move || statements::pair(&plan, documents)).await {
                Ok(Ok(paired)) => paired,
                Ok(Err(error)) => {
                    log::error!("Statements that can't be stored arrived: {error}");
                    return false;
                }
                Err(_) => {
                    log::error!("Hashing the statements failed");
                    return false;
                }
            };
            let received = match app.session().as_ref() {
                Some(session) => statements::receive(&session.database, paired, today()),
                // Locked meanwhile: nothing is stored, so nothing counts as
                // delivered.
                None => return false,
            };
            let (new, failed) = store(app, received.new).await;
            self.stored.set(self.stored.get() + new);
            failed == 0
        })
    }
}

/// Tells the user that statements their bank offers can't be taken into
/// Kontofux (not a PDF, too large): the bank keeps offering them.
fn show_left_at_bank(window: &KontofuxWindow, count: u32) {
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Some Statements Stay at Your Bank")),
        Some(
            &ngettext(
                "Your bank offers {n} statement Kontofux can't store. It stays available in your online banking: download it there.",
                "Your bank offers {n} statements Kontofux can't store. They stay available in your online banking: download them there.",
                count,
            )
            .replace("{n}", &count.to_string()),
        ),
    );
    dialog.add_response("close", &gettext("_Close"));
    dialog.present(Some(window));
}

/// Encrypts each statement into a blob (worker thread), then records it;
/// the checkpoint that handed them over saves the database. Returns how
/// many were stored, and how many could not be (one stored already with the
/// same content counts as neither).
async fn store(app: &KontofuxApplication, received: Vec<ReceivedStatement>) -> (usize, usize) {
    let mut stored = 0;
    let mut failed = 0;
    let total = received.len();
    for (index, statement) in received.into_iter().enumerate() {
        if app.session().is_none() {
            // Locked meanwhile: the rest can't be stored.
            return (stored, failed + (total - index));
        }
        let ReceivedStatement { statement, data } = statement;
        let blob = gio::spawn_blocking(move || crate::paths::attachment_store().write(&data)).await;
        let blob = match blob {
            Ok(Ok(blob)) => blob,
            Ok(Err(e)) => {
                log::error!("Could not store a statement: {e}");
                failed += 1;
                continue;
            }
            Err(_) => {
                log::error!("Could not store a statement: worker thread panicked");
                failed += 1;
                continue;
            }
        };
        let blob_id = blob.id;
        let added = app.try_mutate(Change::Sidebar, |db| db.add_statement(statement, blob, Timestamp::now()));
        match recorded(added) {
            Recorded::Stored => {
                stored += 1;
                continue;
            }
            Recorded::AlreadyStored => {}
            Recorded::NotKept => failed += 1,
        }
        if let Err(e) = crate::paths::attachment_store().remove(blob_id) {
            log::warn!("Could not remove an unused statement file: {e}");
        }
    }
    (stored, failed)
}

/// What became of a statement the database was asked to record.
#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    Stored,
    /// The same document is stored already.
    AlreadyStored,
    /// Its account was deleted meanwhile, or the database locked: not
    /// kept, so the bank must offer it again.
    NotKept,
}

fn recorded(added: Option<Result<u64, AttachmentError>>) -> Recorded {
    match added {
        Some(Ok(_)) => Recorded::Stored,
        Some(Err(AttachmentError::Duplicate(_))) => Recorded::AlreadyStored,
        Some(Err(AttachmentError::UnknownAccount(_))) | None => Recorded::NotKept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a statement of an account deleted while the fetch ran
    /// counted as neither stored nor failed, so the bank was told it had
    /// arrived.
    #[test]
    fn a_statement_of_a_deleted_account_is_not_kept() {
        assert_eq!(recorded(Some(Err(AttachmentError::UnknownAccount(3)))), Recorded::NotKept);
        assert_eq!(recorded(None), Recorded::NotKept);
        assert_eq!(recorded(Some(Err(AttachmentError::Duplicate(1)))), Recorded::AlreadyStored);
        assert_eq!(recorded(Some(Ok(1))), Recorded::Stored);
    }

    /// A database with a linked "Giro" and an unlinked "Savings" in "Bank",
    /// and "Cash" in "Wallet".
    fn database() -> (kontofux_core::Database, u64, u64, u64) {
        use kontofux_core::{
            AccountType, BackendId, BankAccount, ConnectionKind, Currency, FinTsPinTan, LinkDecision, Money,
        };
        let mut db = kontofux_core::Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        let cash = db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        let remote =
            BankAccount { backend_ref: Some("10".into()), currency: Some(Currency::EUR), ..Default::default() };
        db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(giro))]).unwrap();
        (db, giro, savings, cash)
    }

    fn ids(scope: &Scope) -> Vec<u64> {
        scope.accounts.iter().map(|account| account.id).collect()
    }

    #[test]
    fn a_scope_covers_the_accounts_of_the_sidebar_selection() {
        let (db, giro, savings, cash) = database();
        let (bank, wallet) = (db.account_groups[0].id, db.account_groups[1].id);

        let all = Scope::of(&db, AccountFilter::All).unwrap();
        assert_eq!((all.title.as_str(), ids(&all)), ("Statements", vec![giro, savings, cash]));
        let group = Scope::of(&db, AccountFilter::Group(bank)).unwrap();
        assert_eq!((group.title.as_str(), ids(&group)), ("Statements – Bank", vec![giro, savings]));
        let account = Scope::of(&db, AccountFilter::Account(cash)).unwrap();
        assert_eq!((account.title.as_str(), ids(&account)), ("Statements – Cash", vec![cash]));
        assert_eq!(ids(&Scope::of(&db, AccountFilter::Group(wallet)).unwrap()), [cash]);
    }

    #[test]
    fn a_scope_of_a_deleted_group_or_account_is_none() {
        let (db, ..) = database();
        assert!(Scope::of(&db, AccountFilter::Account(999)).is_none());
        assert!(Scope::of(&db, AccountFilter::Group(999)).is_none());
    }

    #[test]
    fn fetching_is_offered_where_an_account_in_scope_is_linked() {
        let (db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let offers = |filter| Scope::of(&db, filter).unwrap().offers_fetch();
        assert!(offers(AccountFilter::All));
        assert!(offers(AccountFilter::Account(giro)));
        assert!(!offers(AccountFilter::Account(savings)));
        assert!(!offers(AccountFilter::Group(wallet)));
    }

    #[test]
    fn an_empty_dialog_tells_how_statements_get_there() {
        let (db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let text = |filter| Scope::of(&db, filter).unwrap().empty_description();
        let fetched = "Electronic statements from your bank appear here once they have been fetched.";
        assert_eq!(text(AccountFilter::Account(giro)), fetched);
        assert_eq!(text(AccountFilter::All), fetched);
        assert_eq!(
            text(AccountFilter::Account(savings)),
            "Link this account to a bank connection to fetch its electronic statements."
        );
        assert_eq!(
            text(AccountFilter::Group(wallet)),
            "Link an account to a bank connection to fetch its electronic statements."
        );
    }

    #[test]
    fn statements_are_headed_by_their_account_unless_the_dialog_is_about_one() {
        let (db, giro, ..) = database();
        let all = Scope::of(&db, AccountFilter::All).unwrap();
        assert_eq!(all.heading(&all.accounts[0]), ("Giro", "Bank"));
        let group = Scope::of(&db, AccountFilter::Group(db.account_groups[0].id)).unwrap();
        assert_eq!(group.heading(&group.accounts[0]), ("Giro", ""), "the title names the group");
        let single = Scope::of(&db, AccountFilter::Account(giro)).unwrap();
        assert_eq!(single.heading(&single.accounts[0]), ("", ""));
    }

    #[test]
    fn accounts_of_the_same_name_at_two_banks_are_told_apart() {
        use kontofux_core::{AccountType, Currency, Money};
        let (mut db, ..) = database();
        db.add_account("Other Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));

        let all = Scope::of(&db, AccountFilter::All).unwrap();

        let giros: Vec<_> = all.accounts.iter().map(|a| all.heading(a)).filter(|(name, _)| *name == "Giro").collect();
        assert_eq!(giros, [("Giro", "Bank"), ("Giro", "Other Bank")]);
    }

    #[test]
    fn the_fetch_scope_follows_the_selection() {
        assert_eq!(statement_scope(AccountFilter::All), StatementScope::All);
        assert_eq!(statement_scope(AccountFilter::Group(3)), StatementScope::Group(3));
        assert_eq!(statement_scope(AccountFilter::Account(4)), StatementScope::Account(4));
        assert_eq!(
            none_offered_text(StatementScope::Account(4)),
            "Your bank offers no electronic statements for this account."
        );
        assert_eq!(none_offered_text(StatementScope::All), none_offered_text(StatementScope::Group(3)));
    }

    #[test]
    fn statements_are_titled_by_what_is_known() {
        let numbered = StatementInfo { year: Some(2026), number: Some(5), ..StatementInfo::default() };
        assert_eq!(statement_title(Some(&numbered), Timestamp(0)), "Statement 5/2026");
        let received = statement_title(None, Timestamp(1_780_000_000));
        assert!(received.starts_with("Statement of "), "{received}");
        let mut extras = kontofux_core::BankExtras::builder();
        extras.put(keys::CREATED_ON, kontofux_core::Date::new(2026, 6, 1));
        let created = StatementInfo { extras: extras.build(), ..StatementInfo::default() };
        assert_eq!(statement_title(Some(&created), Timestamp(1_780_000_000)), "Statement of 2026-06-01");
    }

    #[test]
    fn what_the_bank_has_to_tell_with_a_statement_is_shown() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras
            .text(keys::CLOSING_INFORMATION, "Einwendungen gegen den Rechnungsabschluss innerhalb von sechs Wochen.")
            .text(keys::TERMS, "Neue Allgemeine Geschäftsbedingungen ab Januar.")
            .text(keys::ADVERTISEMENT, "Jetzt sparen!");
        let info = StatementInfo { extras: extras.build(), ..StatementInfo::default() };
        let rows = notes(Some(&info));
        let titles: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Information on the Closing of the Account", "Information on the Terms and Conditions"],
            "no advertisement"
        );
        assert!(notes(None).is_empty() && notes(Some(&StatementInfo::default())).is_empty());
        crate::display_test::assert_rows_fit(rows);
    }
}
