/* application.rs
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

//! The application without a toolkit, driven headlessly through the same
//! public API every shell uses: a fake host with a manual clock, a real
//! database in a temporary directory, the real worker threads.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use kontofux_app::analysis::DEBOUNCE;
use kontofux_app::application::{App, AppObserver, Notice, StartSettings};
use kontofux_app::change::{Change, Changed};
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::password_dialog::{ChangePasswordError, PasswordChanged};
use kontofux_app::saver::SAVE_DELAY;
use kontofux_app::undo::UndoOutcome;
use kontofux_app::unlock_page::UnlockError;
use kontofux_core::{AccountType, AutoLock, Currency, Database, DatabaseError, Money, Settings};

use support::{Fixture, PASSWORD};

const MS: Duration = Duration::from_millis(1);

fn add_account(db: &mut Database, name: &str) -> u64 {
    db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR))
}

fn has_account(db: &Database, name: &str) -> bool {
    db.account_groups.iter().flat_map(|group| &group.accounts).any(|account| account.name == name)
}

/// The database as it is on disk; the application must be locked.
fn reopen(fixture: &Fixture, password: &str) -> Result<Database, DatabaseError> {
    kontofux_core::open_database(&fixture.app.dirs().database_path(), password).map(|unlocked| unlocked.database)
}

#[test]
fn unlocking_starts_the_session_and_its_analysis() {
    let fixture = Fixture::new("unlock");

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into()));

    assert_eq!(unlocked.map(|unlocked| unlocked.interrupted_payments), Ok(0));
    assert!(fixture.app.session().is_some());
    assert_eq!(fixture.recorder.heard(), ["session started"]);
    assert!(fixture.host.timers().contains(&DEBOUNCE), "the analysis is asked for");
    fixture.host.advance(DEBOUNCE);
    fixture.wait_to_hear("analysis published (any)");
    assert!(fixture.app.analysis().is_some());
}

#[test]
fn a_wrong_password_gives_its_typed_error_and_message() {
    let fixture = Fixture::new("wrong-password");

    let unlocked = fixture.host.wait(fixture.app.unlock("not the password".to_owned().into()));

    let error = unlocked.expect_err("refused");
    assert_eq!(error, UnlockError::WrongPassword);
    assert_eq!(error.message().body, "Incorrect password. Please try again.");
    assert!(!error.is_damaged());
    assert!(fixture.app.session().is_none());
    assert!(fixture.recorder.heard().is_empty(), "{:?}", fixture.recorder.heard());
}

#[test]
fn a_damaged_file_names_where_it_is() {
    let fixture = Fixture::new("damaged");
    let path = fixture.app.dirs().database_path();
    std::fs::write(&path, b"not a database").unwrap();

    let error = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into())).expect_err("refused");

    assert!(error.is_damaged());
    assert!(error.message().body.contains(&path.display().to_string()), "{}", error.message().body);
}

#[test]
fn a_change_is_saved_once_it_is_due() {
    let fixture = Fixture::unlocked("save");
    let (host, app) = (&fixture.host, &fixture.app);

    app.mutate(Change::Ledger, |db| add_account(db, "Savings")).expect("unlocked");

    assert!(app.save_busy());
    assert_eq!(host.kept_alive(), 1, "the process waits for the save");
    host.advance(SAVE_DELAY - MS);
    assert!(host.timers().contains(&MS), "the save is due in a moment");
    assert!(!fixture.recorder.has_heard("saved: true"));
    host.advance(MS);
    fixture.wait_to_hear("saved: true");
    assert!(!app.save_busy());
    assert_eq!(host.kept_alive(), 0);
    app.request_lock(LockTrigger::User);
    assert!(fixture.recorder.has_heard("locked: User"), "nothing to wait for");
    assert!(has_account(&reopen(&fixture, PASSWORD).unwrap(), "Savings"));
}

#[test]
fn undo_restores_the_database_from_before_the_change() {
    let fixture = Fixture::unlocked("undo");
    let app = &fixture.app;
    let (_, token) = app
        .mutate_with_undo(Change::Ledger, |db| Ok::<_, ()>(add_account(db, "Savings")))
        .expect("unlocked")
        .expect("added");
    assert_eq!(app.with_database(|db| has_account(db, "Savings")), Some(true));

    assert_eq!(app.undo(token), UndoOutcome::Restored);

    assert_eq!(app.with_database(|db| has_account(db, "Savings")), Some(false));
    assert_eq!(app.undo(token), UndoOutcome::Gone, "once");
    assert_eq!(fixture.recorder.heard(), ["changed Ledger", "changed Ledger"]);
}

#[test]
fn undo_refuses_once_something_else_changed() {
    let fixture = Fixture::unlocked("undo-outdated");
    let app = &fixture.app;
    let (_, token) =
        app.mutate_with_undo(Change::Ledger, |db| Ok::<_, ()>(add_account(db, "Savings"))).unwrap().unwrap();
    app.mutate(Change::Ledger, |db| add_account(db, "Cash")).unwrap();

    assert_eq!(app.undo(token), UndoOutcome::Outdated);

    assert_eq!(app.with_database(|db| has_account(db, "Savings")), Some(true));
}

#[test]
fn a_refused_change_is_neither_announced_nor_saved() {
    let fixture = Fixture::unlocked("refused");

    let result = fixture.app.try_mutate(Change::Ledger, |_| Err::<(), _>("no"));

    assert_eq!(result, Some(Err("no")));
    assert!(fixture.recorder.heard().is_empty());
    assert!(!fixture.app.save_busy());
}

#[test]
fn a_lock_waits_for_the_running_save() {
    let fixture = Fixture::unlocked("lock-save");
    let app = &fixture.app;
    app.mutate(Change::Ledger, |db| add_account(db, "Savings")).unwrap();

    app.request_lock(LockTrigger::User);

    assert!(app.session().is_some(), "the save started at once and runs");
    assert!(!fixture.recorder.has_heard("locked: User"));
    fixture.wait_to_hear("locked: User");
    let heard = fixture.recorder.heard();
    assert_eq!(heard[heard.len() - 2..], ["saved: true", "locked: User"]);
    assert!(app.session().is_none());
    assert!(has_account(&reopen(&fixture, PASSWORD).unwrap(), "Savings"));
}

#[test]
fn a_lock_waits_for_bank_activity_and_says_so_to_a_user_who_asked() {
    let fixture = Fixture::unlocked("lock-bank");
    let app = &fixture.app;
    let hold = app.hold_unlocked();

    app.request_lock(LockTrigger::User);

    assert_eq!(fixture.recorder.heard(), ["notice: LocksAfterBankActivity"]);
    assert_eq!(Notice::LocksAfterBankActivity.message().body, "Kontofux locks once the bank operation has finished");
    drop(hold);
    assert!(app.session().is_some(), "tried once the UI thread is idle");
    fixture.host.run_ready();
    assert!(fixture.recorder.has_heard("locked: User"));
    assert!(app.session().is_none());
}

#[test]
fn inactivity_locks_after_the_configured_time() {
    let settings = Settings { auto_lock: AutoLock::After5Minutes, ..Settings::default() };
    let fixture = Fixture::without_database("inactivity", settings);
    drop(kontofux_core::create_database(&fixture.app.dirs().database_path(), PASSWORD, None).unwrap());
    fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into())).unwrap();
    let minute = Duration::from_secs(60);

    fixture.host.advance(4 * minute);
    fixture.app.note_activity();
    fixture.host.advance(4 * minute);
    assert!(!fixture.recorder.has_heard("locked: Inactivity"), "activity postponed it");
    fixture.host.advance(minute + Duration::from_secs(15));

    assert!(fixture.recorder.has_heard("locked: Inactivity"));
    assert!(fixture.app.session().is_none());
    assert!(fixture.host.timers().is_empty(), "no check while locked: {:?}", fixture.host.timers());
}

#[test]
fn the_end_of_the_desktop_session_waits_while_a_save_runs() {
    let fixture = Fixture::unlocked("session-end");
    let app = &fixture.app;
    app.mutate(Change::Ledger, |db| add_account(db, "Savings")).unwrap();

    app.session_ending();

    assert_eq!(fixture.host.inhibitors(), ["Saving your latest changes"]);
    fixture.wait_to_hear("saved: true");
    assert!(fixture.host.inhibitors().is_empty(), "released once saved");
}

#[test]
fn the_end_of_the_desktop_session_waits_for_an_order_and_the_save_of_its_outcome() {
    let fixture = Fixture::unlocked("order");
    let app = &fixture.app;
    let order = app.hold_session_for_order();
    assert_eq!(fixture.host.inhibitors(), ["An order is being sent to your bank"]);
    app.mutate(Change::Hidden, |db| add_account(db, "Outcome")).unwrap();

    drop(order);

    assert_eq!(fixture.host.inhibitors().len(), 1, "until the outcome is saved, at once");
    assert!(!fixture.host.timers().contains(&SAVE_DELAY));
    fixture.wait_to_hear("saved: true");
    assert!(fixture.host.inhibitors().is_empty());
}

/// Writes down what the application says while a change is announced.
struct Inspector {
    app: App,
    host: Rc<support::FakeHost>,
    seen: RefCell<Vec<String>>,
}

impl AppObserver for Inspector {
    fn database_changed(&self, change: Changed) {
        // Reading the application from inside: no borrow is held.
        let has_savings = self.app.with_database(|db| has_account(db, "Savings"));
        let timers = self.host.timers();
        self.seen.borrow_mut().push(format!(
            "{:?}: save due {}, analysis asked {}, savings {has_savings:?}",
            change.kind,
            timers.contains(&SAVE_DELAY),
            timers.contains(&DEBOUNCE),
        ));
    }
}

#[test]
fn observers_hear_of_a_change_after_the_saver_and_the_analysis_and_may_read_the_app() {
    let fixture = Fixture::unlocked("order-of-observers");
    fixture.host.advance(DEBOUNCE);
    fixture.wait_to_hear("analysis published (any)");
    fixture.recorder.forget();
    let inspector =
        Rc::new(Inspector { app: fixture.app.clone(), host: fixture.host.clone(), seen: RefCell::default() });
    let observer: Rc<dyn AppObserver> = inspector.clone();
    let token = fixture.app.add_observer(&observer);

    fixture.app.mutate(Change::Ledger, |db| add_account(db, "Savings")).unwrap();

    assert_eq!(*inspector.seen.borrow(), ["Ledger: save due true, analysis asked true, savings Some(true)"]);
    assert_eq!(fixture.recorder.heard(), ["changed Ledger"], "registered first, told first");
    fixture.app.remove_observer(token);
}

/// Removes another observer while it hears of a change.
struct Remover {
    app: App,
    victim: RefCell<Option<kontofux_app::application::ObserverToken>>,
}

impl AppObserver for Remover {
    fn database_changed(&self, _: Changed) {
        if let Some(victim) = self.victim.take() {
            self.app.remove_observer(victim);
        }
    }
}

#[test]
fn a_removed_observer_hears_nothing_more_even_during_a_notification() {
    let fixture = Fixture::unlocked("remove-observer");
    let app = &fixture.app;
    app.remove_observer(fixture.token);
    let remover = Rc::new(Remover { app: app.clone(), victim: RefCell::default() });
    let remover_observer: Rc<dyn AppObserver> = remover.clone();
    let remover_token = app.add_observer(&remover_observer);
    let recorder_observer: Rc<dyn AppObserver> = fixture.recorder.clone();
    let recorder_token = app.add_observer(&recorder_observer);
    remover.victim.replace(Some(recorder_token));

    app.mutate(Change::Ledger, |db| add_account(db, "Savings")).unwrap();

    assert!(fixture.recorder.heard().is_empty(), "removed before its turn");
    app.remove_observer(remover_token);
    let dropped = support::Recorder::new();
    let dropped_observer: Rc<dyn AppObserver> = dropped.clone();
    app.add_observer(&dropped_observer);
    drop(dropped_observer);
    let heard = Rc::downgrade(&dropped);
    drop(dropped);
    app.mutate(Change::Ledger, |db| add_account(db, "Cash")).unwrap();
    assert!(heard.upgrade().is_none(), "the application doesn't keep an observer alive");
}

#[test]
fn changing_the_password_saves_the_database_with_the_new_one() {
    let fixture = Fixture::unlocked("password");
    let (host, app) = (&fixture.host, &fixture.app);
    let new = "a new and longer passphrase";

    let wrong = host.wait(app.change_password("not it".to_owned().into(), new.to_owned().into()));
    assert_eq!(wrong, Err(ChangePasswordError::WrongPassword));
    assert_eq!(wrong.unwrap_err().message().unwrap().body, "The current password is not correct.");

    let changed = host.wait(app.change_password(PASSWORD.to_owned().into(), new.to_owned().into()));

    assert_eq!(changed, Ok(PasswordChanged::Saved));
    app.request_lock(LockTrigger::User);
    assert!(app.session().is_none());
    assert!(reopen(&fixture, new).is_ok());
    assert!(matches!(reopen(&fixture, PASSWORD), Err(DatabaseError::WrongPassword)));
}

#[test]
fn a_new_database_starts_its_session_with_demo_data_in_dev_mode() {
    let fixture = Fixture::without_database("create", Settings::default());

    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into()));

    assert!(created.is_ok(), "{created:?}");
    assert_eq!(fixture.recorder.heard()[0], "session started");
    assert_eq!(fixture.app.with_database(|db| !db.account_groups.is_empty()), Some(true), "demo data");
    assert!(fixture.app.dirs().database_path().exists());
}

#[test]
fn changed_settings_are_saved_in_the_background() {
    let fixture = Fixture::without_database("settings", Settings::default());
    let settings = Settings { auto_lock: AutoLock::Never, ..Settings::default() };
    assert_ne!(settings, Settings::default());

    fixture.app.update_settings(settings);

    assert_eq!(fixture.app.settings(), settings);
    assert_eq!(fixture.recorder.heard(), ["settings changed"]);
    assert_eq!(fixture.host.kept_alive(), 1);
    fixture.host.run_until(|| fixture.host.kept_alive() == 0);
    let path = fixture.app.dirs().settings_path();
    assert_eq!(StartSettings::load(&path), StartSettings { settings, writable: true });
}
