/* held_fetching.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Automatic Fetching" of the lists of orders a bank holds for an account
// (standing orders, scheduled transfers): when a synchronization brings them
// along, one choice for both, and what the dialog and the lists' views say
// about it. Until the user chooses, a list comes along unless the bank wants a
// TAN for it. With `HeldFetching::Always` a synchronization asks for the TAN,
// one per list, as for statements (`crate::statement_schedule`). Whether a list
// is asked for on a day is `kontofux_core::held_orders`. Plugins have no such
// lists.

use kontofux_core::{Database, Date, HeldFetching, HeldKind, HeldOutcome};

use crate::application::App;
use crate::change::Change;
use crate::dates::format_long_date;
use crate::i18n::gettext;

/// The choices, as the dialog lists them.
pub const CHOICES: [HeldFetching; 3] = [HeldFetching::WithoutTan, HeldFetching::Always, HeldFetching::ByHand];

/// What the dialog shows for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchingChoice {
    pub chosen: HeldFetching,
    /// Which of the lists the bank wants a TAN for, if any, or that it has
    /// none.
    pub about_bank: Option<String>,
    /// Whether the bank lists any of them.
    pub possible: bool,
}

/// The name of a choice, and what it means.
pub fn choice_texts(choice: HeldFetching) -> (String, String) {
    match choice {
        HeldFetching::WithoutTan => (
            gettext("If No TAN Is Needed"),
            gettext("With each synchronization, without the lists your bank asks for a TAN for"),
        ),
        HeldFetching::Always => (
            gettext("With Each Synchronization"),
            gettext("If your bank asks for a TAN, it is one for each list, and perhaps more for a long list. You can skip each of them."),
        ),
        HeldFetching::ByHand => (gettext("Only by Hand"), gettext("When you fetch a list yourself")),
    }
}

impl App {
    /// Keeps when the lists of the account are fetched.
    pub fn set_held_fetching(&self, account_id: u64, chosen: HeldFetching) {
        let _ = self.try_mutate(Change::Hidden, |db| db.set_held_fetching(account_id, chosen).then_some(()).ok_or(()));
    }
}

/// Whether the account gets its data from a bank rather than a plugin.
fn has_bank(database: &Database, account_id: u64) -> bool {
    let link = database.account_link(account_id);
    let connection = link.and_then(|link| database.bank_connection(link.connection_id));
    connection.is_some_and(|connection| connection.kind.plugin().is_none())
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
pub fn fetching_choice(database: &Database, account_id: u64) -> Option<FetchingChoice> {
    if !has_bank(database, account_id) {
        return None;
    }
    let listed = |kind| is_listed(database, account_id, kind);
    let asks = |kind| listed(kind) && database.held_orders_need_tan(account_id, kind);
    let possible = listed(HeldKind::StandingOrders) || listed(HeldKind::ScheduledTransfers);
    let about_bank = match (asks(HeldKind::StandingOrders), asks(HeldKind::ScheduledTransfers)) {
        _ if !possible => Some(gettext("Your bank lists no standing orders or scheduled transfers for this account.")),
        (true, true) => Some(gettext("Your bank asks for a TAN for each of these lists.")),
        (true, false) => Some(gettext("Your bank asks for a TAN for standing orders.")),
        (false, true) => Some(gettext("Your bank asks for a TAN for scheduled transfers.")),
        (false, false) => None,
    };
    Some(FetchingChoice { chosen: database.held_fetching(account_id), about_bank, possible })
}

/// What the view of the account's list of `kind` says about fetching it on
/// `today`; `None` if the account isn't linked to a bank or that has no such
/// list.
pub fn summary(database: &Database, account_id: u64, kind: HeldKind, today: Date) -> Option<String> {
    if !has_bank(database, account_id) || !is_listed(database, account_id, kind) {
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
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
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

    fn plugin_connection() -> ConnectionKind {
        ConnectionKind::Plugin(PluginLogin {
            plugin: PluginId::new("service").unwrap(),
            signer: SignerId::from_bytes([1; 32]),
            settings: PluginSettings::default(),
        })
    }

    fn attempt(db: &mut Database, account: u64, outcome: HeldOutcome) {
        let connection = db.account_link(account).unwrap().connection_id;
        if matches!(outcome, HeldOutcome::NeedsTan | HeldOutcome::Declined) {
            db.note_held_orders_want_tan(account, connection, STANDING, true);
        }
        db.record_held_attempt(account, connection, STANDING, HeldAttempt { day: TODAY, outcome });
    }

    fn shown(db: &Database, account: u64) -> (HeldFetching, Option<String>) {
        let choice = fetching_choice(db, account).unwrap();
        assert!(choice.possible);
        (choice.chosen, choice.about_bank)
    }

    #[test]
    fn the_dialog_says_which_lists_need_a_tan_whatever_is_chosen() {
        for (with_tan, text) in [
            (&[][..], None),
            (&[STANDING, SCHEDULED], Some("Your bank asks for a TAN for each of these lists.")),
            (&[STANDING], Some("Your bank asks for a TAN for standing orders.")),
            (&[SCHEDULED], Some("Your bank asks for a TAN for scheduled transfers.")),
        ] {
            let (mut db, account) = linked(with_tan);
            assert_eq!(shown(&db, account), (HeldFetching::WithoutTan, text.map(str::to_owned)), "nobody chose");
            for choice in CHOICES {
                db.set_held_fetching(account, choice);
                assert_eq!(shown(&db, account), (choice, text.map(str::to_owned)));
            }
        }
    }

    #[test]
    fn every_choice_can_be_told_from_the_others() {
        let texts = CHOICES.map(choice_texts);
        let mut names: Vec<&str> = texts.iter().map(|(name, _)| name.as_str()).collect();
        names.dedup();
        assert_eq!(names.len(), CHOICES.len());
    }

    /// Nor does a TAN for it count.
    #[test]
    fn a_list_the_bank_doesnt_have_doesnt_count() {
        let (mut db, account) = linked(&[STANDING]);
        let services = db.account_links[0].services.as_mut().unwrap();
        services.standing_orders = Availability::NotOffered;
        assert_eq!(shown(&db, account), (HeldFetching::WithoutTan, None));
        assert_eq!(summary(&db, account, STANDING, TODAY), None);

        db.account_links[0].services = Some(no_bank_services());
        let choice = fetching_choice(&db, account).unwrap();
        let text = "Your bank lists no standing orders or scheduled transfers for this account.";
        assert_eq!((choice.possible, choice.about_bank.as_deref()), (false, Some(text)));

        let cash = db.add_account("Bank", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        assert_eq!((fetching_choice(&db, cash), summary(&db, cash, STANDING, TODAY)), (None, None));
    }

    /// Its services are never known, and it has no such lists.
    #[test]
    fn a_plugin_s_account_has_no_choice() {
        let (mut db, account) = linked(&[]);
        db.account_links[0].services = None;
        assert!(fetching_choice(&db, account).is_some(), "a bank that said nothing yet");
        db.bank_connections[0].kind = plugin_connection();
        assert_eq!((fetching_choice(&db, account), summary(&db, account, STANDING, TODAY)), (None, None));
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

        // A list fetched meanwhile changes nothing about that.
        attempt(&mut db, account, HeldOutcome::Done);
        assert_eq!(says(&db, account), "This list is fetched with each synchronization, which asks for a TAN.");
        db.set_held_fetching(account, HeldFetching::WithoutTan);
        assert_eq!(says(&db, account), left_out);

        db.set_held_fetching(account, HeldFetching::ByHand);
        assert_eq!(says(&db, account), "This list is not fetched automatically.");
    }
}
