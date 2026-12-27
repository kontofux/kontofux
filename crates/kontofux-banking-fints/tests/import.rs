/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Statement files read by the backend: the cases of the app's former camt
//! reader (`kontofux-core`'s `camt.rs`), ported to the library's readers
//! and the mapping a sync uses, plus MT940/MT942 and format recognition.
//! What the database does with an imported statement is tested in
//! `kontofux-core` (`import.rs`).

use kontofux_banking::types::{FileFormat, ImportFileRequest, ImportedAccount, ImportedFile, RemoteTransaction};
use kontofux_banking::{BankErrorKind, RequestProblem};
use kontofux_banking_fints::import::read_file;
use kontofux_model::{BookingStatus, Currency, Date, Money};

const OWN_IBAN: &str = "DE89370400440532013000";
const EMPLOYER_IBAN: &str = "DE02500105170137075030";
const LANDLORD_IBAN: &str = "DE12500105170648489890";

/// A single-account camt.053.001.02 statement: one incoming salary credit
/// and one outgoing SEPA direct debit, with opening, closing and available
/// balances.
const SINGLE_ACCOUNT_CAMT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02">
  <BkToCstmrStmt>
    <GrpHdr>
      <MsgId>MSG-001</MsgId>
      <CreDtTm>2026-06-01T08:00:00</CreDtTm>
    </GrpHdr>
    <Stmt>
      <Id>STMT-001</Id>
      <CreDtTm>2026-06-01T08:00:00</CreDtTm>
      <Acct>
        <Id><IBAN>DE89370400440532013000</IBAN></Id>
        <Ccy>EUR</Ccy>
        <Ownr><Nm>Erika Mustermann</Nm></Ownr>
        <Svcr><FinInstnId><BIC>COBADEFFXXX</BIC></FinInstnId></Svcr>
      </Acct>
      <Bal>
        <Tp><CdOrPrtry><Cd>OPBD</Cd></CdOrPrtry></Tp>
        <Amt Ccy="EUR">1000.00</Amt>
        <CdtDbtInd>CRDT</CdtDbtInd>
        <Dt><Dt>2026-05-01</Dt></Dt>
      </Bal>
      <Bal>
        <Tp><CdOrPrtry><Cd>CLBD</Cd></CdOrPrtry></Tp>
        <Amt Ccy="EUR">3349.01</Amt>
        <CdtDbtInd>CRDT</CdtDbtInd>
        <Dt><Dt>2026-05-31</Dt></Dt>
      </Bal>
      <Bal>
        <Tp><CdOrPrtry><Cd>CLAV</Cd></CdOrPrtry></Tp>
        <Amt Ccy="EUR">3200.00</Amt>
        <CdtDbtInd>CRDT</CdtDbtInd>
        <Dt><Dt>2026-05-31</Dt></Dt>
      </Bal>
      <Ntry>
        <NtryRef>NTRY-1</NtryRef>
        <Amt Ccy="EUR">3200.00</Amt>
        <CdtDbtInd>CRDT</CdtDbtInd>
        <Sts>BOOK</Sts>
        <BookgDt><Dt>2026-05-01</Dt></BookgDt>
        <ValDt><Dt>2026-05-01</Dt></ValDt>
        <AcctSvcrRef>ASR-SALARY-05</AcctSvcrRef>
        <BkTxCd>
          <Domn><Cd>PMNT</Cd><Fmly><Cd>RCDT</Cd><SubFmlyCd>ESCT</SubFmlyCd></Fmly></Domn>
          <Prtry><Cd>NTRF+051</Cd><Issr>DK</Issr></Prtry>
        </BkTxCd>
        <NtryDtls>
          <TxDtls>
            <Refs>
              <EndToEndId>SALARY-2026-05</EndToEndId>
            </Refs>
            <RltdPties>
              <Dbtr><Nm>Employer GmbH</Nm></Dbtr>
              <DbtrAcct><Id><IBAN>DE02500105170137075030</IBAN></Id></DbtrAcct>
            </RltdPties>
            <RltdAgts>
              <DbtrAgt><FinInstnId><BIC>INGDDEFFXXX</BIC></FinInstnId></DbtrAgt>
            </RltdAgts>
            <Purp><Cd>SALA</Cd></Purp>
            <RmtInf><Ustrd>Salary May 2026</Ustrd></RmtInf>
          </TxDtls>
        </NtryDtls>
      </Ntry>
      <Ntry>
        <NtryRef>NTRY-2</NtryRef>
        <Amt Ccy="EUR">850.99</Amt>
        <CdtDbtInd>DBIT</CdtDbtInd>
        <Sts>BOOK</Sts>
        <BookgDt><Dt>2026-05-02</Dt></BookgDt>
        <ValDt><Dt>2026-05-02</Dt></ValDt>
        <AcctSvcrRef>ASR-RENT-05</AcctSvcrRef>
        <BkTxCd>
          <Domn><Cd>PMNT</Cd><Fmly><Cd>IDDT</Cd><SubFmlyCd>ESDD</SubFmlyCd></Fmly></Domn>
          <Prtry><Cd>NDDT+105</Cd><Issr>DK</Issr></Prtry>
        </BkTxCd>
        <NtryDtls>
          <TxDtls>
            <Refs>
              <EndToEndId>RENT-2026-05</EndToEndId>
              <MndtId>MNDT-RENT-2024-0007</MndtId>
            </Refs>
            <RltdPties>
              <Cdtr>
                <Nm>Landlord Properties</Nm>
                <Id><PrvtId><Othr><Id>DE98ZZZ00000012345</Id><SchmeNm><Prtry>SEPA</Prtry></SchmeNm></Othr></PrvtId></Id>
              </Cdtr>
              <CdtrAcct><Id><IBAN>DE12500105170648489890</IBAN></Id></CdtrAcct>
            </RltdPties>
            <RmtInf><Ustrd>Rent May 2026</Ustrd></RmtInf>
          </TxDtls>
        </NtryDtls>
      </Ntry>
    </Stmt>
  </BkToCstmrStmt>
