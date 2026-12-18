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

// The small dialog of an account group, for a new one and for an existing
// one: its name and whether the account list shows its total. What it gives
// and why a name is refused are `kontofux_app::account_groups`.

use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_app::account_groups::GroupDraft;

/// Callback run when the user submits the form: `Err` with a message to
/// show keeps the dialog open (e.g. the name is empty or taken).
type OnSave = Box<dyn Fn(&GroupDraft) -> Result<(), String>>;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/edit-group-dialog.ui")]
    pub struct KontofuxEditGroupDialog {
        #[template_child]
        pub name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub show_total_row: TemplateChild<adw::SwitchRow>,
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
    /// The dialog for a new group.
    pub(crate) fn new_for_create() -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.set_title(&gettext("New Account Group"));
        dialog.imp().save_button.set_label(&gettext("Add"));
        dialog.setup();
        dialog
    }

    /// The dialog for an existing group, filled in with `current`.
    pub(crate) fn new_for_edit(current: &GroupDraft) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.imp().name_row.set_text(&current.name);
        dialog.imp().show_total_row.set_active(current.show_total);
        dialog.setup();
        dialog
    }

    /// Registers `f` to run when the user submits the form. The dialog
    /// closes itself if `f` accepts it, and shows `f`'s message otherwise.
    pub(crate) fn connect_save(&self, f: impl Fn(&GroupDraft) -> Result<(), String> + 'static) {
        self.imp().on_save.replace(Some(Box::new(f)));
    }

    fn setup(&self) {
        let imp = self.imp();
        self.set_default_widget(Some(&*imp.save_button));
        self.set_focus(Some(&*imp.name_row));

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
        let draft = GroupDraft { name: imp.name_row.text().to_string(), show_total: imp.show_total_row.is_active() };
        let result = match imp.on_save.borrow().as_ref() {
            Some(callback) => callback(&draft),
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

#[cfg(test)]
mod tests {
    /// A part missing from the template would end the app when the dialog
    /// opens. (Tests have no resources: the template is built as a plain
    /// dialog.)
    #[test]
    fn the_template_has_every_part_the_dialog_uses() {
        crate::display_test::with_gtk(|| {
            let ui = include_str!("../resources/edit-group-dialog.ui")
                .replace(
                    "<template class=\"KontofuxEditGroupDialog\" parent=\"AdwDialog\">",
                    "<object class=\"AdwDialog\">",
                )
                .replace("</template>", "</object>");
            let builder = gtk::Builder::from_string(&ui);
            assert!(builder.object::<adw::EntryRow>("name_row").is_some());
            assert!(builder.object::<adw::SwitchRow>("show_total_row").is_some());
            assert!(builder.object::<gtk::Label>("error_label").is_some());
            for button in ["cancel_button", "save_button"] {
                assert!(builder.object::<gtk::Button>(button).is_some(), "{button}");
            }
        });
    }
}
