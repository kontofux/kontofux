/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the views of the orders a bank holds for an account show ("Standing
// Orders", "Scheduled Transfers"; the GNOME app's `held_orders` and the two
// views): the list kept in the database, with when it was read and why it
// may not be what the bank holds now, or the one just fetched.
//
// A kept list is for looking at: an order is changed, suspended or deleted
// only as a list fetched since names it to the bank. So the list is fetched
// again first, and the order looked for in it by all it pays and when
// (`ListState::find`): one that is gone or different, or that the bank holds
// twice, the user picks in the new list. Once an order was sent, the fetched
// list counts as a kept one too: what it names may have changed.
//
// "Returnable Direct Debits", "Trusted Recipients" and "Exemption Orders" show
// their lists the same way, but keep none: a `ListedItem`, no `HeldOrder`.

use kontofux_banking::HeldListing;
use kontofux_core::{
    Database, Date, HeldAttempt, HeldItems, HeldKind, HeldList, HeldOutcome, ListedExemptionOrder, ListedStandingOrder,
    ListedTransfer, ReadHeldOrders, ReturnableDebit, StandingOrderSchedule, Timestamp, TrustedPayee,
};

use crate::application::App;
use crate::change::Change;
use crate::dates::{format_date, format_timestamp, today};
use crate::i18n::gettext;

/// What a view shows a row for.
pub trait ListedItem: Clone {
    /// That the bank may hold more than its list has, as a sentence.
    fn may_hold_more() -> String {
        gettext("Your bank may hold more orders than shown here.")
    }
}

impl ListedItem for ListedStandingOrder {}

impl ListedItem for ListedTransfer {}

impl ListedItem for ReturnableDebit {
    fn may_hold_more() -> String {
        gettext("There may be more direct debits than shown here.")
    }
}

impl ListedItem for TrustedPayee {
    fn may_hold_more() -> String {
        gettext("Your bank may trust more recipients than shown here.")
    }
}

impl ListedItem for ListedExemptionOrder {
    fn may_hold_more() -> String {
        gettext("Your bank may have more exemption orders than shown here.")
    }
}

/// An order of a list that is kept.
pub trait HeldOrder: ListedItem {
    /// The list it is of.
    const KIND: HeldKind;

    /// `orders` as the database keeps them.
    fn items(orders: Vec<Self>) -> HeldItems;

    /// Whether both are the same order as far as a bank's lists tell, read at
    /// different times: they pay the same, as often and on the same days.
    fn is_same_order(&self, other: &Self) -> bool;
}

impl HeldOrder for ListedStandingOrder {
    const KIND: HeldKind = HeldKind::StandingOrders;

    fn items(orders: Vec<Self>) -> HeldItems {
        HeldItems::StandingOrders(orders)
    }

    fn is_same_order(&self, other: &Self) -> bool {
        // Not the first execution: a bank may list an order as its next one
        // would be, which moves on with every execution.
        let again = |order: &Self| StandingOrderSchedule { first_execution: None, ..order.schedule };
        self.payment == other.payment && again(self) == again(other)
    }
}

impl HeldOrder for ListedTransfer {
    const KIND: HeldKind = HeldKind::ScheduledTransfers;

    fn items(orders: Vec<Self>) -> HeldItems {
        HeldItems::ScheduledTransfers(orders)
    }

    fn is_same_order(&self, other: &Self) -> bool {
        self.payment == other.payment && self.execution_date == other.execution_date
    }
}

/// The page a view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListPage {
    /// No list was ever read.
    NeverFetched,
    /// The bank doesn't list orders of the kind for the account.
    NotOffered,
    /// The bank holds none.
    Empty,
    /// The list has none, but the bank may hold some.
    MaybeEmpty,
    Orders,
}

/// A list a view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownList<T> {
    orders: Vec<T>,
    at: Timestamp,
    /// All the bank held.
    complete: bool,
    /// An order sent since, or a restore, may have changed it.
    outdated: bool,
    /// Just fetched: its orders name themselves to the bank.
    current: bool,
}

/// What is known of the orders of one kind a bank holds for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListState<T> {
    list: Option<ShownList<T>>,
    /// The last attempt to read it, if it brought no list.
    failed: Option<HeldAttempt>,
}

impl<T> Default for ListState<T> {
    fn default() -> Self {
        Self { list: None, failed: None }
    }
}