</Document>"#;

/// The same shape with two `<Stmt>` blocks: a bank batching two accounts'
/// statements into one export.
const MULTI_ACCOUNT_CAMT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02">
  <BkToCstmrStmt>
    <GrpHdr><MsgId>MSG-002</MsgId><CreDtTm>2026-06-01T08:00:00</CreDtTm></GrpHdr>
    <Stmt>
      <Id>STMT-A</Id>
      <CreDtTm>2026-06-01T08:00:00</CreDtTm>
      <Acct><Id><IBAN>DE89370400440532013000</IBAN></Id><Ccy>EUR</Ccy></Acct>
      <Ntry>
        <Amt Ccy="EUR">10.00</Amt>
        <CdtDbtInd>CRDT</CdtDbtInd>
        <Sts>BOOK</Sts>
        <BookgDt><Dt>2026-05-01</Dt></BookgDt>
        <AcctSvcrRef>A-1</AcctSvcrRef>
      </Ntry>
    </Stmt>
    <Stmt>
      <Id>STMT-B</Id>
      <CreDtTm>2026-06-01T08:00:00</CreDtTm>
      <Acct><Id><IBAN>DE44500105175407324931</IBAN></Id><Ccy>EUR</Ccy></Acct>
      <Ntry>
        <Amt Ccy="EUR">20.00</Amt>
        <CdtDbtInd>DBIT</CdtDbtInd>
        <Sts>BOOK</Sts>
        <BookgDt><Dt>2026-05-02</Dt></BookgDt>
        <AcctSvcrRef>B-1</AcctSvcrRef>
      </Ntry>
    </Stmt>
  </BkToCstmrStmt>
</Document>"#;

/// A direct debit in the camt.053.001.08 shape: party details below
/// `<Pty>`, and only structured remittance information.
const PARTY_CHOICE_SHAPE_CAMT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.08">
  <BkToCstmrStmt>
    <GrpHdr><MsgId>MSG-003</MsgId><CreDtTm>2026-06-01T08:00:00</CreDtTm></GrpHdr>
    <Stmt>
      <Id>STMT-C</Id>
      <Acct><Id><IBAN>DE89370400440532013000</IBAN></Id><Ccy>EUR</Ccy></Acct>
      <Ntry>
        <Amt Ccy="EUR">850.99</Amt>
        <CdtDbtInd>DBIT</CdtDbtInd>
        <Sts><Cd>BOOK</Cd></Sts>
        <BookgDt><Dt>2026-05-02</Dt></BookgDt>
        <AcctSvcrRef>ASR-RENT-05</AcctSvcrRef>
        <NtryDtls>
          <TxDtls>
            <RltdPties>
              <Cdtr>
                <Pty>
                  <Nm>Landlord Properties</Nm>
                  <Id><PrvtId><Othr><Id>DE98ZZZ00000012345</Id><SchmeNm><Prtry>SEPA</Prtry></SchmeNm></Othr></PrvtId></Id>
                </Pty>
              </Cdtr>
              <CdtrAcct><Id><IBAN>DE12500105170648489890</IBAN></Id></CdtrAcct>
            </RltdPties>
            <RmtInf>
              <Strd>
                <CdtrRefInf><Ref>INV-2026-0512</Ref></CdtrRefInf>
                <AddtlRmtInf>Rent May 2026</AddtlRmtInf>
              </Strd>
            </RmtInf>
          </TxDtls>
        </NtryDtls>
      </Ntry>
    </Stmt>
  </BkToCstmrStmt>
</Document>"#;

