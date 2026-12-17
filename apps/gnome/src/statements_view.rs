/* statements_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The Statements tab: the electronic statements of the sidebar's selection
// (an account, a group or all accounts), newest first with a heading per
// year, in one virtualized `GtkListView`: ten accounts with ten years of
// statements are over a thousand. A statement opens in the default viewer
// or is saved as a copy; what the bank has to tell with it has a button of
// its own. "Fetch New" downloads new ones (see
// `kontofux_banking_app::statements`). Documents are stored encrypted
// (`kontofux_core::BlobStore`); encryption, decryption and file I/O run on
// worker threads. New statements are marked until opened or saved.
//
// What is listed and said is `kontofux_app::statements_view`; the view is
// built once per window, which updates it while it is shown (see
// `crate::window`).

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking::Response;
use kontofux_banking_app::statements::{self, ReceivedStatement, StatementScope};
use kontofux_core::{Attachment, Database, Timestamp};

use crate::application::KontofuxApplication;
use crate::detail_row::detail_row;
use crate::item_list::{factory, fill, leave_to_list_item, list_view};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::row_stack::RowStack;
use crate::widgets::{self, with_item};
use crate::KontofuxWindow;
use kontofux_app::accounts::AccountFilter;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::bank_service::{DocumentStore, ProgressScope};
use kontofux_app::change::Change;
use kontofux_app::dates::today;
use kontofux_app::depot_rows::STATEMENTS_PAGE;
use kontofux_app::detail_row::DetailTexts;
use kontofux_app::statements_view::{
    new_text, none_offered_text, recorded, statement_items, Recorded, Scope, StatementItem, StatementTexts,
};

/// What the user asks of a statement or of the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StatementsAction {
    /// Fetch new statements for the selection.
    Fetch,
    /// Open the statement with this attachment id in the default viewer.
    Open(u64),
    /// Save a copy of it.
    SaveAs(u64),
    /// Show what the bank has to tell with a statement, and its title.
    ShowNotes(String, Vec<DetailTexts>),
}

type ActionHandler = Rc<dyn Fn(StatementsAction)>;

/// The tab's content.
pub(crate) struct StatementsView {
    content: gtk::Box,
    stack: gtk::Stack,
    empty: adw::StatusPage,
    fetch_button: gtk::Button,
    store: gio::ListStore,
    scrolled: gtk::ScrolledWindow,
    /// The selection the list shows: another one is shown from its top.
    shown: Cell<Option<AccountFilter>>,
}

impl std::fmt::Debug for StatementsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatementsView").field("shown", &self.shown).finish_non_exhaustive()
    }
}

const EMPTY: &str = "empty";
const LIST: &str = "list";

impl StatementsView {
    pub(crate) fn new(handler: impl Fn(StatementsAction) + 'static) -> Self {
        let handler: ActionHandler = Rc::new(handler);
        let fetch_button = gtk::Button::with_mnemonic(&gettext("_Fetch New"));
        fetch_button.set_tooltip_text(Some(&gettext("Fetch new statements from the bank")));
        let on_fetch = Rc::clone(&handler);
        fetch_button.connect_clicked(move |_| on_fetch(StatementsAction::Fetch));
        let header = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(6)
            .align(1.0)
            .margin_top(12)
            .margin_bottom(6)
            .margin_start(16)
            .margin_end(16)
            .build();
        header.append(&fetch_button);

        let empty = adw::StatusPage::builder()
            .icon_name("x-office-document-symbolic")
            .title(gettext("No Statements"))
            .vexpand(true)
            .build();
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let list = list_view(&store, &statement_factory(&handler));
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Statements"))]);
        list.connect_activate(move |list, position| {
            let item = list.model().and_then(|model| model.item(position)).and_downcast::<glib::BoxedAnyObject>();
            if let Some(StatementItem::Statement(row)) = item.map(|item| item.borrow::<StatementItem>().clone()) {
                handler(StatementsAction::Open(row.id));
            }
        });
        let scrolled = gtk::ScrolledWindow::builder().vexpand(true).child(&list).build();
        let stack = gtk::Stack::new();
        stack.add_named(&empty, Some(EMPTY));
        stack.add_named(&scrolled, Some(LIST));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&header);
        content.append(&stack);
        StatementsView { content, stack, empty, fetch_button, store, scrolled, shown: Cell::new(None) }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.content
    }

    /// Shows the statements of `filter` in `database`.
    pub(crate) fn update(&self, database: &Database, filter: AccountFilter) {
        let Some(scope) = Scope::of(database, filter) else {
            self.clear();
            return;
        };
        let to_top = self.shown.replace(Some(filter)) != Some(filter);
        let items = statement_items(database, &scope);
        self.fetch_button.set_visible(scope.offers_fetch());
        self.stack.set_visible_child_name(if items.is_empty() { EMPTY } else { LIST });
        if items.is_empty() {
            self.empty.set_plain_description(&scope.empty_description());
        }
        fill(&self.store, items, false);
        if to_top {
            self.scrolled.vadjustment().set_value(0.0);
        }
    }

    /// Forgets everything shown of the database.
    pub(crate) fn clear(&self) {
        self.store.remove_all();
        self.shown.set(None);
        self.fetch_button.set_visible(false);
        self.stack.set_visible_child_name(EMPTY);
    }
}

/// The widgets of one item of the list: a year's heading or a statement.
struct StatementWidgets {
    stack: RowStack,
    year: gtk::Label,
    statement: gtk::Box,
    texts: adw::ActionRow,
    new: gtk::Label,
    notes: gtk::Button,
    open: gtk::Button,
    save: gtk::Button,
    /// The item shown, for the buttons.
    bound: Rc<Cell<Option<StatementItem>>>,
}

impl StatementWidgets {
    fn new(handler: &ActionHandler) -> Self {
        let year = gtk::Label::builder().xalign(0.0).margin_start(8).margin_top(16).margin_bottom(6).build();
        year.add_css_class("title-4");

        let texts = plain_text::action_row("", "");
        texts.set_hexpand(true);
        leave_to_list_item(&texts);
        let new = gtk::Label::builder().label(new_text()).valign(gtk::Align::Center).build();
        new.add_css_class("accent");
        new.add_css_class("caption-heading");
        texts.add_suffix(&new);
        let button = |icon: &str, text: &str| {
            let button =
                gtk::Button::builder().icon_name(icon).valign(gtk::Align::Center).css_classes(["flat"]).build();
            widgets::set_tooltip_of_new(&button, text);
            button.update_property(&[gtk::accessible::Property::Label(text)]);
            button
        };
        let notes = button("dialog-information-symbolic", &gettext("Information from Your Bank"));
        let open = button("document-open-symbolic", &gettext("Open"));
        let save = button("document-save-as-symbolic", &gettext("Save As…"));
        let statement = gtk::Box::builder().margin_end(8).build();
        statement.append(&texts);
        for button in [&notes, &open, &save] {
            statement.append(button);
        }

        let bound: Rc<Cell<Option<StatementItem>>> = Rc::default();
        let on_click =
            |button: &gtk::Button, action: fn(&kontofux_app::statements_view::StatementRow) -> StatementsAction| {
                let (bound, handler) = (Rc::clone(&bound), Rc::clone(handler));
                button.connect_clicked(move |_| {
                    let item = bound.take();
                    let asked = match &item {
                        Some(StatementItem::Statement(row)) => Some(action(row)),
                        Some(StatementItem::Year(_)) | None => None,
                    };
                    // Before the handler, which may have the list changed.
                    bound.set(item);
                    if let Some(asked) = asked {
                        handler(asked);
                    }
                });
            };
        on_click(&notes, |row| StatementsAction::ShowNotes(row.texts("").title, row.notes()));
        on_click(&open, |row| StatementsAction::Open(row.id));
        on_click(&save, |row| StatementsAction::SaveAs(row.id));

        let stack = RowStack::new(&[year.upcast_ref(), statement.upcast_ref()]);
        StatementWidgets { stack, year, statement, texts, new, notes, open, save, bound }
    }

    /// Shows `item`; returns what a screen reader says for it.
    fn show(&self, item: &StatementItem) -> String {
        self.bound.set(Some(item.clone()));
        match item {
            StatementItem::Year(year) => {
                let year = year.to_string();
                self.year.set_label(&year);
                self.stack.show(&self.year);
                year
            }
            StatementItem::Statement(row) => {
                let StatementTexts { title, subtitle, new, accessible } = row.texts(&glib::format_size(row.size));
                self.texts.set_title(&title);
                self.texts.set_subtitle(&subtitle);
                self.new.set_visible(new);
                self.notes.set_visible(row.has_notes());
                // "Open" alone doesn't tell which one.
                for button in [&self.notes, &self.open, &self.save] {
                    button.update_property(&[gtk::accessible::Property::Description(&title)]);
                }
                self.stack.show(&self.statement);
                accessible
            }
        }
    }
}

fn statement_factory(handler: &ActionHandler) -> gtk::SignalListItemFactory {
    let handler = Rc::clone(handler);
    let build = move |_: &gtk::ListItem| {
        let widgets = StatementWidgets::new(&handler);
        let stack = widgets.stack.clone();
        (widgets, stack.upcast())
    };
    factory(build, |widgets: &StatementWidgets, item| {
        with_item(item, |bound: &StatementItem| {
            item.set_activatable(matches!(bound, StatementItem::Statement(_)));
            item.set_accessible_label(&widgets.show(bound));
        });
    })
}

/// Shows the `notes` the bank sent with the statement `title`.
fn present_notes(window: &KontofuxWindow, title: &str, notes: &[DetailTexts]) {
    let list = widgets::boxed_list();
    for texts in notes {
        list.append(&detail_row(texts, &[]));
    }
    let clamp =
        adw::Clamp::builder().child(&list).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&clamp)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&scrolled));
    adw::Dialog::builder().title(title).content_width(520).child(&toolbar).build().present(Some(window));
}

impl KontofuxWindow {
    /// The Statements tab, whose actions are carried out here.
    pub(crate) fn build_statements_view(&self) -> StatementsView {
        let weak = self.downgrade();
        StatementsView::new(move |action| {
            let Some(win) = weak.upgrade() else { return };
            match action {
                StatementsAction::Fetch => {
                    glib::spawn_future_local(async move {
                        let scope = kontofux_app::statements_view::statement_scope(win.imp().selected_filter.get());
                        if let Some(message) = fetch_new_statements(&win, scope).await {
                            win.show_toast(&message);
                        }
                    });
                }
                StatementsAction::Open(id) => {
                    if let Some(attachment) = win.statement(id) {
                        glib::spawn_future_local(async move { win.open_statement(attachment).await });
                    }
                }
                StatementsAction::SaveAs(id) => {
                    if let Some(attachment) = win.statement(id) {
                        glib::spawn_future_local(async move { win.save_statement_as(attachment).await });
                    }
                }
                StatementsAction::ShowNotes(title, notes) => present_notes(&win, &title, &notes),
            }
        })
    }

    /// Opens the Statements tab with the statements of `filter`, selected in
    /// the sidebar.
    pub(crate) fn show_statements(&self, filter: AccountFilter) {
        let imp = self.imp();
        // Emits `row-selected`, which shows the new selection.
        crate::accounts::select(&imp.account_list, filter);
        imp.view_stack.set_visible_child_name(STATEMENTS_PAGE);
    }

    /// The statement stored as attachment `id`, unless it is gone.
    fn statement(&self, id: u64) -> Option<Attachment> {
        self.app().with_database(|db| db.attachment(id).cloned()).flatten()
    }

    /// Decrypts the statement into a private temporary file and opens it
    /// with the default app.
    async fn open_statement(&self, attachment: Attachment) {
        let app = self.app();
        let Some(dir) = app.core().dirs().opened_documents_dir() else {
            self.show_toast(&gettext("The statement could not be opened."));
            return;
        };
        if app.session().is_none() {
            return;
        }
        let (id, name) = (attachment.id, attachment.file_name.clone());
        let target = dir.clone();
        let store = app.core().dirs().attachment_store();
        let result = gio::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
            let data = store.read(&attachment).map_err(|e| e.to_string())?;
            kontofux_platform::documents::write_private_copy(&target, &name, &data).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|_| Err("worker thread panicked".into()));
        let path = match result {
            Ok(path) => path,
            Err(e) => {
                log::warn!("Could not open a statement: {e}");
                self.show_toast(&gettext("The statement could not be opened."));
                return;
            }
        };
        self.mark_statement_viewed(id);
        {
            // The viewer has the document by then (see `kontofux_platform::documents`).
            let path = path.clone();
            glib::timeout_add_local_once(kontofux_platform::documents::COPY_LIFETIME, move || {
                kontofux_platform::documents::remove_copy(&dir, &path);
            });
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if let Err(e) = launcher.launch_future(Some(self)).await {
            log::warn!("Could not launch a viewer for a statement: {e}");
            self.show_toast(&gettext("No app to show the statement was found."));
        }
    }

    /// Saves a decrypted copy where the user chooses.
    async fn save_statement_as(&self, attachment: Attachment) {
        let app = self.app();
        let file_dialog = gtk::FileDialog::builder()
            .title(gettext("Save Statement"))
            .initial_name(kontofux_platform::documents::safe_file_name(&attachment.file_name))
            .build();
        let Ok(file) = file_dialog.save_future(Some(self)).await else {
            return;
        };
        if app.session().is_none() {
            return;
        }
        let id = attachment.id;
        let store = app.core().dirs().attachment_store();
        let data = gio::spawn_blocking(move || store.read(&attachment))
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
                self.mark_statement_viewed(id);
                self.show_toast(&gettext("Statement saved"));
            }
            Err(e) => {
                log::warn!("Could not save a statement: {e}");
                self.show_toast(&gettext("The statement could not be saved."));
            }
        }
    }

    /// Marks a statement as seen (no longer "New") and saves.
    fn mark_statement_viewed(&self, id: u64) {
        let _ =
            self.app()
                .core()
                .try_mutate(Change::Sidebar, |db| if db.mark_statement_viewed(id) { Ok(()) } else { Err(()) });
    }
}

/// Fetches new statements for `scope`; each batch is stored encrypted and
/// saved before the bank may count it as delivered ([`Receiver`]).
/// Returns what it brought, for a toast; failures are shown in a dialog.
async fn fetch_new_statements(window: &KontofuxWindow, scope: StatementScope) -> Option<String> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    // What the bank sends is stored before the database may lock.
    let _unlocked = app.core().hold_unlocked();
    let capabilities = match app.bank_service().capabilities().await {
        Ok(capabilities) => capabilities,
        Err(failure) => {
            crate::bank_setup::show_failure(window, &gettext("Could Not Fetch Statements"), &failure);
            return None;
        }
    };
    let plans = app.session().as_ref().map(|s| statements::plan(&s.database, scope, capabilities.operations))?;
    if plans.is_empty() {
        return Some(none_offered_text(scope));
    }
    let mut stored = 0usize;
    // Documents the bank offers that Kontofux can't take: they stay new
    // at the bank.
    let mut left_at_bank = 0u32;
    let mut failures: Vec<BankFailure> = Vec::new();
    let progress = ProgressScope::dialog(app.bank_service());
    let total = u32::try_from(plans.len()).unwrap_or(u32::MAX);
    for (number, plan) in (1..).zip(plans) {
        if progress.is_cancelled() {
            break;
        }
        let name = crate::bank_sync::connection_name(&app, plan.connection_id);
        progress.set_step(&name, number, total);
        let receiver = Receiver { app: app.clone(), plan, stored: Default::default() };
        let response = app.bank_service().run_storing(receiver.plan.request(), &receiver).await;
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
    Some(message)
}

/// Stores the statements of one plan's request as they arrive, at its
/// checkpoints.
struct Receiver {
    app: KontofuxApplication,
    plan: statements::StatementPlan,
    /// How many new statements were stored.
    stored: std::cell::Cell<usize>,
}

impl DocumentStore for Receiver {
    fn store(
        &self,
        documents: Vec<(u32, kontofux_banking::Statement)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + '_>> {
        let app = &self.app;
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
        let store = app.core().dirs().attachment_store();
        let blob = gio::spawn_blocking(move || store.write(&data)).await;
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
        let added = app.core().try_mutate(Change::Sidebar, |db| db.add_statement(statement, blob, Timestamp::now()));
        match recorded(added) {
            Recorded::Stored => {
                stored += 1;
                continue;
            }
            Recorded::AlreadyStored => {}
            Recorded::NotKept => failed += 1,
        }
        if let Err(e) = app.core().dirs().attachment_store().remove(blob_id) {
            log::warn!("Could not remove an unused statement file: {e}");
        }
    }
    (stored, failed)
}

#[cfg(test)]
mod tests {
    use kontofux_app::statements_view::notes;
    use kontofux_core::extras::keys;
    use kontofux_core::{AccountType, BlobId, BlobKey, Currency, Date, Money, NewStatement, StatementInfo, StoredBlob};

    use super::*;

    /// A database with an account of `count` statements, one a month until
    /// December 2026; the newest has something to tell.
    fn database(count: u32) -> Database {
        let mut db = Database::default();
        let account_id = db.add_account("Bank", "Girokonto".into(), AccountType::Checking, Money::zero(Currency::EUR));
        for n in 0..count {
            let hash: Vec<u8> = n.to_le_bytes().repeat(8);
            let blob = StoredBlob {
                id: BlobId(hash[..16].try_into().unwrap()),
                key: BlobKey::from_bytes(&hash.clone().try_into().unwrap()),
                size: 182_000,
                content_hash: hash.try_into().unwrap(),
            };
            let month = i64::from(count - 1 - n);
            let end = Date::new(2026, 12, 15).unwrap().add_days(-month * 30);
            let mut extras = kontofux_core::BankExtras::builder();
            if n + 1 == count {
                extras.text(keys::TERMS, "Neue Allgemeine Geschäftsbedingungen ab Januar.");
            }
            let info = StatementInfo {
                period_start: Some(end.add_days(-29)),
                period_end: Some(end),
                extras: extras.build(),
                ..StatementInfo::default()
            };
            let (file_name, media_type) = ("a.pdf".to_owned(), "application/pdf".to_owned());
            let new = NewStatement { account_id, file_name, media_type, info };
            db.add_statement(new, blob, Timestamp(1_780_401_600)).unwrap();
        }
        db
    }

    /// The tab with the statements of `database`, what is asked of it, and a
    /// window that isn't shown (to be destroyed).
    fn shown(database: &Database) -> (StatementsView, Rc<Cell<Vec<StatementsAction>>>, adw::ApplicationWindow) {
        let asked: Rc<Cell<Vec<StatementsAction>>> = Rc::default();
        let asks = Rc::clone(&asked);
        let view = StatementsView::new(move |action| {
            let mut all = asks.take();
            all.push(action);
            asks.set(all);
        });
        view.update(database, AccountFilter::All);
        let window = adw::ApplicationWindow::builder().content(view.widget()).build();
        lay_out(&view);
        (view, asked, window)
    }

    fn lay_out(view: &StatementsView) {
        view.widget().measure(gtk::Orientation::Horizontal, -1);
        view.widget().measure(gtk::Orientation::Vertical, 900);
        view.widget().allocate(900, 800, -1, None);
    }

    fn list(view: &StatementsView) -> gtk::ListView {
        view.scrolled.child().and_downcast().unwrap()
    }

    fn items(view: &StatementsView) -> Vec<gtk::Widget> {
        std::iter::successors(list(view).first_child(), gtk::Widget::next_sibling).collect()
    }

    /// The buttons in `widget` that are shown.
    fn buttons(widget: &gtk::Widget) -> Vec<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            return if button.get_visible() { vec![button.clone()] } else { Vec::new() };
        }
        std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .flat_map(|child| buttons(&child))
            .collect()
    }

    #[test]
    fn a_statement_s_row_and_buttons_ask_for_that_statement() {
        crate::display_test::with_gtk(|| {
            let database = database(2);
            let (view, asked, window) = shown(&database);
            let items = items(&view);
            assert_eq!(items.len(), 3, "a year and two statements");
            let newest = database.attachments[1].id;

            for button in buttons(&items[1]) {
                button.emit_clicked();
            }
            let asks = asked.take();
            let [StatementsAction::ShowNotes(title, notes), open, save] = &asks[..] else { panic!("{asks:?}") };
            assert_eq!((title.as_str(), notes.len()), ("Statement 2026-11-16 – 2026-12-15", 1));
            assert_eq!([open, save], [&StatementsAction::Open(newest), &StatementsAction::SaveAs(newest)]);
            assert_eq!(buttons(&items[2]).len(), 2, "the bank has nothing to tell with the other one");

            for position in 0..3u32 {
                list(&view).emit_by_name::<()>("activate", &[&position]);
            }
            let opened = [newest, database.attachments[0].id].map(StatementsAction::Open);
            assert_eq!(asked.take(), opened, "a year's heading opens nothing");
            window.destroy();
        });
    }

    /// Every row takes the keyboard focus, and so do its buttons (widgets
    /// that aren't on a screen don't pass it on by themselves).
    #[test]
    fn the_keyboard_focus_gets_to_every_row_and_button() {
        crate::display_test::with_gtk(|| {
            let (view, _, window) = shown(&database(2));
            let items = items(&view);
            assert!(items[0].grab_focus());
            for item in &items[1..] {
                assert!(list(&view).child_focus(gtk::DirectionType::TabForward));
                assert_eq!(gtk::prelude::GtkWindowExt::focus(&window).as_ref(), Some(item));
            }
            for button in items[1..].iter().flat_map(buttons) {
                assert!(button.grab_focus());
                assert_eq!(gtk::prelude::GtkWindowExt::focus(&window), Some(button.upcast()));
            }
            window.destroy();
        });
    }

    #[test]
    fn thousands_of_statements_make_widgets_only_for_those_in_view() {
        crate::display_test::with_gtk(|| {
            let mut database = database(3_000);
            let (view, _, window) = shown(&database);
            assert!(view.store.n_items() > 3_000);
            assert!(items(&view).len() < 400, "{} rows", items(&view).len());

            // Opening one changes its row only.
            let changes: Rc<Cell<Vec<(u32, u32)>>> = Rc::default();
            let seen = Rc::clone(&changes);
            view.store.connect_items_changed(move |_, _, removed, added| {
                let mut all = seen.take();
                all.push((removed, added));
                seen.set(all);
            });
            let id = database.attachments[1_500].id;
            assert!(database.mark_statement_viewed(id));
            view.update(&database, AccountFilter::All);
            assert_eq!(changes.take(), [(1, 1)]);
            window.destroy();
        });
    }

    #[test]
    fn locking_leaves_nothing_of_the_statements() {
        crate::display_test::with_gtk(|| {
            let (view, _, window) = shown(&database(2));
            view.clear();
            lay_out(&view);
            assert_eq!((view.store.n_items(), items(&view).len()), (0, 0));
            assert!(!view.fetch_button.get_visible());
            window.destroy();
        });
    }

    #[test]
    fn the_tab_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let (view, _, window) = shown(&database(2));
                view.fetch_button.set_visible(true);
                for german in [false, true] {
                    if german {
                        crate::display_test::show_german(view.widget().upcast_ref());
                    }
                    let least = view.widget().measure(gtk::Orientation::Horizontal, -1).0;
                    assert!(least <= 360, "text {scale}, German: {german}: {least}");
                    let rows = items(&view).iter().map(|row| row.measure(gtk::Orientation::Horizontal, -1).0).max();
                    assert!(rows.unwrap() <= 360 - 2 * 16, "text {scale}, German: {german}: rows {rows:?}");
                }
                window.destroy();
            }
        });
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
