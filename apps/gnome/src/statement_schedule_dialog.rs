/* statement_schedule_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching": whether and how often a synchronization fetches an
// account's electronic statements along, one expandable row with a switch
// per linked account of the Statements tab's selection. A change applies at
// once. Where it can't work, the row says why and its switch does nothing;
// where the bank asks for a TAN each time, the row says so.
// What it offers and says is `kontofux_app::statement_schedule`.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_app::accounts::AccountFilter;
use kontofux_app::application::App;
use kontofux_app::dates::today;
use kontofux_app::statement_schedule::{
    schedule_rows, weekday_names, Choice, ScheduleFields, ScheduleRow, FEW_DAYS, MONTH_DAYS,
};
use kontofux_app::statements_view::Scope;
use kontofux_core::{StatementSchedule, Weekday};

use crate::plain_text;
use crate::KontofuxWindow;

/// Opens the dialog for the accounts of `filter`.
pub(crate) fn present(window: &KontofuxWindow, filter: AccountFilter) {
    let app = window.app().core().clone();
    let rows = app.with_database(|db| Some(schedule_rows(db, &Scope::of(db, filter)?, today()))).flatten();
    let Some(rows) = rows else { return };
    build(rows, &(Rc::new(move |account_id, schedule| set_schedule(&app, account_id, schedule)) as Setter))
        .present(Some(window));
}

/// Sets an account's schedule; what its row says then (`None` if it or its
/// link is gone).
type Setter = Rc<dyn Fn(u64, Option<StatementSchedule>) -> Option<String>>;

fn set_schedule(app: &App, account_id: u64, schedule: Option<StatementSchedule>) -> Option<String> {
    app.set_statement_schedule(account_id, schedule);
    let status = app.with_database(|db| {
        let scope = Scope::of(db, AccountFilter::Account(account_id))?;
        schedule_rows(db, &scope, today()).pop().map(|row| row.status_and_note())
    });
    status.flatten()
}

fn build(rows: Vec<ScheduleRow>, set: &Setter) -> adw::Dialog {
    let group = plain_text::preferences_group(
        "",
        &gettext("New statements are fetched together with your transactions when you synchronize, at the first synchronization from the chosen day on. “Fetch New” always fetches them."),
    );
    for row in rows {
        group.add(&account_row(row, set));
    }
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    adw::Dialog::builder()
        .title(gettext("Automatic Fetching"))
        .content_width(520)
        .content_height(480)
        .child(&toolbar)
        .build()
}

fn account_row(account: ScheduleRow, set: &Setter) -> gtk::Widget {
    if !account.possible {
        let row = plain_text::switch_row(&account.title);
        row.set_subtitle(&account.status);
        row.set_sensitive(false);
        return row.upcast();
    }
    let row = plain_text::expander_row(&account.title, &account.status_and_note());
    row.set_show_enable_switch(true);
    row.set_enable_expansion(account.schedule.is_some());

    let fields = ScheduleFields::of(account.schedule, today());
    let choice = plain_text::combo_row(&gettext("How Often"));
    let names: Vec<String> = Choice::ALL.iter().map(|choice| choice.name()).collect();
    choice.set_model(Some(&string_list(&names)));
    choice.set_selected(index_of(&Choice::ALL, fields.choice));
    let days =
        plain_text::spin_row(&gettext("Number of Days"), f64::from(*FEW_DAYS.start()), f64::from(*FEW_DAYS.end()), 1.0);
    days.set_value(f64::from(fields.days));
    let weekday = plain_text::combo_row(&gettext("Weekday"));
    weekday.set_model(Some(&string_list(&weekday_names())));
    weekday.set_selected(index_of(&Weekday::ALL, fields.weekday));
    let month_day = plain_text::spin_row(
        &gettext("Day of the Month"),
        f64::from(*MONTH_DAYS.start()),
        f64::from(*MONTH_DAYS.end()),
        1.0,
    );
    month_day.set_value(f64::from(fields.month_day));
    for field in [choice.upcast_ref::<gtk::Widget>(), days.upcast_ref(), weekday.upcast_ref(), month_day.upcast_ref()] {
        row.add_row(field);
    }

    let shown = Rc::new(Cell::new(fields));
    let show_second = {
        let (days, weekday, month_day) = (days.downgrade(), weekday.downgrade(), month_day.downgrade());
        move |choice: Choice| {
            let (Some(days), Some(weekday), Some(month_day)) = (days.upgrade(), weekday.upgrade(), month_day.upgrade())
            else {
                return;
            };
            days.set_visible(choice == Choice::EveryFewDays);
            weekday.set_visible(choice == Choice::Weekly);
            month_day.set_visible(choice == Choice::Monthly);
        }
    };
    show_second(fields.choice);

    let apply = {
        let (set, row, shown) = (Rc::clone(set), row.downgrade(), Rc::clone(&shown));
        let account_id = account.account_id;
        move || {
            let Some(row) = row.upgrade() else { return };
            let schedule = row.enables_expansion().then(|| shown.get().schedule());
            if let Some(status) = set(account_id, schedule) {
                row.set_subtitle(&status);
            }
        }
    };
    let apply = Rc::new(apply);
    let on_switch = Rc::clone(&apply);
    row.connect_enable_expansion_notify(move |row| {
        row.set_expanded(row.enables_expansion());
        on_switch();
    });
    let change = move |change: &dyn Fn(&mut ScheduleFields)| {
        let mut fields = shown.get();
        change(&mut fields);
        if fields != shown.replace(fields) {
            show_second(fields.choice);
            apply();
        }
    };
    let change = Rc::new(change);
    let on_change = Rc::clone(&change);
    choice.connect_selected_notify(move |choice| {
        if let Some(choice) = Choice::ALL.get(choice.selected() as usize) {
            on_change(&|fields| fields.choice = *choice);
        }
    });
    let on_change = Rc::clone(&change);
    days.connect_value_notify(move |days| on_change(&|fields| fields.days = number(days)));
    let on_change = Rc::clone(&change);
    weekday.connect_selected_notify(move |weekday| {
        if let Some(weekday) = Weekday::ALL.get(weekday.selected() as usize) {
            on_change(&|fields| fields.weekday = *weekday);
        }
    });
    month_day.connect_value_notify(move |day| change(&|fields| fields.month_day = number(day)));
    row.upcast()
}

/// The whole number `row`, whose range fits a `u8`, shows.
fn number(row: &adw::SpinRow) -> u8 {
    row.value().round() as u8
}

fn string_list(texts: &[String]) -> gtk::StringList {
    gtk::StringList::new(&texts.iter().map(String::as_str).collect::<Vec<_>>())
}

fn index_of<T: PartialEq>(all: &[T], one: T) -> u32 {
    all.iter().position(|item| *item == one).and_then(|index| u32::try_from(index).ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn row(possible: bool, schedule: Option<StatementSchedule>) -> ScheduleRow {
        let status = "Your bank offers no electronic statements for this account.";
        let title = "Girokonto (Sparkasse)".into();
        ScheduleRow { account_id: 7, title, status: status.into(), note: None, possible, schedule }
    }

    /// What a row set, and one that notes it.
    fn noting() -> (Rc<RefCell<Vec<Option<StatementSchedule>>>>, Setter) {
        let set: Rc<RefCell<Vec<_>>> = Rc::default();
        let notes = Rc::clone(&set);
        (
            set,
            Rc::new(move |account_id, schedule| {
                assert_eq!(account_id, 7);
                notes.borrow_mut().push(schedule);
                Some(format!("{schedule:?}"))
            }),
        )
    }

    /// The fields of `row`, in order.
    fn fields(row: &gtk::Widget) -> Vec<gtk::Widget> {
        fn walk(widget: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
            if widget.is::<adw::ComboRow>() || widget.is::<adw::SpinRow>() {
                found.push(widget.clone());
                return;
            }
            let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
            children.for_each(|child| walk(&child, found));
        }
        let mut found = Vec::new();
        walk(row, &mut found);
        found
    }

    #[test]
    fn every_change_applies_at_once_and_only_the_choice_s_field_is_shown() {
        crate::display_test::with_gtk(|| {
            let (set, setter) = noting();
            let widget = account_row(row(true, None), &setter);
            let row = widget.downcast_ref::<adw::ExpanderRow>().unwrap();
            let fields = fields(&widget);
            let [choice, days, weekday, month_day] = &fields[..] else { panic!("{fields:?}") };
            let shown = || [days, weekday, month_day].map(|field| field.get_visible());
            assert!(set.borrow().is_empty(), "opening it sets nothing");

            row.set_enable_expansion(true);
            let weekly = StatementSchedule::Weekly(Weekday::of(today()));
            assert_eq!(set.take(), [Some(weekly)]);
            assert_eq!(row.subtitle(), format!("{:?}", Some(weekly)), "the row says what is set now");
            assert_eq!(shown(), [false, true, false]);

            let choose = |choice: &gtk::Widget, n| choice.downcast_ref::<adw::ComboRow>().unwrap().set_selected(n);
            choose(choice, 1);
            assert_eq!((set.take(), shown()), (vec![Some(StatementSchedule::EveryDays(3))], [true, false, false]));
            days.downcast_ref::<adw::SpinRow>().unwrap().set_value(5.0);
            assert_eq!(set.take(), [Some(StatementSchedule::EveryDays(5))]);
            choose(choice, 3);
            assert_eq!((set.take(), shown()), (vec![Some(StatementSchedule::Monthly(1))], [false, false, true]));
            choose(choice, 0);
            assert_eq!((set.take(), shown()), (vec![Some(StatementSchedule::EveryDays(1))], [false; 3]));

            row.set_enable_expansion(false);
            assert_eq!(set.take(), [None]);
        });
    }

    #[test]
    fn the_dialog_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let (_, setter) = noting();
                let tan = Some("Your bank asks for a TAN each time.".to_owned());
                let asks = ScheduleRow { note: tan, ..row(true, Some(StatementSchedule::Monthly(31))) };
                let rows = vec![asks, row(false, None)];
                let content = build(rows, &setter).child().unwrap();
                let least = content.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= 360, "text {scale}: {least}");
            }
        });
    }
}