/// An MT940 statement with a structured `:86:` field.
const MT940: &str = ":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
:61:2601020102D12,50NDDTKREF1//BANKREF-9\r\n\
:86:105?00SEPA-LASTSCHRIFT?109310?20EREF+E2E-9?21SVWZ+Rechnung 9?30BYLADEM1001\r\n\
?31DE12500105170648489890?32Stadtwerke?34997\r\n\
:62F:C260102EUR87,50\r\n:64:C260102EUR80,00\r\n-";

fn read(format: Option<FileFormat>, document: &[u8]) -> ImportedFile {
    read_file(&ImportFileRequest::statement(format, document.to_vec())).expect("the file is read")
}

fn camt(xml: &str) -> Vec<ImportedAccount> {
    let file = read(Some(FileFormat::Camt), xml.as_bytes());
    assert_eq!(file.format, FileFormat::Camt);
    file.accounts
}

fn transactions(account: &ImportedAccount) -> &[RemoteTransaction] {
    account.data.transactions.as_deref().expect("transactions")
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

/// The transaction of the only account whose counterparty is `name`.
fn by_counterparty<'a>(account: &'a ImportedAccount, name: &str) -> &'a RemoteTransaction {
    transactions(account).iter().find(|t| t.counterparty_name.as_deref() == Some(name)).expect(name)
}

fn salary(account: &ImportedAccount) -> &RemoteTransaction {
    by_counterparty(account, "Employer GmbH")
}

fn rent(account: &ImportedAccount) -> &RemoteTransaction {
    by_counterparty(account, "Landlord Properties")
}

// -- Format --------------------------------------------------------------------

#[test]
fn the_format_is_recognised_from_the_content_or_left_to_the_user() {
    assert_eq!(read(None, SINGLE_ACCOUNT_CAMT.as_bytes()).format, FileFormat::Camt);
    assert_eq!(read(None, MT940.as_bytes()).format, FileFormat::Mt940);
    let unknown = read_file(&ImportFileRequest::statement(None, b"Datum;Betrag\n".to_vec())).unwrap_err();
    assert_eq!((unknown.kind, unknown.problem), (BankErrorKind::InvalidRequest, Some(RequestProblem::UnknownFormat)));
}

#[test]
fn a_document_of_another_kind_is_refused() {
    let other = "<Document xmlns=\"urn:whatever\"><SomethingElse/></Document>";
    let error = read_file(&ImportFileRequest::statement(Some(FileFormat::Camt), other.into())).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::InvalidRequest);
}

// -- Accounts and balances -----------------------------------------------------

#[test]
fn the_account_its_holder_and_closing_balances_are_read() {
    let accounts = camt(SINGLE_ACCOUNT_CAMT);
    let [account] = accounts.as_slice() else { panic!("{accounts:?}") };
    assert_eq!(account.account.iban.as_deref(), Some(OWN_IBAN));
    assert_eq!(account.currency, Some(Currency::EUR));
    assert_eq!(account.owner.as_deref(), Some("Erika Mustermann"));
    assert_eq!(account.bic.as_deref(), Some("COBADEFFXXX"));
    let booked = account.data.booked_balance.unwrap();
    assert_eq!((booked.amount, booked.date), (eur(334_901), Some(day(5, 31))));
    assert_eq!(account.data.available_balance.map(|balance| balance.amount), Some(eur(320_000)));
}

#[test]
fn a_file_can_cover_more_than_one_account() {
    let accounts = camt(MULTI_ACCOUNT_CAMT);
    let ibans: Vec<_> = accounts.iter().map(|account| account.account.iban.as_deref()).collect();
    assert_eq!(ibans, [Some(OWN_IBAN), Some("DE44500105175407324931")]);
    assert!(accounts.iter().all(|account| transactions(account).len() == 1));
}

#[test]
fn a_proprietary_account_id_is_an_account_number_not_an_iban() {
    let other = |id: &str| {
        SINGLE_ACCOUNT_CAMT.replace(&format!("<IBAN>{OWN_IBAN}</IBAN>"), &format!("<Othr><Id>{id}</Id></Othr>"))
    };
    let split = camt(&other("12030000/202051")).remove(0).account;
    assert_eq!(split.iban, None);
    assert_eq!((split.bank_code.as_deref(), split.account_number.as_deref()), (Some("12030000"), Some("202051")));
    let whole = camt(&other("ACC-77")).remove(0).account;
    assert_eq!((whole.bank_code, whole.account_number.as_deref()), (None, Some("ACC-77")));
}

// -- Transactions --------------------------------------------------------------

