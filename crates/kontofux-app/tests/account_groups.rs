/* account_groups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The commands behind the account sidebar, driven with the test host of
// `support`.

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use kontofux_app::account_groups::GroupDraft;
use kontofux_app::application::App;
use kontofux_app::change::Change;
use kontofux_app::undo::UndoOutcome;
use kontofux_core::{AccountType, ArrangeError, Currency, GroupNameError, Money};

use support::Fixture;

fn draft(name: &str, show_total: bool) -> GroupDraft {
    GroupDraft { name: name.to_string(), show_total }
}

/// The groups by name, each with its accounts' names, in order.
fn order(app: &App) -> Vec<(String, Vec<String>)> {
    app.with_database(|db| {
        let names = |group: &kontofux_core::AccountGroup| group.accounts.iter().map(|a| a.name.clone()).collect();
        db.account_groups.iter().map(|group| (group.name.clone(), names(group))).collect()
    })
    .expect("unlocked")
}

#[test]
fn a_new_group_is_added_last_with_its_setting() {
    let fixture = Fixture::unlocked("group-new");
    let app = &fixture.app;
    app.mutate(Change::Ledger, |db| {
        db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR))
    });

    let id = app.add_group(&draft(" Savings ", true)).expect("unlocked").expect("added");

    assert_eq!(order(app), [("Bank".into(), vec!["Giro".into()]), ("Savings".into(), vec![])]);
    assert_eq!(app.with_database(|db| db.group(id).unwrap().show_total), Some(true));
    assert_eq!(app.add_group(&draft("Bank", false)), Some(Err(GroupNameError::Taken)));
    assert_eq!(app.add_group(&draft("  ", false)), Some(Err(GroupNameError::Empty)));
    // Nothing but the sidebar shows a group without accounts.
    assert_eq!(fixture.recorder.heard(), ["changed Ledger", "changed Sidebar"]);
}

#[test]
fn editing_a_group_refreshes_the_views_that_name_it_only_if_it_was_renamed() {
    let fixture = Fixture::unlocked("group-edit");
    let app = &fixture.app;
    let id = app.add_group(&draft("Bank", false)).unwrap().unwrap();
    app.add_group(&draft("Other", false)).unwrap().unwrap();

    assert_eq!(app.edit_group(id, &draft("Bank", true)), Some(Ok(())));
    assert_eq!(app.edit_group(id, &draft("My Bank", true)), Some(Ok(())));
    assert_eq!(app.edit_group(id, &draft("Other", false)), Some(Err(GroupNameError::Taken)));
    assert_eq!(app.edit_group(99, &draft("X", false)), Some(Err(GroupNameError::UnknownGroup)));

    assert_eq!(app.with_database(|db| db.group(id).unwrap().clone().show_total), Some(true), "refused: unchanged");
    assert_eq!(order(app)[0].0, "My Bank");
    assert_eq!(fixture.recorder.heard(), ["changed Sidebar", "changed Sidebar", "changed Sidebar", "changed Ledger"]);
}

#[test]
fn a_deleted_group_comes_back_with_undo() {
    let fixture = Fixture::unlocked("group-delete");
    let app = &fixture.app;
    let empty = app.add_group(&draft("Empty", true)).unwrap().unwrap();
    app.mutate(Change::Ledger, |db| {
        db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR))
    });
    let bank = app.with_database(|db| db.account_groups[1].id).unwrap();
    assert_eq!(app.delete_empty_group(bank), Some(Err(ArrangeError::GroupNotEmpty)));

    let deleted = app.delete_empty_group(empty).unwrap().unwrap();

    assert_eq!(deleted.message, "“Empty” deleted");
    assert_eq!(order(app).len(), 1);
    assert_eq!(app.undo(deleted.undo), UndoOutcome::Restored);
    assert_eq!(order(app)[0].0, "Empty", "at its old place");
    assert_eq!(app.with_database(|db| db.group(empty).unwrap().show_total), Some(true));
}

#[test]
fn groups_cannot_be_changed_while_locked() {
    let fixture = Fixture::new("group-locked");
    let app = &fixture.app;
    assert_eq!(app.add_group(&draft("Bank", false)), None);
    assert_eq!(app.edit_group(1, &draft("Bank", false)), None);
    assert_eq!(app.delete_empty_group(1), None);
}
