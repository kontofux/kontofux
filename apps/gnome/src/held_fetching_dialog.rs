/* held_fetching_dialog.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching" of an account's lists of standing orders and scheduled
// transfers: one switch for both, which applies at once. What it says is
// `kontofux_app::held_fetching`; the same for statements is
// `statement_schedule_dialog`.

use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_app::application::App;
use kontofux_app::held_fetching::{fetching_row, FetchingRow};

use crate::plain_text;

/// Opens the dialog for the account over `parent`; `on_chosen` runs after every
/// change.
pub(crate) fn present(parent: &impl IsA<gtk::Widget>, app: &App, account_id: u64, on_chosen: impl Fn() + 'static) {
    let row = move |app: &App| app.with_database(|db| fetching_row(db, account_id)).flatten();
    let Some(shown) = row(app) else { return };
    let app = app.clone();
    let set = move |on| {
        app.set_held_fetching(account_id, on);
        on_chosen();
        row(&app)
    };
    build(&shown, set).present(Some(parent));
}

/// The dialog that shows `row`; `set` keeps the user's choice and returns what
/// the row says then (`None` if the account or its link is gone).
fn build(row: &FetchingRow, set: impl Fn(bool) -> Option<FetchingRow> + 'static) -> adw::Dialog {
    let group = plain_text::preferences_group(
        "",
        &gettext("The lists of your standing orders and scheduled transfers are fetched together with your transactions when you synchronize. If your bank asks for a TAN for a list, you can skip it. You can always fetch a list by hand."),
    );
    group.add(&switch_row(row, set));
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    adw::Dialog::builder().title(gettext("Automatic Fetching")).content_width(480).child(&toolbar).build()
}

fn switch_row(shown: &FetchingRow, set: impl Fn(bool) -> Option<FetchingRow> + 'static) -> adw::SwitchRow {
    let row = plain_text::switch_row(&gettext("Fetch Automatically"));
    row.set_subtitle(&shown.status);
    row.set_subtitle_lines(0);
    row.set_active(shown.on);
    row.set_sensitive(shown.possible);
    let set = Rc::new(set);
    row.connect_active_notify(move |row| {
        if let Some(shown) = set(row.is_active()) {
            row.set_subtitle(&shown.status);
        }
    });
    row
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn row(on: bool) -> FetchingRow {
        let status = if on { "With each synchronization" } else { "Only when you fetch them" };
        FetchingRow { on, status: format!("{status}\nYour bank asks for a TAN each time."), possible: true }
    }

    #[test]
    fn the_switch_applies_at_once_and_says_what_it_did() {
        crate::display_test::with_gtk(|| {
            let chosen: Rc<RefCell<Vec<bool>>> = Rc::default();
            let noted = Rc::clone(&chosen);
            let switch = switch_row(&row(false), move |on| {
                noted.borrow_mut().push(on);
                Some(row(on))
            });
            assert!(chosen.borrow().is_empty() && !switch.is_active(), "opening it sets nothing");
            switch.set_active(true);
            assert_eq!(switch.subtitle().unwrap(), row(true).status);
            switch.set_active(false);
            assert_eq!(chosen.take(), [true, false]);

            let none = FetchingRow { possible: false, ..row(false) };
            assert!(!switch_row(&none, |_| None).is_sensitive());
        });
    }

    #[test]
    fn the_dialog_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let content = build(&row(true), |_| None).child().unwrap();
                let least = content.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= 360, "text {scale}: {least}");
            }
        });
    }
}