#[test]
fn an_incoming_credit_names_the_debtor() {
    let accounts = camt(SINGLE_ACCOUNT_CAMT);
    let salary = salary(&accounts[0]);
    assert_eq!(salary.counterparty_iban.as_deref(), Some(EMPLOYER_IBAN));
    assert_eq!(salary.counterparty_bic.as_deref(), Some("INGDDEFFXXX"));
    assert_eq!((salary.amount, salary.status.is_booked()), (eur(320_000), true));
    assert_eq!((salary.booking_date, salary.value_date), (day(5, 1), Some(day(5, 1))));
    assert_eq!(salary.purpose, "Salary May 2026");
    assert_eq!(salary.purpose_code.as_deref(), Some("SALA"));
    assert_eq!(salary.end_to_end_reference.as_deref(), Some("SALARY-2026-05"));
    assert_eq!((salary.booking_key.as_deref(), salary.transaction_code.as_deref()), (Some("NTRF"), Some("051")));
    assert_eq!(salary.bank_ref.as_deref(), Some("ASR-SALARY-05"));
}

#[test]
fn an_outgoing_direct_debit_names_the_creditor() {
    let accounts = camt(SINGLE_ACCOUNT_CAMT);
    let rent = rent(&accounts[0]);
    assert_eq!(rent.counterparty_iban.as_deref(), Some(LANDLORD_IBAN));
    assert_eq!(rent.amount, eur(-85_099));
    assert_eq!(rent.mandate_reference.as_deref(), Some("MNDT-RENT-2024-0007"));
    assert_eq!(rent.creditor_id.as_deref(), Some("DE98ZZZ00000012345"));
    assert_eq!(rent.end_to_end_reference.as_deref(), Some("RENT-2026-05"));
    assert_eq!((rent.booking_key.as_deref(), rent.transaction_code.as_deref()), (Some("NDDT"), Some("105")));
    assert_eq!(rent.bank_ref.as_deref(), Some("ASR-RENT-05"));
}

/// The DFÜ agreement's code (appendix 3, 7.1.8.5.2): `SWIFT code + GVC +
/// prima nota + text key extension`, of the transaction; the entry's
/// `AddtlNtryInf` is the booking text, never the purpose.
#[test]
fn a_german_bank_transaction_code_fills_its_fields() {
    let code = "<BkTxCd><Prtry><Cd>NTRF+166+9310+997</Cd><Issr>DK</Issr></Prtry></BkTxCd>";
    let xml = SINGLE_ACCOUNT_CAMT
        .replace("<Cd>NTRF+051</Cd>", "<Cd>NTRF+166+9310+997</Cd>")
        .replacen("<Purp><Cd>SALA</Cd></Purp>", &format!("{code}<Purp><Cd>SALA</Cd></Purp>"), 1)
        .replacen("</NtryDtls>", "</NtryDtls><AddtlNtryInf>GUTSCHR. UEBERWEISUNG</AddtlNtryInf>", 1);
    let accounts = camt(&xml);
    let salary = salary(&accounts[0]);
    assert_eq!((salary.booking_key.as_deref(), salary.transaction_code.as_deref()), (Some("NTRF"), Some("166")));
    assert_eq!(salary.primanota_number.as_deref(), Some("9310"));
    assert_eq!(salary.text_key_extension.as_deref(), Some("997"));
    assert_eq!(salary.booking_text.as_deref(), Some("GUTSCHR. UEBERWEISUNG"));
    assert_eq!(salary.purpose, "Salary May 2026");
}

/// A transaction without its own code takes the entry's, prima nota
/// included.
#[test]
fn the_entry_code_gives_what_the_transaction_code_doesnt() {
    let xml = SINGLE_ACCOUNT_CAMT.replace("<Cd>NTRF+051</Cd>", "<Cd>NTRF+166+9310+997</Cd>");
    let accounts = camt(&xml);
    let salary = salary(&accounts[0]);
    assert_eq!((salary.booking_key.as_deref(), salary.transaction_code.as_deref()), (Some("NTRF"), Some("166")));
    assert_eq!(salary.primanota_number.as_deref(), Some("9310"));
    assert_eq!(salary.text_key_extension.as_deref(), Some("997"));
}

#[test]
fn the_newer_party_shape_and_structured_remittance_are_read() {
    let accounts = camt(PARTY_CHOICE_SHAPE_CAMT);
    let rent = rent(&accounts[0]);
    assert_eq!(rent.creditor_id.as_deref(), Some("DE98ZZZ00000012345"));
    assert_eq!(rent.purpose, "INV-2026-0512", "the creditor reference where there is no unstructured text");
}

#[test]
fn amounts_that_cant_be_held_exactly_skip_their_entry() {
    for amount in ["850.995", "8.5e2"] {
        let xml =
            SINGLE_ACCOUNT_CAMT.replace("<Amt Ccy=\"EUR\">850.99</Amt>", &format!("<Amt Ccy=\"EUR\">{amount}</Amt>"));
        let account = camt(&xml).remove(0);
        assert_eq!(transactions(&account).len(), 1, "{amount}: never rounded");
        assert_eq!(account.data.skipped_entries, 1, "{amount}: counted");
    }
}

