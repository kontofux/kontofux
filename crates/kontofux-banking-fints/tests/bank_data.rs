/* tests/bank_data.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says about its bookings beyond the fields of a transaction,
//! read from statement files (a sync reads the same documents the same way:
//! `setup_and_sync.rs`).

use kontofux_banking::types::{FileFormat, ImportFileRequest, ImportedAccount, RemoteTransaction};
use kontofux_banking::{ImportedFile, Validate};
use kontofux_banking_fints::import::read_file;
use kontofux_model::extras::{keys, ExactAmount, Key, Record, MAX_EXTRAS_RECORDS};
use kontofux_model::{BankExtras, Currency, Date, Money};

const BANK_DATA: &str = include_str!("fixtures/bank-data.camt.xml");

/// The only account of `document`, which must be within the protocol's
/// limits.
fn read(document: &str) -> ImportedAccount {
    let file = read_file(&ImportFileRequest { format: None, data: document.as_bytes().to_vec() }).unwrap();
    assert_eq!(file.validate(), Ok(()));
    let ImportedFile { accounts, .. } = file;
    let [account] = <[_; 1]>::try_from(accounts).unwrap();
    account
}

fn transactions(account: &ImportedAccount) -> &[RemoteTransaction] {
    account.data.transactions.as_deref().unwrap()
}

/// The extras of the transaction whose purpose is `purpose`.
fn extras<'a>(account: &'a ImportedAccount, purpose: &str) -> &'a BankExtras {
    &transactions(account).iter().find(|transaction| transaction.purpose == purpose).expect(purpose).extras
}

fn amount(value: &str, currency: &str) -> ExactAmount {
    ExactAmount { value: value.parse().unwrap(), currency: Currency::new(currency).unwrap() }
}

fn eur(value: &str) -> Option<ExactAmount> {
    Some(amount(value, "EUR"))
}

/// A set of these texts, to compare a whole one with.
fn texts(values: &[(Key<str>, &str)]) -> BankExtras {
    let mut extras = BankExtras::builder();
    for (key, text) in values {
        extras.text(*key, *text);
    }
    extras.build()
}

// -- Transactions ------------------------------------------------------------------

/// Amounts equal to the one booked, a fee of zero, an id not provided, an
/// ultimate party that is the party, a batch of one, the entry's number and
/// codes the fields hold say nothing.
#[test]
fn an_ordinary_booking_has_only_its_iso_code() {
    let account = read(BANK_DATA);
    assert_eq!(*extras(&account, "Ordinary"), texts(&[(keys::ISO_CODE, "PMNT/RCDT/ESCT")]));
}

#[test]
fn a_card_payment_abroad_keeps_its_original_amount_and_fee() {
    let account = read(BANK_DATA);
    let card = extras(&account, "Card abroad");
    assert_eq!(card.get(keys::ORIGINAL_AMOUNT), Some(amount("50.005", "USD")), "also what Money can't hold");
    assert_eq!(card.get(keys::SETTLEMENT_AMOUNT), eur("46.25"));
    assert_eq!(card.get(keys::CHARGES), eur("1.25"));
    assert_eq!(card.text(keys::INSTRUCTION_ID), Some("INSTR-2"));
    assert_eq!(card.text(keys::ISO_CODE), Some("PMNT/CCRD/POSD"), "the booking's, the payment has none");
    assert!(!card.has(keys::REVERSAL) && card.text(keys::ENTRY_REFERENCE).is_none());
}

#[test]
fn the_ultimate_party_references_and_codes_are_kept() {
    let account = read(BANK_DATA);
    let expected = {
        let mut extras = texts(&[
            (keys::ISO_CODE, "PMNT/RDDT/ESDD"),
            (keys::ULTIMATE_PARTY, "Bookshop Example"),
            (keys::ACCOUNT_NUMBER, "0532013000"),
            (keys::CREDITOR_REFERENCE, "RF18539007547034"),
            (keys::BANK_REFERENCE, "OWN-3"),
            (keys::ENTRY_REFERENCE, "ENTRY-2026-3"),
            (keys::PROPRIETARY_CODE, "NDDT+105+9310+997+X"),
            (keys::BOOKING_ISO_CODE, "PMNT/RDDT/UPDD"),
            (keys::BOOKING_PROPRIETARY_CODE, "Rueckbelastung"),
        ])
        .edit();
        extras.mark(keys::REVERSAL, true);
        extras.build()
    };
    let reversed = extras(&account, "Reversed");
    assert_eq!(*reversed, expected, "{reversed:?}");
    let transaction = transactions(&account).iter().find(|transaction| transaction.purpose == "Reversed").unwrap();
    assert_eq!(transaction.batch_reference.as_deref(), Some("PMTINF-3"), "what a field holds isn't repeated");
    assert_eq!(transaction.bank_ref.as_deref(), Some("REF-3"), "recognised by the same reference as before");
}

/// A reversal names the parties of the payment it takes back (PayPal was
/// paid, not the payer of the +19.99): the app must not call them by the
/// direction of the money.
#[test]
fn only_the_reversal_is_known_as_one_that_names_the_original_parties() {
    let account = read(BANK_DATA);
    let returned: Vec<&str> = transactions(&account)
        .iter()
        .filter(|remote| kontofux_banking_app::sync::to_transaction((*remote).clone()).is_return_or_reversal())
        .filter_map(|remote| remote.bank_ref.as_deref())
        .collect();
    assert_eq!(returned, ["REF-3"]);
}

#[test]
fn the_payments_of_a_batch_that_stays_whole_are_listed() {
    let account = read(BANK_DATA);
    let batch = transactions(&account).iter().find(|t| t.amount == Money::from_minor(-123_400, Currency::EUR)).unwrap();
    assert_eq!((batch.purpose.as_str(), batch.counterparty_name.as_deref()), ("", None));
    assert_eq!(batch.extras.text(keys::BATCH_MESSAGE_ID), Some("MSG-4"));
    assert_eq!(batch.extras.get(keys::BATCH_COUNT), Some(12), "as the bank says, also where it lists fewer");
    assert_eq!(batch.extras.get(keys::BATCH_TOTAL), None, "the amount booked");
    let [first, second] = batch.extras.records(keys::PARTS) else { panic!("{batch:?}") };
    let mut expected = Record::builder();
    expected
        .text(keys::NAME, "Payee One")
        .text(keys::IBAN, "DE84000000009876543210")
        .text(keys::PURPOSE, "Salary\nJanuary")
        .text(keys::PURPOSE_CODE, "SALA")
        .text(keys::END_TO_END_REFERENCE, "RUN-1")
        .put(keys::ORIGINAL_AMOUNT, amount("700", "EUR"));
    assert_eq!(*first, expected.build().unwrap(), "{first:?}");
    assert_eq!((second.text(keys::NAME), second.get(keys::AMOUNT)), (Some("Payee Two"), None));
    assert_eq!(batch.extras.get(keys::PARTS_LEFT_OUT), None);
}

#[test]
fn the_transactions_of_a_split_batch_know_the_whole() {
    let account = read(BANK_DATA);
    let (a, b) = (extras(&account, "Part A"), extras(&account, "Part B"));
    for part in [a, b] {
        assert_eq!((part.get(keys::BATCH_COUNT), part.get(keys::BATCH_TOTAL)), (Some(2), eur("30.00")));
        assert!(part.records(keys::PARTS).is_empty() && part.get(keys::ITEM_AMOUNT).is_none());
    }
    assert_eq!(a.text(keys::BOOKING_REFERENCE), Some("REF-5"), "its own reference is the transaction's");
    assert_eq!(b.text(keys::BOOKING_REFERENCE), None, "REF-5#1 is the transaction's");
}

/// The bank itemises one payment with another amount than it booked.
#[test]
fn the_amount_of_the_only_payment_is_kept_where_it_is_another() {
    let document = BANK_DATA.replacen(
        "<Amt Ccy=\"EUR\">47.50</Amt><CdtDbtInd>DBIT</CdtDbtInd>\n            <AmtDtls>",
        "<Amt Ccy=\"EUR\">46.25</Amt><CdtDbtInd>DBIT</CdtDbtInd>\n            <AmtDtls>",
        1,
    );
    assert_ne!(document, BANK_DATA);
    assert_eq!(extras(&read(&document), "Card abroad").get(keys::ITEM_AMOUNT), eur("-46.25"));
}

/// `:61:` with the original amount and charges, `:86:` with the ultimate
/// parties and an account without IBAN.
#[test]
fn an_mt940_gives_what_it_has() {
    let entry = |line: &str, rest: &str| format!("{line}\r\n:86:{rest}\r\n");
    let document = format!(
        ":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n{}{}{}:62F:C260102EUR87,50\r\n-",
        entry(":61:2601020102RC5,00NTRFNONREF//REF-1", "166?00GUTSCHRIFT?20SVWZ+Old account?3037040044?310532013001?32Payer"),
        entry(
            ":61:2601020102D12,50NDDTNONREF//REF-2\r\n/OCMT/USD14,00//CHGS/EUR0,50/",
            "105?00LASTSCHRIFT?20SVWZ+Debit?21ABWE+Bookshop Example?32PayPal Europe"
        ),
        entry(":61:2601020102C5,00NTRFNONREF//REF-3", "166?20SVWZ+Credit?21ABWA+Muster Holding?32Anna"),
    );
    let account = read(&document);

    let old = extras(&account, "Old account");
    assert_eq!((old.text(keys::BANK_CODE), old.text(keys::ACCOUNT_NUMBER)), (Some("37040044"), Some("0532013001")));
    assert!(old.has(keys::REVERSAL));
    let debit = extras(&account, "Debit");
    assert_eq!(debit.get(keys::ORIGINAL_AMOUNT), Some(amount("14", "USD")));
    assert_eq!(debit.get(keys::CHARGES), eur("0.5"));
    assert_eq!(*extras(&account, "Credit"), texts(&[(keys::ULTIMATE_PARTY, "Muster Holding")]));
}

/// An entry of an MT940 has nothing beyond its fields, usually.
#[test]
fn an_ordinary_mt940_entry_has_no_extras() {
    let document = ":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
        :61:2601020102D12,50NDDTKREF1//REF-9\r\n\
        :86:105?00SEPA-LASTSCHRIFT?109310?20EREF+E2E-9?21SVWZ+Rechnung 9?30BYLADEM1001\r\n\
        ?31DE12500105170648489890?32Stadtwerke?34997\r\n\
        :62F:C260102EUR87,50\r\n-";
    let account = read(document);
    assert!(extras(&account, "Rechnung 9").is_empty(), "{:?}", extras(&account, "Rechnung 9"));
    let [statement] = &account.data.statements[..] else { panic!("{:?}", account.data.statements) };
    assert!(statement.extras.records(keys::INFORMATION_ENTRIES).is_empty());
    assert!(statement.extras.records(keys::UNUSABLE_ENTRIES).is_empty(), "{statement:?}");
}

// -- Entries that are no transactions -----------------------------------------------

#[test]
fn entries_that_are_no_transactions_are_kept_with_their_statement() {
    let account = read(BANK_DATA);
    assert_eq!(account.data.skipped_entries, 1);
    let [statement] = &account.data.statements[..] else { panic!("{:?}", account.data.statements) };
    assert_eq!(statement.day, Date::new(2026, 1, 8), "the last booking's: no closing balance");

    let [announced] = statement.extras.records(keys::INFORMATION_ENTRIES) else { panic!("{statement:?}") };
    assert_eq!((announced.text(keys::NAME), announced.text(keys::PURPOSE)), (Some("Announcer"), Some("Announced")));
    assert_eq!((announced.get(keys::AMOUNT), announced.get(keys::ENTRY_STATUS)), (eur("40"), Some(4)));
    assert_eq!((announced.get(keys::BOOKING_DATE), announced.get(keys::VALUE_DATE)), (None, Date::new(2026, 1, 7)));
    assert_eq!((announced.text(keys::BOOKING_REFERENCE), announced.get(keys::ENTRY_NUMBER)), (Some("REF-6"), None));

    let [unusable] = statement.extras.records(keys::UNUSABLE_ENTRIES) else { panic!("{statement:?}") };
    assert_eq!((unusable.get(keys::AMOUNT), unusable.get(keys::ENTRY_STATUS)), (eur("-0.001"), Some(1)));
    assert_eq!(unusable.get(keys::BOOKING_DATE), Date::new(2026, 1, 8));
}

/// The booking first, then its payments, all with its number.
#[test]
fn a_batch_for_information_is_kept_with_its_payments() {
    let document = BANK_DATA.replace(
        "<CdtDbtInd>DBIT</CdtDbtInd><Sts><Cd>BOOK</Cd></Sts>\n        <BookgDt><Dt>2026-01-05</Dt></BookgDt>",
        "<CdtDbtInd>DBIT</CdtDbtInd><Sts><Cd>INFO</Cd></Sts>\n        <BookgDt><Dt>2026-01-05</Dt></BookgDt>",
    );
    assert_ne!(document, BANK_DATA);
    let account = read(&document);
    let entries = account.data.statements[0].extras.records(keys::INFORMATION_ENTRIES);
    let summary: Vec<_> = entries.iter().map(|e| (e.get(keys::ENTRY_NUMBER), e.text(keys::NAME))).collect();
    assert_eq!(
        summary,
        [(Some(4), None), (Some(4), Some("Payee One")), (Some(4), Some("Payee Two")), (None, Some("Announcer"))]
    );
    assert_eq!(entries[0].get(keys::AMOUNT), eur("-1234"));
    assert_eq!(entries[0].text(keys::PAYMENT_INFORMATION_ID), Some("PMTINF-4"));
}

/// The day of the closing balance comes before that of the last booking,
/// and what the library couldn't read at all is counted.
#[test]
fn a_statement_counts_what_could_not_be_read() {
    let document = ":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1\r\n:60F:C260101EUR1,00\r\n\
        :61:2601020102D0,50NTRFNONREF\r\n:61:2601020102DX,YZNTRFNONREF\r\n:62F:C260131EUR0,50\r\n-";
    let account = read(document);
    let [statement] = &account.data.statements[..] else { panic!("{:?}", account.data.statements) };
    assert_eq!(statement.day, Date::new(2026, 1, 31));
    assert_eq!(statement.extras.get(keys::UNREADABLE), Some(1));
}

// -- Limits ----------------------------------------------------------------------------

/// A camt.053 with one batch of `count` payments without amounts, each with
/// a purpose of `purpose` characters.
fn batch_of(count: usize, purpose: usize) -> String {
    let purpose = "x".repeat(purpose);
    let payments: String = (0..count)
        .map(|index| format!("<TxDtls><Refs><EndToEndId>E{index}</EndToEndId></Refs><RmtInf><Ustrd>{purpose}</Ustrd></RmtInf></TxDtls>"))
        .collect();
    format!(
        r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.08"><BkToCstmrStmt><Stmt><Id>S</Id>
        <Acct><Id><IBAN>DE89370400440532013000</IBAN></Id><Ccy>EUR</Ccy></Acct>
        <Ntry><Amt Ccy="EUR">1.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><Sts><Cd>BOOK</Cd></Sts>
        <BookgDt><Dt>2026-01-05</Dt></BookgDt><NtryDtls>{payments}</NtryDtls></Ntry></Stmt></BkToCstmrStmt></Document>"#
    )
}

/// More than one set may hold never fails the read: the first payments stay,
/// and it says how many don't.
#[test]
fn a_batch_of_thousands_keeps_the_first_payments_and_counts_the_others() {
    for (payments, purpose) in [(5_000, 4), (1_100, 2_000)] {
        let account = read(&batch_of(payments, purpose));
        let [batch] = transactions(&account) else { panic!() };
        let kept = batch.extras.records(keys::PARTS);
        assert!((100..=MAX_EXTRAS_RECORDS).contains(&kept.len()), "{} of {payments}", kept.len());
        let left_out = usize::try_from(batch.extras.get(keys::PARTS_LEFT_OUT).unwrap()).unwrap();
        assert_eq!(kept.len() + left_out, payments);
        assert_eq!(kept.last().unwrap().text(keys::END_TO_END_REFERENCE), Some(&*format!("E{}", kept.len() - 1)));
    }
}

/// Texts longer than any bank sends are cut to what the protocol carries.
#[test]
fn texts_beyond_their_limit_are_cut() {
    let document =
        BANK_DATA.replace("Bookshop Example", &"ä".repeat(10_000)).replace("RF18539007547034", &"9".repeat(10_000));
    let reversed = read(&document);
    let reversed = extras(&reversed, "Reversed");
    assert_eq!(reversed.text(keys::ULTIMATE_PARTY).map(str::len), Some(1_024));
    assert_eq!(reversed.text(keys::CREDITOR_REFERENCE).map(str::len), Some(1_024));
}

/// What a bank says besides its bookings may exceed what a response
/// carries: the bookings all arrive, without it.
#[test]
fn bookings_arrive_also_where_what_is_said_about_them_is_too_much() {
    let text = "x".repeat(1_000);
    let details: String = (0..330)
        .map(|_| format!("<TxDtls><RltdPties><Cdtr><Pty><Nm>{text}</Nm></Pty></Cdtr></RltdPties></TxDtls>"))
        .collect();
    let entry = format!(
        r#"<Ntry><Amt Ccy="EUR">1.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><Sts>STATUS</Sts>
        <BookgDt><Dt>2026-01-05</Dt></BookgDt><NtryDtls>{details}</NtryDtls></Ntry>"#
    );
    // Of booked entries 64 MiB are carried, of those for information 3 MiB:
    // a file has at most 16 MiB, so only the latter can be reached here.
    let statements: String = (0..40)
        .map(|_| {
            format!(
                r#"<Stmt><Id>S</Id><Acct><Id><IBAN>DE89370400440532013000</IBAN></Id><Ccy>EUR</Ccy></Acct>{}
                <Ntry><Amt Ccy="EUR">2.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><Sts>BOOK</Sts>
                <BookgDt><Dt>2026-01-05</Dt></BookgDt></Ntry></Stmt>"#,
                entry.replace("STATUS", "INFO")
            )
        })
        .collect();
    let document = format!(
        r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt>{statements}</BkToCstmrStmt></Document>"#
    );
    let file = read_file(&ImportFileRequest { format: Some(FileFormat::Camt), data: document.into() }).unwrap();

    assert_eq!(file.validate(), Ok(()));
    assert!(file.accounts.iter().all(|account| transactions(account).len() == 1));
    let with_records = file.accounts.iter().filter(|account| !account.data.statements.is_empty()).count();
    assert!((1..40).contains(&with_records), "{with_records}");
}
