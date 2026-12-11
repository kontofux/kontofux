/* tests/payment_details.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Everything a statement may say about one payment, read from the
//! testkit's documents that say all of it: what few banks give of a card
//! payment abroad, a transfer with invoices, a return, a batch.

use kontofux_banking::types::{AccountData, ImportFileRequest, RemoteTransaction};
use kontofux_banking::Validate;
use kontofux_banking_fints::import::read_file;
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, ExactAmount, Key, Moment, Record, TimeOfDay};
use kontofux_model::{BankExtras, Currency, Date, Decimal, Money};

fn read(document: &[u8]) -> AccountData {
    let file = read_file(&ImportFileRequest { format: None, data: document.to_vec() }).unwrap();
    assert_eq!(file.validate(), Ok(()));
    let [account] = <[_; 1]>::try_from(file.accounts).unwrap();
    account.data
}

fn camt(change: impl FnOnce(String) -> String) -> AccountData {
    read(change(String::from_utf8(fixtures::detailed_camt_document()).unwrap()).as_bytes())
}

/// The booking of `cents`.
fn booking(data: &AccountData, cents: i64) -> &RemoteTransaction {
    let amount = Money::from_minor(cents, Currency::EUR);
    data.transactions.as_ref().unwrap().iter().find(|transaction| transaction.amount == amount).unwrap()
}

const CARD: i64 = -9_392;
const INVOICES: i64 = 30_000;
const RETURN: i64 = -2_410;
const BATCH: i64 = -12_190;

fn amount(value: &str, currency: &str) -> Option<ExactAmount> {
    Some(ExactAmount { value: value.parse().unwrap(), currency: Currency::new(currency).unwrap() })
}

fn decimal(value: &str) -> Option<Decimal> {
    Some(value.parse().unwrap())
}

fn day(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn at(date: Date, (hour, minute, second): (u32, u32, u32), offset: Option<i16>) -> Option<Moment> {
    Some(Moment { date, time: Some(TimeOfDay::new((hour * 60 + minute) * 60 + second, offset).unwrap()) })
}

fn texts<const N: usize>(extras: &BankExtras, keys: [Key<str>; N]) -> [Option<&str>; N] {
    keys.map(|key| extras.text(key))
}

/// A record of these values.
fn record(set: impl FnOnce(&mut kontofux_model::extras::RecordBuilder)) -> Record {
    let mut record = Record::builder();
    set(&mut record);
    record.build().unwrap()
}

#[test]
fn a_card_payment_abroad_says_when_where_and_at_what_rate() {
    let data = camt(|document| document);
    let card = &booking(&data, CARD).extras;

    assert_eq!(card.get(keys::PAID_AT), at(day(2026, 1, 1), (9, 3, 7), Some(-300)));
    assert_eq!(card.get(keys::ACCEPTED_AT), at(day(2026, 1, 1), (14, 3, 8), Some(0)));
    assert_eq!(card.get(keys::BOOKED_AT), at(day(2026, 1, 2), (6, 30, 0), Some(60)));
    assert_eq!(card.get(keys::INTERBANK_DATE), None, "the day of the booking");
    let card_keys = [keys::CARD_NUMBER, keys::CARD_SEQUENCE_NUMBER, keys::CARD_BRAND, keys::CARD_REFERENCE];
    assert_eq!(
        texts(card, card_keys),
        [Some("************1111"), Some("01"), Some("MUSTERCARD"), Some("POS-0001")],
        "the number is masked"
    );
    assert_eq!(
        texts(card, [keys::TERMINAL_ID, keys::TERMINAL_NAME]),
        [Some("TERM-0001"), Some("Muster Coffee 5th Ave")]
    );
    let rate = record(|rate| {
        rate.put(keys::EXCHANGE_RATE, decimal("1.085"))
            .put(keys::EXCHANGE_FROM, Currency::new("USD").unwrap())
            .put(keys::EXCHANGE_TO, Currency::EUR)
            .put(keys::UNIT_CURRENCY, Currency::EUR)
            .put(keys::RATED_AMOUNT, 1)
            .text(keys::CONTRACT_ID, "FX-0001")
            .put(keys::QUOTED_AT, at(day(2026, 1, 1), (14, 0, 0), Some(0)));
    });
    assert_eq!(card.records(keys::EXCHANGE_RATES), [rate]);
    assert_eq!(card.text(keys::NOTES), Some("Kartenzahlung Ausland"));
}

#[test]
fn the_amounts_behind_a_booking_are_kept_once_each() {
    let data = camt(|document| document);
    let card = &booking(&data, CARD).extras;

    assert_eq!(card.get(keys::ORIGINAL_AMOUNT), amount("100", "USD"));
    assert_eq!(card.get(keys::SETTLEMENT_AMOUNT), None, "the original one again");
    assert_eq!(card.get(keys::COUNTER_VALUE), amount("92.17", "EUR"));
    assert_eq!(card.get(keys::ANNOUNCED_AMOUNT), amount("92.5", "EUR"));
    let [tip] = card.records(keys::NAMED_AMOUNTS) else { panic!("{card:?}") };
    assert_eq!((tip.text(keys::LABEL), tip.get(keys::AMOUNT)), (Some("Trinkgeld"), amount("10", "USD")));

    assert_eq!(card.get(keys::CHARGES), amount("1.75", "EUR"));
    let commission = record(|fee| {
        fee.put(keys::AMOUNT, amount("1.5", "EUR"))
            .put(keys::SIDE, 2)
            .put(keys::INCLUDED, 1)
            .text(keys::KIND_CODE, "COMM")
            .put(keys::CHARGE_RATE, decimal("1.5"))
            .put(keys::BEARER, 2)
            .text(keys::AGENT, "Testkit Bank")
            .text(keys::TAX_KIND, "VAT")
            .put(keys::TAX_RATE, decimal("19"))
            .put(keys::TAX_AMOUNT, amount("0.24", "EUR"));
    });
    let abroad = record(|fee| {
        fee.put(keys::AMOUNT, amount("0.25", "EUR"))
            .put(keys::INCLUDED, 2)
            .text(keys::LABEL, "Auslandsentgelt")
            .put(keys::BEARER, 3);
    });
    assert_eq!(card.records(keys::CHARGE_RECORDS), [commission, abroad]);
}

#[test]
fn the_references_and_the_address_of_a_payee_abroad_are_kept() {
    let data = camt(|document| document);
    let payment = booking(&data, CARD);
    let card = &payment.extras;

    assert_eq!(
        texts(card, [keys::MESSAGE_ID, keys::TRANSACTION_ID, keys::UETR, keys::CLEARING_REFERENCE]),
        [Some("MSG-CARD-1"), Some("TXID-0001"), Some("eb6305c9-1f7f-49de-aed0-16487c27b42d"), Some("CLEARING-0001")]
    );
    let others: Vec<_> = card
        .records(keys::OTHER_REFERENCES)
        .iter()
        .map(|other| (other.text(keys::LABEL).unwrap(), other.text(keys::REFERENCE).unwrap()))
        .collect();
    assert_eq!(others, [("Belegnummer", "4711"), ("Trace", "0815"), ("AcctSvcrTxId", "SVCR-0001")]);
    assert_eq!(payment.counterparty_iban, None);
    assert_eq!(card.text(keys::ACCOUNT_NUMBER), Some("000123456789"));
    assert!(card.text(keys::BANK_CODE).is_some());
    assert_eq!(
        card.text(keys::ADDRESS),
        Some("Main Street 12\nAccounting\nCorner 5th Avenue\nPO Box 99\n10001 New York\nNY US")
    );
    assert_eq!(
        texts(card, [keys::BANK_NAME, keys::BANK_ADDRESS]),
        [Some("Muster Bank of New York"), Some("New York\nUS")]
    );
}

#[test]
fn invoices_are_kept_with_the_block_they_stand_in() {
    let data = camt(|document| document);
    let payment = booking(&data, INVOICES);
    let invoices = &payment.extras;

    let [first, second] = invoices.records(keys::REMITTANCES) else { panic!("{invoices:?}") };
    let block = record(|block| {
        block
            .put(keys::REMITTANCE_NUMBER, 1)
            .text(keys::CREDITOR_REFERENCE, "RF18539007547034")
            .text(keys::REFERENCE_TYPE, "SCOR")
            .text(keys::INVOICER, "Muster Handel")
            .text(keys::INVOICEE, "Muster Einkauf")
            .text(keys::NOTES, "Danke");
    });
    assert_eq!(*first, block);
    assert_eq!(second.text(keys::CREDITOR_REFERENCE), Some("ZWEITE-REFERENZ"));
    let documents: Vec<_> = invoices
        .records(keys::REFERRED_DOCUMENTS)
        .iter()
        .map(|d| {
            (d.get(keys::REMITTANCE_NUMBER), d.text(keys::KIND_CODE), d.text(keys::DOCUMENT_NUMBER), d.get(keys::DAY))
        })
        .collect();
    assert_eq!(
        documents,
        [
            (Some(1), Some("CINV"), Some("RE-2025-0042"), Some(day(2025, 12, 30))),
            (Some(1), None, Some("RE-2025-0043"), None)
        ]
    );
    let amounts: Vec<_> = invoices
        .records(keys::REFERRED_AMOUNTS)
        .iter()
        .map(|a| (a.get(keys::REFERRED_AMOUNT_KIND), a.get(keys::AMOUNT), a.text(keys::REASON)))
        .collect();
    assert_eq!(
        amounts,
        [
            (Some(1), amount("320", "EUR"), None),
            (Some(2), amount("6.4", "EUR"), Some("Skonto")),
            (Some(5), amount("13.6", "EUR"), Some("Ware beschaedigt")),
            (Some(6), amount("300", "EUR"), None)
        ]
    );
    assert_eq!(
        texts(invoices, [keys::PURPOSE_TEXT, keys::LOCAL_INSTRUMENT, keys::CHEQUE_NUMBER, keys::CREDITOR_REFERENCE]),
        [Some("Rechnungen"), Some("INST"), Some("0000123456"), Some("RF18539007547034")]
    );
}

/// The holder's name on the own side says nothing; another one there, and
/// whoever else had the payment made, does.
#[test]
fn the_people_behind_the_two_sides_are_kept() {
    let data = camt(|document| document);
    let invoices = &booking(&data, INVOICES).extras;
    let sides = [keys::OWN_ULTIMATE_PARTY, keys::OWN_NAME, keys::INITIATING_PARTY];
    assert_eq!(texts(invoices, sides), [Some("Moritz Muster"), None, Some("Muster Zahlungsdienst")]);

    let other = "<Cdtr>\n                <Pty>\n                  <Nm>Erika Mustermann</Nm>";
    let renamed = camt(|document| {
        assert_eq!(document.matches(other).count(), 1);
        document.replace(other, &other.replace("Erika", "E.")).replace("Muster Zahlungsdienst", "Moritz Muster")
    });
    let invoices = &booking(&renamed, INVOICES).extras;
    assert_eq!(texts(invoices, sides), [Some("Moritz Muster"), Some("E. Mustermann"), None]);
}

#[test]
fn a_return_says_who_why_and_what_it_was() {
    let data = camt(|document| document);
    let returned = &booking(&data, RETURN).extras;

    assert_eq!(
        texts(returned, [keys::RETURN_TEXT, keys::RETURN_ORIGINATOR, keys::ORIGINAL_CODE]),
        [Some("REJECT Account closed\nKonto aufgeloest"), Some("Other Testkit Bank"), Some("NDDT+171")]
    );
    assert_eq!(returned.get(keys::INTEREST_TOTAL), amount("0.6", "EUR"));
    let compensation = record(|interest| {
        interest
            .put(keys::INTEREST_NUMBER, 1)
            .put(keys::AMOUNT, amount("-0.6", "EUR"))
            .put(keys::PERIOD_START, at(day(2025, 12, 15), (0, 0, 0), None))
            .put(keys::PERIOD_END, at(day(2026, 1, 2), (0, 0, 0), None))
            .text(keys::REASON, "CompstnAmt");
    });
    assert_eq!(returned.records(keys::INTEREST), [compensation]);
}

#[test]
fn the_fees_of_a_batch_are_those_of_its_booking() {
    let data = camt(|document| document);
    let batch = &booking(&data, BATCH).extras;
    assert_eq!(batch.get(keys::CHARGES), amount("1.9", "EUR"));
    assert_eq!(batch.get(keys::ORIGINAL_AMOUNT), amount("120", "EUR"));
    assert_eq!(batch.text(keys::DETAILS_MESSAGE_ID), Some("CAMT054-0001"));
    assert!(batch.records(keys::CHARGE_RECORDS).is_empty(), "one fee says no more than the total");
    assert_eq!(batch.get(keys::BOOKING_CHARGES), None);

    // The fee of the booking beside the payment's own.
    let both = camt(|document| {
        let fee = "<Chrgs><Rcrd><Amt Ccy=\"EUR\">0.10</Amt></Rcrd></Chrgs>\n        <NtryDtls>";
        document.replacen("<NtryDtls>", fee, 1)
    });
    let card = &booking(&both, CARD).extras;
    assert_eq!(
        (card.get(keys::CHARGES), card.get(keys::BOOKING_CHARGES)),
        (amount("1.75", "EUR"), amount("0.1", "EUR"))
    );
}

/// A batch that stays one transaction: a list can't stand in the record of
/// a payment, so it stands beside them and names it.
#[test]
fn the_lists_of_a_batchs_payments_name_their_payment() {
    let data = camt(|document| {
        // The card payment, without its own amount, as the second payment
        // of the batch.
        let start = document.find("<TxDtls>").unwrap();
        let end = document.find("</TxDtls>").unwrap() + "</TxDtls>".len();
        let own_amount = "<Amt Ccy=\"EUR\">93.92</Amt>\n            <CdtDbtInd>DBIT</CdtDbtInd>";
        let card = document[start..end].replace(own_amount, "");
        assert!(card.len() < end - start);
        let batch = "<Btch>\n            <NbOfTxs>12</NbOfTxs>\n          </Btch>";
        assert_eq!(document.matches(batch).count(), 1);
        let plain = "<TxDtls><RmtInf><Ustrd>First</Ustrd></RmtInf></TxDtls>";
        document.replace(batch, &format!("{batch}{plain}{card}"))
    });
    let batch = &booking(&data, BATCH).extras;

    let [first, second] = batch.records(keys::PARTS) else { panic!("{batch:?}") };
    assert_eq!((first.text(keys::PURPOSE), second.text(keys::CARD_BRAND)), (Some("First"), Some("MUSTERCARD")));
    assert_eq!(second.get(keys::ORIGINAL_AMOUNT), amount("100", "USD"));
    let rate: Vec<_> = batch.nested(keys::EXCHANGE_RATES, 2).map(|rate| rate.get(keys::EXCHANGE_RATE)).collect();
    assert_eq!(rate, [decimal("1.085")]);
    assert_eq!(batch.nested(keys::CHARGE_RECORDS, 2).count(), 2);
    assert_eq!(batch.nested(keys::EXCHANGE_RATES, 1).count(), 0);
    assert!(batch.records(keys::EXCHANGE_RATES).is_empty(), "not the booking's");
    assert_eq!(batch.get(keys::RECORDS_LEFT_OUT), None);
}

/// Entries for information first, then unusable ones: their lists are
/// numbered through.
#[test]
fn the_lists_of_a_statements_entries_name_their_entry() {
    let data = camt(|document| {
        let booked = "<Sts>\n          <Cd>BOOK</Cd>\n        </Sts>";
        // The card payment is announced only, the transfer can't be held.
        let document = document.replacen(booked, "<Sts><Cd>INFO</Cd></Sts>", 1);
        document.replace("<Amt Ccy=\"EUR\">300.00</Amt>", "<Amt Ccy=\"EUR\">300.001</Amt>")
    });
    assert_eq!(data.transactions.as_ref().unwrap().len(), 2);
    let statement = &data.statements[0].extras;
    assert_eq!(statement.records(keys::INFORMATION_ENTRIES).len(), 1);
    assert_eq!(statement.records(keys::UNUSABLE_ENTRIES).len(), 1);
    assert_eq!(statement.nested(keys::EXCHANGE_RATES, 1).count(), 1);
    assert_eq!(statement.nested(keys::REFERRED_DOCUMENTS, 2).count(), 2);
}

#[test]
fn the_text_of_an_entry_that_cant_be_read_is_kept_with_the_statement() {
    let data = camt(|document| document.replacen("<Amt Ccy=\"EUR\">24.10</Amt>", "<Amt Ccy=\"EUR\">viel</Amt>", 1));
    let statement = &data.statements[0].extras;
    assert_eq!(statement.get(keys::UNREADABLE), Some(1));
    let [entry] = statement.records(keys::UNREADABLE_ENTRIES) else { panic!("{statement:?}") };
    let content = entry.text(keys::CONTENT).unwrap();
    assert!(content.starts_with("<Ntry>") && content.contains("Moritz Muster"));
}

// -- MT940 ---------------------------------------------------------------------------------

/// `:86:` of one entry of 1.00 EUR, with `further` lines of `:61:`.
fn mt940(further: &str, text: &str) -> RemoteTransaction {
    let document = format!(
        ":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
         :61:2601020102D1,00NTRFNONREF\r\n{further}:86:{text}\r\n:62F:C260102EUR99,00\r\n-"
    );
    let [transaction] = <[_; 1]>::try_from(read(document.as_bytes()).transactions.unwrap()).unwrap();
    transaction
}

#[test]
fn an_mt940_keeps_what_has_no_place_and_the_old_account_number() {
    let transaction = mt940(
        "/OCMT/USD13,56/Filiale 12\r\n",
        "116?20SVWZ+Miete?21IBAN+DE17123456780000000001?22BIC+BANKDEFFXXX?3099345678?310000000077?32Vermietung?34ab?99intern",
    );
    let extras = &transaction.extras;
    assert_eq!(transaction.counterparty_iban.as_deref(), Some("DE17123456780000000001"));
    assert_eq!(transaction.counterparty_bic.as_deref(), Some("BANKDEFFXXX"));
    assert_eq!(texts(extras, [keys::BANK_CODE, keys::ACCOUNT_NUMBER]), [Some("99345678"), Some("0000000077")]);
    assert_eq!(extras.get(keys::ORIGINAL_AMOUNT), amount("13.56", "USD"));
    assert_eq!(extras.text(keys::NOTES), Some("Filiale 12"));
    let others: Vec<_> = extras
        .records(keys::OTHER_FIELDS)
        .iter()
        .map(|field| (field.text(keys::LABEL).unwrap(), field.text(keys::CONTENT).unwrap()))
        .collect();
    assert_eq!(others, [("?34", "ab"), ("?99", "intern")]);
}

/// The old bank code and account number of a German IBAN are in it.
#[test]
fn an_account_number_the_iban_repeats_is_left_out() {
    let iban = "116?20SVWZ+Miete?21IBAN+DE17123456780000000001?32Vermietung";
    let same = mt940("", &format!("{iban}?3012345678?311")).extras;
    assert!(same.is_empty(), "{same:?}");
    let another = mt940("", &format!("{iban}?3012345678?312")).extras;
    assert_eq!(texts(&another, [keys::BANK_CODE, keys::ACCOUNT_NUMBER]), [None, Some("2")]);
}

/// An account that is no valid IBAN is kept as text, and never as one.
#[test]
fn an_invalid_iban_is_only_a_text() {
    let transaction = mt940("", "116?20SVWZ+Miete?30NOBIC?31DE00123456780000000001?32Vermietung");
    assert_eq!((transaction.counterparty_iban, transaction.counterparty_bic), (None, None));
    assert_eq!(
        texts(&transaction.extras, [keys::BANK_CODE, keys::ACCOUNT_NUMBER]),
        [Some("NOBIC"), Some("DE00123456780000000001")]
    );
}

#[test]
fn words_that_repeat_the_purpose_or_the_booking_text_are_left_out() {
    for further in ["DAUERAUFTRAG", "Miete  Mai"] {
        let extras = mt940(&format!("{further}\r\n"), "116?00DAUERAUFTRAG?20SVWZ+Miete Mai?32Vermietung").extras;
        assert!(extras.is_empty(), "{extras:?}");
    }
}

// -- Limits --------------------------------------------------------------------------------

/// Lists beyond their room are cut and what is missing is counted; the
/// transaction arrives.
#[test]
fn endless_lists_are_cut_and_counted() {
    let data = camt(|document| {
        let reference =
            "<Prtry>\n                <Tp>Trace</Tp>\n                <Ref>0815</Ref>\n              </Prtry>";
        assert_eq!(document.matches(reference).count(), 1);
        document.replace(reference, &reference.repeat(5_000))
    });
    let card = &booking(&data, CARD).extras;
    let kept = card.records(keys::OTHER_REFERENCES).len();
    let left_out = usize::try_from(card.get(keys::RECORDS_LEFT_OUT).unwrap()).unwrap();
    assert!(kept <= 1_000 && kept + left_out == 5_002, "{kept} and {left_out}");
}

/// Every text as long as it may be, in a batch of as many payments as fit:
/// within the limits of one set.
#[test]
fn the_longest_texts_everywhere_stay_within_the_limits() {
    let data = camt(|document| {
        let long = "x".repeat(20_000);
        let mut document = document;
        for text in [
            "Kartenzahlung Ausland",
            "REJECT Account closed",
            "MSG-CARD-1",
            "TXID-0001",
            "CLEARING-0001",
            "Trinkgeld",
            "Muster Bank of New York",
            "Main Street",
            "TERM-0001",
            "Muster Coffee 5th Ave",
            "POS-0001",
            "MUSTERCARD",
            "Auslandsentgelt",
            "Belegnummer",
            "4711",
        ] {
            document = document.replace(text, &long);
        }
        let start = document.find("<TxDtls>").unwrap();
        let end = document.find("</TxDtls>").unwrap() + "</TxDtls>".len();
        let payment = document[start..end].replace("<Amt Ccy=\"EUR\">93.92</Amt>", "");
        document.replacen("</TxDtls>", &format!("</TxDtls>{}", payment.repeat(40)), 1)
    });
    let card = &booking(&data, CARD).extras;
    assert!(card.get(keys::PARTS_LEFT_OUT).is_some() && card.records(keys::PARTS).len() > 2, "{card:?}");
    assert!(card.nested(keys::CHARGE_RECORDS, 2).count() == 2);
}
