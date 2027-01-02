/* offline_demo.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Dev mode's offline demo bank: what the demo database (`kontofux-core`
//! seeds its connection) and the offline demo backend
//! (`kontofux-banking-demo`, run by the bank helper with `--demo-offline`)
//! share. Made-up data only; nothing here belongs to a real bank or
//! person.
//!
//! The connection names a server under `.invalid` (RFC 2606: never
//! resolves), so nothing could ever reach a bank with it: the demo backend
//! serves only connections naming [`SERVER_URL`], and the app starts it
//! only for connections of [`BACKEND_ID`] and only in dev mode.

use crate::account::AccountType;
use crate::connection::{ConnectionKind, FinTsPinTan, FinTsTanMethod};
use crate::date::Date;
use crate::debits::{DebitDetails, ReturnableDebit};
use crate::exemption::{ExemptionPlace, ListedExemptionOrder, MaritalStatus};
use crate::money::{Currency, Money};
use crate::payment::{HeldPayment, StandingOrderPeriod, StandingOrderSchedule};
use crate::trusted::TrustedPayee;

/// The demo backend's id, stored with the demo connection.
pub const BACKEND_ID: &str = "kontofux-demo";
/// The demo connection's server: a reserved name that never resolves.
pub const SERVER_URL: &str = "https://demo.invalid/";
/// The demo bank's bank code (made up, no bank has it).
pub const BANK_CODE: &str = "12345678";
/// The demo bank's BIC (made up).
pub const BIC: &str = "DEMODEFFXXX";
/// The demo login's user id.
pub const USER_ID: &str = "demo";
/// The demo backend's reference of its only login.
pub const LOGIN: &str = "demo";
/// The demo connection's name.
pub const CONNECTION_NAME: &str = "Demo Bank (offline)";
/// The demo login's TAN method (FinTS security function code and name).
pub const TAN_METHOD: u32 = 900;
pub const TAN_METHOD_NAME: &str = "Demo TAN";

/// An account of the demo login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoAccount {
    pub iban: &'static str,
    /// The bank's name for the product.
    pub product: &'static str,
    pub owner: &'static str,
    pub account_type: AccountType,
}

/// The demo login's accounts: the demo database's checking and savings
/// accounts (valid IBANs at [`BANK_CODE`]).
pub const ACCOUNTS: [DemoAccount; 4] = [
    DemoAccount {
        iban: "DE79123456780012340001",
        product: "Girokonto",
        owner: "Alex Example",
        account_type: AccountType::Checking,
    },
    DemoAccount {
        iban: "DE52123456780012340002",
        product: "Gemeinschaftskonto",
        owner: "Alex Example, Alex Partner",
        account_type: AccountType::Checking,
    },
    DemoAccount {
        iban: "DE25123456780012340003",
        product: "Tagesgeld",
        owner: "Alex Example",
        account_type: AccountType::Savings,
    },
    DemoAccount {
        iban: "DE95123456780012340004",
        product: "Sparkonto",
        owner: "Alex Example",
        account_type: AccountType::Savings,
    },
];

/// An account holder as the demo bank's Verification of Payee knows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoHolder {
    pub iban: &'static str,
    pub name: &'static str,
}

/// The holders the demo bank's Verification of Payee knows: the demo
/// login's own accounts and the payees of the demo database (its address
/// book and the counterparties of its transfers). Any other IBAN can't be
/// checked.
pub const HOLDERS: [DemoHolder; 10] = [
    DemoHolder { iban: ACCOUNTS[0].iban, name: ACCOUNTS[0].owner },
    DemoHolder { iban: ACCOUNTS[1].iban, name: ACCOUNTS[1].owner },
    DemoHolder { iban: ACCOUNTS[2].iban, name: ACCOUNTS[2].owner },
    DemoHolder { iban: ACCOUNTS[3].iban, name: ACCOUNTS[3].owner },
    DemoHolder { iban: "DE70500105170000000002", name: "Hausverwaltung Schmidt" },
    DemoHolder { iban: "DE53123456780000004300", name: "Erika Mustermann" },
    DemoHolder { iban: "DE26123456780000004301", name: "Sportverein Musterstadt e.V." },
    DemoHolder { iban: "DE97500105170000000001", name: "ACME Software GmbH" },
    DemoHolder { iban: "DE16500105170000000004", name: "Alex Partner" },
    DemoHolder { iban: "DE37123456780000004200", name: "Alex Example" },
];

/// The standing order the demo bank holds for the first account: the rent,
/// as the demo data books it, executed next on the 3rd after `today`.
pub fn rent_order(today: Date) -> (HeldPayment, StandingOrderSchedule) {
    let landlord = HOLDERS[4];
    let (year, month) = match (today.day() < 3, today.month()) {
        (true, month) => (today.year(), month),
        (false, 12) => (today.year() + 1, 1),
        (false, month) => (today.year(), month + 1),
    };
    let payment = HeldPayment {
        payee_name: landlord.name.into(),
        payee_iban: landlord.iban.into(),
        payee_bic: None,
        amount: Money::from_minor(95_000, Currency::EUR),
        purpose: "Miete Musterstr. 12, Whg. 4".into(),
        end_to_end_reference: None,
    };
    let schedule = StandingOrderSchedule {
        period: StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: 3,
        first_execution: Some(Date::new(year, month, 3).unwrap_or(today)),
        last_execution: None,
    };
    (payment, schedule)
}

/// The payees the demo login trusts: the landlord, and an entry its bank lists
/// with its id only.
pub fn trusted_payees() -> [TrustedPayee; 2] {
    let landlord = HOLDERS[4];
    [
        TrustedPayee {
            id: "1".into(),
            entry_name: Some("Miete".into()),
            name: Some(landlord.name.into()),
            iban: Some(landlord.iban.into()),
            bic: None,
        },
        TrustedPayee { id: "2".into(), entry_name: None, name: None, iban: None, bic: None },
    ]
}

/// The exemption orders the demo bank lists: one for last year and, without an
/// end, from this year on, and one at a fund company, whose marital status it
/// doesn't say. Amounts nobody takes for a legal limit.
pub fn exemption_orders(today: Date) -> Vec<ListedExemptionOrder> {
    let new_year = |year: i32| Date::new(year, 1, 1).unwrap_or(today);
    let this_year = new_year(today.year());
    let euros = |minor| Some(Money::from_minor(minor, Currency::EUR));
    let current = ListedExemptionOrder {
        certificate: false,
        id: Some("1".into()),
        institution: Some(CONNECTION_NAME.into()),
        bank_code: Some(BANK_CODE.into()),
        place: ExemptionPlace::LoginBank,
        valid_from: this_year,
        valid_to: None,
        amount: euros(40_000),
        marital_status: Some(MaritalStatus::Single),
        used: euros(12_345),
        remaining: euros(27_655),
        submitted: Some(new_year(today.year() - 1)),
        has_unread_entry: false,
    };
    let last_year = ListedExemptionOrder {
        valid_from: new_year(today.year() - 1),
        valid_to: Some(this_year.add_days(-1)),
        used: euros(40_000),
        remaining: euros(0),
        ..current.clone()
    };
    let of_funds = ListedExemptionOrder {
        id: Some("7".into()),
        institution: Some("Demo Fonds".into()),
        bank_code: Some("87654321".into()),
        place: ExemptionPlace::OtherInstitution,
        amount: euros(15_000),
        marital_status: None,
        used: None,
        remaining: None,
        submitted: None,
        ..current.clone()
    };
    vec![current, last_year, of_funds]
}

/// The direct debits the demo bank lists for the first account, newest first:
/// the electricity of the last two months, as the demo data books it, one
/// that was returned and one under the rules for companies.
pub fn returnable_debits(today: Date) -> Vec<ReturnableDebit> {
    let last = Date::new(today.year(), today.month(), 15).unwrap_or(today);
    let last = if last > today { month_before(last) } else { last };
    let debit =
        |booked_on: Date, (name, iban, minor): (&str, &str, i64), reference: String, mandate: &str, code: &str| {
            ReturnableDebit {
                payment: HeldPayment {
                    payee_name: name.into(),
                    payee_iban: iban.into(),
                    payee_bic: Some("INGDDEFFXXX".into()),
                    amount: Money::from_minor(minor, Currency::EUR),
                    purpose: "Abschlag Strom und Gas".into(),
                    end_to_end_reference: Some(reference.clone()),
                },
                details: DebitDetails {
                    booked_on,
                    booked_time: None,
                    bank_id: Some(format!("DEMO-{reference}")),
                    transaction_code: Some(format!("NDDT+{code}")),
                    mandate_reference: Some(mandate.into()),
                    creditor_id: Some("DE09ZZZ00000000001".into()),
                    value_date: Some(booked_on),
                },
                returned: false,
                returned_on: None,
            }
        };
    let power = |day: Date| {
        let reference = format!("STW-{}-{:02}", day.year(), day.month());
        debit(day, ("Stadtwerke Musterstadt", "DE59500105170000000006", 7_800), reference, "STW-4711-0815", "105")
    };
    let mut returned = debit(
        last.add_days(-7),
        ("Musterverlag Abo-Service", "DE59500105170000000006", 3_990),
        "ABO-1".into(),
        "ABO-2209",
        "105",
    );
    returned.payment.purpose = "Zeitschrift Jahresabo".into();
    returned.returned = true;
    returned.returned_on = Some(last);
    let mut company = debit(
        last.add_days(-9),
        ("Großhandel Muster GmbH", "DE59500105170000000006", 12_500),
        "RE-2209".into(),
        "B2B-17",
        "104",
    );
    company.payment.purpose = "Rechnung 2209".into();
    vec![power(last), returned, company, power(month_before(last))]
}

/// The same day of the month before (up to the 28th).
fn month_before(day: Date) -> Date {
    let (year, month) = if day.month() == 1 { (day.year() - 1, 12) } else { (day.year(), day.month() - 1) };
    Date::new(year, month, day.day()).unwrap_or(day)
}

/// The demo connection's settings.
pub fn connection_kind() -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: BANK_CODE.to_owned(),
        bic: Some(BIC.to_owned()),
        server_url: SERVER_URL.to_owned(),
        user_id: USER_ID.to_owned(),
        customer_id: None,
        tan_method: Some(FinTsTanMethod { function: TAN_METHOD, name: Some(TAN_METHOD_NAME.to_owned()) }),
        tan_medium: None,
    })
}

/// Whether `kind` names the demo bank's server: the only connections the
/// demo backend serves.
pub fn is_demo_connection(kind: &ConnectionKind) -> bool {
    kind.fints().is_some_and(|settings| settings.server_url == SERVER_URL)
}

/// The demo account with `iban` (compared normalized), if it is one.
pub fn account(iban: &str) -> Option<&'static DemoAccount> {
    let iban = crate::sepa::normalize_iban(iban);
    ACCOUNTS.iter().find(|account| account.iban == iban)
}

/// The holder the demo bank knows for `iban` (compared normalized).
pub fn holder(iban: &str) -> Option<&'static DemoHolder> {
    let iban = crate::sepa::normalize_iban(iban);
    HOLDERS.iter().find(|holder| holder.iban == iban)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sepa::validate_iban;

    #[test]
    fn every_demo_iban_is_valid_and_known_once() {
        for holder in HOLDERS {
            assert_eq!(validate_iban(holder.iban).as_deref(), Ok(holder.iban), "{holder:?}");
            assert_eq!(HOLDERS.iter().filter(|other| other.iban == holder.iban).count(), 1, "{holder:?}");
        }
        for account in ACCOUNTS {
            assert_eq!(holder(account.iban).map(|h| h.name), Some(account.owner));
            assert!(account.iban.get(4..12) == Some(BANK_CODE), "{account:?}");
        }
    }

    #[test]
    fn the_demo_connection_is_the_only_one_served() {
        assert!(is_demo_connection(&connection_kind()));
        let mut other = connection_kind();
        other.fints_mut().unwrap().server_url = "https://fints.example.com/".into();
        assert!(!is_demo_connection(&other));
        let plugin = crate::PluginLogin {
            plugin: crate::PluginId::new("demo").unwrap(),
            signer: crate::SignerId::from_bytes([0; 32]),
            settings: crate::PluginSettings::default(),
        };
        assert!(!is_demo_connection(&ConnectionKind::Plugin(plugin)));
        assert!(crate::BackendId::new(BACKEND_ID).is_ok());
    }

    #[test]
    fn accounts_and_holders_are_found_by_any_spelling_of_their_iban() {
        assert_eq!(account("de79 1234 5678 0012 3400 01").map(|a| a.product), Some("Girokonto"));
        assert_eq!(holder("DE53 1234 5678 0000 0043 00").map(|h| h.name), Some("Erika Mustermann"));
        assert_eq!(account("DE53123456780000004300"), None, "a payee, not an account of the login");
        assert_eq!(holder("DE89370400440532013000"), None);
    }
}