/// A balance is no entry: it is left out, but no transaction is missing.
#[test]
fn a_balance_that_cant_be_held_exactly_is_no_skipped_entry() {
    // The first 3200.00 is the available balance, the next an entry's.
    let xml = SINGLE_ACCOUNT_CAMT.replacen(">3349.01<", ">3349.015<", 1).replacen(">3200.00<", ">3200.005<", 1);
    let account = camt(&xml).remove(0);
    assert_eq!((account.data.booked_balance, account.data.available_balance), (None, None), "never rounded");
    assert_eq!(account.data.skipped_entries, 0);
    assert_eq!(transactions(&account).len(), 2);
}

#[test]
fn amounts_use_the_minor_unit_of_their_own_currency() {
    let xml = SINGLE_ACCOUNT_CAMT.replace("<Amt Ccy=\"EUR\">850.99</Amt>", "<Amt Ccy=\"JPY\">851</Amt>");
    let accounts = camt(&xml);
    assert_eq!(rent(&accounts[0]).amount, Money::from_minor(-851, Currency::new("JPY").unwrap()));
}

#[test]
fn entries_without_a_reference_have_none() {
    let xml = SINGLE_ACCOUNT_CAMT
        .replace("<AcctSvcrRef>ASR-SALARY-05</AcctSvcrRef>", "")
        .replace("<NtryRef>NTRY-1</NtryRef>", "");
    let accounts = camt(&xml);
    assert_eq!(salary(&accounts[0]).bank_ref, None);
    assert_eq!(camt(&xml), accounts, "read the same way every time");
}

#[test]
fn entry_numbers_within_a_statement_are_not_references() {
    let with_entry_ref = |entry_ref: &str| {
        let xml = SINGLE_ACCOUNT_CAMT
            .replace("<AcctSvcrRef>ASR-SALARY-05</AcctSvcrRef>", "")
            .replace("<NtryRef>NTRY-1</NtryRef>", &format!("<NtryRef>{entry_ref}</NtryRef>"));
        salary(&camt(&xml)[0]).bank_ref.clone()
    };
    assert_eq!(with_entry_ref("1"), None);
    assert_eq!(with_entry_ref(" 000017 "), None);
    assert_eq!(with_entry_ref("NTRY-1").as_deref(), Some("NTRY-1"));
    assert_eq!(with_entry_ref("2026050112345").as_deref(), Some("2026050112345"));
}

// -- Batches -------------------------------------------------------------------

/// The amounts and references of the transactions whose purpose or
/// counterparty contains `marker`.
fn amounts_and_refs(account: &ImportedAccount, marker: &str) -> Vec<(i64, Option<String>)> {
    transactions(account)
        .iter()
        .filter(|t| {
            t.purpose.contains(marker) || t.counterparty_name.as_deref().is_some_and(|name| name.contains(marker))
        })
        .map(|t| (t.amount.minor(), t.bank_ref.clone()))
        .collect()
}

fn batch_fixture() -> String {
    fixture("batch-and-duplicates.camt.xml")
}

#[test]
fn batch_parts_with_their_own_amounts_are_split_with_indexed_references() {
    let accounts = camt(&batch_fixture());
    let refs: Vec<_> = transactions(&accounts[0]).iter().filter_map(|t| t.bank_ref.as_deref()).collect();
    assert_eq!(refs, ["ASR-SALARY-05", "BATCH-7#0", "BATCH-7#1"]);
    assert_eq!(
        amounts_and_refs(&accounts[0], "Batch part"),
        [(-5_025, Some("BATCH-7#0".to_owned())), (-2_525, Some("BATCH-7#1".to_owned()))]
    );
}

#[test]
fn a_v02_batch_is_split_where_its_amount_details_add_up() {
    let accounts = camt(&fixture("batch-v02.camt.xml"));
    let parts: Vec<_> =
        transactions(&accounts[0]).iter().map(|t| (t.counterparty_name.as_deref(), t.amount.minor())).collect();
    assert_eq!(parts, [(None, -30_000)], "the second part names no amount booked: the entry stays whole");
    assert_eq!(transactions(&accounts[0])[0].bank_ref.as_deref(), Some("2026050512345"));

    let complete = fixture("batch-v02.camt.xml")
        .replace("<InstdAmt><Amt Ccy=\"EUR\">150.00</Amt></InstdAmt>", "<TxAmt><Amt Ccy=\"EUR\">150.00</Amt></TxAmt>");
    let accounts = camt(&complete);
    let parts: Vec<_> =
        transactions(&accounts[0]).iter().map(|t| (t.counterparty_name.as_deref(), t.amount.minor())).collect();
    assert_eq!(parts, [(Some("Payee One"), -10_000), (Some("Payee Two"), -15_000), (Some("Payee Three"), -5_000)]);
    let refs: Vec<_> = transactions(&accounts[0]).iter().map(|t| t.bank_ref.as_deref()).collect();
    assert_eq!(refs, [Some("2026050512345#0"), Some("2026050512345#1"), Some("2026050512345#2")]);
}

