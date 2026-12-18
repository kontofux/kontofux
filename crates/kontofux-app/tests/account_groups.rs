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
use kontofux_app::sidebar_moves::{SidebarItem, SidebarMove};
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

/// A move while the deletion's toast still shows: its "Undo" explains why
/// it can't, instead of doing nothing.
#[test]
fn undoing_a_deletion_after_a_move_says_it_is_outdated_and_keeps_the_move_undoable() {
    let fixture = Fixture::unlocked("group-delete-then-move");
    let app = &fixture.app;
    let ([bank, wallet], _) = arranged(&fixture);
    let empty = app.add_group(&draft("Empty", false)).unwrap().unwrap();
    let deleted = app.delete_empty_group(empty).unwrap().unwrap();
    let moved = app.move_in_sidebar(SidebarMove::Group { id: wallet, before: Some(bank) }).unwrap();

    assert_eq!(app.undo(deleted.undo), UndoOutcome::Outdated);
    assert_eq!(app.undo(moved.done.undo), UndoOutcome::Restored);
    assert!(order(app).iter().all(|(name, _)| name != "Empty"), "still deleted");
}

#[test]
fn groups_cannot_be_changed_while_locked() {
    let fixture = Fixture::new("group-locked");
    let app = &fixture.app;
    assert_eq!(app.add_group(&draft("Bank", false)), None);
    assert_eq!(app.edit_group(1, &draft("Bank", false)), None);
    assert_eq!(app.delete_empty_group(1), None);
    assert_eq!(app.move_in_sidebar(SidebarMove::Group { id: 1, before: None }), None);
    assert_eq!(app.move_to_new_group(1, &draft("Bank", false)), None);
}

/// Groups "Bank" (Giro, Savings) and "Wallet" (empty), made unheard; the
/// ids of the groups and accounts.
fn arranged(fixture: &Fixture) -> ([u64; 2], [u64; 2]) {
    let ids = fixture
        .app
        .mutate(Change::Ledger, |db| {
            let mut add =
                |name: &str| db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR));
            let accounts = [add("Giro"), add("Savings")];
            let wallet = db.add_group("Wallet").unwrap();
            ([db.account_groups[0].id, wallet], accounts)
        })
        .expect("unlocked");
    fixture.recorder.forget();
    ids
}

#[test]
fn a_new_order_shows_in_the_sidebar_only_and_can_be_undone() {
    let fixture = Fixture::unlocked("move-order");
    let app = &fixture.app;
    let ([bank, wallet], [giro, savings]) = arranged(&fixture);

    let moved = app.move_in_sidebar(SidebarMove::Account { id: savings, group: bank, before: Some(giro) }).unwrap();
    assert_eq!(moved.done.message, "“Savings” moved");
    assert_eq!(moved.announcement, "Savings, 1 of 2 in Bank");
    assert_eq!(order(app)[0].1, ["Savings", "Giro"]);

    let moved = app.move_in_sidebar(SidebarMove::Group { id: wallet, before: Some(bank) }).unwrap();
    assert_eq!(moved.announcement, "Wallet, group 1 of 2");
    assert_eq!(fixture.recorder.heard(), ["changed Sidebar", "changed Sidebar"]);

    assert_eq!(app.undo(moved.done.undo), UndoOutcome::Restored);
    assert_eq!(order(app), [("Bank".into(), vec!["Savings".into(), "Giro".into()]), ("Wallet".into(), vec![])]);
}

#[test]
fn a_move_into_another_group_changes_what_every_view_shows() {
    let fixture = Fixture::unlocked("move-group");
    let app = &fixture.app;
    let ([_, wallet], [giro, _]) = arranged(&fixture);

    let moved = app.move_in_sidebar(SidebarMove::Account { id: giro, group: wallet, before: None }).unwrap();

    assert_eq!(moved.item, SidebarItem::Account(giro));
    assert_eq!(moved.done.message, "“Giro” moved to “Wallet”");
    assert_eq!(moved.announcement, "Giro, 1 of 1 in Wallet");
    assert_eq!(fixture.recorder.heard(), ["changed Ledger"]);
}

/// A drop at the item's own place, or at one a sync or another window
/// removed meanwhile.
#[test]
fn a_move_that_changes_nothing_is_not_told_saved_or_undoable() {
    let fixture = Fixture::unlocked("move-nothing");
    let app = &fixture.app;
    let ([bank, wallet], [giro, savings]) = arranged(&fixture);
    let earlier = app.move_in_sidebar(SidebarMove::Group { id: wallet, before: Some(bank) }).unwrap();
    let before = app.database().unwrap();
    fixture.recorder.forget();

    for change in [
        SidebarMove::Account { id: giro, group: bank, before: Some(savings) },
        SidebarMove::Account { id: giro, group: 99, before: None },
        SidebarMove::Account { id: 99, group: bank, before: None },
        SidebarMove::Account { id: giro, group: wallet, before: Some(savings) },
        SidebarMove::Group { id: bank, before: Some(99) },
    ] {
        assert_eq!(app.move_in_sidebar(change), None, "{change:?}");
    }

    assert_eq!(app.database().unwrap(), before);
    assert!(fixture.recorder.heard().is_empty());
    assert_eq!(app.undo(earlier.done.undo), UndoOutcome::Restored, "the move before can still be undone");
}

#[test]
fn moving_into_a_new_group_is_one_change() {
    let fixture = Fixture::unlocked("move-new-group");
    let app = &fixture.app;
    let (_, [giro, _]) = arranged(&fixture);

    let refused = app.move_to_new_group(giro, &draft("Wallet", false)).unwrap().unwrap_err();
    assert_eq!(refused.body, "A group with this name already exists.");
    assert!(app.move_to_new_group(99, &draft("Cash", false)).unwrap().is_err(), "the account is gone");
    assert_eq!(order(app).len(), 2, "no group is left behind");
    assert!(fixture.recorder.heard().is_empty());

    let moved = app.move_to_new_group(giro, &draft("Cash", true)).unwrap().unwrap();

    assert_eq!(moved.done.message, "“Giro” moved to “Cash”");
    assert_eq!(order(app)[2], ("Cash".into(), vec!["Giro".into()]));
    assert_eq!(app.undo(moved.done.undo), UndoOutcome::Restored);
    assert_eq!(order(app).len(), 2, "the group goes with the move");
    assert_eq!(order(app)[0].1, ["Giro", "Savings"]);
}
