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
// `kontofux_banking_app::statements`), "Export All…" and "Import…" write and
// read PDF files (see `crate::statement_export` and
// `crate::statement_import`). Documents are stored encrypted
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
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_banking_app::statements::StatementScope;
use kontofux_core::{Attachment, Database, DateStyle};

use crate::detail_row::detail_row;
use crate::item_list::{factory, fill, leave_to_list_item, list_view};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::row_stack::RowStack;
use crate::widgets::{self, with_item};
use crate::KontofuxWindow;
use kontofux_app::accounts::AccountFilter;
use kontofux_app::dates::{style, today};
use kontofux_app::depot_rows::STATEMENTS_PAGE;
use kontofux_app::detail_row::DetailTexts;
use kontofux_app::statement_fetch::left_at_bank_text;
use kontofux_app::statement_schedule;
use kontofux_app::statements_view::{
    delete_question, deleted_text, new_text, statement_items, Scope, StatementItem, StatementTexts,
};

/// What the user asks of a statement or of the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StatementsAction {
    /// Fetch new statements for the selection.
    Fetch,
    /// Set when statements are fetched automatically.
    Automatic,
    /// Save copies of all statements shown in a folder.
    ExportAll,
    /// Import PDF files into the account selected.
    Import(u64),
    /// Open the statement with this attachment id in the default viewer.
    Open(u64),
    /// Save a copy of it.
    SaveAs(u64),
    /// Delete it, with its title, once the user confirms.
    Delete(u64, String),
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
    automatic_button: gtk::Button,
    export_button: gtk::Button,
    import_button: gtk::Button,
    /// What is set for automatic fetching.
    automatic: gtk::Label,
    store: gio::ListStore,
    scrolled: gtk::ScrolledWindow,
    /// The selection the list shows: another one is shown from its top.
    shown: Rc<Cell<Option<AccountFilter>>>,
    /// The date format the statements' periods are shown in.
    date_style: Cell<Option<DateStyle>>,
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
        let automatic_button = gtk::Button::with_mnemonic(&gettext("_Automatic Fetching…"));
        let on_automatic = Rc::clone(&handler);
        automatic_button.connect_clicked(move |_| on_automatic(StatementsAction::Automatic));
        let export_button = gtk::Button::with_mnemonic(&gettext("_Export All…"));
        export_button.set_tooltip_text(Some(&gettext("Save the statements shown as PDF files in a folder")));
        let on_export = Rc::clone(&handler);
        export_button.connect_clicked(move |_| on_export(StatementsAction::ExportAll));
        let import_button = gtk::Button::with_mnemonic(&gettext("_Import…"));
        import_button.set_tooltip_text(Some(&gettext("Add statements from PDF files to this account")));
        let shown: Rc<Cell<Option<AccountFilter>>> = Rc::default();
        let (on_import, selected) = (Rc::clone(&handler), Rc::clone(&shown));
        import_button.connect_clicked(move |_| {
            if let Some(AccountFilter::Account(id)) = selected.get() {
                on_import(StatementsAction::Import(id));
            }
        });
        // Their words stay whole in the least window, also with large text.
        for button in [&fetch_button, &automatic_button, &export_button, &import_button] {
            widgets::set_button_wraps(button, true);
        }
        let automatic = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .margin_start(16)
            .margin_end(16)
            .margin_bottom(6)
            .css_classes(["dim-label", "caption"])
            .build();
        let header = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(6)
            .margin_top(12)
            .margin_bottom(6)
            .margin_start(16)
            .margin_end(16)
            .build();
        header.append(&fetch_button);
        header.append(&automatic_button);
        header.append(&export_button);
        header.append(&import_button);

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
        content.append(&automatic);
        content.append(&stack);
        StatementsView {
            content,
            stack,
            empty,
            fetch_button,
            automatic_button,
            export_button,
            import_button,
            automatic,
            store,
            scrolled,
            shown,
            date_style: Cell::new(None),
        }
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
        self.export_button.set_visible(!items.is_empty());
        // Files don't tell whose they are.
        self.import_button.set_visible(matches!(filter, AccountFilter::Account(_)));
        self.show_automatic(statement_schedule::summary(database, &scope, today()));
        self.stack.set_visible_child_name(if items.is_empty() { EMPTY } else { LIST });
        if items.is_empty() {
            self.empty.set_plain_description(&scope.empty_description());
        }
        let style = Some(style());
        let other_dates = self.date_style.replace(style) != style;
        fill(&self.store, items, other_dates);
        if to_top {
            self.scrolled.vadjustment().set_value(0.0);
        }
    }

    /// Shows the line on automatic fetching, or hides it and its button
    /// where no account is linked to a bank.
    fn show_automatic(&self, text: Option<String>) {
        self.automatic_button.set_visible(text.is_some());
        self.automatic.set_visible(text.is_some());
        self.automatic.set_label(text.as_deref().unwrap_or_default());
    }

    /// Forgets everything shown of the database.
    pub(crate) fn clear(&self) {
        self.store.remove_all();
        self.shown.set(None);
        self.fetch_button.set_visible(false);
        self.export_button.set_visible(false);
        self.import_button.set_visible(false);
        self.show_automatic(None);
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
    delete: gtk::Button,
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
        let delete = button("user-trash-symbolic", &gettext("Delete…"));
        let statement = gtk::Box::builder().margin_end(8).build();
        statement.append(&texts);
        for button in [&notes, &open, &save, &delete] {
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
        on_click(&delete, |row| StatementsAction::Delete(row.id, row.texts("").title));

        let stack = RowStack::new(&[year.upcast_ref(), statement.upcast_ref()]);
        StatementWidgets { stack, year, statement, texts, new, notes, open, save, delete, bound }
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
                for button in [&self.notes, &self.open, &self.save, &self.delete] {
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
                        fetch_new_statements(&win, scope).await;
                    });
                }
                StatementsAction::Automatic => {
                    crate::statement_schedule_dialog::present(&win, win.imp().selected_filter.get());
                }
                StatementsAction::ExportAll => {
                    let filter = win.imp().selected_filter.get();
                    glib::spawn_future_local(async move {
                        crate::statement_export::export_and_tell(&win, filter).await;
                    });
                }
                StatementsAction::Import(account_id) => {
                    glib::spawn_future_local(async move {
                        crate::statement_import::import(&win, account_id).await;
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
                StatementsAction::Delete(id, title) => win.confirm_delete_statement(id, title),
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

    /// Asks whether to delete the statement `id`, titled `title`, and does.
    fn confirm_delete_statement(&self, id: u64, title: String) {
        let weak = self.downgrade();
        widgets::ask(self, &delete_question(&title), move || {
            let Some(win) = weak.upgrade() else { return };
            // `None`: it is gone already, or Kontofux was locked.
            if let Some(undo) = win.app().core().delete_statement(id) {
                win.show_undo_toast(&deleted_text(&title), undo);
            }
        });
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
        app.core().mark_statement_viewed(id);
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
            .initial_name(kontofux_app::statement_export::name_of_copy(&attachment))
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
                app.core().mark_statement_viewed(id);
                self.show_toast(&gettext("Statement saved"));
            }
            Err(e) => {
                log::warn!("Could not save a statement: {e}");
                self.show_toast(&gettext("The statement could not be saved."));
            }
        }
    }
}

