/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of what the adapter reads back from the app, from files
//! and from the bank: the references to held orders it handed out (stored
//! in the app's database), statement files (camt, MT940/MT942) read by the
//! library and mapped by the adapter, and a depot's statements of holdings
//! (MT 535) and movements (MT 536) a bank sends, read in a sync against
//! the library's mock bank and mapped by the adapter.
//! Whatever the bytes, reading returns, in bounded time and memory, and
//! what it reads is within the bounds it promises.

mod support;

use base64ct::{Base64UrlUnpadded, Encoding};
use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{
    AccountFetch, AccountRef as RemoteAccountRef, DateRange, FetchRequest, FileFormat, ImportFileRequest,
};
use kontofux_banking::validate::{Validate, MAX_IMPORT_FILE_LEN};
use kontofux_banking::{BankBackend, SetupRequest, SetupResponse};
use kontofux_banking_fints::held_ref;
use kontofux_banking_fints::import::read_file;
use kontofux_fints_banking::ops::{Payload, PayloadFormat, StandingOrder, StandingOrderSchedule};
use kontofux_fints_banking::{AccountRef, Iban, OrderId, SepaDescriptor, Time, VirtualDate};
use kontofux_fints_testkit::bank::{MockBank, MockDepot, Scenario};
use kontofux_fints_testkit::fixtures;
use kontofux_fuzz::{xml, Campaign, TrackingAllocator};
use kontofux_model::{BackendState, Date};

use crate::support::app::{answers, connection, App};
use crate::support::depot::{bond, shares_and_fund, total, DEPOT_IBAN, DEPOT_NUMBER, MOVEMENTS};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

/// A reference to a listed standing order, as the listing hands it out.
fn standing_order_reference() -> String {
    let schema = SepaDescriptor::new("urn:iso:std:iso:20022:tech:xsd:pain.001.001.09").unwrap();
    let first = VirtualDate::new(2027, 4, 31).unwrap();
    let order = StandingOrder::from_order_id(
        AccountRef::sepa(Iban::parse("DE89370400440532013000").unwrap(), None),
        OrderId::new("STO-1").unwrap(),
        StandingOrderSchedule::monthly(first, 1, 99).unwrap(),
    )
    .with_document(Payload::new(PayloadFormat::Sepa(schema), b"<Document/>".to_vec()))
    .with_execution_time(Time::new(7, 30, 0).unwrap());
    held_ref::of_standing_order(&order).unwrap()
}

#[test]
fn held_order_references_read_safely() {
    let reference = standing_order_reference();
    let body = Base64UrlUnpadded::decode_vec(reference.strip_prefix(held_ref::HELD_REF_PREFIX).unwrap()).unwrap();
    let account = AccountRef::sepa(Iban::parse("DE89370400440532013000").unwrap(), None);
    Campaign::new("held reference", [body]).iterations(5_000).max_len(4 << 10).max_allocation(1 << 20).run(|data| {
        let mutated = format!("{}{}", held_ref::HELD_REF_PREFIX, Base64UrlUnpadded::encode_string(data));
        if let Ok(order) = held_ref::standing_order(account.clone(), &mutated) {
            assert!(order.document().is_some(), "a held order comes with its document");
        }
        let _ = held_ref::scheduled_transfer(account.clone(), &mutated);
    });
}

const CAMT_FIXTURES: [&[u8]; 4] = [
    include_bytes!("fixtures/bank-data.camt.xml"),
    include_bytes!("fixtures/statement.camt.xml"),
    include_bytes!("fixtures/batch-and-duplicates.camt.xml"),
    include_bytes!("fixtures/batch-v02.camt.xml"),
];

const MT940: &[u8] = b":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
:61:2601020102D12,50NDDTKREF1//BANKREF-9\r\n\
:86:105?00SEPA-LASTSCHRIFT?109310?20EREF+E2E-9?21SVWZ+Rechnung 9?30BYLADEM1001\r\n\
?31DE12500105170648489890?32Stadtwerke?34997\r\n\
:61:2601020102RC5,00NTRFNONREF//REF-1\r\n/OCMT/USD14,00//CHGS/EUR0,50/\r\n\
:86:166?20SVWZ+Storno?21ABWA+Holding?3037040044?310532013001\r\n:62F:C260102EUR87,50\r\n-";

/// MT940/MT942 fields, so mutations reach the field readers.
const SWIFT_TOKENS: &[&str] = &[
    ":20:",
    ":25:",
    ":28C:",
    ":60F:",
    ":60M:",
    ":61:",
    ":86:",
    ":62F:",
    ":62M:",
    ":64:",
    ":34F:",
    ":13D:",
    "?20",
    "?32",
    "EREF+",
    "SVWZ+",
    "C",
    "D",
    "RC",
    "RD",
    "EUR",
    "JPY",
    ",",
    "999999999999999,99",
    "\r\n-\r\n",
    "{4:",
];

