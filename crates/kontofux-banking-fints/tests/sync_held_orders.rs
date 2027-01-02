/* sync_held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The lists of the orders a bank holds, read along with a sync, against
//! the library's mock bank: in the sync's own dialog, after all account
//! data and before the statements. Nobody is asked for a TAN for them unless the
//! user wants them with one, and whatever goes wrong with them, the account
//! data arrive.

mod support;

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{AccountFetch, AccountRef, DateRange, FetchRequest, FetchedData, SyncStatements};
use kontofux_banking::{
    AccountHeldOrders, Answer, BankBackend, BankErrorKind, Event, HeldOrdersFetch, InstantOrder, InstantOutcome,
    Interrupted, OrderRequest, PaymentKind, PaymentOutcome, PaymentRequest, Progress, Prompt, SyncHeldOrders, Validate,
};
use kontofux_banking_fints::mapping::bank_date;
use kontofux_fints_banking::ops::{SepaDocument, StandingOrderSchedule as BankSchedule};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{ReturnCode, SegmentId};
use kontofux_fints_testkit::bank::{
    At, Fault, MockAccount, MockBalance, MockElectronicStatement, MockStandingOrder, MockTanMethod, Reshape, Sca,
    Scenario, Target, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{Availability, BankService, Currency, Date, Money, MoreServices};

use crate::support::app::{answers, connection, today, App};

const STANDING: Transaction = Transaction::StandingOrders;
const SCHEDULED: Transaction = Transaction::ScheduledTransfers;

/// A standing order of `iban`, monthly.
fn standing_order(iban: &str, order_id: &str) -> MockStandingOrder {
    let document = fixtures::listed_transfer_document(75_000, "KFX-RENT", "Miete", None);
    with_document(iban, order_id, document)
}

fn with_document(iban: &str, order_id: &str, document: SepaDocument) -> MockStandingOrder {
    let first = today().add_days(20);
    let first = Date::new(first.year(), first.month(), first.day().min(28)).unwrap();
    let schedule = BankSchedule::monthly(bank_date(first).unwrap(), 1, u8::try_from(first.day()).unwrap()).unwrap();
    MockStandingOrder::new(fixtures::iban(iban), order_id, document, schedule)
}

/// A bank with two accounts, each with a balance and a new statement; the
/// first holds three standing orders, listed over two pages, the second one.
fn bank() -> Scenario {
    let account = |iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER);
    let balance = |iban| MockBalance::new(fixtures::iban(iban), fixtures::euros(100), fixtures::date(11, 2));
    let statement =
        |iban, number| MockElectronicStatement::new(fixtures::iban(iban), number, fixtures::pdf_document(number));
    Scenario::new()
        .accounts(vec![account(fixtures::IBAN), account(fixtures::SECOND_IBAN)])
        .balance(balance(fixtures::IBAN))
        .balance(balance(fixtures::SECOND_IBAN))
        .electronic_statement(statement(fixtures::IBAN, 1))
        .electronic_statement(statement(fixtures::SECOND_IBAN, 2))
        .standing_order(standing_order(fixtures::IBAN, "STO-1"))
        .standing_order(standing_order(fixtures::IBAN, "STO-2"))
        .standing_order(standing_order(fixtures::IBAN, "STO-3"))
        .standing_order(standing_order(fixtures::SECOND_IBAN, "STO-4"))
        .standing_orders_per_page(2)
}

fn account(iban: &str) -> AccountRef {
    AccountRef { iban: Some(iban.into()), ..AccountRef::default() }
}

fn both_lists(iban: &str) -> HeldOrdersFetch {
    HeldOrdersFetch { account: account(iban), standing_orders: true, scheduled_transfers: true, ask_for_tan: false }
}

/// Both lists, also where the bank asks for a TAN.
fn both_lists_with_a_tan(iban: &str) -> HeldOrdersFetch {
    HeldOrdersFetch { ask_for_tan: true, ..both_lists(iban) }
}

/// A sync of both accounts with their lists and statements.
fn request() -> FetchRequest {
    let ibans = [fixtures::IBAN, fixtures::SECOND_IBAN];
    let range = DateRange { from: Date::new(2026, 11, 1).unwrap(), to: None };
    let fetch = |iban| AccountFetch {
        account: account(iban),
        balances: true,
        transactions: Some(range),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    };
    FetchRequest {
        accounts: ibans.map(fetch).into(),
        held_orders: ibans.map(both_lists).into(),
        instant_orders: vec![],
        statements: ibans.map(account).into(),
        movements_without_tan: true,
    }
}

/// Runs the sync `request` with the PIN and nothing else: a prompt for
/// anything more fails the test.
fn sync(app: &mut App, request: &FetchRequest) -> FetchedData {
    let data = app
        .run(
            |script| answers(script, &[fixtures::PIN]),
            |backend, op| backend.fetch_account_data(op, &connection(), request),
        )
        .unwrap();
    assert!(data.answers(request), "{data:?}");
    assert_eq!(data.validate(), Ok(()));
    let prompts = app.script.prompts();
    assert!(matches!(&prompts[..], [Prompt::Secret(_)]), "only the PIN is asked for: {prompts:?}");
    assert!(
        data.accounts.iter().all(|result| {
            result.outcome.as_ref().is_ok_and(|data| data.booked_balance.is_some() && data.transactions.is_some())
        }),
        "the account data arrive: {data:?}"
    );
    data
}

/// The steps the backend reported, in order.
fn steps(app: &App) -> Vec<Progress> {
    let events = app.script.events().into_iter();
    events.filter_map(|event| if let Event::Progress(step) = event { Some(step) } else { None }).collect()
}

/// What became of a list: how many orders it has, whether it is cut short,
/// and how many are left out; or why there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Became {
    Read(usize, bool, u32),
    NotOffered,
    NeedsTan,
    Failed(BankErrorKind),
    Ended(BankErrorKind),
    NotTried,
    Skipped,
}

fn became<T>(list: &Option<SyncHeldOrders<T>>) -> Became {
    match list.as_ref().expect("asked for") {
        SyncHeldOrders::Read(listing) => Became::Read(listing.orders.len(), listing.cut_short, listing.left_out),
        SyncHeldOrders::NotOffered => Became::NotOffered,
        SyncHeldOrders::NeedsTan => Became::NeedsTan,
        SyncHeldOrders::Failed(error) => Became::Failed(error.kind),
        SyncHeldOrders::Ended(error) => Became::Ended(error.kind),
        SyncHeldOrders::NotTried => Became::NotTried,
        SyncHeldOrders::Skipped => Became::Skipped,
    }
}

/// What became of the standing orders and the transfers of each account.
fn lists(data: &FetchedData) -> Vec<(Became, Became)> {
    let of = |held: &AccountHeldOrders| (became(&held.standing_orders), became(&held.scheduled_transfers));
    data.held_orders.iter().map(of).collect()
}

fn all(count: usize) -> Became {
    Became::Read(count, false, 0)
}

fn statements_fetched(data: &FetchedData) -> bool {
    data.statements.iter().all(|result| matches!(result.outcome, SyncStatements::Fetched(_)))
}

/// How many messages with this request segment the bank received.
fn sent(app: &App, segment: &str) -> usize {
    app.mock.ledger().messages().iter().filter(|message| message.contains(segment)).count()
}

#[test]
fn the_lists_come_in_the_sync_s_dialog_after_the_account_data_and_before_the_statements() {
    let mut app = App::new(bank());
    let transfer = OrderRequest::Transfer(PaymentRequest {
        order_ref: 1,
        account: account(fixtures::SECOND_IBAN),
        kind: PaymentKind::Scheduled(today().add_days(7)),
        payee_name: fixtures::PAYEE.into(),
        payee_iban: fixtures::PAYEE_IBAN.into(),
        payee_bic: None,
        amount: Money::from_minor(4_200, Currency::EUR),
        purpose: "Rechnung 7".into(),
        end_to_end_reference: "KFX-CSE-1".into(),
    });
    assert_eq!(app.send(&transfer).outcome, PaymentOutcome::Accepted);
    let dialogs = app.mock.ledger().dialogs_opened();

    let data = sync(&mut app, &request());

    assert_eq!(lists(&data), [(all(3), all(0)), (all(1), all(1))], "every page");
    assert!(statements_fetched(&data));
    assert_eq!(app.mock.ledger().dialogs_opened() - dialogs, 1);
    let expected = [
        Progress::LoggingIn,
        Progress::AccountData { account: 0 },
        Progress::AccountData { account: 1 },
        Progress::StandingOrders { account: 0 },
        Progress::ScheduledTransfers { account: 0 },
        Progress::StandingOrders { account: 1 },
        Progress::ScheduledTransfers { account: 1 },
        Progress::Statements { account: 0 },
        Progress::Statements { account: 1 },
    ];
    assert_eq!(steps(&app), expected);
    let ledger = app.mock.ledger();
    let messages = ledger.messages();
    let data_messages = ["HKSAL", "HKCAZ", "HKKAZ"];
    let last_data = messages.iter().rposition(|message| data_messages.iter().any(|id| message.contains(id)));
    assert!(last_data < messages.iter().position(|message| message.contains("HKCDB")));

    // Whole orders, but nothing that names them to the bank.
    let Some(SyncHeldOrders::Read(standing)) = &data.held_orders[0].standing_orders else { panic!("{data:?}") };
    let order = &standing.orders[0];
    assert_eq!((order.payment.payee_name.as_str(), order.payment.purpose.as_str()), (fixtures::PAYEE, "Miete"));
    assert_eq!((order.change, order.delete), (Availability::Offered, Availability::Offered));
    assert!(order.backend_ref.is_none());
    let Some(SyncHeldOrders::Read(scheduled)) = &data.held_orders[1].scheduled_transfers else { panic!("{data:?}") };
    assert_eq!(scheduled.orders[0].execution_date, today().add_days(7));
    assert!(scheduled.orders[0].backend_ref.is_none());
}

#[test]
fn only_the_lists_asked_for_are_read() {
    let mut app = App::new(bank());
    let one = HeldOrdersFetch { standing_orders: false, ..both_lists(fixtures::IBAN) };

    let data = sync(&mut app, &FetchRequest { held_orders: vec![one], ..request() });

    assert!(data.held_orders[0].standing_orders.is_none());
    assert_eq!((sent(&app, "HKCDB"), sent(&app, "HKCSB")), (0, 1));
}

/// An unreadable order is counted and leaves the list whole; a list the bank
/// cut is told apart from that.
#[test]
fn unreadable_orders_and_a_cut_list_are_told_apart() {
    let unreadable = SepaDocument::new(fixtures::pain_001(), b"<Document/>".to_vec());
    let broken = bank().standing_order(with_document(fixtures::IBAN, "STO-X", unreadable));
    let data = sync(&mut App::new(broken), &request());
    assert_eq!(lists(&data)[0].0, Became::Read(3, false, 1));

    let cut = Reshape::add(Target::Segment(SegmentId::from_static("HKCSB")), ReturnCode::TOUCHDOWN);
    let data = sync(&mut App::new(bank().reshape(At::Transaction(SCHEDULED), [cut])), &request());
    assert_eq!(lists(&data), [(all(3), Became::Read(0, true, 0)), (all(1), all(0))]);
    assert!(statements_fetched(&data));

    // Orders, and the word that there are more.
    let more = Reshape::add(Target::Segment(SegmentId::from_static("HKCDB")), ReturnCode::new(3080).unwrap());
    let one = FetchRequest { held_orders: vec![both_lists(fixtures::SECOND_IBAN)], ..request() };
    let data = sync(&mut App::new(bank().reshape(At::Transaction(STANDING), [more])), &one);
    assert_eq!(lists(&data), [(Became::Read(1, true, 0), all(0))]);
}

/// That there are no orders is for the bank to say: with the code for it, or
/// by calling the request done. An answer without any order that only warns,
/// here that there is more, is a failure and no list of none.
#[test]
fn an_answer_that_doesnt_say_there_are_none_is_no_empty_list() {
    let warns = |id| {
        let request = Target::Segment(SegmentId::from_static(id));
        [Reshape::Clear(request), Reshape::add(request, ReturnCode::new(3080).unwrap())]
    };
    let failed = Became::Failed(BankErrorKind::Rejected);
    let data = sync(&mut App::new(bank().reshape(At::Transaction(SCHEDULED), warns("HKCSB"))), &request());
    assert_eq!(lists(&data), [(all(3), failed), (all(1), all(0))], "the second account's answer has the code");
    assert!(statements_fetched(&data), "the dialog goes on");

    // The same for the standing orders, here with their segment missing.
    let one = FetchRequest { held_orders: vec![both_lists(fixtures::SECOND_IBAN)], ..request() };
    let omitted = [Reshape::Omit(SegmentId::from_static("HICDB"))];
    let standing = omitted.into_iter().chain(warns("HKCDB"));
    let data = sync(&mut App::new(bank().reshape(At::Transaction(STANDING), standing)), &one);
    assert_eq!(lists(&data), [(failed, all(0))]);
}

/// Some banks never send the code for an empty list, only that the request
/// was done.
#[test]
fn a_success_code_alone_is_a_list_of_none() {
    let done = |id| {
        let request = Target::Segment(SegmentId::from_static(id));
        [Reshape::Remove(ReturnCode::NO_ENTRIES), Reshape::Clear(request), Reshape::add(request, ReturnCode::EXECUTED)]
    };
    let scenario = Scenario::new()
        .accounts(vec![MockAccount::new(fixtures::iban(fixtures::IBAN), fixtures::HOLDER)])
        .balance(MockBalance::new(fixtures::iban(fixtures::IBAN), fixtures::euros(100_000), fixtures::date(11, 2)))
        .reshape(At::Transaction(STANDING), done("HKCDB"))
        .reshape(At::Transaction(SCHEDULED), done("HKCSB"));
    let all_data = request();
    let one = FetchRequest {
        accounts: all_data.accounts[..1].to_vec(),
        held_orders: vec![both_lists(fixtures::IBAN)],
        statements: vec![],
        ..all_data
    };
    let data = sync(&mut App::new(scenario), &one);
    assert_eq!(lists(&data), [(all(0), all(0))]);
}

/// Orders the bank lists in a way Kontofux doesn't know yet are there.
#[test]
fn orders_in_an_unknown_version_are_left_out_and_counted() {
    let newer = Reshape::Bytes {
        segment: SegmentId::from_static("HICDB"),
        find: b":4:2:".to_vec(),
        replace: b":4:9:".to_vec(),
    };
    let one = FetchRequest { held_orders: vec![both_lists(fixtures::SECOND_IBAN)], ..request() };
    let data = sync(&mut App::new(bank().reshape(At::Transaction(STANDING), [newer])), &one);
    assert_eq!(lists(&data), [(Became::Read(0, false, 1), all(0))]);
}

/// A TAN the bank's parameters announce: the bank isn't even asked.
#[test]
fn a_list_that_needs_a_tan_is_not_asked_for() {
    let mut app = App::new(bank().sca(STANDING, Sca::Required));

    let data = sync(&mut app, &request());

    assert_eq!(lists(&data), [(Became::NeedsTan, all(0)), (Became::NeedsTan, all(0))]);
    assert_eq!(sent(&app, "HKCDB"), 0);
    assert!(!steps(&app).iter().any(|step| matches!(step, Progress::StandingOrders { .. })));
    let more = app.report.as_ref().expect("a login report").accounts[0].services.more;
    assert!(more.needs_tan(BankService::StandingOrderList) && !more.needs_tan(BankService::ScheduledTransferList));
}

/// A bank that wants a TAN or an approval it didn't announce is asked without
/// one, so nothing reaches the user's phone; it refuses, the dialog goes on, and
/// it isn't asked for the other account's list.
#[test]
fn a_tan_nobody_announced_is_never_caused_and_the_dialog_goes_on() {
    let methods = [
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ];
    for (method, list, segment) in
        methods.iter().flat_map(|method| [(method, STANDING, "HKCDB"), (method, SCHEDULED, "HKCSB")])
    {
        let scenario = bank().tan_methods(vec![method.clone()]).sca(list, Sca::Required).hipins_without_tan(list);
        let mut app = App::with_method(scenario, method.id());
        let dialogs = app.mock.ledger().dialogs_opened();

        let data = sync(&mut app, &request());

        let expected = match list {
            STANDING => [(Became::NeedsTan, all(0)), (Became::NeedsTan, all(0))],
            _ => [(all(3), Became::NeedsTan), (all(1), Became::NeedsTan)],
        };
        assert_eq!(lists(&data), expected, "{method:?} {segment}");
        assert!(statements_fetched(&data), "after them, in the same dialog");
        let ledger = app.mock.ledger();
        assert_eq!((ledger.dialogs_opened() - dialogs, ledger.status_requests()), (1, 0));
        let asked: Vec<_> = ledger.messages().iter().filter(|message| message.contains(segment)).collect();
        assert!(matches!(&asked[..], [once] if !once.contains("HKTAN")), "{asked:?}");
    }
}

/// A bank that wants a TAN for a list and closes the dialog over it: that is a
/// failure like any other that ends it.
#[test]
fn a_refusal_that_closes_the_dialog_leaves_the_rest_untried() {
    let closed = ReturnCode::new(9800).unwrap();
    let scenario = bank()
        .sca(SCHEDULED, Sca::Required)
        .hipins_without_tan(SCHEDULED)
        .reshape(At::Transaction(SCHEDULED), [Reshape::add(Target::Message, closed)]);

    let data = sync(&mut App::new(scenario), &request());

    let lists = lists(&data);
    assert!(lists[0].0 == all(3) && matches!(lists[0].1, Became::Ended(_)), "{lists:?}");
    assert_eq!(lists[1], (Became::NotTried, Became::NotTried));
    assert!(data.statements.iter().all(|result| result.outcome == SyncStatements::NotTried), "{data:?}");
}

#[test]
fn a_list_the_bank_doesnt_offer_is_no_failure() {
    let mut app = App::new(bank().not_offered(SCHEDULED));
    let data = sync(&mut app, &request());
    assert_eq!(lists(&data), [(all(3), Became::NotOffered), (all(1), Became::NotOffered)]);
    let more = app.report.as_ref().expect("a login report").accounts[0].services.more;
    assert_eq!(MoreServices::availability(Some(more), BankService::ScheduledTransferList), Availability::NotOffered);

    // Not for one of the accounts.
    let balance = |iban| MockBalance::new(fixtures::iban(iban), fixtures::euros(100), fixtures::date(11, 2));
    let account = |iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER);
    let accounts = vec![account(fixtures::IBAN).forbid(STANDING), account(fixtures::SECOND_IBAN)];
    let scenario =
        Scenario::new().accounts(accounts).balance(balance(fixtures::IBAN)).balance(balance(fixtures::SECOND_IBAN));
    let data = sync(&mut App::new(scenario), &request());
    assert_eq!(lists(&data), [(Became::NotOffered, all(0)), (all(0), all(0))]);
}

#[test]
fn a_refused_list_is_only_its_own_result() {
    let refused = bank().reject(STANDING, ReturnCode::new(9010).unwrap(), "Auftrag abgelehnt");
    let data = sync(&mut App::new(refused), &request());
    let failed = Became::Failed(BankErrorKind::Rejected);
    assert_eq!(lists(&data), [(failed, all(0)), (failed, all(0))]);
    assert!(statements_fetched(&data));
    let Some(SyncHeldOrders::Failed(error)) = &data.held_orders[0].standing_orders else { panic!("{data:?}") };
    assert!(error.bank_message.as_ref().is_some_and(|text| text.contains("Auftrag abgelehnt")), "{error:?}");
}

/// The bank or the network ends the dialog over a list: the account data
/// read before are there, and what comes after wasn't tried.
#[test]
fn a_list_that_ends_the_dialog_costs_no_account_data() {
    for fault in [Fault::ConnectionLost(Delivery::Unknown), Fault::Garbage, Fault::Truncated] {
        let mut app = App::new(bank().fault(At::Transaction(SCHEDULED), fault));

        let data = sync(&mut app, &request());

        let lists = lists(&data);
        assert_eq!(lists[0].0, all(3), "read before");
        assert!(matches!(lists[0].1, Became::Ended(_)), "{lists:?}");
        assert_eq!(lists[1], (Became::NotTried, Became::NotTried));
        assert!(data.statements.iter().all(|result| result.outcome == SyncStatements::NotTried));
    }
}

/// Where the bank's list of pending transactions ended the dialog, the lists
/// don't log in again: that could ask for a TAN on their behalf.
#[test]
fn lists_never_log_in_again() {
    let transaction = Transaction::PendingTransactions;
    let mut app = App::new(bank().fault(At::Transaction(transaction), Fault::ConnectionLost(Delivery::Unknown)));
    let fetch = request();
    let last_only = FetchRequest { accounts: fetch.accounts[..1].to_vec(), ..fetch };

    let data = sync(&mut app, &last_only);

    assert_eq!(lists(&data), [(Became::NotTried, Became::NotTried), (Became::NotTried, Became::NotTried)]);
    assert!(statements_fetched(&data), "the statements log in for themselves, as before");
}

/// Runs the sync `request` with the PIN and what `script` adds; only the PIN and
/// TANs or approvals that may be skipped are asked for. The number of those.
fn sync_asking(
    app: &mut App,
    request: &FetchRequest,
    script: impl FnOnce(&ScriptedInteraction),
) -> (FetchedData, usize) {
    let data = app
        .run(
            |interaction| {
                answers(interaction, &[fixtures::PIN]);
                script(interaction);
            },
            |backend, op| backend.fetch_account_data(op, &connection(), request),
        )
        .unwrap();
    assert!(data.answers(request), "{data:?}");
    assert_eq!(data.validate(), Ok(()));
    let prompts = app.script.prompts();
    let (pin, others) = prompts.split_first().unwrap();
    assert!(matches!(pin, Prompt::Secret(_)) && others.iter().all(Prompt::is_skippable), "{prompts:?}");
    assert!(data.accounts.iter().all(|result| result.outcome.as_ref().is_ok_and(|data| data.booked_balance.is_some())));
    (data, others.len())
}

/// Both accounts' lists, with a TAN where the bank wants one.
fn asking_request() -> FetchRequest {
    let ibans = [fixtures::IBAN, fixtures::SECOND_IBAN];
    FetchRequest { held_orders: ibans.map(both_lists_with_a_tan).into(), ..request() }
}

/// Where the user wants the lists with a TAN, each list the bank wants one for
/// asks for it, announced or not.
#[test]
fn a_list_the_user_wants_with_a_tan_comes_once_it_is_given() {
    let methods = [
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ];
    for (method, announced) in methods.iter().flat_map(|method| [(method, true), (method, false)]) {
        let mut scenario =
            bank().standing_orders_per_page(50).tan_methods(vec![method.clone()]).sca(STANDING, Sca::Required);
        if !announced {
            scenario = scenario.hipins_without_tan(STANDING);
        }
        let mut app = App::with_method(scenario, method.id());
        let dialogs = app.mock.ledger().dialogs_opened();

        let (data, asked) = sync_asking(&mut app, &asking_request(), |script| {
            for _ in 0..2 {
                match method.id() == fixtures::decoupled_method() {
                    true => script.answer(Answer::CheckNow),
                    false => answers(script, &[fixtures::TAN]),
                }
            }
        });

        assert_eq!((lists(&data), asked), (vec![(all(3), all(0)), (all(1), all(0))], 2), "{method:?} {announced}");
        assert!(statements_fetched(&data));
        assert_eq!(app.mock.ledger().dialogs_opened() - dialogs, 1);
        let Some(SyncHeldOrders::Read(standing)) = &data.held_orders[0].standing_orders else { panic!("{data:?}") };
        assert!(standing.orders.iter().all(|order| order.backend_ref.is_none()), "nothing that names them");
    }
}

/// A skipped TAN costs its own list and nothing else, and leaves nothing behind
/// for the next sync.
#[test]
fn a_skipped_tan_costs_only_its_list() {
    for method in [
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ] {
        let scenario = bank().tan_methods(vec![method.clone()]).sca(STANDING, Sca::Required);
        let mut app = App::with_method(scenario, method.id());
        let dialogs = app.mock.ledger().dialogs_opened();

        let (data, asked) = sync_asking(&mut app, &asking_request(), |script| {
            script.answer(Answer::Skip);
            script.answer(Answer::Skip);
        });

        assert_eq!((lists(&data), asked), (vec![(Became::Skipped, all(0)), (Became::Skipped, all(0))], 2));
        assert!(statements_fetched(&data), "after them, in the same dialog");
        let ledger = app.mock.ledger();
        assert_eq!((ledger.dialogs_opened() - dialogs, ledger.status_requests()), (1, 0));
        drop(ledger);
        assert_eq!(lists(&sync(&mut app, &request()))[0], (Became::NeedsTan, all(0)));
    }
}

/// Whatever else becomes of the TAN, the account data and the lists read before
/// are there.
#[test]
fn a_tan_that_goes_wrong_never_costs_the_account_data() {
    let asking = || App::new(bank().sca(STANDING, Sca::Required));
    let without = both_lists(fixtures::SECOND_IBAN);
    let mixed = FetchRequest { held_orders: vec![both_lists_with_a_tan(fixtures::IBAN), without], ..request() };
    let not_asked = (Became::NeedsTan, all(0));

    let (data, _) = sync_asking(&mut asking(), &mixed, |script| answers(script, &["000000"]));
    assert_eq!(lists(&data), [(Became::Ended(BankErrorKind::TanRefused), Became::NotTried), not_asked]);

    let (data, _) = sync_asking(&mut asking(), &mixed, |script| script.answer(Answer::Cancel));
    assert_eq!(lists(&data), [(Became::NotTried, Became::NotTried), not_asked], "cancelled");

    let (data, _) = sync_asking(&mut asking(), &mixed, |script| script.fail(Interrupted::TimedOut));
    assert_eq!(lists(&data), [(Became::Skipped, Became::NotTried), not_asked], "nobody answered in time");
}

/// How a status request is answered when the user refuses the approval in the
/// bank's app: 9941 for the `HKTAN`.
fn approval_refused() -> Vec<Reshape> {
    let hktan = Target::Segment(SegmentId::from_static("HKTAN"));
    vec![
        Reshape::MessageCode(ReturnCode::PARTLY_FAULTY),
        Reshape::Clear(hktan),
        Reshape::add(hktan, ReturnCode::TAN_INVALID),
        Reshape::Omit(SegmentId::from_static("HITAN")),
    ]
}

/// After a refused TAN or approval nothing that could ask for another one has
/// its turn: a generator out of step would give only wrong ones, and a bank
/// may lock the TAN method after a few.
#[test]
fn after_a_refused_tan_nobody_is_asked_for_another_one() {
    let methods = [
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ];
    for method in methods {
        let decoupled = method.id() == fixtures::decoupled_method();
        let mut scenario = bank()
            .standing_orders_per_page(50)
            .tan_methods(vec![method.clone()])
            .sca(STANDING, Sca::Required)
            .sca(SCHEDULED, Sca::Required)
            .sca(Transaction::ElectronicStatementPdf, Sca::Required);
        if decoupled {
            scenario = scenario.reshape(At::StatusRequest, approval_refused());
        }
        let mut app = App::with_method(scenario, method.id());

        let (data, asked) = sync_asking(&mut app, &asking_request(), |script| match decoupled {
            true => script.answer(Answer::CheckNow),
            false => answers(script, &["000000"]),
        });

        assert_eq!(asked, 1, "{method:?}");
        let refused = (Became::Ended(BankErrorKind::TanRefused), Became::NotTried);
        assert_eq!(lists(&data), [refused, (Became::NotTried, Became::NotTried)], "{method:?}");
        assert!(data.statements.iter().all(|result| result.outcome == SyncStatements::NotTried), "{data:?}");
    }
}

/// Two TAN methods, and how the bank answers when its TAN or approval is
/// refused.
fn refusing(scenario: Scenario, decoupled: bool) -> App {
    let method = match decoupled {
        true => MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
        false => MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
    };
    let scenario = scenario.tan_methods(vec![method.clone()]);
    let scenario = if decoupled { scenario.reshape(At::StatusRequest, approval_refused()) } else { scenario };
    App::with_method(scenario, method.id())
}

/// The sync `request` in which the first TAN or approval is refused, and how
/// often one was asked for.
fn sync_refused(app: &mut App, request: &FetchRequest, decoupled: bool) -> (FetchedData, usize) {
    let data = app
        .run(
            |script| {
                answers(script, &[fixtures::PIN]);
                match decoupled {
                    true => script.answer(Answer::CheckNow),
                    false => answers(script, &["000000"]),
                }
            },
            |backend, op| backend.fetch_account_data(op, &connection(), request),
        )
        .unwrap();
    assert!(data.answers(request), "{data:?}");
    (data, app.script.prompts().len() - 1)
}

/// The same for the account data themselves: the second account isn't asked a
/// TAN for, and nothing optional after them is tried or blamed.
#[test]
fn after_a_refused_tan_for_account_data_nobody_is_asked_for_another_one() {
    for decoupled in [false, true] {
        let scenario = bank()
            .standing_orders_per_page(50)
            .sca(Transaction::StatementCamt, Sca::Required)
            .sca(STANDING, Sca::Required)
            .sca(SCHEDULED, Sca::Required)
            .sca(Transaction::ElectronicStatementPdf, Sca::Required);
        for held_orders in [asking_request().held_orders, request().held_orders] {
            let mut app = refusing(scenario.clone(), decoupled);
            let instant = InstantOrder { order_ref: 1, account: account(fixtures::IBAN), order_id: "IP-1".into() };
            let wanted = FetchRequest { held_orders, instant_orders: vec![instant], ..asking_request() };

            let (data, asked) = sync_refused(&mut app, &wanted, decoupled);

            assert_eq!(asked, 1, "{decoupled}");
            let kinds: Vec<_> = data.accounts.iter().map(|result| result.outcome.as_ref().unwrap_err().kind).collect();
            assert_eq!(kinds, [BankErrorKind::TanRefused; 2]);
            assert_eq!(lists(&data), [(Became::NotTried, Became::NotTried), (Became::NotTried, Became::NotTried)]);
            assert!(data.statements.iter().all(|result| result.outcome == SyncStatements::NotTried), "{data:?}");
            assert_eq!(data.instant_orders[0].outcome, InstantOutcome::NotAnswered);
            assert_eq!(["HKCDB", "HKIPS", "HKEKP"].map(|segment| sent(&app, segment)), [0; 3]);
        }
    }
}

/// An account the bank gives without a TAN still comes, also after one that
/// wanted one.
#[test]
fn after_a_refused_tan_an_account_without_one_is_still_read() {
    for decoupled in [false, true] {
        let mut app = refusing(bank().sca(Transaction::StatementCamt, Sca::Required), decoupled);
        let mut wanted = FetchRequest { held_orders: vec![], statements: vec![], ..request() };
        wanted.accounts.push(AccountFetch { transactions: None, ..wanted.accounts[1].clone() });

        let (data, asked) = sync_refused(&mut app, &wanted, decoupled);

        assert_eq!(asked, 1);
        for result in &data.accounts[..2] {
            assert_eq!(result.outcome.as_ref().unwrap_err().kind, BankErrorKind::TanRefused);
        }
        assert!(data.accounts[2].outcome.as_ref().is_ok_and(|data| data.booked_balance.is_some()), "{data:?}");
    }
}

/// What may ask comes after everything that never does, whatever the order in
/// the request.
#[test]
fn lists_that_may_ask_come_after_those_that_dont() {
    let mut app = App::new(bank());
    let held_orders = vec![both_lists_with_a_tan(fixtures::IBAN), both_lists(fixtures::SECOND_IBAN)];

    let (data, asked) = sync_asking(&mut app, &FetchRequest { held_orders, ..request() }, |_| {});

    assert_eq!((lists(&data), asked), (vec![(all(3), all(0)), (all(1), all(0))], 0), "each in its place");
    let expected = [
        Progress::StandingOrders { account: 1 },
        Progress::ScheduledTransfers { account: 1 },
        Progress::StandingOrders { account: 0 },
        Progress::ScheduledTransfers { account: 0 },
        Progress::Statements { account: 0 },
        Progress::Statements { account: 1 },
    ];
    let steps = steps(&app);
    let first = steps.iter().position(|step| matches!(step, Progress::StandingOrders { .. })).unwrap();
    assert_eq!(steps[first..], expected, "and each read once");
}

/// Beyond what a list takes the orders are left out and counted: the bank
/// sent them all.
#[test]
fn orders_beyond_the_limit_are_left_out_and_counted() {
    let most = kontofux_banking::validate::MAX_HELD_ORDERS;
    let purpose = "Miete ".repeat(23);
    let document = || fixtures::listed_transfer_document(75_000, "KFX-RENT", purpose.trim(), None);
    let mut scenario = bank().standing_orders_per_page(50);
    for number in 0..most {
        scenario = scenario.standing_order(with_document(fixtures::IBAN, &format!("L-{number}"), document()));
    }

    let data = sync(&mut App::new(scenario), &request());

    assert_eq!(lists(&data), [(Became::Read(most, false, 3), all(0)), (all(1), all(0))]);
}
