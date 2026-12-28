/* tests.rs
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

// Through the list as it is stored (`Database::store_held_orders`).

use crate::reports::planned::tests::*;
use crate::{Database, Date, HeldTransfer, PaymentOrderKind};

#[test]
fn a_transfer_the_bank_dropped_on_its_day_is_still_due() {
    let mut database = world();
    let transfer = scheduled(payment("Verein", CLUB, 5_000), nov(13));
    let later = scheduled(payment("Verein", CLUB, 6_000), nov(18));
    store(&mut database, GIRO, transfers(vec![transfer, later]), at(nov(10), 6));
    // Neither is on the list any more: one had its day, the other was deleted
    // at the bank.
    store(&mut database, GIRO, transfers(vec![]), at(TODAY, 6));
    assert_eq!(sure(&database), [(nov(13), -5_000)]);
    // Every further list keeps it, until it is booked…
    store(&mut database, GIRO, transfers(vec![]), at(nov(17), 6));
    assert_eq!(sure_on(&database, nov(17)), [(nov(13), -5_000)]);
    let mut booked = database.clone();
    entry(&mut booked, "Verein", Some(CLUB), -5_000, nov(17));
    assert_eq!(sure_on(&booked, nov(17)), []);
    store(&mut booked, GIRO, transfers(vec![]), at(nov(18), 6));
    assert!(booked.held_scheduled_transfers(GIRO).is_known_empty());
    // … or can't be waited for any more.
    store(&mut database, GIRO, transfers(vec![]), at(nov(29), 6));
    assert!(database.held_scheduled_transfers(GIRO).is_known_empty());
}

#[test]
fn a_list_that_is_not_kept_settles_no_transfer() {
    let mut database = world();
    let on = |day| scheduled(payment("Verein", CLUB, 5_000), nov(day));
    store(&mut database, GIRO, transfers(vec![on(13), on(30)]), at(nov(10), 6));
    let cut = crate::ReadHeldOrders { cut_short: true, ..a_list(&database, GIRO, transfers(vec![]), at(TODAY, 6)) };
    assert_eq!(database.store_held_orders(GIRO, cut), crate::HeldStored::LastKept);
    let both = [(nov(13), -5_000), (nov(30), -5_000)];
    assert_eq!(sure(&database), both);
    // The next whole one decides about the later one only.
    store(&mut database, GIRO, transfers(vec![]), at(TODAY, 7));
    assert_eq!(sure(&database), both[..1]);
}

#[test]
fn a_transfer_deleted_with_kontofux_is_not_waited_for() {
    let club = payment("Verein", CLUB, 5_000);
    let mut database = world();
    store(&mut database, GIRO, transfers(vec![scheduled(club.clone(), nov(13))]), at(nov(9), 6));
    let on_the_list = HeldTransfer { backend_ref: String::new(), payment: club.clone(), execution_date: nov(13) };
    let delete = PaymentOrderKind::ScheduledTransferDeletion { held: on_the_list };
    send(&mut database, delete, &club, Some(nov(13)), at(nov(10), 6), ACCEPTED);
    store(&mut database, GIRO, transfers(vec![]), at(TODAY, 6));
    assert!(database.held_scheduled_transfers(GIRO).is_known_empty());
    assert_eq!(sure(&database), []);
}

#[test]
fn a_transfer_changed_in_doubt_is_gone_once_the_list_shows_the_change() {
    let club = payment("Verein", CLUB, 5_000);
    let on = |days: &[u32]| transfers(days.iter().map(|day| scheduled(club.clone(), nov(*day))).collect());
    let coming = |old: &[u32], new: &[u32]| {
        let mut database = world();
        store(&mut database, GIRO, on(old), at(nov(9), 6));
        let on_the_list = HeldTransfer { backend_ref: String::new(), payment: club.clone(), execution_date: nov(13) };
        let change = PaymentOrderKind::ScheduledTransferChange { held: on_the_list };
        send(&mut database, change, &club, Some(nov(20)), at(nov(10), 6), crate::PaymentOrderState::Unknown);
        store(&mut database, GIRO, on(new), at(nov(12), 6));
        let crate::HeldList::Read { orders, .. } = database.held_scheduled_transfers(GIRO) else { panic!() };
        orders.iter().map(|order| order.execution_date).collect::<Vec<_>>()
    };
    assert_eq!(coming(&[13], &[20]), [nov(20)]);
    assert_eq!(coming(&[13], &[]), [nov(13)], "nobody knows");
    assert_eq!(coming(&[13, 20], &[20]), [nov(20), nov(13)], "that one was there before");
}

#[test]
fn only_what_the_new_list_lacks_is_kept_and_only_if_nothing_booked_it() {
    let club = |minor| scheduled(payment("Verein", CLUB, minor), nov(13));
    let kept = |old: Vec<i64>, new: Vec<i64>, prepare: &dyn Fn(&mut Database), day: Date| -> Vec<i64> {
        let mut database = world();
        prepare(&mut database);
        store(&mut database, GIRO, transfers(old.into_iter().map(club).collect()), at(nov(9), 6));
        store(&mut database, GIRO, transfers(new.into_iter().map(club).collect()), at(day, 6));
        let crate::HeldList::Read { orders, .. } = database.held_scheduled_transfers(GIRO) else { panic!() };
        orders.iter().map(|order| order.payment.amount.minor()).collect()
    };
    let nothing = |_: &mut Database| {};
    assert_eq!(kept(vec![1, 2], vec![2], &nothing, nov(13)), [2, 1], "on its day");
    assert_eq!(kept(vec![1], vec![], &nothing, nov(12)), [1], "banks may drop it the evening before");
    assert_eq!(kept(vec![1], vec![], &nothing, nov(11)), [], "earlier: deleted at the bank");
    assert_eq!(kept(vec![1, 1], vec![1], &nothing, nov(14)), [1, 1], "one of two equal ones");
    assert_eq!(kept(vec![1], vec![], &nothing, nov(28)), [1]);
    assert_eq!(kept(vec![1], vec![], &nothing, nov(29)), [], "too late");
    let booked = |database: &mut Database| {
        add(database, tx("Verein", Some(CLUB), -1, nov(13)));
    };
    assert_eq!(kept(vec![1, 1], vec![], &booked, nov(14)), [1], "one entry is one of them");
    let elsewhere = |database: &mut Database| {
        add(database, crate::Transaction { account_id: SAVINGS, ..tx("Verein", Some(CLUB), -1, nov(13)) });
    };
    assert_eq!(kept(vec![1], vec![], &elsewhere, nov(14)), [1], "another account's entry");
}
