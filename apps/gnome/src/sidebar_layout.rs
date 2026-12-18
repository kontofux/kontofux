use kontofux_app::accounts::AccountFilter;
/* sidebar_layout.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Where the account sidebar's rows go: their order and their depth, and how
// far a depth is indented. GTK-free, so the layout is tested without a
// display; `accounts.rs` builds the rows from it.
//
// "All Accounts" and the groups are at depth 0, an account one step deeper
// under its group. Groups aren't collapsible: the indentation alone shows
// which accounts belong to a group.

/// One row of the sidebar: what selecting it scopes the main view to, and
/// how deep it is in the hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidebarEntry {
    pub(crate) filter: AccountFilter,
    pub(crate) depth: u8,
}

/// The width of one indentation step, in pixels. The row's own spacing
/// between prefix and title comes on top of it.
const INDENT_STEP: i32 = 12;

/// The sidebar's rows, top to bottom: "All Accounts", then every group
/// followed by its accounts, in the order of `groups`. A group without
/// accounts still gets its row.
pub(crate) fn sidebar_layout(groups: &[kontofux_core::AccountGroup]) -> Vec<SidebarEntry> {
    let rows = 1 + groups.iter().map(|group| 1 + group.accounts.len()).sum::<usize>();
    let mut layout = Vec::with_capacity(rows);
    layout.push(SidebarEntry { filter: AccountFilter::All, depth: 0 });
    for group in groups {
        layout.push(SidebarEntry { filter: AccountFilter::Group(group.id), depth: 0 });
        layout.extend(
            group.accounts.iter().map(|account| SidebarEntry { filter: AccountFilter::Account(account.id), depth: 1 }),
        );
    }
    layout
}

/// The width of the empty prefix that indents a row at `depth`, or `None`
/// at depth 0, where a row has no prefix (an empty one would still add the
/// row's spacing).
pub(crate) fn indent_for(depth: u8) -> Option<i32> {
    (depth > 0).then(|| i32::from(depth) * INDENT_STEP)
}

#[cfg(test)]
mod tests {
    use kontofux_core::{AccountType, Currency, Database, Money};

    use super::*;

    fn entry(filter: AccountFilter, depth: u8) -> SidebarEntry {
        SidebarEntry { filter, depth }
    }

    #[test]
    fn groups_and_all_accounts_are_at_the_top_level_and_accounts_one_step_deeper() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        let cash = db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        let (bank, wallet) = (db.account_groups[0].id, db.account_groups[1].id);

        assert_eq!(
            sidebar_layout(&db.account_groups),
            [
                entry(AccountFilter::All, 0),
                entry(AccountFilter::Group(bank), 0),
                entry(AccountFilter::Account(giro), 1),
                entry(AccountFilter::Account(savings), 1),
                entry(AccountFilter::Group(wallet), 0),
                entry(AccountFilter::Account(cash), 1),
            ]
        );
    }

    #[test]
    fn without_groups_only_all_accounts_is_listed() {
        assert_eq!(sidebar_layout(&[]), [entry(AccountFilter::All, 0)]);
    }

    #[test]
    fn a_group_without_accounts_keeps_its_row() {
        let group =
            kontofux_core::AccountGroup { id: 4, name: "Empty".into(), accounts: Vec::new(), show_total: false };
        assert_eq!(sidebar_layout(&[group]), [entry(AccountFilter::All, 0), entry(AccountFilter::Group(4), 0)]);
    }

    #[test]
    fn each_depth_is_indented_one_more_step() {
        for (depth, indent) in [(0, None), (1, Some(INDENT_STEP)), (2, Some(2 * INDENT_STEP))] {
            assert_eq!(indent_for(depth), indent, "depth {depth}");
        }
    }
}
