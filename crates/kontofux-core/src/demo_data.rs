/* demo_data.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Seed content for a database created in dev mode, so there are example
// accounts and a realistic history to explore (reports need months of it).
// Used only by `Database::seeded`; plain starter data, not a demo/fixture
// layer the UI reads directly. The default categories are in
// `reports::builtin`.

mod bank_details;
mod depot_statement;

use kontofux_model::offline_demo;

use crate::contacts::ContactInput;
use crate::depot::{EntryDraft, EntryKind, PaymentLink, SecurityDraft, SecurityKind, Trade};
use crate::extras::keys;
use crate::model::ReferenceChoice;
use crate::reports::BuiltinCategory;
use crate::sync::ReadFrom;
use crate::BookingStatus;
use crate::{
    Account, AccountGroup, AccountType, Availability, BackendId, BankAccount, BankExtras, CardPayment, Category,
    Currency, Database, Date, Decimal, HeldItems, HeldStored, Isin, LinkDecision, ListedStandingOrder, Money,
    PayeeVerification, PaymentDraft, PaymentOrder, PaymentOrderError, PaymentOrderKind, PaymentOrderState,
    PaymentOutcome, PaymentRules, PriceUnit, Quantity, QuantityKind, ReadHeldOrders, Repayment, SecurityPrice,
    Timestamp, Transaction,
};

/// An amount in euro cents, e.g. `eur(320_000)` for 3,200.00 €.
fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

pub(crate) fn seed_account_groups() -> Vec<AccountGroup> {
    vec![
        AccountGroup {
            id: 1,
            name: "Checking Accounts".to_string(),
            accounts: vec![
                // A pending card hold makes available_balance dip below the
                // booked balance, demonstrating the two aren't always equal.
                Account {
                    owner: Some(HOLDER.to_string()),
                    ..account(1, "Main Account", AccountType::Checking, eur(234_567), Some(eur(220_000)), MAIN_IBAN)
                },
                account(2, "Joint Account", AccountType::Checking, eur(123_000), Some(eur(123_000)), JOINT_IBAN),
            ],
            show_total: true,
        },
        AccountGroup {
            id: 2,
            name: "Savings".to_string(),
            accounts: vec![
                // Banks don't typically report a separate available balance
                // for savings accounts, so it's left unknown rather than
                // guessed at.
                account(3, "Emergency Fund", AccountType::Savings, eur(800_000), None, EMERGENCY_FUND_IBAN),
                account(4, "Holiday Savings", AccountType::Savings, eur(120_000), None, HOLIDAY_SAVINGS_IBAN),
            ],
            show_total: false,
        },
        AccountGroup {
            id: 3,
            name: "Credit Cards".to_string(),
            accounts: vec![Account {
                id: 5,
                name: "Visa".to_string(),
                account_type: AccountType::CreditCard,
                balance: eur(-43_210),
                // Available credit needs a credit-limit field this app
                // doesn't model yet, so this is left unknown rather than
                // conflated with the checking-account meaning of "available".
                available_balance: None,
                owner: None,
                iban: None,
                bic: None,
                // Credit cards are identified by card number, not IBAN.
                account_number: Some("•••• •••• •••• 4321".to_string()),
                bank_code: None,
                comment: None,
                balance_date: None,
                // Its bill of a whole month is paid from the main account.
                reference: ReferenceChoice::Account(MAIN_ACCOUNT),
                extras: BankExtras::default(),
                same_as: None,
                card_payment: Some(CardPayment {
                    statement_day: 31,
                    debit_day: Some(CARD_BILL_DAY as u8),
                    repayment: Repayment::InFull,
                }),
            }],
            show_total: false,
        },
        AccountGroup {
            id: 4,
            name: "Investments".to_string(),
            accounts: vec![Account {
                id: DEPOT,
                name: "Broker Depot".to_string(),
                account_type: AccountType::Depot,
                // Its valuation, once the demo depot has its snapshots.
                balance: eur(0),
                available_balance: None,
                owner: Some(HOLDER.to_string()),
                iban: None,
                bic: None,
                account_number: Some("0004711815".to_string()),
                bank_code: None,
                comment: None,
                balance_date: None,
                // Paid from and to the main account.
                reference: ReferenceChoice::Account(MAIN_ACCOUNT),
                extras: BankExtras::default(),
                same_as: None,
                card_payment: None,
            }],
            show_total: false,
        },
    ]
}

/// A seeded checking/savings account with its IBAN at the offline demo bank
/// ([`offline_demo::BIC`]) and no other identifying details yet (as if the
/// user typed name/balance in by hand). [`seed_offline_demo_connection`]
/// links it to the demo bank's connection.
fn account(
    id: u64,
    name: &str,
    account_type: AccountType,
    balance: Money,
    available_balance: Option<Money>,
    iban: &str,
) -> Account {
    Account {
        id,
        name: name.to_string(),
        account_type,
        balance,
        available_balance,
        owner: None,
        iban: Some(iban.to_string()),
        bic: Some(offline_demo::BIC.to_string()),
        account_number: None,
        bank_code: None,
        comment: None,
        balance_date: None,
        reference: ReferenceChoice::Unset,
        extras: BankExtras::default(),
        same_as: None,
        card_payment: None,
    }
}

/// The demo accounts' IBANs: the offline demo bank's accounts (valid IBANs
/// at a made-up bank code), so transfers between them can be tried.
const MAIN_IBAN: &str = offline_demo::ACCOUNTS[0].iban;
const JOINT_IBAN: &str = offline_demo::ACCOUNTS[1].iban;
const EMERGENCY_FUND_IBAN: &str = offline_demo::ACCOUNTS[2].iban;
const HOLIDAY_SAVINGS_IBAN: &str = offline_demo::ACCOUNTS[3].iban;
const MAIN_ACCOUNT: u64 = 1;
const JOINT_ACCOUNT: u64 = 2;
const EMERGENCY_FUND: u64 = 3;
const VISA: u64 = 5;
/// A securities account the user keeps by hand (no bank connection).
const DEPOT: u64 = 6;
/// The holder of the main account.
const HOLDER: &str = "Alex Example";
/// A building savings contract outside Kontofux (an "other account" of
/// the user's), with a valid IBAN at a made-up bank code.
pub(crate) const BUILDING_SAVINGS_IBAN: &str = "DE37123456780000004200";
/// The broker the depot is at; not an account of the user's.
const BROKER: &str = "Demo Broker";
const BROKER_IBAN: &str = "DE02123456780000004299";
/// The holder's account at another bank, unknown to Kontofux: payments
/// from it are suggested as transfers.
const ELSEWHERE_IBAN: &str = "DE10123456780000004201";

/// How many months of history the demo has.
const DEMO_MONTHS: u32 = 14;

/// About 14 months of everyday banking up to `today`: salary on the last
/// banking day (with a raise and a Christmas bonus), rent, utilities,
/// subscriptions, weekly groceries, card spending settled monthly from the
/// main account, savings transfers between the user's own accounts, one of
/// each kind a bank says more about (`bank_details`), a few
/// transactions the user categorised by hand, a few no rule knows and a
/// pending card payment. Categories come from the built-in rules unless
/// noted (`categories` resolves the keys of the hand-picked ones).
pub(crate) fn seed_transactions(categories: &[Category], today: Date) -> Vec<Transaction> {
    let mut demo = Demo { transactions: Vec::new(), today };
    let category = |key: BuiltinCategory| categories.iter().find(|c| c.builtin == Some(key)).map(|c| c.id);
    let first_month = month_index(today) - i64::from(DEMO_MONTHS - 1);
    let mut card_spending_last_month = 0;
    for index in first_month..=month_index(today) {
        let (year, month) = (index.div_euclid(12) as i32, index.rem_euclid(12) as u32 + 1);
        let day = |day: u32| Date::new(year, month, day.min(days_in(year, month))).expect("clamped to the month");
        let seed = |salt: u64| (index as u64).wrapping_mul(1_000_003).wrapping_add(salt);
        let raised = index - first_month >= 7;

        // Income.
        let pay_day = last_business_day(year, month);
        demo.push(Transaction {
            counterparty_iban: Some("DE97500105170000000001".to_string()),
            transaction_code: Some("153".to_string()),
            purpose_code: Some("SALA".to_string()),
            booking_text: Some("Lohn, Gehalt, Rente".to_string()),
            extras: bank_details::salary(),
            ..tx(
                MAIN_ACCOUNT,
                "ACME Software GmbH",
                &format!("LOHN/GEHALT {month:02}/{year}"),
                eur(if raised { 338_250 } else { 328_417 }),
                pay_day,
            )
        });
        if month == 11 {
            demo.push(Transaction {
                counterparty_iban: Some("DE97500105170000000001".to_string()),
                transaction_code: Some("153".to_string()),
                ..tx(MAIN_ACCOUNT, "ACME Software GmbH", "Weihnachtsgeld", eur(150_000), pay_day)
            });
        }
        demo.push(Transaction {
            counterparty_iban: Some("DE16500105170000000004".to_string()),
            ..tx(JOINT_ACCOUNT, "Alex Partner", "Haushaltskasse", eur(40_000), day(1))
        });
        demo.push(tx(EMERGENCY_FUND, "Demo Bank", "Zinsen", eur(380 + jitter(seed(1), 0, 60)), day(31)));

        // Housing and fixed costs.
        demo.push(Transaction {
            counterparty_iban: Some("DE70500105170000000002".to_string()),
            booking_text: Some("Dauerauftrag".to_string()),
            ..tx(MAIN_ACCOUNT, "Hausverwaltung Schmidt", "Miete Musterstr. 12, Whg. 4", eur(-95_000), day(3))
        });
        // With all a bank sends of a direct debit.
        demo.push(direct_debit(
            Transaction {
                counterparty_iban: Some("DE59500105170000000006".to_string()),
                counterparty_bic: Some("INGDDEFFXXX".to_string()),
                value_date: Some(day(15)),
                end_to_end_reference: Some(format!("STW-{year}-{month:02}")),
                transaction_code: Some("105".to_string()),
                ..tx(MAIN_ACCOUNT, "Stadtwerke Musterstadt", "Abschlag Strom und Gas", eur(-7_800), day(15))
            },
            "DE09ZZZ00000000001",
            "STW-4711-0815",
        ));
        demo.push(direct_debit(
            tx(MAIN_ACCOUNT, "Telekom Deutschland GmbH", "Festnetz und Internet", eur(-3_995), day(10)),
            "DE79ZZZ00000000002",
            "TK-1234567",
        ));
        demo.push(direct_debit(
            // A price rise five months ago ("was 10,99 €").
            tx(
                MAIN_ACCOUNT,
                "Spotify AB",
                "Spotify Premium",
                eur(if index - first_month >= 9 { -1_199 } else { -1_099 }),
                day(4),
            ),
            "DE52ZZZ00000000003",
            "SPOT-77CE",
        ));
        demo.push(direct_debit(
            tx(MAIN_ACCOUNT, "FitX Deutschland GmbH", "Mitgliedsbeitrag", eur(-2_499), day(1)),
            "DE95ZZZ00000000005",
            "FITX-1182",
        ));
        if month % 3 == 1 {
            demo.push(direct_debit(
                tx(MAIN_ACCOUNT, "HUK-COBURG", "Kfz-Versicherung", eur(-18_750), day(1)),
                "DE25ZZZ00000000004",
                "HUK-KFZ-4471",
            ));
            demo.push(tx(
                MAIN_ACCOUNT,
                "ARD ZDF Deutschlandradio Beitragsservice",
                "Rundfunkbeitrag",
                eur(-5_508),
                day(15),
            ));
        }

        // A yearly payment that changed: the insurer gave the contract
        // another mandate and raised its price.
        let household = match index - first_month {
            0 => Some((8_400, "HR-2201")),
            12 => Some((9_150, "HR-2302")),
            _ => None,
        };
        if let Some((minor, mandate)) = household {
            demo.push(direct_debit(
                tx(MAIN_ACCOUNT, "Demo Versicherung AG", "Hausratversicherung", eur(-minor), day(20)),
                "DE68ZZZ00000000006",
                mandate,
            ));
        }

        // Savings: between the user's own accounts.
        demo.push(Transaction {
            counterparty_iban: Some(EMERGENCY_FUND_IBAN.to_string()),
            ..tx(MAIN_ACCOUNT, "Emergency Fund", "Sparen", eur(-20_000), day(2))
        });
        demo.push(Transaction {
            counterparty_iban: Some(MAIN_IBAN.to_string()),
            ..tx(EMERGENCY_FUND, "Main Account", "Sparen", eur(20_000), day(2))
        });

        // Household money to the joint account (neither side names the
        // other: pair matching finds it), a building savings contract
        // outside Kontofux, the depot's savings plan, and now and then
        // money back from the holder's account elsewhere (a suggested
        // transfer).
        demo.push(tx(MAIN_ACCOUNT, "Joint Account", "Haushaltsgeld", eur(-30_000), day(1)));
        demo.push(tx(JOINT_ACCOUNT, HOLDER, "Haushaltsgeld", eur(30_000), day(2)));
        demo.push(Transaction {
            counterparty_iban: Some(BUILDING_SAVINGS_IBAN.to_string()),
            ..tx(MAIN_ACCOUNT, "Demo Bausparkasse", "Sparrate Bausparvertrag", eur(-5_000), day(15))
        });
        demo.push(Transaction {
            counterparty_iban: Some(BROKER_IBAN.to_string()),
            ..tx(MAIN_ACCOUNT, BROKER, SAVINGS_PLAN_PURPOSE, eur(-SAVINGS_PLAN), day(SAVINGS_PLAN_DAY))
        });
        // The depot's share: bought, partly sold, and its dividends.
        let offset = index - first_month;
        if offset == STOCK_BUY_MONTH {
            demo.push(Transaction {
                counterparty_iban: Some(BROKER_IBAN.to_string()),
                ..tx(MAIN_ACCOUNT, BROKER, STOCK_BUY_PURPOSE, eur(-STOCK_BUY_SETTLEMENT), day(STOCK_BUY_DAY))
            });
        }
        if offset == STOCK_SALE_MONTH {
            demo.push(Transaction {
                counterparty_iban: Some(BROKER_IBAN.to_string()),
                ..tx(MAIN_ACCOUNT, BROKER, STOCK_SALE_PURPOSE, eur(STOCK_SALE_SETTLEMENT), day(STOCK_SALE_DAY))
            });
        }
        if month == DIVIDEND_MONTH && offset >= STOCK_BUY_MONTH {
            let held = if offset > STOCK_SALE_MONTH { STOCK_BUY_UNITS - STOCK_SALE_UNITS } else { STOCK_BUY_UNITS };
            demo.push(Transaction {
                counterparty_iban: Some(BROKER_IBAN.to_string()),
                ..tx(
                    MAIN_ACCOUNT,
                    BROKER,
                    &format!("{DIVIDEND_PURPOSE} {STOCK_ISIN} {held} Stk"),
                    eur(held * DIVIDEND_NET_PER_UNIT),
                    day(DIVIDEND_DAY),
                )
            });
        }
        if month % 4 == 0 {
            demo.push(Transaction {
                counterparty_iban: Some(ELSEWHERE_IBAN.to_string()),
                ..tx(MAIN_ACCOUNT, HOLDER, "Rueckzahlung", eur(25_000), day(18))
            });
        }

        // Everyday spending.
        for (week, store) in ["REWE Markt GmbH", "EDEKA Center", "ALDI SUED", "LIDL Dienstleistung"].iter().enumerate()
        {
            let week = week as u32;
            demo.push(Transaction {
                booking_text: Some("Kartenzahlung".to_string()),
                ..tx(
                    MAIN_ACCOUNT,
                    store,
                    "Kartenzahlung girocard",
                    eur(-jitter(seed(10 + u64::from(week)), 3_500, 9_500)),
                    day(5 + 7 * week),
                )
            });
        }
        demo.push(Transaction {
            booking_text: Some("Kartenzahlung".to_string()),
            ..tx(
                MAIN_ACCOUNT,
                "dm-drogerie markt",
                "Kartenzahlung girocard",
                eur(-jitter(seed(20), 900, 3_200)),
                day(12),
            )
        });
        demo.push(tx(JOINT_ACCOUNT, "Wochenmarkt", "Obst und Gemuese", eur(-jitter(seed(21), 1_500, 3_000)), day(18)));
        demo.push(Transaction {
            transaction_code: Some("083".to_string()),
            booking_text: Some("Bargeldauszahlung".to_string()),
            ..tx(MAIN_ACCOUNT, "Geldautomat Hauptstr.", "GA 1234 Musterstadt", eur(-10_000), day(9))
        });

        let mut card_spending = 0;
        let mut card = |demo: &mut Demo, counterparty: &str, purpose: &str, minor: i64, date: Date| {
            if demo.push(tx(VISA, counterparty, purpose, eur(-minor), date)) {
                card_spending += minor;
            }
        };
        card(&mut demo, "NETFLIX.COM", "Netflix Monthly", 1_399, day(8));
        card(&mut demo, "ARAL Station 1234", "Tanken", jitter(seed(30), 5_500, 7_800), day(6));
        card(&mut demo, "ARAL Station 1234", "Tanken", jitter(seed(31), 5_500, 7_800), day(20));
        card(&mut demo, "Restaurant Da Mario", "Abendessen", jitter(seed(32), 3_500, 8_500), day(14));
        card(&mut demo, "Lieferando.de", "Bestellung", jitter(seed(33), 1_800, 3_600), day(25));
        if month % 2 == 0 {
            card(&mut demo, "AMAZON EU S.A R.L.", "AMZN Mktp DE", jitter(seed(34), 1_900, 8_900), day(17));
        }
        if month == 7 {
            card(&mut demo, "Booking.com", "Hotel Ostsee", 42_000, day(11));
            card(&mut demo, "Lufthansa", "Flug MUC-HAM", 31_000, day(11));
        }
        // In the last complete month, one of each kind a bank says more about.
        if index == month_index(today) - 1 {
            if demo.push(bank_details::card_payment_abroad(day(12))) {
                card_spending += bank_details::HOTEL;
            }
            bank_details::of_a_month(day).into_iter().for_each(|tx| _ = demo.push(tx));
        }

        // The card bill of last month, from the main account; the card
        // account sees it as a transfer from the main account.
        if card_spending_last_month > 0 {
            demo.push(tx(
                MAIN_ACCOUNT,
                "Demo Bank Kreditkarten",
                "Kreditkartenabrechnung",
                eur(-card_spending_last_month),
                day(CARD_BILL_DAY),
            ));
            demo.push(Transaction {
                counterparty_iban: Some(MAIN_IBAN.to_string()),
                ..tx(VISA, "Main Account", "Ausgleich Kreditkarte", eur(card_spending_last_month), day(CARD_BILL_DAY))
            });
        }
        card_spending_last_month = card_spending;

        // What no rule knows: one the user categorised by hand, one left
        // without a category.
        demo.push(Transaction {
            category_id: category(BuiltinCategory::EatingOut),
            comment: Some("Dinner split".to_string()),
            ..tx(JOINT_ACCOUNT, "Petra Müller", "Essen Freitag", eur(2_250), day(16))
        });
        if month % 3 == 0 {
            demo.push(tx(
                MAIN_ACCOUNT,
                "Buchhandlung am Markt",
                "Buecher",
                eur(-jitter(seed(40), 1_500, 4_500)),
                day(19),
            ));
        }
    }

    // The booking of the transfer sent with Kontofux (`seed_sent_transfer`).
    demo.push(Transaction {
        end_to_end_reference: Some(SENT_REFERENCE.to_string()),
        booking_text: Some("Überweisung".to_string()),
        ..tx(MAIN_ACCOUNT, SENT_TO.name, SENT_PURPOSE, eur(-SENT_AMOUNT), today.add_days(-2))
    });

    // A card payment the bank hasn't booked yet.
    demo.push(Transaction { status: BookingStatus::Pending, ..tx(VISA, "SHELL 4711", "Tanken", eur(-5_410), today) });

    let mut transactions = demo.transactions;
    transactions.sort_by_key(|tx| tx.booking_date);
    for (id, tx) in (1..).zip(&mut transactions) {
        tx.id = id;
        // Older entries are marked as reviewed.
        tx.checkmark = tx.status.is_booked() && tx.booking_date.days_until(today) > 30;
    }
    transactions
}

/// The monthly savings plan of the depot's ETF, on the 4th.
const SAVINGS_PLAN: i64 = 15_000;
const SAVINGS_PLAN_DAY: u32 = 4;
const SAVINGS_PLAN_PURPOSE: &str = "Sparplan ETF";

/// The demo securities: made-up names and ISINs (in the user-assigned
/// country code "QZ", so no real security has them) with valid check
/// digits.
const ETF_ISIN: &str = "QZ000DEMO015";
const STOCK_ISIN: &str = "QZ000DEMO023";
const UTILITY_ISIN: &str = "QZ000DEMO031";

/// The share: 20 bought at 45,00 in the second demo month (fee 4,90), 8
/// sold at 58,40 in the ninth (fee 4,90, taxes withheld 26,46: a realised
/// gain of 100,34), and a dividend every May.
const STOCK_BUY_MONTH: i64 = 1;
const STOCK_BUY_DAY: u32 = 10;
const STOCK_BUY_UNITS: i64 = 20;
const STOCK_BUY_PRICE: i64 = 4_500;
const STOCK_FEE: i64 = 490;
const STOCK_BUY_SETTLEMENT: i64 = STOCK_BUY_UNITS * STOCK_BUY_PRICE + STOCK_FEE;
const STOCK_BUY_PURPOSE: &str = "Wertpapierkauf Example Industries AG";
const STOCK_SALE_MONTH: i64 = 8;
const STOCK_SALE_DAY: u32 = 15;
const STOCK_SALE_UNITS: i64 = 8;
const STOCK_SALE_PRICE: i64 = 5_840;
const STOCK_SALE_TAXES: i64 = 2_646;
const STOCK_SALE_SETTLEMENT: i64 = STOCK_SALE_UNITS * STOCK_SALE_PRICE - STOCK_FEE - STOCK_SALE_TAXES;
const STOCK_SALE_PURPOSE: &str = "Wertpapierverkauf Example Industries AG";
const DIVIDEND_MONTH: u32 = 5;
const DIVIDEND_DAY: u32 = 12;
/// After taxes.
const DIVIDEND_NET_PER_UNIT: i64 = 88;
const DIVIDEND_PURPOSE: &str = "Dividende Example Industries AG";

/// The units of the utility share transferred in from an earlier depot,
/// at what cost nobody remembers.
const UTILITY_UNITS: i64 = 15;

/// The demo depot: an ETF bought monthly by the savings plan, the share
/// bought, sold in part and paying dividends, and the utility share
/// transferred in without a cost; automatic matching links the payments
/// and dividends on the main account (its reference account), and every
/// Friday has prices, so the depot has a value history; today's holdings are
/// a statement of its bank, with a bond ([`depot_statement`]). Prices are made
/// up and deterministic.
pub(crate) fn seed_depot(database: &mut Database, today: Date) -> Result<(), Box<dyn std::error::Error>> {
    let Some(start) = database.transactions.iter().map(|tx| tx.booking_date).min() else { return Ok(()) };
    let security = |isin: &str, name: &str, kind| SecurityDraft {
        isin: Some(Isin::new(isin).expect("a valid ISIN")),
        wkn: None,
        name: name.to_string(),
        currency: Some(Currency::EUR),
        quantity_kind: QuantityKind::Units,
        kind,
    };
    // The ETF's kind is guessed from its name.
    let etf = database.add_security(security(ETF_ISIN, "Demo World Equity UCITS ETF", None))?;
    let stock = database.add_security(security(STOCK_ISIN, "Example Industries AG", Some(SecurityKind::Stock)))?;
    let utility = database.add_security(security(UTILITY_ISIN, "Sample Utilities SE", Some(SecurityKind::Stock)))?;

    database.add_security_entry(
        DEPOT,
        EntryDraft {
            security_id: utility,
            date: start,
            settlement_date: None,
            kind: EntryKind::TransferIn { quantity: units(UTILITY_UNITS, 0)?, cost: None },
            payment: PaymentLink::Open,
            note: Some("Transferred from my previous depot".to_string()),
        },
    )?;

    // The days of the trades: those of their payments.
    let days = |purpose: &str| -> Vec<Date> {
        database
            .transactions
            .iter()
            .filter(|tx| tx.account_id == MAIN_ACCOUNT && tx.purpose.starts_with(purpose))
            .map(|tx| tx.booking_date)
            .collect()
    };
    let plan = days(SAVINGS_PLAN_PURPOSE);
    let bought = days(STOCK_BUY_PURPOSE);
    let sold = days(STOCK_SALE_PURPOSE);

    for date in plan {
        // As many units as 150,00 buy, to six places, without fees.
        let price = price_on(etf_price, start, date);
        let quantity = units(i64::try_from(i128::from(SAVINGS_PLAN) * 1_000_000 / i128::from(price))?, 6)?;
        let trade = Trade {
            quantity,
            price: Some(per_unit(price)?),
            settlement: Some(eur(SAVINGS_PLAN)),
            fees: None,
            taxes: None,
        };
        database.add_security_entry(DEPOT, trade_entry(etf, date, EntryKind::Buy(trade)))?;
    }
    for date in bought {
        let trade = Trade {
            quantity: units(STOCK_BUY_UNITS, 0)?,
            price: Some(per_unit(STOCK_BUY_PRICE)?),
            settlement: Some(eur(STOCK_BUY_SETTLEMENT)),
            fees: Some(eur(STOCK_FEE)),
            taxes: None,
        };
        database.add_security_entry(DEPOT, trade_entry(stock, date, EntryKind::Buy(trade)))?;
    }
    for date in sold {
        let trade = Trade {
            quantity: units(STOCK_SALE_UNITS, 0)?,
            price: Some(per_unit(STOCK_SALE_PRICE)?),
            settlement: Some(eur(STOCK_SALE_SETTLEMENT)),
            fees: Some(eur(STOCK_FEE)),
            taxes: Some(eur(STOCK_SALE_TAXES)),
        };
        database.add_security_entry(DEPOT, trade_entry(stock, date, EntryKind::Sell(trade)))?;
    }
    database.match_depot_payments();

    let mut day = start.add_days(i64::from((5 + 7 - start.weekday()) % 7));
    let mut days = Vec::new();
    while day < today {
        days.push(day);
        day = day.add_days(7);
    }
    days.push(today);
    for day in days {
        let prices = [
            (etf, per_unit(price_on(etf_price, start, day))?),
            (stock, per_unit(price_on(stock_price, start, day))?),
            (utility, per_unit(price_on(utility_price, start, day))?),
        ];
        database.record_manual_snapshot(DEPOT, day, &prices)?;
    }
    depot_statement::seed(database, today)?;
    Ok(())
}

/// The price in cents of a security on `date`, by its price curve over
/// the weeks since `start`.
fn price_on(curve: fn(i64) -> i64, start: Date, date: Date) -> i64 {
    curve(start.days_until(date).div_euclid(7))
}

fn etf_price(week: i64) -> i64 {
    9_000 + 35 * week + jitter(week as u64 * 3 + 1, -250, 250)
}

fn stock_price(week: i64) -> i64 {
    4_400 + 32 * week + jitter(week as u64 * 3 + 2, -200, 200)
}

fn utility_price(week: i64) -> i64 {
    2_200 + 3 * week + jitter(week as u64 * 3 + 3, -80, 80)
}

fn units(mantissa: i64, scale: u8) -> Result<Quantity, crate::DecimalError> {
    Ok(Quantity { kind: QuantityKind::Units, value: Decimal::new(mantissa, scale)? })
}

/// A price per unit in euro of `cents`.
fn per_unit(cents: i64) -> Result<SecurityPrice, crate::DecimalError> {
    Ok(SecurityPrice { value: Decimal::new(cents, 2)?, unit: PriceUnit::PerUnit(Currency::EUR) })
}

fn trade_entry(security_id: u64, date: Date, kind: EntryKind) -> EntryDraft {
    EntryDraft { security_id, date, settlement_date: None, kind, payment: PaymentLink::Open, note: None }
}

/// Collects the demo transactions, leaving out any after `today`.
struct Demo {
    transactions: Vec<Transaction>,
    today: Date,
}

impl Demo {
    /// Adds `tx` unless it lies after today; whether it was added.
    fn push(&mut self, tx: Transaction) -> bool {
        let keep = tx.booking_date <= self.today;
        if keep {
            self.transactions.push(tx);
        }
        keep
    }
}

/// A transaction with just the fields every transaction has; see
/// `Transaction::default` for what the many optional bank/SEPA fields fall
/// back to. Ids are numbered once all are made.
/// Two budgets from the start of the demo history: groceries (now and
/// then over) and eating out with rollover.
pub(crate) fn seed_budgets(database: &mut Database) {
    let Some(from) = database.transactions.iter().map(|tx| tx.booking_date).min() else { return };
    let key = |database: &Database, key| database.categories().iter().find(|c| c.builtin == Some(key)).map(|c| c.id);
    for (category, minor, rollover) in
        [(BuiltinCategory::Groceries, 30_000, false), (BuiltinCategory::EatingOut, 10_000, true)]
    {
        if let Some(id) = key(database, category) {
            // Valid by construction: spending categories, positive amounts.
            let _ = database.set_budget(id, eur(minor), from, rollover);
        }
    }
}

/// The demo address book: made-up payees, one of them the landlord the
/// demo pays rent to (with the IBAN of its transactions). The other IBANs
/// are valid but at a made-up bank code, so they belong to nobody.
pub(crate) const DEMO_CONTACTS: [ContactInput<'static>; 3] = [
    ContactInput {
        name: "Hausverwaltung Schmidt",
        iban: "DE70500105170000000002",
        bic: "",
        purpose: "Miete Musterstr. 12, Whg. 4",
        note: "Vermieter",
    },
    ContactInput { name: "Erika Mustermann", iban: "DE53123456780000004300", bic: "", purpose: "", note: "Nachbarin" },
    ContactInput {
        name: "Sportverein Musterstadt e.V.",
        iban: "DE26123456780000004301",
        bic: "",
        purpose: "Mitgliedsbeitrag",
        note: "",
    },
];

/// The transfer the demo sent with Kontofux, to a contact. Its booking has
/// the order's reference but, as some banks' do, no IBAN.
const SENT_TO: ContactInput<'static> = DEMO_CONTACTS[1];
const SENT_AMOUNT: i64 = 4_500;
const SENT_PURPOSE: &str = "Geschenk fuer Paul";
const SENT_REFERENCE: &str = "KFX00000000000000000000DE40";

/// The order of the demo's own transfer, sent three days before `today` and
/// accepted, and matched with its booking (of `seed_transactions`), whose
/// details so show the recipient's IBAN from it.
pub(crate) fn seed_sent_transfer(database: &mut Database, today: Date) -> Result<(), PaymentOrderError> {
    let sent_on = today.add_days(-3);
    // At ten o'clock.
    let sent_at = Timestamp(sent_on.day_number() * 86_400 + 10 * 3_600);
    let draft = PaymentDraft {
        account_id: MAIN_ACCOUNT,
        kind: PaymentOrderKind::Transfer,
        payee_name: SENT_TO.name.to_string(),
        payee_iban: SENT_TO.iban.to_string(),
        payee_bic: Some(offline_demo::BIC.to_string()),
        amount: eur(SENT_AMOUNT),
        purpose: SENT_PURPOSE.to_string(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: sent_on, instant_transfers: false, dated_transfers: false };
    // Valid by construction (the demo tests check it).
    let order = PaymentOrder::validate_draft(&draft, rules, || SENT_REFERENCE.to_string(), sent_at);
    let Ok(order) = order else {
        debug_assert!(false, "{order:?}");
        return Ok(());
    };
    let id = database.add_payment_order(order, sent_at)?;
    let mut extras = BankExtras::builder();
    extras.text(keys::PROCESSING_REFERENCE, "DEMO-20261234-0042");
    let outcome = PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: Some(PayeeVerification::Match),
        payee_warning_accepted: false,
        instant_status: None,
        extras: extras.build(),
    };
    database.record_payment_outcome(id, outcome, sent_at)?;
    database.reconcile_payment_orders(MAIN_ACCOUNT, sent_at);
    Ok(())
}

/// The offline demo bank's connection "Demo Bank (offline)" (see
/// [`offline_demo`]), linked to the checking and savings accounts, so
/// transfers can be tried in dev mode: the app runs it in the bank helper's
/// offline demo backend, which sends nothing. No backend state: the demo
/// backend keeps none.
pub(crate) fn seed_offline_demo_connection(database: &mut Database) {
    let Ok(backend) = BackendId::new(offline_demo::BACKEND_ID) else {
        debug_assert!(false, "the demo backend's id is valid (tested in kontofux-model)");
        return;
    };
    let connection = database.add_bank_connection(
        offline_demo::CONNECTION_NAME.to_string(),
        offline_demo::connection_kind(),
        backend,
        Some(offline_demo::LOGIN.to_string()),
    );
    let decisions: Vec<(BankAccount, LinkDecision)> = offline_demo::ACCOUNTS
        .iter()
        .filter_map(|demo| {
            let account = database.account_by_iban(demo.iban)?;
            let bank_account = BankAccount {
                iban: Some(demo.iban.to_string()),
                bic: Some(offline_demo::BIC.to_string()),
                bank_code: Some(offline_demo::BANK_CODE.to_string()),
                name: Some(demo.product.to_string()),
                currency: Some(Currency::EUR),
                account_type: Some(demo.account_type),
                ..BankAccount::default()
            };
            Some((bank_account, LinkDecision::Link(account.id)))
        })
        .collect();
    // Valid by construction (the demo tests check it).
    let linked = database.link_bank_accounts(connection, &decisions);
    debug_assert!(linked.is_ok(), "{linked:?}");
}

/// The orders the offline demo bank holds for the main account, as it lists
/// them: the rent, which the demo's bookings show as a recurring payment
/// too, and no transfer on a later date. Read on `today`.
pub(crate) fn seed_held_orders(database: &mut Database, today: Date) {
    let (payment, schedule) = offline_demo::rent_order(today);
    let rent = ListedStandingOrder {
        payment,
        schedule,
        suspension: None,
        change: Availability::Offered,
        suspend: Availability::Offered,
        delete: Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    };
    let Some(connection_id) = database.account_link(MAIN_ACCOUNT).map(|link| link.connection_id) else {
        debug_assert!(false, "the main account is linked");
        return;
    };
    for items in [HeldItems::StandingOrders(vec![rent]), HeldItems::ScheduledTransfers(Vec::new())] {
        let at = Timestamp(today.day_number() * 86_400);
        let read = ReadHeldOrders { connection_id, items, at, day: today, cut_short: false, left_out: 0 };
        let stored = database.store_held_orders(MAIN_ACCOUNT, read);
        debug_assert_eq!(stored, HeldStored::Stored);
    }
}

/// What the bank says about the main and the card account, as of `today`.
pub(crate) fn seed_account_data(database: &mut Database, today: Date) {
    let due = [today, today.add_days(31)]
        .into_iter()
        .find_map(|day| Date::new(day.year(), day.month(), CARD_BILL_DAY).filter(|due| *due > today));
    let said = [
        (MAIN_ACCOUNT, bank_details::of_main_account(today)),
        (VISA, bank_details::of_card(today, due.unwrap_or(today))),
    ];
    for (id, extras) in said {
        if let Some(account) = database.account_mut(id) {
            account.extras = extras;
        }
    }
    database.record_statements(MAIN_ACCOUNT, vec![bank_details::statement(today.add_days(-1))], ReadFrom::Bank, today);
}

/// The day of the month the card account is settled.
const CARD_BILL_DAY: u32 = 22;

/// The demo address book ([`DEMO_CONTACTS`]).
pub(crate) fn seed_contacts(database: &mut Database) {
    for contact in &DEMO_CONTACTS {
        // Valid by construction (the demo tests check it).
        let added = database.add_contact(contact);
        debug_assert!(added.is_ok(), "{added:?}");
    }
}

fn tx(account_id: u64, counterparty: &str, purpose: &str, amount: Money, date: Date) -> Transaction {
    Transaction {
        account_id,
        counterparty: counterparty.to_string(),
        purpose: purpose.to_string(),
        amount,
        booking_date: date,
        ..Transaction::default()
    }
}

fn direct_debit(tx: Transaction, creditor_id: &str, mandate: &str) -> Transaction {
    Transaction {
        booking_text: Some("Lastschrift".to_string()),
        creditor_id: Some(creditor_id.to_string()),
        mandate_reference: Some(mandate.to_string()),
        ..tx
    }
}

/// Months since year 0 (`year * 12 + month - 1`).
fn month_index(date: Date) -> i64 {
    i64::from(date.year()) * 12 + i64::from(date.month()) - 1
}

fn days_in(year: i32, month: u32) -> u32 {
    Date::new(year, month, 1).map_or(28, Date::days_in_month)
}

/// The month's last SEPA business day.
fn last_business_day(year: i32, month: u32) -> Date {
    let mut date = Date::new(year, month, days_in(year, month)).expect("a real day");
    while !date.is_sepa_business_day() {
        date = date.add_days(-1);
    }
    date
}

/// A deterministic amount in `min..=max` for `seed`, so the demo varies
/// from month to month but is the same on every run.
fn jitter(seed: u64, min: i64, max: i64) -> i64 {
    let mixed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407) >> 33;
    min + (mixed % (max - min + 1) as u64) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{default_categories, AssignmentSource, Categoriser};
    use crate::test_util::DEMO_DAY;
    use crate::Database;

    #[test]
    fn every_seed_transaction_references_a_real_seeded_account() {
        let account_ids: Vec<u64> = seed_account_groups().iter().flat_map(|g| &g.accounts).map(|a| a.id).collect();

        for transaction in seed_transactions(&default_categories(), DEMO_DAY) {
            assert!(account_ids.contains(&transaction.account_id), "{transaction:?}");
        }
    }

    /// So that returning one can be tried from its transaction too.
    #[test]
    fn the_demo_banks_direct_debits_are_booked() {
        for day in [DEMO_DAY, Date::new(2027, 1, 14).unwrap(), Date::new(2027, 3, 15).unwrap()] {
            let database = Database::seeded(day);
            let listed = kontofux_model::offline_demo::returnable_debits(day);
            let returnable: Vec<_> = listed.iter().filter(|debit| debit.check_returnable().is_ok()).collect();
            assert_eq!(returnable.len(), 2);
            for debit in returnable {
                let booking = database.booking_of_debit(MAIN_ACCOUNT, debit).expect("booked once");
                assert!(database.is_returnable_debit(booking));
                assert_eq!(database.listed_debit_of(booking, &listed), Some(debit));
            }
        }
    }

    #[test]
    fn seed_transactions_have_unique_ids_and_end_today() {
        let transactions = seed_transactions(&default_categories(), DEMO_DAY);
        let mut ids: Vec<u64> = transactions.iter().map(|tx| tx.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), transactions.len());

        let first = transactions.iter().map(|tx| tx.booking_date).min().unwrap();
        let last = transactions.iter().map(|tx| tx.booking_date).max().unwrap();
        assert_eq!(last, DEMO_DAY);
        assert_eq!(first, Date::new(2025, 4, 1).unwrap(), "14 months");
    }

    #[test]
    fn the_demo_shows_every_kind_of_categorisation() {
        let database = Database::seeded(DEMO_DAY);
        let categoriser = Categoriser::new(&database);
        let sources: Vec<AssignmentSource> =
            database.transactions.iter().map(|tx| categoriser.categorise(tx).source).collect();

        assert!(sources.iter().any(|source| matches!(source, AssignmentSource::Manual { .. })));
        assert!(sources.contains(&AssignmentSource::OwnTransfer));
        assert!(database.transactions.iter().any(|tx| categoriser.categorise(tx).transfer.map(|t| t.counterpart)
            == Some(crate::reports::TransferCounterpart::Account(EMERGENCY_FUND))));
        assert!(sources.contains(&AssignmentSource::Builtin("salary-gvc-153")));
        assert!(sources.contains(&AssignmentSource::Builtin("card-kreditkartenabrechnung")));
        assert!(sources.contains(&AssignmentSource::Builtin("supermarket-rewe")));
        assert!(sources.contains(&AssignmentSource::Uncategorised));
        // With pair matching (all transactions at once), as reports see it.
        let analysis = crate::reports::Analysis::build(&database, DEMO_DAY);
        let uncategorised = database
            .transactions
            .iter()
            .filter(|tx| analysis.assignment(tx.id).unwrap().source == AssignmentSource::Uncategorised)
            .count();
        assert!(uncategorised * 10 < sources.len(), "most demo transactions have a category: {uncategorised}");
    }

    #[test]
    fn the_demo_shows_every_kind_of_transfer() {
        let database = Database::seeded(DEMO_DAY);
        let analysis = crate::reports::Analysis::build(&database, DEMO_DAY);
        let found: Vec<crate::reports::Transfer> =
            database.transactions.iter().filter_map(|tx| analysis.assignment(tx.id)?.transfer).collect();

        use crate::reports::{TransferCounterpart, TransferFound};
        assert!(found
            .iter()
            .any(|t| t.found == TransferFound::Pair && t.counterpart == TransferCounterpart::Account(JOINT_ACCOUNT)));
        assert!(found.iter().any(|t| matches!(t.counterpart, TransferCounterpart::OtherAccount(_))));
        assert!(
            found.iter().any(|t| t.found == TransferFound::Pair && t.counterpart == TransferCounterpart::Account(VISA)),
            "the card bill"
        );
        let suggestions = analysis.transfer_suggestions();
        assert_eq!(suggestions.len(), 1, "{suggestions:?}");
        assert_eq!(suggestions[0].reason, crate::reports::SuggestionReason::OwnName);
    }

    #[test]
    fn the_demo_has_an_address_book() {
        let database = Database::seeded(DEMO_DAY);
        assert_eq!(database.contacts().len(), DEMO_CONTACTS.len());
        let rent = database.contact_by_iban("DE70500105170000000002").expect("the landlord");
        assert!(database.transactions.iter().any(|tx| tx.counterparty_iban.as_deref() == Some(rent.iban.as_str())));
    }

    /// The offline demo bank serves the checking and savings accounts, so
    /// transfers (also "Transfer To" between them) can be tried in dev mode.
    #[test]
    fn the_demo_links_its_checking_and_savings_accounts_to_the_offline_demo_bank() {
        let database = Database::seeded(DEMO_DAY);

        let [connection] = &database.bank_connections[..] else { panic!("{:?}", database.bank_connections) };
        assert_eq!(connection.name, offline_demo::CONNECTION_NAME);
        assert_eq!(connection.backend.as_str(), offline_demo::BACKEND_ID);
        assert_eq!(connection.backend_ref.as_deref(), Some(offline_demo::LOGIN));
        assert!(offline_demo::is_demo_connection(&connection.kind));
        let links: Vec<_> = database.account_links_of(connection.id).collect();
        let linked: Vec<u64> = links.iter().map(|link| link.account_id).collect();
        assert_eq!(linked, [MAIN_ACCOUNT, JOINT_ACCOUNT, EMERGENCY_FUND, 4]);
        for link in links {
            let account = database.account(link.account_id).unwrap();
            assert_eq!(link.iban, account.iban, "{}", account.name);
            assert!(crate::sepa::validate_iban(link.iban.as_deref().unwrap()).is_ok());
        }
        assert!(database.backend_states.is_empty(), "the demo backend keeps no state");
        assert!(crate::recipients::sends_transfers(&database, MAIN_ACCOUNT));
        let targets = crate::recipients::transfer_targets(&database, MAIN_ACCOUNT);
        assert!(targets.iter().any(|target| target.iban == EMERGENCY_FUND_IBAN), "Transfer To");
    }

    #[test]
    fn the_demo_knows_the_orders_its_bank_holds_and_how_its_card_is_paid() {
        for today in [DEMO_DAY, Date::new(2026, 12, 31).unwrap(), Date::new(2028, 2, 29).unwrap()] {
            let database = Database::seeded(today);
            let crate::HeldList::Read { orders: [rent], complete: true, outdated: false, .. } =
                database.held_standing_orders(MAIN_ACCOUNT)
            else {
                panic!("{:?}", database.held_standing_orders(MAIN_ACCOUNT));
            };
            let booked = database.transactions.iter().any(|tx| {
                tx.counterparty_iban.as_ref() == Some(&rent.payment.payee_iban)
                    && tx.amount.minor() == -rent.payment.amount.minor()
                    && tx.purpose == rent.payment.purpose
            });
            assert!(booked, "a recurring payment too");
            assert!(database.held_scheduled_transfers(MAIN_ACCOUNT).is_known_empty());
            assert_eq!(database.held_standing_orders(JOINT_ACCOUNT), crate::HeldList::NeverRead);

            let card = database.account(VISA).unwrap();
            assert_eq!(card.card_payment().and_then(|card| card.days()), Some((31, 22)));
            assert_eq!(database.reference_account(VISA).map(|account| account.id), Some(MAIN_ACCOUNT));
            let household: Vec<_> =
                database.transactions.iter().filter(|tx| tx.purpose == "Hausratversicherung").collect();
            let [before, after] = household[..] else { panic!("{household:?}") };
            assert!(before.mandate_reference != after.mandate_reference && before.amount != after.amount);
        }
    }

    /// Verification of Payee at the offline demo bank says "match" for the
    /// demo's contacts and the holder of the main account.
    #[test]
    fn the_offline_demo_bank_knows_the_demo_payees() {
        for contact in &DEMO_CONTACTS {
            assert_eq!(offline_demo::holder(contact.iban).map(|holder| holder.name), Some(contact.name));
        }
        assert_eq!(offline_demo::holder(MAIN_IBAN).map(|holder| holder.name), Some(HOLDER));
        assert_eq!(offline_demo::holder(BUILDING_SAVINGS_IBAN).map(|holder| holder.name), Some(HOLDER));
    }

    /// Only the order knows the IBAN: the details show it from there.
    #[test]
    fn the_demo_sent_a_transfer_whose_booking_has_no_iban() {
        for today in [DEMO_DAY, Date::new(2026, 1, 1).unwrap(), Date::new(2028, 2, 29).unwrap()] {
            let database = Database::seeded(today);
            let orders: Vec<_> = database.payment_orders().collect();
            let [order] = orders[..] else { panic!("{orders:?}") };
            let booking = order.matched_transaction_id().and_then(|id| database.transaction(id)).unwrap();
            assert_eq!(booking.counterparty_iban, None);
            assert_eq!(booking.counterparty, order.payee_name());
            assert_eq!(offline_demo::holder(order.payee_iban()).map(|holder| holder.name), Some(order.payee_name()));
            assert!(booking.booking_date < today);
        }
    }

    /// One of each kind of transaction whose details show more than its
    /// fields.
    #[test]
    fn the_demo_has_transactions_a_bank_says_more_about() {
        use crate::extras::{keys, Scope};
        for today in [DEMO_DAY, Date::new(2026, 1, 1).unwrap(), Date::new(2028, 3, 31).unwrap()] {
            let database = Database::seeded(today);
            let with = |holds: fn(&Transaction) -> bool| database.transactions.iter().filter(|tx| holds(tx)).count();
            assert_eq!(with(|tx| tx.extras.get(keys::ORIGINAL_AMOUNT).is_some()), 1, "paid in another currency");
            assert_eq!(with(|tx| tx.extras.text(keys::ULTIMATE_PARTY).is_some()), 1);
            assert_eq!(with(|tx| tx.extras.text(keys::RETURN_TEXT).is_some() && tx.return_reason.is_some()), 1);
            assert_eq!(with(|tx| tx.extras.text(keys::ACCOUNT_NUMBER).is_some() && tx.counterparty_iban.is_none()), 1);
            assert_eq!(with(|tx| tx.extras.records(keys::PARTS).len() == 3), 1);
            for tx in seed_transactions(&default_categories(), today) {
                assert_eq!(tx.extras.check(Scope::Transaction), Ok(()), "as a bank could send it: {tx:?}");
            }
        }
    }

    #[test]
    fn a_real_database_starts_without_a_connection() {
        assert!(Database::empty().bank_connections.is_empty());
    }

    #[test]
    fn the_demo_has_budgets() {
        let database = Database::seeded(DEMO_DAY);
        assert_eq!(database.budgets().len(), 2);
        assert!(database.budgets().iter().any(|budget| budget.rollover));
    }

    #[test]
    fn the_demo_shows_fixed_costs_a_price_change_and_a_forecast() {
        let analysis = crate::reports::Analysis::build(&Database::seeded(DEMO_DAY), DEMO_DAY);
        let recurring = analysis.recurring(crate::reports::ReportScope::All).unwrap();
        let names: Vec<&str> = recurring.series.iter().map(|s| s.name.as_str()).collect();

        for expected in ["Hausverwaltung Schmidt", "Spotify AB", "NETFLIX.COM", "HUK-COBURG", "ACME Software GmbH"] {
            assert!(names.contains(&expected), "{expected} in {names:?}");
        }
        assert!(recurring.series.iter().any(|s| s.price_change.is_some()));
        let forecast = analysis.outlook(crate::reports::ReportScope::All).unwrap().unwrap();
        assert!(forecast.per_day.is_some());
    }

    #[test]
    fn salary_comes_on_the_last_banking_day() {
        assert_eq!(last_business_day(2026, 5), Date::new(2026, 5, 29).unwrap());
        // 31 Jan 2026 is a Saturday.
        assert_eq!(last_business_day(2026, 1), Date::new(2026, 1, 30).unwrap());
    }

    #[test]
    fn the_demo_depot_links_resolve_to_its_payments() {
        let database = Database::seeded(DEMO_DAY);
        let entries: Vec<_> = database.security_entries(DEPOT).collect();
        assert!(entries.len() > 14, "a year of savings plan and more: {}", entries.len());
        for entry in &entries {
            let (settlement, sign) = match &entry.kind {
                EntryKind::Buy(trade) => (trade.settlement, -1),
                EntryKind::Sell(trade) => (trade.settlement, 1),
                _ => {
                    assert_eq!(entry.payment, PaymentLink::Open);
                    continue;
                }
            };
            let PaymentLink::Matched(payment) = entry.payment else { panic!("matched: {entry:?}") };
            let payment = database.transaction(payment).unwrap();
            assert_eq!(payment.account_id, MAIN_ACCOUNT);
            assert_eq!(payment.booking_date, entry.date);
            assert_eq!(payment.amount.minor(), sign * settlement.unwrap().minor(), "{entry:?}");
        }
        let dividends = &database.depot_settings(DEPOT).unwrap().dividends;
        assert_eq!(dividends.len(), 2, "May 2025 and May 2026");
        for dividend in dividends {
            let payment = database.transaction(dividend.transaction_id).unwrap();
            assert!(payment.purpose.starts_with("Dividende") && !payment.amount.is_negative());
            assert_eq!(database.security(dividend.security_id).unwrap().isin.as_ref().unwrap().as_str(), STOCK_ISIN);
        }
        assert_eq!(database.reference_account(DEPOT).map(|account| account.id), Some(MAIN_ACCOUNT));
    }

    #[test]
    fn the_demo_depot_payments_are_transfers_and_its_dividends_income() {
        use crate::reports::{Transfer, TransferCounterpart, TransferFound};
        let database = Database::seeded(DEMO_DAY);
        let analysis = crate::reports::Analysis::build(&database, DEMO_DAY);
        let to_depot = Transfer { counterpart: TransferCounterpart::Account(DEPOT), found: TransferFound::DepotEntry };
        let payments: Vec<u64> =
            database.security_entries(DEPOT).filter_map(|entry| entry.payment.transaction()).collect();
        assert!(payments.len() > 14);
        for payment in payments {
            assert_eq!(analysis.assignment(payment).unwrap().transfer, Some(to_depot));
        }
        for dividend in &database.depot_settings(DEPOT).unwrap().dividends {
            assert_eq!(analysis.assignment(dividend.transaction_id).unwrap().transfer, None);
        }
        assert_eq!(analysis.depot_payment_suggestions(), []);
    }

    #[test]
    fn the_demo_depot_is_worth_its_newest_snapshot() {
        let database = Database::seeded(DEMO_DAY);
        let snapshots = database.depot_snapshots(DEPOT);
        assert!(snapshots.len() > 50, "weekly for 14 months: {}", snapshots.len());
        let newest = snapshots.last().unwrap();
        assert_eq!(newest.as_of, DEMO_DAY);
        let account = database.account(DEPOT).unwrap();
        assert_eq!((account.balance, account.balance_date), (newest.total.unwrap(), Some(DEMO_DAY)));
        assert!(account.balance.minor() > 200_000, "{:?}", account.balance);
        assert!(snapshots.iter().all(|snapshot| snapshot.total.is_some()), "every security priced every week");
    }

    /// What the details of a position and of a movement show, to try them.
    #[test]
    fn the_demo_depots_bank_says_something_about_its_positions() {
        use crate::extras::Scope;
        for today in [DEMO_DAY, Date::new(2026, 12, 11).unwrap(), Date::new(2028, 2, 29).unwrap()] {
            let database = Database::seeded(today);
            let snapshots = database.depot_snapshots(DEPOT);
            let statement = snapshots.last().unwrap();
            assert_eq!((statement.source, statement.positions.len()), (crate::depot::SnapshotSource::Bank, 4));
            assert!(!statement.incomplete && statement.extras.check(Scope::Holdings).is_ok());
            let with =
                |says: &dyn Fn(&BankExtras) -> bool| statement.positions.iter().filter(|p| says(&p.extras)).count();
            assert_eq!(with(&|extras| !extras.records(keys::ACCRUED_INTEREST).is_empty()), 1);
            assert_eq!(with(&|extras| !extras.records(keys::SUB_BALANCES).is_empty()), 1);
            assert_eq!(with(&|extras| !extras.records(keys::MARKET_VALUES).is_empty()), 1);
            for position in &statement.positions {
                assert_eq!(position.extras.check(Scope::Position), Ok(()), "as a bank could send it");
                let security = database.security(position.security_id).unwrap();
                assert_eq!(security.extras.check(Scope::Security), Ok(()));
                let matched = database.depot_position(DEPOT, position.security_id).unwrap().unwrap().quantity_match;
                assert_eq!(matched, Some(crate::depot::calc::QuantityMatch::Equal), "{}", security.name);
            }
            let moved = database.security_entries(DEPOT).filter(|e| e.extras.get(keys::MOVEMENT_KIND) == Some(2));
            assert_eq!(moved.count(), 1, "the exchange");
            let order = database.payment_orders().next().unwrap();
            assert!(order.extras().text(keys::PROCESSING_REFERENCE).is_some());
        }
    }

    #[test]
    fn the_demo_depot_shows_a_savings_plan_a_realised_gain_and_an_unknown_cost() {
        use crate::depot::calc::CostSource;
        use crate::depot::KindSource;
        let database = Database::seeded(DEMO_DAY);
        let by_isin =
            |isin: &str| database.securities().iter().find(|s| s.isin.as_ref().unwrap().as_str() == isin).unwrap();
        let figures = |isin| database.depot_position(DEPOT, by_isin(isin).id).unwrap().unwrap();

        let etf = figures(ETF_ISIN);
        assert_eq!(etf.cost_basis.source, CostSource::Entries);
        let plan_payments = database.transactions.iter().filter(|tx| tx.purpose == SAVINGS_PLAN_PURPOSE).count();
        assert_eq!(etf.cost_basis.cost, Some(eur(SAVINGS_PLAN * plan_payments as i64)));
        assert_eq!(etf.ledger.quantity().unwrap().scale(), 6, "fractional units");
        assert!(etf.unrealised.is_some());

        let stock = figures(STOCK_ISIN);
        assert_eq!(stock.ledger.realised_gain().unwrap(), Some(eur(10_034)));
        assert_eq!(database.position_realised(DEPOT, &stock, 0).0, crate::depot::Realised::Known(eur(10_034)));
        assert_eq!(stock.ledger.taxes_withheld().unwrap(), eur(STOCK_SALE_TAXES));
        assert_eq!(stock.ledger.quantity().unwrap(), Decimal::from_integer(12).unwrap());
        assert_eq!(stock.cost_basis.cost, Some(eur(54_294)), "12/20 of 904,90");

        let utility = figures(UTILITY_ISIN);
        assert_eq!((utility.cost_basis.source, utility.unrealised), (CostSource::Unknown, None));
        assert_eq!(utility.ledger.unknown_cost_quantity().unwrap(), Decimal::from_integer(UTILITY_UNITS).unwrap());
        assert!(utility.value.is_some());

        let kinds: Vec<(SecurityKind, KindSource)> = [ETF_ISIN, STOCK_ISIN, UTILITY_ISIN]
            .iter()
            .map(|isin| (by_isin(isin).kind, by_isin(isin).kind_source))
            .collect();
        assert_eq!(
            kinds,
            [
                (SecurityKind::Etf, KindSource::Guessed),
                (SecurityKind::Stock, KindSource::User),
                (SecurityKind::Stock, KindSource::User)
            ]
        );
    }

    #[test]
    fn every_seed_account_group_has_a_unique_id() {
        let mut ids: Vec<u64> = seed_account_groups().iter().map(|g| g.id).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before, "seed account groups must have unique ids");
    }
}
