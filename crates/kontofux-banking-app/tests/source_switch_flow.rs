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

mod support;

use crate::support::{at_bank, payment, Account, Payment};

/// Payments of the weeks around the switch as both sources know them: one or
/// two a day, some booked a day or two apart, every fifth of the same amount.
fn weeks_around() -> Vec<Payment> {
    let mut payments = Vec::new();
    for day in -30i64..=20 {
        let minor = if day % 5 == 0 { -290 } else { -1_000 - 7 * (day + 40) };
        payments.push(payment(&format!("shop {day}"), minor, day));
        if day % 3 == 0 {
            let later = day + day.rem_euclid(2) + 1;
            let kiosk = payment(&format!("kiosk {day}"), -20_000 - day, day);
            payments.push(Payment { date: later, listed: day.max(later), ..kiosk });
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
            let unsure = [sure[0].clone(), (at_bank(&payment.name), true)];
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
            let mut new: Vec<String> =
                payments.iter().filter(|payment| payment.listed == day).map(|payment| at_bank(&payment.name)).collect();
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
            others.retain(|(who, ..)| {
                *who != "known" && *who != at_bank("known") && *who != "unknown" && *who != at_bank("unknown")
            });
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
        let booked = account.stored().into_values().filter(|(who, ..)| who == "known" || *who == at_bank("known"));
        assert_eq!(booked.collect::<Vec<_>>(), [("known".to_owned(), true, false)], "the earlier source's booking");
    }
}
