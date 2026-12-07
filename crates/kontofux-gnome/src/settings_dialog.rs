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
// Localization and Online Banking (it adapts to narrow windows itself).
// General holds when the database locks by itself and the colour-blind
// palette (applied at once, see `style::set_palette`). Unlike the account
// dialog, there's no explicit "Save" step — every change takes effect right
// away and is saved in the background (`KontofuxApplication::update_settings`).
//
// The Online Banking page shows what the banking backend is and can do,
// asked from the bank helper the first time the page is shown.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Capabilities, SupportedTanKinds};
use kontofux_core::fints::FinTsProductId;
use kontofux_core::{AutoLock, ColorPalette, Currency, DecimalSeparator, Language, Money, NumberFormat, Settings};

use crate::application::KontofuxApplication;
use crate::bank_service::{self, BankFailure};
use crate::i18n::AVAILABLE_LANGUAGES;
use crate::plain_text;

/// The number formats offered, in the order of the dropdown: a period or
/// a comma as thousands separator (with the other one for the decimals),
/// or no thousands separator. Each is shown as an example amount written
/// in it, see [`number_format_label`].
const NUMBER_FORMATS: [NumberFormat; 4] = [
    NumberFormat::new(DecimalSeparator::Comma, true),
    NumberFormat::new(DecimalSeparator::Period, true),
    NumberFormat::new(DecimalSeparator::Comma, false),
    NumberFormat::new(DecimalSeparator::Period, false),
];

/// The language row lists "System Default" first, then
/// [`AVAILABLE_LANGUAGES`].
fn index_of_language(language: Language) -> u32 {
    AVAILABLE_LANGUAGES.iter().position(|info| info.language == language).map_or(0, |index| index as u32 + 1)
}

fn language_at_index(index: u32) -> Language {
    index
        .checked_sub(1)
        .and_then(|index| AVAILABLE_LANGUAGES.get(index as usize))
        .map_or(Language::System, |info| info.language)
}

fn index_of_number_format(format: NumberFormat) -> u32 {
    NUMBER_FORMATS.iter().position(|candidate| *candidate == format).unwrap_or(0) as u32
}

fn number_format_at_index(index: u32) -> NumberFormat {
    NUMBER_FORMATS.get(index as usize).copied().unwrap_or_default()
}

fn index_of_auto_lock(auto_lock: AutoLock) -> u32 {
    AutoLock::ALL.iter().position(|candidate| *candidate == auto_lock).unwrap_or(0) as u32
}

fn auto_lock_at_index(index: u32) -> AutoLock {
    AutoLock::ALL.get(index as usize).copied().unwrap_or_default()
}

/// The dropdown entry for `auto_lock`.
fn auto_lock_label(auto_lock: AutoLock) -> String {
    match auto_lock {
        AutoLock::After5Minutes => gettext("5 Minutes"),
        AutoLock::After15Minutes => gettext("15 Minutes"),
        AutoLock::After30Minutes => gettext("30 Minutes"),
        AutoLock::After1Hour => gettext("1 Hour"),
        AutoLock::Never => gettext("Never"),
    }
}

/// The palette the colour-blindness switch stands for.
fn palette_for(red_green_safe: bool) -> ColorPalette {
    if red_green_safe {
        ColorPalette::RedGreenSafe
    } else {
        ColorPalette::Standard
    }
}

