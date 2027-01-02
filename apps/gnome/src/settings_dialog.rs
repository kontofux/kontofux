/* settings_dialog.rs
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

// The Preferences window: an `AdwPreferencesDialog` with the pages General,
// Localization and Backups (`crate::backups_page`; it adapts to narrow
// windows itself).
// General holds when the database locks by itself and the colour-blind
// palette (applied at once, see `style::set_palette`). Unlike the account
// dialog, there's no explicit "Save" step — every change takes effect right
// away and is saved in the background (`App::update_settings`).
// The choices and their labels are `kontofux_app::settings_dialog`.

use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_core::{AutoLock, ColorPalette, Settings};

use crate::application::KontofuxApplication;
use crate::plain_text;
use kontofux_app::i18n::AVAILABLE_LANGUAGES;
use kontofux_app::settings_dialog::{
    auto_lock_at_index, auto_lock_label, date_style_at_index, date_style_labels, index_of_auto_lock,
    index_of_date_style, index_of_language, index_of_number_format, language_at_index, number_format_at_index,
    number_format_label, palette_for, NUMBER_FORMATS,
};

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/settings-dialog.ui")]
    pub struct KontofuxSettingsDialog {
        #[template_child]
        pub auto_lock_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub color_palette_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub language_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub number_format_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub date_format_row: TemplateChild<adw::ComboRow>,

        /// Show the dates in the dialog's own lists anew.
        pub(crate) date_lists: RefCell<Vec<Box<dyn Fn()>>>,

        /// The application whose settings every change updates. A weak
        /// ref, matching the rest of the codebase's pattern for
        /// back-references, since the app already outlives this dialog.
        pub(crate) app: glib::WeakRef<KontofuxApplication>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxSettingsDialog {
        const NAME: &'static str = "KontofuxSettingsDialog";
        type Type = super::KontofuxSettingsDialog;
        type ParentType = adw::PreferencesDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for KontofuxSettingsDialog {}
    impl WidgetImpl for KontofuxSettingsDialog {}
    impl AdwDialogImpl for KontofuxSettingsDialog {}
    impl PreferencesDialogImpl for KontofuxSettingsDialog {}
}

glib::wrapper! {
    pub struct KontofuxSettingsDialog(ObjectSubclass<imp::KontofuxSettingsDialog>)
        @extends gtk::Widget, adw::Dialog, adw::PreferencesDialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl KontofuxSettingsDialog {
    /// Creates the dialog showing `app`'s current settings; every change
    /// made in it goes to `app` (which saves it).
    pub(crate) fn new(app: &KontofuxApplication) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(app);
        dialog
    }

    fn setup(&self, app: &KontofuxApplication) {
        let imp = self.imp();
        imp.app.set(Some(app));
        crate::backups_page::add_page(self, app);
        crate::plugins_page::add_page(self, app);
        let settings = app.settings();

        let system = gettext("System Default");
        let language_labels: Vec<&str> =
            std::iter::once(system.as_str()).chain(AVAILABLE_LANGUAGES.iter().map(|info| info.native_name)).collect();
        imp.language_row.set_model(Some(&gtk::StringList::new(&language_labels)));
        imp.language_row.set_selected(index_of_language(settings.language));

        let format_labels: Vec<String> = NUMBER_FORMATS.into_iter().map(number_format_label).collect();
        let format_label_refs: Vec<&str> = format_labels.iter().map(String::as_str).collect();
        imp.number_format_row.set_model(Some(&gtk::StringList::new(&format_label_refs)));
        imp.number_format_row.set_selected(index_of_number_format(settings.number_format()));

        let date_labels = date_style_labels(kontofux_app::dates::today());
        let date_label_refs: Vec<&str> = date_labels.iter().map(String::as_str).collect();
        imp.date_format_row.set_model(Some(&gtk::StringList::new(&date_label_refs)));
        imp.date_format_row.set_selected(index_of_date_style(settings.date_style));

        let auto_lock_labels: Vec<String> = AutoLock::ALL.into_iter().map(auto_lock_label).collect();
        let auto_lock_label_refs: Vec<&str> = auto_lock_labels.iter().map(String::as_str).collect();
        imp.auto_lock_row.set_model(Some(&gtk::StringList::new(&auto_lock_label_refs)));
        imp.auto_lock_row.set_selected(index_of_auto_lock(settings.auto_lock));
        imp.color_palette_row.set_active(settings.color_palette == ColorPalette::RedGreenSafe);

        // Every control saves immediately on change; there's no separate
        // "Save" step for preferences.
        let dialog = self.downgrade();
        imp.language_row.connect_selected_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.save_current_settings();
            }
        });

        let dialog = self.downgrade();
        imp.number_format_row.connect_selected_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.save_current_settings();
            }
        });

        let dialog = self.downgrade();
        imp.date_format_row.connect_selected_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.save_current_settings();
            }
        });

        let dialog = self.downgrade();
        imp.auto_lock_row.connect_selected_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.save_current_settings();
            }
        });

        let dialog = self.downgrade();
        imp.color_palette_row.connect_active_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.save_current_settings();
            }
        });
    }

    /// Calls `refresh`, which shows dates in the dialog anew, whenever the
    /// date format changes. It must hold the dialog's parts weakly.
    pub(crate) fn connect_date_format(&self, refresh: impl Fn() + 'static) {
        self.imp().date_lists.borrow_mut().push(Box::new(refresh));
    }

    /// Shows `message` over the dialog (e.g. the settings could not be
    /// saved).
    pub(crate) fn show_toast(&self, message: &str) {
        let toast = plain_text::toast(message);
        self.add_toast(toast);
    }

    /// Hands the form's current values to the application, which applies
    /// and saves them.
    fn save_current_settings(&self) {
        let imp = self.imp();
        let Some(app) = imp.app.upgrade() else {
            return;
        };
        // Settings this dialog doesn't show (e.g. the flicker code's size)
        // stay as they are.
        let number_format = number_format_at_index(imp.number_format_row.selected());
        let settings = Settings {
            language: language_at_index(imp.language_row.selected()),
            thousands_separator_enabled: number_format.is_grouped(),
            decimal_separator: number_format.decimal_separator(),
            date_style: date_style_at_index(imp.date_format_row.selected()),
            auto_lock: auto_lock_at_index(imp.auto_lock_row.selected()),
            color_palette: palette_for(imp.color_palette_row.is_active()),
            ..app.settings()
        };
        let new_dates = settings.date_style != app.settings().date_style;
        app.core().update_settings(settings);
        if new_dates {
            imp.date_lists.borrow().iter().for_each(|refresh| refresh());
        }
    }
}
