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
use kontofux_app::application::{App, AppObserver, Notice, StartSettings, Unlocked};
use kontofux_app::backups::RestoreError;
use kontofux_app::change::{Change, Changed};
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::password_dialog::{ChangePasswordError, PasswordChanged};
use kontofux_app::saver::SAVE_DELAY;
use kontofux_app::undo::UndoOutcome;
use kontofux_app::unlock_page::{Converted, CreateError, FirstPage, StartOverError, UnlockError, UnlockStage};
use kontofux_banking::HeldListing;
use kontofux_core::{
    AccountType, AutoLock, BookingStatus, Currency, Database, DatabaseError, DebitDetails, HeldPayment, Leftovers,
    Money, PaymentDraft, PaymentOrder, PaymentOrderKind, PaymentOrderState, PaymentRules, ReturnReason,
    ReturnableDebit, Settings, Timestamp, Transaction,
};

use support::{Fixture, PASSWORD};

const MS: Duration = Duration::from_millis(1);

fn add_account(db: &mut Database, name: &str) -> u64 {
    db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR))
}

fn has_account(db: &Database, name: &str) -> bool {
    db.account_groups.iter().flat_map(|group| &group.accounts).any(|account| account.name == name)
}

/// What a session start says when it found `interrupted` payments and
/// nothing else.
fn plain_start(interrupted: usize) -> Unlocked {
    Unlocked { interrupted_payments: interrupted, restored: None, converted: None }
}

/// The database as it is on disk; the application must be locked.
fn reopen(fixture: &Fixture, password: &str) -> Result<Database, DatabaseError> {
    kontofux_core::open_database(&fixture.app.dirs().database_path(), password).map(|unlocked| unlocked.database)
}

#[test]
fn unlocking_starts_the_session_and_its_analysis() {
    let fixture = Fixture::new("unlock");

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));

    assert_eq!(unlocked, Ok(Some(plain_start(0))));
    assert!(fixture.app.session().is_some());
    assert_eq!(fixture.recorder.heard(), ["session started: 0 interrupted"]);
    assert!(fixture.host.timers().contains(&DEBOUNCE), "the analysis is asked for");
    fixture.host.advance(DEBOUNCE);
    fixture.wait_to_hear("analysis published (any)");
    assert!(fixture.app.analysis().is_some());
}

/// Stores a payment order in the locked database as the app leaves one
/// it stopped sending; its id.
fn leave_a_payment_sending(fixture: &Fixture) -> u64 {
    let path = fixture.app.dirs().database_path();
    let mut unlocked = kontofux_core::open_database(&path, PASSWORD).expect("the test database");
    let db = &mut unlocked.database;
    let draft = PaymentDraft {
        account_id: add_account(db, "Checking"),
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(12_345, Currency::EUR),
        purpose: "Rechnung 4711".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: kontofux_app::dates::today(), instant_transfers: false, dated_transfers: false };
    let now = Timestamp::now();
    let order = PaymentOrder::validate_draft(&draft, rules, kontofux_core::generate_end_to_end_reference, now)
        .expect("a valid order");
    let id = db.add_payment_order(order, now).expect("stored, sending");
    kontofux_core::save_database(&unlocked.file, &unlocked.key, &unlocked.database).expect("saved");
    id
}

fn payment_state(db: &Database, id: u64) -> PaymentOrderState {
    db.payment_order(id).expect("the order").state().clone()
}

#[test]
fn payments_interrupted_last_time_are_told_with_the_start_of_the_session() {
    let fixture = Fixture::new("interrupted");
    let order = leave_a_payment_sending(&fixture);

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));

    assert_eq!(unlocked, Ok(Some(plain_start(1))));
    assert_eq!(fixture.recorder.heard(), ["session started: 1 interrupted"], "the session's first news");
    assert_eq!(fixture.app.with_database(|db| payment_state(db, order)), Some(PaymentOrderState::Unknown));
    assert!(fixture.app.save_busy(), "the outcome's change is saved");
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    assert_eq!(payment_state(&reopen(&fixture, PASSWORD).unwrap(), order), PaymentOrderState::Unknown);
}