/// The dropdown entry for `format`: an amount written in it, rendered by
/// the same formatter as every amount in the app.
fn number_format_label(format: NumberFormat) -> String {
    format.format_amount(Money::from_minor(123_456_789, Currency::EUR))
}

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
        pub banking_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub fints_product_id_row: TemplateChild<adw::EntryRow>,
        /// The saved FinTS product registration (the row may hold an
        /// unapplied or invalid edit).
        pub(crate) fints_product_id: Cell<Option<FinTsProductId>>,

        /// The rows currently in `banking_group`.
        pub(crate) banking_rows: RefCell<Vec<adw::PreferencesRow>>,
        /// Whether the banking backend was asked already.
        pub(crate) banking_requested: Cell<bool>,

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

        let auto_lock_labels: Vec<String> = AutoLock::ALL.into_iter().map(auto_lock_label).collect();
        let auto_lock_label_refs: Vec<&str> = auto_lock_labels.iter().map(String::as_str).collect();
        imp.auto_lock_row.set_model(Some(&gtk::StringList::new(&auto_lock_label_refs)));
        imp.auto_lock_row.set_selected(index_of_auto_lock(settings.auto_lock));
        imp.color_palette_row.set_active(settings.color_palette == ColorPalette::RedGreenSafe);

        imp.fints_product_id.set(settings.fints_product_id);
        imp.fints_product_id_row.set_text(settings.fints_product_id.as_ref().map_or("", FinTsProductId::as_str));
        let dialog = self.downgrade();
        imp.fints_product_id_row.connect_apply(move |row| {
            let Some(dialog) = dialog.upgrade() else {
                return;
            };
            match FinTsProductId::parse_optional(&row.text()) {
                Ok(id) => {
                    row.remove_css_class("error");
                    dialog.imp().fints_product_id.set(id);
                    dialog.save_current_settings();
                }
                Err(_) => row.add_css_class("error"),
            }
        });
        imp.fints_product_id_row.connect_changed(|row| {
            let valid = FinTsProductId::parse_optional(&row.text()).is_ok();
            if valid {
                row.remove_css_class("error");
            } else {
                row.add_css_class("error");
            }
        });

        // The backend is asked once its page is shown.
        self.connect_visible_page_name_notify(|dialog| {
            if dialog.visible_page_name().as_deref() == Some("banking") {
                dialog.load_banking_backend();
            }
        });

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

    /// Shows the Online Banking page with the FinTS product registration
    /// number focused.
    pub(crate) fn focus_fints_registration(&self) {
        self.set_visible_page_name("banking");
        self.set_focus(Some(&*self.imp().fints_product_id_row));
    }

    /// Shows `message` over the dialog (e.g. the settings could not be
    /// saved).
    pub(crate) fn show_toast(&self, message: &str) {
        let toast = plain_text::toast(message);
        self.add_toast(toast);
    }

    /// Asks the bank helper what the banking backend is, once, and shows it.
    fn load_banking_backend(&self) {
        let imp = self.imp();
        if imp.banking_requested.replace(true) {
            return;
        }
        let Some(app) = imp.app.upgrade() else {
            return;
        };
        let spinner = adw::Spinner::new();
        self.set_banking_rows(vec![row(&gettext("Checking the banking backend…"), None, Some(spinner.upcast_ref()))]);

        let dialog = self.downgrade();
        glib::spawn_future_local(async move {
            let result = bank_service::capabilities(&app).await;
            if let Some(dialog) = dialog.upgrade() {
                dialog.show_banking_backend(result);
            }
        });
    }

    fn show_banking_backend(&self, result: Result<Capabilities, BankFailure>) {
        let rows = match result {
            Ok(capabilities) => capability_rows(&capabilities),
            Err(failure) => {
                // Asking again later might work (e.g. after another
                // operation finished).
                self.imp().banking_requested.set(false);
                vec![row(&gettext("Online banking is not available"), Some(&failure.user_message()), None)]
            }
        };
        self.set_banking_rows(rows);
    }

    fn set_banking_rows(&self, rows: Vec<adw::PreferencesRow>) {
        let imp = self.imp();
        for old in imp.banking_rows.borrow_mut().drain(..) {
            imp.banking_group.remove(&old);
        }
        for row in &rows {
            imp.banking_group.add(row);
        }
        imp.banking_rows.replace(rows);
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
            fints_product_id: imp.fints_product_id.get(),
            auto_lock: auto_lock_at_index(imp.auto_lock_row.selected()),
            color_palette: palette_for(imp.color_palette_row.is_active()),
            ..app.settings()
        };
        app.update_settings(settings);
    }
}

/// A read-only row. Titles and subtitles may come from the bank helper, so
/// they are never parsed as markup.
fn row(title: &str, subtitle: Option<&str>, suffix: Option<&gtk::Widget>) -> adw::PreferencesRow {
    let row = plain_text::action_row(title, "");
    if let Some(subtitle) = subtitle {
        row.set_subtitle(subtitle);
        row.set_subtitle_selectable(true);
    }
    if let Some(suffix) = suffix {
        row.add_suffix(suffix);
    }
    row.upcast()
}

