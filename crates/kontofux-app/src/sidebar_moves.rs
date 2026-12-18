/* sidebar_moves.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Moving accounts and groups in the account sidebar: what a drop at a place
// of the list does and where it is marked, what one step up or down does,
// the commands of `App` that do it, and their texts. Plain functions over
// the groups and the rows' places, so that every case is tested without a
// pointer. The database checks each move again (`Database::place_account`,
// `place_group`): the list may have changed meanwhile.
//
// "All Accounts" always stays first, and every account stays in exactly one
// group.

use kontofux_core::{AccountGroup, ArrangeError, Database};

use crate::account_groups::{group_name_error_text, GroupDraft, Undoable};
use crate::accounts::AccountFilter;
use crate::application::App;
use crate::change::Change;
use crate::i18n::gettext;
use crate::message::UserMessage;

/// A row that can be moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarItem {
    Account(u64),
    /// With its accounts.
    Group(u64),
}

impl SidebarItem {
    /// The item of the row `filter`; `None` for "All Accounts".
    pub fn of(filter: AccountFilter) -> Option<Self> {
        match filter {
            AccountFilter::All => None,
            AccountFilter::Account(id) => Some(SidebarItem::Account(id)),
            AccountFilter::Group(id) => Some(SidebarItem::Group(id)),
        }
    }

    /// Its row.
    pub fn filter(self) -> AccountFilter {
        match self {
            SidebarItem::Account(id) => AccountFilter::Account(id),
            SidebarItem::Group(id) => AccountFilter::Group(id),
        }
    }
}

/// A move of one item. `before` names the account or group it goes before;
/// `None`: after the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarMove {
    Account { id: u64, group: u64, before: Option<u64> },
    Group { id: u64, before: Option<u64> },
}

impl SidebarMove {
    pub fn item(self) -> SidebarItem {
        match self {
            SidebarMove::Account { id, .. } => SidebarItem::Account(id),
            SidebarMove::Group { id, .. } => SidebarItem::Group(id),
        }
    }

    /// Whether the item isn't already at that place of `groups` (and
    /// exists).
    fn changes(self, groups: &[AccountGroup]) -> bool {
        match self {
            SidebarMove::Account { id, group, before } => position_of(groups, id).is_some_and(|(from, index)| {
                let next = groups[from].accounts.get(index + 1).map(|account| account.id);
                groups[from].id != group || (before != Some(id) && before != next)
            }),
            SidebarMove::Group { id, before } => group_index(groups, id).is_some_and(|index| {
                let next = groups.get(index + 1).map(|group| group.id);
                before != Some(id) && before != next
            }),
        }
    }

    fn apply(self, database: &mut Database) -> Result<bool, ArrangeError> {
        match self {
            SidebarMove::Account { id, group, before } => database.place_account(id, group, before),
            SidebarMove::Group { id, before } => database.place_group(id, before),
        }
    }
}

/// The index of the group `id`.
fn group_index(groups: &[AccountGroup], id: u64) -> Option<usize> {
    groups.iter().position(|group| group.id == id)
}

/// The index of the account `id`'s group, and the account's in it.
fn position_of(groups: &[AccountGroup], id: u64) -> Option<(usize, usize)> {
    groups.iter().enumerate().find_map(|(index, group)| {
        group.accounts.iter().position(|account| account.id == id).map(|position| (index, position))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// What moving `item` one step does: past its neighbour, an account at the
/// edge of its group into the neighbouring group (also an empty one). `None`
/// at the very top or bottom.
pub fn step_move(groups: &[AccountGroup], item: SidebarItem, direction: Direction) -> Option<SidebarMove> {
    match item {
        SidebarItem::Account(id) => {
            let (index, position) = position_of(groups, id)?;
            let group = &groups[index];
            let (group, before) = match direction {
                Direction::Up => match position.checked_sub(1) {
                    Some(previous) => (group, Some(group.accounts[previous].id)),
                    None => (&groups[index.checked_sub(1)?], None),
                },
                Direction::Down if position + 1 < group.accounts.len() => {
                    (group, group.accounts.get(position + 2).map(|account| account.id))
                }
                Direction::Down => {
                    let next = groups.get(index + 1)?;
                    (next, next.accounts.first().map(|account| account.id))
                }
            };
            Some(SidebarMove::Account { id, group: group.id, before })
        }
        SidebarItem::Group(id) => {
            let index = group_index(groups, id)?;
            let before = match direction {
                Direction::Up => Some(groups[index.checked_sub(1)?].id),
                Direction::Down => {
                    groups.get(index + 1)?;
                    groups.get(index + 2).map(|group| group.id)
                }
            };
            Some(SidebarMove::Group { id, before })
        }
    }
}

/// Where a row of the list is, in the list's coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowPlace {
    pub filter: AccountFilter,
    pub top: f64,
    pub bottom: f64,
}

/// How a drop is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropMark {
    /// A straight line in the gap where the item lands: above the row
    /// `above`, or below the last row (`None`). The same place has the same
    /// line, whichever of the rows beside it the pointer is over.
    Line {
        above: Option<AccountFilter>,
        /// An account's place (indented like the accounts), not a group's.
        account: bool,
    },
    /// The whole row of this group: into it, as its last account.
    Into(AccountFilter),
}

/// What dropping an item at a place does, and how that is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidebarDrop {
    pub change: SidebarMove,
    pub mark: DropMark,
}

/// What dropping `item` at the height `y` of the list does. `rows` are the
/// list's rows, top to bottom, which show `groups`. `None` where a drop
/// changes nothing: there is no mark there either.
///
/// - An account goes before or after the account row under the pointer (its
///   upper or lower half), or into the group whose row it is dropped on,
///   as the last one.
/// - A group goes before or after the group under the pointer: the upper or
///   lower half of that group's row and its accounts' rows together.
pub fn drop_at(groups: &[AccountGroup], item: SidebarItem, rows: &[RowPlace], y: f64) -> Option<SidebarDrop> {
    let target = row_at(rows, y)?;
    let change = match item {
        SidebarItem::Account(id) => match target.filter {
            AccountFilter::All => return None,
            AccountFilter::Group(group) => {
                let change = SidebarMove::Account { id, group, before: None };
                return change.changes(groups).then_some(SidebarDrop { change, mark: DropMark::Into(target.filter) });
            }
            AccountFilter::Account(over) => {
                let (index, position) = position_of(groups, over)?;
                let group = &groups[index];
                let before = if in_upper_half(target.top, target.bottom, y) {
                    Some(over)
                } else {
                    group.accounts.get(position + 1).map(|account| account.id)
                };
                SidebarMove::Account { id, group: group.id, before }
            }
        },
        SidebarItem::Group(id) => {
            let index = match target.filter {
                AccountFilter::All => return None,
                AccountFilter::Group(over) => group_index(groups, over)?,
                AccountFilter::Account(over) => position_of(groups, over)?.0,
            };
            let over = &groups[index];
            let place = |filter| rows.iter().find(|row| row.filter == filter);
            let first = place(AccountFilter::Group(over.id))?;
            let last = match over.accounts.last() {
                Some(account) => place(AccountFilter::Account(account.id))?,
                None => first,
            };
            let before = if in_upper_half(first.top, last.bottom, y) {
                Some(over.id)
            } else {
                groups.get(index + 1).map(|group| group.id)
            };
            SidebarMove::Group { id, before }
        }
    };
    change.changes(groups).then(|| SidebarDrop { change, mark: line_for(groups, change) })
}

/// The line that marks the place `change` moves an item to: in the gap
/// above the row the item lands before. That is the account `before`, or
/// for the end of a group the next group's row (or the list's end), and
/// for a group the group `before`.
fn line_for(groups: &[AccountGroup], change: SidebarMove) -> DropMark {
    let (above, account) = match change {
        SidebarMove::Account { before: Some(before), .. } => (Some(AccountFilter::Account(before)), true),
        SidebarMove::Account { group, before: None, .. } => {
            let next = group_index(groups, group).and_then(|index| groups.get(index + 1));
            (next.map(|next| AccountFilter::Group(next.id)), true)
        }
        SidebarMove::Group { before, .. } => (before.map(AccountFilter::Group), false),
    };
    DropMark::Line { above, account }
}

/// The height of the middle of a line above the row `above` (`None`: below
/// the last row): in the middle of the gap between that row and the one
/// before it, at the very top or bottom of the first or last row.
/// `None` if there is no such row.
pub fn line_height(rows: &[RowPlace], above: Option<AccountFilter>) -> Option<f64> {
    let Some(above) = above else {
        return rows.last().map(|last| last.bottom);
    };
    let index = rows.iter().position(|row| row.filter == above)?;
    let row = &rows[index];
    Some(match index.checked_sub(1) {
        Some(previous) => f64::midpoint(rows[previous].bottom, row.top),
        None => row.top,
    })
}

/// The row at the height `y`; one just above a gap between rows has the
/// gap. `None` above the first and below the last row.
fn row_at(rows: &[RowPlace], y: f64) -> Option<&RowPlace> {
    if rows.last().is_none_or(|last| y > last.bottom) {
        return None;
    }
    rows.iter().rev().find(|row| row.top <= y)
}

fn in_upper_half(top: f64, bottom: f64, y: f64) -> bool {
    y < f64::midpoint(top, bottom)
}

/// How far from the visible list's edges a dragged row scrolls it.
const SCROLL_ZONE: f64 = 48.0;
/// The speed at the very edge, in pixels per second.
const SCROLL_SPEED: f64 = 900.0;

/// How fast the list scrolls (pixels per second, negative: up) while a row
/// is dragged at `y` of its visible part, `height` high: faster the nearer
/// it is to the upper or lower edge.
pub fn scroll_speed(y: f64, height: f64) -> f64 {
    let zone = SCROLL_ZONE.min(height / 4.0);
    if zone <= 0.0 {
        return 0.0;
    }
    let into = |distance: f64| (1.0 - distance / zone).clamp(0.0, 1.0);
    SCROLL_SPEED * (into(height - y) - into(y))
}

/// A move done, to be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub item: SidebarItem,
    /// For the toast that offers to undo it.
    pub done: Undoable,
    /// Where the item is now, for screen readers.
    pub announcement: String,
}

impl App {
    /// Moves an account or a group. `None` if nothing changed: it is there
    /// already, it or its new place is gone, or the database is locked.
    pub fn move_in_sidebar(&self, change: SidebarMove) -> Option<Moved> {
        // Into another group: scopes and inherited report cycles differ.
        // An order shows in the sidebar only.
        let into_group = self.with_database(|db| match change {
            SidebarMove::Account { id, group, .. } => db.group_of(id).is_some_and(|from| from.id != group),
            SidebarMove::Group { .. } => false,
        })?;
        let kind = if into_group { Change::Ledger } else { Change::Sidebar };
        let moved = self.mutate_with_undo(kind, |db| match change.apply(db) {
            Ok(true) => Ok(()),
            Ok(false) => Err(None),
            Err(error) => Err(Some(error)),
        })?;
        match moved {
            Ok(((), undo)) => self.with_database(|db| moved_text(db, change.item(), into_group)).flatten().map(
                |(message, announcement)| Moved { item: change.item(), done: Undoable { message, undo }, announcement },
            ),
            Err(error) => {
                if let Some(error) = error {
                    log::info!("Nothing was moved in the account list: {error}");
                }
                None
            }
        }
    }

    /// Adds the group `draft` and moves the account `id` into it, as one
    /// change. `None` while locked; the error is for the dialog the group
    /// was entered in.
    pub fn move_to_new_group(&self, id: u64, draft: &GroupDraft) -> Option<Result<Moved, UserMessage>> {
        let moved = self.mutate_with_undo(Change::Ledger, |db| {
            let group = db.add_group(&draft.name).map_err(|error| UserMessage::text(group_name_error_text(error)))?;
            db.set_group_show_total(group, draft.show_total);
            let item = SidebarItem::Account(id);
            match db.place_account(id, group, None) {
                Ok(_) => moved_text(db, item, true),
                Err(_) => None,
            }
            .ok_or_else(|| UserMessage::text(gettext("This account no longer exists.")))
        })?;
        Some(moved.map(|((message, announcement), undo)| Moved {
            item: SidebarItem::Account(id),
            done: Undoable { message, undo },
            announcement,
        }))
    }
}

/// What to say about `item`, just moved (`into_group`: an account into
/// another group): the toast's message, and where it is now.
fn moved_text(database: &Database, item: SidebarItem, into_group: bool) -> Option<(String, String)> {
    let groups = &database.account_groups;
    let (name, group, position, count) = match item {
        SidebarItem::Account(id) => {
            let (index, position) = position_of(groups, id)?;
            let group = &groups[index];
            (&group.accounts[position].name, Some(&group.name), position, group.accounts.len())
        }
        SidebarItem::Group(id) => {
            let index = group_index(groups, id)?;
            (&groups[index].name, None, index, groups.len())
        }
    };
    // The names are the user's: filled in last, so that one that looks like
    // a placeholder stays as it is.
    let fill = |text: String| {
        let text = text.replace("{n}", &(position + 1).to_string()).replace("{count}", &count.to_string());
        fill_names(&text, name, group.map_or("", String::as_str))
    };
    let message = if into_group {
        // Translators: {name} is an account's name, {group} an account group's.
        gettext("“{name}” moved to “{group}”")
    } else {
        // Translators: {name} is an account's or an account group's name.
        gettext("“{name}” moved")
    };
    let announcement = match item {
        // Translators: said by a screen reader after moving an account in
        // the account list, e.g. "Giro, 2 of 3 in Savings".
        SidebarItem::Account(_) => gettext("{name}, {n} of {count} in {group}"),
        // Translators: said by a screen reader after moving an account group
        // in the account list, e.g. "Savings, group 2 of 3".
        SidebarItem::Group(_) => gettext("{name}, group {n} of {count}"),
    };
    Some((fill(message), fill(announcement)))
}

/// `text` with `{name}` and `{group}` replaced in one pass.
fn fill_names(text: &str, name: &str, group: &str) -> String {
    let mut filled = String::with_capacity(text.len() + name.len() + group.len());
    for (index, part) in text.split("{name}").enumerate() {
        if index > 0 {
            filled.push_str(name);
        }
        filled.push_str(&part.replace("{group}", group));
    }
    filled
}

#[cfg(test)]
mod tests {
    use kontofux_core::{AccountType, Currency, Money};

    use super::*;

    /// Groups 1 (accounts 1, 2, 3), 2 (empty) and 3 (account 4).
    fn sample() -> Database {
        let mut db = Database::default();
        let mut add =
            |group, name: &str| db.add_account(group, name.into(), AccountType::Checking, Money::zero(Currency::EUR));
        assert_eq!([add("Bank", "Giro"), add("Bank", "Savings"), add("Bank", "Card")], [1, 2, 3]);
        assert_eq!(db.add_group("Empty"), Ok(2));
        assert_eq!(db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR)), 4);
        assert_eq!(db.account_groups.iter().map(|group| group.id).collect::<Vec<_>>(), [1, 2, 3]);
        db
    }

    fn account(id: u64, group: u64, before: Option<u64>) -> Option<SidebarMove> {
        Some(SidebarMove::Account { id, group, before })
    }

    fn group(id: u64, before: Option<u64>) -> Option<SidebarMove> {
        Some(SidebarMove::Group { id, before })
    }

    #[test]
    fn a_step_passes_the_neighbour_and_crosses_the_edges_of_groups() {
        use Direction::{Down, Up};
        use SidebarItem::{Account, Group};
        let db = sample();
        for (item, direction, expected) in [
            (Account(1), Up, None),
            (Account(1), Down, account(1, 1, Some(3))),
            (Account(2), Up, account(2, 1, Some(1))),
            (Account(2), Down, account(2, 1, None)),
            (Account(3), Down, account(3, 2, None)),
            (Account(4), Up, account(4, 2, None)),
            (Account(4), Down, None),
            (Group(1), Up, None),
            (Group(1), Down, group(1, Some(3))),
            (Group(2), Up, group(2, Some(1))),
            (Group(2), Down, group(2, None)),
            (Group(3), Down, None),
            (Account(99), Up, None),
            (Group(99), Down, None),
        ] {
            assert_eq!(step_move(&db.account_groups, item, direction), expected, "{item:?} {direction:?}");
        }
    }

    /// The keys reach every place: stepping down from the top, an account
    /// passes every place of every group once, and back up the same ones.
    #[test]
    fn steps_lead_through_every_place_and_back() {
        let mut db = sample();
        let item = SidebarItem::Account(1);
        let place = |db: &Database| position_of(&db.account_groups, 1).unwrap();
        let mut walk = |direction| {
            let mut places = vec![place(&db)];
            while let Some(step) = step_move(&db.account_groups, item, direction) {
                assert!(step.changes(&db.account_groups));
                assert_eq!(step.apply(&mut db), Ok(true));
                places.push(place(&db));
                assert!(places.len() < 20, "never ends: {places:?}");
            }
            places
        };

        let down = walk(Direction::Down);
        let mut up = walk(Direction::Up);

        assert_eq!(down, [(0, 0), (0, 1), (0, 2), (1, 0), (2, 0), (2, 1)]);
        up.reverse();
        assert_eq!(up, down);
    }

    /// The rows of `db`, each 10 high with a gap of 2 below it: "All
    /// Accounts" at 0, group 1 at 12, accounts 1 to 3 at 24, 36 and 48,
    /// group 2 at 60, group 3 at 72, account 4 at 84 (to 94).
    fn rows(db: &Database) -> Vec<RowPlace> {
        let accounts = |group: &AccountGroup| group.accounts.iter().map(|a| a.id).collect::<Vec<_>>();
        let filters = db.account_groups.iter().flat_map(|group| {
            [AccountFilter::Group(group.id)].into_iter().chain(accounts(group).into_iter().map(AccountFilter::Account))
        });
        let tops = (0..).map(|index| f64::from(index) * 12.0);
        [AccountFilter::All]
            .into_iter()
            .chain(filters)
            .zip(tops)
            .map(|(filter, top)| RowPlace { filter, top, bottom: top + 10.0 })
            .collect()
    }

    /// A line above `row` (`None`: at the end), at an account's place.
    fn account_line(row: Option<AccountFilter>) -> DropMark {
        DropMark::Line { above: row, account: true }
    }

    /// A line above `row` (`None`: at the end), at a group's place.
    fn group_line(row: Option<AccountFilter>) -> DropMark {
        DropMark::Line { above: row, account: false }
    }

    #[test]
    fn an_account_drops_beside_accounts_and_into_groups() {
        use AccountFilter::{Account, Group};
        let db = sample();
        let rows = rows(&db);
        // (dragged, y, the move, its mark)
        for (id, y, change, mark) in [
            (4, 24.0, account(4, 1, Some(1)), account_line(Some(Account(1)))),
            (4, 28.9, account(4, 1, Some(1)), account_line(Some(Account(1)))),
            (4, 29.0, account(4, 1, Some(2)), account_line(Some(Account(2)))),
            // The gap below a row belongs to it.
            (4, 35.0, account(4, 1, Some(2)), account_line(Some(Account(2)))),
            (4, 36.0, account(4, 1, Some(2)), account_line(Some(Account(2)))),
            // The end of a group: above the next group's row.
            (4, 57.0, account(4, 1, None), account_line(Some(Group(2)))),
            (4, 12.0, account(4, 1, None), DropMark::Into(Group(1))),
            (4, 69.0, account(4, 2, None), DropMark::Into(Group(2))),
            (1, 72.0, account(1, 3, None), DropMark::Into(Group(3))),
            // The end of the last group: below the last row.
            (1, 90.0, account(1, 3, None), account_line(None)),
            // Within its own group; onto the group's row: last in it.
            (1, 48.0, account(1, 1, Some(3)), account_line(Some(Account(3)))),
            (3, 25.0, account(3, 1, Some(1)), account_line(Some(Account(1)))),
            (1, 15.0, account(1, 1, None), DropMark::Into(Group(1))),
        ] {
            let drop = drop_at(&db.account_groups, SidebarItem::Account(id), &rows, y);
            assert_eq!(drop, Some(SidebarDrop { change: change.unwrap(), mark }), "account {id} at {y}");
        }
    }

    #[test]
    fn a_group_drops_before_or_after_the_whole_group_under_the_pointer() {
        use AccountFilter::Group;
        let db = sample();
        let rows = rows(&db);
        for (id, y, change, mark) in [
            // Group 1 with its accounts is at 12 to 58: its middle is 35.
            (3, 12.0, group(3, Some(1)), group_line(Some(Group(1)))),
            (3, 34.9, group(3, Some(1)), group_line(Some(Group(1)))),
            (3, 35.0, group(3, Some(2)), group_line(Some(Group(2)))),
            (3, 58.0, group(3, Some(2)), group_line(Some(Group(2)))),
            (3, 60.0, group(3, Some(2)), group_line(Some(Group(2)))),
            (1, 66.0, group(1, Some(3)), group_line(Some(Group(3)))),
            (1, 90.0, group(1, None), group_line(None)),
            (2, 93.0, group(2, None), group_line(None)),
            (2, 20.0, group(2, Some(1)), group_line(Some(Group(1)))),
        ] {
            let drop = drop_at(&db.account_groups, SidebarItem::Group(id), &rows, y);
            assert_eq!(drop, Some(SidebarDrop { change: change.unwrap(), mark }), "group {id} at {y}");
        }
    }

    /// The line doesn't jump between the two rows of a gap: one place, one
    /// line, wherever the pointer is (a group's highlighted row says "last
    /// in it" too, in its own way).
    #[test]
    fn every_place_has_one_mark_wherever_it_is_dropped() {
        let db = sample();
        let rows = rows(&db);
        let items = [1, 2, 3, 4].map(SidebarItem::Account).into_iter().chain([1, 2, 3].map(SidebarItem::Group));
        for item in items {
            let mut marks: Vec<(SidebarMove, DropMark)> = Vec::new();
            for y in (0..960).map(|tenth| f64::from(tenth) / 10.0) {
                let Some(drop) = drop_at(&db.account_groups, item, &rows, y) else { continue };
                if matches!(drop.mark, DropMark::Into(_)) {
                    continue;
                }
                match marks.iter().find(|(change, _)| *change == drop.change) {
                    Some((_, mark)) => assert_eq!(*mark, drop.mark, "{item:?} at {y}"),
                    None => marks.push((drop.change, drop.mark)),
                }
            }
            let lines: Vec<DropMark> = marks.iter().map(|(_, mark)| *mark).collect();
            let mut distinct = lines.clone();
            distinct.dedup();
            assert_eq!(distinct.len(), lines.len(), "{item:?}: another place, another mark: {marks:?}");
        }
    }

    #[test]
    fn a_line_is_in_the_middle_of_its_gap_or_at_the_list_s_edge() {
        use AccountFilter::{Account, All, Group};
        let rows = rows(&sample());
        assert_eq!(line_height(&rows, Some(Group(1))), Some(11.0), "between All Accounts and group 1");
        assert_eq!(line_height(&rows, Some(Account(2))), Some(35.0));
        assert_eq!(line_height(&rows, Some(All)), Some(0.0), "the first row");
        assert_eq!(line_height(&rows, None), Some(94.0), "below the last row");
        assert_eq!(line_height(&rows, Some(Account(99))), None);
        assert_eq!(line_height(&[], None), None);
    }

    #[test]
    fn a_drop_that_changes_nothing_is_none() {
        use SidebarItem::{Account, Group};
        let db = sample();
        let rows = rows(&db);
        for (item, y, why) in [
            (Account(1), 5.0, "All Accounts"),
            (Group(2), 5.0, "All Accounts"),
            (Account(1), -1.0, "above the list"),
            (Account(1), 94.1, "below the last row"),
            (Group(1), 200.0, "below the last row"),
            (Account(2), 36.0, "itself, upper half"),
            (Account(2), 44.0, "itself, lower half"),
            (Account(2), 33.0, "right after the one before it"),
            (Account(2), 48.0, "right before the one after it"),
            (Account(3), 12.0, "its own group, where it is the last"),
            (Account(4), 72.0, "its own group, where it is the only one"),
            (Group(1), 12.0, "its own row"),
            (Group(1), 50.0, "its own account"),
            (Group(1), 60.0, "right before the next group"),
            (Group(2), 57.0, "right after the group before it"),
            (Account(99), 24.0, "gone"),
            (Group(99), 24.0, "gone"),
        ] {
            assert_eq!(drop_at(&db.account_groups, item, &rows, y), None, "{item:?} at {y}: {why}");
        }
        assert_eq!(drop_at(&db.account_groups, Account(1), &[], 0.0), None, "no rows");
    }

    /// Whatever is dropped wherever: the item ends up where the line is,
    /// or last in the marked group.
    #[test]
    fn every_drop_puts_the_item_where_the_mark_is() {
        let db = sample();
        let rows_before = rows(&db);
        let items = [1, 2, 3, 4].map(SidebarItem::Account).into_iter().chain([1, 2, 3].map(SidebarItem::Group));
        let mut drops = 0;
        for item in items {
            for y in 0..100 {
                let Some(drop) = drop_at(&db.account_groups, item, &rows_before, f64::from(y)) else { continue };
                drops += 1;
                let mut moved = db.clone();
                assert_eq!(drop.change.apply(&mut moved), Ok(true), "{item:?} at {y}");
                let after: Vec<AccountFilter> = rows(&moved).iter().map(|row| row.filter).collect();
                let at = |filter| after.iter().position(|row| *row == filter).unwrap();
                let placed = at(item.filter());
                // A moved group's rows: its own and its accounts'.
                let length = match item {
                    SidebarItem::Account(_) => 1,
                    SidebarItem::Group(id) => 1 + db.group(id).unwrap().accounts.len(),
                };
                match drop.mark {
                    DropMark::Line { above: Some(row), account } => {
                        assert_eq!(placed + length, at(row), "{item:?} at {y}");
                        assert_eq!(account, matches!(item, SidebarItem::Account(_)), "{item:?} at {y}");
                    }
                    DropMark::Line { above: None, .. } => assert_eq!(placed + length, after.len(), "{item:?} at {y}"),
                    DropMark::Into(row) => {
                        let SidebarItem::Account(id) = item else { panic!("{item:?} into a group") };
                        let group = moved.group_of(id).unwrap();
                        assert_eq!(AccountFilter::Group(group.id), row, "{item:?} at {y}");
                        assert_eq!(group.accounts.last().unwrap().id, id, "{item:?} at {y}");
                    }
                }
            }
        }
        assert!(drops > 300, "{drops}");
    }

    #[test]
    fn a_drag_near_an_edge_scrolls_faster_the_nearer_it_is() {
        let speed = |y| scroll_speed(y, 600.0);
        assert_eq!((speed(48.0), speed(300.0), speed(552.0)), (0.0, 0.0, 0.0));
        assert_eq!((speed(0.0), speed(600.0)), (-SCROLL_SPEED, SCROLL_SPEED));
        assert_eq!((speed(-50.0), speed(700.0)), (-SCROLL_SPEED, SCROLL_SPEED), "outside: no faster");
        assert!(speed(10.0) < speed(30.0) && speed(30.0) < 0.0);
        assert!(speed(590.0) > speed(570.0) && speed(570.0) > 0.0);
        assert_eq!(scroll_speed(40.0, 80.0), 0.0, "a low list has a middle, too");
        assert_eq!(scroll_speed(0.0, 0.0), 0.0);
    }

    /// `changes` says what the database would do.
    #[test]
    fn a_move_to_the_place_an_item_has_is_no_change() {
        let db = sample();
        let (accounts, groups) = ([1, 2, 3, 4], [1, 2, 3]);
        let places = |ids: &[u64]| ids.iter().copied().map(Some).chain([None]).collect::<Vec<_>>();
        let mut moves = Vec::new();
        for id in accounts {
            for group in &db.account_groups {
                let there: Vec<u64> = group.accounts.iter().map(|account| account.id).collect();
                moves.extend(places(&there).into_iter().map(|before| SidebarMove::Account {
                    id,
                    group: group.id,
                    before,
                }));
            }
        }
        for id in groups {
            moves.extend(places(&groups).into_iter().map(|before| SidebarMove::Group { id, before }));
        }
        assert_eq!(moves.len(), 4 * (4 + 1 + 2) + 3 * 4);
        for change in moves {
            assert_eq!(change.apply(&mut db.clone()), Ok(change.changes(&db.account_groups)), "{change:?}");
        }
    }

    #[test]
    fn a_move_is_told_with_the_new_place() {
        let db = sample();
        assert_eq!(
            moved_text(&db, SidebarItem::Account(2), false),
            Some(("“Savings” moved".into(), "Savings, 2 of 3 in Bank".into()))
        );
        assert_eq!(
            moved_text(&db, SidebarItem::Account(4), true),
            Some(("“Cash” moved to “Wallet”".into(), "Cash, 1 of 1 in Wallet".into()))
        );
        assert_eq!(
            moved_text(&db, SidebarItem::Group(3), false),
            Some(("“Wallet” moved".into(), "Wallet, group 3 of 3".into()))
        );
        assert_eq!(moved_text(&db, SidebarItem::Group(99), false), None);
    }

    #[test]
    fn names_that_look_like_placeholders_stay_as_they_are() {
        assert_eq!(fill_names("“{name}” moved to “{group}”", "{group}", "{name}"), "“{group}” moved to “{name}”");
    }
}