/// The bank's list settles a return of unknown outcome, but not one that
/// lacks debits; a list that says nothing new saves nothing.
#[test]
fn a_fetched_list_of_debits_settles_a_return_only_if_it_is_whole() {
    let fixture = Fixture::unlocked("returned-debit");
    let app = &fixture.app;
    let today = kontofux_app::dates::today();
    let debit = ReturnableDebit {
        payment: HeldPayment {
            payee_name: "Stadtwerke".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(7_800, Currency::EUR),
            purpose: String::new(),
            end_to_end_reference: None,
        },
        details: DebitDetails {
            booked_on: today.add_days(-3),
            booked_time: None,
            bank_id: Some("1".into()),
            transaction_code: None,
            mandate_reference: Some("MANDAT".into()),
            creditor_id: None,
            value_date: None,
        },
        returned: false,
        returned_on: None,
    };
    let (account, order) = app
        .mutate(Change::Hidden, |db| {
            let account = add_account(db, "Checking");
            let now = Timestamp::now();
            let order = PaymentOrder::for_returned_debit(account, &debit, ReturnReason::Disputed, None, now).unwrap();
            let id = db.add_payment_order(order, now).unwrap();
            db.record_payment_in_doubt(id, now).unwrap();
            (account, id)
        })
        .unwrap();
    let state = || app.with_database(|db| payment_state(db, order)).unwrap();
    assert_eq!(state(), PaymentOrderState::Unknown);
    fixture.host.advance(SAVE_DELAY);
    fixture.host.run_until(|| !app.save_busy());

    let returned = ReturnableDebit { returned: true, ..debit.clone() };
    for (orders, cut_short, left_out) in
        [(vec![debit], false, 0), (vec![returned.clone()], true, 0), (vec![returned.clone()], false, 1)]
    {
        app.note_listed_debits(account, &HeldListing { orders, cut_short, left_out });
        assert_eq!(state(), PaymentOrderState::Unknown, "{cut_short} {left_out}");
        assert!(!app.save_busy(), "nothing to save");
    }
    app.note_listed_debits(account, &HeldListing::all(vec![returned]));
    assert_eq!(state(), PaymentOrderState::Accepted);
    assert!(app.save_busy());
}

#[test]
fn an_unlock_nobody_wants_any_more_leaves_the_database_untouched_and_locked() {
    let fixture = Fixture::new("unwanted");
    let order = leave_a_payment_sending(&fixture);

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || false, |_| {}));

    assert_eq!(unlocked, Ok(None));
    assert!(fixture.app.session().is_none());
    assert!(fixture.recorder.heard().is_empty(), "{:?}", fixture.recorder.heard());
    assert!(fixture.host.timers().is_empty(), "no session's timers: {:?}", fixture.host.timers());
    assert_eq!(payment_state(&reopen(&fixture, PASSWORD).unwrap(), order), PaymentOrderState::Sending);
    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));
    assert_eq!(unlocked, Ok(Some(plain_start(1))), "the next unlock tells");
}

#[test]
fn a_created_database_nobody_wants_any_more_stays_locked() {
    let fixture = Fixture::without_database("create-unwanted", Settings::default());

    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), || false));

    assert_eq!(created, Ok(None));
    assert!(fixture.app.session().is_none());
    assert!(fixture.recorder.heard().is_empty(), "{:?}", fixture.recorder.heard());
    assert!(reopen(&fixture, PASSWORD).is_ok(), "created, and its file lock released");
}

/// Leaves what an earlier database leaves next to its file: the backup
/// and an old document nothing refers to.
fn leave_an_earlier_database(fixture: &Fixture) -> std::path::PathBuf {
    let data = fixture.app.dirs().app_data_dir();
    std::fs::create_dir_all(data).unwrap();
    std::fs::write(data.join("database.kfxdb.bak"), b"the backup").unwrap();
    leave_an_old_document(data)
}

/// Leaves a month-old document nothing refers to in `data`'s
/// `attachments/`; its file.
fn leave_an_old_document(data: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(data.join("attachments")).unwrap();
    let blob = data.join("attachments").join(format!("{}.kfxblob", "ab".repeat(16)));
    std::fs::write(&blob, b"a document").unwrap();
    let month_ago = std::time::SystemTime::now() - Duration::from_secs(30 * 86_400);
    std::fs::File::options().write(true).open(&blob).unwrap().set_modified(month_ago).unwrap();
    blob
}

