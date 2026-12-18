/* ofx.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! OFX files (Open Financial Exchange, also QFX): the bank and credit card
//! statements in them. Investment statements are left out.
//!
//! OFX 1.x is SGML, whose elements with a value have no end tag
//! (`<TRNAMT>-12.50`), OFX 2.x is XML. One tolerant reader serves both: an
//! element that got a value ends at the next tag, every other one at its
//! end tag (or at the end tag of an element it is in). Nesting is bounded
//! ([`MAX_DEPTH`]).
//!
//! A booking's `FITID` becomes its reference ([`RemoteTransaction::bank_ref`])
//! unless the file gives a placeholder (`0`) or the same one to two
//! bookings of a statement: then that statement's ids are not trusted at
//! all. Bookings in a foreign currency (`<CURRENCY>`) and corrections of
//! earlier ones (`<CORRECTACTION>`) are left out and counted
//! ([`AccountData::skipped_entries`]).

use kontofux_banking::types::{AccountData, AccountRef, Balance, ImportedAccount, ImportedFile};
use kontofux_banking::validate::{MAX_IMPORTED_STATEMENTS, MAX_ITEMS, MAX_LONG_TEXT, MAX_TRANSACTIONS_TOTAL};
use kontofux_banking::{BankError, BankErrorKind, FileFormat, ReadHints, RemoteTransaction};
use kontofux_model::import_profile::TextEncoding;
use kontofux_model::{sepa, BankExtras, BookingStatus, Currency, Date, Money};

use crate::{numbers, text};

/// The deepest nesting of elements read: OFX nests about ten deep.
pub const MAX_DEPTH: usize = 32;
/// Longest name, account number or id taken from an OFX file, in bytes.
const MAX_NAME_LEN: usize = 256;

/// Whether `data` starts like an OFX file: the OFX 1.x header, or an
/// `<OFX>` element or `<?OFX ?>` header near the start.
pub fn sniff(data: &[u8]) -> bool {
    let head = &data[..data.len().min(4096)];
    let head: Vec<u8> = head.iter().map(u8::to_ascii_uppercase).collect();
    let start = head.iter().position(|b| !b.is_ascii_whitespace() && !matches!(b, 0xEF | 0xBB | 0xBF)).unwrap_or(0);
    head[start..].starts_with(b"OFXHEADER:")
        || head.windows(5).any(|window| window == b"<OFX>")
        || head.windows(5).any(|window| window == b"<?OFX")
}

/// The encoding an OFX 1.x header names for a file that isn't UTF-8.
fn header_encoding(data: &[u8]) -> Option<TextEncoding> {
    let head = String::from_utf8_lossy(&data[..data.len().min(1024)]).to_ascii_uppercase();
    let charset = head.lines().find_map(|line| line.trim().strip_prefix("CHARSET:"))?.trim().to_owned();
    match charset.as_str() {
        "1252" | "ISO-8859-1" | "8859-1" | "LATIN1" => Some(TextEncoding::Windows1252),
        "ISO-8859-15" | "8859-15" => Some(TextEncoding::Iso8859_15),
        _ => None,
    }
}

/// Reads an OFX file.
pub fn read(data: &[u8], hints: &ReadHints) -> Result<ImportedFile, BankError> {
    let requested =
        hints.encoding.or_else(|| std::str::from_utf8(data).is_err().then(|| header_encoding(data)).flatten());
    let decoded = text::decode(data, requested);
    let mut reader = Reader::default();
    for token in Tokens::new(&decoded.text) {
        reader.token(token)?;
    }
    reader.finish()?;
    if reader.statements.is_empty() && reader.investments {
        return Err(BankError::unsupported("reading investment statements from OFX files"));
    }
    let accounts = reader.statements.into_iter().map(account).collect::<Result<Vec<_>, _>>()?;
    Ok(ImportedFile { format: FileFormat::Ofx, accounts })
}

/// A piece of an OFX file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Open(String),
    Close(String),
    Text(String),
}

/// The tokens of an OFX file's text: tags (names in upper case, attributes
/// dropped) and the text between them (trimmed, entities decoded);
/// comments, processing instructions and declarations are left out.
struct Tokens<'a> {
    rest: &'a str,
    /// The end tag of a self-closing tag just returned.
    pending_close: Option<String>,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        Self { rest: text, pending_close: None }
    }
}

impl Iterator for Tokens<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if let Some(name) = self.pending_close.take() {
            return Some(Token::Close(name));
        }
        loop {
            if self.rest.is_empty() {
                return None;
            }
            if !self.rest.starts_with('<') {
                let end = self.rest.find('<').unwrap_or(self.rest.len());
                let (raw, rest) = self.rest.split_at(end);
                self.rest = rest;
                let value = raw.trim();
                if value.is_empty() {
                    continue;
                }
                return Some(Token::Text(decode_entities(value)));
            }
            let (skip_to, skipped) = if self.rest.starts_with("<!--") {
                ("-->", 4)
            } else if self.rest.starts_with("<?") {
                ("?>", 2)
            } else if self.rest.starts_with("<!") {
                (">", 2)
            } else {
                ("", 0)
            };
            if skipped > 0 {
                self.rest = match self.rest[skipped..].find(skip_to) {
                    Some(at) => &self.rest[skipped + at + skip_to.len()..],
                    None => "",
                };
                continue;
            }
            let Some(end) = self.rest.find('>') else {
                // A tag cut off at the end of the file.
                self.rest = "";
                return None;
            };
            let tag = &self.rest[1..end];
            self.rest = &self.rest[end + 1..];
            let (closing, tag) = match tag.strip_prefix('/') {
                Some(tag) => (true, tag),
                None => (false, tag),
            };
            let self_closing = !closing && tag.ends_with('/');
            let name: String = tag
                .trim_end_matches('/')
                .split(|c: char| c.is_whitespace())
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            if name.is_empty() {
                continue;
            }
            if closing {
                return Some(Token::Close(name));
            }
            if self_closing {
                self.pending_close = Some(name.clone());
            }
            return Some(Token::Open(name));
        }
    }
}

/// The longest entity read, `&` and `;` included (`&#x10FFFF;`).
const MAX_ENTITY_LEN: usize = 10;

/// `text` with XML's and SGML's character entities decoded; an unknown or
/// broken one is kept as it is. Linear in the text: the end of an entity is
/// looked for only within [`MAX_ENTITY_LEN`] bytes.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let window = &rest.as_bytes()[..rest.len().min(MAX_ENTITY_LEN)];
        // `;` is ASCII, so slicing before it is at a character boundary.
        let entity = window.iter().position(|&b| b == b';').map(|end| &rest[1..end]);
        let decoded = entity.and_then(|name| match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => {
                let number = name.strip_prefix('#')?;
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (decoded, entity) {
            (Some(c), Some(name)) => {
                out.push(c);
                rest = &rest[name.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A booking's fields as in the file.
#[derive(Debug, Default)]
struct Entry {
    posted: Option<String>,
    available: Option<String>,
    amount: Option<String>,
    fitid: Option<String>,
    name: Option<String>,
    payee: Option<String>,
    extended_name: Option<String>,
    memo: Option<String>,
    counterparty_account: Option<String>,
    foreign: bool,
    correction: bool,
}

/// A statement's fields as in the file.
#[derive(Debug, Default)]
struct Statement {
    currency: Option<String>,
    bank_id: Option<String>,
    account_id: Option<String>,
    ledger: (Option<String>, Option<String>),
    available: (Option<String>, Option<String>),
    entries: Vec<Entry>,
}

/// Builds the statements from the tokens.
#[derive(Default)]
struct Reader {
    /// The open elements, and whether each got a value.
    stack: Vec<(String, bool)>,
    statement: Option<Statement>,
    entry: Option<Entry>,
    statements: Vec<Statement>,
    entries: usize,
    /// The file has an investment statement.
    investments: bool,
}

fn too_large(what: &str) -> BankError {
    BankError::new(BankErrorKind::InvalidRequest, format!("the OFX file has too many {what}"))
}

impl Reader {
    fn token(&mut self, token: Token) -> Result<(), BankError> {
        match token {
            Token::Open(name) => {
                // An element with a value ends at the next tag (SGML).
                if self.stack.last().is_some_and(|(_, valued)| *valued) {
                    self.pop()?;
                }
                if self.stack.len() >= MAX_DEPTH {
                    return Err(BankError::new(BankErrorKind::InvalidRequest, "the OFX file nests too deep"));
                }
                self.open(&name);
                self.stack.push((name, false));
            }
            Token::Close(name) => {
                if self.stack.iter().any(|(open, _)| *open == name) {
                    while let Some(open) = self.pop()? {
                        if open == name {
                            break;
                        }
                    }
                }
            }
            Token::Text(value) => {
                let depth = self.stack.len();
                if let Some((name, valued)) = self.stack.last_mut() {
                    if !*valued {
                        *valued = true;
                        let name = name.clone();
                        let parent = depth.checked_sub(2).map(|index| self.stack[index].0.clone());
                        self.value(&name, parent.as_deref().unwrap_or_default(), value);
                    }
                }
            }
        }
        Ok(())
    }

    fn open(&mut self, name: &str) {
        match name {
            "STMTRS" | "CCSTMTRS" => self.statement = Some(Statement::default()),
            "INVSTMTRS" => self.investments = true,
            "STMTTRN" if self.statement.is_some() => self.entry = Some(Entry::default()),
            "CURRENCY" => {
                if let Some(entry) = &mut self.entry {
                    entry.foreign = true;
                }
            }
            _ => {}
        }
    }

    fn pop(&mut self) -> Result<Option<String>, BankError> {
        let Some((name, _)) = self.stack.pop() else { return Ok(None) };
        match name.as_str() {
            "STMTTRN" => {
                if let (Some(entry), Some(statement)) = (self.entry.take(), &mut self.statement) {
                    self.entries += 1;
                    if statement.entries.len() >= MAX_ITEMS || self.entries > MAX_TRANSACTIONS_TOTAL {
                        return Err(too_large("bookings"));
                    }
                    statement.entries.push(entry);
                }
            }
            "STMTRS" | "CCSTMTRS" => {
                if let Some(statement) = self.statement.take() {
                    if self.statements.len() >= MAX_IMPORTED_STATEMENTS {
                        return Err(too_large("statements"));
                    }
                    self.statements.push(statement);
                }
            }
            _ => {}
        }
        Ok(Some(name))
    }

    /// The end of the file closes what is still open.
    fn finish(&mut self) -> Result<(), BankError> {
        while self.pop()?.is_some() {}
        Ok(())
    }

    fn value(&mut self, name: &str, parent: &str, value: String) {
        if let Some(entry) = &mut self.entry {
            let field = match (parent, name) {
                ("STMTTRN", "DTPOSTED") => &mut entry.posted,
                ("STMTTRN", "DTAVAIL") => &mut entry.available,
                ("STMTTRN", "TRNAMT") => &mut entry.amount,
                ("STMTTRN", "FITID") => &mut entry.fitid,
                ("STMTTRN", "NAME") => &mut entry.name,
                ("STMTTRN", "EXTDNAME") => &mut entry.extended_name,
                ("STMTTRN", "MEMO") => &mut entry.memo,
                ("PAYEE", "NAME") => &mut entry.payee,
                ("BANKACCTTO" | "CCACCTTO", "ACCTID") => &mut entry.counterparty_account,
                ("STMTTRN", "CORRECTACTION") => {
                    entry.correction = true;
                    return;
                }
                _ => return,
            };
            *field = Some(value);
            return;
        }
        let Some(statement) = &mut self.statement else { return };
        let field = match (parent, name) {
            ("STMTRS" | "CCSTMTRS", "CURDEF") => &mut statement.currency,
            ("BANKACCTFROM", "BANKID") => &mut statement.bank_id,
            ("BANKACCTFROM" | "CCACCTFROM", "ACCTID") => &mut statement.account_id,
            ("LEDGERBAL", "BALAMT") => &mut statement.ledger.0,
            ("LEDGERBAL", "DTASOF") => &mut statement.ledger.1,
            ("AVAILBAL", "BALAMT") => &mut statement.available.0,
            ("AVAILBAL", "DTASOF") => &mut statement.available.1,
            _ => return,
        };
        *field = Some(value);
    }
}

/// An OFX date-time (`YYYYMMDD[HHMMSS[.XXX]][[±h:TZ]]`): its date.
fn date(text: &str) -> Option<Date> {
    let digits = text.trim().get(..8)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Date::new(digits[..4].parse().ok()?, digits[4..6].parse().ok()?, digits[6..8].parse().ok()?)
}

/// An OFX amount: a sign, digits and `.` (or, in some files, `,`) decimals.
fn amount(text: &str, currency: Currency) -> Option<Money> {
    let decimal = if text.contains(',') && !text.contains('.') { ',' } else { '.' };
    numbers::amount(text, decimal, currency)
}

fn balance(fields: (Option<String>, Option<String>), currency: Currency) -> Option<Balance> {
    let amount = amount(fields.0.as_deref()?, currency)?;
    Some(Balance { amount, date: fields.1.as_deref().and_then(date) })
}

/// A placeholder instead of an id: empty, or only zeros and dashes.
fn is_placeholder(fitid: &str) -> bool {
    fitid.chars().all(|c| matches!(c, '0' | '-' | ' '))
}

fn account(statement: Statement) -> Result<ImportedAccount, BankError> {
    let currency = statement
        .currency
        .as_deref()
        .and_then(|code| Currency::new(&code.trim().to_ascii_uppercase()).ok())
        .ok_or_else(|| BankError::new(BankErrorKind::InvalidRequest, "an OFX statement names no valid currency"))?;
    let account_id = statement.account_id.as_deref().map(sepa::normalize_iban).filter(|id| !id.is_empty());
    let iban = account_id.as_deref().and_then(|id| sepa::validate_any_iban(id).ok());
    let account = AccountRef {
        backend_ref: None,
        account_number: if iban.is_some() { None } else { account_id.and_then(|id| text::opt_line(&id, MAX_NAME_LEN)) },
        bank_code: statement.bank_id.as_deref().and_then(|id| text::opt_line(id, MAX_NAME_LEN)),
        iban,
        sub_account_id: None,
    };
    let fitids: Vec<&str> =
        statement.entries.iter().filter_map(|entry| entry.fitid.as_deref()).filter(|id| !is_placeholder(id)).collect();
    let mut unique = fitids.clone();
    unique.sort_unstable();
    unique.dedup();
    let trust_ids = unique.len() == fitids.len();

    let mut skipped = 0u32;
    let mut transactions = Vec::with_capacity(statement.entries.len());
    for entry in statement.entries {
        match transaction(entry, currency, trust_ids) {
            Some(transaction) => transactions.push(transaction),
            None => skipped = skipped.saturating_add(1),
        }
    }
    Ok(ImportedAccount {
        account,
        bic: None,
        currency: Some(currency),
        owner: None,
        data: AccountData {
            booked_balance: balance(statement.ledger, currency),
            available_balance: balance(statement.available, currency),
            transactions: Some(transactions),
            skipped_entries: skipped,
            ..AccountData::default()
        },
    })
}

fn transaction(entry: Entry, currency: Currency, trust_ids: bool) -> Option<RemoteTransaction> {
    if entry.foreign || entry.correction {
        return None;
    }
    let booking_date = date(entry.posted.as_deref()?)?;
    let amount = amount(entry.amount.as_deref()?, currency)?;
    let name = entry.name.or(entry.payee).or(entry.extended_name);
    let counterparty_iban =
        entry.counterparty_account.as_deref().and_then(|id| sepa::validate_any_iban(&sepa::normalize_iban(id)).ok());
    let bank_ref =
        entry.fitid.filter(|id| trust_ids && !is_placeholder(id)).and_then(|id| text::opt_line(&id, MAX_NAME_LEN));
    Some(RemoteTransaction {
        booking_date,
        value_date: entry.available.as_deref().and_then(date),
        amount,
        status: BookingStatus::Booked,
        counterparty_name: name.and_then(|name| text::opt_line(&name, MAX_NAME_LEN)),
        counterparty_iban,
        counterparty_bic: None,
        purpose: entry.memo.map(|memo| text::line(&memo, MAX_LONG_TEXT)).unwrap_or_default(),
        end_to_end_reference: None,
        customer_reference: None,
        mandate_reference: None,
        creditor_id: None,
        purpose_code: None,
        transaction_code: None,
        booking_key: None,
        booking_text: None,
        text_key_extension: None,
        primanota_number: None,
        batch_reference: None,
        return_reason: None,
        bank_ref,
        external_id: None,
        extras: BankExtras::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::Validate;

    pub(crate) const SGML: &str = "OFXHEADER:100\r\nDATA:OFXSGML\r\nVERSION:102\r\nSECURITY:NONE\r\nENCODING:USASCII\r\n\
CHARSET:1252\r\nCOMPRESSION:NONE\r\nOLDFILEUID:NONE\r\nNEWFILEUID:NONE\r\n\r\n\
<OFX><SIGNONMSGSRSV1><SONRS><STATUS><CODE>0<SEVERITY>INFO</STATUS><DTSERVER>20261218120000<LANGUAGE>DEU</SONRS></SIGNONMSGSRSV1>\
<BANKMSGSRSV1><STMTTRNRS><TRNUID>1<STATUS><CODE>0<SEVERITY>INFO</STATUS>\
<STMTRS><CURDEF>EUR<BANKACCTFROM><BANKID>12030000<ACCTID>DE02120300000000202051<ACCTTYPE>CHECKING</BANKACCTFROM>\
<BANKTRANLIST><DTSTART>20261201<DTEND>20261218\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20261203120000[+1:CET]<DTAVAIL>20261204<TRNAMT>-54.10<FITID>2026120301\
<NAME>B&auml;ckerei &amp; Caf&#233;<MEMO>Kartenzahlung</STMTTRN>\
<STMTTRN><TRNTYPE>CREDIT<DTPOSTED>20261215<TRNAMT>2000.00<FITID>2026121501<PAYEE><NAME>Erika Mustermann</PAYEE>\
<BANKACCTTO><BANKID>12030000<ACCTID>DE02 1203 0000 0000 2020 51<ACCTTYPE>CHECKING</BANKACCTTO><MEMO>Miete</STMTTRN>\
</BANKTRANLIST><LEDGERBAL><BALAMT>1945.90<DTASOF>20261218</LEDGERBAL><AVAILBAL><BALAMT>1900.00<DTASOF>20261218</AVAILBAL>\
</STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";

    pub(crate) const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="no"?>
<?OFX OFXHEADER="200" VERSION="220" SECURITY="NONE" OLDFILEUID="NONE" NEWFILEUID="NONE"?>
<!-- A comment <with> tags -->
<OFX>
  <CREDITCARDMSGSRSV1>
    <CCSTMTTRNRS>
      <TRNUID>1</TRNUID>
      <CCSTMTRS>
        <CURDEF>USD</CURDEF>
        <CCACCTFROM><ACCTID>4111111111111111</ACCTID></CCACCTFROM>
        <BANKTRANLIST>
          <STMTTRN>
            <TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20261205</DTPOSTED><TRNAMT>-12.34</TRNAMT>
            <FITID>A1</FITID><NAME>Coffee &lt;&gt; Co</NAME>
          </STMTTRN>
          <STMTTRN>
            <TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20261206</DTPOSTED><TRNAMT>-5.00</TRNAMT>
            <FITID>A2</FITID><NAME>Tea</NAME>
            <CURRENCY><CURRATE>1.1</CURRATE><CURSYM>EUR</CURSYM></CURRENCY>
          </STMTTRN>
          <STMTTRN>
            <TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20261207</DTPOSTED><TRNAMT>-1.00</TRNAMT>
            <FITID>A3</FITID><CORRECTFITID>A1</CORRECTFITID><CORRECTACTION>DELETE</CORRECTACTION>
          </STMTTRN>
        </BANKTRANLIST>
        <LEDGERBAL><BALAMT>-100.00</BALAMT><DTASOF>20261218</DTASOF></LEDGERBAL>
      </CCSTMTRS>
    </CCSTMTTRNRS>
  </CREDITCARDMSGSRSV1>
</OFX>"#;

    fn entries(file: &ImportedFile) -> &[RemoteTransaction] {
        file.accounts[0].data.transactions.as_deref().unwrap()
    }

    fn day(day: u32) -> Date {
        Date::new(2026, 12, day).unwrap()
    }

    #[test]
    fn an_ofx_1_bank_statement_is_read() {
        let file = read(SGML.as_bytes(), &ReadHints::default()).unwrap();
        assert_eq!((file.format, file.accounts.len()), (FileFormat::Ofx, 1));
        let account = &file.accounts[0];
        assert_eq!(account.account.iban.as_deref(), Some("DE02120300000000202051"));
        assert_eq!(account.account.bank_code.as_deref(), Some("12030000"));
        assert_eq!(account.currency, Some(Currency::EUR));
        assert_eq!(
            account.data.booked_balance,
            Some(Balance { amount: Money::from_minor(194_590, Currency::EUR), date: Some(day(18)) })
        );
        assert_eq!(account.data.available_balance.unwrap().amount.minor(), 190_000);
        let [bakery, rent] = entries(&file) else { panic!("{:?}", entries(&file)) };
        assert_eq!((bakery.booking_date, bakery.value_date), (day(3), Some(day(4))));
        assert_eq!(bakery.amount.minor(), -5_410);
        assert_eq!(bakery.bank_ref.as_deref(), Some("2026120301"));
        // `&auml;` is no XML entity and stays.
        assert_eq!(bakery.counterparty_name.as_deref(), Some("B&auml;ckerei & Café"));
        assert_eq!(bakery.purpose, "Kartenzahlung");
        assert_eq!(rent.counterparty_name.as_deref(), Some("Erika Mustermann"));
        assert_eq!(rent.counterparty_iban.as_deref(), Some("DE02120300000000202051"));
        assert_eq!(rent.amount.minor(), 200_000);
        assert_eq!(file.validate(), Ok(()));
    }

    #[test]
    fn an_ofx_2_card_statement_is_read() {
        let file = read(XML.as_bytes(), &ReadHints::default()).unwrap();
        let account = &file.accounts[0];
        assert_eq!(account.account.iban, None);
        assert_eq!(account.account.account_number.as_deref(), Some("4111111111111111"));
        assert_eq!(account.currency.unwrap().as_str(), "USD");
        assert_eq!(account.data.booked_balance.unwrap().amount.minor(), -10_000);
        // The one in another currency and the correction are left out.
        let [coffee] = entries(&file) else { panic!() };
        assert_eq!((coffee.booking_date, coffee.amount.minor()), (day(5), -1_234));
        assert_eq!(coffee.counterparty_name.as_deref(), Some("Coffee <> Co"));
        assert_eq!(account.data.skipped_entries, 2);
    }

    #[test]
    fn reused_and_placeholder_ids_are_not_trusted() {
        let reused = SGML.replace("<FITID>2026121501", "<FITID>2026120301");
        let file = read(reused.as_bytes(), &ReadHints::default()).unwrap();
        assert!(entries(&file).iter().all(|entry| entry.bank_ref.is_none()));
        let placeholder = SGML.replace("<FITID>2026121501", "<FITID>0");
        let file = read(placeholder.as_bytes(), &ReadHints::default()).unwrap();
        let refs: Vec<_> = entries(&file).iter().map(|entry| entry.bank_ref.as_deref()).collect();
        assert_eq!(refs, [Some("2026120301"), None]);
    }

    #[test]
    fn a_windows_1252_file_is_read_by_its_header() {
        let mut data = SGML.replace("Kartenzahlung", "Geb\u{fc}hr").into_bytes();
        let at = data.windows(2).position(|w| w == "ü".as_bytes()).unwrap();
        data.splice(at..at + 2, [0xFC]);
        let file = read(&data, &ReadHints::default()).unwrap();
        assert_eq!(entries(&file)[0].purpose, "Gebühr");
    }

    #[test]
    fn bad_values_skip_their_booking_only() {
        let bad = SGML.replace("<TRNAMT>-54.10", "<TRNAMT>-54.105").replace("<DTPOSTED>20261215", "<DTPOSTED>2026");
        let file = read(bad.as_bytes(), &ReadHints::default()).unwrap();
        assert!(entries(&file).is_empty());
        assert_eq!(file.accounts[0].data.skipped_entries, 2);
        let comma = SGML.replace("<TRNAMT>-54.10", "<TRNAMT>-54,10");
        assert_eq!(entries(&read(comma.as_bytes(), &ReadHints::default()).unwrap())[0].amount.minor(), -5_410);
    }

    #[test]
    fn a_statement_without_a_currency_is_refused() {
        let bad = SGML.replace("<CURDEF>EUR", "<CURDEF>Euro");
        assert_eq!(read(bad.as_bytes(), &ReadHints::default()).unwrap_err().kind, BankErrorKind::InvalidRequest);
    }

    #[test]
    fn investments_are_not_read() {
        let invest = "<OFX><INVSTMTMSGSRSV1><INVSTMTTRNRS><INVSTMTRS><CURDEF>EUR</INVSTMTRS></INVSTMTTRNRS></INVSTMTMSGSRSV1></OFX>";
        assert_eq!(read(invest.as_bytes(), &ReadHints::default()).unwrap_err().kind, BankErrorKind::Unsupported);
        // Nothing at all is an empty file.
        assert!(read(b"<OFX></OFX>", &ReadHints::default()).unwrap().accounts.is_empty());
    }

    #[test]
    fn nesting_is_bounded() {
        let deep = format!("<OFX>{}", "<A>".repeat(MAX_DEPTH));
        assert_eq!(read(deep.as_bytes(), &ReadHints::default()).unwrap_err().kind, BankErrorKind::InvalidRequest);
        // Elements with values don't nest.
        let flat = format!("<OFX>{}", "<A>1".repeat(MAX_DEPTH * 4));
        assert!(read(flat.as_bytes(), &ReadHints::default()).is_ok());
    }

    #[test]
    fn missing_end_tags_and_cut_files_are_tolerated() {
        let cut = &SGML[..SGML.find("</BANKTRANLIST>").unwrap()];
        let file = read(cut.as_bytes(), &ReadHints::default()).unwrap();
        assert_eq!(entries(&file).len(), 2);
        let cut_tag = format!("{}<STMTTRN", &SGML[..SGML.find("</BANKTRANLIST>").unwrap()]);
        assert!(read(cut_tag.as_bytes(), &ReadHints::default()).is_ok());
    }

    #[test]
    fn tokens_and_entities() {
        let tokens: Vec<Token> =
            Tokens::new("<a x=\"1\">t &amp;&#x41;&#66;&bogus;&#xZZ; &</a><br/><?pi?><!x>").collect();
        assert_eq!(
            tokens,
            [
                Token::Open("A".into()),
                Token::Text("t &AB&bogus;&#xZZ; &".into()),
                Token::Close("A".into()),
                Token::Open("BR".into()),
                Token::Close("BR".into()),
            ]
        );
        assert_eq!(decode_entities("&#1114112;&#0;"), "&#1114112;\u{0}");
        assert_eq!(decode_entities("&#x10FFFF;&#x110000;"), "\u{10FFFF}&#x110000;");
        assert_eq!(decode_entities("&ä;&"), "&ä;&");
    }

    /// Regression: the end of an entity was looked for in the whole rest of
    /// the text, at every `&`: quadratic in a long value of them.
    #[test]
    fn entities_are_decoded_in_linear_time() {
        let many = "&".repeat(4 << 20);
        let started = std::time::Instant::now();
        assert_eq!(decode_entities(&many).len(), many.len());
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    }

    #[test]
    fn ofx_is_recognised_by_its_header() {
        assert!(sniff(SGML.as_bytes()));
        assert!(sniff(XML.as_bytes()));
        assert!(sniff(b"\xEF\xBB\xBF  ofxheader:100"));
        assert!(!sniff(b"<?xml version=\"1.0\"?><Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:camt.053.001.08\"/>"));
        assert!(!sniff(b"Datum;Betrag"));
    }
}