/// Fetches new statements for `scope` by hand (see `App::fetch_statements`)
/// and says what that brought; failures are shown in a dialog.
async fn fetch_new_statements(window: &KontofuxWindow, scope: StatementScope) {
    let app = window.app();
    let Some(fetched) = app.core().fetch_statements(app.bank_service(), scope, today()).await else {
        return;
    };
    let fetched = match fetched {
        Ok(fetched) => fetched,
        Err(failure) => {
            crate::bank_setup::show_failure(window, &gettext("Could Not Fetch Statements"), &failure);
            return;
        }
    };
    if let Some(failure) = fetched.failures.first() {
        crate::bank_setup::show_failure(window, &gettext("Could Not Fetch All Statements"), failure);
    }
    if fetched.left_at_bank > 0 {
        // The bank keeps offering them.
        widgets::alert(window, &gettext("Some Statements Stay at Your Bank"), &left_at_bank_text(fetched.left_at_bank));
    }
    window.show_toast(&fetched.summary(scope));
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
            db.add_statement(new, blob, kontofux_core::Timestamp(1_780_401_600)).unwrap();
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
            let [StatementsAction::ShowNotes(title, notes), open, save, delete] = &asks[..] else { panic!("{asks:?}") };
            assert_eq!((title.as_str(), notes.len()), ("Statement 2026-11-16 – 2026-12-15", 1));
            assert_eq!([open, save], [&StatementsAction::Open(newest), &StatementsAction::SaveAs(newest)]);
            assert_eq!(*delete, StatementsAction::Delete(newest, title.clone()));
            assert_eq!(buttons(&items[2]).len(), 3, "the bank has nothing to tell with the other one");

            for position in 0..3u32 {
                list(&view).emit_by_name::<()>("activate", &[&position]);
            }
            let opened = [newest, database.attachments[0].id].map(StatementsAction::Open);
            assert_eq!(asked.take(), opened, "a year's heading opens nothing");
            window.destroy();
        });
    }

    #[test]
    fn all_are_exported_only_where_there_are_some() {
        crate::display_test::with_gtk(|| {
            let (view, asked, window) = shown(&database(2));
            assert!(view.export_button.get_visible());
            view.export_button.emit_clicked();
            assert_eq!(asked.take(), [StatementsAction::ExportAll]);
            view.update(&database(0), AccountFilter::All);
            assert!(!view.export_button.get_visible());
            window.destroy();
        });
    }

    #[test]
    fn files_are_imported_into_the_account_selected() {
        crate::display_test::with_gtk(|| {
            let database = database(0);
            let (view, asked, window) = shown(&database);
            assert!(!view.import_button.get_visible(), "all accounts are shown");
            let account = database.account_groups[0].accounts[0].id;
            view.update(&database, AccountFilter::Account(account));
            assert!(view.import_button.get_visible());
            view.import_button.emit_clicked();
            assert_eq!(asked.take(), [StatementsAction::Import(account)]);
            view.clear();
            view.import_button.emit_clicked();
            assert!(!view.import_button.get_visible() && asked.take().is_empty());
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
            assert!(!view.fetch_button.get_visible() && !view.automatic_button.get_visible());
            assert!(!view.export_button.get_visible());
            assert!(view.automatic.label().is_empty());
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
                view.import_button.set_visible(true);
                let paused = "{schedule}, paused: fetching failed on several days. Use “Fetch New” once to go on.";
                view.show_automatic(Some(paused.replace("{schedule}", "Monthly on day 31 or the last one")));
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