impl App {
    /// Keeps the `listing` of the account's bank the user fetched through
    /// `connection_id`, as the database's rules have it (one cut short
    /// doesn't take the place of a complete one). Returns what its view shows:
    /// what was fetched.
    pub fn keep_held_orders<T: HeldOrder>(
        &self,
        account_id: u64,
        connection_id: u64,
        listing: HeldListing<T>,
    ) -> ListState<T> {
        let at = Timestamp::now();
        let read = ReadHeldOrders {
            connection_id,
            items: T::items(listing.orders.clone()),
            at,
            day: today(),
            cut_short: listing.cut_short,
            left_out: listing.left_out,
        };
        self.mutate(Change::Hidden, |database| database.store_held_orders(account_id, read));
        ListState::fetched(listing, at)
    }

    /// Keeps that the account's bank said it doesn't list these orders.
    pub fn held_orders_not_offered(&self, account_id: u64, connection_id: u64, kind: HeldKind) {
        let attempt = HeldAttempt { day: today(), outcome: HeldOutcome::NotOffered };
        self.mutate(Change::Hidden, |database| {
            database.record_held_attempt(account_id, connection_id, kind, attempt);
        });
    }
}

/// The standing orders kept for `account_id`.
pub fn kept_standing_orders(database: &Database, account_id: u64) -> ListState<ListedStandingOrder> {
    let list = database.held_standing_orders(account_id);
    ListState::kept(list, database, account_id)
}

/// The transfers on a later date kept for `account_id`.
pub fn kept_scheduled_transfers(database: &Database, account_id: u64) -> ListState<ListedTransfer> {
    let list = database.held_scheduled_transfers(account_id);
    ListState::kept(list, database, account_id)
}

impl<T: HeldOrder> ListState<T> {
    fn kept(list: HeldList<'_, T>, database: &Database, account_id: u64) -> Self {
        let list = match list {
            HeldList::NeverRead => None,
            HeldList::Read { orders, at, complete, outdated } => {
                Some(ShownList { orders: orders.to_vec(), at, complete, outdated, current: false })
            }
        };
        let (attempt, _) = database.held_orders_attempt(account_id, T::KIND);
        Self { list, failed: attempt.filter(|attempt| attempt.outcome != HeldOutcome::Done) }
    }

    /// Looks in the list just fetched for the order `wanted` of an older one,
    /// to act on it; `allows` whether the bank lets it.
    ///
    /// # Errors
    ///
    /// Why it isn't clear which order that is, or that it can't be done, as
    /// a sentence.
    pub fn find(&self, wanted: &T, allows: impl Fn(&T) -> bool) -> Result<T, String> {
        let mut same = self.orders().iter().filter(|order| order.is_same_order(wanted));
        match (same.next(), same.next()) {
            _ if !self.is_current() => Err(gettext("Fetch the list again first.")),
            (Some(order), None) if allows(order) => Ok(order.clone()),
            (Some(_), None) => Err(gettext("Your bank doesn't allow this for the order any more.")),
            (Some(_), Some(_)) => {
                Err(gettext("Your bank holds several orders like this one. Choose the one you mean in the list."))
            }
            (None, _) if !self.list.as_ref().is_some_and(|list| list.complete) => Err(gettext(
                "The order isn't in the list your bank sent, but your bank may hold more orders than shown there.",
            )),
            (None, _) => Err(gettext(
                "Your bank no longer holds the order as it was shown: it was changed, executed or deleted. This is your bank's list now.",
            )),
        }
    }
}

impl<T: ListedItem> ListState<T> {
    /// The list the bank just gave, whatever is kept of it.
    pub fn fetched(listing: HeldListing<T>, at: Timestamp) -> Self {
        let complete = !listing.cut_short && listing.left_out == 0;
        let list = ShownList { orders: listing.orders, at, complete, outdated: false, current: true };
        Self { list: Some(list), failed: None }
    }

    /// The bank said that it doesn't list these orders.
    pub fn not_offered(&mut self) {
        self.failed = Some(HeldAttempt { day: today(), outcome: HeldOutcome::NotOffered });
    }

    /// An order was sent that may change the list.
    pub fn order_sent(&mut self) {
        if let Some(list) = &mut self.list {
            list.outdated = true;
            list.current = false;
        }
    }

    pub fn page(&self) -> ListPage {
        match &self.list {
            None if self.failed.is_some_and(|attempt| attempt.outcome == HeldOutcome::NotOffered) => {
                ListPage::NotOffered
            }
            None => ListPage::NeverFetched,
            Some(list) if !list.orders.is_empty() => ListPage::Orders,
            Some(list) if list.complete && !list.outdated => ListPage::Empty,
            Some(_) => ListPage::MaybeEmpty,
        }
    }

    pub fn orders(&self) -> &[T] {
        self.list.as_ref().map_or(&[], |list| &list.orders)
    }

