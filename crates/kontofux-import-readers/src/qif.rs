/* qif.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! QIF (Quicken Interchange Format) files: the bank, cash and credit card
//! lists in them, one statement each (named by a preceding `!Account`
//! block, if any). Investment lists, categories, classes and memorised
//! transactions are left out.
//!
//! QIF names no currency, no account number and no id of a booking: the
//! amounts are in the currency the app says ([`ReadHints::currency`],
//! else euros), the user picks the account, and duplicates are found by
//! the bookings' content. Its dates don't say whether the day or the month
//! comes first: a day above 12 in either place tells (one file, one
//! order), dots mean the day comes first, and otherwise the user says
//! ([`RequestProblem::AmbiguousDateOrder`]). Its amounts don't say which
//! decimal mark they use either: amounts with one or two decimals show it.

use kontofux_banking::types::{AccountData, AccountRef, ImportedAccount, ImportedFile};
use kontofux_banking::validate::{MAX_IMPORTED_STATEMENTS, MAX_ITEMS, MAX_LONG_TEXT, MAX_TRANSACTIONS_TOTAL};
use kontofux_banking::{BankError, BankErrorKind, DateOrder, FileFormat, ReadHints, RemoteTransaction, RequestProblem};
use kontofux_model::{BankExtras, BookingStatus, Currency, Date};

use crate::{numbers, text};

/// Longest name (payee, account) taken from a QIF file, in bytes.
const MAX_NAME_LEN: usize = 256;

/// Whether `text` starts like a QIF file: a `!Type:`, `!Account` or
/// `!Option:` header first.
pub fn sniff(text: &str) -> bool {
    let first = text.trim_start_matches('\u{feff}').trim_start();
    let head: String = first.chars().take(9).collect::<String>().to_ascii_lowercase();
    head.starts_with("!type:") || head.starts_with("!account") || head.starts_with("!option:")
}

/// A list of bookings, as in the file.
#[derive(Default)]
struct List {
    account: Option<String>,
    records: Vec<Record>,
    skipped: u32,
}

/// One booking's fields, as in the file.
#[derive(Default)]
struct Record {
    date: Option<String>,
    amount: Option<String>,
    payee: Option<String>,
    memo: Option<String>,
}

impl Record {
    fn is_empty(&self) -> bool {
        self.date.is_none() && self.amount.is_none() && self.payee.is_none() && self.memo.is_none()
    }
}

/// What the lines being read belong to.
enum Section {
    /// Nothing yet, or a header this reader leaves out.
    Skipped,
    /// An `!Account` block, naming the lists after it.
    Account,
    /// A list of bookings: the last of the lists.
    List,
}

fn too_large(what: &str) -> BankError {
    BankError::new(BankErrorKind::InvalidRequest, format!("the QIF file has too many {what}"))
}

/// Reads a QIF file's text.
pub fn read(text: &str, hints: &ReadHints) -> Result<ImportedFile, BankError> {
    let lists = parse(text)?;
    let dates = lists.iter().flat_map(|list| &list.records).filter_map(|record| record.date.as_deref());
    let order = date_order(dates, hints.date_order)?;
    let amounts = lists.iter().flat_map(|list| &list.records).filter_map(|record| record.amount.as_deref());
    let decimal = decimal_mark(amounts)?;
    let currency = hints.currency.unwrap_or(Currency::EUR);
    let accounts = lists
        .into_iter()
        .filter(|list| !list.records.is_empty() || list.skipped > 0)
        .map(|list| account(list, order, decimal, currency))
        .collect();
    Ok(ImportedFile { format: FileFormat::Qif, accounts })
}

fn parse(text: &str) -> Result<Vec<List>, BankError> {
    let mut lists: Vec<List> = Vec::new();
    let mut section = Section::Skipped;
    let mut account_name: Option<String> = None;
    let mut record = Record::default();
    let mut total = 0usize;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        let Some(code) = line.chars().next() else { continue };
        let value = &line[code.len_utf8()..];
        if code == '!' {
            let header = value.trim().to_ascii_lowercase();
            section = match header.strip_prefix("type:").map(str::trim) {
                Some("bank" | "cash" | "ccard" | "oth a" | "oth l") => {
                    if lists.len() >= MAX_IMPORTED_STATEMENTS {
                        return Err(too_large("lists"));
                    }
                    lists.push(List { account: account_name.take(), ..List::default() });
                    record = Record::default();
                    Section::List
                }
                // Investments, categories, classes, memorised bookings: the
                // account named before is theirs.
                Some(_) => {
                    account_name = None;
                    Section::Skipped
                }
                None if header == "account" => Section::Account,
                // !Option:AutoSwitch and !Clear:AutoSwitch only frame the
                // account list.
                None => Section::Skipped,
            };
            continue;
        }
        match section {
            Section::Skipped => {}
            Section::Account => match code {
                'N' => account_name = text::opt_line(value, MAX_NAME_LEN),
                '^' => section = Section::Skipped,
                _ => {}
            },
            Section::List => {
                // The list is the last one pushed when the section began.
                let Some(list) = lists.last_mut() else { continue };
                match code {
                    'D' => record.date = Some(value.trim().to_owned()),
                    'T' => record.amount = Some(value.trim().to_owned()),
                    'U' if record.amount.is_none() => record.amount = Some(value.trim().to_owned()),
                    'P' => record.payee = text::opt_line(value, MAX_NAME_LEN),
                    'M' => record.memo = text::opt_line(value, MAX_LONG_TEXT),
                    '^' => {
                        let done = std::mem::take(&mut record);
                        if done.date.is_some() && done.amount.is_some() {
                            total += 1;
                            if total > MAX_TRANSACTIONS_TOTAL || list.records.len() >= MAX_ITEMS {
                                return Err(too_large("bookings"));
                            }
                            list.records.push(done);
                        } else if !done.is_empty() {
                            list.skipped = list.skipped.saturating_add(1);
                        }
                    }
                    // Number, category, cleared mark, address, splits.
                    _ => {}
                }
            }
        }
    }
    Ok(lists)
}

/// A QIF date split up: the first two numbers, the year (four digits), and
/// whether the year comes first (`2026-12-31`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DateParts {
    first: u32,
    second: u32,
    year: i32,
    year_first: bool,
}

/// `12/31/2026`, `31.12.2026`, `12/31'26`, ` 1/ 5' 6`, `12/31/26`,
/// `2026-12-31`. Two-digit years after an apostrophe are 2000 and later,
/// others from 1970 to 2069.
fn date_parts(text: &str) -> Option<DateParts> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let apostrophe = compact.contains('\'');
    let parts: Vec<&str> = compact.split(['/', '.', '-', '\'']).collect();
    let [a, b, c] = parts.as_slice() else { return None };
    let number = |part: &str| -> Option<u32> {
        (!part.is_empty() && part.len() <= 4 && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok())?
    };
    let (first, second, year_text, year_first) = if a.len() == 4 { (*b, *c, *a, true) } else { (*a, *b, *c, false) };
    let (first, second) = (number(first)?, number(second)?);
    if first == 0 || second == 0 || first > 31 || second > 31 {
        return None;
    }
    let year = number(year_text)? as i32;
    let year = match year_text.len() {
        4 => year,
        1 | 2 if apostrophe => 2000 + year,
        1 | 2 if year < 70 => 2000 + year,
        1 | 2 => 1900 + year,
        _ => return None,
    };
    Some(DateParts { first, second, year, year_first })
}

impl DateParts {
    fn date(self, order: DateOrder) -> Option<Date> {
        let (month, day) = match (self.year_first, order) {
            (true, _) | (false, DateOrder::MonthDay) => (self.first, self.second),
            (false, DateOrder::DayMonth) => (self.second, self.first),
        };
        Date::new(self.year, month, day)
    }
}

/// The order of day and month in the file's dates (see the module's
/// documentation).
fn date_order<'a>(dates: impl Iterator<Item = &'a str>, asked: Option<DateOrder>) -> Result<DateOrder, BankError> {
    if let Some(order) = asked {
        return Ok(order);
    }
    let (mut day_first, mut month_first, mut dotted, mut undotted) = (false, false, false, false);
    for text in dates {
        let Some(parts) = date_parts(text) else { continue };
        if parts.year_first {
            continue;
        }
        if text.contains('.') {
            dotted = true;
        } else {
            undotted = true;
        }
        day_first |= parts.first > 12;
        month_first |= parts.second > 12;
    }
    match (day_first, month_first) {
        (true, true) => Err(BankError::new(BankErrorKind::InvalidRequest, "the QIF file's dates mix their orders")),
        (true, false) => Ok(DateOrder::DayMonth),
        (false, true) => Ok(DateOrder::MonthDay),
        (false, false) if dotted && !undotted => Ok(DateOrder::DayMonth),
        // Only dates with the year first, or none: the order doesn't
        // matter.
        (false, false) if !dotted && !undotted => Ok(DateOrder::DayMonth),
        (false, false) => Err(BankError::invalid_request(
            RequestProblem::AmbiguousDateOrder,
            "the QIF file's dates could have the day or the month first",
        )),
    }
}

/// The decimal mark of the file's amounts: the one they show, `.` if none
/// shows one (Quicken's own).
fn decimal_mark<'a>(amounts: impl Iterator<Item = &'a str>) -> Result<char, BankError> {
    let (mut comma, mut point) = (false, false);
    for text in amounts {
        match numbers::decimal_mark(text) {
            Some(',') => comma = true,
            Some(_) => point = true,
            None => {}
        }
    }
    match (comma, point) {
        (true, true) => Err(BankError::new(BankErrorKind::InvalidRequest, "the QIF file's amounts mix decimal marks")),
        (true, false) => Ok(','),
        _ => Ok('.'),
    }
}

fn account(list: List, order: DateOrder, decimal: char, currency: Currency) -> ImportedAccount {
    let mut skipped = list.skipped;
    let transactions: Vec<RemoteTransaction> = list
        .records
        .into_iter()
        .filter_map(|record| {
            let transaction = transaction(record, order, decimal, currency);
            if transaction.is_none() {
                skipped = skipped.saturating_add(1);
            }
            transaction
        })
        .collect();
    ImportedAccount {
        account: AccountRef::default(),
        bic: None,
        // The file names none.
        currency: None,
        // The account's name in the file, as a suggestion for a new account.
        owner: list.account,
        data: AccountData { transactions: Some(transactions), skipped_entries: skipped, ..AccountData::default() },
    }
}

fn transaction(record: Record, order: DateOrder, decimal: char, currency: Currency) -> Option<RemoteTransaction> {
    let booking_date = date_parts(record.date.as_deref()?)?.date(order)?;
    let amount = numbers::amount(record.amount.as_deref()?, decimal, currency)?;
    Some(RemoteTransaction {
        booking_date,
        value_date: None,
        amount,
        status: BookingStatus::Booked,
        counterparty_name: record.payee,
        counterparty_iban: None,
        counterparty_bic: None,
        purpose: record.memo.unwrap_or_default(),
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
        bank_ref: None,
        external_id: None,
        extras: BankExtras::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::Validate;

    const US: &str = "!Type:Bank\n\
D12/03/2026\nT-1,234.56\nPMusterstrom GmbH\nMAbschlag Dezember\nN1001\nLUtilities\nC*\n^\n\
D12/15'26\nU2,000.00\nT2,000.00\nPErika Mustermann\n^\n";

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn entries(file: &ImportedFile, account: usize) -> &[RemoteTransaction] {
        file.accounts[account].data.transactions.as_deref().unwrap()
    }

    #[test]
    fn a_bank_list_is_read() {
        let file = read(US, &ReadHints::default()).unwrap();
        assert_eq!(file.format, FileFormat::Qif);
        assert_eq!(file.accounts.len(), 1);
        let account = &file.accounts[0];
        assert_eq!((account.currency, account.owner.as_deref()), (None, None));
        let [rent, salary] = entries(&file, 0) else { panic!() };
        assert_eq!(rent.booking_date, date(2026, 12, 3));
        assert_eq!(rent.amount.minor(), -123_456);
        assert_eq!(rent.amount.currency(), Currency::EUR);
        assert_eq!(rent.counterparty_name.as_deref(), Some("Musterstrom GmbH"));
        assert_eq!(rent.purpose, "Abschlag Dezember");
        assert_eq!(rent.status, BookingStatus::Booked);
        assert_eq!(rent.bank_ref, None, "QIF has no ids");
        assert_eq!((salary.booking_date, salary.amount.minor()), (date(2026, 12, 15), 200_000));
        assert_eq!(file.validate(), Ok(()));
    }

    #[test]
    fn german_dates_and_amounts_are_read() {
        let text = "!Type:CCard\nD03.12.2026\nT-54,10\nPBäckerei\n^\nD04.12.2026\nT1.000,00\n^\n";
        let file = read(text, &ReadHints::default()).unwrap();
        let entries = entries(&file, 0);
        assert_eq!((entries[0].booking_date, entries[0].amount.minor()), (date(2026, 12, 3), -5_410));
        assert_eq!(entries[1].amount.minor(), 100_000);
    }

    #[test]
    fn the_date_order_is_found_or_asked_for() {
        let ambiguous = "!Type:Bank\nD03/04/2026\nT1.00\n^\n";
        let error = read(ambiguous, &ReadHints::default()).unwrap_err();
        assert_eq!(error.problem, Some(RequestProblem::AmbiguousDateOrder));
        for (order, expected) in [(DateOrder::DayMonth, date(2026, 4, 3)), (DateOrder::MonthDay, date(2026, 3, 4))] {
            let hints = ReadHints { date_order: Some(order), ..ReadHints::default() };
            assert_eq!(entries(&read(ambiguous, &hints).unwrap(), 0)[0].booking_date, expected);
        }
        // One date with a day above 12 tells for the whole file.
        let told = "!Type:Bank\nD03/04/2026\nT1.00\n^\nD25/04/2026\nT1.00\n^\n";
        assert_eq!(entries(&read(told, &ReadHints::default()).unwrap(), 0)[0].booking_date, date(2026, 4, 3));
        let mixed = "!Type:Bank\nD25/04/2026\nT1.00\n^\nD04/25/2026\nT1.00\n^\n";
        assert_eq!(read(mixed, &ReadHints::default()).unwrap_err().kind, BankErrorKind::InvalidRequest);
        let iso = "!Type:Bank\nD2026-04-03\nT1.00\n^\n";
        assert_eq!(entries(&read(iso, &ReadHints::default()).unwrap(), 0)[0].booking_date, date(2026, 4, 3));
    }

    #[test]
    fn quicken_years_are_read() {
        let parts = |text| date_parts(text).map(|p| p.date(DateOrder::MonthDay).unwrap());
        assert_eq!(parts(" 1/ 5' 6"), Some(date(2006, 1, 5)));
        assert_eq!(parts("1/5/99"), Some(date(1999, 1, 5)));
        assert_eq!(parts("1/5/26"), Some(date(2026, 1, 5)));
        for bad in ["", "12/2026", "1/2/3/4", "00/01/2026", "13/13/2026", "1/1/123", "a/b/c"] {
            assert!(date_parts(bad).is_none_or(|p| p.date(DateOrder::MonthDay).is_none()), "{bad}");
        }
    }

    #[test]
    fn accounts_name_their_lists_and_other_lists_are_left_out() {
        let text = "!Option:AutoSwitch\n!Account\nNGirokonto\nTBank\n^\n!Account\nNKreditkarte\nTCCard\n^\n!Clear:AutoSwitch\n\
!Account\nNGirokonto\n^\n!Type:Bank\nD12/13/2026\nT-1.00\n^\n\
!Type:Cat\nNGroceries\nE\n^\n\
!Account\nNDepot\n^\n!Type:Invst\nD12/03/2026\nNBuy\nT100.00\n^\n\
!Account\nNKreditkarte\n^\n!Type:CCard\nD12/14/2026\nT-2.00\n^\n\
!Account\nNDepot 2\n^\n!Type:Invst\n^\n!Type:Cash\nD12/15/2026\nT-3.00\n^\n";
        let file = read(text, &ReadHints::default()).unwrap();
        let owners: Vec<_> = file.accounts.iter().map(|account| account.owner.as_deref()).collect();
        assert_eq!(owners, [Some("Girokonto"), Some("Kreditkarte"), None]);
        assert_eq!(entries(&file, 1)[0].amount.minor(), -200);
    }

    #[test]
    fn unreadable_bookings_are_counted_not_guessed() {
        let text =
            "!Type:Bank\nD12/03/2026\nT1.005\n^\nPNo date\nT1.00\n^\nD02/30/2026\nT1.00\n^\nD12/04/2026\nT2.00\n^\n";
        let file = read(text, &ReadHints::default()).unwrap();
        assert_eq!(entries(&file, 0).len(), 1);
        assert_eq!(file.accounts[0].data.skipped_entries, 3);
    }

    #[test]
    fn mixed_decimal_marks_are_refused() {
        let text = "!Type:Bank\nD12/03/2026\nT1,50\n^\nD12/04/2026\nT2.50\n^\n";
        assert_eq!(read(text, &ReadHints::default()).unwrap_err().kind, BankErrorKind::InvalidRequest);
    }

    #[test]
    fn the_currency_asked_for_is_used() {
        let hints = ReadHints { currency: Some(Currency::new("USD").unwrap()), ..ReadHints::default() };
        let file = read(US, &hints).unwrap();
        assert_eq!(entries(&file, 0)[0].amount.currency().as_str(), "USD");
    }

    #[test]
    fn texts_are_plain_and_bounded() {
        let long = "x".repeat(1000);
        let text = format!("!Type:Bank\nD12/23/2026\nT1.00\nPName\u{202E}\u{7}\nM{long}\n^\n");
        let file = read(&text, &ReadHints::default()).unwrap();
        let entry = &entries(&file, 0)[0];
        assert_eq!(entry.counterparty_name.as_deref(), Some("Name\u{fffd}"));
        assert_eq!(entry.purpose, long);
        assert_eq!(file.validate(), Ok(()));
    }

    #[test]
    fn qif_is_recognised_by_its_first_header() {
        assert!(sniff("!Type:Bank\nD1/1/26"));
        assert!(sniff("\u{feff}  !type:ccard"));
        assert!(sniff("!Account\nN"));
        assert!(sniff("!Option:AutoSwitch"));
        assert!(!sniff("Datum;Betrag"));
        assert!(!sniff("!Typo"));
    }
}