#[test]
fn the_first_page_is_setup_only_when_nothing_was_left() {
    let fixture = Fixture::without_database("first-page", Settings::default());
    assert_eq!(fixture.host.wait(fixture.app.first_page()), FirstPage::Setup);

    leave_an_earlier_database(&fixture);

    assert_eq!(
        fixture.host.wait(fixture.app.first_page()),
        FirstPage::Recover(Leftovers { backup: true, attachments: 1, ..Leftovers::default() })
    );
    assert_eq!(fixture.host.wait(Fixture::new("first-page-login").app.first_page()), FirstPage::Login);
}

/// Every file below `dir` with its content, in order.
fn files_below(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// See `data_guard`: a build whose database format isn't released.
#[test]
fn an_unfinished_version_touches_no_database() {
    let fixture = Fixture::unlocked("unfinished");
    let app = &fixture.app;
    assert_eq!(fixture.host.wait(app.back_up_now()), Ok(()));
    let path = app.dirs().database_path();
    let backup = kontofux_core::list_backups(&path, None).unwrap().remove(0);
    let check = |password: Option<&str>| {
        fixture.host.wait(app.check_backup(
            backup.id.clone(),
            std::time::SystemTime::now(),
            password.map(|password| password.to_owned().into()),
        ))
    };
    let checked = check(Some(PASSWORD)).expect("a restorable backup");
    app.request_lock(LockTrigger::User);
    fixture.host.run_until(|| app.with_database(|_| ()).is_none());
    let before = files_below(app.dirs().app_data_dir());

    app.refuse_data_for_tests();

    let unlocked = fixture.host.wait(app.unlock(PASSWORD.to_owned().into(), || true, |stage| panic!("{stage:?}")));
    assert_eq!(unlocked, Err(UnlockError::UnfinishedVersion));
    assert_eq!(check(Some(PASSWORD)).unwrap_err(), RestoreError::UnfinishedVersion);
    assert_eq!(fixture.host.wait(app.restore_backup(checked, || true)), Err(RestoreError::UnfinishedVersion));
    assert_eq!(fixture.host.wait(app.delete_backup(backup.id.clone())), Err(()));
    assert!(before == files_below(app.dirs().app_data_dir()), "nothing was written");
}

#[test]
fn an_unfinished_version_makes_no_database_and_moves_none_aside() {
    let empty = Fixture::without_database("unfinished-create", Settings::default());
    empty.app.refuse_data_for_tests();
    let created = empty.host.wait(empty.app.create(PASSWORD.to_owned().into(), || true));
    assert_eq!(created, Err(CreateError::UnfinishedVersion));
    assert!(!empty.app.dirs().app_data_dir().exists());

    let left = Fixture::without_database("unfinished-start-over", Settings::default());
    let blob = leave_an_earlier_database(&left);
    left.app.refuse_data_for_tests();
    let moved = left.host.wait(left.app.start_over(left.app.plan_start_over()));
    assert_eq!(moved, Err(StartOverError::UnfinishedVersion));
    assert!(blob.exists());
}

#[test]
fn starting_over_sets_the_leftovers_aside_and_then_a_database_can_be_created() {
    let fixture = Fixture::without_database("start-over", Settings::default());
    let blob = leave_an_earlier_database(&fixture);
    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), || true));
    assert_eq!(created, Err(CreateError::LeftoversFound), "never next to the backups");
    let plan = fixture.app.plan_start_over();

    assert_eq!(fixture.host.wait(fixture.app.start_over(plan)), Ok(()));

    let folder = fixture.app.dirs().app_data_dir().join(plan.folder_name());
    assert_eq!(std::fs::read(folder.join("database.kfxdb.bak")).unwrap(), b"the backup");
    assert!(folder.join("attachments").join(blob.file_name().unwrap()).exists());
    assert_eq!(fixture.host.wait(fixture.app.first_page()), FirstPage::Setup);
    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), || true));
    assert!(matches!(created, Ok(Some(_))), "{created:?}");
}

