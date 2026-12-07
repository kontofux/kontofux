/* edit_group_dialog.rs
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

// A minimal "Edit Group" dialog. An `AccountGroup` has exactly one editable
// property — its name — so unlike the account dialog there's no larger
// field set to grow into; this stays a single-field rename dialog on
// purpose rather than anticipating group metadata that doesn't exist yet.

use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;

/// Callback run when the user submits a new name: `Err` with a message to
/// show keeps the dialog open (e.g. the name is taken).
type OnSave = Box<dyn Fn(String) -> Result<(), String>>;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/edit-group-dialog.ui")]
    pub struct KontofuxEditGroupDialog {
        #[template_child]
        pub name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub save_button: TemplateChild<gtk::Button>,

        pub(crate) on_save: RefCell<Option<OnSave>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxEditGroupDialog {
        const NAME: &'static str = "KontofuxEditGroupDialog";
        type Type = super::KontofuxEditGroupDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for KontofuxEditGroupDialog {}
    impl WidgetImpl for KontofuxEditGroupDialog {}
    impl AdwDialogImpl for KontofuxEditGroupDialog {}
}

glib::wrapper! {
    pub struct KontofuxEditGroupDialog(ObjectSubclass<imp::KontofuxEditGroupDialog>)
        @extends gtk::Widget, adw::Dialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl KontofuxEditGroupDialog {
    /// A rename dialog pre-filled with `current_name`.
    pub(crate) fn new(current_name: &str) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(current_name);
        dialog
    }

    /// Registers `f` to run with the new (already trimmed, non-empty) name
    /// when the user submits the form. The dialog closes itself if `f`
    /// accepts it, and shows `f`'s message otherwise.
    pub(crate) fn connect_save(&self, f: impl Fn(String) -> Result<(), String> + 'static) {
        self.imp().on_save.replace(Some(Box::new(f)));
    }

    fn setup(&self, current_name: &str) {
        let imp = self.imp();
        imp.name_row.set_text(current_name);
        self.set_default_widget(Some(&*imp.save_button));

        let dialog = self.downgrade();
        imp.cancel_button.connect_clicked(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
        });

        let dialog = self.downgrade();
        imp.save_button.connect_clicked(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.try_submit();
            }
        });

        let dialog = self.downgrade();
        imp.name_row.connect_entry_activated(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.try_submit();
            }
        });
    }

    fn try_submit(&self) {
        let imp = self.imp();
        let name = imp.name_row.text().trim().to_string();
        if name.is_empty() {
            self.show_error(&gettext("Please enter a group name."));
            return;
        }

        let result = match imp.on_save.borrow().as_ref() {
            Some(callback) => callback(name),
            None => Ok(()),
        };
        match result {
            Ok(()) => {
                imp.on_save.replace(None);
                self.close();
            }
            Err(message) => self.show_error(&message),
        }
    }

    fn show_error(&self, message: &str) {
        let imp = self.imp();
        imp.error_label.set_label(message);
        imp.error_label.set_visible(true);
        imp.name_row.grab_focus();
    }
}
