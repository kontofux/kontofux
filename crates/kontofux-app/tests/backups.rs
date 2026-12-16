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

use std::time::Duration;

use kontofux_app::backups::{BackupList, BackupRow, RestoreError};
use kontofux_app::change::Change;
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::saver::MAX_SAVE_DELAY;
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

    let refused: Option<Result<(), ()>> =
        fixture.app.with_backup(BackupReason::BeforeAccountDeletion, |app| app.try_mutate(Change::Ledger, |_| Err(())));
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
    assert!(!reasons.contains(&BackupKind::Made(BackupReason::BeforeAccountDeletion)), "{reasons:?}");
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

/// After a password change, the backups from before open with the old
/// password: they are listed as such, and can be deleted together.
#[test]
fn backups_with_an_earlier_password_are_told_apart_and_deleted_together() {
    let fixture = Fixture::unlocked("backups-earlier");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));
    let changed =
        fixture.host.wait(fixture.app.change_password(PASSWORD.to_owned().into(), "new password".to_owned().into()));
    assert!(changed.is_ok(), "{changed:?}");
    assert_eq!(fixture.host.wait(fixture.app.back_up_now()), Ok(()));

    let list = backups(&fixture);
    let earlier: Vec<&BackupRow> = list.rows.iter().filter(|row| row.password == PasswordEra::Earlier).collect();
    assert!(earlier.len() >= 2, "the manual one and the one before the change: {list:?}");
    assert_eq!(list.with_earlier_password, earlier.len());
    assert!(earlier.iter().all(|row| row.subtitle.contains("Earlier password")));

    let deleted = fixture.host.wait(fixture.app.delete_backups_with_earlier_password());

    assert_eq!(deleted, Ok(earlier.len()));
    let list = backups(&fixture);
    assert_eq!(list.with_earlier_password, 0);
    assert_eq!(list.rows.iter().filter(|row| row.title.is_empty()).count(), 0);
    assert!(!list.rows.is_empty(), "those with the current password stay");
    let id = list.rows[0].id.clone();
    assert_eq!(fixture.host.wait(fixture.app.delete_backup(id.clone())), Ok(()));
    assert!(backups(&fixture).rows.iter().all(|row| row.id != id));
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
    let restored = fixture.host.wait(fixture.app.restore_backup(checked));

    assert_eq!(restored, Ok(()));
    let heard = fixture.recorder.heard();
    assert_eq!(
        heard[..2],
        ["locked: Restore".to_owned(), "session started: 0 interrupted, restored with 0 unfinished".to_owned()]
    );
    assert_eq!(
        fixture.app.with_database(|db| (has_account(db, "Kept"), has_account(db, "Later"))),
        Some((true, false))
    );

    let before = newest(&fixture, BEFORE_RESTORE);
    let checked = fixture.host.wait(fixture.app.check_backup(before.id, before.made, None)).unwrap();
    assert_eq!(fixture.host.wait(fixture.app.restore_backup(checked)), Ok(()));
    assert_eq!(fixture.app.with_database(|db| has_account(db, "Later")), Some(true), "undone");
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
        fixture.host.wait(fixture.app.check_backup(old.id.clone(), old.made, Some("new password".to_owned().into())));
    assert_eq!(wrong.unwrap_err(), RestoreError::WrongPassword);
    let checked =
        fixture.host.wait(fixture.app.check_backup(old.id, old.made, Some(PASSWORD.to_owned().into()))).unwrap();
    assert!(checked.summary().other_password);
    assert!(checked.summary().question().message.body.contains("opens with the password it had then"));

    assert_eq!(fixture.host.wait(fixture.app.restore_backup(checked)), Ok(()));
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

    let refused = fixture.host.wait(fixture.app.restore_backup(checked));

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
    assert!(checked.summary().other_password, "not known while locked");
    fixture.recorder.forget();

    assert_eq!(fixture.host.wait(fixture.app.restore_backup(checked)), Ok(()));
    assert_eq!(fixture.recorder.heard()[0], "session started: 0 interrupted, restored with 0 unfinished");
    assert_eq!(fixture.app.with_database(|db| has_account(db, "Kept")), Some(true));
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

    assert_eq!(fixture.host.wait(fixture.app.restore_backup(checked)), Ok(()));

    assert!(fixture.recorder.has_heard("session started: 0 interrupted, restored with 1 unfinished"));
    let state = fixture.app.with_database(|db| db.payment_order(order).map(|order| order.state().clone()));
    assert_eq!(state, Some(Some(PaymentOrderState::Unknown)));
}
