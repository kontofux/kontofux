/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Importing a file's statements, also into accounts the import creates, as
// one undoable change, driven with the test host of `support`.

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use std::time::Duration;

use kontofux_app::import_dialog::{FileAccount, ImportPlan, NewAccountDraft, Target};
use kontofux_app::undo::UndoOutcome;
use kontofux_core::{BackupKind, BackupReason, Currency, Date, Money, ParsedStatement, Transaction};

use support::Fixture;

const TODAY: Date = Date::new(2026, 11, 16).unwrap();
const IBAN: &str = "DE89370400440532013000";

/// The groups by name, each with its accounts' names.
fn accounts(fixture: &Fixture) -> Vec<(String, Vec<String>)> {
    let names = |group: &kontofux_core::AccountGroup| group.accounts.iter().map(|a| a.name.clone()).collect();
    fixture.app.with_database(|db| db.account_groups.iter().map(|g| (g.name.clone(), names(g))).collect()).unwrap()
}

fn statement(entries: usize) -> ParsedStatement {
    let entry = |day| Transaction {
        purpose: format!("rent {day}"),
        amount: Money::from_minor(-50_000, Currency::EUR),
        booking_date: Date::new(2026, 11, day).unwrap(),
        ..Transaction::default()
    };
    let days = (1..).take(entries);
    ParsedStatement { iban: Some(IBAN.into()), transactions: days.map(entry).collect(), ..ParsedStatement::default() }
}

/// The import of `statement` into a new account "Giro" in a new group
/// "Sparkasse".
fn into_new_account(fixture: &Fixture, statement: ParsedStatement) -> ImportPlan {
    let details = FileAccount::of(&[&statement]);
    let draft = fixture.app.with_database(|db| NewAccountDraft::suggested(db, details, Some("Sparkasse"), &[]));
    let draft = NewAccountDraft { name: "Giro".into(), ..draft.unwrap() };
    ImportPlan { statements: vec![statement], groups: vec![vec![0]], targets: vec![Target::New(draft)] }
}

fn backups(fixture: &Fixture) -> usize {
    let path = fixture.app.dirs().database_path();
    let made = BackupKind::Made(BackupReason::BeforeImport);
    kontofux_core::list_backups(&path, None).map_or(0, |list| list.iter().filter(|entry| entry.kind == made).count())
}

#[test]
fn the_new_account_its_group_and_its_entries_are_one_change() {
    let fixture = Fixture::unlocked("import-new");
    let before = accounts(&fixture);
    let plan = into_new_account(&fixture, statement(3));
    assert_eq!(accounts(&fixture), before, "nothing is created before Import is pressed");

    let (result, undo) = fixture.app.import_statements(&plan, TODAY).expect("unlocked");

    assert_eq!((result.created.as_slice(), result.summary.imported), (&["Giro".to_owned()][..], 3));
    assert!(accounts(&fixture).contains(&("Sparkasse".into(), vec!["Giro".into()])));
    assert_eq!(fixture.recorder.heard().last().map(String::as_str), Some("changed Ledger"));
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while backups(&fixture) == 0 {
        assert!(std::time::Instant::now() < deadline, "no backup before the import");
        fixture.host.run_ready();
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(fixture.app.undo(undo.expect("undoable")), UndoOutcome::Restored);
    assert_eq!(accounts(&fixture), before, "one undo takes back account, group and entries");
    assert_eq!(backups(&fixture), 1);
}

/// Regression: an account created for a statement without entries was kept
/// without a way to undo it ("Nothing new to import").
#[test]
fn a_new_account_for_a_file_without_entries_can_be_undone_too() {
    let fixture = Fixture::unlocked("import-empty");
    let before = accounts(&fixture);

    let (result, undo) = fixture.app.import_statements(&into_new_account(&fixture, statement(0)), TODAY).unwrap();

    assert_eq!(result.created, ["Giro"]);
    assert_eq!(fixture.app.undo(undo.expect("undoable")), UndoOutcome::Restored);
    assert_eq!(accounts(&fixture), before);
}

#[test]
fn an_import_that_changes_nothing_has_nothing_to_undo() {
    let fixture = Fixture::unlocked("import-nothing");
    let (_, undo) = fixture.app.import_statements(&into_new_account(&fixture, statement(2)), TODAY).unwrap();
    let id = fixture
        .app
        .with_database(|db| db.account_groups.iter().flat_map(|g| &g.accounts).find(|a| a.name == "Giro").unwrap().id)
        .unwrap();
    let again = ImportPlan { targets: vec![Target::Existing(id)], ..into_new_account(&fixture, statement(2)) };

    let (result, nothing) = fixture.app.import_statements(&again, TODAY).unwrap();

    assert!(undo.is_some() && nothing.is_none());
    assert_eq!((result.summary.imported, result.summary.skipped_duplicates), (0, 2));
}
