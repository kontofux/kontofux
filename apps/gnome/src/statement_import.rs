/* statement_import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Import…" on the Statements tab of an account: the user chooses PDF files
// (through the file portal in the Flatpak, which grants exactly those), looks
// through a list of what each was recognised as, may enter dates, and imports
// them. The list is virtualized: thousands of files may be chosen. Reading
// and storing run on worker threads while the dialog shows how far they are;
// closing it cancels, and then nothing is imported. The rules and texts are
// `kontofux_app::statement_import`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_app::statement_import::{
    choose_files_title, date_label, date_rules, review_explanation, too_many_text, ChosenFile, ImportStop, Imported,
    Review, ReviewRow,
};

use crate::bank_setup::action_button;
use crate::date_row::DateRow;
use crate::item_list::{factory, fill, leave_to_list_item, list_view};
use crate::plain_text;
use crate::statement_export::fraction;
use crate::widgets::{self, with_item, CONFIRM};
use crate::KontofuxWindow;

const BUSY: &str = "busy";
const LIST: &str = "list";

struct ImportDialog {
    dialog: adw::Dialog,
    stack: gtk::Stack,
    bar: gtk::ProgressBar,
    doing: gtk::Label,
    summary: gtk::Label,
    store: gio::ListStore,
    import: gtk::Button,
    review: RefCell<Option<Review>>,
    closed: Cell<bool>,
}

/// Lets the user choose files and import them into `account_id`.
pub(crate) async fn import(window: &KontofuxWindow, account_id: u64) {
    let chooser = gtk::FileDialog::builder().title(choose_files_title()).modal(true).build();
    let (filters, pdf) = pdf_filters();
    chooser.set_filters(Some(&filters));
    chooser.set_default_filter(Some(&pdf));
    // Cancelled, or the chooser failed (it says so itself).
    let Ok(files) = chooser.open_multiple_future(Some(window)).await else { return };
    if window.app().session().is_none() {
        return;
    }
    // Before a look at each one.
    if let Some(text) = too_many_text(files.n_items() as usize) {
        widgets::alert(window, &choose_files_title(), &text);
        return;
    }
    let chosen: Vec<ChosenFile> = files.iter::<gio::File>().flatten().map(|file| chosen_file(&file)).collect();
    if chosen.is_empty() {
        return;
    }
    let view = ImportDialog::new();
    let weak = window.downgrade();
    let on_import = Rc::downgrade(&view);
    view.import.connect_clicked(move |_| {
        let (Some(window), Some(view)) = (weak.upgrade(), on_import.upgrade()) else { return };
        glib::spawn_future_local(async move { view.run_import(&window).await });
    });
    widgets::keep_until_closed(&view.dialog, Rc::clone(&view));
    view.dialog.present(Some(window));
    view.look_at(window, account_id, chosen).await;
}

/// PDF documents, or all files; and the first of them.
fn pdf_filters() -> (gio::ListStore, gtk::FileFilter) {
    let pdf = gtk::FileFilter::new();
    pdf.set_name(Some(&gettext("PDF Documents")));
    pdf.add_mime_type("application/pdf");
    pdf.add_suffix("pdf");
    let all = gtk::FileFilter::new();
    all.set_name(Some(&gettext("All Files")));
    all.add_pattern("*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&pdf);
    filters.append(&all);
    (filters, pdf)
}

fn chosen_file(file: &gio::File) -> ChosenFile {
    let name = file.basename().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    ChosenFile::new(file.path(), &name)
}

impl ImportDialog {
    fn new() -> Rc<Self> {
        let label = |classes: &[&str]| {
            let label = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar);
            label.margin_start(16).margin_end(16).css_classes(classes).build()
        };
        let doing = label(&[]);
        let bar = gtk::ProgressBar::builder().margin_start(16).margin_end(16).build();
        let busy =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).valign(gtk::Align::Center).build();
        busy.append(&doing);
        busy.append(&bar);

        let explanation = label(&["dim-label"]);
        explanation.set_label(&review_explanation());
        explanation.set_margin_top(12);
        let summary = label(&["heading"]);
        summary.set_margin_top(12);
        summary.set_margin_bottom(12);
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let stack = gtk::Stack::new();
        let import = action_button(&gettext("_Import"));
        import.set_sensitive(false);
        let header = adw::HeaderBar::new();
        header.pack_end(&import);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&stack));
        let dialog = adw::Dialog::builder()
            .title(choose_files_title())
            .content_width(600)
            .content_height(640)
            .child(&toolbar)
            .build();
        let view = Rc::new(ImportDialog {
            dialog,
            stack,
            bar,
            doing,
            summary,
            store,
            import,
            review: RefCell::default(),
            closed: Cell::new(false),
        });

        let list = list_view(&view.store, &row_factory(&view));
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Files"))]);
        let weak = Rc::downgrade(&view);
        list.connect_activate(move |list, position| {
            let item = list.model().and_then(|model| model.item(position)).and_downcast::<glib::BoxedAnyObject>();
            if let (Some(view), Some(item)) = (weak.upgrade(), item) {
                let row = item.borrow::<ReviewRow>().clone();
                view.ask_date(&row);
            }
        });
        let scrolled =
            gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&list).build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&explanation);
        content.append(&view.summary);
        content.append(&scrolled);
        view.stack.add_named(&busy, Some(BUSY));
        view.stack.add_named(&content, Some(LIST));

        let weak = Rc::downgrade(&view);
        view.dialog.connect_closed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.closed.set(true);
            }
        });
        view
    }

    /// Shows that `text` goes on, from its beginning.
    fn show_busy(&self, text: &str) {
        self.import.set_sensitive(false);
        self.doing.set_label(text);
        self.bar.update_property(&[gtk::accessible::Property::Label(text)]);
        self.bar.set_fraction(0.0);
        self.stack.set_visible_child_name(BUSY);
    }

    /// Shows the files as they are reviewed.
    fn show_review(&self) {
        let (rows, summary) = match &*self.review.borrow() {
            Some(review) => (review.rows(), review.summary()),
            None => return,
        };
        self.show_rows(rows, &summary);
    }

    fn show_rows(&self, rows: Vec<ReviewRow>, summary: &str) {
        self.summary.set_label(summary);
        self.import.set_sensitive(rows.iter().any(|row| row.is_imported));
        fill(&self.store, rows, false);
        self.stack.set_visible_child_name(LIST);
    }

    async fn look_at(&self, window: &KontofuxWindow, account_id: u64, chosen: Vec<ChosenFile>) {
        self.show_busy(&gettext("Reading the files…"));
        let count = chosen.len();
        let app = window.app();
        let progress = |done| self.bar.set_fraction(fraction(done, count));
        let review = app.core().review_statement_files(account_id, chosen, progress, || self.closed.get()).await;
        if self.closed.get() {
            return;
        }
        // Locked, or the account is gone.
        let Some(review) = review else {
            self.dialog.force_close();
            return;
        };
        self.review.replace(Some(review));
        self.show_review();
        if self.import.is_sensitive() {
            self.dialog.set_focus(Some(&self.import));
        }
    }

    /// Lets the user enter the date of the file `row` shows, if it takes one.
    fn ask_date(self: &Rc<Self>, row: &ReviewRow) {
        if !row.takes_date {
            return;
        }
        let (alert, day) = self.date_question(row);
        alert.connect_response(Some(CONFIRM), {
            let (weak, index) = (Rc::downgrade(self), row.index);
            move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.set_date(index, day.date());
                }
            }
        });
        alert.present(Some(&self.dialog));
    }

    fn date_question(&self, row: &ReviewRow) -> (adw::AlertDialog, Rc<DateRow>) {
        let day = DateRow::new(&date_label(), date_rules(), &gettext("No date known"));
        day.set_date(self.review.borrow().as_ref().and_then(|review| review.date(row.index)));
        let alert = adw::AlertDialog::new(Some(&gettext("Set Date")), Some(&row.title));
        alert.set_body_use_markup(false);
        alert.add_responses(&[("cancel", &gettext("_Cancel")), (CONFIRM, &gettext("_Set"))]);
        alert.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some(CONFIRM));
        alert.set_close_response("cancel");
        day.ask_optional_in(&alert, CONFIRM);
        (alert, day)
    }

    fn set_date(&self, index: usize, date: Option<kontofux_core::Date>) {
        if let Some(review) = &mut *self.review.borrow_mut() {
            review.set_date(index, date);
        }
        self.show_review();
    }

    async fn run_import(&self, window: &KontofuxWindow) {
        let Some(review) = self.review.borrow().clone() else { return };
        self.show_busy(&gettext("Importing the statements…"));
        let count = review.count();
        let app = window.app();
        let progress = |done| self.bar.set_fraction(fraction(done, count));
        let result = app.core().import_statement_files(&review, progress, || self.closed.get()).await;
        self.dialog.force_close();
        // Locked meanwhile: the password page shows nothing of the data.
        if app.session().is_some() {
            tell(window, result);
        }
    }
}

/// Says what the import brought.
fn tell(window: &KontofuxWindow, result: Result<Imported, ImportStop>) {
    match result {
        Ok(imported) => {
            let (summary, failures) = (imported.summary(), imported.failures());
            match imported.undo {
                Some(undo) => window.show_undo_toast(&summary, undo),
                None if failures.is_none() => window.show_toast(&summary),
                None => {}
            }
            if let Some((heading, text)) = failures {
                widgets::alert(window, &heading, &text);
            }
        }
        Err(stop) => {
            if let Some(message) = stop.message() {
                widgets::alert(window, &gettext("Could Not Import Statements"), &message);
            }
        }
    }
}

/// The widgets of one file.
struct FileWidgets {
    texts: adw::ActionRow,
    date: gtk::Button,
    bound: RefCell<Option<ReviewRow>>,
}

fn file_widgets() -> FileWidgets {
    let texts = plain_text::action_row("", "");
    leave_to_list_item(&texts);
    texts.set_hexpand(true);
    let date =
        gtk::Button::builder().icon_name("x-office-calendar-symbolic").valign(gtk::Align::Center).margin_end(8).build();
    date.add_css_class("flat");
    let text = gettext("Set Date…");
    widgets::set_tooltip_of_new(&date, &text);
    date.update_property(&[gtk::accessible::Property::Label(&text)]);
    FileWidgets { texts, date, bound: RefCell::default() }
}

impl FileWidgets {
    fn show(&self, row: &ReviewRow) {
        self.texts.set_title(&row.title);
        self.texts.set_subtitle(&row.text);
        if row.is_imported {
            self.texts.remove_css_class("dim-label");
        } else {
            self.texts.add_css_class("dim-label");
        }
        self.date.set_visible(row.takes_date);
        self.date.update_property(&[gtk::accessible::Property::Description(&row.title)]);
        self.bound.replace(Some(row.clone()));
    }
}

fn row_factory(view: &Rc<ImportDialog>) -> gtk::SignalListItemFactory {
    let weak = Rc::downgrade(view);
    let build = move |_: &gtk::ListItem| {
        let widgets = Rc::new(file_widgets());
        let (bound, weak) = (Rc::downgrade(&widgets), weak.clone());
        widgets.date.connect_clicked(move |_| {
            let (Some(widgets), Some(view)) = (bound.upgrade(), weak.upgrade()) else { return };
            let row = widgets.bound.borrow().clone();
            if let Some(row) = row {
                view.ask_date(&row);
            }
        });
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.append(&widgets.texts);
        content.append(&widgets.date);
        (widgets, content.upcast())
    };
    factory(build, |widgets: &Rc<FileWidgets>, item| {
        with_item(item, |row: &ReviewRow| {
            widgets.show(row);
            item.set_activatable(row.takes_date);
            item.set_accessible_label(&format!("{}, {}", row.title, row.text));
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(index: usize, title: &str, text: &str, is_imported: bool, takes_date: bool) -> ReviewRow {
        ReviewRow { index, title: title.into(), text: text.into(), is_imported, takes_date }
    }

    fn rows() -> Vec<ReviewRow> {
        vec![
            row(
                0,
                "statement-2026-005_from-2026-05-01_to-2026-05-31.pdf",
                "Statement 5/2026 · 01.05.2026",
                true,
                false,
            ),
            row(1, "Kontoauszug_Sparkasse_Musterstadt_1234567890.pdf", "No date known", true, true),
            row(2, "notes.pdf", "Not a PDF document, not imported", false, false),
        ]
    }

    /// What the dialog shows with `rows` below its header, laid out in a
    /// window that isn't shown (to be destroyed).
    fn shown(rows: Vec<ReviewRow>, width: i32) -> (Rc<ImportDialog>, adw::ApplicationWindow) {
        let view = ImportDialog::new();
        view.show_rows(rows, "Into “Girokonto”: 2 new statements · 1 not usable");
        let toolbar = view.dialog.child().and_downcast::<adw::ToolbarView>().unwrap();
        toolbar.set_content(gtk::Widget::NONE);
        let window = adw::ApplicationWindow::builder().content(&view.stack).build();
        view.stack.measure(gtk::Orientation::Horizontal, -1);
        view.stack.measure(gtk::Orientation::Vertical, width);
        view.stack.allocate(width, 800, -1, None);
        (view, window)
    }

    fn list(view: &ImportDialog) -> gtk::ListView {
        let mut widget = view.stack.child_by_name(LIST).unwrap();
        loop {
            widget = widget.last_child().unwrap();
            if let Some(list) = widget.downcast_ref::<gtk::ListView>() {
                return list.clone();
            }
            // The scrollbars come after what is scrolled.
            if let Some(child) = widget.downcast_ref::<gtk::ScrolledWindow>().and_then(|scrolled| scrolled.child()) {
                return child.downcast().unwrap();
            }
        }
    }

    fn items(view: &ImportDialog) -> Vec<gtk::Widget> {
        std::iter::successors(list(view).first_child(), gtk::Widget::next_sibling).collect()
    }

    #[test]
    fn nothing_can_be_imported_before_the_review_or_without_a_new_statement() {
        crate::display_test::with_gtk(|| {
            let view = ImportDialog::new();
            assert!(!view.import.is_sensitive());
            view.show_rows(rows(), "");
            assert!(view.import.is_sensitive());
            view.show_busy("Importing…");
            assert!(!view.import.is_sensitive(), "not twice");
            assert_eq!(view.stack.visible_child_name().as_deref(), Some(BUSY));
            view.show_rows(rows().split_off(2), "");
            assert!(!view.import.is_sensitive());
        });
    }

    #[test]
    fn only_files_of_which_nothing_is_known_take_a_date() {
        crate::display_test::with_gtk(|| {
            let widgets = file_widgets();
            let takes: Vec<bool> = rows()
                .iter()
                .map(|row| {
                    widgets.show(row);
                    widgets.date.get_visible()
                })
                .collect();
            assert_eq!(takes, [false, true, false]);
            assert!(widgets.texts.has_css_class("dim-label"), "not imported");

            let view = ImportDialog::new();
            let (alert, day) = view.date_question(&rows()[1]);
            assert_eq!(alert.body(), rows()[1].title);
            assert!(day.date().is_none() && alert.is_response_enabled(CONFIRM));
        });
    }

    #[test]
    fn closing_the_dialog_cancels_and_leaves_nothing_of_it() {
        crate::display_test::with_gtk(|| {
            let view = ImportDialog::new();
            assert!(!view.closed.get());
            view.dialog.emit_by_name::<()>("closed", &[]);
            assert!(view.closed.get());
            let weak = Rc::downgrade(&view);
            drop(view);
            assert!(weak.upgrade().is_none(), "nothing keeps the dialog alive");
        });
    }

    #[test]
    fn the_list_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let (view, window) = shown(rows(), 360);
                assert_eq!(items(&view).len(), 3);
                for german in [false, true] {
                    if german {
                        crate::display_test::show_german(view.stack.upcast_ref());
                    }
                    // Beside the button, the header has one that closes the
                    // dialog.
                    let button = view.import.measure(gtk::Orientation::Horizontal, -1).0;
                    let least = view.stack.measure(gtk::Orientation::Horizontal, -1).0.max(button + 2 * 50);
                    assert!(least <= 360, "text {scale}, German: {german}: {least}");
                    let rows = items(&view).iter().map(|row| row.measure(gtk::Orientation::Horizontal, -1).0).max();
                    assert!(rows.unwrap() <= 360 - 2 * 16, "text {scale}, German: {german}: rows {rows:?}");
                }
                window.destroy();
            }
        });
    }

    #[test]
    fn thousands_of_files_make_widgets_only_for_those_in_view() {
        crate::display_test::with_gtk(|| {
            let many = (0..4_000).map(|n| row(n, &format!("{n}.pdf"), "No date known", true, true)).collect();
            let (view, window) = shown(many, 600);
            assert_eq!(view.store.n_items(), 4_000);
            assert!(items(&view).len() < 400, "{} rows", items(&view).len());
            window.destroy();
        });
    }
}
