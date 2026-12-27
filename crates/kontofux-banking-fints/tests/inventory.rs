/* tests/inventory.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Nothing a bank says is lost on the way: every key the helper may send
//! (`extras/keys.rs`) is sent for a document that says it. A key without a
//! line in the mapping, or the mapping of a datum removed by mistake, fails
//! here. What the values are is tested where they are read (`bank_data.rs`,
//! `payment_details.rs`, `statement_data.rs`, `depot_data.rs`, …).

mod support;

use std::collections::BTreeSet;

use kontofux_banking::types::{AccountData, AccountFetch, DateRange, ImportFileRequest};
use kontofux_banking_fints::import::read_file;
use kontofux_fints_banking::{AccountLimitKind, Time};
use kontofux_fints_testkit::bank::{MockAccount, MockBalance, MockDepot, Scenario};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, Key, KeySpec, Record, Scope, Shape};
use kontofux_model::BankExtras;

use crate::support::app::App;
use crate::support::depot::{
    accounts, depot_account, depot_fetch, detailed_holdings, fetch, november, DEPOT_IBAN, SALES,
};

/// Every key of a list.
const LISTS: [Key<[Record]>; 27] = [
    keys::PARTS,
    keys::BALANCES,
    keys::INFORMATION_ENTRIES,
    keys::UNUSABLE_ENTRIES,
    keys::SECURITY_BALANCES,
    keys::UNCOUNTED_MOVEMENTS,
    keys::EXCHANGE_RATES,
    keys::CHARGE_RECORDS,
    keys::MARKET_VALUES,
    keys::ACCRUED_INTEREST,
    keys::SUB_BALANCES,
    keys::UNCOUNTED_POSITIONS,
    keys::NAMED_AMOUNTS,
    keys::INTEREST,
    keys::INTEREST_RATES,
    keys::OTHER_REFERENCES,
    keys::REMITTANCES,
    keys::REFERRED_DOCUMENTS,
    keys::REFERRED_AMOUNTS,
    keys::OTHER_FIELDS,
    keys::BOOKING_CHARGE_RECORDS,
    keys::NESTED,
    keys::UNREADABLE_ENTRIES,
    keys::CREDIT_LINES,
    keys::ENTRY_TOTALS,
    keys::ACCOUNT_LIMITS,
    keys::PART_TOTALS,
];

/// The names of the keys something was said under.
#[derive(Default)]
struct Said(BTreeSet<&'static str>);

impl Said {
    fn add(&mut self, extras: &BankExtras) {
        // `Debug` names the keys, and no value.
        self.named(&format!("{extras:?}"));
        LISTS.iter().flat_map(|list| extras.records(*list)).for_each(|record| self.named(&format!("{record:?}")));
    }

    fn named(&mut self, shown: &str) {
        let shown: BTreeSet<&str> = shown.split(|c: char| !(c.is_ascii_uppercase() || c == '_')).collect();
        self.0.extend(keys::ALL.iter().map(|key| key.name).filter(|name| shown.contains(name)));
    }

    fn data(&mut self, data: &AccountData) {
        self.add(&data.balance_details);
        data.statements.iter().for_each(|statement| self.add(&statement.extras));
        data.transactions.iter().flatten().for_each(|transaction| self.add(&transaction.extras));
        if let Some(holdings) = &data.holdings {
            self.add(&holdings.extras);
            for position in &holdings.positions {
                self.add(&position.extras);
                self.add(&position.security.extras);
            }
        }
        if let Some(movements) = &data.depot_movements {
            movements.statements.iter().for_each(|statement| self.add(&statement.extras));
            movements.entries.iter().for_each(|movement| self.add(&movement.extras));
        }
    }

    fn file(&mut self, document: &[u8]) {
        let file = read_file(&ImportFileRequest::statement(None, document.to_vec())).unwrap();
        file.accounts.iter().for_each(|account| self.data(&account.data));
    }
}

/// `document` with each of `changes`, which must all be possible.
fn changed(document: &str, changes: &[(&str, &str)]) -> String {
    changes.iter().fold(document.to_owned(), |document, (from, to)| {
        assert!(document.contains(from), "{from}");
        document.replacen(from, to, 1)
    })
}

/// The same entries for information only: they say all of it as records.
fn only_announced(document: &str) -> String {
    assert!(document.contains("<Cd>BOOK</Cd>"));
    document.replace("<Cd>BOOK</Cd>", "<Cd>INFO</Cd>")
}

fn files() -> Vec<String> {
    let statement = include_str!("fixtures/statement.camt.xml").replace("camt.053", "camt.052");
    let bank_data = include_str!("fixtures/bank-data.camt.xml");
    let detailed = String::from_utf8(fixtures::detailed_camt_document()).unwrap();
    // What the testkit's document leaves out or says twice.
    let more = changed(
        &detailed,
        &[
            ("<Incl>false</Incl>", "<Incl>true</Incl>"),
            (
                "<NtryDtls>",
                "<Chrgs><Rcrd><Amt Ccy=\"EUR\">0.10</Amt><Tp><Prtry><Id>Buchung</Id></Prtry></Tp></Rcrd></Chrgs><NtryDtls>",
            ),
            (
                "<IntrBkSttlmDt>2026-01-02</IntrBkSttlmDt>",
                "<TradDt>2026-01-01</TradDt><IntrBkSttlmDt>2026-01-05</IntrBkSttlmDt>\
                 <TradActvtyCtrctlSttlmDt>2026-01-06</TradActvtyCtrctlSttlmDt>",
            ),
            (
                "<Nm>Muster Zahlungsdienst</Nm>",
                "<Nm>Muster Zahlungsdienst</Nm><PstlAdr><TwnNm>Musterhausen</TwnNm><Ctry>DE</Ctry></PstlAdr>",
            ),
            ("<Cdtr>\n                <Pty>\n                  <Nm>Erika Mustermann</Nm>", "<Cdtr><Pty><Nm>E. M.</Nm>"),
        ],
    );
    let unreadable = changed(&detailed, &[("<Amt Ccy=\"EUR\">24.10</Amt>", "<Amt Ccy=\"EUR\">viel</Amt>")]);
    let other_amount = changed(
        bank_data,
        &[(
            "<Amt Ccy=\"EUR\">47.50</Amt><CdtDbtInd>DBIT</CdtDbtInd>\n            <AmtDtls>",
            "<Amt Ccy=\"EUR\">46.25</Amt><CdtDbtInd>DBIT</CdtDbtInd>\n            <AmtDtls>",
        )],
    );
    let mt940 = String::from_utf8(fixtures::detailed_mt940_document()).unwrap();
    vec![
        only_announced(&statement),
        only_announced(bank_data),
        only_announced(&detailed),
        bank_data.into(),
        detailed,
        more,
        unreadable,
        other_amount,
        // With a transfer of a fraction of a cent, which is no transaction.
        changed(&mt940, &[("D5,00NTRFNONREF", "D5,001NTRFKUNDE-7")]),
        mt940,
    ]
}

/// An account with everything a balance and the bank's parameters say.
fn account_data() -> AccountData {
    let time = |hour| Some(Time::new(hour, 15, 0).unwrap());
    let iban = fixtures::iban(fixtures::IBAN);
    let balance = MockBalance::new(iban.clone(), fixtures::euros(12_345), fixtures::date(1, 5))
        .pending(fixtures::euros(-4_500))
        .credit_line(fixtures::euros(200_000))
        .available(fixtures::euros(0))
        .used(fixtures::euros(10_000))
        .overdraft(fixtures::euros(2_500))
        .booked_at(fixtures::date(1, 4), time(23))
        .due_date(fixtures::date(2, 1))
        .seizable(fixtures::euros(150_000));
    let account = MockAccount::new(iban, fixtures::HOLDER).product_name("Girokonto Komfort").limit_days(30);
    let transfers = kontofux_fints_testkit::bank::Transaction::CreditTransfer;
    let account = account.transaction_limit(transfers, AccountLimitKind::Day, fixtures::euros(500_000));
    let mut app = App::new(Scenario::new().accounts(vec![account]).balance(balance));
    let reference = accounts(&mut app).remove(0).reference;
    let wanted = AccountFetch {
        account: reference,
        balances: true,
        transactions: None::<DateRange>,
        holdings: false,
        pending_list: true,
        depot_movements: None,
    };
    fetch(&mut app, vec![wanted]).remove(0).unwrap()
}

/// The detailed statements, with what isn't counted saying more and a bond
/// of which a part is blocked.
fn depot_data() -> AccountData {
    let holdings = changed(
        &detailed_holdings(),
        &[
            (
                ":99A::DAAC//12\r\n:16S:FIN\r\n",
                ":99A::DAAC//12\r\n:70E::HOLD//1+141+00024+DE+20240301\r\n299,5\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nOhne Waehrung\r\n:90B::MRKT//ACTU/EUR98,\r\n:93B::AGGR//FAMT/1000,\r\n\
:16R:SUBBAL\r\n:93C::TAVI//FAMT/AVAI/1000,\r\n:16S:SUBBAL\r\n:70E::HOLD//1+141\r\n299,5+EUR\r\n:16S:FIN\r\n",
            ),
            (":93C::TAVI//FAMT/AVAI/5000,", ":93C::BLOK//FAMT/NAVL/5000,"),
        ],
    );
    let pages = |document: &str| vec![document.as_bytes().to_vec()];
    let depot = MockDepot::new(fixtures::iban(DEPOT_IBAN)).holdings(pages(&holdings)).transactions(pages(SALES));
    let mut app = App::new(Scenario::new().depot(depot));
    let account = depot_account(&mut app);
    fetch(&mut app, vec![depot_fetch(&account.reference, true, Some(november()))]).remove(0).unwrap()
}

#[test]
fn every_list_is_looked_into() {
    let lists = keys::ALL.iter().filter(|key| key.shape == Shape::Records).map(|key| key.number);
    let missing: Vec<u16> = lists.filter(|number| !LISTS.iter().any(|list| list.number() == *number)).collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn all_a_bank_may_say_is_sent() {
    let mut said = Said::default();
    files().iter().for_each(|file| said.file(file.as_bytes()));
    said.data(&account_data());
    said.data(&depot_data());

    // Only beyond the limits (`payment_details.rs`, `bank_data.rs`); and
    // what no FinTS bank says: the card holder of a card account with cards
    // in several names (a table file's column, a card service's data).
    let counts = [keys::PARTS_LEFT_OUT.number(), keys::RECORDS_LEFT_OUT.number(), keys::CARD_HOLDER.number()];
    // Of orders and documents (`orders.rs`, `statements.rs`).
    let others = |key: &KeySpec| key.belongs_to(Scope::Order) || key.belongs_to(Scope::Document);
    let sent = keys::ALL.iter().filter(|key| key.comes_from_the_helper() && !counts.contains(&key.number));
    let missing: Vec<&str> =
        sent.filter(|key| !said.0.contains(key.name) && !others(key)).map(|key| key.name).collect();
    assert_eq!(missing, Vec::<&str>::new());
}
