/* held_fetching.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching" of the lists of orders a bank holds for an account
// (standing orders, scheduled transfers): whether a synchronization brings
// them along, one choice for both, and what the dialog and the lists' views
// say about it. Until the user chooses, a list comes along unless the bank
// wants a TAN for it. Switched on at a bank that does, a synchronization asks
// for the TAN, as for statements (`crate::statement_schedule`). Whether a list
// is asked for on a day is `kontofux_core::held_orders`.

use kontofux_core::{Database, Date, HeldFetching, HeldKind, HeldOutcome};

use crate::application::App;
use crate::change::Change;
use crate::dates::format_long_date;
use crate::i18n::gettext;

/// An account's choice, as the dialog shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchingRow {
    /// Whether every list comes along with each synchronization.
    pub on: bool,
    /// What is fetched when, and why.
    pub status: String,
    /// Whether the bank lists any of them.
    pub possible: bool,
}

impl App {
    /// Has the lists of the account fetched with each synchronization, or
    /// only by hand.
    pub fn set_held_fetching(&self, account_id: u64, with_sync: bool) {
        let chosen = if with_sync { HeldFetching::Always } else { HeldFetching::ByHand };
        let _ = self.try_mutate(Change::Hidden, |db| db.set_held_fetching(account_id, chosen).then_some(()).ok_or(()));
    }
}

/// Whether the bank lists the orders of `kind` for the account, as far as it
/// said.
fn is_listed(database: &Database, account_id: u64, kind: HeldKind) -> bool {
    let services = database.account_link(account_id).and_then(|link| link.services);
    services.is_none_or(|services| match kind {
        HeldKind::StandingOrders => services.standing_orders.is_usable(),
        HeldKind::ScheduledTransfers => services.scheduled_transfers.is_usable(),
    }) && database
        .held_orders_attempt(account_id, kind)
        .0
        .is_none_or(|attempt| attempt.outcome != HeldOutcome::NotOffered)
}

/// Whether a synchronization brings the list along, when it isn't left alone
/// for some days.
fn comes_along(database: &Database, account_id: u64, kind: HeldKind) -> bool {
    match database.held_fetching(account_id) {
        HeldFetching::Always => true,
        HeldFetching::ByHand => false,
        HeldFetching::WithoutTan => !database.held_orders_need_tan(account_id, kind),
    }
}

/// The choice for the account; `None` if it isn't linked to a bank.
pub fn fetching_row(database: &Database, account_id: u64) -> Option<FetchingRow> {
    database.account_link(account_id)?;
    let kinds = [HeldKind::StandingOrders, HeldKind::ScheduledTransfers];
    let listed: Vec<HeldKind> = kinds.into_iter().filter(|kind| is_listed(database, account_id, *kind)).collect();
    if listed.is_empty() {
        let status = gettext("Your bank lists no standing orders or scheduled transfers for this account.");
        return Some(FetchingRow { on: false, status, possible: false });
    }
    let asks = listed.iter().any(|kind| database.held_orders_need_tan(account_id, *kind));
    let along: Vec<HeldKind> = listed.iter().copied().filter(|kind| comes_along(database, account_id, *kind)).collect();
    let on = along == listed;
    let status = match along[..] {
        [HeldKind::StandingOrders] if !on => {
            gettext("Only standing orders: your bank asks for a TAN for scheduled transfers.")
        }
        [HeldKind::ScheduledTransfers] if !on => {
            gettext("Only scheduled transfers: your bank asks for a TAN for standing orders.")
        }
        _ => {
            let status = if on { gettext("With each synchronization") } else { gettext("Only when you fetch them") };
            match asks {
                true => format!("{status}\n{}", gettext("Your bank asks for a TAN each time.")),
                false => status,
            }
        }
    };
    Some(FetchingRow { on, status, possible: true })
}

/// What the view of the account's list of `kind` says about fetching it on
/// `today`; `None` if the account isn't linked or its bank has no such list.
pub fn summary(database: &Database, account_id: u64, kind: HeldKind, today: Date) -> Option<String> {
    database.account_link(account_id)?;
    if !is_listed(database, account_id, kind) {
        return None;
    }
    let asks = database.held_orders_need_tan(account_id, kind);
    if !comes_along(database, account_id, kind) {
        return Some(match database.held_fetching(account_id) {
            HeldFetching::ByHand => gettext("This list is not fetched automatically."),
            _ => gettext("Your bank asks for a TAN for this list, so a synchronization leaves it out."),
        });
    }
    if let Some(next) = database.held_orders_left_alone_until(account_id, kind, today) {
        let skipped = database
            .held_orders_attempt(account_id, kind)
            .0
            .is_some_and(|attempt| attempt.outcome == HeldOutcome::Declined);
        let pattern = match skipped {
            // Translators: {date} is a day.
            true => gettext("You skipped the TAN for this list: a synchronization asks again from {date}."),
            // Translators: {date} is a day.
            false => gettext("Fetching this list failed: a synchronization tries again from {date}."),
        };
        return Some(pattern.replace("{date}", &format_long_date(next)));
    }
    Some(match asks {
        true => gettext("This list is fetched with each synchronization, which asks for a TAN."),
        false => gettext("This list is fetched with each synchronization."),
    })
}

#[cfg(test)]
mod tests {
    use kontofux_core::test_support::no_bank_services;
    use kontofux_core::{
        AccountServices, AccountType, Availability, BackendId, BankAccount, BankService, ConnectionKind, Currency,
        FinTsPinTan, HeldAttempt, LinkDecision, Money,
    };

    use super::*;

    const TODAY: Date = Date::new(2026, 5, 28).unwrap();
    const STANDING: HeldKind = HeldKind::StandingOrders;
    const SCHEDULED: HeldKind = HeldKind::ScheduledTransfers;

    /// A linked account whose bank wants a TAN for the lists of `with_tan`.
    fn linked(with_tan: &[HeldKind]) -> (Database, u64) {
        let mut db = Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let remote = BankAccount { backend_ref: Some("1".into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
        let offered = Availability::Offered;
        let mut services =
            AccountServices { standing_orders: offered, scheduled_transfers: offered, ..no_bank_services() };
        services.more.set(BankService::StandingOrderList, offered, with_tan.contains(&STANDING));
        services.more.set(BankService::ScheduledTransferList, offered, with_tan.contains(&SCHEDULED));
        db.account_links[0].services = Some(services);
        (db, account)
    }

    fn attempt(db: &mut Database, account: u64, outcome: HeldOutcome) {
        let connection = db.account_link(account).unwrap().connection_id;
        db.record_held_attempt(account, connection, STANDING, HeldAttempt { day: TODAY, outcome });
    }

    fn shown(db: &Database, account: u64) -> (bool, String) {
        let row = fetching_row(db, account).unwrap();
        assert!(row.possible);
        (row.on, row.status)
    }

    #[test]
    fn the_switch_shows_what_a_synchronization_does_until_the_user_chooses() {
        let with_each = "With each synchronization".to_owned();
        let by_hand = "Only when you fetch them\nYour bank asks for a TAN each time.".to_owned();
        for (with_tan, on, status) in [
            (&[][..], true, with_each),
            (&[STANDING, SCHEDULED], false, by_hand),
            (&[STANDING], false, "Only scheduled transfers: your bank asks for a TAN for standing orders.".into()),
            (&[SCHEDULED], false, "Only standing orders: your bank asks for a TAN for scheduled transfers.".into()),
        ] {
            let (db, account) = linked(with_tan);
            assert_eq!(shown(&db, account), (on, status));
        }
    }

    #[test]
    fn the_user_s_choice_counts_whatever_the_bank_wants() {
        let (mut db, account) = linked(&[STANDING]);
        db.set_held_fetching(account, HeldFetching::Always);
        let asks = "With each synchronization\nYour bank asks for a TAN each time.";
        assert_eq!(shown(&db, account), (true, asks.into()));
        db.set_held_fetching(account, HeldFetching::ByHand);
        assert!(!shown(&db, account).0);

        let (mut db, account) = linked(&[]);
        db.set_held_fetching(account, HeldFetching::ByHand);
        assert_eq!(shown(&db, account), (false, "Only when you fetch them".into()));
        db.set_held_fetching(account, HeldFetching::Always);
        assert_eq!(shown(&db, account), (true, "With each synchronization".into()));
    }

    /// A list the bank doesn't have is no reason to show the switch off.
    #[test]
    fn a_list_the_bank_doesnt_have_doesnt_count() {
        let (mut db, account) = linked(&[STANDING]);
        let services = db.account_links[0].services.as_mut().unwrap();
        services.standing_orders = Availability::NotOffered;
        assert_eq!(shown(&db, account), (true, "With each synchronization".into()));
        assert_eq!(summary(&db, account, STANDING, TODAY), None);

        db.account_links[0].services = Some(no_bank_services());
        let row = fetching_row(&db, account).unwrap();
        assert!(!row.possible && !row.on && row.status.starts_with("Your bank lists no standing orders"));

        let cash = db.add_account("Bank", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        assert_eq!((fetching_row(&db, cash), summary(&db, cash, STANDING, TODAY)), (None, None));
    }

    #[test]
    fn a_view_says_whether_and_when_its_list_comes_along() {
        let says = |db: &Database, account| summary(db, account, STANDING, TODAY).unwrap();
        let (mut db, account) = linked(&[]);
        assert_eq!(says(&db, account), "This list is fetched with each synchronization.");
        attempt(&mut db, account, HeldOutcome::Failed);
        let again = "Fetching this list failed: a synchronization tries again from 29 May 2026.";
        assert_eq!(says(&db, account), again);
        // Wanted without having been announced.
        attempt(&mut db, account, HeldOutcome::NeedsTan);
        let left_out = "Your bank asks for a TAN for this list, so a synchronization leaves it out.";
        assert_eq!(says(&db, account), left_out);

        db.set_held_fetching(account, HeldFetching::Always);
        assert_eq!(says(&db, account), "This list is fetched with each synchronization, which asks for a TAN.");
        attempt(&mut db, account, HeldOutcome::Declined);
        let skipped = "You skipped the TAN for this list: a synchronization asks again from 29 May 2026.";
        assert_eq!(says(&db, account), skipped);

        // What was skipped was a TAN, whether the bank announced it or not.
        let tomorrow = summary(&db, account, STANDING, TODAY.add_days(1)).unwrap();
        assert_eq!(tomorrow, "This list is fetched with each synchronization, which asks for a TAN.");

        db.set_held_fetching(account, HeldFetching::ByHand);
        assert_eq!(says(&db, account), "This list is not fetched automatically.");
    }
}
