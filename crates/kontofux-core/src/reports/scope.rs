/* scope.rs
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

// Report scopes (design: docs/architecture.md, "Reports engine"): what the sidebar
// selects (all accounts, a group or one account) decides which accounts a
// report covers and which report cycle (period mode) it follows. An
// account follows its group's cycle and a group that of all accounts,
// unless they have their own (`ReportSettings::scope_periods`).

use super::model::{PeriodMode, PeriodOwner};
use crate::Database;

/// What a report covers: the sidebar's selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ReportScope {
    /// All accounts.
    #[default]
    All,
    /// The accounts of a group, by id (none for an unknown group).
    Group(u64),
    /// One account, by id.
    Account(u64),
}

impl ReportScope {
    /// Who holds this scope's own report cycle: `None` for all accounts,
    /// whose cycle is `ReportSettings::period`.
    pub fn owner(self) -> Option<PeriodOwner> {
        match self {
            ReportScope::All => None,
            ReportScope::Group(id) => Some(PeriodOwner::Group(id)),
            ReportScope::Account(id) => Some(PeriodOwner::Account(id)),
        }
    }
}

/// Where a scope's report cycle comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodSource {
    /// The scope's own setting (always for all accounts).
    Own,
    /// The account follows its group, by id.
    Group(u64),
    /// The group or account follows all accounts.
    AllAccounts,
}

/// The report cycle a scope follows, and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopePeriodMode {
    pub mode: PeriodMode,
    pub source: PeriodSource,
}

impl Database {
    /// The report cycle of `scope`: its own, else (for an account) its
    /// group's, else that of all accounts.
    pub fn scope_period_mode(&self, scope: ReportScope) -> ScopePeriodMode {
        let settings = &self.report_settings;
        let own = |owner: PeriodOwner| settings.scope_periods.iter().find(|p| p.owner == owner).map(|p| p.mode);
        let all = ScopePeriodMode { mode: settings.period, source: PeriodSource::AllAccounts };
        match scope {
            ReportScope::All => ScopePeriodMode { mode: settings.period, source: PeriodSource::Own },
            ReportScope::Group(id) => {
                own(PeriodOwner::Group(id)).map_or(all, |mode| ScopePeriodMode { mode, source: PeriodSource::Own })
            }
            ReportScope::Account(id) => {
                if let Some(mode) = own(PeriodOwner::Account(id)) {
                    return ScopePeriodMode { mode, source: PeriodSource::Own };
                }
                self.group_of_account(id)
                    .and_then(|group| {
                        let mode = own(PeriodOwner::Group(group))?;
                        Some(ScopePeriodMode { mode, source: PeriodSource::Group(group) })
                    })
                    .unwrap_or(all)
            }
        }
    }

    /// The id of the group holding account `id`.
    pub(crate) fn group_of_account(&self, id: u64) -> Option<u64> {
        self.account_groups.iter().find(|group| group.accounts.iter().any(|a| a.id == id)).map(|group| group.id)
    }

    /// Whether `owner` (a group or an account) exists.
    pub(crate) fn period_owner_exists(&self, owner: PeriodOwner) -> bool {
        match owner {
            PeriodOwner::Group(id) => self.account_groups.iter().any(|group| group.id == id),
            PeriodOwner::Account(id) => self.account(id).is_some(),
        }
    }

    /// Forgets the report cycles of groups and accounts that no longer
    /// exist.
    pub(crate) fn prune_scope_periods(&mut self) {
        let mut periods = std::mem::take(&mut self.report_settings.scope_periods);
        periods.retain(|period| self.period_owner_exists(period.owner));
        self.report_settings.scope_periods = periods;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::ReportDataError;
    use crate::{AccountType, Currency, Money};

    fn database() -> (Database, u64, u64, u64) {
        let mut database = Database::empty();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let card = database.add_account("Cards", "Card".into(), AccountType::CreditCard, Money::zero(Currency::EUR));
        let group = database.group_of_account(card).unwrap();
        (database, giro, card, group)
    }

    #[test]
    fn accounts_follow_their_group_and_groups_all_accounts_unless_they_have_their_own() {
        let (mut database, giro, card, cards) = database();
        let calendar = PeriodMode::CalendarMonth;
        database.set_period_mode(PeriodMode::Salary).unwrap();
        database.set_scope_period_mode(PeriodOwner::Group(cards), Some(calendar)).unwrap();

        let resolved = |database: &Database, scope| database.scope_period_mode(scope);
        assert_eq!(
            resolved(&database, ReportScope::All),
            ScopePeriodMode { mode: PeriodMode::Salary, source: PeriodSource::Own }
        );
        assert_eq!(
            resolved(&database, ReportScope::Account(giro)),
            ScopePeriodMode { mode: PeriodMode::Salary, source: PeriodSource::AllAccounts }
        );
        assert_eq!(
            resolved(&database, ReportScope::Group(cards)),
            ScopePeriodMode { mode: calendar, source: PeriodSource::Own }
        );
        assert_eq!(
            resolved(&database, ReportScope::Account(card)),
            ScopePeriodMode { mode: calendar, source: PeriodSource::Group(cards) }
        );

        database.set_scope_period_mode(PeriodOwner::Account(card), Some(PeriodMode::FixedDay(15))).unwrap();
        assert_eq!(
            resolved(&database, ReportScope::Account(card)),
            ScopePeriodMode { mode: PeriodMode::FixedDay(15), source: PeriodSource::Own }
        );
        // Following again: the group's.
        database.set_scope_period_mode(PeriodOwner::Account(card), None).unwrap();
        assert_eq!(resolved(&database, ReportScope::Account(card)).source, PeriodSource::Group(cards));
        assert_eq!(database.report_settings().scope_periods.len(), 1);
        // Unknown scopes follow all accounts.
        assert_eq!(resolved(&database, ReportScope::Account(99)).source, PeriodSource::AllAccounts);
    }

    #[test]
    fn a_scope_period_needs_an_existing_owner_and_a_valid_day() {
        let (mut database, giro, _, _) = database();
        assert_eq!(
            database.set_scope_period_mode(PeriodOwner::Account(99), Some(PeriodMode::CalendarMonth)),
            Err(ReportDataError::UnknownAccount)
        );
        assert_eq!(
            database.set_scope_period_mode(PeriodOwner::Group(99), Some(PeriodMode::CalendarMonth)),
            Err(ReportDataError::UnknownGroup)
        );
        assert_eq!(
            database.set_scope_period_mode(PeriodOwner::Account(giro), Some(PeriodMode::FixedDay(29))),
            Err(ReportDataError::InvalidPeriodDay)
        );
        assert!(database.report_settings().scope_periods.is_empty());
    }

    #[test]
    fn removed_accounts_and_groups_lose_their_report_cycle() {
        let (mut database, giro, card, cards) = database();
        database.set_scope_period_mode(PeriodOwner::Account(giro), Some(PeriodMode::CalendarMonth)).unwrap();
        database.set_scope_period_mode(PeriodOwner::Group(cards), Some(PeriodMode::CalendarMonth)).unwrap();

        // The card's group empties and goes.
        assert!(database.move_account_to_group(card, "Bank"));
        assert_eq!(
            database.report_settings().scope_periods.iter().map(|p| p.owner).collect::<Vec<_>>(),
            [PeriodOwner::Account(giro)]
        );
        assert!(database.remove_account(giro));
        assert!(database.report_settings().scope_periods.is_empty());
    }
}
