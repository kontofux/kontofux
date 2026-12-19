/* import_history.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Import History": the imports Kontofux has records of, newest first (up
// to 1 000, so the list is virtualized), each with "Remove Import". Before
// removing, it asks if some of the import's entries stay (changed by the
// user, reported by the bank since, held by a later import); the removal is
// one change with a backup before it, undone from its toast. The rules and
// texts are `kontofux_app::import_history`.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::application::KontofuxApplication;
use crate::item_list::{factory, fill, list_view};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{self, with_item};
use crate::KontofuxWindow;
use kontofux_app::import_history::{
    history_entries, removal_failed_text, removal_heading, removal_question, removal_result_text, HistoryEntry,
};

struct History {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    store: gio::ListStore,
}

/// Opens the Import History.
pub(crate) fn present(window: &KontofuxWindow) {
    let app = window.app();
    if app.session().is_none() {
        return;
    }
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let empty =
        adw::StatusPage::builder().icon_name("document-open-recent-symbolic").title(gettext("No Imports Yet")).build();
    empty.set_plain_description(&gettext("Files you import are listed here, so that an import can be removed again."));
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    let toasts = adw::ToastOverlay::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));
    toasts.set_child(Some(&toolbar));
    let dialog = adw::Dialog::builder()
        .title(gettext("Import History"))
        .content_width(560)
        .content_height(600)
        .child(&toasts)
        .build();
    let history = Rc::new(History { app: app.downgrade(), window: window.downgrade(), dialog, toasts, stack, store });
    let list = list_view(&history.store, &entry_factory(&history));
    list.set_margin_top(12);
    let scrolled = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).build();
    history.stack.add_named(&scrolled, Some("list"));
    history.refresh();
    widgets::keep_until_closed(&history.dialog, Rc::clone(&history));
    history.dialog.present(Some(window));
}

impl History {
    fn refresh(&self) {
        let entries = self.app.upgrade().and_then(|app| app.with_database(history_entries)).unwrap_or_default();
        self.stack.set_visible_child_name(if entries.is_empty() { "empty" } else { "list" });
        fill(&self.store, entries, false);
        self.keep_focus();
    }

    /// Gives the list the keyboard focus if the row that had it is gone
    /// (its import was removed), rather than leaving it nowhere.
    fn keep_focus(&self) {
        let focus = self.dialog.root().and_then(|root| root.focus());
        if focus.is_some_and(|focus| focus.is_ancestor(&self.dialog)) {
            return;
        }
        if let Some(shown) = self.stack.visible_child() {
            shown.child_focus(gtk::DirectionType::TabForward);
        }
    }

    /// Asks what will be removed and what stays, then removes the import
    /// `id`.
    fn remove(self: &Rc<Self>, id: u64, title: &str) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(planned) = app.with_database(|db| db.import_removal(id)).flatten() else {
            self.refresh();
            return;
        };
        let alert = adw::AlertDialog::builder().heading(removal_heading()).body(removal_question(&planned)).build();
        alert.set_body_use_markup(false);
        alert.add_responses(&[("cancel", &gettext("_Cancel")), ("remove", &gettext("_Remove"))]);
        alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.update_property(&[gtk::accessible::Property::Description(title)]);
        let weak = Rc::downgrade(self);
        alert.connect_response(None, move |_, response| {
            if let Some(history) = weak.upgrade().filter(|_| response == "remove") {
                history.remove_now(id);
            }
        });
        alert.present(Some(&self.dialog));
    }

    fn remove_now(self: &Rc<Self>, id: u64) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else { return };
        match app.core().remove_import(id) {
            None => {}
            Some(Err(error)) => {
                log::warn!("Could not remove an import: {error}");
                widgets::alert(&self.dialog, &removal_heading(), &removal_failed_text());
            }
            Some(Ok((removal, token))) => {
                let text = removal_result_text(&removal);
                let toast = match token {
                    Some(token) => {
                        let toast = window.undo_toast(&text, token);
                        // After the window's undo: the list shows it.
                        let weak = Rc::downgrade(self);
                        toast.connect_button_clicked(move |_| {
                            if let Some(history) = weak.upgrade() {
                                history.refresh();
                            }
                        });
                        toast
                    }
                    None => plain_text::toast(&text),
                };
                self.toasts.add_toast(toast);
            }
        }
        self.refresh();
    }
}

struct EntryWidgets {
    title: gtk::Label,
    subtitle: gtk::Label,
    counts: gtk::Label,
    remove: gtk::Button,
    bound: RefCell<Option<(u64, String)>>,
}

/// An import's row: the file's name, when, format and accounts, what it
/// did, and "Remove Import" at its end.
fn entry_widgets() -> (EntryWidgets, gtk::Widget) {
    let label = || gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
    let (title, subtitle, counts) = (label(), label(), label());
    subtitle.add_css_class("dim-label");
    counts.add_css_class("dim-label");
    counts.add_css_class("caption");
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    texts.append(&title);
    texts.append(&subtitle);
    texts.append(&counts);
    let remove = gtk::Button::builder().icon_name("user-trash-symbolic").valign(gtk::Align::Center).build();
    remove.add_css_class("flat");
    widgets::set_tooltip_of_new(&remove, &gettext("Remove Import"));
    remove.update_property(&[gtk::accessible::Property::Label(&gettext("Remove Import"))]);
    let row = gtk::Box::builder().spacing(12).margin_top(8).margin_bottom(8).margin_start(12).margin_end(12).build();
    row.append(&texts);
    row.append(&remove);
    (EntryWidgets { title, subtitle, counts, remove, bound: RefCell::default() }, row.upcast())
}

impl EntryWidgets {
    fn show(&self, entry: &HistoryEntry) {
        self.title.set_label(&entry.title);
        self.subtitle.set_label(&entry.subtitle);
        self.counts.set_label(&entry.counts);
        self.remove.set_sensitive(entry.removable);
        self.remove.update_property(&[gtk::accessible::Property::Description(&entry.title)]);
        self.bound.replace(Some((entry.id, entry.title.clone())));
    }
}

fn entry_factory(history: &Rc<History>) -> gtk::SignalListItemFactory {
    let weak = Rc::downgrade(history);
    let build = move |_: &gtk::ListItem| {
        let (widgets, row) = entry_widgets();
        let widgets = Rc::new(widgets);
        let (bound, weak) = (Rc::downgrade(&widgets), weak.clone());
        widgets.remove.connect_clicked(move |_| {
            let (Some(widgets), Some(history)) = (bound.upgrade(), weak.upgrade()) else { return };
            let chosen = widgets.bound.borrow().clone();
            if let Some((id, title)) = chosen {
                history.remove(id, &title);
            }
        });
        (widgets, row)
    };
    factory(build, |widgets: &Rc<EntryWidgets>, item| {
        with_item(item, |entry: &HistoryEntry| {
            widgets.show(entry);
            item.set_focusable(false);
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAST_ROOM: i32 = 360 - 2 * 12;

    #[test]
    fn an_import_s_row_fits_the_least_window() {
        crate::display_test::with_gtk(|| {
            let (widgets, row) = entry_widgets();
            widgets.show(&HistoryEntry {
                id: 1,
                title: "Umsaetze_Girokonto_Sparkasse_Musterstadt_2026-12-19.csv".into(),
                subtitle: "19.12.2026, 14:03 · CSV · Girokonto, Tagesgeld".into(),
                counts: "124 new · 3 already there · 1 duplicate left out · 2 unreadable · 124 still there".into(),
                removable: true,
            });
            let list = widgets::boxed_list();
            list.append(&row);
            let least = list.measure(gtk::Orientation::Horizontal, -1).0;
            assert!(least <= LEAST_ROOM, "{least} of {LEAST_ROOM}");
            for room in [LEAST_ROOM, 560] {
                let needless = crate::display_test::needless_breaks(&list, room);
                assert!(needless.is_empty(), "{room}: {needless:#?}");
            }
        });
    }
}
