/* depot/merge/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::depot::{DepotError, EntryDraft, SecurityDraft, SecurityKind};
use crate::extras::{ExtrasBuilder, Key, RecordBuilder};
use crate::{
    BackendId, BankAccount, ConnectionKind, Decimal, FinTsPinTan, LinkDecision, PriceUnit, SyncBalance, SyncBatch,
    SyncError, SyncSummary, SyncedTransactions, Timestamp, Transaction,
};

const CONNECTION: u64 = 1;
const ISIN: &str = "DE0005140008";
const OTHER_ISIN: &str = "US0378331005";

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn usd(minor: i64) -> Money {
    Money::from_minor(minor, Currency::new("USD").unwrap())
}

fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn units(text: &str) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: dec(text) }
}

fn per_unit(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) }
}

/// A database with a depot (and a checking account without link)
/// linked to connection 1; returns the depot's id.
fn setup() -> (Database, u64) {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
    assert_eq!(connection, CONNECTION);
    let depot = db.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0));
    link(&mut db, depot, "depot");
    (db, depot)
}

fn link(db: &mut Database, account: u64, backend_ref: &str) {
    let remote =
        BankAccount { backend_ref: Some(backend_ref.into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(CONNECTION, &[(remote, LinkDecision::Link(account))]).unwrap();
}

fn security(isin: &str, name: &str) -> SyncSecurity {
    SyncSecurity {
        isin: Some(Isin::new(isin).unwrap()),
        wkn: None,
        name: name.into(),
        type_code: None,
        extras: crate::BankExtras::default(),
    }
}

fn movement(direction: MovementDirection, quantity: &str, settlement: Option<i64>, trade: u32) -> SyncMovement {
    SyncMovement {
        security: security(ISIN, "Example Share"),
        direction,
        indicator: MovementIndicator::Settlement,
        quantity: units(quantity),
        settlement: settlement.map(eur),
        price: None,
        trade_date: Some(day(trade)),
        settlement_date: Some(day(trade + 2)),
        reversal: false,
        narrative: String::new(),
        extras: crate::BankExtras::default(),
    }
}

fn receipt(quantity: &str, settlement: i64, trade: u32) -> SyncMovement {
    movement(MovementDirection::Receipt, quantity, Some(settlement), trade)
}

fn position(isin: &str, name: &str, quantity: &str, value: Option<i64>) -> SyncPosition {
    SyncPosition {
        security: security(isin, name),
        quantity: units(quantity),
        price: None,
        price_date: None,
        market_values: value.map(eur).into_iter().collect(),
        cost_price: None,
        purchase_date: None,
        extras: crate::BankExtras::default(),
    }
}

fn holdings(as_of: u32, total: Option<Money>, positions: Vec<SyncPosition>) -> SyncHoldings {
    SyncHoldings {
        as_of: Some(day(as_of)),
        as_of_minutes: None,
        total_value: total,
        positions,
        complete: true,
        extras: crate::BankExtras::default(),
    }
}

fn batch(account_id: u64) -> SyncBatch {
    SyncBatch {
        connection_id: CONNECTION,
        account_id,
        fetched_at: Timestamp(1_000),
        fetched_on: day(20),
        booked_balance: None,
        available_balance: None,
        balance_details: crate::BankExtras::default(),
        statements: Vec::new(),
        transactions: None,
        holdings: None,
        security_movements: None,
        movements_need_tan: None,
    }
}

fn with_movements(account_id: u64, entries: Vec<SyncMovement>) -> SyncBatch {
    SyncBatch {
        security_movements: Some(SyncedMovements {
            from: day(1),
            to: day(20),
            entries,
            complete: true,
            statements: Vec::new(),
        }),
        ..batch(account_id)
    }
}

fn with_holdings(account_id: u64, holdings: SyncHoldings) -> SyncBatch {
    SyncBatch { holdings: Some(holdings), ..batch(account_id) }
}

fn entries(db: &Database, account_id: u64) -> Vec<&SecurityEntry> {
    db.security_entries(account_id).collect()
}

fn link_of(db: &Database, account_id: u64) -> &crate::AccountLink {
    db.account_links.iter().find(|link| link.account_id == account_id).unwrap()
}

#[test]
fn the_movement_key_is_frozen() {
    let key = movement_key(&receipt("10", 100_500, 4));
    assert_eq!(key, FROZEN_KEY, "stored keys would no longer match: never change the encoding");
}

const FROZEN_KEY: [u8; 16] = [35, 199, 67, 237, 200, 176, 219, 115, 232, 25, 146, 138, 19, 173, 222, 213];

#[test]
fn every_part_of_a_movement_s_content_changes_its_key_but_the_reversal_flag() {
    let base = receipt("10", 100_500, 4);
    let key = movement_key(&base);
    let changed = [
        SyncMovement { security: security(OTHER_ISIN, "Example Share"), ..base.clone() },
        SyncMovement { direction: MovementDirection::Delivery, ..base.clone() },
        SyncMovement { indicator: MovementIndicator::Other, ..base.clone() },
        SyncMovement { quantity: units("11"), ..base.clone() },
        SyncMovement {
            quantity: Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("10") },
            ..base.clone()
        },
        SyncMovement { settlement: Some(eur(100_501)), ..base.clone() },
        SyncMovement { settlement: Some(usd(100_500)), ..base.clone() },
        SyncMovement { settlement: None, ..base.clone() },
        SyncMovement { trade_date: Some(day(5)), ..base.clone() },
        SyncMovement { settlement_date: None, ..base.clone() },
    ];
    for other in changed {
        assert_ne!(movement_key(&other), key, "{other:?}");
    }
    let same = [
        SyncMovement { reversal: true, ..base.clone() },
        SyncMovement { quantity: units("10.000"), ..base.clone() },
        SyncMovement { narrative: "Kauf".into(), price: Some(per_unit("100")), ..base.clone() },
        SyncMovement {
            security: SyncSecurity { name: "Another Name".into(), ..base.security.clone() },
            ..base.clone()
        },
    ];
    for other in same {
        assert_eq!(movement_key(&other), key, "{other:?}");
    }
    let by_name = |name: &str| SyncMovement {
        security: SyncSecurity {
            isin: None,
            wkn: None,
            name: name.into(),
            type_code: None,
            extras: crate::BankExtras::default(),
        },
        ..base.clone()
    };
    assert_eq!(movement_key(&by_name("Example  Share ")), movement_key(&by_name("Example Share")));
}

#[test]
fn movements_read_again_are_not_duplicated_and_identical_ones_are_kept_apart() {
    let (mut db, depot) = setup();
    let first = db
        .apply_sync_batch(with_movements(
            depot,
            vec![receipt("1", 10_000, 4), receipt("2", 20_000, 5), receipt("2", 20_000, 5)],
        ))
        .unwrap();
    assert_eq!(first.new_security_entries, 3);

    // Overlapping: the two identical ones again, and a third and a new one.
    let second = db
        .apply_sync_batch(with_movements(
            depot,
            vec![receipt("2", 20_000, 5), receipt("2", 20_000, 5), receipt("2", 20_000, 5), receipt("3", 30_000, 6)],
        ))
        .unwrap();
    assert_eq!(second.new_security_entries, 2);
    assert_eq!(entries(&db, depot).len(), 5);
    assert_eq!(db.depot_holdings(depot, None).unwrap().values().copied().collect::<Vec<_>>(), [dec("10")]);
}

#[test]
fn an_excluded_bank_entry_stays_excluded_when_read_again() {
    let (mut db, depot) = setup();
    db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4)])).unwrap();
    let id = entries(&db, depot)[0].id;
    db.set_security_entry_counted(id, false).unwrap();

    let summary = db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4)])).unwrap();
    assert_eq!(summary.new_security_entries, 0);
    assert_eq!(entries(&db, depot).len(), 1);
    assert_eq!(db.security_entry(id).unwrap().state, EntryState::Excluded);
}

#[test]
fn a_reversal_marks_the_entry_it_reverses() {
    let (mut db, depot) = setup();
    db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4), receipt("1", 10_000, 4)])).unwrap();
    let reversal = SyncMovement { reversal: true, ..receipt("1", 10_000, 4) };

    let summary = db.apply_sync_batch(with_movements(depot, vec![reversal.clone()])).unwrap();
    assert_eq!((summary.reversed_security_entries, summary.new_security_entries), (1, 0));
    let states: Vec<EntryState> = entries(&db, depot).iter().map(|entry| entry.state).collect();
    assert_eq!(states, [EntryState::Reversed, EntryState::Counted], "one of the two");

    // Read again, with the original: nothing changes.
    let again = db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4), reversal])).unwrap();
    assert_eq!(again, SyncSummary::default());
    assert_eq!(entries(&db, depot).len(), 2);
}

#[test]
fn a_reversal_without_its_original_is_kept_reversed_and_keeps_the_original_away() {
    let (mut db, depot) = setup();
    let reversal = SyncMovement { reversal: true, narrative: "Storno".into(), ..receipt("1", 10_000, 4) };

    let summary = db.apply_sync_batch(with_movements(depot, vec![reversal])).unwrap();
    assert_eq!(summary.reversed_security_entries, 1);
    let stored = entries(&db, depot)[0].clone();
    assert_eq!((stored.state, stored.note.as_deref()), (EntryState::Reversed, Some("Storno")));
    assert_eq!(db.set_security_entry_counted(stored.id, true), Err(crate::depot::DepotError::EntryReversed));

    // The original arrives with an older statement.
    let later = db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4)])).unwrap();
    assert_eq!(later.new_security_entries, 0);
    assert_eq!(entries(&db, depot).len(), 1);
    assert!(db.depot_holdings(depot, None).unwrap().values().all(|quantity| quantity.is_zero()));
}

#[test]
fn a_bank_entry_takes_the_place_of_the_one_manual_entry_it_matches() {
    let (mut db, depot) = setup();
    let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    let payment = db.add_transaction(giro, Transaction { amount: eur(-10_000), ..Transaction::default() }).unwrap();
    let draft = EntryDraft {
        payment: PaymentLink::Chosen(payment),
        note: Some("Monthly plan".into()),
        ..manual_buy(&mut db, "1", 10_000, 1)
    };
    let EntryKind::Buy(mut trade) = draft.kind.clone() else { unreachable!() };
    trade.fees = Some(eur(150));
    trade.price = Some(per_unit("98.5"));
    let manual = db.add_security_entry(depot, EntryDraft { kind: EntryKind::Buy(trade), ..draft }).unwrap();

    // Three days later, with the bank's narrative.
    let bank = SyncMovement { narrative: "Kauf".into(), ..receipt("1", 10_000, 4) };
    let summary = db.apply_sync_batch(with_movements(depot, vec![bank.clone()])).unwrap();
    assert_eq!((summary.absorbed_security_entries, summary.new_security_entries), (1, 0));

    let all = entries(&db, depot);
    assert_eq!(all.len(), 1);
    let entry = all[0];
    assert_eq!(entry.id, manual, "the manual entry's id");
    assert_eq!(entry.source, EntrySource::Bank { key: movement_key(&bank), occurrence: 0 });
    assert_eq!((entry.date, entry.settlement_date), (day(4), Some(day(6))), "the bank's dates");
    assert_eq!(entry.payment, PaymentLink::Chosen(payment));
    assert_eq!(entry.note.as_deref(), Some("Monthly plan"));
    let EntryKind::Buy(trade) = &entry.kind else { panic!("{entry:?}") };
    assert_eq!(
        (trade.fees, trade.price, trade.settlement),
        (Some(eur(150)), Some(per_unit("98.5")), Some(eur(10_000)))
    );

    // Read again: it stays.
    db.apply_sync_batch(with_movements(depot, vec![bank])).unwrap();
    assert_eq!(entries(&db, depot).len(), 1);
}

#[test]
fn ambiguous_matches_keep_every_entry() {
    let (mut db, depot) = setup();
    // Two manual purchases one bank entry fits.
    let first = manual_buy(&mut db, "1", 10_000, 3);
    let first = db.add_security_entry(depot, first).unwrap();
    let second = manual_buy(&mut db, "1", 10_000, 5);
    let second = db.add_security_entry(depot, second).unwrap();
    let summary = db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4)])).unwrap();
    assert_eq!((summary.absorbed_security_entries, summary.new_security_entries), (0, 1));
    let bank = entries(&db, depot)[2].id;
    assert_eq!(db.possible_duplicate_entries(depot), [(first, bank), (second, bank)]);

    // One manual purchase two bank entries fit.
    let (mut db, depot) = setup();
    let manual = manual_buy(&mut db, "1", 10_000, 4);
    db.add_security_entry(depot, manual).unwrap();
    let summary =
        db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 3), receipt("1", 10_000, 5)])).unwrap();
    assert_eq!((summary.absorbed_security_entries, summary.new_security_entries), (0, 2));
    assert_eq!(entries(&db, depot).len(), 3);
}

#[test]
fn only_a_close_and_equal_manual_entry_is_matched() {
    let cases = [
        ("1", 10_000, 4, true),
        ("1", 10_000, 7, true),
        ("1", 10_000, 8, false),
        ("2", 10_000, 4, false),
        ("1", 10_001, 4, false),
    ];
    for (quantity, settlement, bank_day, matches) in cases {
        let (mut db, depot) = setup();
        let manual = manual_buy(&mut db, "1", 10_000, 4);
        db.add_security_entry(depot, manual).unwrap();
        let summary =
            db.apply_sync_batch(with_movements(depot, vec![receipt(quantity, settlement, bank_day)])).unwrap();
        assert_eq!(summary.absorbed_security_entries == 1, matches, "{quantity} {settlement} {bank_day}");
    }
    // A manual entry without an amount matches one with.
    let (mut db, depot) = setup();
    let mut manual = manual_buy(&mut db, "1", 0, 4);
    let EntryKind::Buy(trade) = &mut manual.kind else { unreachable!() };
    trade.settlement = None;
    db.add_security_entry(depot, manual).unwrap();
    let summary = db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 4)])).unwrap();
    assert_eq!(summary.absorbed_security_entries, 1);
    // A sale isn't a purchase.
    let (mut db, depot) = setup();
    let manual = manual_buy(&mut db, "1", 10_000, 4);
    db.add_security_entry(depot, manual).unwrap();
    let sale = movement(MovementDirection::Delivery, "1", Some(10_000), 4);
    let summary = db.apply_sync_batch(with_movements(depot, vec![sale])).unwrap();
    assert_eq!(summary.absorbed_security_entries, 0);
}

/// The manual purchase of the share (added to the database if new).
fn manual_buy(db: &mut Database, quantity: &str, settlement: i64, trade: u32) -> EntryDraft {
    let security_id = match db.securities().iter().find(|s| s.isin.as_ref().is_some_and(|i| i.as_str() == ISIN)) {
        Some(security) => security.id,
        None => db
            .add_security(SecurityDraft {
                isin: Some(Isin::new(ISIN).unwrap()),
                wkn: None,
                name: "My Share".into(),
                currency: None,
                quantity_kind: QuantityKind::Units,
                kind: None,
            })
            .unwrap(),
    };
    EntryDraft {
        security_id,
        date: day(trade),
        settlement_date: None,
        kind: EntryKind::Buy(Trade {
            quantity: units(quantity),
            price: None,
            settlement: Some(eur(settlement)),
            fees: None,
            taxes: None,
        }),
        payment: PaymentLink::Open,
        note: None,
    }
}

#[test]
fn bank_movements_become_entries_by_kind_and_amount() {
    let corporate = SyncMovement {
        indicator: MovementIndicator::CorporateAction,
        narrative: "Kapitalmaßnahme\nSplit 1:4".into(),
        ..receipt("30", 0, 4)
    };
    let cases: Vec<(SyncMovement, EntryKind)> = vec![
        (
            receipt("10", 100_500, 4),
            EntryKind::Buy(Trade {
                quantity: units("10"),
                price: None,
                settlement: Some(eur(100_500)),
                fees: None,
                taxes: None,
            }),
        ),
        (
            // The sign doesn't matter; a fitting price is kept.
            SyncMovement {
                price: Some(per_unit("130")),
                ..movement(MovementDirection::Delivery, "12", Some(-150_250), 4)
            },
            EntryKind::Sell(Trade {
                quantity: units("12"),
                price: Some(per_unit("130")),
                settlement: Some(eur(150_250)),
                fees: None,
                taxes: None,
            }),
        ),
        (
            movement(MovementDirection::Receipt, "5", None, 4),
            EntryKind::TransferIn { quantity: units("5"), cost: None },
        ),
        (movement(MovementDirection::Delivery, "5", None, 4), EntryKind::TransferOut { quantity: units("5") }),
        (corporate, EntryKind::TransferIn { quantity: units("30"), cost: None }),
        (
            // An amount in another currency: still a purchase, cost unknown.
            SyncMovement { settlement: Some(usd(100_000)), ..receipt("10", 0, 4) },
            EntryKind::Buy(Trade { quantity: units("10"), price: None, settlement: None, fees: None, taxes: None }),
        ),
        (
            SyncMovement {
                indicator: MovementIndicator::Lending,
                ..movement(MovementDirection::Delivery, "5", Some(10), 4)
            },
            EntryKind::TransferOut { quantity: units("5") },
        ),
    ];
    for (bank, expected) in cases {
        let (mut db, depot) = setup();
        let summary = db.apply_sync_batch(with_movements(depot, vec![bank.clone()])).unwrap();
        assert_eq!(summary.new_security_entries, 1, "{bank:?}");
        let entry = entries(&db, depot)[0];
        assert_eq!(entry.kind, expected, "{bank:?}");
        assert_eq!(entry.state, EntryState::Counted);
    }

    let (mut db, depot) = setup();
    let corporate = SyncMovement {
        indicator: MovementIndicator::CorporateAction,
        narrative: "  Kapitalmaßnahme\nSplit 1:4\u{7} ".into(),
        ..receipt("30", 0, 4)
    };
    db.apply_sync_batch(with_movements(depot, vec![corporate])).unwrap();
    assert_eq!(entries(&db, depot)[0].note.as_deref(), Some("Kapitalmaßnahme\nSplit 1:4"));
}

#[test]
fn movements_that_cannot_be_used_are_skipped_and_counted_but_dont_hold_the_range_back() {
    let (mut db, depot) = setup();
    let bond = SyncMovement {
        quantity: Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("1000") },
        ..receipt("1", 10_000, 4)
    };
    let unusable = vec![
        receipt("0", 10_000, 4),
        receipt("-1", 10_000, 4),
        SyncMovement { trade_date: None, settlement_date: None, ..receipt("1", 10_000, 4) },
        SyncMovement {
            security: SyncSecurity {
                isin: None,
                wkn: None,
                name: " \t".into(),
                type_code: None,
                extras: crate::BankExtras::default(),
            },
            ..receipt("1", 1, 4)
        },
        receipt("1", 10_000, 4),
        // The share is held in units: not as a nominal amount.
        bond,
    ];
    let summary = db.apply_sync_batch(with_movements(depot, unusable)).unwrap();
    assert_eq!((summary.new_security_entries, summary.skipped_security_movements), (1, 5));
    // They would be skipped again on every sync: holding the range back
    // would make it grow until the bank asks for a TAN every time.
    assert_eq!(link_of(&db, depot).depot_synced_through, Some(day(20)), "a complete read");

    // Only the settlement date: it is the trade date too; a settlement
    // before the trade is dropped.
    let (mut db, depot) = setup();
    let movements = vec![
        SyncMovement { trade_date: None, ..receipt("1", 10_000, 4) },
        SyncMovement { settlement_date: Some(day(2)), ..receipt("2", 10_000, 4) },
    ];
    db.apply_sync_batch(with_movements(depot, movements)).unwrap();
    let dates: Vec<(Date, Option<Date>)> = entries(&db, depot).iter().map(|e| (e.date, e.settlement_date)).collect();
    assert_eq!(dates, [(day(6), Some(day(6))), (day(4), None)]);
    assert_eq!(link_of(&db, depot).depot_synced_through, Some(day(20)));
}

#[test]
fn only_a_complete_read_of_the_movements_advances_the_sync_progress() {
    let (mut db, depot) = setup();
    let incomplete = SyncBatch {
        security_movements: Some(SyncedMovements {
            from: day(1),
            to: day(15),
            entries: vec![receipt("1", 10_000, 4)],
            complete: false,
            statements: Vec::new(),
        }),
        ..batch(depot)
    };
    let summary = db.apply_sync_batch(incomplete).unwrap();
    assert_eq!(summary.new_security_entries, 1, "what was read is kept");
    assert_eq!(link_of(&db, depot).depot_synced_through, None);
    assert_eq!(link_of(&db, depot).synced_through, None);

    db.apply_sync_batch(with_movements(depot, vec![])).unwrap();
    assert_eq!(link_of(&db, depot).depot_synced_through, Some(day(20)));

    let backwards = SyncBatch {
        security_movements: Some(SyncedMovements {
            from: day(5),
            to: day(4),
            entries: vec![],
            complete: true,
            statements: Vec::new(),
        }),
        ..batch(depot)
    };
    assert_eq!(db.apply_sync_batch(backwards), Err(SyncError::InvalidRange));
}

#[test]
fn a_statement_of_holdings_becomes_the_depot_s_snapshot_and_balance() {
    let (mut db, depot) = setup();
    let mut share = position(ISIN, "Example Share", "3", None);
    share.price = Some(per_unit("125.40"));
    share.cost_price = Some(per_unit("121"));
    share.purchase_date = Some(day(2));
    share.price_date = Some(day(18));
    let fund = position(OTHER_ISIN, "World UCITS ETF", "1.5", Some(20_000));
    let summary =
        db.apply_sync_batch(with_holdings(depot, holdings(19, Some(eur(57_620)), vec![share, fund]))).unwrap();

    assert_eq!((summary.holdings, summary.balance), (HoldingsUpdate::Recorded, BalanceUpdate::Updated));
    let snapshot = db.depot_snapshots(depot)[0].clone();
    assert_eq!((snapshot.as_of, snapshot.total, snapshot.incomplete), (day(19), Some(eur(57_620)), false));
    assert_eq!(snapshot.positions[0].value, Some(eur(37_620)), "3 × 125,40");
    assert_eq!(snapshot.positions[0].price_date, Some(day(18)));
    assert_eq!(snapshot.positions[0].bank_cost_price, Some(per_unit("121")));
    assert_eq!(snapshot.positions[0].bank_purchase_date, Some(day(2)));
    assert_eq!(snapshot.positions[1].value, Some(eur(20_000)));
    let account = db.account(depot).unwrap();
    assert_eq!((account.balance, account.balance_date), (eur(57_620), Some(day(19))));

    let securities = db.securities();
    assert_eq!(securities.len(), 2);
    assert_eq!((securities[1].kind, securities[1].kind_source), (SecurityKind::Etf, KindSource::Guessed));
}

#[test]
fn without_the_bank_s_total_the_positions_add_up_only_if_all_are_known() {
    let cases = [
        (vec![("3", Some(30_000)), ("1", Some(5_000))], true, Some(eur(35_000)), BalanceUpdate::Updated),
        (vec![("3", Some(30_000)), ("1", None)], true, None, BalanceUpdate::NotReported),
        (vec![("3", Some(30_000))], false, None, BalanceUpdate::NotReported),
    ];
    for (positions, complete, total, balance) in cases {
        let (mut db, depot) = setup();
        let positions = positions
            .into_iter()
            .zip([ISIN, OTHER_ISIN])
            .map(|((quantity, value), isin)| position(isin, "Share", quantity, value))
            .collect();
        let statement = SyncHoldings { complete, ..holdings(19, None, positions) };
        let summary = db.apply_sync_batch(with_holdings(depot, statement)).unwrap();
        assert_eq!(db.depot_snapshots(depot)[0].total, total);
        assert_eq!(summary.balance, balance);
        let expected = if complete { HoldingsUpdate::Recorded } else { HoldingsUpdate::Incomplete };
        assert_eq!(summary.holdings, expected);
    }
}

#[test]
fn a_total_in_another_currency_or_of_an_older_day_leaves_the_balance() {
    let (mut db, depot) = setup();
    let summary = db.apply_sync_batch(with_holdings(depot, holdings(19, Some(usd(1_000)), vec![]))).unwrap();
    assert_eq!(summary.balance, BalanceUpdate::CurrencyMismatch);
    assert_eq!(db.account(depot).unwrap().balance, eur(0));

    db.apply_sync_batch(with_holdings(depot, holdings(19, Some(eur(2_000)), vec![]))).unwrap();
    let older = db.apply_sync_batch(with_holdings(depot, holdings(10, Some(eur(1_000)), vec![]))).unwrap();
    assert_eq!(older.balance, BalanceUpdate::Outdated);
    let account = db.account(depot).unwrap();
    assert_eq!((account.balance, account.balance_date), (eur(2_000), Some(day(19))));
    assert_eq!(db.depot_snapshots(depot).len(), 2, "the older one is history");

    // A statement day after the fetch isn't believed.
    db.apply_sync_batch(with_holdings(depot, holdings(25, Some(eur(3_000)), vec![]))).unwrap();
    assert_eq!(db.account(depot).unwrap().balance_date, Some(day(20)));
}

#[test]
fn a_cash_balance_or_transactions_never_change_a_depot() {
    let (mut db, depot) = setup();
    db.apply_sync_batch(with_holdings(depot, holdings(19, Some(eur(2_000)), vec![]))).unwrap();
    let cash = SyncBatch {
        booked_balance: Some(SyncBalance { amount: eur(0), date: Some(day(20)) }),
        available_balance: Some(SyncBalance { amount: eur(0), date: Some(day(20)) }),
        transactions: Some(SyncedTransactions {
            from: day(1),
            to: day(20),
            entries: vec![Transaction { amount: eur(5), booking_date: day(3), ..Transaction::default() }],
            complete: true,
            pending: crate::PendingReport::WithBooked,
            pending_list_failure: None,
            unreadable: false,
        }),
        ..batch(depot)
    };
    let summary = db.apply_sync_batch(cash).unwrap();
    assert_eq!((summary.balance, summary.new_transactions), (BalanceUpdate::NotReported, 0));
    let account = db.account(depot).unwrap();
    assert_eq!((account.balance, account.available_balance), (eur(2_000), None));
    assert!(db.transactions.is_empty());
    assert_eq!(link_of(&db, depot).synced_through, None);
}

#[test]
fn positions_listed_twice_are_added_up_and_unusable_ones_skipped() {
    let (mut db, depot) = setup();
    let positions = vec![
        position(ISIN, "Example Share", "2", Some(20_000)),
        position(ISIN, "Example Share", "1", Some(10_000)),
        position(OTHER_ISIN, "Other", "0", Some(0)),
    ];
    let summary = db.apply_sync_batch(with_holdings(depot, holdings(19, Some(eur(30_000)), positions))).unwrap();
    assert_eq!(summary.holdings, HoldingsUpdate::Incomplete, "the empty one was skipped");
    let snapshot = db.depot_snapshots(depot)[0];
    assert_eq!(snapshot.positions.len(), 1);
    assert_eq!((snapshot.positions[0].quantity, snapshot.positions[0].value), (units("3"), Some(eur(30_000))));
    assert!(snapshot.incomplete);
}

#[test]
fn the_bank_s_securities_join_those_stored() {
    let (mut db, depot) = setup();
    let named = db
        .add_security(SecurityDraft {
            isin: None,
            wkn: None,
            name: "Example Share".into(),
            currency: None,
            quantity_kind: QuantityKind::Units,
            kind: Some(SecurityKind::Stock),
        })
        .unwrap();
    let with_wkn = SyncSecurity {
        isin: Some(Isin::new(ISIN).unwrap()),
        wkn: Some(Wkn::new("514000").unwrap()),
        name: "EXAMPLE SHARE  AG".into(),
        type_code: Some(format!("  A{}\u{1}", "x".repeat(40))),
        extras: crate::BankExtras::default(),
    };
    let mut share = position(ISIN, "", "1", None);
    share.security = SyncSecurity { name: "example share".into(), ..with_wkn.clone() };
    db.apply_sync_batch(with_holdings(depot, holdings(19, None, vec![share]))).unwrap();

    // Found by its (unique) name; identifiers filled in, name and kind kept.
    let security = db.security(named).unwrap().clone();
    assert_eq!(db.securities().len(), 1);
    assert_eq!(
        (security.isin.as_ref().map(Isin::as_str), security.wkn.as_ref().map(Wkn::as_str)),
        (Some(ISIN), Some("514000"))
    );
    assert_eq!(
        (security.name.as_str(), security.kind, security.kind_source),
        ("Example Share", SecurityKind::Stock, KindSource::User)
    );
    let code = security.bank_type_code.unwrap();
    assert_eq!(code.chars().count(), MAX_BANK_TYPE_CODE_CHARS);
    assert!(code.starts_with("Ax") && !code.chars().any(char::is_control));

    // Found by WKN alone; a new one without a name is named by its ISIN.
    let by_wkn = SyncSecurity { isin: None, ..with_wkn };
    let mut again = position(ISIN, "", "1", None);
    again.security = by_wkn;
    let nameless = position(OTHER_ISIN, "  ", "1", None);
    db.apply_sync_batch(with_holdings(depot, holdings(20, None, vec![again, nameless]))).unwrap();
    assert_eq!(db.securities().len(), 2);
    assert_eq!(db.securities()[1].name, OTHER_ISIN);
    assert_eq!(db.depot_snapshots(depot)[1].positions[0].security_id, named);
}

#[test]
fn what_the_user_may_change_of_a_reported_security_keeps_the_next_sync_from_adding_it_again() {
    let (mut db, depot) = setup();
    db.apply_sync_batch(with_holdings(depot, holdings(19, None, vec![position(ISIN, "Example Share", "1", None)])))
        .unwrap();
    let id = db.securities()[0].id;
    let draft = |isin: &str, wkn: &str, name: &str| SecurityDraft {
        isin: Some(Isin::new(isin).unwrap()),
        wkn: Some(Wkn::new(wkn).unwrap()),
        name: name.into(),
        currency: None,
        quantity_kind: QuantityKind::Units,
        kind: None,
    };
    assert_eq!(db.update_security(id, draft(OTHER_ISIN, "514000", "Example")), Err(DepotError::BankIdentifierLocked));
    assert_eq!(db.update_security(id, draft(ISIN, "514000", "My Share")), Ok(()));

    db.apply_sync_batch(with_holdings(depot, holdings(20, None, vec![position(ISIN, "Example Share", "2", None)])))
        .unwrap();
    assert_eq!(db.securities().len(), 1);
    assert_eq!(db.depot_snapshots(depot)[1].positions[0].security_id, id);
    let security = db.security(id).unwrap();
    assert_eq!((security.name.as_str(), security.wkn.as_ref().map(Wkn::as_str)), ("My Share", Some("514000")));
}

#[test]
fn an_account_without_transactions_becomes_a_depot_and_one_with_does_not() {
    let (mut db, _) = setup();
    let empty = db.add_account("Bank", "Unknown".into(), AccountType::Checking, eur(0));
    link(&mut db, empty, "empty");
    let held = vec![position(ISIN, "Example Share", "1", Some(1_000))];
    let summary = db.apply_sync_batch(with_holdings(empty, holdings(19, Some(eur(1_000)), held))).unwrap();
    assert!(summary.converted_to_depot);
    assert_eq!(summary.holdings, HoldingsUpdate::Recorded);
    let account = db.account(empty).unwrap();
    assert_eq!((account.account_type, account.balance), (AccountType::Depot, eur(1_000)));

    let used = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(500));
    link(&mut db, used, "used");
    db.add_transaction(used, Transaction { amount: eur(5), ..Transaction::default() }).unwrap();
    let summary = db
        .apply_sync_batch(SyncBatch {
            security_movements: Some(SyncedMovements {
                from: day(1),
                to: day(20),
                entries: vec![receipt("1", 1, 4)],
                complete: true,
                statements: Vec::new(),
            }),
            ..with_holdings(used, holdings(19, Some(eur(1_000)), vec![position(ISIN, "Example Share", "1", None)]))
        })
        .unwrap();
    assert!(!summary.converted_to_depot);
    assert_eq!((summary.holdings, summary.new_security_entries), (HoldingsUpdate::NotADepot, 0));
    let account = db.account(used).unwrap();
    assert_eq!((account.account_type, account.balance), (AccountType::Checking, eur(505)), "as it was");
    assert!(db.depot_snapshots(used).is_empty() && entries(&db, used).is_empty());
    assert_eq!(link_of(&db, used).depot_synced_through, None);
}

#[test]
fn after_a_sync_the_balance_is_the_valuation() {
    let (mut db, depot) = setup();
    for (day_of, total) in [(10, 1_000), (19, 2_000), (12, 1_500)] {
        db.apply_sync_batch(with_holdings(depot, holdings(day_of, Some(eur(total)), vec![]))).unwrap();
        let valuation = db.depot_valuation(depot).unwrap();
        let account = db.account(depot).unwrap();
        assert_eq!((account.balance, account.balance_date), (valuation.total.unwrap(), Some(valuation.as_of)));
    }
}

#[test]
fn an_empty_statement_converts_no_account() {
    // The reported trap: an empty snapshot was all there was of a
    // conversion, and it kept the account a depot for good.
    let (mut db, _) = setup();
    let empty = db.add_account("Bank", "Unknown".into(), AccountType::Checking, eur(0));
    link(&mut db, empty, "empty");
    let batch = SyncBatch {
        security_movements: Some(SyncedMovements {
            from: day(1),
            to: day(20),
            entries: vec![],
            complete: true,
            statements: Vec::new(),
        }),
        ..with_holdings(empty, holdings(19, Some(eur(0)), vec![]))
    };

    let summary = db.apply_sync_batch(batch).unwrap();

    assert!(!summary.converted_to_depot);
    assert_eq!(summary.holdings, HoldingsUpdate::NotFetched, "nothing recorded");
    assert_eq!(db.account(empty).unwrap().account_type, AccountType::Checking);
    assert!(db.depot_snapshots(empty).is_empty());
    assert_eq!(link_of(&db, empty).depot_synced_through, None);

    let converted = db.apply_sync_batch(with_movements(empty, vec![receipt("1", 100, 4)])).unwrap();
    assert!(converted.converted_to_depot, "a movement is evidence");
}

#[test]
fn a_movement_without_cash_is_a_transfer_not_a_trade_at_no_cost() {
    let (mut db, depot) = setup();
    let delivered = movement(MovementDirection::Delivery, "2", Some(0), 5);

    db.apply_sync_batch(with_movements(depot, vec![receipt("3", 0, 4), delivered])).unwrap();

    let kinds: Vec<&EntryKind> = entries(&db, depot).iter().map(|entry| &entry.kind).collect();
    assert_eq!(
        kinds,
        [&EntryKind::TransferIn { quantity: units("3"), cost: None }, &EntryKind::TransferOut { quantity: units("2") }]
    );
}

#[test]
fn a_merge_that_would_make_the_holdings_uncomputable_is_undone_completely() {
    let (mut db, depot) = setup();
    db.apply_sync_batch(with_movements(depot, vec![receipt("2", 200, 2)])).unwrap();
    let share = entries(&db, depot)[0].security_id;
    let manual = db
        .add_security_entry(
            depot,
            EntryDraft {
                security_id: share,
                date: day(4),
                settlement_date: None,
                kind: EntryKind::Buy(Trade {
                    quantity: units("1"),
                    price: None,
                    settlement: None,
                    fees: Some(eur(150)),
                    taxes: None,
                }),
                payment: PaymentLink::Open,
                note: Some("mine".into()),
            },
        )
        .unwrap();
    let before = db.security_entries.clone();
    let counters = (db.next_ids.security_entry, db.next_ids.security);
    let securities = db.securities().len();
    let huge = SyncMovement { security: security(OTHER_ISIN, "Other Share"), ..receipt("9000000000000000000", 1, 6) };
    let batch = vec![
        // Would take the place of the manual entry.
        receipt("1", 100, 4),
        // Reverses the stored one.
        SyncMovement { reversal: true, ..receipt("2", 200, 2) },
        huge.clone(),
        SyncMovement { narrative: "again".into(), ..huge },
    ];

    let summary = db.apply_sync_batch(with_movements(depot, batch)).unwrap();

    assert_eq!(db.security_entries, before, "every entry as it was, the manual one ({manual}) too");
    assert_eq!((db.next_ids.security_entry, db.next_ids.security), counters);
    assert_eq!(db.securities().len(), securities, "the security only the undone entries used is gone");
    let counts = (
        summary.new_security_entries,
        summary.absorbed_security_entries,
        summary.reversed_security_entries,
        summary.skipped_security_movements,
    );
    assert_eq!(counts, (0, 0, 0, 4), "nothing of it counts as taken");
}

#[test]
fn many_new_securities_merge_quickly_among_many_stored_ones() {
    let (mut db, depot) = setup();
    for index in 0..9_000 {
        let id = index + 1;
        db.securities.push(crate::depot::Security {
            id,
            isin: None,
            wkn: None,
            name: format!("Stored Security {index}"),
            currency: None,
            quantity_kind: QuantityKind::Units,
            kind: SecurityKind::Unknown,
            kind_source: KindSource::Guessed,
            bank_type_code: None,
            extras: BankExtras::default(),
        });
    }
    let positions: Vec<SyncPosition> = (0..MAX_SNAPSHOT_POSITIONS)
        .map(|index| SyncPosition {
            security: SyncSecurity {
                isin: None,
                wkn: None,
                name: format!("New Security {index}"),
                type_code: None,
                extras: crate::BankExtras::default(),
            },
            ..position(ISIN, "", "1", Some(100))
        })
        .collect();

    let started = std::time::Instant::now();
    let summary = db.apply_sync_batch(with_holdings(depot, holdings(19, None, positions))).unwrap();
    let elapsed = started.elapsed();

    assert_eq!(summary.holdings, HoldingsUpdate::Recorded);
    assert_eq!(db.securities().len(), 9_000 + MAX_SNAPSHOT_POSITIONS);
    let ids: std::collections::HashSet<u64> = db.securities().iter().map(|security| security.id).collect();
    assert_eq!(ids.len(), db.securities().len(), "unique ids");
    let limit = if cfg!(debug_assertions) { 3 } else { 1 };
    assert!(elapsed.as_secs() < limit, "merged in {elapsed:?}");
}

#[test]
fn a_bank_security_is_found_by_its_identifiers_once_it_has_them() {
    let (mut db, depot) = setup();
    let named = SyncPosition {
        security: SyncSecurity {
            isin: None,
            wkn: None,
            name: "Example Share".into(),
            type_code: None,
            extras: crate::BankExtras::default(),
        },
        ..position(ISIN, "", "1", None)
    };
    let with_isin = position(ISIN, "Example Share", "1", None);
    let by_isin_only = position(ISIN, "Renamed by the bank", "1", None);

    db.apply_sync_batch(with_holdings(depot, holdings(10, None, vec![named]))).unwrap();
    db.apply_sync_batch(with_holdings(depot, holdings(11, None, vec![with_isin]))).unwrap();
    db.apply_sync_batch(with_holdings(depot, holdings(12, None, vec![by_isin_only]))).unwrap();

    assert_eq!(db.securities().len(), 1, "found by name, then by the ISIN it got");
    assert_eq!(db.securities()[0].isin.as_ref().map(Isin::as_str), Some(ISIN));
}

// -- What the bank says beyond the fields ----------------------------------------

fn said(set: impl FnOnce(&mut ExtrasBuilder)) -> BankExtras {
    let mut extras = BankExtras::builder();
    set(&mut extras);
    extras.build()
}

fn record(set: impl FnOnce(&mut RecordBuilder)) -> Record {
    let mut record = Record::builder();
    set(&mut record);
    record.build().unwrap()
}

fn amount_record(money: Money) -> Record {
    record(|record| _ = record.put(keys::AMOUNT, ExactAmount::of(money)))
}

fn amounts(extras: &BankExtras, key: Key<[Record]>) -> Vec<Money> {
    extras.records(key).iter().map(|record| record.get(keys::AMOUNT).unwrap().to_money().unwrap()).collect()
}

fn blocked(quantity: &str) -> Record {
    record(|part| _ = part.put(keys::SUB_BALANCE_KIND, 1).quantity(&units(quantity)))
}

fn statement(extras: BankExtras) -> crate::BankStatement {
    crate::BankStatement { day: Some(day(20)), extras }
}

#[test]
fn a_statement_of_holdings_keeps_all_the_bank_says() {
    let (mut db, depot) = setup();
    let mut share = position(ISIN, "Example Share", "10", Some(100_000));
    share.market_values = vec![usd(106_000), eur(100_000), eur(99_999)];
    share.extras = said(|extras| _ = extras.put(keys::ACCRUED_DAYS, 12));
    share.security.extras = said(|extras| _ = extras.text(keys::ISSUER_COUNTRY, "DE"));
    let mut pending = position(OTHER_ISIN, "Other Share", "-3", Some(-30_000));
    pending.price = Some(per_unit("100"));
    pending.extras =
        said(|extras| _ = extras.put(keys::PRICE_KIND, 2).records(keys::SUB_BALANCES, vec![blocked("-3")]));
    let statement = SyncHoldings {
        extras: said(|extras| _ = extras.text(keys::STATEMENT_NUMBER, "7").put(keys::RECORDS_LEFT_OUT, 1)),
        ..holdings(20, None, vec![share, pending])
    };

    let summary = db.apply_sync_batch(with_holdings(depot, statement)).unwrap();

    assert_eq!(summary.holdings, HoldingsUpdate::Incomplete);
    let snapshot = db.depot_snapshots(depot)[0];
    let [counted] = &snapshot.positions[..] else { panic!("{snapshot:?}") };
    assert_eq!(counted.value, Some(eur(100_000)));
    assert_eq!(counted.extras.get(keys::ACCRUED_DAYS), Some(12));
    assert_eq!(amounts(&counted.extras, keys::MARKET_VALUES), [usd(106_000), eur(99_999)], "but the one in the field");
    let security = db.security(counted.security_id).unwrap();
    assert_eq!(security.extras.text(keys::ISSUER_COUNTRY), Some("DE"));

    let extras = &snapshot.extras;
    assert_eq!((extras.text(keys::STATEMENT_NUMBER), extras.get(keys::RECORDS_LEFT_OUT)), (Some("7"), Some(1)));
    let [uncounted] = extras.records(keys::UNCOUNTED_POSITIONS) else { panic!("{extras:?}") };
    assert_eq!((uncounted.text(keys::ISIN), uncounted.text(keys::NAME)), (Some(OTHER_ISIN), Some("Other Share")));
    assert_eq!(uncounted.get(keys::UNITS), Some(dec("-3")));
    assert_eq!(uncounted.get(keys::AMOUNT), ExactAmount::of(eur(-30_000)));
    assert_eq!((uncounted.get(keys::PRICE), uncounted.get(keys::PRICE_KIND)), (ExactAmount::of(eur(10_000)), Some(2)));
    let parts: Vec<_> = extras.nested(keys::SUB_BALANCES, 1).map(|part| part.get(keys::UNITS)).collect();
    assert_eq!(parts, [Some(dec("-3"))]);
}

#[test]
fn uncounted_positions_join_those_the_backend_left_out() {
    let (mut db, depot) = setup();
    let unread = record(|position| _ = position.text(keys::NAME, "Unknown Bond"));
    let part = record(|part| _ = part.put(keys::SUB_BALANCE_KIND, 1));
    let of_unread = said(|extras| _ = extras.records(keys::SUB_BALANCES, vec![part])).lists_of(1);
    let mut short = position(ISIN, "Example Share", "-1", None);
    short.extras = said(|extras| _ = extras.records(keys::SUB_BALANCES, vec![blocked("-1")]));
    let statement = SyncHoldings {
        extras: said(|extras| {
            extras.records(keys::UNCOUNTED_POSITIONS, vec![unread]).records(keys::NESTED, of_unread);
        }),
        ..holdings(20, None, vec![short])
    };

    db.apply_sync_batch(with_holdings(depot, statement)).unwrap();

    let extras = &db.depot_snapshots(depot)[0].extras;
    let names: Vec<_> = extras.records(keys::UNCOUNTED_POSITIONS).iter().map(|r| r.text(keys::NAME)).collect();
    assert_eq!(names, [Some("Unknown Bond"), Some("Example Share")]);
    let units_of =
        |owner| extras.nested(keys::SUB_BALANCES, owner).map(|part| part.get(keys::UNITS)).collect::<Vec<_>>();
    assert_eq!((units_of(1), units_of(2)), (vec![None], vec![Some(dec("-1"))]));
    assert_eq!(extras.check(crate::extras::Scope::Holdings), Ok(()), "the same form as the backend's");
}

#[test]
fn a_position_listed_twice_keeps_the_parts_of_both_and_adds_up_their_interest() {
    let (mut db, depot) = setup();
    let listed = |quantity: &str, interest: i64, parts: Vec<Record>| {
        let mut share = position(ISIN, "Example Share", quantity, Some(10_000));
        share.market_values.push(usd(11_000));
        share.extras = said(|extras| {
            extras
                .put(keys::ACCRUED_DAYS, 12)
                .records(keys::ACCRUED_INTEREST, vec![amount_record(eur(interest))])
                .records(keys::SUB_BALANCES, parts);
        });
        share
    };
    let positions = vec![listed("10", 150, vec![]), listed("5", 70, vec![blocked("5")])];

    db.apply_sync_batch(with_holdings(depot, holdings(20, None, positions))).unwrap();

    let [share] = &db.depot_snapshots(depot)[0].positions[..] else { panic!() };
    assert_eq!((share.quantity.value, share.value), (dec("15"), Some(eur(20_000))));
    assert_eq!(amounts(&share.extras, keys::ACCRUED_INTEREST), [eur(220)]);
    assert_eq!(amounts(&share.extras, keys::MARKET_VALUES), [usd(22_000)]);
    let parts: Vec<_> = share
        .extras
        .records(keys::SUB_BALANCES)
        .iter()
        .map(|p| (p.get(keys::SUB_BALANCE_KIND), p.get(keys::UNITS)))
        .collect();
    assert_eq!(parts, [(Some(13), Some(dec("10"))), (Some(1), Some(dec("5")))]);
}

/// Two banks tell different things about the same security: what one of
/// them doesn't mention isn't gone.
#[test]
fn a_security_keeps_the_last_word_about_each_of_its_terms() {
    let (mut db, depot) = setup();
    let mut sync = |extras: BankExtras| {
        let mut bond = position(ISIN, "Example Bond", "10", Some(100_000));
        bond.security.extras = extras;
        db.apply_sync_batch(with_holdings(depot, holdings(20, None, vec![bond]))).unwrap();
        db.securities()[0].extras.clone()
    };
    sync(said(|e| _ = e.text(keys::ISSUER_COUNTRY, "DE").put(keys::INTEREST_RATE, dec("4.25"))));
    let extras = sync(said(|e| _ = e.put(keys::INTEREST_RATE, dec("4.5")).put(keys::MATURITY, day(28))));
    assert_eq!((extras.get(keys::INTEREST_RATE), extras.get(keys::MATURITY)), (Some(dec("4.5")), Some(day(28))));
    assert_eq!(extras.text(keys::ISSUER_COUNTRY), Some("DE"));
    assert_eq!(sync(BankExtras::default()), extras, "a bank that says nothing changes nothing");
}

#[test]
fn an_entry_keeps_what_it_has_no_field_for() {
    let (mut db, depot) = setup();
    let abroad = SyncMovement { settlement: Some(usd(-100_000)), ..receipt("10", 0, 4) };
    let corporate = SyncMovement {
        indicator: MovementIndicator::CorporateAction,
        price: Some(per_unit("98.5")),
        settlement_date: Some(day(2)),
        ..receipt("4", 5_000, 5)
    };
    db.apply_sync_batch(with_movements(depot, vec![receipt("1", 10_000, 3), abroad, corporate])).unwrap();

    let [plain, abroad, corporate] = entries(&db, depot)[..] else { panic!() };
    assert_eq!(plain.extras, said(|e| _ = e.put(keys::MOVEMENT_KIND, 1)), "its fields say the rest");
    let EntryKind::Buy(trade) = &abroad.kind else { panic!("{abroad:?}") };
    assert_eq!(trade.settlement, None, "nothing is converted");
    assert_eq!(abroad.extras.get(keys::SETTLEMENT), ExactAmount::of(usd(-100_000)));
    assert!(matches!(corporate.kind, EntryKind::TransferIn { cost: None, .. }));
    assert_eq!(corporate.extras.get(keys::MOVEMENT_KIND), Some(2));
    assert_eq!(corporate.extras.get(keys::SETTLEMENT), ExactAmount::of(eur(5_000)));
    assert_eq!(corporate.extras.get(keys::PRICE), ExactAmount::of(eur(9_850)));
    assert_eq!(corporate.settlement_date, None, "before the trade");
    assert_eq!(corporate.extras.get(keys::SETTLED_AT).map(|at| at.date), Some(day(2)));
}

/// A statement gives the price of its own day: read again, a movement nobody
/// edited has no price of the bank beside its own.
#[test]
fn a_price_that_moved_since_is_not_the_banks_beside_the_entrys() {
    let (mut db, depot) = setup();
    let bought = |price: &str| SyncMovement { price: Some(per_unit(price)), ..receipt("10", 100_500, 4) };
    db.apply_sync_batch(with_movements(depot, vec![bought("100")])).unwrap();
    db.security_entries[0].extras = BankExtras::default();

    db.apply_sync_batch(with_movements(depot, vec![bought("117.5")])).unwrap();

    let [entry] = entries(&db, depot)[..] else { panic!() };
    assert_eq!((entry.extras.get(keys::PRICE), entry.extras.get(keys::PRICE_PERCENT)), (None, None));
}

/// The price the user gives a bank entry stands beside the bank's, as long
/// as it is another one.
#[test]
fn the_banks_price_is_kept_beside_the_users() {
    let (mut db, depot) = setup();
    let bought = SyncMovement { price: Some(per_unit("100")), ..receipt("10", 100_500, 4) };
    db.apply_sync_batch(with_movements(depot, vec![bought])).unwrap();
    let edit = |db: &mut Database, price: &str| {
        let entry = db.security_entries[0].clone();
        let EntryKind::Buy(trade) = entry.kind.clone() else { panic!() };
        let draft = EntryDraft {
            security_id: entry.security_id,
            date: entry.date,
            settlement_date: entry.settlement_date,
            kind: EntryKind::Buy(Trade { price: Some(per_unit(price)), ..trade }),
            payment: entry.payment,
            note: entry.note.clone(),
        };
        db.update_security_entry(entry.id, draft).unwrap();
        db.security_entries[0].extras.get(keys::PRICE)
    };

    assert_eq!(edit(&mut db, "99"), ExactAmount::of(eur(10_000)));
    assert_eq!(edit(&mut db, "98"), ExactAmount::of(eur(10_000)), "still the bank's");
    assert_eq!(edit(&mut db, "100"), None, "the same again");
}

/// What 0.0.2 stored lacks all of it; the next sync reads the last 90 days
/// again. What the user changed stays, and so do the figures.
#[test]
fn an_entry_read_again_learns_what_it_lacks() {
    let (mut db, depot) = setup();
    let bank = |days: i64| SyncMovement {
        price: Some(per_unit("100")),
        narrative: "Kauf".into(),
        extras: said(|e| _ = e.put(keys::ACCRUED_DAYS, days).text(keys::PRICE_MARKET, "XETR")),
        ..receipt("10", 100_500, 4)
    };
    let other = SyncMovement { extras: BankExtras::default(), ..receipt("1", 10_000, 5) };
    db.apply_sync_batch(with_movements(depot, vec![bank(3), other.clone()])).unwrap();
    for entry in &mut db.security_entries {
        entry.extras = BankExtras::default();
    }
    let edited = db.security_entries[0].clone();
    let EntryKind::Buy(trade) = edited.kind.clone() else { panic!() };
    let draft = EntryDraft {
        security_id: edited.security_id,
        date: edited.date,
        settlement_date: edited.settlement_date,
        kind: EntryKind::Buy(Trade { price: Some(per_unit("99")), ..trade }),
        payment: edited.payment,
        note: Some("Mine".into()),
    };
    db.update_security_entry(edited.id, draft).unwrap();
    db.set_security_entry_counted(db.security_entries[1].id, false).unwrap();
    let before = db.clone();

    let summary = db.apply_sync_batch(with_movements(depot, vec![bank(3), other.clone()])).unwrap();

    assert_eq!((summary.new_security_entries, summary.completed_security_entries), (0, 2));
    let [edited, excluded] = entries(&db, depot)[..] else { panic!() };
    let without_extras = |entry: &SecurityEntry| SecurityEntry { extras: BankExtras::default(), ..entry.clone() };
    let stored_before: Vec<SecurityEntry> = before.security_entries.iter().map(without_extras).collect();
    assert_eq!([without_extras(edited), without_extras(excluded)][..], stored_before[..]);
    assert_eq!(edited.extras.get(keys::ACCRUED_DAYS), Some(3));
    assert_eq!(edited.extras.text(keys::NOTES), Some("Kauf"), "the bank's note beside the user's");
    assert_eq!(
        edited.extras.get(keys::PRICE),
        ExactAmount::of(eur(10_000)),
        "its price beside the user's, from the edit"
    );
    assert_eq!(excluded.extras.get(keys::MOVEMENT_KIND), Some(1));
    let figures = |db: &Database| db.depot_position(depot, edited.security_id).unwrap().unwrap();
    assert_eq!(figures(&db), figures(&before));

    let completed = db.clone();
    let summary = db.apply_sync_batch(with_movements(depot, vec![bank(9), other])).unwrap();
    assert_eq!(summary.completed_security_entries, 0, "what it has stays");
    assert_eq!(db.security_entries, completed.security_entries);
}

#[test]
fn a_bank_entry_in_place_of_a_manual_one_keeps_both_notes() {
    let (mut db, depot) = setup();
    let mut draft = manual_buy(&mut db, "10", 100_500, 4);
    draft.note = Some("Mine".into());
    db.add_security_entry(depot, draft).unwrap();
    let bank = SyncMovement { narrative: "Kauf".into(), ..receipt("10", 100_500, 4) };
    assert_eq!(db.apply_sync_batch(with_movements(depot, vec![bank])).unwrap().absorbed_security_entries, 1);
    let entry = entries(&db, depot)[0];
    assert_eq!((entry.note.as_deref(), entry.extras.text(keys::NOTES)), (Some("Mine"), Some("Kauf")));
}

#[test]
fn movements_that_are_no_entries_are_kept_with_their_statement() {
    let (mut db, depot) = setup();
    let reversal = SyncMovement { reversal: true, narrative: "Storno".into(), ..receipt("1", 10_000, 4) };
    let nothing = SyncMovement { narrative: "Nullbestand".into(), ..receipt("0", 10_000, 5) };
    let mut batch = with_movements(depot, vec![receipt("1", 10_000, 4), reversal, nothing]);
    let movements = batch.security_movements.as_mut().unwrap();
    movements.statements = vec![statement(said(|extras| _ = extras.text(keys::STATEMENT_NUMBER, "8")))];
    db.apply_sync_batch(batch.clone()).unwrap();

    let [kept] = &db.statement_records[..] else { panic!("{:?}", db.statement_records) };
    assert_eq!((kept.account_id, kept.day, kept.extras.text(keys::STATEMENT_NUMBER)), (depot, day(20), Some("8")));
    let uncounted = kept.extras.records(keys::UNCOUNTED_MOVEMENTS);
    let notes: Vec<_> = uncounted.iter().map(|m| (m.text(keys::NOTES), m.has(keys::REVERSAL))).collect();
    assert_eq!(notes, [(Some("Nullbestand"), false), (Some("Storno"), true)]);
    assert_eq!(uncounted[0].get(keys::SETTLEMENT), ExactAmount::of(eur(10_000)));
    assert_eq!(uncounted[0].get(keys::TRADED_AT).map(|at| at.date), Some(day(5)));
    assert_eq!(uncounted[0].get(keys::DIRECTION), Some(1));
    assert_eq!(kept.extras.check(crate::extras::Scope::Statement), Ok(()));

    let before = db.clone();
    db.apply_sync_batch(batch).unwrap();
    assert_eq!(db.statement_records, before.statement_records, "the same statement again");
}

#[test]
fn a_merge_undone_keeps_the_movements_as_records() {
    let (mut db, depot) = setup();
    let huge = |trade| receipt("9000000000000000000", 100, trade);
    let outcome = db.apply_sync_batch(with_movements(depot, vec![huge(4), huge(5)])).unwrap();
    assert_eq!((outcome.skipped_security_movements, entries(&db, depot).len()), (2, 0));
    assert_eq!(db.statement_records[0].extras.records(keys::UNCOUNTED_MOVEMENTS).len(), 2);
}

#[test]
fn a_depot_knows_whether_its_movements_need_a_tan() {
    let (mut db, depot) = setup();
    let needs_tan = |db: &Database| db.account(depot).unwrap().extras.has(keys::MOVEMENTS_NEED_TAN);
    for (said, known) in [(None, false), (Some(true), true), (None, true), (Some(false), false)] {
        db.apply_sync_batch(SyncBatch { movements_need_tan: said, ..batch(depot) }).unwrap();
        assert_eq!(needs_tan(&db), known, "{said:?}");
    }
}