/// camt tags, so mutations reach the mapping behind the XML reader.
const CAMT_TOKENS: &[&str] = &[
    "<Ntry>",
    "</Ntry>",
    "<Amt Ccy=\"EUR\">",
    "<Amt Ccy=\"JPY\">",
    "</Amt>",
    "<CdtDbtInd>DBIT</CdtDbtInd>",
    "<BookgDt><Dt>2026-02-30</Dt></BookgDt>",
    "<DtTm>2026-05-04T10:00:00</DtTm>",
    "<Sts>PDNG</Sts>",
    "<Sts><Cd>INFO</Cd></Sts>",
    "<RvslInd>true</RvslInd>",
    "<ValDt><Dt>2026-05-04</Dt></ValDt>",
    "<Othr><Id>12030000/202051</Id></Othr>",
    "<Bal>",
    "<IBAN>DE02120300000000202051</IBAN>",
    "99999999999999999999.99",
    "-0.01",
    "&amp;",
    "&#xFFFF;",
    "<![CDATA[x]]>",
    "<!--",
];

/// Values the camt generator puts into elements and attributes: amounts at
/// and beyond the limits of `Money`, impossible dates, odd currencies and
/// indicators, long and non-ASCII text.
const CAMT_VALUES: &[&str] = &[
    "0",
    "-1",
    "0.001",
    "1e5",
    "92233720368547758.07",
    "92233720368547758.08",
    "184467440737095516.16",
    "99999999999999999999999.99",
    ".5",
    "1,00",
    " 12.30 ",
    "",
    "EUR",
    "JPY",
    "BHD",
    "XXX",
    "eur",
    "€",
    "CRDT",
    "DBIT",
    "BOOK",
    "PDNG",
    "INFO",
    "FUTR",
    "true",
    "2026-02-29",
    "2026-13-01",
    "0000-01-01",
    "9999-12-31",
    "2026-05-04T25:61:00+14:00",
    "DE00000000000000000000",
    "ÄÖÜ äöü ß 🙂",
    "&lt;&amp;&gt;",
    "\u{0}",
];

/// Reads `data` as a statement file; whatever it gives must be what the
/// protocol carries.
fn read_safely(data: &[u8], format: Option<FileFormat>) {
    let Ok(file) = read_file(&ImportFileRequest::statement(format, data.to_vec())) else { return };
    assert_eq!(file.validate(), Ok(()), "within the protocol's bounds");
    if let Some(format) = format {
        assert_eq!(file.format, format);
    }
    for account in &file.accounts {
        assert_eq!(account.validate(), Ok(()));
        for transaction in account.data.transactions.iter().flatten() {
            assert_eq!(transaction.validate(), Ok(()));
        }
    }
}

#[test]
fn import_camt_files_read_safely() {
    Campaign::new("camt files", CAMT_FIXTURES)
        .dictionary(CAMT_TOKENS)
        .generator(|rng, corpus| {
            let document = rng.pick(corpus);
            xml::mutate_values(rng, document, CAMT_VALUES)
        })
        .iterations(3_000)
        .max_len(256 << 10)
        .max_allocation(4 << 20)
        .run(|data| {
            read_safely(data, None);
            read_safely(data, Some(FileFormat::Camt));
        });
}

#[test]
fn import_swift_files_read_safely() {
    Campaign::new("MT940 files", [MT940])
        .dictionary(SWIFT_TOKENS)
        .iterations(3_000)
        .max_len(64 << 10)
        .max_allocation(4 << 20)
        .run(|data| {
            read_safely(data, None);
            read_safely(data, Some(FileFormat::Mt940));
            read_safely(data, Some(FileFormat::Mt942));
        });
}

/// Deeply nested unknown elements are refused or skipped without
/// recursion trouble.
#[test]
fn import_of_deeply_nested_camt_returns() {
    let depth = 100_000;
    let mut document =
        String::from("<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:camt.053.001.08\"><BkToCstmrStmt>");
    document.push_str(&"<X>".repeat(depth));
    document.push_str(&"</X>".repeat(depth));
    document.push_str("</BkToCstmrStmt></Document>");
    assert!(document.len() < MAX_IMPORT_FILE_LEN);
    read_safely(document.as_bytes(), None);
}

