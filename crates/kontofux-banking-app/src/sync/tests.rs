/* sync/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::{
    AccountServices, AccountType, Availability, BackendId, BalanceUpdate, BankAccount, ConnectionKind, Currency,
    FinTsPinTan, LinkDecision, Money, TransactionSource,
};

use super::*;
use kontofux_banking::types::AccountData;
use kontofux_core::extras::keys;
use kontofux_core::{BookingStatus, PendingReport};

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

const TODAY: Date = Date::new(2026, 5, 20).unwrap();

fn options() -> SyncOptions {
    SyncOptions { today: TODAY, history_from: None }
}

fn everything() -> SupportedOperations {
    SupportedOperations {
        balances: true,
        transactions: true,
        holdings: true,
        depot_movements: true,
        statements: true,
        standing_orders: true,
        dated_transfers: true,
        ..SupportedOperations::default()
    }
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn fints(bank_code: &str) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: bank_code.into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

/// Two connections: the first with accounts "Giro" (ref 11) and "Savings"
/// (ref 12), the second with "Card" (ref 21); plus an unlinked "Cash".
struct Fixture {
    db: Database,
    first: u64,
    second: u64,
    giro: u64,
    savings: u64,
    card: u64,
    cash: u64,
}

fn fixture() -> Fixture {
    let mut db = Database::default();
    let backend = BackendId::new("fake").unwrap();
    let first = db.add_bank_connection("First".into(), fints("12030000"), backend.clone(), Some("1".into()));
    let second = db.add_bank_connection("Second".into(), fints("10020030"), backend, Some("2".into()));
    let mut add = |name: &str| db.add_account("Bank", name.into(), AccountType::Checking, eur(0));
    let (giro, savings, card, cash) = (add("Giro"), add("Savings"), add("Card"), add("Cash"));
    let remote = |backend_ref: &str, iban: &str| BankAccount {
        backend_ref: Some(backend_ref.into()),
        iban: Some(iban.into()),
        currency: Some(Currency::EUR),
        ..BankAccount::default()
    };
    db.link_bank_accounts(
        first,
        &[
            (remote("11", "DE02120300000000202051"), LinkDecision::Link(giro)),
            (remote("12", "DE02120300000000202052"), LinkDecision::Link(savings)),
        ],
    )
    .unwrap();
    db.link_bank_accounts(second, &[(remote("21", "DE02100200300000000021"), LinkDecision::Link(card))]).unwrap();
    Fixture { db, first, second, giro, savings, card, cash }
}

/// The fixture with "Cash" linked to a plugin's connection.
fn with_plugin() -> (Fixture, u64) {
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
    let mut f = fixture();
    let kind = ConnectionKind::Plugin(PluginLogin {
        plugin: PluginId::new("demo").unwrap(),
        signer: SignerId::from_bytes([1; 32]),
        settings: PluginSettings::default(),
    });
    let backend = PluginId::new("demo").unwrap().backend_id();
    let plugin = f.db.add_bank_connection("Plugin".into(), kind, backend, Some("p1.a".into()));
    let remote =
        BankAccount { backend_ref: Some("c1".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    f.db.link_bank_accounts(plugin, &[(remote, LinkDecision::Link(f.cash))]).unwrap();
    (f, plugin)
}

/// "Sync All" leaves plugin connections out until plugins run; asked for on
/// their own they are planned (and fail before any helper starts).
#[test]
fn sync_all_leaves_out_plugin_connections() {
    let (f, plugin) = with_plugin();

    let all = planned_ids(&plan(&f.db, SyncScope::All, options(), everything()));
    assert_eq!(all, [(f.first, vec![f.giro, f.savings]), (f.second, vec![f.card])]);
    let alone = planned_ids(&plan(&f.db, SyncScope::Connection(plugin), options(), everything()));
    assert_eq!(alone, [(plugin, vec![f.cash])]);
    let account = planned_ids(&plan(&f.db, SyncScope::Account(f.cash), options(), everything()));
    assert_eq!(account, [(plugin, vec![f.cash])]);
    let fetch = &plan(&f.db, SyncScope::Account(f.cash), options(), everything())[0].accounts[0].fetch;
    assert_eq!(fetch.transactions.unwrap().to, Some(TODAY), "a plugin gets the end it always got");
}

fn planned_ids(plans: &[ConnectionPlan]) -> Vec<(u64, Vec<u64>)> {
    plans.iter().map(|plan| (plan.connection_id, plan.accounts.iter().map(|a| a.account_id).collect())).collect()
}

/// Has the statements of `account` fetched daily, last on `last`.
fn fetch_daily(db: &mut Database, account: u64, last: Option<Date>) {
    use kontofux_core::{StatementAttempt, StatementOutcome, StatementSchedule};
    assert!(db.set_statement_schedule(account, Some(StatementSchedule::EveryDays(1))));
    if let Some(day) = last {
        db.record_statement_attempt(account, StatementAttempt { day, outcome: StatementOutcome::Done });
    }
}

/// The accounts whose statements each connection of `plans` fetches along.
fn planned_statements(plans: &[ConnectionPlan]) -> Vec<(u64, Vec<u64>)> {
    let with_statements = plans.iter().filter(|plan| !plan.statements.is_empty());
    with_statements
        .map(|plan| (plan.connection_id, plan.statements.iter().map(|planned| planned.account_id).collect()))
        .collect()
}

// -- Planning ------------------------------------------------------------------

#[test]
fn statements_come_along_for_the_accounts_in_scope_whose_fetch_is_due() {
    let mut f = fixture();
    let of = |db: &Database, scope, options| planned_statements(&plan(db, scope, options, everything()));
    assert!(of(&f.db, SyncScope::All, options()).is_empty(), "off by default");

    fetch_daily(&mut f.db, f.savings, Some(TODAY.add_days(-1)));
    fetch_daily(&mut f.db, f.card, None);
    fetch_daily(&mut f.db, f.giro, Some(TODAY));

    assert_eq!(of(&f.db, SyncScope::All, options()), [(f.first, vec![f.savings]), (f.second, vec![f.card])]);
    assert_eq!(of(&f.db, SyncScope::Connection(f.second), options()), [(f.second, vec![f.card])]);
    assert_eq!(of(&f.db, SyncScope::Account(f.savings), options()), [(f.first, vec![f.savings])]);
    assert!(of(&f.db, SyncScope::Account(f.giro), options()).is_empty(), "fetched today already");
    let older = SyncOptions { history_from: Some(TODAY.add_days(-200)), ..options() };
    assert!(of(&f.db, SyncScope::Account(f.savings), older).is_empty(), "older transactions bring none");
    let unable = SupportedOperations { statements: false, ..everything() };
    assert!(planned_statements(&plan(&f.db, SyncScope::All, options(), unable)).is_empty());

    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let Request::FetchAccountData { fetch, .. } = plans[0].request() else { panic!("a fetch") };
    assert_eq!(fetch.accounts.len(), 2, "in the sync's own request");
    let named: Vec<_> = fetch.statements.iter().map(|account| account.backend_ref.as_deref()).collect();
    assert_eq!(named, [Some("12")]);
    assert!(plans[0].request().may_checkpoint());
}

/// A bank that wants a TAN for them each time gets asked: the user chose
/// the schedule, and may skip the TAN.
#[test]
fn no_statements_come_along_that_the_bank_has_none_of() {
    let mut f = fixture();
    fetch_daily(&mut f.db, f.card, None);
    let offered = AccountServices {
        statements: Availability::BankDecides,
        ..services(Availability::Offered, Availability::Offered)
    };
    for (statements, tan, planned) in [
        (Availability::BankDecides, false, true),
        (Availability::NotOffered, false, false),
        (Availability::Offered, true, true),
    ] {
        let services = AccountServices { statements, statements_tan_required: tan, ..offered };
        f.db.account_links.iter_mut().find(|link| link.account_id == f.card).unwrap().services = Some(services);
        let plans = plan(&f.db, SyncScope::Account(f.card), options(), everything());
        assert_eq!(!planned_statements(&plans).is_empty(), planned, "{statements:?}, TAN {tan}");
        assert_eq!(plans[0].accounts.len(), 1, "the account itself is synchronized all the same");
    }
}

/// E.g. a depot "Synchronize All" leaves out because of its TAN.
#[test]
fn a_connection_with_nothing_but_statements_due_is_contacted() {
    let mut f = fixture();
    fetch_daily(&mut f.db, f.card, None);
    let nothing = AccountServices {
        statements: Availability::Offered,
        ..services(Availability::NotOffered, Availability::NotOffered)
    };
    f.db.account_links.iter_mut().find(|link| link.account_id == f.card).unwrap().services = Some(nothing);

    let plans = plan(&f.db, SyncScope::Connection(f.second), options(), everything());

    assert_eq!((plans.len(), plans[0].accounts.len(), plans[0].statements.len()), (1, 0, 1));
    use kontofux_banking::Validate;
    assert!(plans[0].request().validate().is_ok());
}

#[test]
fn scopes_select_connections_and_accounts() {
    let f = fixture();
    let ids = |scope| planned_ids(&plan(&f.db, scope, options(), everything()));

    assert_eq!(ids(SyncScope::All), [(f.first, vec![f.giro, f.savings]), (f.second, vec![f.card])]);
    assert_eq!(ids(SyncScope::Connection(f.second)), [(f.second, vec![f.card])]);
    assert_eq!(ids(SyncScope::Account(f.savings)), [(f.first, vec![f.savings])]);
    assert!(ids(SyncScope::Account(f.cash)).is_empty(), "unlinked accounts are not synced");
    assert!(ids(SyncScope::Connection(99)).is_empty());
}

#[test]
fn connections_without_linked_accounts_are_skipped() {
    let mut f = fixture();
    f.db.remove_account(f.card);
    assert_eq!(
        planned_ids(&plan(&f.db, SyncScope::All, options(), everything())),
        [(f.first, vec![f.giro, f.savings])]
    );
}

#[test]
fn the_request_identifies_login_and_accounts() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let Request::FetchAccountData { connection, fetch } = plans[0].request() else {
        panic!("not a fetch request");
    };
    assert_eq!(connection.backend_ref.as_deref(), Some("1"));
    assert_eq!(fetch.accounts.len(), 2);
    let giro = &fetch.accounts[0];
    assert_eq!(giro.account.backend_ref.as_deref(), Some("11"));
    assert_eq!(giro.account.iban.as_deref(), Some("DE02120300000000202051"));
    assert_eq!(giro.account.bank_code.as_deref(), Some("12030000"));
    assert!(giro.balances);
    let open = DateRange { from: day(2, 20), to: None };
    assert_eq!(giro.transactions, Some(open), "until the bank's today, which may be the user's tomorrow");
    use kontofux_banking::Validate;
    assert!(plans[0].request().validate().is_ok());
}

/// Which lists of held orders `plans` fetch along: (account, standing
/// orders, scheduled transfers).
fn planned_lists(plans: &[ConnectionPlan]) -> Vec<(u64, bool, bool)> {
    let planned = plans.iter().flat_map(|plan| &plan.held_orders);
    planned.map(|list| (list.account_id, list.fetch.standing_orders, list.fetch.scheduled_transfers)).collect()
}

/// They come with an account's balances or transactions: not on their own,
/// not for older transactions, not for accounts out of scope.
#[test]
fn the_lists_of_held_orders_come_along_with_account_data() {
    use kontofux_banking::Validate;
    let f = fixture();
    let plans = plan(&f.db, SyncScope::All, options(), everything());
    assert_eq!(planned_lists(&plans), [(f.giro, true, true), (f.savings, true, true), (f.card, true, true)]);
    let Request::FetchAccountData { fetch, .. } = plans[0].request() else { panic!("not a fetch request") };
    assert_eq!(fetch.held_orders.len(), 2);
    assert_eq!(fetch.held_orders[0].account, fetch.accounts[0].account);
    assert!(plans[0].request().validate().is_ok());

    let one = plan(&f.db, SyncScope::Account(f.savings), options(), everything());
    assert_eq!(planned_lists(&one), [(f.savings, true, true)]);
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(planned_lists(&plan(&f.db, SyncScope::All, older, everything())), []);
    let lists_only = SupportedOperations { balances: false, transactions: false, ..everything() };
    let statements = plan(&f.db, SyncScope::All, options(), lists_only);
    assert_eq!(planned_lists(&statements), []);
}

#[test]
fn only_lists_the_bank_offers_and_the_backend_can_read_are_planned() {
    let mut f = fixture();
    let offered = services(Availability::Offered, Availability::Offered);
    let mut set = |backend_ref: &str, standing_orders, scheduled_transfers| {
        set_services(
            &mut f.db,
            f.first,
            backend_ref,
            AccountServices { standing_orders, scheduled_transfers, ..offered },
        );
    };
    set("11", Availability::Offered, Availability::NotOffered);
    set("12", Availability::NotOffered, Availability::NotOffered);
    let plans = plan(&f.db, SyncScope::All, options(), everything());
    assert_eq!(planned_lists(&plans), [(f.giro, true, false), (f.card, true, true)], "the card's bank never said");

    let without = SupportedOperations { standing_orders: false, ..everything() };
    assert_eq!(planned_lists(&plan(&f.db, SyncScope::All, options(), without)), [(f.card, false, true)]);
    let without = SupportedOperations { dated_transfers: false, ..everything() };
    let plans = plan(&f.db, SyncScope::All, options(), without);
    assert_eq!(planned_lists(&plans), [(f.giro, true, false), (f.card, true, false)]);
}

#[test]
fn a_list_left_alone_for_now_is_not_planned() {
    use kontofux_core::{HeldAttempt, HeldKind, HeldOutcome};
    let mut f = fixture();
    let attempt = |outcome| HeldAttempt { day: TODAY, outcome };
    f.db.record_held_attempt(f.giro, f.first, HeldKind::StandingOrders, attempt(HeldOutcome::NeedsTan));
    f.db.record_held_attempt(f.card, f.second, HeldKind::ScheduledTransfers, attempt(HeldOutcome::Failed));
    let lists_on = |day| {
        let options = SyncOptions { today: day, history_from: None };
        planned_lists(&plan(&f.db, SyncScope::All, options, everything()))
    };
    let today = [(f.giro, true, true), (f.savings, true, true), (f.card, true, false)];
    assert_eq!(lists_on(TODAY), today, "asking costs nobody a TAN");
    let tomorrow = [(f.giro, true, true), (f.savings, true, true), (f.card, true, true)];
    assert_eq!(lists_on(TODAY.add_days(1)), tomorrow);
}

/// Instant transfers sent before are asked about with the data of the account
/// they were sent from, not with older transactions, by a backend that has none,
/// or a plugin's.
#[test]
fn open_instant_transfers_are_asked_about_along_with_their_account() {
    let at = Timestamp(TODAY.day_number() * 86_400);
    let asked = |db: &Database, scope, options, operations| -> Vec<u64> {
        let plans = plan(db, scope, options, operations);
        plans.iter().flat_map(|plan| &plan.instant_orders).map(|order| order.order_ref).collect()
    };
    let mut f = fixture();
    let id = crate::instant_orders::tests::sent_at(&mut f.db, f.giro, "IP-1", at);
    let everything = || SupportedOperations { instant_transfers: true, ..everything() };
    assert_eq!(asked(&f.db, SyncScope::All, options(), everything()), [id]);
    assert_eq!(asked(&f.db, SyncScope::Account(f.savings), options(), everything()), []);
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(asked(&f.db, SyncScope::All, older, everything()), []);
    let without = SupportedOperations { instant_transfers: false, ..everything() };
    assert_eq!(asked(&f.db, SyncScope::All, options(), without), []);
    let Request::FetchAccountData { fetch, .. } =
        plan(&f.db, SyncScope::Connection(f.first), options(), everything())[0].request()
    else {
        panic!("not a fetch request")
    };
    assert_eq!(fetch.instant_orders[0].account, fetch.accounts[0].account);

    let (mut f, plugin) = with_plugin();
    crate::instant_orders::tests::sent_at(&mut f.db, f.cash, "IP-2", at);
    assert_eq!(asked(&f.db, SyncScope::Connection(plugin), options(), everything()), []);
}

#[test]
fn neither_a_plugin_nor_a_depot_has_lists_of_held_orders() {
    let (f, depot) = with_depot();
    let plans = plan(&f.db, SyncScope::Account(depot), options(), everything());
    assert_eq!(planned_ids(&plans).len(), 1, "it is synced");
    assert_eq!(planned_lists(&plans), []);

    let (f, plugin) = with_plugin();
    let plans = plan(&f.db, SyncScope::Connection(plugin), options(), everything());
    assert_eq!(planned_ids(&plans), [(plugin, vec![f.cash])]);
    assert_eq!(planned_lists(&plans), []);
}

fn services(balance: Availability, transactions: Availability) -> AccountServices {
    AccountServices {
        balance,
        transactions,
        statements: Availability::NotOffered,
        transfers: Availability::NotOffered,
        instant_transfers: Availability::NotOffered,
        scheduled_transfers: Availability::NotOffered,
        standing_orders: Availability::NotOffered,
        standing_order_changes: Availability::NotOffered,
        standing_order_change_rules: None,
        payee_verification: Availability::NotOffered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings: Availability::NotOffered,
        holdings_tan_required: false,
        depot_movements: Availability::NotOffered,
        statements_tan_required: false,
        more: Default::default(),
    }
}

#[test]
fn only_what_the_bank_offers_an_account_is_requested() {
    let mut f = fixture();
    let set = |db: &mut Database, connection, backend_ref: &str, offered| {
        let account = BankAccount { backend_ref: Some(backend_ref.into()), ..BankAccount::default() };
        assert!(db.set_link_services(connection, &account, offered));
    };
    set(&mut f.db, f.first, "11", services(Availability::Offered, Availability::NotOffered));
    set(&mut f.db, f.first, "12", services(Availability::NotOffered, Availability::NotOffered));
    set(&mut f.db, f.second, "21", services(Availability::BankDecides, Availability::BankDecides));

    let plans = plan(&f.db, SyncScope::All, options(), everything());

    assert_eq!(planned_ids(&plans), [(f.first, vec![f.giro]), (f.second, vec![f.card])], "nothing for the savings");
    let giro = &plans[0].accounts[0].fetch;
    assert!(giro.balances && giro.transactions.is_none());
    let card = &plans[1].accounts[0].fetch;
    assert!(card.balances && card.transactions.is_some(), "where the bank decides, Kontofux tries");
}

#[test]
fn only_supported_data_is_requested() {
    let f = fixture();
    let balances_only = SupportedOperations { balances: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::All, options(), balances_only);
    assert!(plans.iter().flat_map(|p| &p.accounts).all(|a| a.fetch.balances && a.fetch.transactions.is_none()));

    let transactions_only = SupportedOperations { transactions: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::All, options(), transactions_only);
    assert!(plans.iter().flat_map(|p| &p.accounts).all(|a| !a.fetch.balances && a.fetch.transactions.is_some()));

    assert!(plan(&f.db, SyncScope::All, options(), SupportedOperations::default()).is_empty());
}

/// The app decides whether the bank is asked for its own list of pending
/// transactions; what became of it decides the next days.
#[test]
fn a_list_that_failed_is_left_out_of_the_next_requests() {
    use kontofux_core::PendingListFailure::{DialogEnded, LoginRefused, Refused};
    let wanted = |f: &Fixture, today| -> Vec<bool> {
        let plans = plan(&f.db, SyncScope::All, SyncOptions { today, history_from: None }, everything());
        plans.iter().flat_map(|plan| &plan.accounts).map(|account| account.fetch.pending_list).collect()
    };
    let connection = [false, false, true];
    for (failure, days, meanwhile) in
        [(Refused, 1, [false, true, true]), (DialogEnded, 1, connection), (LoginRefused, 7, connection)]
    {
        let mut f = fixture();
        assert_eq!(wanted(&f, TODAY), [true; 3]);
        let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
        let failed =
            AccountData { pending: PendingReport::Unknown, pending_list_failure: Some(failure), ..data(vec![]) };
        let results = vec![result_for(&plans[0].accounts[0], Ok(failed))];
        apply(&mut f.db, batches(&plans[0], results, Timestamp(1_000), TODAY).unwrap());

        assert_eq!(wanted(&f, TODAY), meanwhile, "{failure:?}");
        assert_eq!(wanted(&f, TODAY.add_days(days - 1)), meanwhile, "{failure:?}");
        assert_eq!(wanted(&f, TODAY.add_days(days)), [true; 3], "{failure:?}");
    }
}

fn link(synced_through: Option<Date>) -> AccountLink {
    AccountLink {
        source_start: None,
        extras: Default::default(),
        account_id: 1,
        connection_id: 1,
        backend_ref: None,
        iban: None,
        account_number: None,
        sub_account_id: None,
        last_sync: None,
        synced_through,
        services: None,
        depot_synced_through: None,
        backfill_due: false,
        statement_fetch: Default::default(),
    }
}

#[test]
fn the_first_sync_covers_the_last_ninety_days() {
    let range = transaction_range(&link(None), None, None, options());
    assert_eq!(range, DateRange { from: day(2, 20), to: Some(TODAY) });
    assert_eq!(range.from.days_until(TODAY) + 1, FIRST_SYNC_DAYS);
}

#[test]
fn later_syncs_overlap_the_last_one() {
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, None, options()).from, day(5, 5));
    // A long pause is caught up completely.
    assert_eq!(transaction_range(&link(Some(day(1, 15))), None, None, options()).from, day(1, 5));
}

#[test]
fn the_range_reaches_back_to_stored_pending_entries_but_not_beyond_the_first_sync_range() {
    let synced = link(Some(day(5, 15)));
    assert_eq!(transaction_range(&synced, Some(day(4, 30)), None, options()).from, day(4, 30));
    assert_eq!(transaction_range(&synced, Some(day(5, 12)), None, options()).from, day(5, 5));
    assert_eq!(transaction_range(&synced, Some(day(1, 2)), None, options()).from, day(5, 5));
}

/// After an update that keeps more of what banks say: once as far back as
/// a first sync, which needs no TAN where that needed none, then as ever.
#[test]
fn an_update_reads_the_first_sync_range_once_more() {
    let due = |link: AccountLink| AccountLink { backfill_due: true, ..link };
    let synced = due(link(Some(day(5, 15))));
    assert_eq!(transaction_range(&synced, None, None, options()).from, day(2, 20));
    assert_eq!(transaction_range(&synced, Some(day(4, 30)), None, options()).from, day(2, 20));
    let long_ago = due(link(Some(day(1, 15))));
    assert_eq!(transaction_range(&long_ago, None, None, options()).from, day(1, 5), "further back if that is due");
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(transaction_range(&synced, None, None, older).from, day(1, 1));

    let depot = due(AccountLink { depot_synced_through: Some(day(5, 15)), ..link(None) });
    assert_eq!(depot_movement_range(&depot, options()).from, day(2, 20));
    let long_ago = due(AccountLink { depot_synced_through: Some(day(1, 15)), ..link(None) });
    assert_eq!(depot_movement_range(&long_ago, options()).from, day(2, 20), "never further without being asked");
    assert_eq!(depot_movement_range(&depot, older).from, day(1, 1));
}

#[test]
fn older_history_can_be_requested() {
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, None, older).from, day(1, 1));
    let newer = SyncOptions { history_from: Some(day(5, 18)), ..options() };
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, None, newer).from, day(5, 5));
}

/// One source per account: every sync of a link that took its account over
/// reads all the days it compares with the account's bookings, and never
/// earlier ones; after that, never days before its first one.
#[test]
fn a_switched_link_reads_all_the_days_it_compares_and_never_earlier() {
    let switched = |synced_through| AccountLink { source_start: Some(day(5, 10)), ..link(synced_through) };
    let compared = Some(day(4, 24));
    let range = |link: &AccountLink, pending, reads, options| transaction_range(link, pending, reads, options).from;
    assert_eq!(range(&switched(None), None, compared, options()), day(4, 24));
    assert_eq!(range(&switched(Some(day(5, 15))), None, compared, options()), day(4, 24), "not from the 5th on");
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(range(&switched(None), Some(day(4, 1)), compared, older), day(4, 24));
    // Past the overlap: from its first day on.
    assert_eq!(range(&switched(Some(day(5, 20))), None, Some(day(5, 10)), older), day(5, 10));
    assert_eq!(range(&switched(Some(day(5, 25))), None, Some(day(5, 10)), options()), day(5, 15), "as ever");
    let backfill = AccountLink { backfill_due: true, ..switched(Some(day(5, 20))) };
    assert_eq!(range(&backfill, None, Some(day(5, 10)), options()), day(5, 10));
    // A first day chosen long ago: from its overlap on, not just the last
    // ninety days.
    let long_ago = |synced_through| AccountLink { source_start: Some(day(1, 15)), ..link(synced_through) };
    let before_newyear = Date::new(2025, 12, 30).unwrap();
    assert_eq!(range(&long_ago(None), None, Some(before_newyear), options()), before_newyear);
    // Where an old pending entry keeps the comparison going, it asks for no
    // more than a first sync, which needs no TAN.
    assert_eq!(range(&long_ago(Some(day(5, 15))), None, Some(day(1, 1)), options()), day(2, 20));
    // Compared days just beyond that don't make the sync need one either.
    let ninety_days = AccountLink { source_start: Some(day(3, 5)), ..link(None) };
    assert_eq!(range(&ninety_days, None, Some(day(2, 17)), options()), day(2, 20));
    // A first day chosen after today (a clock set back) still gives a range.
    let ahead = AccountLink { source_start: Some(day(12, 1)), ..link(None) };
    let today = DateRange { from: TODAY, to: Some(TODAY) };
    assert_eq!(transaction_range(&ahead, None, Some(day(11, 15)), options()), today);
}

/// The plan takes the days a switched link reads from the database: the
/// ten it compares, and six before them.
#[test]
fn the_plan_asks_a_switched_account_from_its_overlap_on() {
    let mut f = fixture();
    f.db.account_links.iter_mut().filter(|link| link.account_id == f.giro).for_each(|link| {
        link.source_start = Some(day(5, 10));
        link.synced_through = None;
    });

    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());

    let fetch = &plans[0].accounts[0].fetch;
    assert_eq!(fetch.transactions.map(|range| range.from), Some(day(4, 24)));
}

#[test]
fn a_clock_set_back_still_yields_a_valid_range() {
    let range = transaction_range(&link(Some(day(12, 31))), None, None, options());
    assert_eq!(range, DateRange { from: TODAY, to: Some(TODAY) });
}

// -- Results -------------------------------------------------------------------

fn remote(counterparty: &str, minor: i64, status: BookingStatus) -> RemoteTransaction {
    RemoteTransaction {
        booking_date: day(5, 18),
        value_date: Some(day(5, 19)),
        amount: eur(minor),
        status,
        counterparty_name: Some(counterparty.into()),
        counterparty_iban: Some("DE02120300000000202099".into()),
        counterparty_bic: Some("BYLADEM1001".into()),
        purpose: "Invoice 42".into(),
        end_to_end_reference: Some("E2E-1".into()),
        customer_reference: Some("KREF-1".into()),
        mandate_reference: Some("MREF-1".into()),
        creditor_id: Some("DE98ZZZ09999999999".into()),
        purpose_code: Some("GDDS".into()),
        transaction_code: Some("105".into()),
        booking_key: Some("NDDT".into()),
        booking_text: Some("SEPA-LASTSCHRIFT".into()),
        text_key_extension: Some("000".into()),
        primanota_number: Some("9310".into()),
        batch_reference: None,
        return_reason: None,
        bank_ref: Some("BANKREF-1".into()),
        external_id: Some("FI-1".into()),
        extras: kontofux_core::BankExtras::default(),
    }
}

fn data(transactions: Vec<RemoteTransaction>) -> AccountData {
    AccountData {
        booked_balance: Some(Balance { amount: eur(12_345), date: Some(day(5, 19)) }),
        available_balance: Some(Balance { amount: eur(10_000), date: None }),
        transactions: Some(transactions),
        read_range: None,
        incomplete: false,
        pending: kontofux_core::PendingReport::WithBooked,
        pending_list_failure: None,
        skipped_entries: 0,
        holdings: None,
        depot_movements: None,
        balance_details: kontofux_core::BankExtras::default(),
        statements: Vec::new(),
        movements_need_tan: false,
    }
}

/// The result for `planned`: with transactions, of the range asked for
/// unless `outcome` names one (as a backend reports the range it read).
fn result_for(planned: &PlannedAccount, mut outcome: Result<AccountData, BankError>) -> AccountFetchResult {
    if let Ok(data) = &mut outcome {
        if data.transactions.is_some() && data.read_range.is_none() {
            data.read_range = planned.fetch.transactions;
        }
    }
    AccountFetchResult { account: planned.fetch.account.clone(), outcome }
}

#[test]
fn bank_bookings_become_transactions_field_by_field() {
    let tx = to_transaction(remote("Stadtwerke", -4_200, BookingStatus::Booked));
    assert_eq!(tx.counterparty, "Stadtwerke");
    assert_eq!(tx.purpose, "Invoice 42");
    assert_eq!(tx.amount, eur(-4_200));
    assert_eq!((tx.booking_date, tx.value_date, tx.status.is_booked()), (day(5, 18), Some(day(5, 19)), true));
    assert_eq!(tx.counterparty_iban.as_deref(), Some("DE02120300000000202099"));
    assert_eq!(tx.counterparty_bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!(tx.end_to_end_reference.as_deref(), Some("E2E-1"));
    assert_eq!(tx.customer_reference.as_deref(), Some("KREF-1"));
    assert_eq!(tx.mandate_reference.as_deref(), Some("MREF-1"));
    assert_eq!(tx.creditor_id.as_deref(), Some("DE98ZZZ09999999999"));
    assert_eq!(tx.purpose_code.as_deref(), Some("GDDS"));
    assert_eq!(tx.transaction_code.as_deref(), Some("105"));
    assert_eq!(tx.booking_key.as_deref(), Some("NDDT"));
    assert_eq!(tx.booking_text.as_deref(), Some("SEPA-LASTSCHRIFT"));
    assert_eq!(tx.text_key_extension.as_deref(), Some("000"));
    assert_eq!(tx.primanota_number.as_deref(), Some("9310"));
    assert_eq!(tx.provenance.bank_ref.as_deref(), Some("BANKREF-1"));
    assert_eq!(tx.provenance.external_id.as_deref(), Some("FI-1"));
    assert_eq!((tx.category_id, tx.comment.as_deref(), tx.checkmark), (None, None, false));

    let anonymous =
        to_transaction(RemoteTransaction { counterparty_name: None, ..remote("x", -1, BookingStatus::Pending) });
    assert_eq!(anonymous.counterparty, "");
    assert!(!anonymous.status.is_booked());
}

/// What the bank says beyond balances and transactions goes through as it
/// is.
#[test]
fn what_is_said_about_the_account_and_in_statements_reaches_the_batch() {
    let said = |key, text: &str| {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(key, text);
        extras.build()
    };
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let details = said(keys::PRODUCT_NAME, "Giro");
    let notes = said(keys::NOTES, "Rechnungsabschluss");
    let first = AccountData {
        balance_details: details.clone(),
        statements: vec![RemoteStatement { day: Some(day(5, 18)), extras: notes.clone() }],
        ..data(Vec::new())
    };
    let results =
        vec![result_for(&plans[0].accounts[0], Ok(first)), result_for(&plans[0].accounts[1], Ok(data(Vec::new())))];

    let outcomes = batches(&plans[0], results, Timestamp(77), TODAY).unwrap();

    let batch = outcomes[0].result.as_ref().unwrap();
    assert_eq!(batch.balance_details, details);
    assert_eq!(batch.statements, [BankStatement { day: Some(day(5, 18)), extras: notes }]);
    assert!(outcomes[1].result.as_ref().unwrap().statements.is_empty());
}

#[test]
fn results_become_batches_and_errors_stay_per_account() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let failure = BankError::new(BankErrorKind::Rejected, "job rejected").with_bank_message("9010 Konto gesperrt");
    let results = vec![
        result_for(
            &plans[0].accounts[0],
            Ok(data(vec![remote("A", -1, BookingStatus::Booked), remote("B", -2, BookingStatus::Pending)])),
        ),
        result_for(&plans[0].accounts[1], Err(failure.clone())),
    ];

    let outcomes = batches(&plans[0], results, Timestamp(77), TODAY).unwrap();

    assert_eq!(outcomes.len(), 2);
    let batch = outcomes[0].result.as_ref().unwrap();
    assert_eq!((batch.connection_id, batch.account_id), (f.first, f.giro));
    assert_eq!((batch.fetched_at, batch.fetched_on), (Timestamp(77), TODAY));
    assert_eq!(batch.booked_balance, Some(SyncBalance { amount: eur(12_345), date: Some(day(5, 19)) }));
    assert_eq!(batch.available_balance, Some(SyncBalance { amount: eur(10_000), date: None }));
    let transactions = batch.transactions.as_ref().unwrap();
    assert_eq!((transactions.from, transactions.to), (day(2, 20), TODAY));
    assert_eq!(transactions.entries.len(), 2);
    assert_eq!(outcomes[1].account_id, f.savings);
    assert_eq!(outcomes[1].result, Err(failure));
}

#[test]
fn accounts_without_transaction_data_get_balances_only() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.card), options(), everything());
    let results = vec![result_for(
        &plans[0].accounts[0],
        Ok(AccountData { transactions: None, skipped_entries: 2, ..data(vec![]) }),
    )];

    let outcomes = batches(&plans[0], results, Timestamp(1), TODAY).unwrap();

    assert_eq!(outcomes[0].notes, SyncNotes { skipped_entries: 2, ..SyncNotes::default() });
    let batch = outcomes[0].result.as_ref().unwrap();
    assert!(batch.transactions.is_none() && batch.booked_balance.is_some());
}

#[test]
fn a_shortened_range_is_what_counts_as_synced_and_is_noted() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let read = DateRange { from: day(3, 1), to: None };
    let shortened = AccountData { read_range: Some(read), ..data(vec![remote("A", -1, BookingStatus::Booked)]) };

    let outcomes = batches(&plans[0], vec![result_for(&plans[0].accounts[0], Ok(shortened))], Timestamp(1), TODAY);

    let outcome = &outcomes.unwrap()[0];
    assert_eq!(outcome.notes, SyncNotes { kept_since: Some(day(3, 1)), ..SyncNotes::default() });
    let transactions = outcome.result.as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!((transactions.from, transactions.to, transactions.complete), (day(3, 1), TODAY, true));
}

/// West of Germany, or where a bank dates an entry on its next business day:
/// it is stored, and the days synced end today all the same.
#[test]
fn an_entry_dated_after_today_is_kept_and_read_again() {
    let mut f = fixture();
    let tomorrow = TODAY.add_days(1);
    let entries = || {
        [BookingStatus::Booked, BookingStatus::Pending, BookingStatus::Future]
            .map(|status| RemoteTransaction { booking_date: tomorrow, ..remote(&format!("{status:?}"), -1, status) })
            .to_vec()
    };
    for (new, again) in [(3, 0), (0, 2)] {
        let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
        assert!(plans[0].accounts[0].fetch.transactions.unwrap().from <= TODAY);
        let results = vec![result_for(&plans[0].accounts[0], Ok(data(entries())))];
        let reports = apply(&mut f.db, batches(&plans[0], results, Timestamp(1), TODAY).unwrap());
        let summary = reports[0].result.as_ref().unwrap();
        assert_eq!((summary.new_transactions, summary.updated_pending), (new, again), "{summary:?}");
        assert_eq!(f.db.transactions.len(), 3);
        assert_eq!(f.db.account_link(f.giro).unwrap().synced_through, Some(TODAY));
    }
}

/// Entries the bank sent that couldn't be used: the read is complete, but
/// what was read doesn't stand for all of it.
#[test]
fn unreadable_entries_are_told_to_the_database() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    for skipped_entries in [0, 2] {
        let data = AccountData { skipped_entries, ..data(vec![]) };
        let results = vec![result_for(&plans[0].accounts[0], Ok(data))];
        let outcomes = batches(&plans[0], results, Timestamp(1_000), TODAY).unwrap();
        let transactions = outcomes[0].result.as_ref().unwrap().transactions.as_ref().unwrap();
        assert_eq!((transactions.unreadable, transactions.complete), (skipped_entries > 0, true));
    }
}

#[test]
fn what_is_known_of_pending_entries_reaches_the_database() {
    let mut f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let mut synced = |pending, transactions| {
        let data = AccountData { pending, ..data(transactions) };
        let results = vec![result_for(&plans[0].accounts[0], Ok(data))];
        let outcomes = batches(&plans[0], results, Timestamp(1_000), TODAY).unwrap();
        apply(&mut f.db, outcomes).remove(0).result.unwrap()
    };
    assert_eq!(synced(PendingReport::Listed, vec![remote("A", -1, BookingStatus::Pending)]).new_transactions, 1);
    assert_eq!(synced(PendingReport::WithBooked, vec![]).removed_pending, 0, "the list named it");
    let without = synced(PendingReport::NeedsTan, vec![]);
    assert_eq!((without.removed_pending, without.pending_list_needs_tan), (0, true));
    assert_eq!(synced(PendingReport::Listed, vec![]).removed_pending, 1);
}

#[test]
fn an_incomplete_result_is_applied_as_such_and_noted() {
    let mut f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let partial = AccountData {
        incomplete: true,
        ..data(vec![remote("A", -1, BookingStatus::Booked), remote("B", -2, BookingStatus::Pending)])
    };
    let outcomes = batches(&plans[0], vec![result_for(&plans[0].accounts[0], Ok(partial))], Timestamp(1), TODAY);

    let reports = apply(&mut f.db, outcomes.unwrap());

    assert_eq!(reports[0].notes, SyncNotes { incomplete: true, ..SyncNotes::default() });
    assert_eq!(reports[0].result.as_ref().unwrap().new_transactions, 1, "the booked entry only");
    assert_eq!(f.db.account_link(f.giro).unwrap().synced_through, None, "synced again next time");
}

#[test]
fn results_that_dont_answer_the_plan_are_refused() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let ok = |planned: &PlannedAccount| result_for(planned, Ok(data(vec![])));
    let accounts = &plans[0].accounts;

    let too_few = vec![ok(&accounts[0])];
    let swapped = vec![ok(&accounts[1]), ok(&accounts[0])];
    for results in [too_few, swapped] {
        let error = batches(&plans[0], results, Timestamp(1), TODAY).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::Protocol);
    }

    let balances_only = SupportedOperations { balances: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), balances_only);
    let unrequested = vec![result_for(&plans[0].accounts[0], Ok(data(vec![])))];
    assert!(batches(&plans[0], unrequested, Timestamp(1), TODAY).is_err(), "transactions weren't asked for");
}

#[test]
fn applying_keeps_going_past_failed_accounts() {
    let mut f = fixture();
    let plans = plan(&f.db, SyncScope::All, options(), everything());
    let first: Vec<_> = vec![
        result_for(&plans[0].accounts[0], Ok(data(vec![remote("A", -1, BookingStatus::Booked)]))),
        result_for(&plans[0].accounts[1], Err(BankError::new(BankErrorKind::Network, "lost"))),
    ];
    let second = vec![result_for(&plans[1].accounts[0], Ok(data(vec![remote("C", -3, BookingStatus::Booked)])))];
    let mut outcomes = batches(&plans[0], first, Timestamp(5), TODAY).unwrap();
    outcomes.extend(batches(&plans[1], second, Timestamp(5), TODAY).unwrap());
    // The card account was removed while the data was being fetched.
    f.db.remove_account(f.card);

    let reports = apply(&mut f.db, outcomes);

    assert_eq!(reports.len(), 3);
    let summary = reports[0].result.as_ref().unwrap();
    assert_eq!((summary.new_transactions, summary.balance), (1, BalanceUpdate::Updated));
    assert!(matches!(reports[1].result, Err(AccountFailure::Bank(ref e)) if e.kind == BankErrorKind::Network));
    assert_eq!(reports[2].result, Err(AccountFailure::Database(SyncError::UnknownAccount(f.card))));
    let giro_tx: Vec<_> = f.db.transactions.iter().filter(|tx| tx.account_id == f.giro).collect();
    assert_eq!(giro_tx.len(), 1);
    assert_eq!(giro_tx[0].provenance.source, TransactionSource::BankSync { connection_id: f.first });
    assert_eq!(f.db.account(f.giro).unwrap().balance, eur(12_345));
    assert_eq!(f.db.account_link(f.savings).unwrap().last_sync, None, "a failed account isn't marked synced");
    assert_eq!(f.db.account_link(f.giro).unwrap().synced_through, Some(TODAY));
}

// -- Depots --------------------------------------------------------------------

use kontofux_banking::types::{
    MovementDirection, MovementIndicator, RemoteDepotMovements, RemoteHoldings, RemotePosition, RemoteSecurity,
    RemoteSecurityMovement,
};
use kontofux_core::depot::merge::HoldingsUpdate;
use kontofux_core::{Decimal, Isin, PriceUnit, Quantity, QuantityKind, SecurityPrice};

/// [`fixture`] with a securities account "Depot" (ref 13) linked to the
/// first connection; its id.
fn with_depot() -> (Fixture, u64) {
    let mut f = fixture();
    let depot = f.db.add_account("Investments", "Depot".into(), AccountType::Depot, eur(0));
    let remote =
        BankAccount { backend_ref: Some("13".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    f.db.link_bank_accounts(f.first, &[(remote, LinkDecision::Link(depot))]).unwrap();
    (f, depot)
}

fn set_services(db: &mut Database, connection: u64, backend_ref: &str, services: AccountServices) {
    let account = BankAccount { backend_ref: Some(backend_ref.into()), ..BankAccount::default() };
    assert!(db.set_link_services(connection, &account, services));
}

fn depot_services(holdings: Availability, depot_movements: Availability, tan: bool) -> AccountServices {
    AccountServices {
        holdings,
        depot_movements,
        statements_tan_required: false,
        more: Default::default(),
        holdings_tan_required: tan,
        ..services(Availability::NotOffered, Availability::NotOffered)
    }
}

fn planned_fetch(db: &Database, scope: SyncScope, account_id: u64) -> Option<AccountFetch> {
    plan(db, scope, options(), everything())
        .into_iter()
        .flat_map(|plan| plan.accounts)
        .find(|planned| planned.account_id == account_id)
        .map(|planned| planned.fetch)
}

#[test]
fn a_depot_is_synced_for_holdings_and_movements_only() {
    let (f, depot) = with_depot();

    let fetch = planned_fetch(&f.db, SyncScope::All, depot).expect("planned");

    assert!(!fetch.balances && fetch.transactions.is_none(), "a depot has no cash");
    assert!(fetch.holdings);
    assert_eq!(fetch.depot_movements, Some(DateRange { from: day(2, 20), to: Some(TODAY) }), "the first 90 days");
    use kontofux_banking::Validate;
    assert!(fetch.validate().is_ok());
}

#[test]
fn a_depots_movements_continue_from_its_last_complete_read() {
    let mut link = link(Some(day(5, 1)));
    assert_eq!(depot_movement_range(&link, options()), DateRange { from: day(2, 20), to: Some(TODAY) });
    link.depot_synced_through = Some(day(5, 15));
    assert_eq!(depot_movement_range(&link, options()).from, day(5, 5), "the transactions' progress doesn't count");
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(depot_movement_range(&link, older).from, day(1, 1), "older movements on request");
}

#[test]
fn an_automatic_range_of_movements_never_reaches_back_further_than_a_first_sync() {
    // A read that never completed (or a long pause) left the progress far
    // behind: the range grew past 90 days, and the bank asked for a TAN on
    // every sync, or refused.
    let mut link = link(None);
    link.depot_synced_through = Some(day(1, 2));

    assert_eq!(depot_movement_range(&link, options()), DateRange { from: day(2, 20), to: Some(TODAY) });
    let older = SyncOptions { history_from: Some(day(1, 5)), ..options() };
    let overlap = Date::new(2025, 12, 23).unwrap();
    assert_eq!(depot_movement_range(&link, older).from, overlap, "asked for: the gap is filled too");
}

#[test]
fn older_movements_are_fetched_only_for_the_depot_they_were_asked_for() {
    let (f, depot) = with_depot();
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    let fetch = |scope| {
        plan(&f.db, scope, older, everything())
            .into_iter()
            .flat_map(|plan| plan.accounts)
            .find(|planned| planned.account_id == depot)
            .and_then(|planned| planned.fetch.depot_movements)
            .map(|range| range.from)
    };

    assert_eq!(fetch(SyncScope::Account(depot)), Some(day(1, 1)));
    assert_eq!(fetch(SyncScope::Connection(f.first)), Some(day(2, 20)), "older transactions were asked for");
    let giro = plan(&f.db, SyncScope::Connection(f.first), older, everything())
        .into_iter()
        .flat_map(|plan| plan.accounts)
        .find(|planned| planned.account_id == f.giro)
        .and_then(|planned| planned.fetch.transactions);
    assert_eq!(giro.map(|range| range.from), Some(day(1, 1)), "the cash accounts' older transactions");
}

#[test]
fn only_the_depot_data_the_bank_offers_and_the_backend_supports_is_requested() {
    let (mut f, depot) = with_depot();
    set_services(&mut f.db, f.first, "13", depot_services(Availability::Offered, Availability::NotOffered, false));
    let fetch = planned_fetch(&f.db, SyncScope::All, depot).unwrap();
    assert!(fetch.holdings && fetch.depot_movements.is_none());

    set_services(&mut f.db, f.first, "13", depot_services(Availability::NotOffered, Availability::BankDecides, false));
    let fetch = planned_fetch(&f.db, SyncScope::All, depot).unwrap();
    assert!(!fetch.holdings && fetch.depot_movements.is_some(), "where the bank decides, Kontofux tries");

    set_services(&mut f.db, f.first, "13", depot_services(Availability::NotOffered, Availability::NotOffered, false));
    assert_eq!(planned_fetch(&f.db, SyncScope::All, depot), None, "a depot the bank offers nothing for");

    let cash_only = SupportedOperations { balances: true, transactions: true, ..SupportedOperations::default() };
    let (f, depot) = with_depot();
    let plans = plan(&f.db, SyncScope::All, options(), cash_only);
    assert!(plans.iter().flat_map(|plan| &plan.accounts).all(|planned| planned.account_id != depot));
}

#[test]
fn a_depot_whose_holdings_need_a_tan_is_synced_only_on_purpose() {
    let (mut f, depot) = with_depot();
    set_services(&mut f.db, f.first, "13", depot_services(Availability::Offered, Availability::Offered, true));

    assert_eq!(planned_fetch(&f.db, SyncScope::All, depot), None, "no TAN on every sync");
    assert!(planned_fetch(&f.db, SyncScope::Connection(f.first), depot).is_some_and(|fetch| fetch.holdings));
    assert!(planned_fetch(&f.db, SyncScope::Account(depot), depot).is_some_and(|fetch| fetch.holdings));
    assert!(planned_fetch(&f.db, SyncScope::All, f.giro).is_some(), "the other accounts are synced");
}

#[test]
fn a_linked_account_without_transactions_the_bank_offers_holdings_for_is_synced_as_a_depot() {
    let mut f = fixture();
    set_services(&mut f.db, f.first, "12", depot_services(Availability::Offered, Availability::Offered, false));

    let fetch = planned_fetch(&f.db, SyncScope::All, f.savings).unwrap();
    assert!(fetch.holdings && fetch.depot_movements.is_some() && !fetch.balances);

    // Not where the bank only leaves it open, nor with transactions: such
    // an account stays a cash account.
    let open = AccountServices {
        holdings: Availability::BankDecides,
        ..services(Availability::Offered, Availability::Offered)
    };
    set_services(&mut f.db, f.first, "12", open);
    let fetch = planned_fetch(&f.db, SyncScope::All, f.savings).unwrap();
    assert!(fetch.balances && !fetch.holdings && fetch.depot_movements.is_none());
    let offered =
        AccountServices { holdings: Availability::Offered, ..services(Availability::Offered, Availability::Offered) };
    set_services(&mut f.db, f.first, "11", offered);
    let booking = Transaction { account_id: f.giro, ..to_transaction(remote("A", -1, BookingStatus::Booked)) };
    f.db.transactions.push(booking);
    let fetch = planned_fetch(&f.db, SyncScope::All, f.giro).unwrap();
    assert!(fetch.balances && !fetch.holdings, "an account with transactions stays one");
}

fn security() -> RemoteSecurity {
    RemoteSecurity {
        isin: Some(Isin::new("DE0005140008").unwrap()),
        wkn: None,
        name: "Beispiel AG".into(),
        type_code: Some("111".into()),
        extras: kontofux_core::BankExtras::default(),
    }
}

fn units(mantissa: i64, scale: u8) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: Decimal::new(mantissa, scale).unwrap() }
}

fn price(euros: i64) -> SecurityPrice {
    SecurityPrice { value: Decimal::new(euros, 0).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) }
}

fn remote_holdings(incomplete: bool) -> RemoteHoldings {
    RemoteHoldings {
        as_of: Some(day(5, 19)),
        as_of_minutes: Some(1_050),
        total_value: Some(eur(150_000)),
        positions: vec![RemotePosition {
            security: security(),
            quantity: units(125, 1),
            price: Some(price(120)),
            price_date: Some(day(5, 19)),
            market_values: vec![eur(150_000)],
            cost_price: Some(price(100)),
            purchase_date: Some(day(1, 2)),
            extras: kontofux_core::BankExtras::default(),
        }],
        incomplete,
        skipped: 0,
        extras: kontofux_core::BankExtras::default(),
    }
}

fn remote_movements(range: DateRange, incomplete: bool) -> RemoteDepotMovements {
    RemoteDepotMovements {
        read_range: range,
        entries: vec![RemoteSecurityMovement {
            security: security(),
            direction: MovementDirection::Receipt,
            indicator: MovementIndicator::Settlement,
            quantity: units(125, 1),
            settlement: Some(eur(-125_000)),
            price: Some(price(100)),
            trade_date: Some(day(4, 2)),
            settlement_date: Some(day(4, 6)),
            reversal: false,
            narrative: "Kauf".into(),
            extras: kontofux_core::BankExtras::default(),
        }],
        incomplete,
        skipped: 0,
        statements: Vec::new(),
    }
}

fn depot_result(planned: &PlannedAccount, incomplete: bool) -> AccountFetchResult {
    let range = planned.fetch.depot_movements.expect("movements asked for");
    AccountFetchResult {
        account: planned.fetch.account.clone(),
        outcome: Ok(AccountData {
            holdings: Some(remote_holdings(incomplete)),
            depot_movements: Some(remote_movements(range, incomplete)),
            ..AccountData::default()
        }),
    }
}

fn depot_plan(db: &Database, account_id: u64) -> ConnectionPlan {
    let mut plans = plan(db, SyncScope::Account(account_id), options(), everything());
    assert_eq!(plans.len(), 1);
    plans.remove(0)
}

#[test]
fn holdings_and_movements_become_the_depots_snapshot_and_entries() {
    let (mut f, depot) = with_depot();
    let plan = depot_plan(&f.db, depot);
    let outcomes = batches(&plan, vec![depot_result(&plan.accounts[0], false)], Timestamp(9), TODAY).unwrap();
    let batch = outcomes[0].result.as_ref().unwrap();
    let holdings = batch.holdings.as_ref().unwrap();
    assert!(holdings.complete);
    assert_eq!(holdings.positions[0].security.type_code.as_deref(), Some("111"));
    let movements = batch.security_movements.as_ref().unwrap();
    assert_eq!((movements.from, movements.to, movements.complete), (day(2, 20), TODAY, true));
    assert_eq!(movements.entries[0].direction, kontofux_core::depot::merge::MovementDirection::Receipt);

    let reports = apply(&mut f.db, outcomes);

    let summary = reports[0].result.as_ref().unwrap();
    assert_eq!((summary.holdings, summary.balance), (HoldingsUpdate::Recorded, BalanceUpdate::Updated));
    assert_eq!(summary.new_security_entries, 1);
    assert_eq!(reports[0].notes, SyncNotes::default());
    assert_eq!(f.db.account(depot).unwrap().balance, eur(150_000), "the depot's value");
    assert_eq!(f.db.depot_snapshots(depot).len(), 1);
    assert_eq!(f.db.security_entries(depot).count(), 1);
    assert_eq!(f.db.account_link(depot).unwrap().depot_synced_through, Some(TODAY));
}

#[test]
fn an_incomplete_depot_read_is_applied_as_such_and_noted() {
    let (mut f, depot) = with_depot();
    let plan = depot_plan(&f.db, depot);
    let outcomes = batches(&plan, vec![depot_result(&plan.accounts[0], true)], Timestamp(9), TODAY).unwrap();
    assert!(outcomes[0].notes.depot_incomplete);

    let reports = apply(&mut f.db, outcomes);

    assert_eq!(reports[0].result.as_ref().unwrap().holdings, HoldingsUpdate::Incomplete);
    assert_eq!(f.db.account_link(depot).unwrap().depot_synced_through, None, "read again next time");
}

#[test]
fn depot_data_left_out_by_the_backend_is_counted_and_only_incomplete_holdings_hold_back() {
    let (f, depot) = with_depot();
    let plan = depot_plan(&f.db, depot);
    let mut result = depot_result(&plan.accounts[0], false);
    if let Ok(data) = &mut result.outcome {
        data.holdings.as_mut().unwrap().skipped = 2;
        data.depot_movements.as_mut().unwrap().skipped = 1;
        data.depot_movements.as_mut().unwrap().read_range.from = day(3, 1);
    }

    let outcomes = batches(&plan, vec![result], Timestamp(9), TODAY).unwrap();

    let notes = outcomes[0].notes;
    assert_eq!(
        (notes.skipped_entries, notes.kept_since),
        (3, None),
        "a depot's period may start at its first movement"
    );
    let batch = outcomes[0].result.as_ref().unwrap();
    assert!(!batch.holdings.as_ref().unwrap().complete, "the statement isn't all the bank holds");
    // Left out again on every sync: holding the range back for them would
    // make it grow until the bank asks for a TAN every time.
    assert!(batch.security_movements.as_ref().unwrap().complete, "the movements' range was read");
}

#[test]
fn an_incomplete_answer_of_movements_is_read_again() {
    let (f, depot) = with_depot();
    let plan = depot_plan(&f.db, depot);
    let mut result = depot_result(&plan.accounts[0], false);
    if let Ok(data) = &mut result.outcome {
        data.depot_movements.as_mut().unwrap().incomplete = true;
    }

    let outcomes = batches(&plan, vec![result], Timestamp(9), TODAY).unwrap();

    assert!(!outcomes[0].result.as_ref().unwrap().security_movements.as_ref().unwrap().complete);
}

#[test]
fn depot_data_that_wasnt_asked_for_is_refused() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let planned = &plans[0].accounts[0];
    let mut result = result_for(planned, Ok(data(vec![])));
    if let Ok(data) = &mut result.outcome {
        data.holdings = Some(remote_holdings(false));
    }
    assert!(batches(&plans[0], vec![result], Timestamp(1), TODAY).is_err());
}

#[test]
fn an_account_synced_as_a_depot_becomes_one_with_its_logins_checking_account_as_reference() {
    let mut f = fixture();
    // The savings account is no checking account; the giro is the only one.
    f.db.account_mut(f.savings).unwrap().account_type = AccountType::Savings;
    let services = depot_services(Availability::Offered, Availability::Offered, false);
    set_services(&mut f.db, f.first, "12", services);
    let mut plans = plan(&f.db, SyncScope::Account(f.savings), options(), everything());
    let plan = plans.remove(0);
    let outcomes = batches(&plan, vec![depot_result(&plan.accounts[0], false)], Timestamp(9), TODAY).unwrap();

    let reports = apply(&mut f.db, outcomes);

    assert!(reports[0].result.as_ref().unwrap().converted_to_depot);
    let account = f.db.account(f.savings).unwrap();
    assert_eq!(account.account_type, AccountType::Depot);
    assert_eq!(account.reference_account_id(), Some(f.giro));
}

#[test]
fn a_synced_savings_account_without_a_reference_gets_its_logins_checking_account() {
    let mut f = fixture();
    f.db.account_mut(f.savings).unwrap().account_type = AccountType::Savings;
    let mut plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let plan = plans.remove(0);
    let results = plan.accounts.iter().map(|account| result_for(account, Ok(data(Vec::new())))).collect();
    let outcomes = batches(&plan, results, Timestamp(9), TODAY).unwrap();

    let reports = apply(&mut f.db, outcomes);

    assert!(reports.iter().all(|report| report.result.is_ok()));
    assert_eq!(f.db.account(f.savings).unwrap().reference_account_id(), Some(f.giro));
    assert_eq!(f.db.account(f.giro).unwrap().reference_account_id(), None, "a checking account has none");
}

#[test]
fn sync_all_names_the_depots_it_leaves_out_for_a_tan() {
    let (mut f, depot) = with_depot();
    assert!(left_out_for_tan(&f.db, SyncScope::All).is_empty(), "no TAN needed");

    set_services(&mut f.db, f.first, "13", depot_services(Availability::Offered, Availability::Offered, true));

    assert_eq!(left_out_for_tan(&f.db, SyncScope::All), [depot]);
    assert!(left_out_for_tan(&f.db, SyncScope::Connection(f.first)).is_empty(), "synced on purpose");
    assert!(left_out_for_tan(&f.db, SyncScope::Account(depot)).is_empty());
}

/// Where only the movements need a TAN, the holdings are synced without:
/// the depot isn't left out, and says what is missing.
#[test]
fn sync_all_leaves_out_only_the_movements_where_only_they_need_a_tan() {
    let (mut f, depot) = with_depot();
    let plans = plan(&f.db, SyncScope::All, options(), everything());
    let plan = plans.iter().find(|plan| plan.accounts.iter().any(|planned| planned.account_id == depot)).unwrap();
    let Request::FetchAccountData { fetch, .. } = plan.request() else { panic!("a fetch") };
    assert!(fetch.movements_without_tan);
    let Request::FetchAccountData { fetch, .. } = depot_plan(&f.db, depot).request() else { panic!("a fetch") };
    assert!(!fetch.movements_without_tan, "on its own it is synced with a TAN");

    let results = plan.accounts.iter().map(|planned| {
        let mut result = match planned.account_id == depot {
            true => depot_result(planned, false),
            false => result_for(planned, Ok(data(Vec::new()))),
        };
        if let Some(data) = result.outcome.as_mut().ok().filter(|_| planned.account_id == depot) {
            (data.depot_movements, data.movements_need_tan) = (None, true);
        }
        result
    });
    let outcomes = batches(plan, results.collect(), Timestamp(9), TODAY).unwrap();
    let reports = apply(&mut f.db, outcomes);

    let report = reports.iter().find(|report| report.account_id == depot).unwrap();
    assert_eq!(report.notes, SyncNotes { movements_left_out: true, ..SyncNotes::default() });
    assert_eq!(report.result.as_ref().unwrap().holdings, HoldingsUpdate::Recorded);
    assert!(f.db.account(depot).unwrap().extras.has(keys::MOVEMENTS_NEED_TAN));
    assert_eq!(f.db.account_link(depot).unwrap().depot_synced_through, None, "they are still to be read");
}

#[test]
fn what_the_bank_says_about_a_depot_reaches_the_database() {
    let (mut f, depot) = with_depot();
    let said = |key, text: &str| {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(key, text);
        extras.build()
    };
    let plan = depot_plan(&f.db, depot);
    let mut result = depot_result(&plan.accounts[0], false);
    let data = result.outcome.as_mut().unwrap();
    let holdings = data.holdings.as_mut().unwrap();
    holdings.extras = said(keys::STATEMENT_NUMBER, "1");
    holdings.positions[0].extras = said(keys::PRICE_MARKET, "XETR");
    holdings.positions[0].security.extras = said(keys::ISSUER_COUNTRY, "DE");
    let movements = data.depot_movements.as_mut().unwrap();
    movements.entries[0].extras = said(keys::PRICE_MARKET, "XFRA");
    movements.statements = vec![RemoteStatement { day: Some(TODAY), extras: said(keys::STATEMENT_NUMBER, "2") }];

    apply(&mut f.db, batches(&plan, vec![result], Timestamp(9), TODAY).unwrap());

    let snapshot = f.db.depot_snapshots(depot)[0];
    assert_eq!(snapshot.extras.text(keys::STATEMENT_NUMBER), Some("1"));
    assert_eq!(snapshot.positions[0].extras.text(keys::PRICE_MARKET), Some("XETR"));
    assert_eq!(f.db.securities()[0].extras.text(keys::ISSUER_COUNTRY), Some("DE"));
    let entry = f.db.security_entries(depot).next().unwrap();
    assert_eq!(entry.extras.text(keys::PRICE_MARKET), Some("XFRA"));
    let statement = f.db.newest_statement(depot, |_| true).unwrap();
    assert_eq!(statement.extras.text(keys::STATEMENT_NUMBER), Some("2"));
}