#[test]
fn batch_parts_without_their_own_direction_take_the_entry_direction() {
    let xml = batch_fixture()
        .replace(
            "<Amt Ccy=\"EUR\">50.25</Amt>\n            <CdtDbtInd>DBIT</CdtDbtInd>",
            "<Amt Ccy=\"EUR\">50.25</Amt>",
        )
        .replace(
            "<Amt Ccy=\"EUR\">25.25</Amt>\n            <CdtDbtInd>DBIT</CdtDbtInd>",
            "<Amt Ccy=\"EUR\">25.25</Amt>",
        );
    let accounts = camt(&xml);
    let amounts: Vec<_> = amounts_and_refs(&accounts[0], "Batch part").into_iter().map(|(amount, _)| amount).collect();
    assert_eq!(amounts, [-5_025, -2_525]);
    let creditors: Vec<_> = transactions(&accounts[0])
        .iter()
        .filter(|t| t.purpose.contains("Batch part"))
        .map(|t| t.counterparty_name.as_deref())
        .collect();
    assert_eq!(creditors, [Some("Utility A"), Some("Utility B")]);
}

#[test]
fn a_batch_whose_parts_dont_add_up_or_lack_an_amount_stays_one_transaction() {
    for broken in [
        batch_fixture().replace("<Amt Ccy=\"EUR\">25.25</Amt>", "<Amt Ccy=\"EUR\">20.00</Amt>"),
        batch_fixture().replace("<Amt Ccy=\"EUR\">25.25</Amt>", ""),
        batch_fixture().replace("<Amt Ccy=\"EUR\">25.25</Amt>", "<Amt Ccy=\"USD\">25.25</Amt>"),
    ] {
        let accounts = camt(&broken);
        assert_eq!(amounts_and_refs(&accounts[0], "Batch part"), []);
        let whole: Vec<_> = transactions(&accounts[0]).iter().filter(|t| t.amount == eur(-7_550)).collect();
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].bank_ref.as_deref(), Some("BATCH-7"));
    }
}

#[test]
fn a_single_detail_always_takes_the_entry_amount() {
    let xml = batch_fixture().replace(
        "<Refs><EndToEndId>SALARY-2026-05</EndToEndId></Refs>",
        "<Refs><EndToEndId>SALARY-2026-05</EndToEndId></Refs><Amt Ccy=\"EUR\">1.00</Amt>",
    );
    let accounts = camt(&xml);
    assert_eq!(amounts_and_refs(&accounts[0], "Employer GmbH"), [(320_000, Some("ASR-SALARY-05".to_owned()))]);
}

#[test]
fn identical_bookings_without_references_are_two_transactions() {
    let accounts = camt(&batch_fixture());
    let coffees = transactions(&accounts[0]).iter().filter(|t| t.counterparty_name.as_deref() == Some("Coffee  Shop"));
    assert_eq!(coffees.count(), 2);
}

// -- Status and dates ----------------------------------------------------------

/// `SINGLE_ACCOUNT_CAMT` in version 08, which names its parties below
/// `Pty`.
fn as_v08() -> String {
    SINGLE_ACCOUNT_CAMT
        .replace("camt.053.001.02", "camt.053.001.08")
        .replace("<Dbtr><Nm>Employer GmbH</Nm></Dbtr>", "<Dbtr><Pty><Nm>Employer GmbH</Nm></Pty></Dbtr>")
}

#[test]
fn the_entry_status_decides_the_booking_status() {
    let v08 = as_v08();
    for (xml, sts, status) in [
        (SINGLE_ACCOUNT_CAMT.to_owned(), "<Sts>BOOK</Sts>", BookingStatus::Booked),
        (SINGLE_ACCOUNT_CAMT.to_owned(), "<Sts>PDNG</Sts>", BookingStatus::Pending),
        (v08.clone(), "<Sts><Cd>BOOK</Cd></Sts>", BookingStatus::Booked),
        (v08.clone(), "<Sts>\n          <Cd>PDNG</Cd>\n        </Sts>", BookingStatus::Pending),
        (v08, "<Sts><Cd>FUTR</Cd></Sts>", BookingStatus::Future),
    ] {
        let xml = xml.replacen("<Sts>BOOK</Sts>", sts, 1);
        assert_eq!(salary(&camt(&xml)[0]).status, status, "{sts}");
    }
}

