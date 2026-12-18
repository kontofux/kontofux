/* row_stack.rs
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
// What a list item of the Transactions tab and of the Holdings tab's lists
// holds: the widgets of each kind of row, the one it has now shown.
//
// `GtkListView` moves the keyboard focus to a row with Home, End and the
// Page keys by calling `grab_focus` on the item, which calls it on the
// item's child. A `GtkStack` doesn't pass that on, so the keys did nothing;
// this widget around one does.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct RowStack {
        pub(super) stack: gtk::Stack,
        /// Rows that pass a grab of the focus on to a widget inside.
        pub(super) focus_targets: std::cell::RefCell<Vec<(gtk::Widget, gtk::Widget)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowStack {
        const NAME: &'static str = "KontofuxRowStack";
        type Type = super::RowStack;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for RowStack {
        fn constructed(&self) {
            self.parent_constructed();
            // As high as the row shown.
            self.stack.set_hhomogeneous(false);
            self.stack.set_vhomogeneous(false);
            self.stack.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            self.stack.unparent();
        }
    }

    impl WidgetImpl for RowStack {
        fn grab_focus(&self) -> bool {
            let Some(row) = self.stack.visible_child() else { return false };
            // `child_focus` passes over what isn't mapped (a row off the
            // screen): a row's focus target takes it then.
            let target =
                self.focus_targets.borrow().iter().find(|(of, _)| *of == row).map(|(_, target)| target.clone());
            row.grab_focus()
                || row.child_focus(gtk::DirectionType::TabForward)
                || target.is_some_and(|target| target.grab_focus())
        }

        fn focus(&self, direction: gtk::DirectionType) -> bool {
            // GTK's default would give the focus back to the row it is
            // leaving. (A row off the screen isn't mapped and takes the
            // focus only when it is grabbed.)
            self.stack.child_focus(direction) || (self.obj().focus_child().is_none() && self.grab_focus())
        }
    }
}

glib::wrapper! {
    /// See the module documentation.
    pub struct RowStack(ObjectSubclass<imp::RowStack>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RowStack {
    /// Holds `rows`, the first one shown.
    pub(crate) fn new(rows: &[&gtk::Widget]) -> Self {
        let stack: RowStack = glib::Object::new();
        for row in rows {
            stack.imp().stack.add_child(*row);
        }
        stack
    }

    /// Has `row`, which can't take the keyboard focus itself, pass a grab of
    /// it on to `target` inside it.
    pub(crate) fn set_focus_target(&self, row: &impl IsA<gtk::Widget>, target: &impl IsA<gtk::Widget>) {
        self.imp().focus_targets.borrow_mut().push((row.clone().upcast(), target.clone().upcast()));
    }

    /// Shows `row`, one of those given to [`Self::new`].
    pub(crate) fn show(&self, row: &impl IsA<gtk::Widget>) {
        self.imp().stack.set_visible_child(row);
    }
}