/// A database created in dev mode (as every test runs) gets the installed
/// demo plugins approved, "Allow Plugins" on and the demo card's
/// connection (`plugins::dev_seed`), read from the plugin directories on a
/// worker.
#[test]
fn a_dev_database_is_created_with_the_installed_demo_plugins() {
    use sha2::Digest;
    let fixture = Fixture::without_database("create-dev-plugins", Settings::default());
    let plugins = fixture.app.dirs().user_plugins_dir();
    std::fs::create_dir_all(&plugins).unwrap();
    let code = b"\0asm not run here";
    let hash: String = sha2::Sha256::digest(code).iter().map(|b| format!("{b:02x}")).collect();
    let manifest = include_str!("../../../plugins/demo-website/manifest.toml")
        .replace("0000000000000000000000000000000000000000000000000000000000000000", &hash);
    let bundle = kontofux_app::plugins::bundle::bundle_bytes(None, manifest.as_bytes(), None, code).unwrap();
    std::fs::write(plugins.join("demo-website.kfxplugin"), bundle).unwrap();

    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), || true));

    assert!(matches!(created, Ok(Some(_))), "{created:?}");
    let session = fixture.app.session();
    let database = &session.as_ref().unwrap().database;
    assert!(database.plugins().allowed());
    let demo = kontofux_core::plugin::PluginId::new("demo-website").unwrap();
    assert!(database.plugins().approval(&demo).is_some_and(|approval| approval.enabled));
    let connection = database.bank_connections.iter().find(|c| c.name == "Demo Card (plugin)");
    assert!(connection.is_some_and(|c| c.kind.plugin().is_some_and(|login| login.plugin == demo)));
}

/// Documents that appear next to a database while it is created (a
/// file-sync tool restoring the folder) belong to an earlier one: the
/// created database's session must not collect them.
#[test]
fn a_created_database_collects_no_documents_it_never_had() {
    let fixture = Fixture::without_database("create-no-gc", Settings::default());
    let data = fixture.app.dirs().app_data_dir().to_path_buf();
    let blob = data.join("attachments").join(format!("{}.kfxblob", "ab".repeat(16)));

    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), move || {
        leave_an_old_document(&data);
        true
    }));

    assert!(matches!(created, Ok(Some(_))), "{created:?}");
    // A collection would be a task waiting for its worker.
    fixture.host.run_until(|| fixture.host.tasks() == 0);
    assert!(blob.exists(), "the earlier database's document stays");
}

/// Writes an unreferenced blob last modified `days_ago`; its file.
fn leave_a_blob(fixture: &Fixture, id: u8, days_ago: u64) -> std::path::PathBuf {
    let dir = fixture.app.dirs().app_data_dir().join("attachments");
    std::fs::create_dir_all(&dir).unwrap();
    let blob = dir.join(format!("{}.kfxblob", format!("{id:02x}").repeat(16)));
    std::fs::write(&blob, b"a document").unwrap();
    let modified = std::time::SystemTime::now() - Duration::from_secs(days_ago * 86_400);
    std::fs::File::options().write(true).open(&blob).unwrap().set_modified(modified).unwrap();
    blob
}

/// Leaves a backup in `backups/` whose content is `days_ago` old.
fn leave_a_backup(fixture: &Fixture, days_ago: u64) {
    let dir = fixture.app.dirs().app_data_dir().join("backups");
    std::fs::create_dir_all(&dir).unwrap();
    let backup = dir.join("2026-11-01T000000Z-manual.kfxdb");
    std::fs::write(&backup, b"an old backup").unwrap();
    let modified = std::time::SystemTime::now() - Duration::from_secs(days_ago * 86_400);
    std::fs::File::options().write(true).open(&backup).unwrap().set_modified(modified).unwrap();
}

/// The marker a Kontofux from 0.0.6 on keeps in `attachments/`: every
/// document there that the database dropped is dated by when it did.
fn mark_documents_dated(fixture: &Fixture) {
    std::fs::write(fixture.app.dirs().app_data_dir().join("attachments").join(".dated"), b"").unwrap();
}

#[test]
fn unlocking_collects_only_documents_no_backup_may_need() {
    let fixture = Fixture::new("gc-backups");
    leave_a_backup(&fixture, 45);
    let before_backup = leave_a_blob(&fixture, 1, 60);
    let after_backup = leave_a_blob(&fixture, 2, 30);
    mark_documents_dated(&fixture);

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));

    assert!(matches!(unlocked, Ok(Some(_))), "{unlocked:?}");
    fixture.host.run_until(|| fixture.host.tasks() == 0 && !before_backup.exists());
    assert!(after_backup.exists(), "retired after the oldest backup: it may need it");
}