/// `SINGLE_ACCOUNT_CAMT` as a camt.052 account report.
fn as_report(xml: &str) -> String {
    xml.replace("camt.053.001.02", "camt.052.001.02")
        .replace("BkToCstmrStmt>", "BkToCstmrAcctRpt>")
        .replace("<Stmt>", "<Rpt>")
        .replace("</Stmt>", "</Rpt>")
}

#[test]
fn a_missing_status_is_booked_in_a_statement_and_information_in_a_report() {
    let xml = SINGLE_ACCOUNT_CAMT.replace("<Sts>BOOK</Sts>", "");
    assert!(transactions(&camt(&xml)[0]).iter().all(|t| t.status.is_booked()));
    let report = camt(&as_report(&xml)).remove(0);
    assert!(transactions(&report).is_empty(), "not known to be on the account");
    assert_eq!(report.data.skipped_entries, 0, "information is no booking the file failed to give");
    assert!(transactions(&camt(&as_report(SINGLE_ACCOUNT_CAMT))[0]).iter().all(|t| t.status.is_booked()));
}

#[test]
fn informational_entries_are_no_transactions() {
    let xml = as_v08().replacen("<Sts>BOOK</Sts>", "<Sts><Cd>INFO</Cd></Sts>", 1);
    let accounts = camt(&xml);
    let counterparties: Vec<_> = transactions(&accounts[0]).iter().map(|t| t.counterparty_name.as_deref()).collect();
    assert_eq!(counterparties, [Some("Landlord Properties")]);
}

#[test]
fn an_entry_without_booking_date_is_dated_by_its_value_date_or_skipped() {
    let xml = SINGLE_ACCOUNT_CAMT.replace("<BookgDt><Dt>2026-05-01</Dt></BookgDt>", "");
    let account = camt(&xml).remove(0);
    assert_eq!(salary(&account).booking_date, day(5, 1));
    assert_eq!(account.data.skipped_entries, 0);

    let xml = xml.replace("<ValDt><Dt>2026-05-01</Dt></ValDt>", "");
    let account = camt(&xml).remove(0);
    assert_eq!(transactions(&account).len(), 1);
    assert_eq!(account.data.skipped_entries, 1);
}

#[test]
fn impossible_dates_are_no_dates() {
    let xml =
        SINGLE_ACCOUNT_CAMT.replace("<BookgDt><Dt>2026-05-01</Dt></BookgDt>", "<BookgDt><Dt>2026-02-30</Dt></BookgDt>");
    let account = camt(&xml).remove(0);
    assert_eq!(salary(&account).booking_date, day(5, 1), "the value date stands in");
    for date_time in ["<DtTm>2026-05-01T10:00:00+02:00</DtTm>", "<DtTm>2026-05-01T23:30:00Z</DtTm>"] {
        let xml = SINGLE_ACCOUNT_CAMT
            .replace("<BookgDt><Dt>2026-05-01</Dt></BookgDt>", &format!("<BookgDt>{date_time}</BookgDt>"));
        assert_eq!(salary(&camt(&xml)[0]).booking_date, day(5, 1), "{date_time}");
    }
}

#[test]
fn credit_debit_indicators_other_than_crdt_and_dbit_skip_their_entry() {
    for indicator in ["DEBIT", ""] {
        let xml = SINGLE_ACCOUNT_CAMT.replacen(
            "<CdtDbtInd>DBIT</CdtDbtInd>",
            &format!("<CdtDbtInd>{indicator}</CdtDbtInd>"),
            1,
        );
        let account = camt(&xml).remove(0);
        assert_eq!(transactions(&account).len(), 1, "{indicator:?}");
        assert_eq!(account.data.skipped_entries, 1, "{indicator:?}");
    }
}

// -- Counterparties ------------------------------------------------------------

/// A returned direct debit: the money comes back (CRDT), and the bank
/// keeps the roles of the original debit, so the account holder is the
/// debtor.
fn returned_direct_debit(reversal: &str, own_account: &str) -> String {
    SINGLE_ACCOUNT_CAMT
        .replacen("<CdtDbtInd>DBIT</CdtDbtInd>", &format!("<CdtDbtInd>CRDT</CdtDbtInd>{reversal}"), 1)
        .replace("<Cdtr>\n", &format!("<Dbtr><Nm>Erika Mustermann</Nm></Dbtr>{own_account}<Cdtr>\n"))
}

#[test]
fn a_returned_payment_names_the_other_party_not_the_account_holder() {
    let own = format!("<DbtrAcct><Id><IBAN>{OWN_IBAN}</IBAN></Id></DbtrAcct>");
    for xml in [
        returned_direct_debit("<RvslInd>true</RvslInd>", &own),
        returned_direct_debit("", &own),
        returned_direct_debit("<RvslInd>true</RvslInd>", ""),
    ] {
        let account = camt(&xml).remove(0);
        let returned = transactions(&account).iter().find(|t| t.amount == eur(85_099)).expect("the return");
        assert_eq!(returned.counterparty_name.as_deref(), Some("Landlord Properties"));
        assert_eq!(returned.counterparty_iban.as_deref(), Some(LANDLORD_IBAN));
    }
}