    /// When the list shown was read: "As of 27.12.2026, 14:05".
    pub fn as_of(&self) -> Option<String> {
        // Translators: {date} is a date and a time.
        self.list.as_ref().map(|list| gettext("As of {date}").replace("{date}", &format_timestamp(list.at)))
    }

    /// Why the list may not be what the bank holds now, a sentence each, what
    /// matters most first; none if nothing is known against it.
    pub fn doubts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        if let Some(list) = &self.list {
            if !list.complete {
                texts.push(T::may_hold_more());
            }
            if list.outdated {
                texts.push(gettext("Your bank's list may have changed. Fetch it again to see it."));
            }
        }
        texts.extend(self.failed.and_then(|attempt| self.failure_text(attempt)));
        texts
    }

    fn failure_text(&self, attempt: HeldAttempt) -> Option<String> {
        match attempt.outcome {
            // With a list, "may have changed" says enough.
            HeldOutcome::Failed if self.list.as_ref().is_some_and(|list| list.outdated) => None,
            HeldOutcome::Failed => {
                // Translators: {date} is a day.
                let text = gettext("The list could not be read on {date}.");
                Some(text.replace("{date}", &format_date(attempt.day)))
            }
            HeldOutcome::NotOffered if self.list.is_some() => Some(gettext("Your bank no longer lists these orders.")),
            // For a TAN, see `crate::held_fetching`.
            HeldOutcome::NeedsTan | HeldOutcome::Declined | HeldOutcome::NotOffered | HeldOutcome::Done => None,
        }
    }

    /// Whether the list was just fetched and has all the bank holds.
    pub fn is_complete(&self) -> bool {
        self.list.as_ref().is_some_and(|list| list.current && list.complete)
    }

    /// Whether the list was just fetched, so its orders can be acted on as
    /// they are.
    pub fn is_current(&self) -> bool {
        self.list.as_ref().is_some_and(|list| list.current)
    }
}