/// Kontofux before 0.0.6 left a document it dropped with the time it was
/// written: a backup from before the upgrade may still need it, so the
/// first unlock dates it instead of collecting it.
#[test]
fn the_first_unlock_after_the_upgrade_keeps_documents_the_backups_may_need() {
    let fixture = Fixture::new("gc-upgrade");
    leave_a_backup(&fixture, 10);
    let dropped_before_the_upgrade = leave_a_blob(&fixture, 1, 60);
    let marker = fixture.app.dirs().app_data_dir().join("attachments").join(".dated");

    let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));

    assert!(matches!(unlocked, Ok(Some(_))), "{unlocked:?}");
    fixture.host.run_until(|| fixture.host.tasks() == 0 && marker.exists());
    assert!(dropped_before_the_upgrade.exists());
}

#[test]
fn a_wrong_password_gives_its_typed_error_and_message() {
    let fixture = Fixture::new("wrong-password");

    let unlocked = fixture.host.wait(fixture.app.unlock("not the password".to_owned().into(), || true, |_| {}));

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

    let error =
        fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {})).expect_err("refused");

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
fn a_change_refused_after_it_changed_the_database_leaves_it_as_it_was() {
    let fixture = Fixture::unlocked("refused-partial");
    let app = &fixture.app;
    let (_, token) =
        app.mutate_with_undo(Change::Ledger, |db| Ok::<_, ()>(add_account(db, "Savings"))).unwrap().unwrap();
    fixture.recorder.forget();
    let before = app.database().expect("unlocked");

    let refused = app.try_mutate(Change::Ledger, |db| {
        add_account(db, "Half done");
        Err::<(), _>("refused")
    });
    let refused_with_undo = app.mutate_with_undo(Change::Ledger, |db| {
        add_account(db, "Half done too");
        Err::<(), _>("refused")
    });

    assert_eq!((refused, refused_with_undo.map(|r| r.map(|_| ()))), (Some(Err("refused")), Some(Err("refused"))));
    assert_eq!(app.database().as_deref(), Some(&*before), "nothing of the refused changes");
    assert!(fixture.recorder.heard().is_empty(), "{:?}", fixture.recorder.heard());
    assert_eq!(app.undo(token), UndoOutcome::Restored, "the change before is still the newest");
    fixture.host.advance(SAVE_DELAY);
    fixture.wait_to_hear("saved: true");
    app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let saved = reopen(&fixture, PASSWORD).unwrap();
    assert!(
        !has_account(&saved, "Half done") && !has_account(&saved, "Half done too") && !has_account(&saved, "Savings")
    );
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
    fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {})).unwrap();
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

    // The file from before the change: before the password change, as the
    // day's automatic backup, and as `.bak`.
    assert_eq!(changed, Ok(PasswordChanged::Saved { with_earlier_password: 3 }));
    app.request_lock(LockTrigger::User);
    assert!(app.session().is_none());
    assert!(reopen(&fixture, new).is_ok());
    assert!(matches!(reopen(&fixture, PASSWORD), Err(DatabaseError::WrongPassword)));
}