#[test]
fn iso_8859_1_documents_are_decoded() {
    let xml = SINGLE_ACCOUNT_CAMT
        .replace(r#"encoding="UTF-8""#, r#"encoding="ISO-8859-1""#)
        .replace("Rent May 2026", "Miete Mai, Gebühr für Müller");
    let latin1: Vec<u8> = xml.chars().map(|c| u8::try_from(u32::from(c)).unwrap()).collect();
    assert!(std::str::from_utf8(&latin1).is_err(), "the document is not UTF-8");

    let account = read(Some(FileFormat::Camt), &latin1).accounts.remove(0);
    assert_eq!(rent(&account).purpose, "Miete Mai, Gebühr für Müller");
}

// -- Notifications (camt.054) ------------------------------------------------------

/// A collection file (DFÜ agreement appendix 3, 7.3): the itemisation of a
/// booked direct debit batch, without balances, in both versions.
#[test]
fn a_notification_itemises_its_batch_like_a_statement() {
    for name in ["notification-v08.camt.xml", "notification-v02.camt.xml"] {
        let file = read(None, fixture(name).as_bytes());
        assert_eq!(file.format, FileFormat::Camt, "{name}");
        let [account] = &file.accounts[..] else { panic!("{name}: {file:?}") };
        assert_eq!(account.account.iban.as_deref(), Some(OWN_IBAN), "{name}");
        assert_eq!((account.data.booked_balance, account.data.available_balance), (None, None), "{name}");
        let parts: Vec<_> = transactions(account)
            .iter()
            .map(|t| (t.counterparty_name.as_deref(), t.amount, t.mandate_reference.as_deref(), t.bank_ref.as_deref()))
            .collect();
        assert_eq!(
            parts,
            [
                (Some("Erika Mustermann"), eur(3_000), Some("MITGLIED-0001"), Some("BANKREF-0054#0")),
                (Some("Max Mustermann"), eur(4_500), Some("MITGLIED-0002"), Some("BANKREF-0054#1")),
            ],
            "{name}"
        );
        for part in transactions(account) {
            assert_eq!((part.status, part.booking_date), (BookingStatus::Booked, day(11, 19)), "{name}");
            assert_eq!(part.creditor_id.as_deref(), Some("DE98ZZZ09999999999"), "{name}");
            assert_eq!(part.batch_reference.as_deref(), Some("BEITRAG-2026-11"), "{name}");
            let codes = (part.transaction_code.as_deref(), part.primanota_number.as_deref());
            assert_eq!(codes, (Some("192"), Some("9248")), "{name}: the entry's code");
        }
    }
}

// -- MT940 and MT942 -------------------------------------------------------------

#[test]
fn an_mt940_file_names_its_account_by_bank_code_and_number() {
    let file = read(None, MT940.as_bytes());
    let [account] = file.accounts.as_slice() else { panic!("{file:?}") };
    assert_eq!(account.account.iban, None);
    assert_eq!(account.account.bank_code.as_deref(), Some("37040044"));
    assert_eq!(account.account.account_number.as_deref(), Some("0532013000"));
    assert_eq!(
        account.data.booked_balance.map(|balance| (balance.amount, balance.date)),
        Some((eur(8_750), Some(day(1, 2))))
    );
    assert_eq!(account.data.available_balance.map(|balance| balance.amount), Some(eur(8_000)));
    let [debit] = transactions(account) else { panic!() };
    assert_eq!((debit.amount, debit.booking_date, debit.status.is_booked()), (eur(-1_250), day(1, 2), true));
    assert_eq!(debit.counterparty_name.as_deref(), Some("Stadtwerke"));
    assert_eq!(debit.end_to_end_reference.as_deref(), Some("E2E-9"));
    assert_eq!(debit.bank_ref.as_deref(), Some("BANKREF-9"));
}

#[test]
fn an_mt942_files_entries_are_pending() {
    let mt942 = ":20:STARTDISPE\r\n:25:37040044/0532013000\r\n:28C:0/1\r\n:34F:EURD0,00\r\n:13D:2601021200+0100\r\n\
:61:2601020102D12,50NDDTNONREF\r\n:86:105?20Rechnung 10\r\n-";
    let file = read(None, mt942.as_bytes());
    assert_eq!(file.format, FileFormat::Mt942);
    let [pending] = transactions(&file.accounts[0]) else { panic!("{file:?}") };
    assert_eq!(pending.status, BookingStatus::Pending);
    assert_eq!(pending.amount, eur(-1_250));
}
