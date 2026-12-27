/* source_switch_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! An account whose source was switched, synchronized day by day the way
//! the app does: the range each sync asks for comes from the plan, the bank
//! answers with what it lists for it that day, and the result is applied.
//! After the first sync, the account's transactions and their marks change
//! only by bookings that are really new.

use std::collections::BTreeMap;

use kontofux_banking::types::{AccountData, AccountFetchResult};
use kontofux_banking::{RemoteTransaction, SupportedOperations};
use kontofux_banking_app::sync::{self, SyncOptions, SyncScope};
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, BackendId, BankAccount, BankExtras, BookingStatus, ConnectionKind, Currency, Database, Date,
    FinTsPinTan, LinkDecision, Money, SwitchStart, SyncSummary, Timestamp, Transaction,
};

/// The day the account is switched: the earlier source was synchronized
/// that day for the last time.
const SWITCH: Date = Date::new(2026, 5, 20).unwrap();

/// A payment as the two sources book it, in days from [`SWITCH`].
#[derive(Clone)]
struct Payment {
    name: String,
    minor: i64,
    /// The booking date at the earlier source; `None` if that never had it.
    earlier: Option<i64>,
    /// The booking date at the new source.
    date: i64,
    /// The day from which the bank lists it as booked.
    listed: i64,
    /// The day from which the new source lists it as pending until then.
    pending: Option<i64>,
}

/// One both sources book on `date` (and list from then on).
fn payment(name: &str, minor: i64, date: i64) -> Payment {
    Payment { name: name.into(), minor, earlier: Some(date), date, listed: date, pending: None }
}

fn at(days: i64) -> Date {
    SWITCH.add_days(days)
}

fn entry(payment: &Payment, new_source: bool, references: bool, status: BookingStatus) -> RemoteTransaction {
    // Nothing but the amount and the days tie the two sources' texts.
    let (who, date, prefix) = match new_source {
        true => (payment.name.to_uppercase(), payment.date, "N"),
        false => (payment.name.clone(), payment.earlier.unwrap(), "E"),
    };
    let booked = status.is_booked();
    RemoteTransaction {
        booking_date: at(date),
        amount: Money::from_minor(payment.minor, Currency::EUR),
        counterparty_name: Some(who),
        purpose: if booked { format!("{prefix} text") } else { "announced".into() },
        status,
        // A bank gives an announced payment no reference.
        bank_ref: (booked && references).then(|| format!("{prefix}-{}", payment.name)),
        value_date: None,
        counterparty_iban: None,
        counterparty_bic: None,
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
        external_id: None,
        extras: BankExtras::default(),
    }
}

struct Account {
    db: Database,
    id: u64,
    /// Whether the banks give their bookings references.
    references: bool,
}

impl Account {
    fn new(references: bool) -> Self {
        let mut db = Database::default();
        let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        for name in ["Earlier", "New"] {
            let settings = FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: name.into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            };
            let backend = BackendId::new("fake").unwrap();
            db.add_bank_connection(name.into(), ConnectionKind::FinTsPinTan(settings), backend, Some(name.into()));
        }
        db.link_bank_accounts(1, &[(Self::remote(), LinkDecision::Link(id))]).unwrap();
        Self { db, id, references }
    }

    fn remote() -> BankAccount {
        BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..BankAccount::default() }
    }

    fn switch(&mut self) {
        self.db.switch_account_source(self.id, 2, &Self::remote(), SwitchStart::Continue).unwrap();
    }

    /// Synchronizes the account on `day` with the source it is linked to,
    /// which knows `payments`.
    fn sync(&mut self, day: i64, payments: &[Payment]) -> SyncSummary {
        let operations = SupportedOperations { transactions: true, ..SupportedOperations::default() };
        let options = SyncOptions { today: at(day), history_from: None };
        let [plan] = <[_; 1]>::try_from(sync::plan(&self.db, SyncScope::All, options, operations)).unwrap();
        let fetch = &plan.accounts[0].fetch;
        let new_source = plan.connection_id == 2;
        let asked = fetch.transactions.unwrap();
        let lists = |payment: &&Payment| new_source || payment.earlier.is_some();
        let entries = payments.iter().filter(lists).filter_map(|payment| {
            let status = match payment.pending {
                _ if payment.listed <= day => BookingStatus::Booked,
                Some(from) if new_source && from <= day => BookingStatus::Pending,
                _ => return None,
            };
            Some(entry(payment, new_source, self.references, status))
        });
        let data = AccountData {
            read_range: Some(asked),
            transactions: Some(entries.filter(|entry| entry.booking_date >= asked.from).collect()),
            ..AccountData::default()
        };
        let results = vec![AccountFetchResult { account: fetch.account.clone(), outcome: Ok(data) }];
        let outcomes = sync::batches(&plan, results, Timestamp(1_000 + day), at(day)).unwrap();
        let [report] = <[_; 1]>::try_from(sync::apply(&mut self.db, outcomes)).unwrap();
        report.result.unwrap()
    }

    /// Leaves the account as Kontofux 0.0.8 would have stored it.
    fn forget_notes(&mut self) {
        let mut forgotten = 0;
        for tx in self.db.transactions.filter_mut(|tx| tx.extras.text(keys::ALSO_REPORTED_AS).is_some()) {
            let mut extras = tx.extras.edit();
            extras.remove(keys::ALSO_REPORTED_AS.number());
            tx.extras = extras.build();
            forgotten += 1;
        }
        assert!(forgotten > 0);
    }

    /// What is stored, by its id: who, whether it is booked, and whether it
    /// is marked as a possible duplicate.
    fn stored(&self) -> BTreeMap<u64, (String, bool, bool)> {
        let mark = |tx: &Transaction| tx.extras.has(keys::POSSIBLE_DUPLICATE);
        self.db
            .transactions
            .iter()
            .map(|tx| (tx.id, (tx.counterparty.clone(), tx.status.is_booked(), mark(tx))))
            .collect()
    }

    /// The bookings of the payment `name`, with whether they are marked.
    fn copies(&self, name: &str) -> Vec<(String, bool)> {
        let of_payment = |entry: &&(String, bool, bool)| entry.0.eq_ignore_ascii_case(name);
        self.stored().values().filter(of_payment).map(|(who, _, marked)| (who.clone(), *marked)).collect()
    }
}

/// Payments of the weeks around the switch as both sources know them: one or
/// two a day, some booked a day or two apart, every fifth of the same amount.
fn weeks_around() -> Vec<Payment> {
    let mut payments = Vec::new();
    for day in -30i64..=20 {
        let minor = if day % 5 == 0 { -290 } else { -1_000 - 7 * (day + 40) };
        payments.push(payment(&format!("shop {day}"), minor, day));
        if day % 3 == 0 {
            let later = day + day.rem_euclid(2) + 1;
            let card = payment(&format!("card {day}"), -20_000 - day, day);
            payments.push(Payment { date: later, listed: day.max(later), ..card });
        }
    }
    // On the first day that is compared; three days earlier at the other
    // source.
    payments.push(Payment { date: -9, ..payment("edge", -66_666, -12) });
    // The new source dates it on its first day already.
    payments.push(Payment { date: 1, ..payment("next day", -55_555, 0) });
    payments
}

#[test]
fn after_the_first_sync_only_new_bookings_come_in() {
    // The new source's first sync on the day of the switch, or days later.
    // Kontofux 0.0.8 may have made it, which noted nothing about it.
    for (first, references, by_0_0_8) in [(0, true, false), (0, false, true), (1, true, true), (4, false, false)] {
        let mut account = Account::new(references);
        let mut payments = weeks_around();
        for day in -20..=0 {
            account.sync(day, &payments);
        }
        account.switch();
        account.sync(first, &payments);
        if by_0_0_8 {
            account.forget_notes();
        }
        let mut expected = account.stored();
        // Every payment of before the switch is there once. Only of the last
        // three days before that sync the new source's copy is there too, and
        // marked: a payment of that amount may still come.
        for payment in payments.iter().filter(|payment| payment.listed <= 0 && payment.date > -20) {
            let copies = account.copies(&payment.name);
            let sure = [(payment.name.clone(), false)];
            let unsure = [sure[0].clone(), (payment.name.to_uppercase(), true)];
            let recent = payment.earlier.unwrap() + 3 > first;
            assert_eq!(copies, if recent { &unsure[..] } else { &sure[..] }, "first {first}: {}", payment.name);
        }

        // Later the bank lists payments made before the switch: one of an
        // amount and day the earlier source has another payment of, and one
        // of an amount of its own.
        let twin = payments.iter().find(|payment| payment.name == "shop -6").unwrap().clone();
        payments.push(Payment { name: "twin".into(), earlier: None, listed: first + 3, ..twin });
        payments.push(Payment { earlier: None, listed: first + 5, ..payment("late", -77_777, -4) });

        for day in first + 1..=first + 15 {
            account.sync(day, &payments);

            let stored = account.stored();
            let known = |id: &u64| expected.contains_key(id);
            let gone: Vec<_> = expected.iter().filter(|(id, was)| stored.get(id) != Some(was)).collect();
            assert!(gone.is_empty(), "first {first}, day {day}: gone or changed: {gone:?}");
            let mut came: Vec<String> =
                stored.iter().filter(|(id, _)| !known(id)).map(|(_, (who, ..))| who.clone()).collect();
            let mut new: Vec<String> = payments
                .iter()
                .filter(|payment| payment.listed == day)
                .map(|payment| payment.name.to_uppercase())
                .collect();
            came.sort();
            new.sort();
            assert_eq!(came, new, "first {first}, day {day}");
            expected = stored;
        }
        for payment in payments.iter().filter(|payment| (first + 1..=first + 15).contains(&payment.listed)) {
            assert_eq!(account.copies(&payment.name).len(), 1, "{} once", payment.name);
        }
    }
}

/// Announced payments change into their bookings, also where the earlier
/// source had booked them, and nothing else changes.
#[test]
fn pending_payments_become_their_bookings_and_nothing_else_changes() {
    for (first, references) in [(0, true), (4, false)] {
        let mut account = Account::new(references);
        let mut payments = weeks_around();
        // Announced when the account is switched and booked days later: one
        // the earlier source has booked already, and one it never had.
        let announced = |name: &str, minor, listed| Payment { listed, pending: Some(-9), ..payment(name, minor, -2) };
        payments.push(announced("known", -61_000, first + 2));
        payments.push(Payment { earlier: None, ..announced("unknown", -62_000, first + 3) });
        for day in -20..=0 {
            // The earlier source books at once.
            let at_once =
                payments.iter().map(|payment| Payment { listed: payment.listed.min(payment.date), ..payment.clone() });
            account.sync(day, &at_once.collect::<Vec<_>>());
        }
        account.switch();
        account.sync(first, &payments);
        let settled = |account: &Account| -> Vec<(String, bool, bool)> {
            let mut others: Vec<_> = account.stored().into_values().collect();
            others.retain(|(who, ..)| !who.eq_ignore_ascii_case("known") && !who.eq_ignore_ascii_case("unknown"));
            others
        };
        let before = settled(&account);
        assert_eq!(account.copies("known").len(), 2, "the announced one may be the one booked");

        for day in first + 1..=first + 15 {
            account.sync(day, &payments);

            let now = settled(&account);
            assert_eq!(now[..before.len()], before[..], "first {first}, day {day}");
            let new = payments.iter().filter(|payment| payment.listed > first && payment.listed <= day);
            let new = new.filter(|payment| payment.minor > -61_000).count();
            assert_eq!(now.len(), before.len() + new, "first {first}, day {day}");
            let unknown = account.copies("unknown");
            assert_eq!(unknown.len(), 1, "first {first}, day {day}: {unknown:?}");
        }
        let booked = account.stored().into_values().filter(|(who, ..)| who.eq_ignore_ascii_case("known"));
        assert_eq!(booked.collect::<Vec<_>>(), [("known".to_owned(), true, false)], "the earlier source's booking");
    }
}