/// MT 535 and MT 536 fields and values, so mutations reach the readers
/// of each field and the adapter's mapping behind them.
const DEPOT_TOKENS: &[&str] = &[
    ":16R:FIN\r\n",
    ":16S:FIN\r\n",
    ":16R:TRAN\r\n",
    ":16R:SUBBAL\r\n",
    ":28E:1/MORE",
    ":35B:ISIN DE0005140008\r\n",
    ":35B:/DE/A0RPWH\r\n",
    ":93B::AGGR//UNIT/",
    ":93B::AGGR//FAMT/",
    ":36B::PSTA//UNIT/",
    ":36B::PSTA//FAMT/",
    ":90B::MRKT//ACTU/EUR",
    ":90A::MRKT//PRCT/",
    ":19A::HOLD//EUR",
    ":19A::HOLD//NUSD",
    ":19A::PSTA//NEUR",
    ":19A::HOLP//EUR",
    ":98A::PRIC//",
    ":98A::ESET//",
    ":98A::SETT//",
    ":98C::STAT//",
    ":69A::STAT//",
    ":70E::HOLD//1STK+111+00081+DE+20250115\r\n",
    ":70E::HOLD//1XYZ+",
    ":22H::REDE//RECE",
    ":22H::REDE//DELI",
    ":22F::TRAN//CORP",
    ":25D::MOVE//REVE",
    "99999999999999999999,99",
    "9223372036854775807,",
    "0,000000000000000001",
    "0,",
    "-1,",
    "20260230",
    "\r\n-",
];

/// What the mock bank's login looks like to the app once set up: the
/// login's state and the depot's reference, read once (a setup per input
/// would take most of the time).
struct DepotLogin {
    state: BackendState,
    depot: RemoteAccountRef,
}

fn depot_scenario(holdings: Vec<u8>, movements: Vec<u8>) -> Scenario {
    Scenario::new()
        .depot(MockDepot::new(fixtures::iban(DEPOT_IBAN)).holdings(vec![holdings]).transactions(vec![movements]))
}

fn holdings_document() -> Vec<u8> {
    (shares_and_fund("1/MORE", &total("3679,45")) + &bond("2/LAST", "")).into_bytes()
}

fn depot_login() -> DepotLogin {
    let mut app = App::new(depot_scenario(holdings_document(), MOVEMENTS.as_bytes().to_vec()));
    let request = SetupRequest::RefreshAccounts { connection: connection() };
    let response = app.run(|script| answers(script, &[fixtures::PIN]), |backend, op| backend.setup(op, &request));
    let Ok(SetupResponse::Accounts(accounts)) = response else { panic!("not accounts: {response:?}") };
    let depot = accounts
        .into_iter()
        .find(|account| account.reference.account_number.as_deref() == Some(DEPOT_NUMBER))
        .expect("the depot is listed")
        .reference;
    DepotLogin { state: app.state.expect("the login's state"), depot }
}

/// Syncs the depot's holdings and movements from a bank sending
/// `holdings` and `movements`; whatever they hold, the result is what the
/// protocol carries. Returns how many positions and movements came through.
fn sync_depot_safely(login: &DepotLogin, holdings: Vec<u8>, movements: Vec<u8>) -> usize {
    let mut app = App {
        mock: MockBank::new(depot_scenario(holdings, movements)),
        state: Some(login.state.clone()),
        settled: Vec::new(),
        report: None,
        script: ScriptedInteraction::new(),
    };
    let november = DateRange { from: Date::new(2026, 11, 1).unwrap(), to: Some(Date::new(2026, 11, 30).unwrap()) };
    let fetch = AccountFetch {
        account: login.depot.clone(),
        balances: false,
        transactions: None,
        holdings: true,
        pending_list: true,
        depot_movements: Some(november),
    };
    let request = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![fetch],
        movements_without_tan: false,
        statements: vec![],
    };
    let results = app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN, fixtures::TAN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request),
    );
    let Ok(results) = results else { return 0 };
    let mut read = 0;
    for result in &results.accounts {
        assert_eq!(result.validate(), Ok(()), "within the protocol's bounds: {result:?}");
        if let Ok(data) = &result.outcome {
            read += data.holdings.as_ref().map_or(0, |holdings| holdings.positions.len());
            read += data.depot_movements.as_ref().map_or(0, |movements| movements.entries.len());
        }
    }
    read
}

#[test]
fn depot_statements_from_the_bank_read_safely() {
    let login = depot_login();
    let movements = MOVEMENTS.as_bytes().to_vec();
    assert_eq!(sync_depot_safely(&login, holdings_document(), movements.clone()), 3 + 3, "the unchanged statements");

    // Inputs of which something was read: the mutations reach the mapping.
    let mut mapped = 0;
    Campaign::new("MT 535 holdings", [holdings_document()])
        .dictionary(DEPOT_TOKENS)
        .iterations(300)
        .max_len(16 << 10)
        .max_allocation(16 << 20)
        .run(|data| {
            mapped += usize::from(sync_depot_safely(&login, data.to_vec(), movements.clone()) > 3);
        });
    Campaign::new("MT 536 movements", [movements])
        .dictionary(DEPOT_TOKENS)
        .iterations(300)
        .max_len(16 << 10)
        .max_allocation(16 << 20)
        .run(|data| {
            mapped += usize::from(sync_depot_safely(&login, holdings_document(), data.to_vec()) > 3);
        });
    assert!(mapped > 100, "only {mapped} inputs got through to the mapping");
}