fn capability_rows(capabilities: &Capabilities) -> Vec<adw::PreferencesRow> {
    let mut rows = vec![row(&gettext("Backend"), Some(&capabilities.backend_name), None)];
    for component in &capabilities.components {
        rows.push(row(&component.name, Some(&component.version), None));
    }
    let payee_verification = if capabilities.verification_of_payee {
        gettext("Supported")
    } else {
        gettext("Not supported by this version, so transfers are not available")
    };
    rows.push(row(&gettext("Verification of Payee"), Some(&payee_verification), None));
    let payments = payment_kind_names(&capabilities.operations);
    let payments = if payments.is_empty() { gettext("Fetching only") } else { payments.join(", ") };
    rows.push(row(&gettext("Payments"), Some(&payments), None));
    let tan_kinds = tan_kind_names(&capabilities.tan_kinds);
    let tan_kinds = if tan_kinds.is_empty() { gettext("None") } else { tan_kinds.join(", ") };
    rows.push(row(&gettext("TAN Procedures"), Some(&tan_kinds), None));
    rows
}

/// The kinds of payments the backend can send, by name.
fn payment_kind_names(operations: &kontofux_banking::SupportedOperations) -> Vec<String> {
    [
        (operations.transfers, gettext("SEPA transfers")),
        (operations.instant_transfers, gettext("instant transfers")),
        (operations.dated_transfers, gettext("scheduled transfers")),
        (operations.standing_order_changes, gettext("standing orders")),
    ]
    .into_iter()
    .filter_map(|(supported, name)| supported.then_some(name))
    .collect()
}

/// The kinds of TAN procedures the backend can present, by name.
fn tan_kind_names(kinds: &SupportedTanKinds) -> Vec<String> {
    [
        (kinds.text, gettext("TAN by text message or app")),
        (kinds.chiptan_manual, gettext("chipTAN manual")),
        (kinds.chiptan_flicker, gettext("chipTAN flicker code")),
        (kinds.image, gettext("photoTAN and QR codes")),
        (kinds.decoupled, gettext("Approval in the banking app")),
    ]
    .into_iter()
    .filter_map(|(supported, name)| supported.then_some(name))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_tan_procedures_are_listed() {
        let kinds = SupportedTanKinds { text: true, decoupled: true, ..SupportedTanKinds::default() };
        assert_eq!(tan_kind_names(&kinds), ["TAN by text message or app", "Approval in the banking app"]);
        assert!(tan_kind_names(&SupportedTanKinds::default()).is_empty());
    }

    #[test]
    fn language_index_round_trips_for_every_variant() {
        for info in AVAILABLE_LANGUAGES {
            assert_eq!(language_at_index(index_of_language(info.language)), info.language);
        }
        assert_eq!(index_of_language(Language::System), 0);
        assert_eq!(language_at_index(0), Language::System);
    }

    #[test]
    fn every_number_format_is_offered_once() {
        for separator in [DecimalSeparator::Comma, DecimalSeparator::Period] {
            for grouped in [true, false] {
                let format = NumberFormat::new(separator, grouped);
                assert_eq!(number_format_at_index(index_of_number_format(format)), format);
            }
        }
    }

    #[test]
    fn every_auto_lock_choice_is_offered_once_with_its_own_label() {
        for auto_lock in AutoLock::ALL {
            assert_eq!(auto_lock_at_index(index_of_auto_lock(auto_lock)), auto_lock);
        }
        assert_eq!(auto_lock_at_index(99), AutoLock::default());
        let labels: Vec<String> = AutoLock::ALL.into_iter().map(auto_lock_label).collect();
        assert_eq!(labels, ["5 Minutes", "15 Minutes", "30 Minutes", "1 Hour", "Never"]);
    }

    #[test]
    fn number_formats_are_shown_as_examples() {
        let labels: Vec<String> = NUMBER_FORMATS.into_iter().map(number_format_label).collect();
        assert_eq!(labels, ["1.234.567,89", "1,234,567.89", "1234567,89", "1234567.89"]);
    }

    #[test]
    fn default_settings_map_to_the_first_combo_row_entry() {
        let defaults = Settings::default();

        assert_eq!(index_of_language(defaults.language), 0);
        assert_eq!(index_of_number_format(defaults.number_format()), 0);
    }

    #[test]
    fn out_of_range_index_falls_back_to_the_default_rather_than_panicking() {
        assert_eq!(language_at_index(99), Language::System);
        assert_eq!(number_format_at_index(99), Settings::default().number_format());
    }
}
