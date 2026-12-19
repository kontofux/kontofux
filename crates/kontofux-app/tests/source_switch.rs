/* source_switch.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! One source per account through the application's commands: a switch is
//! one change with a backup before it, and can be undone; linking without
//! a switch is a change like any. A fake host, a real database in a
//! temporary directory, the real worker threads.

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use std::time::Duration;

use kontofux_app::change::Change;
use kontofux_app::source_switch::{add_connection, link_accounts, NewConnection};
use kontofux_app::undo::UndoOutcome;
use kontofux_core::{
    AccountType, BackendId, BackupKind, BackupReason, BankAccount, ConnectionKind, Currency, Date, FinTsPinTan,
    LinkDecision, LinkError, Money, PinStorage, SwitchRefusal, SwitchStart,
};

use support::Fixture;

const IBAN: &str = "DE02120300000000202051";
const BEFORE_SWITCH: BackupKind = BackupKind::Made(BackupReason::BeforeSourceSwitch);

fn fints(bank_code: &str) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: bank_code.into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "erika".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

fn remote(backend_ref: &str) -> BankAccount {
    BankAccount {
        backend_ref: Some(backend_ref.into()),
        iban: Some(IBAN.into()),
        currency: Some(Currency::EUR),
        account_type: Some(AccountType::Checking),
        ..BankAccount::default()
    }
}

/// "Giro", linked through the connection "Sparkasse" and synced through
/// 2026-05-20; its id and the connection's.
fn giro_kept_by_the_bank(fixture: &Fixture) -> (u64, u64) {
    fixture
        .app
        .mutate(Change::Ledger, |db| {
            let bank =
                db.add_bank_connection("Sparkasse".into(), fints("12030000"), BackendId::new("fake").unwrap(), None);
            let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
            db.link_bank_accounts(bank, &[(remote("1"), LinkDecision::Link(giro))]).unwrap();
            db.account_links[0].synced_through = Some(Date::new(2026, 5, 20).unwrap());
            (giro, bank)
        })
        .expect("unlocked")
}

fn new_connection() -> NewConnection {
    NewConnection {
        name: "Second Login".into(),
        kind: fints("12030000"),
        backend: BackendId::new("fake").unwrap(),
        backend_ref: "login-2".into(),
        pin: PinStorage::Off,
    }
}

fn count(fixture: &Fixture, kind: BackupKind) -> usize {
    let path = fixture.app.dirs().database_path();
    kontofux_core::list_backups(&path, None).unwrap().iter().filter(|entry| entry.kind == kind).count()
}

fn wait_for_backup(fixture: &Fixture) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while count(fixture, BEFORE_SWITCH) == 0 {
        assert!(std::time::Instant::now() < deadline, "no backup before the switch");
        fixture.host.run_ready();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_switch_is_backed_up_first_and_can_be_undone() {
    let fixture = Fixture::unlocked("switch-undo");
    let (giro, bank) = giro_kept_by_the_bank(&fixture);
    let switch = LinkDecision::Switch { account: giro, start: SwitchStart::Continue };

    let (second, linked) = add_connection(&fixture.app, new_connection(), &[(remote("x"), switch)]).unwrap().unwrap();

    assert_eq!(linked.accounts, [Some(giro)]);
    let link = fixture.app.with_database(|db| db.account_link(giro).cloned()).unwrap().unwrap();
    assert_eq!((link.connection_id, link.source_start), (second, Some(Date::new(2026, 5, 21).unwrap())));
    wait_for_backup(&fixture);
    let path = fixture.app.dirs().database_path();
    let entry =
        kontofux_core::list_backups(&path, None).unwrap().into_iter().find(|e| e.kind == BEFORE_SWITCH).unwrap();
    let backup =
        kontofux_core::open_backup(&path, &entry.id, kontofux_core::BackupUnlock::Password(support::PASSWORD)).unwrap();
    assert_eq!(backup.database().account_link(giro).map(|link| link.connection_id), Some(bank), "from before");

    assert_eq!(fixture.app.undo(linked.undo.expect("undoable")), UndoOutcome::Restored);
    fixture.app.with_database(|db| {
        assert_eq!(db.account_link(giro).map(|link| link.connection_id), Some(bank));
        assert!(db.bank_connection(second).is_none(), "the whole change, the new connection too");
    });
}

#[test]
fn linking_without_a_switch_is_a_change_like_any() {
    let fixture = Fixture::unlocked("switch-none");
    let (giro, _) = giro_kept_by_the_bank(&fixture);
    let separate = LinkDecision::Separate { group: "Bank".into(), name: "Giro (2)".into(), original: giro };

    let (_, linked) = add_connection(&fixture.app, new_connection(), &[(remote("x"), separate)]).unwrap().unwrap();

    assert_eq!(linked.undo, None);
    let copy = linked.accounts[0].unwrap();
    assert_eq!(fixture.app.with_database(|db| db.original_of(copy).map(|a| a.id)).unwrap(), Some(giro));
    fixture.host.run_ready();
    std::thread::sleep(Duration::from_millis(100));
    fixture.host.run_ready();
    assert_eq!(count(&fixture, BEFORE_SWITCH), 0);
}

#[test]
fn a_refused_switch_changes_nothing() {
    let fixture = Fixture::unlocked("switch-refused");
    let (giro, _) = giro_kept_by_the_bank(&fixture);
    let second = fixture
        .app
        .mutate(Change::Ledger, |db| {
            db.add_bank_connection("Other".into(), fints("1"), BackendId::new("fake").unwrap(), None)
        })
        .unwrap();
    fixture.app.mutate(Change::Ledger, |db| db.account_mut(giro).unwrap().account_type = AccountType::Depot);
    let before = fixture.app.database().unwrap();
    let switch = LinkDecision::Switch { account: giro, start: SwitchStart::Continue };

    let refused = link_accounts(&fixture.app, second, &[(remote("x"), switch)]).unwrap();

    assert_eq!(refused, Err(LinkError::SwitchRefused(giro, SwitchRefusal::Depot)));
    assert_eq!(*fixture.app.database().unwrap(), *before);
}

/// Deleting the original ends the copy; undoing the deletion makes it one
/// again.
#[test]
fn undoing_the_deletion_of_an_original_restores_its_copy() {
    let fixture = Fixture::unlocked("switch-copy-undo");
    let (giro, _) = giro_kept_by_the_bank(&fixture);
    let separate = LinkDecision::Separate { group: "Bank".into(), name: "Giro (2)".into(), original: giro };
    let (_, linked) = add_connection(&fixture.app, new_connection(), &[(remote("x"), separate)]).unwrap().unwrap();
    let copy = linked.accounts[0].unwrap();

    let deleted =
        fixture.app.mutate_with_undo(Change::Ledger, |db| if db.remove_account(giro) { Ok(()) } else { Err(()) });
    let ((), token) = deleted.unwrap().unwrap();
    assert_eq!(fixture.app.with_database(|db| db.account(copy).unwrap().same_as_id()).unwrap(), None);

    assert_eq!(fixture.app.undo(token), UndoOutcome::Restored);
    assert_eq!(fixture.app.with_database(|db| db.original_of(copy).map(|a| a.id)).unwrap(), Some(giro));
}
