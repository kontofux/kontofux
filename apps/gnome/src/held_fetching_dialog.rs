/* held_fetching_dialog.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching" of an account's lists of standing orders and scheduled
// transfers: one of three choices for both, which applies at once. What they
// say is `kontofux_app::held_fetching`; the same for statements is
// `statement_schedule_dialog`.

use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_app::application::App;
use kontofux_app::held_fetching::{choice_texts, fetching_choice, FetchingChoice, CHOICES};
use kontofux_core::HeldFetching;

use crate::plain_text;

/// Opens the dialog for the account over `parent`; `on_chosen` runs after every
/// change.
pub(crate) fn present(parent: &impl IsA<gtk::Widget>, app: &App, account_id: u64, on_chosen: impl Fn() + 'static) {
    let Some(shown) = app.with_database(|db| fetching_choice(db, account_id)).flatten() else { return };
    let app = app.clone();
    let choose = move |choice| {
        app.set_held_fetching(account_id, choice);
        on_chosen();
    };
    build(&shown, choose).present(Some(parent));
}

/// The dialog that shows `shown`; `choose` keeps the user's choice.
fn build(shown: &FetchingChoice, choose: impl Fn(HeldFetching) + 'static) -> adw::Dialog {
    let mut about = vec![gettext("When your standing orders and scheduled transfers are fetched from your bank. This applies to both lists of the account.")];
    about.extend(shown.about_bank.clone());
    let group = plain_text::preferences_group("", &about.join("\n\n"));
    for (row, _) in choice_rows(shown, choose) {
        group.add(&row);
    }
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    adw::Dialog::builder().title(gettext("Automatic Fetching")).content_width(480).child(&toolbar).build()
}

/// A row with a radio button for each choice.
fn choice_rows(
    shown: &FetchingChoice,
    choose: impl Fn(HeldFetching) + 'static,
) -> Vec<(adw::ActionRow, gtk::CheckButton)> {
    let choose = Rc::new(choose);
    let mut rows: Vec<(adw::ActionRow, gtk::CheckButton)> = Vec::new();
    for choice in CHOICES {
        let (title, subtitle) = choice_texts(choice);
        let row = plain_text::action_row(&title, &subtitle);
        row.set_title_lines(0);
        row.set_subtitle_lines(0);
        row.set_sensitive(shown.possible);
        let check = gtk::CheckButton::builder().valign(gtk::Align::Center).active(choice == shown.chosen).build();
        check.set_group(rows.first().map(|(_, first)| first));
        let choose = Rc::clone(&choose);
        check.connect_active_notify(move |check| {
            if check.is_active() {
                choose(choice);
            }
        });
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        rows.push((row, check));
    }
    rows
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn shown(chosen: HeldFetching) -> FetchingChoice {
        let about_bank = Some("Your bank asks for a TAN for each of these lists.".into());
        FetchingChoice { chosen, about_bank, possible: true }
    }

    #[test]
    fn a_choice_applies_at_once_and_can_be_taken_back() {
        crate::display_test::with_gtk(|| {
            for first in CHOICES {
                let chosen: Rc<RefCell<Vec<HeldFetching>>> = Rc::default();
                let noted = Rc::clone(&chosen);
                let rows = choice_rows(&shown(first), move |choice| noted.borrow_mut().push(choice));
                let active = || rows.iter().map(|(_, check)| check.is_active()).collect::<Vec<_>>();
                assert!(chosen.borrow().is_empty(), "opening it sets nothing");
                assert_eq!(active(), CHOICES.map(|choice| choice == first));

                let others = CHOICES.iter().zip(&rows).filter(|(choice, _)| **choice != first);
                let mut expected = Vec::new();
                for (choice, (_, check)) in others {
                    check.set_active(true);
                    expected.push(*choice);
                }
                let back = CHOICES.iter().position(|choice| *choice == first).unwrap();
                rows[back].1.set_active(true);
                expected.push(first);
                assert_eq!(chosen.take(), expected, "each once");
            }

            let none = FetchingChoice { possible: false, ..shown(HeldFetching::WithoutTan) };
            assert!(choice_rows(&none, |_| {}).iter().all(|(row, _)| !row.is_sensitive()));
        });
    }

    #[test]
    fn the_dialog_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let content = build(&shown(HeldFetching::Always), |_| {}).child().unwrap();
                let least = content.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= 360, "text {scale}: {least}");
            }
        });
    }
}
