/* statement_schedule.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching" of electronic statements: what its dialog offers for
// an account (`Choice` with a second value), and what the dialog and the
// Statements tab say about it (how often, when next, paused, or why it isn't
// possible). Where the bank asks for a TAN each time, the dialog says so:
// a synchronization then asks for it. When a fetch is due is
// `kontofux_core::statement_schedule`.

use kontofux_banking_app::statements::{asks_for_tan_each_time, may_have_statements};
use kontofux_core::{AccountLink, Database, Date, Pause, StatementOutcome, StatementSchedule, Weekday};

use crate::dates::format_long_date;
use crate::i18n::{gettext, ngettext};
use crate::payment_form::weekday_name;
use crate::statements_view::Scope;

/// How often, as the dialog offers it; each has its own second value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Daily,
    /// With a number of days, [`FEW_DAYS`].
    EveryFewDays,
    /// With a weekday.
    Weekly,
    /// With a day of the month, [`MONTH_DAYS`].
    Monthly,
}

/// The days "Every Few Days" offers: one is "Daily".
pub const FEW_DAYS: std::ops::RangeInclusive<u8> = 2..=StatementSchedule::MAX_DAYS;
pub const MONTH_DAYS: std::ops::RangeInclusive<u8> = 1..=31;

impl Choice {
    /// In the order the dialog lists them.
    pub const ALL: [Choice; 4] = [Choice::Daily, Choice::EveryFewDays, Choice::Weekly, Choice::Monthly];

    pub fn name(self) -> String {
        match self {
            Choice::Daily => gettext("Daily"),
            Choice::EveryFewDays => gettext("Every Few Days"),
            Choice::Weekly => gettext("Weekly"),
            Choice::Monthly => gettext("Monthly"),
        }
    }
}

/// The weekdays the dialog lists, in the order of [`Weekday::ALL`].
pub fn weekday_names() -> Vec<String> {
    (1..=7).map(weekday_name).collect()
}

/// What the dialog's fields hold: the choice and every second value, so that
/// trying another choice forgets none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleFields {
    pub choice: Choice,
    pub days: u8,
    pub weekday: Weekday,
    pub month_day: u8,
}

impl ScheduleFields {
    /// The fields for `schedule`; without one, what switching it on on
    /// `today` starts with: weekly on that weekday. (Statements appear on
    /// varying days: a fixed day of the month can miss one by a day and then
    /// fetch it a month late.)
    pub fn of(schedule: Option<StatementSchedule>, today: Date) -> Self {
        let preset = ScheduleFields { choice: Choice::Weekly, days: 3, weekday: Weekday::of(today), month_day: 1 };
        match schedule {
            None => preset,
            Some(StatementSchedule::EveryDays(days)) if days < *FEW_DAYS.start() => {
                ScheduleFields { choice: Choice::Daily, ..preset }
            }
            Some(StatementSchedule::EveryDays(days)) => {
                ScheduleFields { choice: Choice::EveryFewDays, days: days.min(*FEW_DAYS.end()), ..preset }
            }
            Some(StatementSchedule::Weekly(weekday)) => ScheduleFields { choice: Choice::Weekly, weekday, ..preset },
            Some(StatementSchedule::Monthly(day)) => {
                let month_day = day.clamp(*MONTH_DAYS.start(), *MONTH_DAYS.end());
                ScheduleFields { choice: Choice::Monthly, month_day, ..preset }
            }
        }
    }

    pub fn schedule(&self) -> StatementSchedule {
        match self.choice {
            Choice::Daily => StatementSchedule::EveryDays(1),
            Choice::EveryFewDays => StatementSchedule::EveryDays(self.days),
            Choice::Weekly => StatementSchedule::Weekly(self.weekday),
            Choice::Monthly => StatementSchedule::Monthly(self.month_day),
        }
    }
}

/// An account in the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRow {
    pub account_id: u64,
    /// Its name, where several groups are shown with its group.
    pub title: String,
    /// What is set, or why nothing can be.
    pub status: String,
    /// What else the user should know, e.g. that the bank asks for a TAN
    /// each time.
    pub note: Option<String>,
    /// Whether it can be switched on.
    pub possible: bool,
    pub schedule: Option<StatementSchedule>,
}

impl ScheduleRow {
    /// The status and the note, one under the other.
    pub fn status_and_note(&self) -> String {
        match &self.note {
            Some(note) => format!("{}\n{note}", self.status),
            None => self.status.clone(),
        }
    }
}

/// The linked accounts of `scope`, for its dialog on `today`.
pub fn schedule_rows(database: &Database, scope: &Scope, today: Date) -> Vec<ScheduleRow> {
    let accounts = scope.accounts.iter();
    accounts
        .filter_map(|account| {
            let link = database.account_link(account.id)?;
            let title = match &account.label {
                Some(label) => label.to_string(),
                None => database.account(account.id)?.name.clone(),
            };
            let possible = may_have_statements(link);
            let schedule = link.statement_fetch.schedule.filter(|_| possible);
            let note =
                (possible && asks_for_tan_each_time(link)).then(|| gettext("Your bank asks for a TAN each time."));
            let status = status_text(link, today);
            Some(ScheduleRow { account_id: account.id, title, status, note, possible, schedule })
        })
        .collect()
}

/// What is set for the account of `link`, e.g. "Every Monday, next from 21
/// December 2026", or why nothing can be.
fn status_text(link: &AccountLink, today: Date) -> String {
    if !may_have_statements(link) {
        return gettext("Your bank offers no electronic statements for this account.");
    }
    let fetch = link.statement_fetch;
    let Some(schedule) = fetch.schedule else {
        return gettext("Only when you fetch them");
    };
    let schedule = schedule_text(schedule);
    let Some(next) = fetch.next_due(today) else {
        // Paused: the only reason a schedule has no next day.
        // Translators: {schedule} is e.g. "Every Monday".
        return gettext("{schedule}, paused: fetching failed on several days. Use “Fetch New” once to go on.")
            .replace("{schedule}", &schedule);
    };
    let failed = fetch.last.is_some_and(|last| last.outcome == StatementOutcome::Failed);
    let pattern = match (failed, next <= today) {
        // Translators: {schedule} is e.g. "Every Monday".
        (_, true) => gettext("{schedule}, next with the next synchronization"),
        // Translators: {schedule} is e.g. "Every Monday", {date} a date.
        (true, false) => gettext("{schedule}, the last time failed, tried again from {date}"),
        // Translators: {schedule} is e.g. "Every Monday", {date} a date.
        (false, false) => gettext("{schedule}, next from {date}"),
    };
    pattern.replace("{schedule}", &schedule).replace("{date}", &format_long_date(next))
}

/// `schedule` in words, e.g. "Every Monday".
fn schedule_text(schedule: StatementSchedule) -> String {
    let fields = ScheduleFields::of(Some(schedule), Date::MIN);
    match fields.choice {
        Choice::Daily => gettext("Every day"),
        Choice::EveryFewDays => {
            ngettext("Every {n} day", "Every {n} days", u32::from(fields.days)).replace("{n}", &fields.days.to_string())
        }
        Choice::Weekly => {
            let number = Weekday::ALL.iter().position(|day| *day == fields.weekday).map_or(1, |index| index as u8 + 1);
            // Translators: {weekday} is e.g. "Monday".
            gettext("Every {weekday}").replace("{weekday}", &weekday_name(number))
        }
        Choice::Monthly => {
            // Translators: {day} is a day of the month, 1 to 31.
            let pattern = match fields.month_day {
                ..=28 => gettext("Monthly on day {day}"),
                _ => gettext("Monthly on day {day} or the last one"),
            };
            pattern.replace("{day}", &fields.month_day.to_string())
        }
    }
}

/// The Statements tab's line on automatic fetching for `scope`; `None`
/// where no account is linked to a bank.
pub fn summary(database: &Database, scope: &Scope, today: Date) -> Option<String> {
    let rows = schedule_rows(database, scope, today);
    if let [row] = &rows[..] {
        // Without anything fetched automatically, the empty list tells what
        // is the matter.
        let pattern = match row.schedule {
            // Translators: {status} is e.g. "Every Monday, next from 21 December 2026".
            Some(_) => gettext("Automatic fetching: {status}"),
            None if row.possible => return Some(gettext("New statements are not fetched automatically.")),
            None => return Some(row.status.clone()),
        };
        // Among several accounts, which one.
        let status = match scope.accounts.len() {
            1 => row.status.clone(),
            _ => format!("{} · {}", row.title, row.status),
        };
        return Some(pattern.replace("{status}", &status));
    }
    if rows.is_empty() {
        return None;
    }
    let on = rows.iter().filter(|row| row.schedule.is_some()).count();
    if on == 0 {
        return Some(gettext("New statements are not fetched automatically."));
    }
    let total = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    // Translators: {n} of {total} accounts; the plural follows {total}.
    let mut text = ngettext(
        "New statements of {n} of {total} account are fetched automatically.",
        "New statements of {n} of {total} accounts are fetched automatically.",
        total,
    )
    .replace("{n}", &on.to_string())
    .replace("{total}", &total.to_string());
    let paused: Vec<&str> = rows
        .iter()
        .filter(|row| {
            row.schedule.is_some()
                && database.account_link(row.account_id).is_some_and(|link| {
                    link.statement_fetch.next_due(today).is_none()
                        && link.statement_fetch.pause() == Some(Pause::KeepsFailing)
                })
        })
        .map(|row| row.title.as_str())
        .collect();
    if !paused.is_empty() {
        // Translators: {accounts} are the names of one or more accounts.
        let sentence =
            gettext("Paused because fetching failed on several days: {accounts}. Use “Fetch New” once to go on.");
        text.push(' ');
        text.push_str(&sentence.replace("{accounts}", &paused.join(", ")));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use kontofux_core::test_support::no_bank_services;
    use kontofux_core::{
        AccountServices, AccountType, Availability, BackendId, BankAccount, ConnectionKind, Currency, FinTsPinTan,
        LinkDecision, Money, StatementAttempt,
    };

    use super::*;
    use crate::accounts::AccountFilter;

    /// A Thursday.
    const TODAY: Date = Date::new(2026, 12, 17).unwrap();
    const MONDAYS: StatementSchedule = StatementSchedule::Weekly(Weekday::Monday);

    /// "Giro" and "Savings" of a bank, in "Bank", and an unlinked "Cash".
    fn database() -> (Database, u64, u64) {
        let mut db = Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
        let mut add =
            |name: &str| db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR));
        let (giro, savings, _) = (add("Giro"), add("Savings"), add("Cash"));
        let remote = |number: &str| BankAccount { backend_ref: Some(number.into()), ..Default::default() };
        let links = [(remote("1"), LinkDecision::Link(giro)), (remote("2"), LinkDecision::Link(savings))];
        db.link_bank_accounts(connection, &links).unwrap();
        (db, giro, savings)
    }

    fn scope(db: &Database, filter: AccountFilter) -> Scope {
        Scope::of(db, filter).unwrap()
    }

    fn status(db: &Database, account: u64) -> String {
        let rows = schedule_rows(db, &scope(db, AccountFilter::Account(account)), TODAY);
        assert_eq!(rows.len(), 1);
        rows[0].status.clone()
    }

    fn last(db: &mut Database, account: u64, day: Date, outcome: StatementOutcome) {
        db.record_statement_attempt(account, StatementAttempt { day, outcome });
    }

    #[test]
    fn switching_it_on_starts_weekly_on_today_s_weekday() {
        let fields = ScheduleFields::of(None, TODAY);
        assert_eq!(fields.schedule(), StatementSchedule::Weekly(Weekday::Thursday));
        assert_eq!((fields.days, fields.month_day), (3, 1), "and offers these for the others");
    }

    #[test]
    fn the_dialog_s_fields_show_and_give_back_every_schedule() {
        let schedules = [
            StatementSchedule::EveryDays(1),
            StatementSchedule::EveryDays(3),
            StatementSchedule::EveryDays(30),
            MONDAYS,
            StatementSchedule::Monthly(1),
            StatementSchedule::Monthly(31),
        ];
        for schedule in schedules {
            assert_eq!(ScheduleFields::of(Some(schedule), TODAY).schedule(), schedule);
        }
        // From a file made by hand.
        for (strange, shown) in [
            (StatementSchedule::EveryDays(0), StatementSchedule::EveryDays(1)),
            (StatementSchedule::EveryDays(200), StatementSchedule::EveryDays(30)),
            (StatementSchedule::Monthly(0), StatementSchedule::Monthly(1)),
            (StatementSchedule::Monthly(99), StatementSchedule::Monthly(31)),
        ] {
            assert_eq!(ScheduleFields::of(Some(strange), TODAY).schedule(), shown);
        }
    }

    #[test]
    fn schedules_are_said_in_words() {
        for (schedule, text) in [
            (StatementSchedule::EveryDays(1), "Every day"),
            (StatementSchedule::EveryDays(3), "Every 3 days"),
            (StatementSchedule::Weekly(Weekday::Sunday), "Every Sunday"),
            (StatementSchedule::Monthly(5), "Monthly on day 5"),
            (StatementSchedule::Monthly(31), "Monthly on day 31 or the last one"),
        ] {
            assert_eq!(schedule_text(schedule), text);
        }
    }

    #[test]
    fn an_account_tells_when_its_statements_are_fetched_next() {
        let (mut db, giro, _) = database();
        assert_eq!(status(&db, giro), "Only when you fetch them");
        db.set_statement_schedule(giro, Some(MONDAYS));
        assert_eq!(status(&db, giro), "Every Monday, next with the next synchronization");
        last(&mut db, giro, TODAY, StatementOutcome::Done);
        assert_eq!(status(&db, giro), "Every Monday, next from 21 December 2026");
        last(&mut db, giro, TODAY, StatementOutcome::Failed);
        assert_eq!(status(&db, giro), "Every Monday, the last time failed, tried again from 18 December 2026");
        for day in [TODAY.add_days(1), TODAY.add_days(2)] {
            last(&mut db, giro, day, StatementOutcome::Failed);
        }
        assert_eq!(
            status(&db, giro),
            "Every Monday, paused: fetching failed on several days. Use “Fetch New” once to go on."
        );
        last(&mut db, giro, TODAY, StatementOutcome::Done);
        last(&mut db, giro, TODAY, StatementOutcome::NeedsTan);
        assert_eq!(status(&db, giro), "Every Monday, next from 18 December 2026", "a TAN skipped");
    }

    #[test]
    fn an_account_tells_why_its_statements_cannot_be_fetched_automatically() {
        let (mut db, giro, _) = database();
        db.set_statement_schedule(giro, Some(MONDAYS));
        let mut with = |statements| {
            let services = AccountServices { statements, ..no_bank_services() };
            db.account_links[0].services = Some(services);
            let row = schedule_rows(&db, &scope(&db, AccountFilter::All), TODAY).remove(0);
            (row.possible, row.schedule.is_some(), row.status)
        };
        let none = "Your bank offers no electronic statements for this account.";
        assert_eq!(with(Availability::NotOffered), (false, false, none.into()));
        assert!(with(Availability::BankDecides).0);
    }

    /// A synchronization asks for the TAN, which may be skipped: the
    /// schedule can be switched on, and the dialog says what to expect.
    #[test]
    fn a_bank_that_asks_for_a_tan_each_time_is_named_but_no_obstacle() {
        let (mut db, giro, _) = database();
        db.set_statement_schedule(giro, Some(MONDAYS));
        let mut with = |statements_tan_required| {
            let statements = Availability::Offered;
            let services = AccountServices { statements, statements_tan_required, ..no_bank_services() };
            db.account_links[0].services = Some(services);
            schedule_rows(&db, &scope(&db, AccountFilter::All), TODAY).remove(0)
        };
        let row = with(true);
        assert!(row.possible && row.schedule == Some(MONDAYS));
        assert_eq!(row.note.as_deref(), Some("Your bank asks for a TAN each time."));
        assert_eq!(
            row.status_and_note(),
            "Every Monday, next with the next synchronization\nYour bank asks for a TAN each time."
        );
        let row = with(false);
        assert_eq!((row.note.as_deref(), row.status_and_note()), (None, row.status.clone()));
    }

    #[test]
    fn the_dialog_has_the_linked_accounts_in_scope() {
        let (db, giro, savings) = database();
        let rows = schedule_rows(&db, &scope(&db, AccountFilter::All), TODAY);
        let titles: Vec<(u64, &str)> = rows.iter().map(|row| (row.account_id, row.title.as_str())).collect();
        assert_eq!(titles, [(giro, "Giro (Bank)"), (savings, "Savings (Bank)")]);
        assert_eq!(schedule_rows(&db, &scope(&db, AccountFilter::Account(giro)), TODAY)[0].title, "Giro");
    }

    #[test]
    fn the_tab_s_line_sums_up_the_accounts_in_scope() {
        let (mut db, giro, savings) = database();
        let cash = db.account_groups[0].accounts[2].id;
        let text = |db: &Database, filter| summary(db, &scope(db, filter), TODAY);
        let off = Some("New statements are not fetched automatically.".to_owned());
        assert_eq!(text(&db, AccountFilter::Account(cash)), None);
        assert_eq!((text(&db, AccountFilter::Account(giro)), text(&db, AccountFilter::All)), (off.clone(), off));

        db.set_statement_schedule(giro, Some(MONDAYS));
        last(&mut db, giro, TODAY, StatementOutcome::Done);
        let of_giro = "Automatic fetching: Every Monday, next from 21 December 2026";
        assert_eq!(text(&db, AccountFilter::Account(giro)).as_deref(), Some(of_giro));
        let of_all = "New statements of 1 of 2 accounts are fetched automatically.";
        assert_eq!(text(&db, AccountFilter::All).as_deref(), Some(of_all));

        last(&mut db, giro, TODAY, StatementOutcome::NeedsTan);
        db.set_statement_schedule(savings, Some(MONDAYS));
        let both = "New statements of 2 of 2 accounts are fetched automatically.";
        assert_eq!(text(&db, AccountFilter::All).as_deref(), Some(both), "a skipped TAN pauses nothing");

        for day in 0..3 {
            last(&mut db, savings, TODAY.add_days(day), StatementOutcome::Failed);
        }
        let failing = " Paused because fetching failed on several days: Savings (Bank). Use “Fetch New” once to go on.";
        assert_eq!(text(&db, AccountFilter::All), Some(format!("{both}{failing}")));
    }
}
