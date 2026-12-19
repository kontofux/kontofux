/* import_columns.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The "Columns" page of the import of a table file (CSV): how the file was
// recognised (a banner), how it was read (encoding and delimiter, which
// read the file again; header row and first booking row), how its values
// are written (date and number format, the sign rule), what its status and
// direction texts mean, what each column holds, and a preview of the first
// rows as they would be imported, every row that can't be read with its
// reason. The mapping can be saved as a profile with the import. The rules
// and texts are `kontofux_app::import_table`; this is only the widgets.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::ReadHints;
use kontofux_core::Settings;

use crate::bank_setup::action_button;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{self, mark_invalid};
use kontofux_app::development::Development;
use kontofux_app::import_dialog::ProfileSave;
use kontofux_app::import_table::{PreviewRow, TableImport};

/// How long the preview waits for further changes before it maps the rows
/// again.
const PREVIEW_DELAY: Duration = Duration::from_millis(150);

/// What the page asks of the dialog.
pub(crate) struct ColumnsCallbacks {
    /// Read the file again with these hints (another encoding or
    /// delimiter): the page is made anew for what comes back.
    pub(crate) reread: Box<dyn Fn(ReadHints)>,
    /// The user says the file is a statement of another format.
    pub(crate) other_format: Box<dyn Fn()>,
    /// The columns are right: import the table so, with what the import
    /// does with the user's profiles.
    pub(crate) next: Box<dyn Fn(TableImport, Option<ProfileSave>)>,
}

pub(crate) struct ColumnsPage {
    pub(crate) page: adw::NavigationPage,
    import: RefCell<TableImport>,
    settings: Settings,
    callbacks: ColumnsCallbacks,
    next: gtk::Button,
    problem: adw::ActionRow,
    encoding: adw::ComboRow,
    delimiter: adw::ComboRow,
    header_row: adw::SpinRow,
    first_row: adw::SpinRow,
    date_format: adw::ComboRow,
    number_format: adw::ComboRow,
    sign: adw::ComboRow,
    statuses: adw::PreferencesGroup,
    status_rows: RefCell<Vec<adw::ComboRow>>,
    directions: adw::PreferencesGroup,
    direction_rows: RefCell<Vec<adw::ComboRow>>,
    columns: Vec<adw::ComboRow>,
    profile: adw::PreferencesGroup,
    save: adw::SwitchRow,
    name: adw::EntryRow,
    preview: adw::PreferencesGroup,
    preview_list: gtk::ListBox,
    /// The rows after the bookings, left out.
    footer: adw::PreferencesGroup,
    footer_list: gtk::ListBox,
    /// Shown while every row is mapped after "Continue".
    spinner: adw::Spinner,
    /// The page is setting its rows itself: their change signals are no
    /// user's changes.
    filling: Cell<bool>,
    /// Increased on every change, so that only the last of several quick
    /// ones maps the preview again.
    generation: Cell<u64>,
}

/// A combo row titled `title` offering `labels`, searchable when long.
fn combo(title: &str, labels: &[String], selected: u32) -> adw::ComboRow {
    let row = plain_text::combo_row(title);
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    row.set_model(Some(&gtk::StringList::new(&labels)));
    if labels.len() > 10 {
        row.set_expression(Some(widgets::string_expression()));
        row.set_enable_search(true);
    }
    row.set_selected(selected);
    row
}

fn spin(title: &str, min: usize, max: usize, value: usize) -> adw::SpinRow {
    let row = plain_text::spin_row(title, min as f64, max.max(min) as f64, 1.0);
    row.set_value(value as f64);
    row
}

impl ColumnsPage {
    pub(crate) fn new(import: TableImport, settings: Settings, callbacks: ColumnsCallbacks) -> Rc<Self> {
        let next = action_button(&gettext("_Continue"));
        let page_content = adw::PreferencesPage::new();

        let problem = plain_text::action_row("", "");
        problem.add_css_class("error");
        problem.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        let problem_group = adw::PreferencesGroup::new();
        problem_group.add(&problem);
        page_content.add(&problem_group);

        let file = plain_text::preferences_group(
            &gettext("File"),
            &gettext("Changing the encoding or the delimiter reads the file again."),
        );
        let encoding = combo(&gettext("Encoding"), &TableImport::encoding_labels(), import.encoding_position());
        let delimiter = combo(&gettext("Delimiter"), &TableImport::delimiter_labels(), import.delimiter_position());
        let rows = import.row_count();
        let header_row = spin(&gettext("Header Row"), 0, rows, import.header_row());
        header_row.set_subtitle(&gettext("0 if the file has none"));
        let first_row = spin(&gettext("First Booking Row"), 1, rows, import.first_row());
        let other_format = plain_text::button_row(&gettext("Read as a Statement File…"));
        for row in [
            encoding.upcast_ref::<gtk::Widget>(),
            delimiter.upcast_ref(),
            header_row.upcast_ref(),
            first_row.upcast_ref(),
            other_format.upcast_ref(),
        ] {
            file.add(row);
        }

        let values = plain_text::preferences_group(&gettext("Values"), "");
        let date_format = combo(&gettext("Date Format"), &import.date_format_labels(), import.date_format_position());
        let number_format =
            combo(&gettext("Number Format"), &import.number_format_labels(), import.number_format_position());
        let sign = combo(&gettext("Money Out and In"), &TableImport::sign_labels(), import.sign_position());
        values.add(&date_format);
        values.add(&number_format);
        values.add(&sign);

        let statuses =
            plain_text::preferences_group(&gettext("Status Texts"), &gettext("What each status of the file means."));
        let directions = plain_text::preferences_group(
            &gettext("Direction Texts"),
            &gettext("Which way each text of the direction column says the money went."),
        );

        let columns_group = plain_text::preferences_group(&gettext("Columns"), &gettext("What each column holds."));
        let roles = TableImport::role_labels();
        let columns: Vec<adw::ComboRow> = (0..import.column_count())
            .map(|column| {
                let row = combo(&import.column_title(column), &roles, import.role_position(column));
                row.set_subtitle(&import.column_subtitle(column));
                columns_group.add(&row);
                row
            })
            .collect();

        let profile = plain_text::preferences_group(
            &gettext("Profile"),
            &gettext("A saved profile reads the next file of this format without these steps."),
        );
        let save = plain_text::switch_row(&import.save_title());
        let name = plain_text::entry_row(&gettext("Profile Name"));
        name.set_text(&import.profile_name());
        profile.add(&save);
        profile.add(&name);

        let preview = plain_text::preferences_group(&gettext("Preview"), "");
        let preview_list = widgets::boxed_list();
        preview.add(&preview_list);
        let footer = plain_text::preferences_group(&gettext("Left Out at the End"), "");
        let footer_list = widgets::boxed_list();
        footer.add(&footer_list);

        for group in [&file, &values, &statuses, &directions, &columns_group, &profile, &preview, &footer] {
            page_content.add(group);
        }

        let banner = plain_text::banner(&import.banner());
        banner.set_revealed(true);
        let spinner = adw::Spinner::builder().visible(false).build();
        spinner.update_property(&[gtk::accessible::Property::Label(&gettext("Reading every row…"))]);
        let header = adw::HeaderBar::new();
        header.pack_end(&next);
        header.pack_end(&spinner);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&banner);
        toolbar.set_content(Some(&page_content));
        let page = adw::NavigationPage::new(&toolbar, &gettext("Columns"));

        let columns_page = Rc::new(ColumnsPage {
            page,
            import: RefCell::new(import),
            settings,
            callbacks,
            next,
            problem,
            encoding,
            delimiter,
            header_row,
            first_row,
            date_format,
            number_format,
            sign,
            statuses,
            status_rows: RefCell::default(),
            directions,
            direction_rows: RefCell::default(),
            columns,
            profile,
            save,
            name,
            preview,
            preview_list,
            footer,
            footer_list,
            spinner,
            filling: Cell::new(false),
            generation: Cell::new(0),
        });
        columns_page.connect(&other_format);
        columns_page.show_value_texts();
        columns_page.show_state();
        columns_page.refresh_preview();
        columns_page
    }

    /// Calls `f` with the page on a change of a row, unless the page set it.
    fn on_change<W: 'static>(self: &Rc<Self>, f: impl Fn(&Rc<Self>, &W) + 'static) -> impl Fn(&W) + 'static {
        let weak: Weak<Self> = Rc::downgrade(self);
        move |widget: &W| {
            if let Some(page) = weak.upgrade().filter(|page| !page.filling.get()) {
                f(&page, widget);
            }
        }
    }

    fn connect(self: &Rc<Self>, other_format: &adw::ButtonRow) {
        self.encoding.connect_selected_notify(self.on_change(|page, row: &adw::ComboRow| {
            let hints = page.import.borrow().hints_for_encoding(row.selected());
            if let Some(hints) = hints {
                (page.callbacks.reread)(hints);
            }
        }));
        self.delimiter.connect_selected_notify(self.on_change(|page, row: &adw::ComboRow| {
            let hints = page.import.borrow().hints_for_delimiter(row.selected());
            if let Some(hints) = hints {
                (page.callbacks.reread)(hints);
            }
        }));
        self.header_row.connect_value_notify(self.on_change(|page, row: &adw::SpinRow| {
            page.import.borrow_mut().set_header_row(row.value() as usize);
            page.show_rows();
            page.changed();
        }));
        self.first_row.connect_value_notify(self.on_change(|page, row: &adw::SpinRow| {
            page.import.borrow_mut().set_first_row(row.value() as usize);
            page.show_rows();
            page.changed();
        }));
        self.date_format.connect_selected_notify(self.on_change(|page, row: &adw::ComboRow| {
            page.import.borrow_mut().set_date_format(row.selected());
            page.changed();
        }));
        self.number_format.connect_selected_notify(self.on_change(|page, row: &adw::ComboRow| {
            page.import.borrow_mut().set_number_format(row.selected());
            page.changed();
        }));
        self.sign.connect_selected_notify(self.on_change(|page, row: &adw::ComboRow| {
            page.import.borrow_mut().set_sign(row.selected());
            page.show_value_texts();
            page.changed();
        }));
        for (column, row) in self.columns.iter().enumerate() {
            row.connect_selected_notify(self.on_change(move |page, row: &adw::ComboRow| {
                let others = page.import.borrow_mut().set_role(column, row.selected());
                page.filling.set(true);
                for other in others.into_iter().chain([column]) {
                    let import = page.import.borrow();
                    if let Some(row) = page.columns.get(other) {
                        row.set_selected(import.role_position(other));
                        row.set_subtitle(&import.column_subtitle(other));
                    }
                }
                page.filling.set(false);
                page.show_value_texts();
                page.changed();
            }));
        }
        self.save.connect_active_notify(self.on_change(|page, _: &adw::SwitchRow| page.show_state()));
        self.name.connect_changed(self.on_change(|page, _: &adw::EntryRow| page.show_state()));
        let weak = Rc::downgrade(self);
        other_format.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                (page.callbacks.other_format)();
            }
        });
        let weak = Rc::downgrade(self);
        self.next.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.finish();
            }
        });
    }

    /// After a change of the header or the first row: the columns' names
    /// and values, and the rows' limits.
    fn show_rows(self: &Rc<Self>) {
        let import = self.import.borrow();
        self.filling.set(true);
        self.header_row.set_value(import.header_row() as f64);
        self.first_row.set_value(import.first_row() as f64);
        for (column, row) in self.columns.iter().enumerate() {
            row.set_title(&import.column_title(column));
            row.set_subtitle(&import.column_subtitle(column));
        }
        self.filling.set(false);
        drop(import);
        self.show_value_texts();
    }

    /// Shows a row per text of the status column and, for the direction
    /// rule, of the direction column, with what each means.
    fn show_value_texts(self: &Rc<Self>) {
        let import = self.import.borrow();
        let statuses: Vec<(String, u32)> = (0..import.status_texts().len())
            .map(|index| {
                (TableImport::value_title(&import.status_texts()[index].text), import.status_meaning_position(index))
            })
            .collect();
        let directions: Vec<(String, u32)> = (0..import.direction_texts().len())
            .map(|index| {
                (TableImport::value_title(&import.direction_texts()[index].text), import.direction_position(index))
            })
            .collect();
        drop(import);
        self.fill_texts(
            &self.statuses,
            &self.status_rows,
            statuses,
            TableImport::status_meaning_labels(),
            |import, index, position| {
                import.set_status_meaning(index, position);
            },
        );
        self.fill_texts(
            &self.directions,
            &self.direction_rows,
            directions,
            TableImport::direction_labels(),
            |import, index, position| {
                import.set_direction(index, position);
            },
        );
    }

    fn fill_texts(
        self: &Rc<Self>,
        group: &adw::PreferencesGroup,
        rows: &RefCell<Vec<adw::ComboRow>>,
        texts: Vec<(String, u32)>,
        labels: Vec<String>,
        set: fn(&mut TableImport, usize, u32),
    ) {
        for row in rows.take() {
            group.remove(&row);
        }
        group.set_visible(!texts.is_empty());
        let made = texts
            .into_iter()
            .enumerate()
            .map(|(index, (title, position))| {
                let row = combo(&title, &labels, position);
                row.connect_selected_notify(self.on_change(move |page, row: &adw::ComboRow| {
                    set(&mut page.import.borrow_mut(), index, row.selected());
                    page.changed();
                }));
                group.add(&row);
                row
            })
            .collect();
        rows.replace(made);
    }

    /// After any change of the mapping: the Continue button now, the
    /// preview once the changes pause.
    fn changed(self: &Rc<Self>) {
        self.show_state();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(PREVIEW_DELAY, move || {
            if let Some(page) = weak.upgrade().filter(|page| page.generation.get() == generation) {
                page.refresh_preview();
            }
        });
    }

    /// Shows what keeps the import from going on, and the profile's rows.
    fn show_state(&self) {
        let import = self.import.borrow();
        self.profile.set_visible(import.can_save_profile());
        self.name.set_visible(self.save.is_active());
        self.date_format.set_subtitle(&import.date_format_hint().unwrap_or_default());
        self.number_format.set_subtitle(&import.number_format_hint().unwrap_or_default());
        let problem = import.problem();
        let name_missing = self.save.is_active() && import.can_save_profile() && self.name.text().trim().is_empty();
        mark_invalid(&self.name, name_missing);
        self.problem.set_title(problem.as_deref().unwrap_or_default());
        self.problem.set_visible(problem.is_some());
        self.next.set_sensitive(problem.is_none() && !name_missing);
    }

    /// Maps the first rows again and shows them.
    fn refresh_preview(&self) {
        let preview = self.import.borrow().preview(self.settings);
        self.preview.set_plain_description(&preview.description);
        self.preview_list.remove_all();
        self.preview_list.set_visible(!preview.rows.is_empty());
        for row in &preview.rows {
            self.preview_list.append(&preview_row(row));
        }
        self.footer.set_visible(preview.footer_text.is_some());
        self.footer.set_plain_description(preview.footer_text.as_deref().unwrap_or_default());
        self.footer_list.remove_all();
        for row in &preview.footer {
            self.footer_list.append(&preview_row(row));
        }
    }

    /// While every row is mapped: a spinner, and Continue waits.
    pub(crate) fn set_busy(&self, busy: bool) {
        self.spinner.set_visible(busy);
        if busy {
            self.next.set_sensitive(false);
        } else {
            self.show_state();
        }
    }

    fn finish(&self) {
        let import = self.import.borrow();
        let save = self.save.is_active() && import.can_save_profile();
        match import.profile_save(save, &self.name.text()) {
            Ok(profile) => (self.callbacks.next)(import.clone(), profile),
            Err(problem) => {
                mark_invalid(&self.name, true);
                self.problem.set_title(&problem);
                self.problem.set_visible(true);
            }
        }
    }
}

/// A row of the preview: a booking with its amount (red when money goes
/// out), or a row that isn't imported and why.
pub(crate) fn preview_row(row: &PreviewRow) -> adw::ActionRow {
    let shown = match &row.amount {
        Some(amount) => {
            let development = if row.negative { Development::Worse } else { Development::Same };
            crate::overview::amount_row(&row.title, &row.subtitle, amount, development)
        }
        None => plain_text::action_row(&row.title, &row.subtitle),
    };
    shown.set_subtitle_lines(2);
    if let Some(error) = &row.error {
        let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        icon.add_css_class("warning");
        widgets::set_tooltip_of_new(&icon, &gettext("Can’t be read"));
        icon.update_property(&[gtk::accessible::Property::Label(&gettext("Can’t be read"))]);
        shown.add_prefix(&icon);
        shown.update_property(&[gtk::accessible::Property::Description(error)]);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAST_ROOM: i32 = 360 - 2 * 12;

    fn row(title: &str, subtitle: &str, amount: Option<&str>, error: Option<&str>) -> PreviewRow {
        PreviewRow {
            row: 2,
            title: title.into(),
            subtitle: subtitle.into(),
            amount: amount.map(Into::into),
            negative: amount.is_some_and(|amount| amount.starts_with('-')),
            error: error.map(Into::into),
        }
    }

    /// A preview row's amount stays in one line in the app's least window
    /// whatever its name and purpose (the bug of the Overview's "Latest
    /// Transactions" and the Transactions list), and nothing breaks without
    /// need; a row that can't be read fits as well.
    #[test]
    fn preview_rows_fit_the_least_window_without_needless_breaks() {
        crate::display_test::with_gtk(|| {
            let rows = [
                row("REWE Markt GmbH", "01.12.2026 · Einkauf", Some("-54,10 €"), None),
                row(
                    "Stadtwerke Musterstadt GmbH Abschlag Strom und Gas Vertragskonto 1234567890",
                    "01.12.2026 · Abschlag Dezember Vertragskonto 1234567890 Zählernummer 987654321",
                    Some("-1.234.567,89 €"),
                    None,
                ),
                row(
                    "Row 12",
                    "“31.13.2026” in “Buchungstag” is not a date of the chosen format",
                    None,
                    Some("“31.13.2026” in “Buchungstag” is not a date of the chosen format"),
                ),
            ];
            for shown in &rows {
                let list = widgets::boxed_list();
                list.append(&preview_row(shown));
                let least = list.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= LEAST_ROOM, "{}: {least} of {LEAST_ROOM}", shown.title);
                if let Some(amount) = &shown.amount {
                    assert_eq!(crate::display_test::lines_of(&list, amount, LEAST_ROOM), 1, "{amount}");
                }
                let needless = crate::display_test::needless_breaks(&list, LEAST_ROOM);
                assert!(needless.is_empty(), "{needless:#?}");
            }
        });
    }
}
