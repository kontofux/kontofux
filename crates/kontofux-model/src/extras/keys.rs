/* extras/keys.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The keys of [`BankExtras`](super::BankExtras).
//!
//! A key's number, shape and meaning never change, and a number is never
//! used again, also not that of a key that went out of use: databases hold
//! them (see the documentation of [`super`]). A test pins the table. The
//! numbers of codes a key lists are part of its meaning.
//!
//! The same datum has one key wherever it occurs, in a set or in a record.
//! What an object has a field for (a transaction's counterparty, its
//! purpose) has a key only for records, which have no fields.
//!
//! Numbers below 128 take one byte less in the file: 127 is the last one
//! left, for what many transactions or positions may have.

use super::check::{KeySpec, Scope, MAX_NOTE, MAX_STATUTORY_TEXT, MAX_TEXT};
use super::{ExactAmount, Flag, Key, Moment, Record, Shape};
use crate::{Currency, Date, Decimal};

macro_rules! shape_type {
    (Flag) => {
        Flag
    };
    (Number) => {
        i64
    };
    (Text) => {
        str
    };
    (Date) => {
        Date
    };
    (Moment) => {
        Moment
    };
    (Decimal) => {
        Decimal
    };
    (Currency) => {
        Currency
    };
    (Amount) => {
        ExactAmount
    };
    (Records) => {
        [Record]
    };
}

macro_rules! longest_text {
    (Text $max:ident) => {
        $max
    };
    ($shape:ident $($arg:ident)?) => {
        MAX_TEXT
    };
}

macro_rules! record_scope {
    (Records $scope:ident) => {
        Some(Scope::$scope)
    };
    ($shape:ident $($arg:ident)?) => {
        None
    };
}

/// `NAME = number: Shape in [where the helper may send it];`, for a text
/// with another limit than [`MAX_TEXT`] `Text(limit)`, for a list
/// `Records(what its records are)`.
macro_rules! keys {
    ($($(#[$doc:meta])* $name:ident = $number:literal: $shape:ident $(($arg:ident))? in [$($scope:ident),*];)*) => {
        $($(#[$doc])* pub const $name: Key<shape_type!($shape)> = Key::new($number);)*

        /// Every key, by number.
        pub const ALL: &[KeySpec] = &[$(KeySpec {
            name: stringify!($name),
            number: $number,
            shape: Shape::$shape,
            max_text: longest_text!($shape $($arg)?),
            records: record_scope!($shape $($arg)?),
            scopes: 0 $(| Scope::$scope.bit())*,
        }),*];
    };
}

/// What [`ALL`] says about the key `number`.
pub fn spec(number: u16) -> Option<&'static KeySpec> {
    ALL.binary_search_by_key(&number, |spec| spec.number).ok().map(|index| &ALL[index])
}

/// Keys that describe one thing together, so that values of two sources are
/// never mixed ([`BankExtras::fill_from`](super::BankExtras::fill_from)).
pub const TOGETHER: &[&[u16]] = &[
    &[PARTS.number(), PARTS_LEFT_OUT.number(), NESTED.number()],
    &[ACCOUNT_NUMBER.number(), BANK_CODE.number()],
    &[INTEREST_TOTAL.number(), INTEREST.number(), INTEREST_RATES.number()],
    &[REMITTANCES.number(), REFERRED_DOCUMENTS.number(), REFERRED_AMOUNTS.number()],
    &[INFORMATION_ENTRIES.number(), UNUSABLE_ENTRIES.number(), UNCOUNTED_MOVEMENTS.number(), NESTED.number()],
    &[UNREADABLE.number(), UNREADABLE_ENTRIES.number()],
    &[BALANCES.number(), CREDIT_LINES.number()],
    &[ENTRY_TOTALS.number(), NET_TOTAL.number()],
    &[ACCRUED_INTEREST.number(), ACCRUED_DAYS.number()],
    ABOUT_PRICE,
    &[STRIKE_PRICE.number(), STRIKE_CURRENCY.number()],
    &[ORDER_PAYEE_NAME.number(), ORDER_PAYEE_IBAN.number(), ORDER_PAYEE_BIC.number()],
];

/// What describes the price of a security, for the values of one source.
pub const ABOUT_PRICE: &[u16] = &[
    PRICE.number(),
    PRICE_PERCENT.number(),
    PRICE_KIND.number(),
    PRICE_SOURCE.number(),
    PRICE_MARKET.number(),
    PRICE_QUOTED_AT.number(),
];

keys! {
    // Payments: a transaction, a part of a batch, an entry of a statement.

    /// ISO 20022 bank transaction code: domain, family and sub-family
    /// joined by `/` (`PMNT/RCDT/ESCT`).
    ISO_CODE = 1: Text in [Transaction, BatchPart, Entry];
    /// The amount in the currency of the order, without a sign, where it
    /// differs from the amount booked.
    ORIGINAL_AMOUNT = 2: Amount in [Transaction, BatchPart, Entry];
    /// The fees deducted, without a sign, if not zero.
    CHARGES = 3: Amount in [Transaction, BatchPart, Entry];
    /// The amount before the bank's own fees, without a sign, where it
    /// differs from the amount booked and from [`ORIGINAL_AMOUNT`].
    SETTLEMENT_AMOUNT = 4: Amount in [Transaction, BatchPart, Entry];
    /// The amount of the only payment the bank itemises of a booking, with
    /// its sign, where it differs from the amount booked.
    ITEM_AMOUNT = 5: Amount in [Transaction, Entry];
    /// It reverses an earlier booking ("Storno").
    REVERSAL = 6: Flag in [Transaction, Entry, UncountedMovement];
    /// The ultimate payer or payee ("abweichender Auftraggeber" or
    /// "Empfänger") on the side of the counterparty.
    ULTIMATE_PARTY = 7: Text in [Transaction, BatchPart, Entry];
    /// An account number that is no IBAN: the counterparty's, or that of
    /// the account of a statement.
    ACCOUNT_NUMBER = 8: Text in [Transaction, BatchPart, Entry, Statement];
    /// The national bank code of [`ACCOUNT_NUMBER`].
    BANK_CODE = 9: Text in [Transaction, BatchPart, Entry, Statement];
    /// The structured creditor reference (`RF…`).
    CREDITOR_REFERENCE = 10: Text in [Transaction, BatchPart, Entry, Remittance];
    /// The instruction identification.
    INSTRUCTION_ID = 11: Text in [Transaction, BatchPart, Entry];
    /// The payment information identification of the payment, where the
    /// transaction's batch reference is another one.
    PAYMENT_INFORMATION_ID = 12: Text in [Transaction, BatchPart, Entry];
    /// The bank's reference of the payment itself, where the transaction's
    /// bank reference is another one.
    BANK_REFERENCE = 13: Text in [Transaction, BatchPart, Entry];
    /// The bank's reference of the whole booking, where the transaction is
    /// a part of it with a reference of its own.
    BOOKING_REFERENCE = 14: Text in [Transaction, Entry];
    /// The entry's other reference (`NtryRef`), beside the bank's.
    ENTRY_REFERENCE = 15: Text in [Transaction, Entry];
    /// The bank's own transaction code as it sent it, where the
    /// transaction's codes don't give it back.
    PROPRIETARY_CODE = 16: Text in [Transaction, BatchPart, Entry];
    /// [`ISO_CODE`] of the whole booking, where the payment has another.
    BOOKING_ISO_CODE = 17: Text in [Transaction, Entry];
    /// The bank's own transaction code of the whole booking, where the
    /// payment has another.
    BOOKING_PROPRIETARY_CODE = 18: Text in [Transaction, Entry];
    /// The identification of the message a batch was submitted in.
    BATCH_MESSAGE_ID = 19: Text in [Transaction, Entry];
    /// How many payments the batch has that the booking is, or that the
    /// transaction is a part of; only for more than one.
    BATCH_COUNT = 20: Number in [Transaction, Entry];
    /// The total of that batch, with its sign, where it differs from the
    /// transaction's amount.
    BATCH_TOTAL = 21: Amount in [Transaction, Entry];
    /// The payments of a batch that is one transaction because their
    /// amounts aren't known or don't add up.
    PARTS = 22: Records(BatchPart) in [Transaction];
    /// How many payments of the batch [`PARTS`] leaves out.
    PARTS_LEFT_OUT = 23: Number in [Transaction];
    /// The counterparty's IBAN, learned from another source than the one
    /// the transaction came from. Never read to recognise a transaction.
    /// Added by the app only.
    LEARNED_IBAN = 24: Text in [];
    /// The payee of the order the transaction was matched with, kept when
    /// the order is gone. Added by the app only.
    ORDER_PAYEE_NAME = 25: Text in [];
    /// Like [`ORDER_PAYEE_NAME`].
    ORDER_PAYEE_IBAN = 26: Text in [];
    /// Like [`ORDER_PAYEE_NAME`].
    ORDER_PAYEE_BIC = 27: Text in [];
    /// When the payment was made, e.g. the card used, where that isn't just
    /// the day of the booking.
    PAID_AT = 28: Moment in [Transaction, BatchPart, Entry];
    /// When the payer's bank took the order on (of an instant transfer).
    ACCEPTED_AT = 29: Moment in [Transaction, BatchPart, Entry];

    // Records that are payments: what a transaction has fields for.

    /// A name: of the counterparty, the holder of a statement's account, the
    /// security, or the people a document is for (one per line).
    NAME = 30: Text in [
        BatchPart, Entry, Statement, Document, UncountedPosition, SecurityBalance, UncountedMovement
    ];
    /// The IBAN of the same.
    IBAN = 31: Text in [BatchPart, Entry, Statement, Document];
    /// The BIC of the bank of the same.
    BIC = 32: Text in [BatchPart, Entry, Statement, Document];
    /// An amount with its sign: of a payment, a booking, a balance or an
    /// interest, or the value of a position. Without one where the record
    /// says the side itself or the amount has none.
    AMOUNT = 33: Amount in [
        BatchPart, Entry, Balance, AmountInCurrency, UncountedPosition, NamedAmount, Charge, Interest, ReferredAmount,
        CreditLine, AccountLimit
    ];
    /// The purpose, its pieces joined by line breaks.
    PURPOSE = 34: Text(MAX_NOTE) in [BatchPart, Entry];
    END_TO_END_REFERENCE = 35: Text in [BatchPart, Entry];
    MANDATE_REFERENCE = 36: Text in [BatchPart, Entry];
    CREDITOR_ID = 37: Text in [BatchPart, Entry];
    CUSTOMER_REFERENCE = 38: Text in [BatchPart, Entry];
    PURPOSE_CODE = 39: Text in [BatchPart, Entry];
    RETURN_REASON = 40: Text in [BatchPart, Entry];
    /// The German transaction code ("Geschäftsvorfallcode").
    TRANSACTION_CODE = 41: Text in [BatchPart, Entry];
    /// The SWIFT booking key.
    BOOKING_KEY = 42: Text in [BatchPart, Entry];
    TEXT_KEY_EXTENSION = 43: Text in [BatchPart, Entry];
    PRIMANOTA_NUMBER = 44: Text in [BatchPart, Entry];
    BOOKING_TEXT = 45: Text in [BatchPart, Entry];
    /// How far the bank is with an entry: 1 booked, 2 pending, 3 future,
    /// 4 for information only.
    ENTRY_STATUS = 46: Number in [Entry];
    BOOKING_DATE = 47: Date in [Entry];
    VALUE_DATE = 48: Date in [Entry];
    /// Entries with the same number belong together: the first one is a
    /// booking, the others are its payments.
    ENTRY_NUMBER = 49: Number in [Entry];

    // Further values of payments (more of them from 170 on).

    /// The rules the payment was made under, as a code: `INST` an instant
    /// transfer, `CORE` or `B2B` a direct debit.
    LOCAL_INSTRUMENT = 50: Text in [Transaction, BatchPart, Entry];
    /// The reference the first bank gave the payment (`TxId`).
    TRANSACTION_ID = 51: Text in [Transaction, BatchPart, Entry];
    /// The identification of the message the payment was submitted in, where
    /// that isn't [`BATCH_MESSAGE_ID`].
    MESSAGE_ID = 52: Text in [Transaction, BatchPart, Entry];
    /// What the bank says about a return in its own words.
    RETURN_TEXT = 53: Text(MAX_NOTE) in [Transaction, BatchPart, Entry];
    /// The ultimate payer or payee on the side of the account.
    OWN_ULTIMATE_PARTY = 54: Text in [Transaction, BatchPart, Entry];

    // Statements.

    /// The bank's identification of the statement.
    STATEMENT_ID = 55: Text in [Statement];
    /// The number of the statement (and its page) as the bank counts them.
    STATEMENT_NUMBER = 56: Text in [Statement, Holdings];
    BALANCES = 57: Records(Balance) in [Statement];
    /// What a balance says: 1 opening, 2 closing, 3 opening of a page,
    /// 4 closing of a page, 5 interim, 6 available, 7 available at a future
    /// day, 8 expected, 9 another.
    BALANCE_KIND = 58: Number in [Balance];
    /// The day a balance is of, a credit line or a document.
    DAY = 59: Date in [Balance, CreditLine, ReferredDocument];
    /// The currency of a statement's account.
    CURRENCY = 60: Currency in [Statement];
    /// What the bank says in its own words, lines joined by line breaks; of
    /// a [`REMITTANCES`] record what the payer says, of a movement only where
    /// its note is another text.
    NOTES = 61: Text(MAX_NOTE) in [
        Transaction, BatchPart, Entry, Remittance, Statement, SubBalance, UncountedMovement, Movement
    ];
    /// Entries for information only.
    INFORMATION_ENTRIES = 62: Records(Entry) in [Statement];
    /// Bookings that are no transactions: no date, or an amount that isn't
    /// a whole number of the currency's minor unit.
    UNUSABLE_ENTRIES = 63: Records(Entry) in [Statement];
    /// How many records the lists of the same set leave out (without
    /// [`PARTS`], which has [`PARTS_LEFT_OUT`]).
    RECORDS_LEFT_OUT = 64: Number in [Transaction, Statement, Holdings, Position];
    /// How many entries (positions, movements) couldn't be read at all.
    UNREADABLE = 65: Number in [Statement, Holdings];
    /// The start of the period a statement covers, or a payment or an
    /// interest is for.
    PERIOD_START = 66: Moment in [Transaction, BatchPart, Entry, Interest, Statement];
    /// The end of that period.
    PERIOD_END = 67: Moment in [Transaction, BatchPart, Entry, Interest, Statement];
    /// When the bank made the statement.
    PREPARED_AT = 68: Moment in [Statement, Holdings];
    /// How much of each security there was when the statement's period
    /// started and ended.
    SECURITY_BALANCES = 69: Records(SecurityBalance) in [Statement];
    /// Movements of securities that are no entries of the depot.
    UNCOUNTED_MOVEMENTS = 70: Records(UncountedMovement) in [Statement];

    // Further values of payments.

    /// The name on the side of the account, where it is the only one the
    /// bank gives or another than the holder's.
    OWN_NAME = 71: Text in [Transaction, BatchPart, Entry];
    /// The unique end-to-end transaction reference, a UUID.
    UETR = 72: Text in [Transaction, BatchPart, Entry];
    /// The day the banks settled the payment between them, where it isn't
    /// the booking or value date.
    INTERBANK_DATE = 73: Date in [Transaction, BatchPart, Entry];
    /// The name of the counterparty's bank, or of the bank of a statement's
    /// account.
    BANK_NAME = 74: Text in [Transaction, BatchPart, Entry, Statement];

    // Accounts: what comes with the balance.

    /// The day and time of the booked balance the other values came with.
    BALANCE_AT = 75: Moment in [Account];
    /// The balance of the pending transactions. Some banks send the
    /// account's balance including them instead: never add it to another.
    PENDING_BALANCE = 76: Amount in [Account];
    PENDING_AT = 77: Moment in [Account];
    CREDIT_LINE = 78: Amount in [Account];
    /// The amount already used ("bereits verfügter Betrag").
    USED_AMOUNT = 79: Amount in [Account];
    /// The overdraft beyond what is available ("Überziehung").
    OVERDRAFT = 80: Amount in [Account];
    /// When the booked balance was booked, or the booking; of a booking
    /// only with a time.
    BOOKED_AT = 81: Moment in [Transaction, Entry, Account];
    /// When a credit card account is charged.
    DUE_DATE = 82: Date in [Account];
    /// The amount that can be seized from the turn of the month.
    SEIZABLE_AMOUNT = 83: Amount in [Account];
    /// The bank's name for the kind of account.
    PRODUCT_NAME = 84: Text in [Account];

    // Further values of payments.

    /// The counterparty's postal address, or that of the holder of a
    /// statement's account, lines joined by line breaks.
    ADDRESS = 85: Text in [Transaction, BatchPart, Entry, Statement];
    /// Who had the payment made, where that is neither side.
    INITIATING_PARTY = 86: Text in [Transaction, BatchPart, Entry];
    EXCHANGE_RATES = 87: Records(ExchangeRate) in [Transaction];
    /// The fees one by one, where they say more than [`CHARGES`].
    CHARGE_RECORDS = 88: Records(Charge) in [Transaction];
    /// The number of the card, masked: at most the first six and the last
    /// four digits.
    CARD_NUMBER = 89: Text in [Transaction, BatchPart, Entry];

    // Positions and movements of securities.

    /// The position's values in other currencies than the depot's, and any
    /// that isn't a whole number of its currency's minor unit.
    MARKET_VALUES = 90: Records(AmountInCurrency) in [Position];
    /// The exchange rate between [`EXCHANGE_FROM`] and [`EXCHANGE_TO`] as
    /// the bank writes it.
    EXCHANGE_RATE = 91: Decimal in [Position, ExchangeRate, UncountedPosition];
    EXCHANGE_FROM = 92: Currency in [Position, ExchangeRate, UncountedPosition];
    EXCHANGE_TO = 93: Currency in [Position, ExchangeRate, UncountedPosition];
    /// The accrued interest ("Stückzinsen"), per currency.
    ACCRUED_INTEREST = 94: Records(AmountInCurrency) in [Position, Movement];
    /// The days of [`ACCRUED_INTEREST`].
    ACCRUED_DAYS = 95: Number in [Position, Movement, UncountedPosition, UncountedMovement];
    /// What the price is: 1 of the market, 2 indicative, 3 another. A price
    /// without it is of the market.
    PRICE_KIND = 96: Number in [Position, Movement, UncountedPosition, UncountedMovement, SecurityBalance];
    /// Where the price is from: 1 a local market, 2 a theoretical value, 3 a
    /// vendor, 4 another.
    PRICE_SOURCE = 97: Number in [Position, Movement, UncountedPosition, UncountedMovement, SecurityBalance];
    /// The market or vendor of the price.
    PRICE_MARKET = 98: Text in [Position, Movement, UncountedPosition, UncountedMovement, SecurityBalance];
    /// When the price was quoted; of a position only with a time.
    PRICE_QUOTED_AT = 99: Moment in [Position, Movement, UncountedPosition, UncountedMovement, SecurityBalance];
    /// The parts of a position, unless it is all plainly available.
    SUB_BALANCES = 100: Records(SubBalance) in [Position];
    /// What part of a position it is: 1 blocked, 2 borrowed, 3 collateral
    /// received, 4 collateral given, 5 on loan, 6 nominee, 7 pending
    /// corporate action, 8 pending delivery, 9 pending receipt, 10 out for
    /// registration, 11 restricted, 12 off exchange, 13 available in total,
    /// 14 in transfer, 15 another.
    SUB_BALANCE_KIND = 101: Number in [SubBalance];
    /// The bank says this part can be disposed of.
    AVAILABLE = 102: Flag in [SubBalance];
    /// A quantity in pieces.
    UNITS = 103: Decimal in [SubBalance, UncountedPosition, SecurityBalance, UncountedMovement];
    /// A quantity as a nominal amount.
    FACE_AMOUNT = 104: Amount in [SubBalance, UncountedPosition, SecurityBalance, UncountedMovement];
    /// A nominal amount whose currency isn't known.
    FACE_VALUE = 105: Decimal in [SubBalance, UncountedPosition, SecurityBalance, UncountedMovement];
    /// The country the securities are kept in.
    COUNTRY = 106: Text in [SubBalance];
    /// The bank's key for the kind of custody ("Depotschlüssel").
    DEPOT_KEY = 107: Text in [SubBalance];
    /// How they are kept: 1 collective, 2 individual, 3 collective at the
    /// bank, 4 as a claim ("Wertpapierrechnung"), 5 otherwise.
    CUSTODY = 108: Number in [SubBalance];
    /// The place they are kept at.
    LOCATION = 109: Text in [SubBalance];
    BLOCKED_UNTIL = 110: Date in [SubBalance];
    /// Positions the holdings don't count: not above zero (a pending
    /// delivery, a short position) or not representable.
    UNCOUNTED_POSITIONS = 111: Records(UncountedPosition) in [Holdings];
    ISIN = 112: Text in [UncountedPosition, SecurityBalance, UncountedMovement];
    WKN = 113: Text in [UncountedPosition, SecurityBalance, UncountedMovement];
    /// A price per unit; of an entry only where it has no field for it (it is
    /// no purchase or sale).
    PRICE = 114: Amount in [UncountedPosition, SecurityBalance, UncountedMovement, Movement];
    /// A price in percent of the nominal amount; of an entry like
    /// [`PRICE`].
    PRICE_PERCENT = 115: Decimal in [UncountedPosition, SecurityBalance, UncountedMovement, Movement];
    /// 1 the first of the period, 2 the first of a page, 3 the last of the
    /// period, 4 the last of a page.
    SECURITY_BALANCE_TIMING = 116: Number in [SecurityBalance];
    /// Which way securities moved: 1 received, 2 delivered.
    DIRECTION = 117: Number in [UncountedMovement];
    /// Why they moved: 1 a trade or transfer, 2 a corporate action,
    /// 3 collateral, 4 lending, 5 another reason.
    MOVEMENT_KIND = 118: Number in [Movement, UncountedMovement];
    /// The cash that moved, as the bank signs it; of an entry only where it
    /// has no field for it (another currency than the depot's, or no purchase
    /// or sale).
    SETTLEMENT = 119: Amount in [Movement, UncountedMovement];
    /// The trade date and its time; of an entry only with a time. Of a
    /// payment the trade it pays.
    TRADED_AT = 120: Moment in [Movement, UncountedMovement, Transaction, BatchPart, Entry];
    /// The settlement date and its time; of an entry only with a time, or if
    /// it is before the trade date. Of a
    /// payment the one agreed for the trade it pays.
    SETTLED_AT = 121: Moment in [Movement, UncountedMovement, Transaction, BatchPart, Entry];

    // Further values of payments.

    CARD_BRAND = 122: Text in [Transaction, BatchPart, Entry];
    /// The name of the terminal the card was used at.
    TERMINAL_NAME = 123: Text in [Transaction, BatchPart, Entry];
    TERMINAL_ID = 124: Text in [Transaction, BatchPart, Entry];
    /// The amount in the currency of the account before the bank's fees,
    /// without a sign, where no other amount says it.
    COUNTER_VALUE = 125: Amount in [Transaction, BatchPart, Entry];
    /// The fees for the whole booking, without a sign, where the payment
    /// has its own ([`CHARGES`]) or is one of several.
    BOOKING_CHARGES = 126: Amount in [Transaction, Entry];

    // Securities.

    /// What the bank holds the security in ("Depotwährung"): a currency
    /// code, `STK` for pieces, `KON` for contracts.
    DEPOT_CURRENCY = 130: Text in [Security, UncountedPosition];
    ISSUER_COUNTRY = 131: Text in [Security, UncountedPosition];
    /// The bank's code for the issuer's industry.
    INDUSTRY = 132: Text in [Security, UncountedPosition];
    MATURITY = 133: Date in [Security, UncountedPosition];
    /// In percent per year.
    INTEREST_RATE = 134: Decimal in [Security, InterestRate, UncountedPosition];
    /// 1 a call, 2 a put, 3 a future.
    CONTRACT_KIND = 135: Number in [Security, UncountedPosition];
    /// The month a contract expires (`2027-03`).
    CONTRACT_EXPIRY = 136: Text in [Security, UncountedPosition];
    CONTRACT_VERSION = 137: Number in [Security, UncountedPosition];
    CONTRACT_SIZE = 138: Number in [Security, UncountedPosition];
    CONTRACT_SYMBOL = 139: Text in [Security, UncountedPosition];
    UNDERLYING_ISIN = 140: Text in [Security, UncountedPosition];
    UNDERLYING_WKN = 141: Text in [Security, UncountedPosition];
    STRIKE_PRICE = 142: Decimal in [Security, UncountedPosition];
    STRIKE_CURRENCY = 143: Currency in [Security, UncountedPosition];

    // Electronic statement documents.

    CREATED_ON = 150: Date in [Document];
    DOCUMENT_ID = 151: Text in [Document];
    /// The bank's name for the file: never used as a path.
    FILE_NAME = 152: Text in [Document];
    /// What the bank has to say about the closing of the account
    /// ("Informationen zum Rechnungsabschluss"): starts objection periods.
    CLOSING_INFORMATION = 153: Text(MAX_STATUTORY_TEXT) in [Document];
    /// The bank's information on its terms.
    TERMS = 154: Text(MAX_STATUTORY_TEXT) in [Document];
    ADVERTISEMENT = 155: Text(MAX_STATUTORY_TEXT) in [Document];

    // Payment orders.

    /// The bank's identification of the order.
    ORDER_ID = 160: Text in [Order];
    /// The bank's processing reference of the order.
    PROCESSING_REFERENCE = 161: Text in [Order];
    /// Where the payment stood when the bank last said, in the numbers of
    /// FinTS ("Status SEPA-Auftrag"): 1 scheduled, 2 rejected by the first
    /// collecting agent, 3 in process, 4 processed on the payee's side,
    /// 5 return initiated, 6 failed, 7 executed, 8 rejected by the payer's
    /// bank, 9 rejected by the payee's bank; 0 another.
    PAYMENT_STATUS = 162: Number in [Order];
    /// What the bank said about the result of the payee check.
    PAYEE_CHECK_TEXT = 163: Text in [Order];
    /// The bank answered the payee check, but Kontofux could read no result:
    /// neither a match nor a problem the bank found.
    PAYEE_CHECK_UNREADABLE = 164: Flag in [Order];

    // Further values of payments, rare ones.

    /// The amount the bank had announced, without a sign, where it isn't
    /// the one booked.
    ANNOUNCED_AMOUNT = 170: Amount in [Transaction, BatchPart, Entry];
    /// Amounts the bank names itself.
    NAMED_AMOUNTS = 171: Records(NamedAmount) in [Transaction];
    /// The interest in the amount, with the tax on it, without a sign.
    INTEREST_TOTAL = 172: Amount in [Transaction, BatchPart, Entry];
    /// The interest in the amount, one by one; of a statement the interest
    /// conditions of the account.
    INTEREST = 173: Records(Interest) in [Transaction, Statement];
    /// The rates of [`INTEREST`].
    INTEREST_RATES = 174: Records(InterestRate) in [Transaction, Statement];
    /// The number of an [`INTEREST`] record, from 1, and in a rate that of
    /// the one it belongs to.
    INTEREST_NUMBER = 175: Number in [Interest, InterestRate];
    /// Which of several cards with the same number.
    CARD_SEQUENCE_NUMBER = 176: Text in [Transaction, BatchPart, Entry];
    /// The terminal's reference of the card payment.
    CARD_REFERENCE = 177: Text in [Transaction, BatchPart, Entry];
    /// Who returned the payment.
    RETURN_ORIGINATOR = 178: Text in [Transaction, BatchPart, Entry];
    /// The bank's transaction code of the payment that was returned.
    ORIGINAL_CODE = 179: Text in [Transaction, BatchPart, Entry];
    CHEQUE_NUMBER = 180: Text in [Transaction, BatchPart, Entry];
    /// The reference of the clearing system.
    CLEARING_REFERENCE = 181: Text in [Transaction, BatchPart, Entry];
    /// What identifies the payer ("Originators Identification Code").
    ORIGINATOR_ID = 182: Text in [Transaction, BatchPart, Entry];
    /// References under names of the bank's own.
    OTHER_REFERENCES = 183: Records(OtherReference) in [Transaction];
    /// The purpose in words instead of as a code ([`PURPOSE_CODE`]).
    PURPOSE_TEXT = 184: Text in [Transaction, BatchPart, Entry];
    /// What the payment settles, where the payer says it in fields: one
    /// record per block, unless all it says is [`CREDITOR_REFERENCE`].
    REMITTANCES = 185: Records(Remittance) in [Transaction];
    /// The documents (invoices) of [`REMITTANCES`].
    REFERRED_DOCUMENTS = 186: Records(ReferredDocument) in [Transaction];
    /// The amounts of those documents.
    REFERRED_AMOUNTS = 187: Records(ReferredAmount) in [Transaction];
    /// The number of a [`REMITTANCES`] record, from 1, and in a document or
    /// an amount that of the one it belongs to.
    REMITTANCE_NUMBER = 188: Number in [Remittance, ReferredDocument, ReferredAmount];
    /// Parts of the booking's text that couldn't be read or say something
    /// else than what was used, as the bank wrote them.
    OTHER_FIELDS = 189: Records(OtherField) in [Transaction];
    /// Like [`ADDRESS`], of the counterparty's bank, or of the bank of a
    /// statement's account.
    BANK_ADDRESS = 190: Text in [Transaction, BatchPart, Entry, Statement];
    /// The fees of [`BOOKING_CHARGES`] one by one.
    BOOKING_CHARGE_RECORDS = 191: Records(Charge) in [Transaction];
    /// The identification of the message that itemises the booking.
    DETAILS_MESSAGE_ID = 192: Text in [Transaction, Entry];

    /// The lists of the records of another list: of the [`PARTS`] of a
    /// transaction, of a statement's [`INFORMATION_ENTRIES`] and
    /// [`UNUSABLE_ENTRIES`], of a depot statement's [`UNCOUNTED_MOVEMENTS`], or
    /// of holdings' [`UNCOUNTED_POSITIONS`]. Each is a record of the list [`LIST`] names,
    /// with the record it belongs to ([`OWNER_NUMBER`]).
    NESTED = 193: Records(Nested) in [Transaction, Statement, Holdings];
    /// The number of the key whose records a [`NESTED`] one is like.
    LIST = 194: Number in [Nested];
    /// The position of the record a [`NESTED`] one belongs to, from 1. The
    /// entries of a statement are counted on from [`INFORMATION_ENTRIES`]
    /// to [`UNUSABLE_ENTRIES`].
    OWNER_NUMBER = 195: Number in [Nested];

    // What the records of those lists have.

    /// The bank's name for an amount, a reference, a field, a fee or a kind of
    /// credit line, or a rate that is no number.
    LABEL = 196: Text in [NamedAmount, Charge, InterestRate, OtherReference, OtherField, CreditLine];
    REFERENCE = 197: Text in [OtherReference];
    /// What the bank sent, as it sent it.
    CONTENT = 198: Text(MAX_STATUTORY_TEXT) in [OtherField, UnreadableEntry];
    /// 1 a credit, 2 a debit; of an interest rate what balances it is for, of
    /// totals which entries.
    SIDE = 199: Number in [Charge, InterestRate, ReferredAmount, EntryTotals];
    /// 1 the fee is in the amount booked, 2 it is only announced.
    INCLUDED = 200: Number in [Charge];
    /// What kind it is: an ISO code or the bank's own term.
    KIND_CODE = 201: Text in [Charge, Interest, ReferredDocument, UncountedPosition];
    /// The fee in percent.
    CHARGE_RATE = 202: Decimal in [Charge];
    /// Who bears the fee: 1 the payee, 2 the payer, 3 both, 4 as the rules of
    /// the payment say, 5 another.
    BEARER = 203: Number in [Charge];
    /// The bank that takes the fee.
    AGENT = 204: Text in [Charge];
    TAX_KIND = 205: Text in [Charge, Interest];
    /// In percent.
    TAX_RATE = 206: Decimal in [Charge, Interest];
    TAX_AMOUNT = 207: Amount in [Charge, Interest];
    /// The amount a rate was given with: 1 that of the order, 2 the settled
    /// one, 3 the countervalue, 4 the announced one, 5 one the bank names
    /// itself, 6 another.
    RATED_AMOUNT = 208: Number in [ExchangeRate];
    /// The currency one unit of which has the rate (EUR for "1 EUR =
    /// 1.0850 USD"); missing where the bank doesn't say.
    UNIT_CURRENCY = 209: Currency in [ExchangeRate];
    /// The reference of the foreign exchange contract.
    CONTRACT_ID = 210: Text in [ExchangeRate];
    /// When the rate was quoted.
    QUOTED_AT = 211: Moment in [ExchangeRate];
    REASON = 212: Text in [Interest, ReferredAmount];
    /// The lowest balance an interest rate is for, without a sign.
    FROM_BALANCE = 213: Amount in [InterestRate];
    /// The highest balance an interest rate is for, without a sign.
    TO_BALANCE = 214: Amount in [InterestRate];
    /// The kind of the [`CREDITOR_REFERENCE`] of the record.
    REFERENCE_TYPE = 215: Text in [Remittance];
    /// Who issued the invoice.
    INVOICER = 216: Text in [Remittance];
    /// Who the invoice is for.
    INVOICEE = 217: Text in [Remittance];
    DOCUMENT_NUMBER = 218: Text in [ReferredDocument];
    /// 1 what the documents demand, 2 a discount, 3 a credit note, 4 the tax
    /// in it, 5 an adjustment, 6 what is paid, 7 another.
    REFERRED_AMOUNT_KIND = 219: Number in [ReferredAmount];
    /// The entries counted in [`UNREADABLE`], as far as the bank's text of
    /// them is known.
    UNREADABLE_ENTRIES = 220: Records(UnreadableEntry) in [Statement];

    // What only the app adds.

    /// The purpose as it is read now, where an earlier version of Kontofux
    /// read less of it. Never read to recognise a transaction.
    LEARNED_PURPOSE = 221: Text(MAX_NOTE) in [];
    /// Of an account: the highest id of a transaction from a bank or a file
    /// that Kontofux 0.0.1 or 0.0.2 stored, which read some of them
    /// differently (see `sync/earlier.rs` of `kontofux-core`).
    READ_EARLIER_THROUGH = 222: Number in [];

    // Further values of statements and accounts.

    /// The credit lines the bank names with the [`BALANCES`].
    CREDIT_LINES = 223: Records(CreditLine) in [Statement];
    /// The position of a [`BALANCES`] record, from 1, that a credit line is
    /// named with.
    BALANCE_NUMBER = 224: Number in [CreditLine];
    /// The balance includes the credit line.
    IN_BALANCE = 225: Flag in [CreditLine];
    /// The day and time a balance is of, where the bank gives the time; or,
    /// where it doesn't say when a statement was made, the day Kontofux read a
    /// closing balance (from a file only one that isn't of an earlier day).
    AS_OF = 226: Moment in [Balance];
    /// What the bank says the entries of the statement add up to: all of
    /// them, or with a [`SIDE`] those.
    ENTRY_TOTALS = 227: Records(EntryTotals) in [Statement];
    COUNT = 228: Number in [EntryTotals];
    /// Without a sign, in the currency of the statement.
    SUM = 229: Decimal in [EntryTotals];
    /// The credits of the statement less its debits as the bank says, in the
    /// currency of the statement.
    NET_TOTAL = 230: Decimal in [Statement];
    /// The most that may leave the account, where the bank says so.
    ACCOUNT_LIMITS = 231: Records(AccountLimit) in [Account];
    /// What a limit is for: 1 a single order, 2 a day, 3 a week, 4 a month,
    /// 5 [`LIMIT_DAYS`] days; 0 something else.
    LIMIT_KIND = 232: Number in [AccountLimit];
    LIMIT_DAYS = 233: Number in [AccountLimit];
    /// The orders a limit is for: 1 transfers, 2 instant transfers; all of
    /// them where it is missing.
    LIMITED_ORDERS = 234: Number in [AccountLimit];

    // Further values of securities accounts.

    /// The totals of the parts of a statement of holdings, where the depot's
    /// total doesn't say them (several currencies, or a part without one).
    PART_TOTALS = 235: Records(AmountInCurrency) in [Holdings];
    /// The purchase price per unit.
    COST_PER_UNIT = 236: Amount in [UncountedPosition];
    /// The purchase price in percent of the nominal amount.
    COST_PERCENT = 237: Decimal in [UncountedPosition];
    PURCHASED_ON = 238: Date in [UncountedPosition];
    /// Of a depot: its bank asks for a TAN each time it sends the movements,
    /// so a synchronization of all accounts leaves them out.
    MOVEMENTS_NEED_TAN = 239: Flag in [];

    /// Like [`ADDRESS`], of [`INITIATING_PARTY`].
    INITIATING_ADDRESS = 240: Text in [Transaction, BatchPart, Entry];

    // What the app notes about plugin connections and their bookings.

    /// Of a connection through an account-information service: the last day
    /// the access the user granted there is valid, as the service last said.
    /// Added by the app only.
    CONSENT_VALID_UNTIL = 241: Date in [];
    /// Of a plugin connection: the version of the plugin that last served
    /// it. Added by the app only.
    PLUGIN_VERSION = 242: Text in [];
    /// Of a transaction: it may be a booking its account has from another
    /// source as well. An import brought it while a booking of another
    /// source looked the same and nobody decided whether it is, or it came
    /// from a new source of its account in the days before the source took
    /// over and no booking of the old source matched it. Added by the app
    /// only.
    POSSIBLE_DUPLICATE = 243: Flag in [];
    /// Of a transaction: the name of the card holder it was paid by, where
    /// an account has cards in several names (an import file's card holder
    /// column, a card service's data; no FinTS bank says it).
    CARD_HOLDER = 244: Text in [Transaction];
    /// Of a transaction: how a bank connection reports the booking its
    /// account has from another source, so that the entry is recognised
    /// when it is read again (`sync/also_reported.rs` of `kontofux-core`,
    /// which writes and reads it). Never shown. Added by the app only.
    ALSO_REPORTED_AS = 245: Text(MAX_NOTE) in [];
    /// Of a pending transaction: it comes from the bank's own list of pending
    /// ones, so a statement that names none doesn't say it is gone
    /// (`sync/pending.rs` of `kontofux-core`, which writes and reads it).
    /// Never shown. Added by the app only.
    FROM_PENDING_LIST = 246: Flag in [];
    /// Of an account: its bank wants a TAN for its list of pending
    /// transactions, so synchronizations go without it, and the user was told.
    /// Added by the app only.
    PENDING_LIST_NEEDS_TAN = 247: Flag in [];
    /// Of an account or a connection: asking the bank for its list of pending
    /// transactions failed, and it isn't asked again before this day
    /// (`sync/pending.rs` of `kontofux-core`, which writes and reads it).
    /// Added by the app only.
    PENDING_LIST_PAUSED_UNTIL = 248: Date in [];
    // 249 and 250 were used before a release: never use them again.
    /// Of an instant transfer's order, or of its transaction beside
    /// [`INSTANT_STATUS`]: when the bank last said where it stands, in seconds
    /// since 1970 (UTC); not there if it did only right after sending
    /// (`payments/instant.rs` of `kontofux-core`, which writes and reads this
    /// key and those up to 255). Added by the app only.
    INSTANT_STATUS_AT = 251: Number in [];
    /// Of an instant transfer's order: its bank isn't asked any more where it
    /// stands. Added by the app only.
    INSTANT_STATUS_GIVEN_UP = 252: Flag in [];
    /// Of a transaction: where the instant transfer stood that it booked, kept
    /// when its order was removed: 1 executed, 2 in process, 3 failed. Added
    /// by the app only.
    INSTANT_STATUS = 253: Number in [];
    /// Of an instant transfer's order: when a synchronization last asked the
    /// bank where it stands, answered or not, in seconds since 1970 (UTC). Added
    /// by the app only.
    INSTANT_STATUS_ASKED = 254: Number in [];
    /// Of an instant transfer's order: its bank isn't asked where it stands
    /// before this day, as asking cost a synchronization something. Stays
    /// until the bank answers: the next time, asking ends for good. Added by
    /// the app only.
    INSTANT_STATUS_PAUSED_UNTIL = 255: Date in [];
    /// Of an account's link to its bank: when the user wants its lists of
    /// standing orders and scheduled transfers fetched: 1 with each
    /// synchronization, 2 only by hand; not there if nobody chose
    /// (`held_orders.rs` of `kontofux-core`, which writes and reads it). Added
    /// by the app only.
    HELD_ORDERS_FETCHING = 256: Number in [];
    /// Of an order that changes the trusted payees: the name of the new,
    /// changed or removed entry (`payments/trusted.rs` of `kontofux-core`,
    /// which writes and reads this key and those up to 262). Added by the app
    /// only.
    TRUSTED_ENTRY_NAME = 257: Text in [];
    /// Of the change of a trusted payee: the name of the entry before.
    TRUSTED_FORMER_ENTRY_NAME = 258: Text in [];
    /// The payee's name before.
    TRUSTED_FORMER_NAME = 259: Text in [];
    /// The payee's IBAN before.
    TRUSTED_FORMER_IBAN = 260: Text in [];
    /// The BIC before.
    TRUSTED_FORMER_BIC = 261: Text in [];
    /// Of a new or changed trusted payee: the bank's complete list had no
    /// entry that says the same before, so one that does afterwards shows that
    /// the order was carried out.
    TRUSTED_WAS_NOT_LISTED = 262: Flag in [];
    /// Of an account's link to its bank: for which lists of held orders the
    /// bank turned out to want a TAN, whether it announces that or not: 1 for
    /// standing orders, 2 for scheduled transfers, 3 for both
    /// (`held_orders.rs` of `kontofux-core`, which writes and reads it). Added
    /// by the app only.
    HELD_ORDERS_WANT_TAN = 263: Number in [];
    /// Of an order on the exemption orders, a new or changed one: its first day
    /// (`payments/exemption.rs` of `kontofux-core`, which writes and reads this
    /// key and those up to 276). Added by the app only.
    EXEMPTION_VALID_FROM = 264: Date in [];
    /// Its last day; missing: until it is revoked.
    EXEMPTION_VALID_TO = 265: Date in [];
    /// The marital status the bank is told ([`crate::MaritalStatus::number`]).
    EXEMPTION_MARITAL_STATUS = 266: Number in [];
    /// The user stated that the partner agrees.
    EXEMPTION_PARTNER_CONSENT = 267: Flag in [];
    /// Of a changed or deleted exemption order, as the bank listed it: the bank
    /// code of the institution that holds it.
    EXEMPTION_BANK_CODE = 268: Text in [];
    /// The day it was submitted.
    EXEMPTION_SUBMITTED = 269: Date in [];
    /// How many entries of the list it was.
    EXEMPTION_LISTED_TIMES = 270: Number in [];
    /// The amount it was for.
    EXEMPTION_FORMER_AMOUNT = 271: Amount in [];
    /// Its first and last day.
    EXEMPTION_FORMER_VALID_FROM = 272: Date in [];
    EXEMPTION_FORMER_VALID_TO = 273: Date in [];
    /// The marital status the bank said, for a deletion the one it is told.
    EXEMPTION_FORMER_MARITAL_STATUS = 274: Number in [];
    /// Of a new or changed exemption order: as [`TRUSTED_WAS_NOT_LISTED`].
    EXEMPTION_WAS_NOT_LISTED = 275: Flag in [];
    /// Of a changed or deleted exemption order: another institution than the
    /// login's bank holds it ([`crate::ExemptionPlace::OtherInstitution`]).
    EXEMPTION_ELSEWHERE = 276: Flag in [];
}
