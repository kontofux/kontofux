/* backups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backups of the database through the application's commands: the
//! automatic backup, those before risky changes, "Back Up Now", deleting,
//! and restoring, which ends the session and starts it again. A fake host
//! with a manual clock, a real database in a temporary directory, the real
//! worker threads.

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use kontofux_app::host::Host;

use kontofux_app::backups::{BackupList, BackupRow, RestoreError};
use kontofux_app::change::Change;
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::save_copy::SaveCopyError;
use kontofux_app::saver::{SaveFailure, SaveRemedy, MAX_SAVE_DELAY};
use kontofux_core::{
    AccountType, BackupKind, BackupReason, BackupSettings, Currency, Database, Money, PasswordEra, PaymentDraft,
    PaymentOrder, PaymentOrderKind, PaymentOrderState, PaymentRules, Settings, Timestamp,
};

use support::{Fixture, PASSWORD};

fn add_account(fixture: &Fixture, name: &str) {
    let added = fixture.app.mutate(Change::Ledger, |db| {
        db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR))
    });
    assert!(added.is_some(), "unlocked");
}

fn has_account(db: &Database, name: &str) -> bool {
    db.account_groups.iter().flat_map(|group| &group.accounts).any(|account| account.name == name)
}

/// Saves what changed and waits until it is on disk.
fn save(fixture: &Fixture) {
    fixture.recorder.forget();
    fixture.host.advance(MAX_SAVE_DELAY);
    fixture.wait_to_hear("saved: true");
}

fn backups(fixture: &Fixture) -> BackupList {
    fixture.host.wait(fixture.app.backups()).expect("the backups")
}

/// The newest backup of `kind`.
fn newest(fixture: &Fixture, kind: BackupKind) -> BackupRow {
    let path = fixture.app.dirs().database_path();
    let entries = kontofux_core::list_backups(&path, None).expect("listed");
    let entry = entries.iter().find(|entry| entry.kind == kind).unwrap_or_else(|| panic!("a {kind:?} backup"));
    backups(fixture).rows.into_iter().find(|row| row.id == entry.id).expect("the same in the app's list")
}

fn count(fixture: &Fixture, kind: BackupKind) -> usize {
    let path = fixture.app.dirs().database_path();
    kontofux_core::list_backups(&path, None).unwrap().iter().filter(|entry| entry.kind == kind).count()
}

const DAILY: BackupKind = BackupKind::Made(BackupReason::Daily);
const MANUAL: BackupKind = BackupKind::Made(BackupReason::Manual);
const BEFORE_IMPORT: BackupKind = BackupKind::Made(BackupReason::BeforeImport);
const BEFORE_RESTORE: BackupKind = BackupKind::Made(BackupReason::BeforeRestore);
const SET_ASIDE: BackupKind = BackupKind::Made(BackupReason::SetAside);
const REPLACED: BackupKind = BackupKind::Made(BackupReason::Replaced);
const NEW_PASSWORD: &str = "new password";
/// A version another program put in place, as Keep My Version keeps it.
const REPLACED_NAME: &str = "2026-01-02T000000Z-replaced.kfxdb";

/// Restores `checked`, with a window that still wants it.
fn restore(fixture: &Fixture, checked: kontofux_app::application::CheckedBackup) -> Result<(), RestoreError> {
    fixture.host.wait(fixture.app.restore_backup(checked, || true))
}

fn change_password(fixture: &Fixture, from: &str, to: &str) {
    let changed = fixture.host.wait(fixture.app.change_password(from.to_owned().into(), to.to_owned().into()));
    assert!(changed.is_ok(), "{changed:?}");
}

fn names_in_backups(fixture: &Fixture) -> Vec<String> {
    let dir = fixture.app.dirs().database_path().with_file_name("backups");
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// Waits until a backup of `kind` was written (on a worker).
fn wait_for_backup(fixture: &Fixture, kind: BackupKind) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while count(fixture, kind) == 0 {
        assert!(std::time::Instant::now() < deadline, "no {kind:?} backup");
        fixture.host.run_ready();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_first_save_of_a_session_makes_the_automatic_backup_unless_switched_off() {
    let fixture = Fixture::unlocked("backups-daily");
    add_account(&fixture, "First");
    save(&fixture);
    assert_eq!(count(&fixture, DAILY), 1);
    add_account(&fixture, "Second");
    save(&fixture);
    assert_eq!(count(&fixture, DAILY), 1, "one a day");

    let off = Fixture::unlocked("backups-daily-off");
    let settings = off.app.settings();
    off.app.update_settings(Settings { backups: BackupSettings { automatic: false, ..settings.backups }, ..settings });
    add_account(&off, "First");
    save(&off);
    assert_eq!(count(&off, DAILY), 0);
}

/// A risky change keeps the version before it; a change that was refused,
/// or automatic backups switched off, keep none.
#[test]
fn a_risky_change_keeps_the_version_before_it() {
    let fixture = Fixture::unlocked("backups-before");
    add_account(&fixture, "Before");

    fixture.app.with_backup(BackupReason::BeforeImport, |app| {
        app.mutate(Change::Ledger, |db| {
            db.add_account("Bank", "Imported".into(), AccountType::Cash, Money::zero(Currency::EUR))
        })
    });
    wait_for_backup(&fixture, BEFORE_IMPORT);

    let path = fixture.app.dirs().database_path();
    let entry =
        kontofux_core::list_backups(&path, None).unwrap().into_iter().find(|e| e.kind == BEFORE_IMPORT).unwrap();
    let candidate =
        kontofux_core::open_backup(&path, &entry.id, kontofux_core::BackupUnlock::Password(PASSWORD)).unwrap();
    assert!(has_account(candidate.database(), "Before"), "the unsaved change before is in it");
    assert!(!has_account(candidate.database(), "Imported"));

    // Everything saved: the file itself is kept (a link, no copy written).
    save(&fixture);
    let saved = std::fs::read(&path).unwrap();
    fixture.app.with_backup(BackupReason::BeforeAccountDeletion, |app| add_account_to(app, "Deleted later"));
    wait_for_backup(&fixture, BackupKind::Made(BackupReason::BeforeAccountDeletion));
    let entry = kontofux_core::list_backups(&path, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == BackupKind::Made(BackupReason::BeforeAccountDeletion))
        .unwrap();
    let kept = path.with_file_name("backups").join(entry.id.file_name());
    assert_eq!(std::fs::read(kept).unwrap(), saved, "the saved file, not a new seal of it");

    let refused: Option<Result<(), ()>> = fixture
        .app
        .with_backup(BackupReason::BeforeCategoryDeletion, |app| app.try_mutate(Change::Ledger, |_| Err(())));
    assert_eq!(refused, Some(Err(())));
    let settings = fixture.app.settings();
    fixture
        .app
        .update_settings(Settings { backups: BackupSettings { automatic: false, ..settings.backups }, ..settings });
    fixture.app.with_backup(BackupReason::BeforeCategoryDeletion, |app| add_account_to(app, "Off"));
    fixture.host.run_ready();
    std::thread::sleep(Duration::from_millis(200));
    fixture.host.run_ready();
    let reasons: Vec<BackupKind> = kontofux_core::list_backups(&path, None).unwrap().iter().map(|e| e.kind).collect();
    assert!(!reasons.contains(&BackupKind::Made(BackupReason::BeforeCategoryDeletion)), "{reasons:?}");
}

fn add_account_to(app: &kontofux_app::application::App, name: &str) {
    app.mutate(Change::Ledger, |db| db.add_account("Bank", name.into(), AccountType::Cash, Money::zero(Currency::EUR)));
}

#[test]
fn back_up_now_saves_first_and_keeps_the_file() {
    let fixture = Fixture::unlocked("backups-now");
    add_account(&fixture, "Unsaved");

    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));

    let row = newest(&fixture, MANUAL);
    assert_eq!(row.password, PasswordEra::Current);
    assert!(row.restorable);
    let path = fixture.app.dirs().database_path();
    let candidate =
        kontofux_core::open_backup(&path, &row.id, kontofux_core::BackupUnlock::Password(PASSWORD)).unwrap();
    assert!(has_account(candidate.database(), "Unsaved"), "saved before");
}

/// After a password change, the backups from before open with another
/// password: they are listed as such, and deleted together; not a backup
/// that can't be read, nor a file Kontofux didn't make, nor a damaged file
/// set aside, nor the version another program put in place that Keep My
/// Version kept, also when they have that password.
#[test]
fn backups_with_another_password_are_told_apart_and_deleted_together() {
    let fixture = Fixture::unlocked("backups-other");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let old_manual = newest(&fixture, MANUAL);
    change_password(&fixture, PASSWORD, NEW_PASSWORD);
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let path = fixture.app.dirs().database_path();
    let backups_dir = path.with_file_name("backups");
    let old_bytes = std::fs::read(backups_dir.join(old_manual.id.file_name())).unwrap();
    std::fs::write(backups_dir.join("notes.txt"), b"mine").unwrap();
    std::fs::write(backups_dir.join("my copy.kfxdb"), &old_bytes).unwrap();
    std::fs::write(backups_dir.join("2026-01-01T000000Z-daily.kfxdb"), b"broken").unwrap();
    std::fs::write(backups_dir.join(REPLACED_NAME), &old_bytes).unwrap();
    std::fs::write(path.with_file_name("database.kfxdb.damaged"), &old_bytes).unwrap();

    let list = backups(&fixture);
    let other: Vec<&BackupRow> = list.rows.iter().filter(|row| row.password == PasswordEra::Other).collect();
    assert!(other.iter().all(|row| row.subtitle.contains("Other password")));
    assert!(list
        .rows
        .iter()
        .filter(|row| row.password != PasswordEra::Other)
        .all(|row| !row.subtitle.contains("password")));
    assert_eq!(list.other_password_kept, 3, "the copy, the replaced and the damaged file: {list:?}");
    assert_eq!(list.with_other_password, other.len() - 3);
    assert!(list.with_other_password >= 3, "the manual one, the one before the change, .bak: {list:?}");
    let untouched: Vec<String> = list
        .rows
        .iter()
        .filter(|row| row.password != PasswordEra::Other)
        .map(|row| row.id.file_name().to_owned())
        .collect();

    let deleted = fixture.host.wait(fixture.app.delete_backups_with_other_password());

    assert_eq!(deleted, Ok(list.with_other_password));
    let list = backups(&fixture);
    assert_eq!((list.with_other_password, list.other_password_kept), (0, 3));
    let mut left: Vec<String> = list.rows.iter().map(|row| row.id.file_name().to_owned()).collect();
    left.sort();
    let mut expected = untouched;
    expected.extend(["my copy.kfxdb".to_owned(), REPLACED_NAME.to_owned(), "database.kfxdb.damaged".to_owned()]);
    expected.sort();
    assert_eq!(left, expected, "those with the current password and the others stay");
    assert!(left.iter().any(|name| name == "notes.txt") && left.iter().any(|name| name.ends_with("daily.kfxdb")));
    let id = list.rows[0].id.clone();
    assert_eq!(fixture.host.wait(fixture.app.delete_backup(id.clone())), Ok(()));
    assert!(backups(&fixture).rows.iter().all(|row| row.id != id));
}

/// After the restore of a backup with an earlier password, the database
/// it replaced has another password, but the bulk delete leaves it: it
/// holds the newer data, and undoing the restore needs it.
#[test]
fn the_bulk_delete_keeps_what_a_restore_of_an_earlier_password_replaced() {
    let fixture = Fixture::unlocked("backups-other-after-restore");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let old = newest(&fixture, MANUAL);
    change_password(&fixture, PASSWORD, NEW_PASSWORD);
    add_account(&fixture, "Newer");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let checked =
        fixture.host.wait(fixture.app.check_backup(old.id, old.made, Some(PASSWORD.to_owned().into()))).unwrap();
    assert_eq!(restore(&fixture, checked), Ok(()));
    let before = newest(&fixture, BEFORE_RESTORE);
    assert_eq!(before.password, PasswordEra::Other);
    assert!(before.subtitle.contains("Other password"), "not \"earlier\": {}", before.subtitle);

    // The manual backup with the new password goes: the question says
    // "another password", which it has.
    let list = backups(&fixture);
    assert_eq!((list.with_other_password, list.other_password_kept), (1, 1), "{list:?}");
    assert_eq!(fixture.host.wait(fixture.app.delete_backups_with_other_password()), Ok(1));

    let before = newest(&fixture, BEFORE_RESTORE);
    let without = fixture.host.wait(fixture.app.check_backup(before.id.clone(), before.made, None));
    assert_eq!(without.unwrap_err(), RestoreError::NeedsPassword);
    let checked = fixture
        .host
        .wait(fixture.app.check_backup(before.id, before.made, Some(NEW_PASSWORD.to_owned().into())))
        .unwrap();
    assert_eq!(restore(&fixture, checked), Ok(()));
    assert_eq!(fixture.app.with_database(|db| has_account(db, "Newer")), Some(true), "undone");
}

/// Restoring ends the session, makes the backup the database, starts the
/// session again; the database from before is kept, and restoring that
/// undoes it.
#[test]
fn a_restore_restarts_the_session_and_can_be_undone() {
    let fixture = Fixture::unlocked("backups-restore");
    add_account(&fixture, "Kept");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    add_account(&fixture, "Later");
    save(&fixture);

    let checked = fixture.host.wait(fixture.app.check_backup(manual.id.clone(), manual.made, None)).unwrap();
    assert!(!checked.summary().other_password);
    assert!(checked.summary().question().message.body.contains("kept as a backup first"));
    fixture.recorder.forget();
    let restored = restore(&fixture, checked);

    assert_eq!(restored, Ok(()));
    let heard = fixture.recorder.heard();
    assert_eq!(
        heard[..2],
        ["locked: Restore".to_owned(), "session started: 0 interrupted, restored with 0 unfinished, undo".to_owned()]
    );
    assert_eq!(
        fixture.app.with_database(|db| (has_account(db, "Kept"), has_account(db, "Later"))),
        Some((true, false))
    );

    let before = newest(&fixture, BEFORE_RESTORE);
    let checked = fixture.host.wait(fixture.app.check_backup(before.id, before.made, None)).unwrap();
    assert_eq!(restore(&fixture, checked), Ok(()));
    assert_eq!(fixture.app.with_database(|db| has_account(db, "Later")), Some(true), "undone");
}

/// A restore right after "Back Up Now" waits for that backup (it holds the
/// database file) instead of finding the database open elsewhere.
#[test]
fn a_restore_waits_for_back_up_now() {
    let fixture = Fixture::unlocked("backups-restore-after-now");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    let checked = fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, None)).unwrap();
    let made = Rc::new(RefCell::new(None));
    let backing_up = fixture.app.back_up_now();
    let slot = Rc::clone(&made);
    fixture.host.spawn(Box::pin(async move {
        *slot.borrow_mut() = Some(backing_up.await);
    }));

    assert_eq!(restore(&fixture, checked), Ok(()));

    fixture.host.run_until(|| made.borrow().is_some());
    assert_eq!(*made.borrow(), Some(Ok(())));
}

/// The last window closed while the backup was restored: the restored
/// database is in place (its unfinished orders settled), but no session
/// starts for it.
#[test]
fn a_restore_nothing_waits_for_leaves_the_database_closed() {
    let fixture = Fixture::unlocked("backups-restore-unwanted");
    add_account(&fixture, "Kept");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    add_account(&fixture, "Later");
    let checked = fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, None)).unwrap();
    fixture.recorder.forget();

    assert_eq!(fixture.host.wait(fixture.app.restore_backup(checked, || false)), Ok(()));

    assert!(fixture.app.session().is_none());
    assert!(!fixture.recorder.heard().iter().any(|line| line.starts_with("session started")));
    let reopened = kontofux_core::open_database(&fixture.app.dirs().database_path(), PASSWORD).unwrap();
    assert!(has_account(&reopened.database, "Kept") && !has_account(&reopened.database, "Later"));
}

/// A backup from before a password change asks for its own password; the
/// restored database has that password.
#[test]
fn a_backup_with_an_earlier_password_is_restored_with_it() {
    let fixture = Fixture::unlocked("backups-restore-earlier");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let old = newest(&fixture, MANUAL);
    let changed =
        fixture.host.wait(fixture.app.change_password(PASSWORD.to_owned().into(), "new password".to_owned().into()));
    assert!(changed.is_ok());

    let without = fixture.host.wait(fixture.app.check_backup(old.id.clone(), old.made, None));
    assert_eq!(without.unwrap_err(), RestoreError::NeedsPassword);
    let wrong =
        fixture.host.wait(fixture.app.check_backup(old.id.clone(), old.made, Some(NEW_PASSWORD.to_owned().into())));
    assert_eq!(wrong.unwrap_err(), RestoreError::WrongPassword);
    let checked =
        fixture.host.wait(fixture.app.check_backup(old.id, old.made, Some(PASSWORD.to_owned().into()))).unwrap();
    assert!(checked.summary().other_password);
    assert!(checked.summary().question().message.body.contains("opens with the password it had then"));

    assert_eq!(restore(&fixture, checked), Ok(()));
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let path = fixture.app.dirs().database_path();
    assert!(kontofux_core::open_database(&path, PASSWORD).is_ok(), "the backup's password");
}

#[test]
fn no_restore_while_a_bank_operation_holds_the_database() {
    let fixture = Fixture::unlocked("backups-restore-bank");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    let checked = fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, None)).unwrap();
    let hold = fixture.app.hold_unlocked();

    let refused = restore(&fixture, checked);

    assert_eq!(refused, Err(RestoreError::BankBusy));
    assert!(fixture.app.session().is_some(), "the session goes on");
    drop(hold);
}

/// From the locked state (the page for a missing or damaged database),
/// every backup needs its password, and the restore starts the session.
#[test]
fn a_backup_is_restored_while_locked_with_its_password() {
    let fixture = Fixture::unlocked("backups-restore-locked");
    add_account(&fixture, "Kept");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    std::fs::remove_file(fixture.app.dirs().database_path()).unwrap();

    let without = fixture.host.wait(fixture.app.check_backup(manual.id.clone(), manual.made, None));
    assert_eq!(without.unwrap_err(), RestoreError::NeedsPassword);
    let checked =
        fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, Some(PASSWORD.to_owned().into()))).unwrap();
    assert!(checked.summary().other_password, "no database file to compare it with");
    fixture.recorder.forget();

    assert_eq!(restore(&fixture, checked), Ok(()));
    assert_eq!(fixture.recorder.heard()[0], "session started: 0 interrupted, restored with 0 unfinished");
    assert_eq!(fixture.app.with_database(|db| has_account(db, "Kept")), Some(true));
}

/// A damaged database a restore replaces (from the page for it, locked) is
/// set aside for good: never pruned, and no undo is offered for it.
#[test]
fn a_damaged_database_replaced_by_a_restore_is_set_aside() {
    let fixture = Fixture::unlocked("backups-restore-damaged");
    add_account(&fixture, "Kept");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let path = fixture.app.dirs().database_path();
    let mut damaged = std::fs::read(&path).unwrap();
    *damaged.last_mut().unwrap() ^= 0xff;
    // Replaced, not written in place: the manual backup is a link of it.
    let replacement = path.with_file_name("replacement");
    std::fs::write(&replacement, &damaged).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    let checked =
        fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, Some(PASSWORD.to_owned().into()))).unwrap();
    assert!(!checked.summary().other_password, "the damaged file's header has the same password");
    fixture.recorder.forget();

    assert_eq!(restore(&fixture, checked), Ok(()));

    assert_eq!(fixture.recorder.heard()[0], "session started: 0 interrupted, restored with 0 unfinished");
    assert_eq!(
        (count(&fixture, SET_ASIDE), count(&fixture, BEFORE_RESTORE)),
        (1, 0),
        "{:?}",
        names_in_backups(&fixture)
    );
    // As many as are kept: one more of their class would have pruned it.
    for name in ["One", "Two", "Three", "Four", "Five"] {
        fixture.app.with_backup(BackupReason::BeforeImport, |app| add_account_to(app, name));
        save(&fixture);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while count(&fixture, BEFORE_IMPORT) < kontofux_core::KEEP_BEFORE_CHANGE {
        assert!(std::time::Instant::now() < deadline, "{:?}", names_in_backups(&fixture));
        fixture.host.run_ready();
        std::thread::sleep(Duration::from_millis(5));
    }
    let set_aside = newest(&fixture, SET_ASIDE);
    let kept = path.with_file_name("backups").join(set_aside.id.file_name());
    assert_eq!(std::fs::read(kept).unwrap(), damaged, "kept, never pruned");
}

/// An order not finished in the backup may have been sent after it was
/// made: restored, its outcome is unknown, and the session says so.
#[test]
fn unfinished_orders_of_a_restored_backup_get_an_unknown_outcome() {
    let fixture = Fixture::unlocked("backups-restore-orders");
    let stored = fixture.app.mutate(Change::Ledger, |db| {
        let account_id = db.add_account("Bank", "Checking".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let draft = PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, Currency::EUR),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules =
            PaymentRules { today: kontofux_app::dates::today(), instant_transfers: false, dated_transfers: false };
        let now = Timestamp::now();
        let order = PaymentOrder::validate_draft(&draft, rules, kontofux_core::generate_end_to_end_reference, now)
            .expect("a valid order");
        db.add_payment_order(order, now).expect("stored, sending")
    });
    let order = stored.expect("unlocked");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let manual = newest(&fixture, MANUAL);
    let checked = fixture.host.wait(fixture.app.check_backup(manual.id, manual.made, None)).unwrap();
    assert_eq!(checked.summary().unfinished_orders, 1);
    fixture.recorder.forget();

    assert_eq!(restore(&fixture, checked), Ok(()));

    assert!(fixture.recorder.has_heard("session started: 0 interrupted, restored with 1 unfinished, undo"));
    let state = fixture.app.with_database(|db| db.payment_order(order).map(|order| order.state().clone()));
    assert_eq!(state, Some(Some(PaymentOrderState::Unknown)));
}

/// A database file replaced from outside: the saves are refused until the
/// user keeps their version; the other file is then kept as a backup, byte
/// for byte, and the change reaches the disk.
#[test]
fn keeping_my_version_saves_over_a_file_replaced_from_outside() {
    let fixture = Fixture::unlocked("backups-keep-mine");
    add_account(&fixture, "Before");
    save(&fixture);
    let path = fixture.app.dirs().database_path();
    // Another program puts the previous version back.
    let outside = std::fs::read(path.with_file_name("database.kfxdb.bak")).unwrap();
    std::fs::write(&path, &outside).unwrap();
    add_account(&fixture, "Mine");
    fixture.recorder.forget();
    fixture.host.advance(MAX_SAVE_DELAY);
    fixture.wait_to_hear("saved: false");
    assert_eq!(fixture.app.save_failure(), Some(SaveFailure::ChangedOnDisk));
    assert_eq!(fixture.app.save_failure().map(SaveFailure::remedy), Some(SaveRemedy::KeepMyVersion));

    fixture.recorder.forget();
    assert_eq!(fixture.host.wait(fixture.app.keep_my_version()), Ok(()));
    fixture.wait_to_hear("saved: true");

    assert_eq!(fixture.app.save_failure(), None);
    assert_eq!(count(&fixture, REPLACED), 1);
    let kept = names_in_backups(&fixture).into_iter().find(|name| name.ends_with("-replaced.kfxdb")).unwrap();
    assert_eq!(std::fs::read(path.with_file_name("backups").join(kept)).unwrap(), outside);
    assert_ne!(std::fs::read(&path).unwrap(), outside, "saved over");
}

/// "Save a Copy…" saves the latest change first and copies the file, but
/// never into the data folder.
#[test]
fn a_copy_holds_the_latest_change() {
    let fixture = Fixture::unlocked("backups-copy");
    let elsewhere = support::TempDir::new("backups-copy-to");
    let path = fixture.app.dirs().database_path();
    let before = std::fs::read(&path).unwrap();
    add_account(&fixture, "Unsaved");
    let destination = elsewhere.path().join("copy.kfxdb");

    let copied = fixture.host.wait(fixture.app.save_copy(destination.clone()));

    assert_eq!(copied, Ok(()));
    let copy = std::fs::read(&destination).unwrap();
    assert_eq!(copy, std::fs::read(&path).unwrap());
    assert_ne!(copy, before, "saved first, then copied");
    let inside = path.with_file_name("copy.kfxdb");
    assert_eq!(fixture.host.wait(fixture.app.save_copy(inside.clone())), Err(SaveCopyError::IntoDataFolder));
    assert!(!inside.exists());
}