#[test]
fn a_new_database_starts_its_session_with_demo_data_in_dev_mode() {
    let fixture = Fixture::without_database("create", Settings::default());

    let created = fixture.host.wait(fixture.app.create(PASSWORD.to_owned().into(), || true));

    assert_eq!(created, Ok(Some(plain_start(0))));
    assert_eq!(fixture.recorder.heard()[0], "session started: 0 interrupted");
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

/// Tries to change the database while it locks.
struct Meddler {
    app: App,
    changed: RefCell<Option<Option<u64>>>,
}

impl AppObserver for Meddler {
    fn locked(&self, _: LockTrigger) {
        self.changed.replace(Some(self.app.mutate(Change::Ledger, |db| add_account(db, "Late"))));
    }
}

#[test]
fn a_change_while_the_database_locks_is_refused() {
    let fixture = Fixture::unlocked("change-while-locking");
    let meddler = Rc::new(Meddler { app: fixture.app.clone(), changed: RefCell::default() });
    let observer: Rc<dyn AppObserver> = meddler.clone();
    let token = fixture.app.add_observer(&observer);

    fixture.app.request_lock(LockTrigger::User);

    assert_eq!(*meddler.changed.borrow(), Some(None), "refused like a change while locked");
    assert!(fixture.app.session().is_none());
    assert!(!fixture.app.save_busy() && fixture.app.save_failure().is_none());
    assert!(fixture.host.timers().is_empty(), "nothing due: {:?}", fixture.host.timers());
    assert_eq!(fixture.app.mutate(Change::Ledger, |db| add_account(db, "Later")), None, "locked");
    fixture.app.remove_observer(token);
}

/// A database written by an older Kontofux is converted while unlocking:
/// the password page hears so before the key derivation, the session says
/// once where the old file is, and the new format is saved at once.
#[test]
fn a_database_of_an_older_format_is_converted_and_told_once() {
    let fixture = Fixture::without_database("converted", Settings::default());
    let path = fixture.app.dirs().database_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let v1 =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../kontofux-core/tests/fixtures/db-v1-sample.kfxdb");
    std::fs::copy(v1, &path).unwrap();
    let stages = Rc::new(RefCell::new(Vec::new()));
    let heard = Rc::clone(&stages);

    let unlocked = fixture.host.wait(fixture.app.unlock(
        "kontofux-fixture-password".to_owned().into(),
        || true,
        move |stage| heard.borrow_mut().push(stage),
    ));

    assert_eq!(*stages.borrow(), [UnlockStage::Converting]);
    let converted = unlocked.unwrap().unwrap().converted;
    assert_eq!(converted, Some(Converted { from_schema: 1, original: "database.kfxdb.v1.bak".into() }));
    // At once: the manual clock never moves, so a save that waited for the
    // usual delay would never start. (Whether it still runs when the
    // unlock ends depends on the worker's speed.)
    fixture.wait_to_hear("saved: true");
    assert_eq!(kontofux_core::peek_schema_version(&path).unwrap(), Some(kontofux_core::CURRENT_SCHEMA_VERSION));
    assert!(path.with_file_name("database.kfxdb.v1.bak").is_file());

    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let stages = Rc::new(RefCell::new(Vec::new()));
    let heard = Rc::clone(&stages);
    let again = fixture.host.wait(fixture.app.unlock(
        "kontofux-fixture-password".to_owned().into(),
        || true,
        move |stage| heard.borrow_mut().push(stage),
    ));
    assert_eq!(again.unwrap().unwrap().converted, None, "told once");
    assert_eq!(*stages.borrow(), [UnlockStage::Unlocking]);
}

/// The answer to whether a payment belongs to a recurring one is kept, can be
/// undone, and counts once, also if it is given again before the new analysis.
#[test]
fn an_answer_about_a_suggested_payment_is_kept_once_and_can_be_undone() {
    let fixture = Fixture::unlocked("suggestion");
    let app = &fixture.app;
    fixture.host.advance(DEBOUNCE);
    fixture.wait_to_hear("analysis published (any)");
    let today = app.analysis().unwrap().today();
    let suggested = app.mutate(Change::Ledger, |db| {
        let account = add_account(db, "Giro");
        let mut pay = |iban: &str, minor, days: i64| {
            let rent = Transaction {
                counterparty: "Hausverwaltung".into(),
                counterparty_iban: Some(iban.into()),
                amount: Money::from_minor(minor, Currency::EUR),
                booking_date: today.add_days(days),
                status: BookingStatus::Booked,
                ..Transaction::default()
            };
            db.add_transaction(account, rent).unwrap()
        };
        for month in 0..6 {
            pay("DE89370400440532013000", -50_000, -40 - 30 * month);
        }
        pay("DE02500105170137075030", -65_000, -9)
    });
    let suggested = suggested.unwrap();
    let is_asked = || app.analysis().is_some_and(|analysis| analysis.suggested_for(suggested).is_some());
    fixture.host.advance(DEBOUNCE);
    fixture.host.run_until(is_asked);
    let settings = || app.with_database(|db| db.report_settings().clone()).unwrap();
    let before = settings();

    for belongs in [true, false] {
        let answered = app.answer_suggestion(suggested, belongs).unwrap().unwrap();
        let after = settings();
        assert_eq!(
            (after.manual_recurring.len(), after.rejected_continuations.len()),
            match belongs {
                true => (1, 0),
                false => (0, 1),
            }
        );
        assert!(answered.message.contains("“Hausverwaltung”"), "{}", answered.message);

        // The analysis is still the one from before.
        assert!(is_asked());
        for again in [belongs, !belongs] {
            assert!(app.answer_suggestion(suggested, again).is_none());
        }
        assert_eq!(settings(), after);

        assert_eq!(app.undo(answered.undo), UndoOutcome::Restored);
        assert_eq!(settings(), before);
    }

    app.answer_suggestion(suggested, false).unwrap().unwrap();
    fixture.host.advance(DEBOUNCE);
    fixture.host.run_until(|| !is_asked());
    assert!(app.answer_suggestion(suggested, true).is_none(), "nothing is asked");
}