/// When a scheduled transfer is executed, for its row: a day that has passed
/// is no upcoming one.
pub fn execution_text(execution_date: Date, today: Date) -> String {
    let date = format_date(execution_date);
    if execution_date < today {
        // Translators: {date} is a day that has passed, on which the bank was
        // to execute a scheduled transfer.
        gettext("Due since {date}").replace("{date}", &date)
    } else {
        date
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{
        AccountType, Availability, BackendId, BankAccount, BankExtras, ConnectionKind, Currency, FinTsPinTan,
        HeldAttempt, HeldItems, HeldPayment, LinkDecision, Money, ReadHeldOrders, StandingOrderPeriod,
        StandingOrderSchedule,
    };

    use super::*;

    const AT: Timestamp = Timestamp(1_780_000_000);
    fn day_of_test() -> Date {
        Date::new(2026, 5, 28).unwrap()
    }

    fn payment(minor: i64) -> HeldPayment {
        HeldPayment {
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(minor, Currency::EUR),
            purpose: "Miete".into(),
            end_to_end_reference: Some("RENT".into()),
        }
    }

    fn rent(minor: i64, reference: Option<&str>) -> ListedStandingOrder {
        ListedStandingOrder {
            payment: payment(minor),
            schedule: StandingOrderSchedule {
                period: StandingOrderPeriod::Monthly,
                cycle: 1,
                execution_day: 3,
                first_execution: None,
                last_execution: None,
            },
            suspension: None,
            change: Availability::Offered,
            suspend: Availability::NotOffered,
            delete: Availability::Offered,
            backend_ref: reference.map(str::to_owned),
            extras: BankExtras::default(),
        }
    }

    fn transfer(date: Date) -> ListedTransfer {
        ListedTransfer {
            payment: payment(4_200),
            execution_date: date,
            change: Availability::Offered,
            delete: Availability::Offered,
            backend_ref: Some("CSE-1".into()),
            extras: BankExtras::default(),
        }
    }

    fn linked() -> (Database, u64) {
        let mut db = Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("1".into()));
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let bank_account = BankAccount { backend_ref: Some("1.a".into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(account))]).unwrap();
        (db, account)
    }

    fn store(db: &mut Database, account: u64, orders: Vec<ListedStandingOrder>, cut_short: bool, left_out: u32) {
        let items = HeldItems::StandingOrders(orders);
        let read = ReadHeldOrders {
            connection_id: db.account_link(account).unwrap().connection_id,
            items,
            at: AT,
            day: day_of_test(),
            cut_short,
            left_out,
        };
        db.store_held_orders(account, read);
    }

    fn attempt(db: &mut Database, account: u64, outcome: HeldOutcome) {
        let connection = db.account_link(account).unwrap().connection_id;
        db.record_held_attempt(
            account,
            connection,
            HeldKind::StandingOrders,
            HeldAttempt { day: day_of_test(), outcome },
        );
    }

    /// Never fetched, not offered and none held are three things, each with
    /// its own page; a list that may lack orders is none of them.
    #[test]
    fn each_state_has_its_page_and_says_what_is_in_doubt() {
        let (db, account) = linked();
        let shown = |db: &Database| {
            let state = kept_standing_orders(db, account);
            (state.page(), state.doubts())
        };
        let doubts = |db: &Database, texts: &[&str]| {
            let (page, doubt) = shown(db);
            assert_eq!(doubt.len(), texts.len(), "{doubt:?}");
            assert!(texts.iter().zip(&doubt).all(|(text, doubt)| doubt.contains(text)), "{doubt:?}");
            page
        };
        let could_not_be_read = format!("could not be read on {}.", format_date(day_of_test()));
        assert_eq!(doubts(&db, &[]), ListPage::NeverFetched);
        assert!(kept_standing_orders(&db, account).as_of().is_none());

        for (outcome, page, text) in [
            (HeldOutcome::NotOffered, ListPage::NotOffered, &[][..]),
            (HeldOutcome::NeedsTan, ListPage::NeverFetched, &[]),
            (HeldOutcome::Declined, ListPage::NeverFetched, &[]),
            (HeldOutcome::Failed, ListPage::NeverFetched, &[&*could_not_be_read]),
        ] {
            let mut db = db.clone();
            attempt(&mut db, account, outcome);
            assert_eq!(doubts(&db, text), page, "{outcome:?}");
        }

        for (orders, all, page) in [(vec![], ListPage::Empty, ListPage::MaybeEmpty)].into_iter().chain([(
            vec![rent(75_000, None)],
            ListPage::Orders,
            ListPage::Orders,
        )]) {
            let mut db = db.clone();
            store(&mut db, account, orders.clone(), false, 0);
            assert_eq!(doubts(&db, &[]), all);
            assert!(kept_standing_orders(&db, account).as_of().is_some_and(|text| text.starts_with("As of ")));
            let mut outdated = db.clone();
            outdated.outdate_held_orders(account, HeldKind::StandingOrders);
            assert_eq!(doubts(&outdated, &["may have changed"]), page);
            attempt(&mut outdated, account, HeldOutcome::NeedsTan);
            assert_eq!(doubts(&outdated, &["may have changed"]), page, "what to expect of a sync is said elsewhere");
            attempt(&mut db, account, HeldOutcome::Failed);
            assert_eq!(doubts(&db, &[&could_not_be_read]), all, "as of its day it was right");
            attempt(&mut db, account, HeldOutcome::NotOffered);
            assert_eq!(doubts(&db, &["no longer lists"]), all);
        }
        for (cut_short, left_out) in [(true, 0), (false, 2)] {
            let mut db = db.clone();
            store(&mut db, account, vec![], cut_short, left_out);
            assert_eq!(doubts(&db, &["may hold more"]), ListPage::MaybeEmpty);
        }
    }

    /// Fetching by hand shows what was read, also where a cut list doesn't
    /// take the place of the one kept.
    #[test]
    fn a_fetched_list_is_shown_as_read() {
        let of = |cut_short, left_out| {
            let orders = vec![rent(75_000, Some("STO-1"))];
            ListState::fetched(HeldListing { orders, cut_short, left_out }, AT)
        };
        assert_eq!((of(false, 0).page(), of(false, 0).doubts()), (ListPage::Orders, vec![]));
        for partial in [of(true, 0), of(false, 1)] {
            assert_eq!(partial.orders().len(), 1);
            assert!(matches!(&partial.doubts()[..], [text] if text.contains("may hold more")));
        }
        let mut none: ListState<ListedStandingOrder> = ListState::fetched(HeldListing::all(vec![]), AT);
        assert_eq!(none.page(), ListPage::Empty);
        none.order_sent();
        assert_eq!(none.page(), ListPage::MaybeEmpty, "a new one may be among them now");
        let mut never: ListState<ListedStandingOrder> = ListState::default();
        never.not_offered();
        assert_eq!(never.page(), ListPage::NotOffered);
    }

    /// An order is acted on only as the bank's list of now names it, and only
    /// if it is the very order the user chose.
    #[test]
    fn an_order_is_found_again_only_if_it_is_the_same_and_the_only_one() {
        let kept = rent(75_000, None);
        let fetched = |orders| ListState::fetched(HeldListing::all(orders), AT);
        let any = |_: &ListedStandingOrder| true;
        let now = fetched(vec![rent(80_000, Some("STO-2")), rent(75_000, Some("STO-1"))]);
        assert_eq!(now.find(&kept, any).unwrap().backend_ref.as_deref(), Some("STO-1"), "the bank's name of it");

        let is_told = |state: &ListState<ListedStandingOrder>, wanted: &ListedStandingOrder, text: &str| {
            let told = state.find(wanted, any).unwrap_err();
            assert!(told.contains(text), "{told}");
        };
        is_told(&fetched(vec![]), &kept, "no longer holds");
        let twice = fetched(vec![rent(75_000, Some("STO-1")), rent(75_000, Some("STO-2"))]);
        is_told(&twice, &kept, "several orders");
        for (cut_short, left_out) in [(true, 0), (false, 1)] {
            let part = ListState::fetched(HeldListing { orders: vec![], cut_short, left_out }, AT);
            is_told(&part, &kept, "may hold more");
        }
        // Some banks list an order as its next execution would be.
        let executed = |days| {
            let mut order = rent(75_000, Some("STO-1"));
            order.schedule.first_execution = Some(day_of_test().add_days(days));
            order
        };
        assert!(fetched(vec![executed(31)]).find(&executed(0), any).is_ok());
        is_told(&fetched(vec![executed(31), executed(62)]), &executed(0), "several orders");
        // Whatever else differs in the payment or the schedule makes it
        // another.
        let changes: [fn(&mut ListedStandingOrder); 10] = [
            |order| order.payment.payee_name.push('x'),
            |order| order.payment.payee_iban = "DE02120300000000202052".into(),
            |order| order.payment.payee_bic = Some("BYLADEM1001".into()),
            |order| order.payment.amount = Money::from_minor(75_001, Currency::EUR),
            |order| order.payment.purpose.push('x'),
            |order| order.payment.end_to_end_reference = None,
            |order| order.schedule.execution_day = 4,
            |order| order.schedule.cycle = 2,
            |order| order.schedule.period = StandingOrderPeriod::Weekly,
            |order| order.schedule.last_execution = Some(day_of_test()),
        ];
        for (number, change) in changes.iter().enumerate() {
            let mut other = kept.clone();
            change(&mut other);
            assert!(now.find(&other, any).is_err(), "change {number}");
        }
        // The bank may have suspended it or allow other things by now.
        let not_now = now.find(&kept, |order| order.suspend.is_usable()).unwrap_err();
        assert!(not_now.contains("doesn't allow"), "{not_now}");

        let mut sent = now.clone();
        sent.order_sent();
        assert!(now.is_current() && !sent.is_current());
        assert!(sent.find(&kept, any).is_err(), "what it names may have changed since");
        let (mut db, account) = linked();
        store(&mut db, account, vec![rent(75_000, Some("STO-1"))], false, 0);
        assert!(kept_standing_orders(&db, account).find(&kept, any).is_err(), "never from a kept list");
    }

    #[test]
    fn a_transfer_is_another_one_on_another_day() {
        let now = ListState::fetched(HeldListing::all(vec![transfer(day_of_test())]), AT);
        assert!(now.find(&transfer(day_of_test()), |_| true).is_ok());
        assert!(now.find(&transfer(day_of_test().add_days(1)), |_| true).is_err());
    }

    #[test]
    fn a_transfer_of_another_amount_on_the_same_day_is_another_one() {
        let mut changed = transfer(day_of_test());
        changed.payment.amount = kontofux_core::Money::from_minor(1, kontofux_core::Currency::EUR);
        let now = ListState::fetched(HeldListing::all(vec![changed]), AT);
        assert!(now.find(&transfer(day_of_test()), |_| true).is_err());
    }

    #[test]
    fn a_list_of_direct_debits_speaks_of_direct_debits() {
        let listing: HeldListing<ReturnableDebit> = HeldListing { orders: vec![], cut_short: true, left_out: 0 };
        let state = ListState::fetched(listing, AT);
        assert_eq!(state.page(), ListPage::MaybeEmpty);
        assert!(matches!(&state.doubts()[..], [text] if text.contains("more direct debits")));
    }

    #[test]
    fn a_transfer_whose_day_has_passed_is_due() {
        assert_eq!(execution_text(day_of_test(), day_of_test()), format_date(day_of_test()));
        let past = day_of_test().add_days(-1);
        assert_eq!(execution_text(past, day_of_test()), format!("Due since {}", format_date(past)));
    }
}
