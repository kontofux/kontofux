/* tests/statement_data.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a statement says as a whole, read from files (a sync reads the same
//! documents the same way: `setup_and_sync.rs`).

use kontofux_banking::types::{AccountData, ImportFileRequest, RemoteStatement};
use kontofux_banking::Validate;
use kontofux_banking_fints::import::read_file;
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, ExactAmount, Moment, Record, RecordBuilder, TimeOfDay};
use kontofux_model::{Currency, Date, Decimal};

fn read(document: &[u8]) -> AccountData {
    let file = read_file(&ImportFileRequest { format: None, data: document.to_vec() }).unwrap();
    assert_eq!(file.validate(), Ok(()));
    let [account] = <[_; 1]>::try_from(file.accounts).unwrap();
    account.data
}

fn only_statement(data: &AccountData) -> &RemoteStatement {
    let [statement] = &data.statements[..] else { panic!("{:?}", data.statements) };
    statement
}

fn eur(value: &str) -> ExactAmount {
    ExactAmount { value: value.parse().unwrap(), currency: Currency::EUR }
}

fn decimal(value: &str) -> Decimal {
    value.parse().unwrap()
}

fn day(day: u32) -> Date {
    Date::new(2026, 1, day).unwrap()
}

fn at(date: Date, (hour, minute, second): (u32, u32, u32)) -> Moment {
    Moment { date, time: Some(TimeOfDay::new((hour * 60 + minute) * 60 + second, Some(60)).unwrap()) }
}

fn record(set: impl FnOnce(&mut RecordBuilder)) -> Record {
    let mut record = Record::builder();
    set(&mut record);
    record.build().unwrap()
}

#[test]
fn a_camt_report_is_kept_with_all_it_says_as_a_whole() {
    let data = read(&fixtures::detailed_camt_document());
    let RemoteStatement { day: of, extras } = only_statement(&data);

    assert_eq!(*of, Some(day(2)));
    assert_eq!(extras.text(keys::STATEMENT_ID), Some("TESTKIT-2026-01-02"));
    assert_eq!(extras.text(keys::STATEMENT_NUMBER), Some("43"));
    assert_eq!(extras.get(keys::PREPARED_AT), Some(at(day(2), (22, 15, 0))));
    assert_eq!(extras.get(keys::PERIOD_START), Some(at(day(2), (0, 0, 0))));
    assert_eq!(extras.get(keys::PERIOD_END), Some(at(day(2), (23, 59, 59))));
    assert_eq!(extras.text(keys::NAME), Some("Erika Mustermann"));
    assert_eq!(extras.text(keys::BANK_NAME), Some("Testkit Bank"));
    assert_eq!(extras.text(keys::ADDRESS), Some("Musterweg 1\n12345 Musterstadt\nDE"));
    assert_eq!(extras.get(keys::CURRENCY), Some(Currency::EUR));

    let opening = record(|r| _ = r.put(keys::BALANCE_KIND, 1).put(keys::AMOUNT, eur("1000")).put(keys::DAY, day(1)));
    let closing = record(|r| {
        r.put(keys::BALANCE_KIND, 2)
            .put(keys::AMOUNT, eur("1060.08"))
            .put(keys::DAY, day(2))
            .put(keys::AS_OF, at(day(2), (22, 0, 0)));
    });
    assert_eq!(extras.records(keys::BALANCES), [opening, closing]);
    let credit_line = record(|r| {
        r.put(keys::BALANCE_NUMBER, 2)
            .put(keys::AMOUNT, eur("2000"))
            .text(keys::LABEL, "Dispositionskredit")
            .put(keys::DAY, day(2));
    });
    assert_eq!(extras.records(keys::CREDIT_LINES), [credit_line], "of the second balance, not included in it");

    let totals = |side: Option<i64>, count: i64, sum| {
        record(|r| _ = r.put(keys::SIDE, side).put(keys::COUNT, count).put(keys::SUM, decimal(sum)))
    };
    let expected = [totals(None, 4, "539.92"), totals(Some(1), 1, "300"), totals(Some(2), 3, "239.92")];
    assert_eq!(extras.records(keys::ENTRY_TOTALS), expected);
    assert_eq!(extras.get(keys::NET_TOTAL), Some(decimal("60.08")));

    let conditions = record(|r| _ = r.put(keys::INTEREST_NUMBER, 1).text(keys::KIND_CODE, "Dispositionskredit"));
    assert_eq!(extras.records(keys::INTEREST), [conditions]);
    let [rate, on_request] = extras.records(keys::INTEREST_RATES) else { panic!("{extras:?}") };
    assert_eq!(rate.get(keys::INTEREST_RATE), Some(decimal("9.75")));
    assert_eq!((rate.get(keys::FROM_BALANCE), rate.get(keys::TO_BALANCE)), (Some(eur("0")), Some(eur("2000"))));
    assert_eq!((rate.get(keys::SIDE), rate.get(keys::INTEREST_NUMBER)), (Some(2), Some(1)));
    assert_eq!(on_request.text(keys::LABEL), Some("auf Anfrage"));
}

#[test]
fn an_mt940_statement_is_kept_with_its_number_and_balances() {
    let data = read(&fixtures::detailed_mt940_document());
    let RemoteStatement { day: of, extras } = only_statement(&data);
    assert_eq!(*of, Some(day(2)));
    assert_eq!(extras.text(keys::STATEMENT_NUMBER), Some("49/1"));
    let balances: Vec<_> =
        extras.records(keys::BALANCES).iter().map(|b| (b.get(keys::BALANCE_KIND), b.get(keys::AMOUNT))).collect();
    assert_eq!(balances, [(Some(1), Some(eur("1000"))), (Some(2), Some(eur("959")))]);
    assert!(extras.records(keys::ENTRY_TOTALS).is_empty() && extras.get(keys::PERIOD_START).is_none());
}

/// A hostile file can't make the response too large for its frame.
#[test]
fn a_statement_with_countless_balances_keeps_the_first_and_counts_the_others() {
    let document = String::from_utf8(fixtures::detailed_camt_document()).unwrap();
    let start = document.find("<Bal>").unwrap();
    let end = document.find("</Bal>").unwrap() + "</Bal>".len();
    let balance = &document[start..end];
    let many = format!("{}{}{}", &document[..start], balance.repeat(5_000), &document[end..]);
    let data = read(many.as_bytes());
    let extras = &only_statement(&data).extras;
    let kept = extras.records(keys::BALANCES).len();
    let left_out = extras.get(keys::RECORDS_LEFT_OUT).unwrap();
    assert!(kept > 100 && kept <= 1_000, "{kept}");
    assert_eq!(kept as i64 + left_out, 5_001, "and the closing one behind them");
}

/// A statement that fills every list with long texts: what doesn't fit is
/// left out and counted, and the rest of the file is read.
#[test]
fn a_statement_full_of_everything_is_kept_as_far_as_it_fits() {
    let long = "x".repeat(900);
    let entry = |status: &str, amount: &str| {
        format!(
            "<Ntry><Amt Ccy=\"EUR\">{amount}</Amt><CdtDbtInd>CRDT</CdtDbtInd><Sts><Cd>{status}</Cd></Sts>\
             <BookgDt><Dt>2026-01-05</Dt></BookgDt><NtryDtls><TxDtls><RmtInf><Ustrd>{long}</Ustrd>\
             <Strd><AddtlRmtInf>{long}</AddtlRmtInf></Strd></RmtInf></TxDtls></NtryDtls></Ntry>"
        )
    };
    let mut entries = String::new();
    for _ in 0..400 {
        entries += &entry("INFO", "1.00");
        entries += &entry("BOOK", "1.001");
        entries += &format!(
            "<Ntry><CdtDbtInd>CRDT</CdtDbtInd><Sts><Cd>BOOK</Cd></Sts><AddtlNtryInf>{long}</AddtlNtryInf></Ntry>"
        );
    }
    let interest = format!("<Intrst><Rsn>{long}</Rsn></Intrst>").repeat(400);
    let notes = format!("<AddtlRptInf>{}</AddtlRptInf>", "y".repeat(16_000));
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:camt.052.001.08\">\
         <BkToCstmrAcctRpt><GrpHdr><MsgId>M</MsgId><CreDtTm>2026-01-12T10:00:00</CreDtTm></GrpHdr><Rpt><Id>R</Id>\
         <Acct><Id><IBAN>DE89370400440532013000</IBAN></Id><Ccy>EUR</Ccy></Acct>{interest}{notes}{entries}</Rpt>\
         </BkToCstmrAcctRpt></Document>"
    );

    let data = read(document.as_bytes());

    let statement = only_statement(&data);
    assert!(statement.extras.size() <= kontofux_model::extras::MAX_EXTRAS_SIZE);
    assert!(!statement.extras.records(keys::INFORMATION_ENTRIES).is_empty());
    assert!(statement.extras.get(keys::RECORDS_LEFT_OUT).is_some_and(|left_out| left_out > 0));
}
