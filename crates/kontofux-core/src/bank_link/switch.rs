/* bank_link/switch.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! One source per account: switching a Kontofux account from the
//! connection that keeps it up to date to another one (e.g. from a FinTS
//! login to an account service, and back).
//!
//! The switch replaces the account's link in one change: the old
//! connection keeps its other accounts, the new link starts on
//! `AccountLink::source_start`, the day after the last one the old source
//! fetched (or a day the user chooses if it never fetched any). Both
//! histories stay: the new link's syncs leave out the days the old source
//! covered and compare the days just before the switch with the account's
//! bookings (see `crate::sync`, "the source overlap"), so each booking is
//! there once, or marked as a possible duplicate, never silently dropped.
//!
//! A switch is refused for a securities account (account services don't
//! update them) and while an order from the account may still be on its
//! way at the old source: that order would lose its link to the bank.

use std::fmt;

use super::LinkDecision;
use crate::{
    AccountLink, AccountType, BankAccount, Database, Date, LinkError, TrackedStatus, Transaction, TransactionSource,
    POSSIBLE_DUPLICATE_DAYS,
};

/// How many days before a new source's first day its bookings are
/// compared with the account's bookings from the earlier source (banks
/// book late and backdate card payments), and how many days after that
/// day the comparison lasts.
pub const SOURCE_OVERLAP_DAYS: i64 = 10;

/// How many days before those the syncs of a new source read as well: a
/// booking is compared with others up to [`POSSIBLE_DUPLICATE_DAYS`] away,
/// and is only sure to be one of them if the days as far around that one
/// were read too. The entries of these days are never stored.
const SOURCE_OVERLAP_MARGIN_DAYS: i64 = 2 * POSSIBLE_DUPLICATE_DAYS;

/// How many days after a new source's first day the comparison ends at the
/// latest, also where a pending entry from before is still there: holds on
/// a card last up to a month, and one the user changed stays when the bank
/// drops it.
const SOURCE_OVERLAP_PENDING_DAYS: i64 = 30;

/// From which day on a switched account's bookings come from its new
/// source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchStart {
    /// From the day after the last one the earlier source fetched
    /// transactions for: for an account it kept up to date.
    Continue,
    /// From this day: for an account its earlier source never fetched
    /// transactions for (today, or an earlier day for older bookings).
    From(Date),
}

/// Why an account can't switch to another connection now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchRefusal {
    /// No other connection keeps it up to date.
    NotLinkedElsewhere,
    /// A securities account: account services don't update them.
    Depot,
    /// A payment order from it is being sent, or its outcome is unknown.
    PaymentOpen,
    /// The connection that keeps it up to date has an order whose outcome
    /// is in doubt that may be one from this account.
    OrderInDoubt,
}

impl fmt::Display for SwitchRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SwitchRefusal::NotLinkedElsewhere => "no other connection keeps it up to date",
            SwitchRefusal::Depot => "it is a securities account",
            SwitchRefusal::PaymentOpen => "a payment order from it is still open",
            SwitchRefusal::OrderInDoubt => "an order at its connection is in doubt",
        })
    }
}

impl Database {
    /// Whether `link` took its account over from another source and its
    /// syncs still compare the days before that with the account's
    /// bookings: until it has fetched [`SOURCE_OVERLAP_DAYS`] days past its
    /// first day, and as long as pending entries it brought in dated before
    /// that day wait for their bookings, but no longer than
    /// 30 days.
    pub fn in_source_overlap(&self, link: &AccountLink) -> bool {
        let Some(start) = link.source_start else {
            return false;
        };
        let within = |days| link.synced_through.is_none_or(|through| through < start.add_days(days));
        let source = TransactionSource::BankSync { connection_id: link.connection_id };
        let awaits_a_booking = |tx: &Transaction| {
            !tx.status.is_booked()
                && tx.provenance.source == source
                && tx.provenance.origin_account_id.unwrap_or(tx.account_id) == link.account_id
                && tx.booking_date < start
        };
        within(SOURCE_OVERLAP_DAYS)
            || (within(SOURCE_OVERLAP_PENDING_DAYS) && self.transactions.iter().any(awaits_a_booking))
    }

    /// The first day whose bookings `link`'s syncs keep, if it took its
    /// account over from another source: [`SOURCE_OVERLAP_DAYS`] before its
    /// first day while [`Self::in_source_overlap`], its first day after
    /// that. Earlier days are the earlier source's.
    pub fn keeps_bookings_from(&self, link: &AccountLink) -> Option<Date> {
        let start = link.source_start?;
        Some(if self.in_source_overlap(link) { start.add_days(-SOURCE_OVERLAP_DAYS) } else { start })
    }

    /// The first day `link`'s syncs read, if it took its account over from
    /// another source: while [`Self::in_source_overlap`], every sync reads
    /// all the days compared with the account's bookings again, and six
    /// before them, so that the comparison can be sure; after that, never
    /// the days before its first one.
    pub fn reads_bookings_from(&self, link: &AccountLink) -> Option<Date> {
        let first = self.keeps_bookings_from(link)?;
        Some(if self.in_source_overlap(link) { first.add_days(-SOURCE_OVERLAP_MARGIN_DAYS) } else { first })
    }

    /// The booking date of the latest booked transaction of the account
    /// `account_id` that the connection `connection_id` brought in (also
    /// where the user moved it since); `None` without one.
    pub fn latest_booking_from(&self, account_id: u64, connection_id: u64) -> Option<Date> {
        let source = TransactionSource::BankSync { connection_id };
        self.transactions
            .iter()
            .filter(|tx| tx.status.is_booked() && tx.provenance.source == source)
            .filter(|tx| tx.provenance.origin_account_id.unwrap_or(tx.account_id) == account_id)
            .map(|tx| tx.booking_date)
            .max()
    }

    /// The booking date of the latest booked transaction of the account
    /// `account_id` from a bank or a file; `None` without one.
    pub fn latest_booking(&self, account_id: u64) -> Option<Date> {
        self.transactions
            .iter()
            .filter(|tx| tx.status.is_booked() && tx.provenance.source != TransactionSource::Manual)
            .filter(|tx| tx.provenance.origin_account_id.unwrap_or(tx.account_id) == account_id)
            .map(|tx| tx.booking_date)
            .max()
    }

    /// Why the account `account_id` can't switch to the connection
    /// `connection_id` (`None`: one not stored yet, being set up), which
    /// reports it as `remote`; `None` if it can.
    pub fn switch_refusal(
        &self,
        account_id: u64,
        connection_id: Option<u64>,
        remote: &BankAccount,
    ) -> Option<SwitchRefusal> {
        let Some(link) = self.account_link(account_id).filter(|link| Some(link.connection_id) != connection_id) else {
            return Some(SwitchRefusal::NotLinkedElsewhere);
        };
        let depot = self.account(account_id).is_some_and(|account| account.account_type == AccountType::Depot)
            || remote.account_type == Some(AccountType::Depot)
            || link.depot_synced_through.is_some();
        if depot {
            return Some(SwitchRefusal::Depot);
        }
        if self.payment_orders().any(|order| order.account_id() == account_id && order.state().is_open()) {
            return Some(SwitchRefusal::PaymentOpen);
        }
        let in_doubt = self.bank_connection(link.connection_id).is_some_and(|connection| {
            connection.tracked_orders.iter().any(|tracked| {
                // An order the record can't tie to another account counts.
                let elsewhere = tracked
                    .order_ref
                    .and_then(|id| self.payment_order(id))
                    .is_some_and(|order| order.account_id() != account_id);
                matches!(tracked.status, TrackedStatus::InDoubt(_))
                    && !connection.settled_orders.contains(&tracked.entry)
                    && !elsewhere
            })
        });
        in_doubt.then_some(SwitchRefusal::OrderInDoubt)
    }

    /// How a switch of the account `account_id` starts unless the user
    /// chooses otherwise: after its earlier source's last day; if that never
    /// fetched all of a range, from the day it took the account over itself
    /// or the day after its latest booking, whichever is earlier, else
    /// `today` (never later), so no days are left to no source.
    pub fn default_switch_start(&self, account_id: u64, today: Date) -> SwitchStart {
        let Some(link) = self.account_link(account_id) else {
            return SwitchStart::From(today);
        };
        if link.synced_through.is_some() {
            return SwitchStart::Continue;
        }
        let after_latest = self.latest_booking_from(account_id, link.connection_id).map(|day| day.add_days(1));
        let first = [link.source_start, after_latest].into_iter().flatten().min();
        SwitchStart::From(first.unwrap_or(today).min(today))
    }

    /// The first day of the account `account_id`'s bookings from a new
    /// source starting as `start` says; `None` if the account isn't linked
    /// or `start` doesn't fit its earlier source: [`SwitchStart::Continue`]
    /// needs one that fetched transactions and goes on after the later of
    /// its last fetched day and its latest booking (a bank books on the
    /// next business day too), [`SwitchStart::From`] one that never did (a
    /// later day would leave days out, an earlier one fetch the earlier
    /// source's days again).
    pub fn switch_day(&self, account_id: u64, start: SwitchStart) -> Option<Date> {
        let link = self.account_link(account_id)?;
        match (start, link.synced_through) {
            (SwitchStart::Continue, Some(through)) => {
                // A booking dated far ahead (bad data) isn't believed.
                let latest = self.latest_booking_from(account_id, link.connection_id);
                let believed = latest.map(|latest| latest.min(through.add_days(SOURCE_OVERLAP_DAYS)));
                Some(believed.map_or(through, |latest| latest.max(through)).add_days(1))
            }
            (SwitchStart::From(day), None) => Some(day),
            _ => None,
        }
    }

    /// Removes the account `account_id`'s link (its connection keeps its
    /// other accounts) for a switch starting as `start`; the new link's
    /// first day. Only after [`Self::switch_day`] was checked.
    pub(super) fn take_over_link(&mut self, account_id: u64, start: SwitchStart) -> Option<Date> {
        let day = self.switch_day(account_id, start);
        self.account_links.retain(|link| link.account_id != account_id);
        day
    }

    /// Switches the account `account_id` to the connection `connection_id`,
    /// which reports it as `remote`, in one change: its link to the
    /// connection that keeps it up to date now is replaced by one to this
    /// connection, whose bookings start as `start` says (see the module
    /// documentation). Switching back is the same. Changes nothing on
    /// error: [`LinkError::SwitchRefused`] with the reason
    /// ([`Self::switch_refusal`]), [`LinkError::InvalidSwitchStart`], or
    /// as [`Database::link_bank_accounts`] refuses a link.
    pub fn switch_account_source(
        &mut self,
        account_id: u64,
        connection_id: u64,
        remote: &BankAccount,
        start: SwitchStart,
    ) -> Result<(), LinkError> {
        let decision = LinkDecision::Switch { account: account_id, start };
        self.link_bank_accounts(connection_id, &[(remote.clone(), decision)]).map(drop)
    }
}

#[cfg(test)]
mod tests;
