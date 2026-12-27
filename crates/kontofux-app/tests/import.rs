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
use kontofux_core::{
    BackupKind, BackupReason, Currency, Date, DuplicateDecision, ImportFormat, ImportRecord, Money, ParsedStatement,
    Transaction,
};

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

fn record() -> ImportRecord {
    ImportRecord { file_name: "statement.xml".into(), format: ImportFormat::Camt, profile: None }
}

fn giro(fixture: &Fixture) -> u64 {
    let find = |db: &kontofux_core::Database| {
        db.account_groups.iter().flat_map(|g| &g.accounts).find(|account| account.name == "Giro").map(|a| a.id)
    };
    fixture.app.with_database(find).flatten().expect("the account Giro")
}

fn purposes(fixture: &Fixture) -> Vec<String> {
    fixture.app.with_database(|db| db.transactions.iter().map(|tx| tx.purpose.clone()).collect()).unwrap()
}

/// The import of `statement` into a new account "Giro" in a new group
/// "Sparkasse".
fn into_new_account(fixture: &Fixture, statement: ParsedStatement) -> ImportPlan {
    let details = FileAccount::of(&[&statement]);
    let draft = fixture.app.with_database(|db| NewAccountDraft::suggested(db, details, Some("Sparkasse"), &[]));
    let draft = NewAccountDraft { name: "Giro".into(), ..draft.unwrap() };
    ImportPlan::new(vec![statement], vec![vec![0]], vec![Target::New(draft)], record())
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

#[test]
fn an_import_is_recorded_and_can_be_removed_and_the_removal_undone() {
    let fixture = Fixture::unlocked("import-remove");
    let (result, _) = fixture.app.import_statements(&into_new_account(&fixture, statement(3)), TODAY).unwrap();
    let batch = result.batch.expect("recorded");
    let recorded = fixture.app.with_database(|db| db.import_batch(batch).cloned()).flatten().unwrap();
    assert_eq!((recorded.file_name.as_str(), recorded.counts.added), ("statement.xml", 3));
    let edited = fixture.app.with_database(|db| db.transactions.iter().next().unwrap().id).unwrap();
    fixture.app.mutate(kontofux_app::change::Change::Ledger, |db| {
        db.transaction_mut(edited).unwrap().comment = Some("mine".into())
    });
    fixture.recorder.forget();

    let (removal, undo) = fixture.app.remove_import(batch).expect("unlocked").unwrap();

    assert_eq!((removal.removed.len(), removal.changed.as_slice()), (2, &[edited][..]));
    assert_eq!(purposes(&fixture), ["rent 1"]);
    assert_eq!(fixture.recorder.heard().last().map(String::as_str), Some("changed Ledger"));
    assert_eq!(fixture.app.undo(undo.expect("undoable")), UndoOutcome::Restored);
    assert_eq!(purposes(&fixture), ["rent 1", "rent 2", "rent 3"]);
}

#[test]
fn removing_an_import_whose_entries_all_stay_has_nothing_to_undo() {
    let fixture = Fixture::unlocked("import-remove-kept");
    let (result, _) = fixture.app.import_statements(&into_new_account(&fixture, statement(1)), TODAY).unwrap();
    let batch = result.batch.unwrap();
    fixture.app.mutate(kontofux_app::change::Change::Ledger, |db| {
        db.transaction_mut(db.transactions.iter().next().unwrap().id).unwrap().checkmark = true;
    });

    let (removal, undo) = fixture.app.remove_import(batch).unwrap().unwrap();

    assert_eq!((removal.removed.len(), removal.kept(), undo), (0, 1, None));
    assert!(fixture.app.remove_import(4242).is_none(), "no such import");
}

#[test]
fn a_possible_duplicate_the_user_skips_is_not_imported() {
    let fixture = Fixture::unlocked("import-possible");
    fixture.app.import_statements(&into_new_account(&fixture, statement(1)), TODAY).unwrap();
    let id = giro(&fixture);
    // The same rent, made by hand: no reference or text ties them.
    let by_hand = Transaction {
        counterparty: "Landlord".into(),
        purpose: "Miete".into(),
        ..statement(1).transactions[0].clone()
    };
    fixture.app.mutate(kontofux_app::change::Change::Ledger, |db| {
        db.add_transaction(id, Transaction { booking_date: Date::new(2026, 11, 20).unwrap(), ..by_hand }).unwrap()
    });
    let mut plan = ImportPlan { targets: vec![Target::Existing(id)], ..into_new_account(&fixture, statement(0)) };
    let mut later = statement(1);
    later.transactions[0].purpose = "rent December".into();
    later.transactions[0].booking_date = Date::new(2026, 11, 21).unwrap();
    later.transactions[0].provenance.source = kontofux_core::TransactionSource::FileImport(ImportFormat::Camt);
    plan.statements = vec![later];
    let snapshot = fixture.app.with_database(|db| db.account_snapshot(id)).flatten().unwrap();
    let preview = kontofux_app::import_dialog::preview_import(
        &mut { snapshot },
        &[(0, plan.statements[0].clone())],
        id,
        &plan.decisions,
        TODAY,
        kontofux_core::Timestamp(0),
    );
    let [candidate] = preview.possible_duplicates[..] else { panic!("{:?}", preview.possible_duplicates) };
    plan.decisions.decide(&candidate, DuplicateDecision::Skip);

    let (result, _) = fixture.app.import_statements(&plan, TODAY).unwrap();

    assert_eq!((result.summary.imported, result.summary.left_out), (0, 1));
    assert!(!purposes(&fixture).contains(&"rent December".to_owned()));
    let recorded = fixture.app.with_database(|db| db.import_batch(result.batch.unwrap()).cloned()).flatten().unwrap();
    assert_eq!(recorded.counts.skipped, 1);
}

#[test]
fn removing_an_import_backs_up_first() {
    let fixture = Fixture::unlocked("import-remove-backup");
    let (result, _) = fixture.app.import_statements(&into_new_account(&fixture, statement(2)), TODAY).unwrap();
    let wait_for = |count: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while backups(&fixture) < count {
            assert!(std::time::Instant::now() < deadline, "no backup");
            fixture.host.run_ready();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(1);

    fixture.app.remove_import(result.batch.unwrap()).unwrap().unwrap();

    wait_for(2);
    assert_eq!(purposes(&fixture), Vec::<String>::new());
}

#[test]
fn handing_an_import_s_entries_over_to_a_later_one_can_be_undone() {
    let fixture = Fixture::unlocked("import-hand-over");
    let (first, _) = fixture.app.import_statements(&into_new_account(&fixture, statement(2)), TODAY).unwrap();
    let again =
        ImportPlan { targets: vec![Target::Existing(giro(&fixture))], ..into_new_account(&fixture, statement(2)) };
    let (second, _) = fixture.app.import_statements(&again, TODAY).unwrap();

    let (removal, undo) = fixture.app.remove_import(first.batch.unwrap()).unwrap().unwrap();

    assert_eq!((removal.removed.len(), removal.also_imported.len()), (0, 2));
    let named =
        |fixture: &Fixture| fixture.app.with_database(|db| db.transactions_of_import(second.batch.unwrap())).unwrap();
    assert_eq!(named(&fixture), 2);
    assert_eq!(fixture.app.undo(undo.expect("a change")), UndoOutcome::Restored);
    assert_eq!(named(&fixture), 0);
}

/// A table file's rows, mapped, imported with its mapping saved as a
/// profile: one change, so one undo takes back the entries and the profile;
/// deleting a profile is undone by itself.
#[test]
fn a_table_s_profile_is_saved_with_its_import_and_undone_with_it() {
    use kontofux_app::import_dialog::ProfileSave;
    use kontofux_app::import_table::TableImport;
    use kontofux_banking::{Dialect, EncodingSource, ReadHints, TableRead, TableRow};
    use kontofux_core::import_profile::{Delimiter, TextEncoding};

    let fixture = Fixture::unlocked("import-table");
    let rows =
        [["Buchungstag", "Empfänger", "Betrag"], ["01.12.2026", "REWE", "-54,10"], ["02.12.2026", "Lohn", "2.500,00"]];
    let table = TableRead {
        encoding: TextEncoding::Utf8,
        encoding_source: EncodingSource::ValidUtf8,
        dialect: Dialect { delimiter: Delimiter::Semicolon, quoted: true },
        delimiter_requested: false,
        candidates: vec![],
        rows: rows.iter().map(|cells| TableRow::from_cells(cells.iter())).collect(),
    };
    let import = TableImport::new(table, ReadHints::default(), &[], None, TODAY);
    assert_eq!(import.problem(), None);
    let mapped = import.job().run().unwrap();
    assert_eq!(mapped.statement.transactions.len(), 2);
    let mut plan = into_new_account(&fixture, mapped.statement);
    plan.file = ImportRecord { file_name: "umsaetze.csv".into(), format: ImportFormat::Csv, profile: None };
    plan.profile = import.profile_save(true, "My Bank").unwrap();
    assert!(matches!(plan.profile, Some(ProfileSave::New(_))));

    let (result, undo) = fixture.app.import_statements(&plan, TODAY).unwrap();

    assert_eq!(result.summary.imported, 2);
    let saved = fixture.app.with_database(|db| db.import_profiles().to_vec()).unwrap();
    assert_eq!(saved.iter().map(|s| s.profile.name.as_str()).collect::<Vec<_>>(), ["My Bank"]);
    assert_eq!(saved[0].last_account, Some(giro(&fixture)));
    assert_eq!(fixture.app.undo(undo.unwrap()), UndoOutcome::Restored);
    assert!(fixture.app.with_database(|db| db.import_profiles().is_empty()).unwrap());

    // A profile added from a file, then deleted and the deletion undone.
    let name = fixture.app.add_import_profile(saved[0].profile.clone()).unwrap();
    let again = fixture.app.add_import_profile(saved[0].profile.clone()).unwrap();
    assert_eq!((name.as_str(), again.as_str()), ("My Bank", "My Bank 2"));
    let id = fixture.app.with_database(|db| db.import_profiles()[0].id).unwrap();
    let token = fixture.app.delete_import_profile(id).expect("deleted");
    assert_eq!(fixture.app.with_database(|db| db.import_profiles().len()).unwrap(), 1);
    assert_eq!(fixture.app.undo(token), UndoOutcome::Restored);
    assert_eq!(fixture.app.with_database(|db| db.import_profiles().len()).unwrap(), 2);
    assert!(fixture.app.delete_import_profile(4242).is_none());
}
