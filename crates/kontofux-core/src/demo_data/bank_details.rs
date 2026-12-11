/* demo_data/bank_details.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// One demo transaction of each kind about which a bank says more than a
// transaction has fields for (`crate::extras`), and what it says about the
// main account, so that the details can be tried in dev mode. All names,
// numbers and references are made up.

use super::{direct_debit, eur, tx, HOLDER, MAIN_ACCOUNT, VISA};
use crate::extras::{keys, ExactAmount, Moment, Record, RecordBuilder, TimeOfDay};
use crate::{BankExtras, BankStatement, Currency, Date, Decimal, Transaction};

/// What the hotel cost on the card: 129.00 US dollars are 118.89 €, and the
/// bank takes 1.75 % for it.
pub(super) const HOTEL: i64 = 11_889 + HOTEL_FEE;
const HOTEL_FEE: i64 = 208;

/// `value` hundredths in `currency`.
pub(super) fn amount(value: i64, currency: &str) -> Option<ExactAmount> {
    Some(ExactAmount { value: hundredths(value)?, currency: Currency::new(currency).ok()? })
}

fn hundredths(value: i64) -> Option<Decimal> {
    Decimal::new(value, 2).ok()
}

pub(super) fn record(set: impl FnOnce(&mut RecordBuilder)) -> Option<Record> {
    let mut record = Record::builder();
    set(&mut record);
    record.build()
}

pub(super) fn at(date: Date, hour: u32, minute: u32) -> Moment {
    Moment { date, time: TimeOfDay::new((hour * 60 + minute) * 60, None).ok() }
}

/// A hotel paid by card in another currency, with the bank's fee.
pub(super) fn card_payment_abroad(booked: Date) -> Transaction {
    let paid = booked.add_days(-2);
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/CCRD/POSD")
        .put(keys::ORIGINAL_AMOUNT, amount(12_900, "USD"))
        .put(keys::SETTLEMENT_AMOUNT, amount(11_889, "EUR"))
        .put(keys::CHARGES, amount(HOTEL_FEE, "EUR"))
        .put(keys::PAID_AT, at(paid, 18, 32))
        .text(keys::CARD_BRAND, "VISA")
        .text(keys::CARD_NUMBER, "************4321")
        .text(keys::TERMINAL_NAME, "Hudson Inn Front Desk")
        .text(keys::TERMINAL_ID, "T-0815-01")
        .text(keys::CARD_REFERENCE, "POS-4711-2209")
        .text(keys::ADDRESS, "123 Example Street\n10001 New York\nUS");
    let rate = record(|rate| {
        rate.put(keys::EXCHANGE_RATE, Decimal::new(10_850, 4).ok())
            .put(keys::EXCHANGE_FROM, Currency::new("USD").ok())
            .put(keys::EXCHANGE_TO, Currency::EUR)
            .put(keys::UNIT_CURRENCY, Currency::EUR)
            .put(keys::RATED_AMOUNT, 1)
            .put(keys::QUOTED_AT, at(paid, 0, 0));
    });
    let fee = record(|fee| {
        fee.put(keys::AMOUNT, amount(HOTEL_FEE, "EUR"))
            .text(keys::LABEL, "Auslandseinsatzentgelt")
            .put(keys::CHARGE_RATE, hundredths(175))
            .put(keys::INCLUDED, 1);
    });
    extras.records(keys::EXCHANGE_RATES, rate.into_iter().collect());
    extras.records(keys::CHARGE_RECORDS, fee.into_iter().collect());
    Transaction {
        booking_text: Some("Kartenzahlung Ausland".to_string()),
        transaction_code: Some("106".to_string()),
        extras: extras.build(),
        ..tx(VISA, "HUDSON INN NEW YORK", "Hotel 2 Nights", eur(-HOTEL), booked)
    }
}

/// What else the bank says in this month of the demo, whose days `day`
/// gives.
pub(super) fn of_a_month(day: impl Fn(u32) -> Date) -> Vec<Transaction> {
    let mut returned = returned_direct_debit(day(8), day(16));
    let mut all = vec![paypal(day(13)), transfer_without_iban(day(6)), batch(day(20))];
    all.append(&mut returned);
    all
}

/// A direct debit by a payment service for a shop.
fn paypal(booked: Date) -> Transaction {
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/RDDT/ESDD")
        .text(keys::ULTIMATE_PARTY, "Fahrradladen Musterstadt")
        .text(keys::LOCAL_INSTRUMENT, "CORE");
    let payment = Transaction {
        counterparty_iban: Some("DE05500105170000000008".to_string()),
        end_to_end_reference: Some("1000000004711".to_string()),
        transaction_code: Some("105".to_string()),
        extras: extras.build(),
        ..tx(
            MAIN_ACCOUNT,
            "PayPal Europe S.a.r.l. et Cie S.C.A",
            "1000000004711 PP.1234.PP\nIhr Einkauf bei Fahrradladen Musterstadt",
            eur(-6_490),
            booked,
        )
    };
    direct_debit(payment, "DE41ZZZ00000000007", "PP-5XK2-J9")
}

/// A direct debit and its return, with the bank's words for it.
fn returned_direct_debit(booked: Date, returned: Date) -> Vec<Transaction> {
    let debit = |minor, purpose: &str, date| {
        direct_debit(
            tx(MAIN_ACCOUNT, "Musterverlag Abo-Service", purpose, eur(minor), date),
            "DE84ZZZ00000000009",
            "ABO-2209",
        )
    };
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/RDDT/UPDD")
        .text(keys::RETURN_TEXT, "Erstattung auf Wunsch des Zahlers")
        .text(keys::RETURN_ORIGINATOR, HOLDER);
    vec![
        debit(-3_990, "Zeitschrift Jahresabo", booked),
        Transaction {
            booking_text: Some("Lastschrift Wiedergutschrift".to_string()),
            return_reason: Some("MD06".to_string()),
            transaction_code: Some("181".to_string()),
            extras: extras.build(),
            ..debit(3_990, "Zeitschrift Jahresabo", returned)
        },
    ]
}

/// A transfer the bank names the recipient's account of only as an account
/// number and bank code.
fn transfer_without_iban(booked: Date) -> Transaction {
    let mut extras = BankExtras::builder();
    extras.text(keys::ACCOUNT_NUMBER, "0000471100").text(keys::BANK_CODE, "12345678");
    Transaction {
        booking_text: Some("Überweisung".to_string()),
        transaction_code: Some("020".to_string()),
        extras: extras.build(),
        ..tx(MAIN_ACCOUNT, "Kleingartenverein Sonnenschein", "Pacht Parzelle 12", eur(-8_500), booked)
    }
}

/// Transfers the bank booked together, without the amounts of all of them.
fn batch(booked: Date) -> Transaction {
    let payment = |name: &str, iban: &str, purpose: &str, minor: Option<i64>| {
        record(|part| {
            part.text(keys::NAME, name)
                .text(keys::IBAN, iban)
                .text(keys::PURPOSE, purpose)
                .put(keys::AMOUNT, minor.and_then(|minor| amount(minor, "EUR")));
        })
    };
    let parts = [
        payment("Erika Mustermann", "DE53123456780000004300", "Anteil Geburtstagsgeschenk", Some(-2_500)),
        payment("Sportverein Musterstadt e.V.", "DE26123456780000004301", "Trikot Nr. 7", Some(-3_450)),
        payment("Max Beispiel", "DE97500105170000000001", "Fahrtkosten", None),
    ];
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/ICDT/ESCT")
        .text(keys::BATCH_MESSAGE_ID, "KFX-DEMO-BATCH-1")
        .put(keys::BATCH_COUNT, 3)
        .records(keys::PARTS, parts.into_iter().flatten().collect());
    Transaction {
        booking_text: Some("Sammelüberweisung".to_string()),
        transaction_code: Some("191".to_string()),
        batch_reference: Some("SAMMLER-0001".to_string()),
        extras: extras.build(),
        ..tx(MAIN_ACCOUNT, "", "", eur(-7_200), booked)
    }
}

/// What the bank says about the main account with its balance of `today`.
pub(super) fn of_main_account(today: Date) -> BankExtras {
    let mut extras = BankExtras::builder();
    let limit = record(|limit| {
        limit.put(keys::LIMITED_ORDERS, 1).put(keys::LIMIT_KIND, 2).put(keys::AMOUNT, amount(500_000, "EUR"));
    });
    extras
        .put(keys::BALANCE_AT, at(today, 8, 15))
        .text(keys::PRODUCT_NAME, "Girokonto Komfort")
        .put(keys::PENDING_BALANCE, amount(-14_567, "EUR"))
        .put(keys::PENDING_AT, at(today, 8, 15))
        .put(keys::CREDIT_LINE, amount(200_000, "EUR"))
        .records(keys::ACCOUNT_LIMITS, limit.into_iter().collect());
    extras.build()
}

/// What the bank says about the credit card account, whose bill is due on
/// `due`.
pub(super) fn of_card(today: Date, due: Date) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras
        .put(keys::BALANCE_AT, at(today, 8, 15))
        .text(keys::PRODUCT_NAME, "Visa Classic")
        .put(keys::CREDIT_LINE, amount(300_000, "EUR"))
        .put(keys::DUE_DATE, due);
    extras.build()
}

/// What a statement of the main account says besides its bookings.
pub(super) fn statement(day: Date) -> BankStatement {
    let conditions = record(|conditions| {
        conditions.put(keys::INTEREST_NUMBER, 1).text(keys::KIND_CODE, "Dispositionskredit");
    });
    let rate = record(|rate| {
        rate.put(keys::INTEREST_NUMBER, 1)
            .put(keys::INTEREST_RATE, hundredths(975))
            .put(keys::TO_BALANCE, amount(200_000, "EUR"))
            .put(keys::SIDE, 2);
    });
    let mut extras = BankExtras::builder();
    extras
        .text(keys::STATEMENT_ID, "DEMO-STATEMENT")
        .text(keys::STATEMENT_NUMBER, "43")
        .records(keys::INTEREST, conditions.into_iter().collect())
        .records(keys::INTEREST_RATES, rate.into_iter().collect());
    BankStatement { day: Some(day), extras: extras.build() }
}

/// What the bank says about a salary.
pub(super) fn salary() -> BankExtras {
    let mut extras = BankExtras::builder();
    extras.text(keys::ISO_CODE, "PMNT/RCDT/SALA");
    extras.build()
}
