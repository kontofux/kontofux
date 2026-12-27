/* date_row.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The row for a date, the same wherever one is entered: an `AdwEntryRow` to
// type in, a button that opens a calendar, and, below, what is wrong with
// the date or worth knowing about it. How dates are shown and read is
// `kontofux_app::dates`, what a field takes `kontofux_app::date_row`.
//
// Nothing typed is changed while the user types. When the keyboard focus
// leaves the row (or on Enter, or when the form reads it), a date is written
// out in the user's date format, so that it is plain which day was
// understood; a text that is no date stays as it was typed and is marked.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_app::date_row::{DateRules, Entered};
use kontofux_app::dates;
use kontofux_core::Date;

use crate::plain_text;
use crate::widgets::mark_invalid;

/// Turns an entered day into the one the row takes.
type Adjustment = Box<dyn Fn(Date) -> Date>;

/// What is worth knowing about a day.
type Hint = Box<dyn Fn(Date) -> Option<String>>;

pub(crate) struct DateRow {
    pub(crate) row: adw::EntryRow,
    /// Below `row`: what is wrong with the date, or the hint about it.
    note: adw::ActionRow,
    /// Shown while the row is empty: what no date means.
    empty: gtk::Label,
    /// Removes the date, where the row can do without one.
    clear: gtk::Button,
    calendar: gtk::Calendar,
    rules: DateRules,
    entered: Cell<Entered>,
    /// The user changed the date since it was last written out: only then it
    /// is adjusted, never a date the form (or the bank) put there.
    by_user: Cell<bool>,
    /// The row itself is writing its text.
    writing: Cell<bool>,
    adjust: RefCell<Option<Adjustment>>,
    hint: RefCell<Option<Hint>>,
    on_changed: RefCell<Option<Box<dyn Fn()>>>,
    /// The calendar is being set to a day, not used to pick one.
    setting_calendar: Cell<bool>,
}

thread_local! {
    /// Every row there is, for [`restyle_all`].
    static ROWS: RefCell<Vec<Weak<DateRow>>> = const { RefCell::new(Vec::new()) };
}

/// Shows the dates in every row in the date format chosen just now.
pub(crate) fn restyle_all() {
    let rows: Vec<Rc<DateRow>> = ROWS.with_borrow(|rows| rows.iter().filter_map(Weak::upgrade).collect());
    for row in rows {
        // The day read when it was typed: the text read again would be
        // another day in another order.
        if let Entered::Day(day) = row.entered.get() {
            row.write(&dates::format_date(day));
        }
        if crate::widgets::is_marked_invalid(&row.row) {
            row.finish();
        }
    }
}

impl DateRow {
    /// An empty row titled `title` that takes what `rules` say. `empty` says
    /// what no date means, if anything (e.g. "As Soon as Possible"). Add it
    /// with [`Self::add_to`].
    pub(crate) fn new(title: &str, rules: DateRules, empty: &str) -> Rc<Self> {
        Self::around(&plain_text::entry_row(title), rules, empty)
    }

    /// Makes `row`, an entry row of a `.ui` file, one for a date.
    pub(crate) fn around(row: &adw::EntryRow, rules: DateRules, empty: &str) -> Rc<Self> {
        row.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::NO_EMOJI);
        let meaning = gtk::Label::builder()
            .label(empty)
            .use_markup(false)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .visible(!empty.is_empty())
            .css_classes(["dim-label"])
            .build();
        row.add_suffix(&meaning);
        let clear = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Remove Date"))
            .visible(false)
            .css_classes(["flat"])
            .build();
        row.add_suffix(&clear);
        let calendar = gtk::Calendar::new();
        let popover = gtk::Popover::builder().child(&calendar).build();
        let button = gtk::MenuButton::builder()
            .icon_name("x-office-calendar-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Choose Date…"))
            .popover(&popover)
            .css_classes(["flat"])
            .build();
        row.add_suffix(&button);
        let note = plain_text::action_row("", "");
        note.set_visible(false);
        note.set_focusable(false);
        if let Some(list) = row.parent().and_downcast::<gtk::ListBox>() {
            list.insert(&note, row.index() + 1);
        }

        let this = Rc::new(Self {
            row: row.clone(),
            note,
            empty: meaning,
            clear,
            calendar,
            rules,
            entered: Cell::new(Entered::read(&row.text())),
            by_user: Cell::new(false),
            writing: Cell::new(false),
            adjust: RefCell::default(),
            hint: RefCell::default(),
            on_changed: RefCell::default(),
            setting_calendar: Cell::new(false),
        });
        this.connect(&popover);
        this.show_state();
        ROWS.with_borrow_mut(|rows| {
            rows.retain(|row| row.strong_count() > 0);
            rows.push(Rc::downgrade(&this));
        });
        this
    }

    /// The row's handlers, which hold it weakly: whoever made it keeps it.
    fn connect(self: &Rc<Self>, popover: &gtk::Popover) {
        let weak = Rc::downgrade(self);
        self.row.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.text_changed();
            }
        });
        let weak = Rc::downgrade(self);
        self.row.connect_entry_activated(move |_| {
            if let Some(this) = weak.upgrade() {
                this.finish();
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            // Later: GTK warns about a text changed by its own focus change.
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.finish();
                }
            });
        });
        self.row.add_controller(focus);
        let weak = Rc::downgrade(self);
        self.row.connect_visible_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.note.set_visible(this.row.get_visible() && !this.note.subtitle().unwrap_or_default().is_empty());
            }
        });
        let weak = Rc::downgrade(self);
        self.clear.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.set_date(None);
                // The button goes with the date.
                this.row.grab_focus();
            }
        });
        let weak = Rc::downgrade(self);
        popover.connect_show(move |_| {
            if let Some(this) = weak.upgrade() {
                this.set_calendar(this.entered.get().day().unwrap_or_else(dates::today));
            }
        });
        self.connect_calendar(popover);
    }

    /// Takes the day the user picks in the calendar.
    fn connect_calendar(self: &Rc<Self>, popover: &gtk::Popover) {
        let weak = Rc::downgrade(self);
        let take_day = move || {
            if let Some(this) = weak.upgrade().filter(|this| !this.setting_calendar.get()) {
                this.take_calendar_day();
            }
        };
        let popover = popover.downgrade();
        let pick = {
            let take_day = take_day.clone();
            move || {
                take_day();
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
            }
        };
        {
            let (weak, pick) = (Rc::downgrade(self), pick.clone());
            self.calendar.connect_day_selected(move |_| {
                if weak.upgrade().is_some_and(|this| !this.setting_calendar.get()) {
                    pick();
                }
            });
        }
        // Going to another month or year marks a day there, which can't be
        // picked any more: the row takes it at once, and the user goes on
        // looking.
        for signal in ["next-month", "prev-month", "next-year", "prev-year"] {
            let take_day = take_day.clone();
            self.calendar.connect_local(signal, false, move |_| {
                take_day();
                None
            });
        }
        // Picking the day that is marked already (today, while the row is
        // empty) is no change to the calendar, which says nothing then.
        let click = gtk::GestureClick::new();
        {
            let pick = pick.clone();
            click.connect_released(move |click, _, x, y| {
                let clicked = click.widget().and_then(|calendar| calendar.pick(x, y, gtk::PickFlags::DEFAULT));
                if clicked.is_some_and(|clicked| clicked.has_css_class("day-number")) {
                    pick();
                }
            });
        }
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        self.calendar.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |keys, key, _, _| {
            use gtk::gdk::Key;
            let picks = matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter | Key::space | Key::KP_Space);
            let focus = keys.widget().and_then(|calendar| calendar.root()).and_then(|root| root.focus());
            let on_button = focus.is_some_and(|focus| focus.is::<gtk::Button>());
            if picks && !on_button {
                // Once the calendar has marked the day the keyboard is on.
                let pick = pick.clone();
                glib::idle_add_local_once(pick);
            }
            glib::Propagation::Proceed
        });
        self.calendar.add_controller(keys);
    }

    /// Puts the day marked in the calendar into the row, as entered by the
    /// user.
    fn take_calendar_day(&self) {
        if let Some(day) = crate::dates::from_glib(&self.calendar.date()) {
            self.set_date(Some(day));
            self.by_user.set(true);
            self.finish();
        }
    }

    /// Adds the row, with its note below, to `group`.
    pub(crate) fn add_to(&self, group: &adw::PreferencesGroup) {
        group.add(&self.row);
        group.add(&self.note);
    }

    /// The row alone in a group, for a dialog that asks for a day only: its
    /// answer `response` can be given once a day is entered that the row
    /// takes.
    pub(crate) fn ask_in(self: &Rc<Self>, dialog: &adw::AlertDialog, response: &'static str) {
        self.ask_for(dialog, response, true);
    }

    /// [`Self::ask_in`] for a day that may be left out: the row may also be
    /// empty.
    pub(crate) fn ask_optional_in(self: &Rc<Self>, dialog: &adw::AlertDialog, response: &'static str) {
        self.ask_for(dialog, response, false);
    }

    fn ask_for(self: &Rc<Self>, dialog: &adw::AlertDialog, response: &'static str, required: bool) {
        let group = adw::PreferencesGroup::new();
        self.add_to(&group);
        dialog.set_extra_child(Some(&group));
        let (weak, dialog) = (Rc::downgrade(self), dialog.downgrade());
        self.connect_changed(move || {
            if let (Some(this), Some(dialog)) = (weak.upgrade(), dialog.upgrade()) {
                let day = this.rules.check(this.entered.get(), dates::today());
                dialog.set_response_enabled(response, day.is_ok_and(|day| day.is_some() || !required));
            }
        });
    }

    /// Makes every day entered go through `adjust` (e.g. to the next day a
    /// standing order runs on), so that the row only ever gives days it
    /// allows.
    pub(crate) fn set_adjust(&self, adjust: impl Fn(Date) -> Date + 'static) {
        self.adjust.replace(Some(Box::new(adjust)));
    }

    /// Applies the adjustment again to the date already there (its rule
    /// changed).
    pub(crate) fn readjust(&self) {
        if let Some(day) = self.entered.get().day() {
            self.set_date(Some(self.adjusted(day)));
        }
    }

    fn adjusted(&self, day: Date) -> Date {
        self.adjust.borrow().as_ref().map_or(day, |adjust| adjust(day))
    }

    /// Shows below the row what `hint` says about the date in it.
    pub(crate) fn set_hint(&self, hint: impl Fn(Date) -> Option<String> + 'static) {
        self.hint.replace(Some(Box::new(hint)));
        self.show_state();
    }

    /// Calls `f` whenever the text changes, and right away.
    pub(crate) fn connect_changed(&self, f: impl Fn() + 'static) {
        f();
        self.on_changed.replace(Some(Box::new(f)));
    }

    /// Puts `date` into the row, as it is.
    pub(crate) fn set_date(&self, date: Option<Date>) {
        self.write(&date.map(dates::format_date).unwrap_or_default());
        self.by_user.set(false);
    }

    fn write(&self, text: &str) {
        self.writing.set(true);
        self.row.set_text(text);
        self.writing.set(false);
    }

    /// What the row holds, for a form with a check of its own.
    pub(crate) fn entered(&self) -> Entered {
        self.entered.get()
    }

    /// The day in the row, if there is one it takes.
    pub(crate) fn date(&self) -> Option<Date> {
        self.rules.check(self.entered.get(), dates::today()).ok().flatten()
    }

    /// The date for the form's use, `None` if the row is empty. A date it
    /// doesn't take is marked, gets the focus, and the message says what is
    /// wrong: the form must not go on without it.
    pub(crate) fn read(&self) -> Result<Option<Date>, String> {
        self.finish();
        self.or_focus(self.rules.check(self.entered.get(), dates::today()))
    }

    /// [`Self::read`] where a date is needed.
    pub(crate) fn read_required(&self) -> Result<Date, String> {
        self.finish();
        self.or_focus(self.rules.check_required(self.entered.get(), dates::today()))
    }

    fn or_focus<T>(&self, read: Result<T, String>) -> Result<T, String> {
        if read.is_err() {
            mark_invalid(&self.row, true);
            self.row.grab_focus();
        }
        read
    }

    /// The user is done with the row for now: writes out the date that was
    /// understood (and adjusted), or says what is wrong with it.
    fn finish(&self) {
        if let Some(day) = self.entered.get().day() {
            let day = if self.by_user.take() { self.adjusted(day) } else { day };
            let shown = dates::format_date(day);
            if self.row.text() != shown {
                self.write(&shown);
            }
        }
        if let Err(problem) = self.rules.check(self.entered.get(), dates::today()) {
            mark_invalid(&self.row, true);
            self.say(&problem);
            self.note.add_css_class("error");
        }
    }

    fn text_changed(&self) {
        if !self.writing.get() {
            self.by_user.set(true);
        }
        self.entered.set(Entered::read(&self.row.text()));
        mark_invalid(&self.row, false);
        self.show_state();
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f();
        }
    }

    /// Shows what goes with the text in the row, as far as nothing is wrong
    /// with it.
    fn show_state(&self) {
        let entered = self.entered.get();
        let optional = !self.empty.label().is_empty();
        self.empty.set_visible(optional && entered == Entered::Nothing);
        self.clear.set_visible(optional && entered != Entered::Nothing);
        self.note.remove_css_class("error");
        let hint = entered.day().and_then(|day| self.hint.borrow().as_ref().and_then(|hint| hint(day)));
        self.say(&hint.unwrap_or_default());
    }

    /// Shows `note` below the row. Screen readers hear it with the text
    /// field, after the date in words: the text is digits.
    fn say(&self, note: &str) {
        self.note.set_subtitle(note);
        self.note.set_visible(!note.is_empty() && self.row.get_visible());
        let day = match self.entered.get() {
            Entered::Nothing => Some(self.empty.label().to_string()),
            Entered::Day(day) => Some(dates::format_long_date(day)),
            Entered::Unreadable(_) => None,
        };
        let said = [day.as_deref().unwrap_or_default(), &dates::in_words(note)]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(". ");
        if let Some(text) = self.row.delegate().and_downcast::<gtk::Text>() {
            text.update_property(&[gtk::accessible::Property::Description(&said)]);
        }
    }

    /// Shows `day` in the calendar.
    fn set_calendar(&self, day: Date) {
        if let Some(time) = crate::dates::to_glib(day) {
            self.setting_calendar.set(true);
            self.calendar.select_day(&time);
            self.setting_calendar.set(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn row(empty: &str) -> Rc<DateRow> {
        DateRow::new("Execute On", DateRules::new("Execution date"), empty)
    }

    fn note(row: &DateRow) -> Option<String> {
        row.note.get_visible().then(|| row.note.subtitle().unwrap_or_default().to_string())
    }

    #[test]
    fn a_date_is_written_out_only_once_the_user_is_done() {
        crate::display_test::with_gtk(|| {
            let row = row("");
            row.row.set_text("1.5.2026");
            assert_eq!(row.row.text(), "1.5.2026", "not while typing");
            assert_eq!(row.date(), Some(d(2026, 5, 1)));
            row.finish();
            assert_eq!(row.row.text(), dates::format_date(d(2026, 5, 1)));
            assert_eq!(row.read(), Ok(Some(d(2026, 5, 1))));
        });
    }

    /// A transfer with a date that can't be read must not go out as one
    /// without a date.
    #[test]
    fn what_is_no_date_stays_as_typed_and_is_never_taken_for_none() {
        crate::display_test::with_gtk(|| {
            let row = row("As Soon as Possible");
            for text in ["1/5/2026", "tomorrow", "2026-02-30"] {
                row.row.set_text(text);
                assert_eq!(note(&row), None, "not while typing");
                let problem = row.read().unwrap_err();
                assert_eq!(row.row.text(), text);
                assert_eq!(note(&row), Some(problem));
                assert!(crate::widgets::is_marked_invalid(&row.row) && row.date().is_none());
            }
            row.row.set_text("2026-02-28");
            assert!(!crate::widgets::is_marked_invalid(&row.row), "typing on clears it");
            assert_eq!(note(&row), None);
            row.row.set_text(" ");
            assert_eq!(row.read(), Ok(None));
            assert!(row.read_required().unwrap_err().starts_with("Execution date: enter a date like "));
        });
    }

    #[test]
    fn an_empty_row_says_what_that_means_and_a_date_can_be_removed() {
        crate::display_test::with_gtk(|| {
            let row = row("As Soon as Possible");
            assert!(row.empty.get_visible() && !row.clear.get_visible());
            row.set_date(Some(d(2026, 5, 1)));
            assert!(!row.empty.get_visible() && row.clear.get_visible());
            row.clear.emit_clicked();
            assert!(row.empty.get_visible() && !row.clear.get_visible());
            assert_eq!(row.read(), Ok(None));
        });
    }

    /// The dialogs' templates have the rows (a missing part would end the
    /// app when the dialog opens), and they become rows for dates. (Tests have
    /// no resources: the templates are built as plain dialogs.)
    #[test]
    fn the_rows_of_the_dialogs_templates_become_rows_for_dates() {
        crate::display_test::with_gtk(|| {
            for (class, ui, rows) in [
                (
                    "KontofuxTransactionDialog",
                    include_str!("../resources/transaction-dialog.ui"),
                    &["date_row", "value_date_row"][..],
                ),
                ("KontofuxAccountDialog", include_str!("../resources/account-dialog.ui"), &["balance_date_row"]),
            ] {
                let ui = ui
                    .replace(
                        &format!("<template class=\"{class}\" parent=\"AdwDialog\">"),
                        "<object class=\"AdwDialog\">",
                    )
                    .replace("</template>", "</object>");
                let builder = gtk::Builder::from_string(&ui);
                for name in rows {
                    let entry: adw::EntryRow = builder.object(*name).expect(name);
                    let row = DateRow::around(&entry, DateRules::new("Date"), "");
                    assert_eq!(row.note.index(), entry.index() + 1, "{name}");
                }
            }
        });
    }

    #[test]
    fn a_row_already_in_a_group_gets_its_note_right_below() {
        crate::display_test::with_gtk(|| {
            let (group, entry, after) =
                (adw::PreferencesGroup::new(), plain_text::entry_row("Booking Date"), plain_text::entry_row("Comment"));
            group.add(&entry);
            group.add(&after);
            let row = DateRow::around(&entry, DateRules::new("Booking date"), "");
            assert_eq!((entry.index(), row.note.index(), after.index()), (0, 1, 2));
        });
    }

    #[test]
    fn a_hint_shows_with_its_date_and_hides_with_the_row() {
        crate::display_test::with_gtk(|| {
            let row = row("");
            row.set_hint(|date| date.is_weekend().then(|| "Weekend".to_owned()));
            row.set_date(Some(d(2026, 5, 2)));
            assert_eq!(note(&row).as_deref(), Some("Weekend"));
            row.row.set_visible(false);
            assert_eq!(note(&row), None);
            row.row.set_visible(true);
            assert_eq!(note(&row).as_deref(), Some("Weekend"));
            row.set_date(Some(d(2026, 5, 4)));
            assert_eq!(note(&row), None);
        });
    }

    /// The bank's own last execution of a standing order stays as it is
    /// until the user enters another date.
    #[test]
    fn only_a_date_the_user_entered_is_adjusted() {
        crate::display_test::with_gtk(|| {
            let row = row("");
            row.set_adjust(|date| if date.is_weekend() { date.add_days(2) } else { date });
            row.set_date(Some(d(2026, 5, 2)));
            assert_eq!(row.read(), Ok(Some(d(2026, 5, 2))));
            row.row.set_text("9.5.2026");
            assert_eq!(row.read(), Ok(Some(d(2026, 5, 11))));
            assert_eq!(row.read(), Ok(Some(d(2026, 5, 11))), "once");
            row.set_date(Some(d(2026, 5, 2)));
            row.readjust();
            assert_eq!(row.date(), Some(d(2026, 5, 4)), "its rule changed");
        });
    }

    fn arrows(widget: &gtk::Widget) -> Vec<gtk::Button> {
        let button = widget.downcast_ref::<gtk::Button>().cloned();
        let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
        button.into_iter().chain(children.flat_map(|child| arrows(&child))).collect()
    }

    #[test]
    fn the_calendar_fills_the_row() {
        crate::display_test::with_gtk(|| {
            let row = row("");
            row.set_calendar(d(2026, 5, 1));
            assert_eq!(row.read(), Ok(None), "only shown");
            row.calendar.select_day(&crate::dates::to_glib(d(2026, 5, 20)).unwrap());
            assert_eq!(row.read(), Ok(Some(d(2026, 5, 20))));
            // Another month marks a day there: the row must show the same.
            let mut months = Vec::new();
            for arrow in arrows(row.calendar.upcast_ref()) {
                arrow.emit_clicked();
                months.push(row.date());
                assert_eq!(row.date(), crate::dates::from_glib(&row.calendar.date()));
            }
            assert!(months.contains(&Some(d(2026, 6, 20))) || months.contains(&Some(d(2026, 4, 20))), "{months:?}");
        });
    }

    #[test]
    fn a_dialog_asking_for_a_day_goes_on_only_with_one() {
        crate::display_test::with_gtk(|| {
            let today = dates::today();
            let rules = kontofux_app::date_row::first_day_rules();
            let (row, dialog) = (DateRow::new("First Day", rules, ""), adw::AlertDialog::new(Some("Fetch"), None));
            dialog.add_response("fetch", "Fetch");
            row.set_date(Some(today.add_days(-3)));
            row.ask_in(&dialog, "fetch");
            assert!(dialog.is_response_enabled("fetch"));
            for text in ["", "soon", &dates::format_date(today.add_days(2))] {
                row.row.set_text(text);
                assert!(!dialog.is_response_enabled("fetch"), "{text:?}");
            }
            row.row.set_text(&dates::format_date(today.add_days(-1)));
            assert!(dialog.is_response_enabled("fetch"));

            let rules = kontofux_app::date_row::first_day_rules();
            let (row, dialog) = (DateRow::new("First Day", rules, ""), adw::AlertDialog::new(Some("Date"), None));
            dialog.add_response("set", "Set");
            row.ask_optional_in(&dialog, "set");
            assert!(dialog.is_response_enabled("set"), "it may be empty");
            for text in ["soon", &dates::format_date(today.add_days(2))] {
                row.row.set_text(text);
                assert!(!dialog.is_response_enabled("set"), "{text:?}");
            }
        });
    }

    /// The variable that makes a test process the child of the test below,
    /// which changes the date format of the whole process.
    const STYLE_CHILD: &str = "KONTOFUX_DATE_ROW_STYLE_TEST";

    /// Another date format shows the same day in it, never the day the old
    /// text is in the new order; a text that is no date stays.
    #[test]
    fn another_date_format_keeps_the_day_and_what_was_typed() {
        let name = "date_row::tests::another_date_format_keeps_the_day_and_what_was_typed";
        if std::env::var_os(STYLE_CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(STYLE_CHILD, "1")
                .output()
                .expect("the test binary runs");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            assert!(stdout.contains("1 passed"), "the child ran the test: {stdout}");
            return;
        }
        crate::display_test::with_gtk(|| {
            use kontofux_core::DateStyle;
            let choose = |style| {
                dates::set_system_style(Some(style));
                restyle_all();
            };
            choose(DateStyle::DayMonthYearSlashes);
            let (day, half, wrong) = (row(""), row(""), row(""));
            day.row.set_text("03/04/2026");
            half.row.set_text("03/0");
            wrong.row.set_text("28/13/2026");
            wrong.finish();
            assert!(note(&wrong).is_some());

            choose(DateStyle::MonthDayYear);
            assert_eq!(day.row.text(), "04/03/2026");
            assert_eq!(day.date(), Some(d(2026, 4, 3)));
            assert_eq!((half.row.text().as_str(), wrong.row.text().as_str()), ("03/0", "28/13/2026"));
            assert!(crate::widgets::is_marked_invalid(&wrong.row) && !crate::widgets::is_marked_invalid(&half.row));
            choose(DateStyle::YearMonthDay);
            assert_eq!((day.row.text().as_str(), day.date()), ("2026-04-03", Some(d(2026, 4, 3))));
        });
    }
}
