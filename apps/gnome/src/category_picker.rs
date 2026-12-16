/* category_picker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Choosing a transaction's category: a searchable list of the category
// tree (children indented) with "Automatic" on top, which clears the
// user's choice and names what the rules give. Picking one sets it
// (`KontofuxWindow::set_transaction_category`), which may offer a rule.
// "Categorise Transactions" uses the same list without "Automatic"
// (`present_entries`).
//
// Up to 1,000 categories: a virtualised `GtkListView` filtered in its
// model. The entries are `kontofux_app::category_picker`, tested without a
// display.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::CategoryColor;

use crate::widgets;
use crate::window::KontofuxWindow;
use kontofux_app::category_picker::{batch_entries, picker_entries, PickerEntry};

/// Lets the user choose the category of transaction `id`.
pub(crate) fn present(window: &KontofuxWindow, id: u64) {
    let app = window.app();
    let entries = {
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        let Some(tx) = database.transaction(id) else { return };
        let automatic = kontofux_app::reports::automatic_category(app.analysis().as_deref(), id)
            .and_then(|category| kontofux_app::categories::full_name(database.categories(), category));
        picker_entries(database.categories(), tx.category_id, automatic.as_deref())
    };
    let weak = window.downgrade();
    present_entries(window, &gettext("Choose Category"), entries, move |entry| {
        if let (Some(window), false) = (weak.upgrade(), entry.current) {
            window.set_transaction_category(id, entry.choice);
        }
    });
}

/// Lets the user choose one category for the transactions `ids` (a batch
/// edit): "Automatic" leaves them to the rules again. Their common choice,
/// if they share one, is marked.
pub(crate) fn present_batch(window: &KontofuxWindow, ids: std::collections::HashSet<u64>) {
    let entries = window.app().with_database(|database| {
        let selection = kontofux_app::transaction_rows::RowSelection::from_ids(ids.clone());
        let common = selection.common_choice(database.transactions_with_ids(&ids).map(|tx| (tx.id, tx.category_id)));
        batch_entries(database.categories(), common)
    });
    let Some(entries) = entries else { return };
    let n = u32::try_from(ids.len()).unwrap_or(u32::MAX);
    // Translators: the title of the category picker for several
    // transactions.
    let title = ngettext("Category of {n} Transaction", "Category of {n} Transactions", n)
        .replace("{n}", &ids.len().to_string());
    let weak = window.downgrade();
    present_entries(window, &title, entries, move |entry| {
        if let (Some(window), false) = (weak.upgrade(), entry.current) {
            window.set_transactions_category(&ids, entry.choice);
        }
    });
}

/// Shows `entries` to pick one from, searchable, over `parent`; `on_pick`
/// gets the picked entry after the picker closed.
pub(crate) fn present_entries(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    entries: Vec<PickerEntry>,
    on_pick: impl Fn(PickerEntry) + 'static,
) {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let items: Vec<glib::BoxedAnyObject> = entries.into_iter().map(glib::BoxedAnyObject::new).collect();
    store.extend_from_slice(&items);
    let needle = Rc::new(RefCell::new(String::new()));
    let filter = {
        let needle = Rc::clone(&needle);
        gtk::CustomFilter::new(move |item| {
            item.downcast_ref::<glib::BoxedAnyObject>()
                .is_some_and(|boxed| boxed.borrow::<PickerEntry>().matches(&needle.borrow()))
        })
    };
    let filtered = gtk::FilterListModel::new(Some(store), Some(filter.clone()));
    let selection = gtk::SingleSelection::builder().model(&filtered).autoselect(false).build();
    let list = gtk::ListView::builder()
        .model(&selection)
        .factory(&entry_factory())
        .single_click_activate(true)
        .css_classes(["navigation-sidebar"])
        .build();
    list.update_property(&[gtk::accessible::Property::Label(&gettext("Categories"))]);
    let scrolled =
        gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();

    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search categories"))
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.add_top_bar(&search);
    toolbar.set_content(Some(&scrolled));
    let dialog = adw::Dialog::builder().title(title).content_width(420).content_height(600).child(&toolbar).build();
    search.set_key_capture_widget(Some(&dialog));

    {
        let needle = Rc::clone(&needle);
        search.connect_search_changed(move |entry| {
            needle.replace(entry.text().trim().to_lowercase());
            filter.changed(gtk::FilterChange::Different);
        });
    }
    let pick = {
        let dialog = dialog.downgrade();
        let filtered = filtered.clone();
        Rc::new(move |position: u32| {
            let Some(entry) = filtered
                .item(position)
                .and_downcast::<glib::BoxedAnyObject>()
                .map(|boxed| boxed.borrow::<PickerEntry>().clone())
            else {
                return;
            };
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
            on_pick(entry);
        })
    };
    {
        let pick = Rc::clone(&pick);
        list.connect_activate(move |_, position| pick(position));
    }
    search.connect_activate(move |_| pick(0));
    dialog.present(Some(parent));
    search.grab_focus();
}

/// The widgets of one row of the list, built once per list item and
/// filled in for each entry it shows.
struct EntryWidgets {
    row: gtk::Box,
    color: Rc<Cell<CategoryColor>>,
    dot: gtk::DrawingArea,
    automatic: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    check: gtk::Image,
}

impl EntryWidgets {
    fn new() -> Self {
        let row = gtk::Box::builder().spacing(10).margin_top(6).margin_bottom(6).build();
        let color = Rc::new(Cell::new(CategoryColor::Blue));
        let dot = crate::chart_style::variable_color_dot(Rc::clone(&color));
        // In the Adwaita icon theme (`emblem-system-symbolic` isn't since
        // GNOME 48).
        let automatic = gtk::Image::from_icon_name("system-run-symbolic");
        automatic.set_accessible_role(gtk::AccessibleRole::Presentation);
        let labels = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build();
        let title = gtk::Label::builder().xalign(0.0).wrap(true).build();
        let subtitle = gtk::Label::builder().xalign(0.0).wrap(true).build();
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        labels.append(&title);
        labels.append(&subtitle);
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        check.update_property(&[gtk::accessible::Property::Label(&gettext("Current choice"))]);
        row.append(&dot);
        row.append(&automatic);
        row.append(&labels);
        row.append(&check);
        EntryWidgets { row, color, dot, automatic, title, subtitle, check }
    }

    /// Shows `entry`: colour dot (or the "Automatic" icon), name and
    /// subtitle, a check mark on the current choice; children indented.
    fn show(&self, entry: &PickerEntry) {
        self.row.set_margin_start(if entry.child { 30 } else { 6 });
        if let Some(color) = entry.color {
            self.color.set(color);
            self.dot.queue_draw();
        }
        self.dot.set_visible(entry.color.is_some());
        self.automatic.set_visible(entry.color.is_none());
        self.title.set_label(&entry.title);
        self.subtitle.set_label(entry.subtitle.as_deref().unwrap_or_default());
        self.subtitle.set_visible(entry.subtitle.is_some());
        self.check.set_visible(entry.current);
    }
}

/// The rows of the list (see [`EntryWidgets`]).
fn entry_factory() -> gtk::SignalListItemFactory {
    let build = |_: &gtk::ListItem| {
        let widgets = EntryWidgets::new();
        let child = widgets.row.clone().upcast();
        (widgets, child)
    };
    widgets::list_item_factory(build, |widgets: &EntryWidgets, item| {
        widgets::with_item(item, |entry: &PickerEntry| widgets.show(entry));
    })
}
