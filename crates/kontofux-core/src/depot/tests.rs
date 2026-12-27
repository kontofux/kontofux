/* depot/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::{BalancePeriod, BalancePoint, PriceUnit, Transaction};

const GIRO: u64 = 1;
const DEPOT: u64 = 2;

fn date(day: u32) -> Date {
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

fn face(text: &str) -> Quantity {
    Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec(text) }
}

fn per_unit(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) }
}

fn percent(text: &str) -> SecurityPrice {
    SecurityPrice { value: dec(text), unit: PriceUnit::PercentOfFace }
}

fn share_draft(isin: &str, name: &str) -> SecurityDraft {
    SecurityDraft {
        isin: Some(Isin::new(isin).unwrap()),
        wkn: None,
        name: name.to_string(),
        currency: Some(Currency::EUR),
        quantity_kind: QuantityKind::Units,
        kind: None,
    }
}

fn named_draft(name: &str) -> SecurityDraft {
    SecurityDraft {
        isin: None,
        wkn: None,
        name: name.to_string(),
        currency: None,
        quantity_kind: QuantityKind::Units,
        kind: None,
    }
}

/// A checking account (1), a depot (2), a share and a bond.
fn database() -> (Database, u64, u64) {
    let mut database = Database::empty();
    assert_eq!(database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0)), GIRO);
    assert_eq!(database.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0)), DEPOT);
    let share = database.add_security(share_draft("DE0005140008", "Example Share")).unwrap();
    let bond = database
        .add_security(SecurityDraft {
            isin: None,
            wkn: Some(Wkn::new("A1EWWW").unwrap()),
            name: "Example Bond".into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::FaceAmount(Currency::EUR),
            kind: Some(SecurityKind::Bond),
        })
        .unwrap();
    (database, share, bond)
}

fn buy(security_id: u64, day: u32, quantity: &str, settlement: i64) -> EntryDraft {
    EntryDraft {
        security_id,
        date: date(day),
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

fn sell(security_id: u64, day: u32, quantity: &str) -> EntryDraft {
    let EntryKind::Buy(trade) = buy(security_id, day, quantity, 0).kind else { unreachable!() };
    EntryDraft { kind: EntryKind::Sell(trade), ..buy(security_id, day, quantity, 0) }
}

/// The invariant: a depot's balance and date are its valuation's, where
/// that is in the account's currency.
fn assert_balance_invariant(database: &Database) {
    for account in database.accounts().filter(|account| account.account_type == AccountType::Depot) {
        if let Some(valuation) = database.depot_valuation(account.id) {
            let total = valuation.total.unwrap();
            if total.currency() == account.currency() {
                assert_eq!((account.balance, account.balance_date), (total, Some(valuation.as_of)), "{}", account.id);
            }
        }
    }
}

/// A bank entry as the sync would store it.
fn push_bank_entry(database: &mut Database, security_id: u64, kind: EntryKind) -> u64 {
    let id = database.security_entries.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
    database.security_entries.push(SecurityEntry {
        id,
        account_id: DEPOT,
        security_id,
        date: date(3),
        settlement_date: Some(date(5)),
        kind,
        payment: PaymentLink::Open,
        source: EntrySource::Bank { key: [7; 16], occurrence: 1 },
        state: EntryState::Counted,
        note: None,
        extras: BankExtras::default(),
    });
    id
}

fn bank_snapshot(day: u32, total: Option<Money>, positions: Vec<SnapshotPosition>) -> DepotSnapshot {
    DepotSnapshot {
        account_id: DEPOT,
        as_of: date(day),
        as_of_minutes: None,
        source: SnapshotSource::Bank,
        total,
        incomplete: false,
        positions,
        extras: BankExtras::default(),
    }
}

#[test]
fn securities_need_a_proper_name() {
    let (mut database, ..) = database();
    for (name, error) in [
        ("  ", DepotError::NameEmpty),
        (&"x".repeat(MAX_SECURITY_NAME_CHARS + 1), DepotError::NameTooLong),
        ("Bad\u{7}Name", DepotError::NameInvalid),
    ] {
        assert_eq!(database.add_security(named_draft(name)), Err(error), "{name:?}");
    }
    let id = database.add_security(named_draft("  Gold Coin ")).unwrap();
    assert_eq!(database.security(id).unwrap().name, "Gold Coin");
}

#[test]
fn securities_are_unique_by_isin_by_wkn_and_without_either_by_name() {
    let (mut database, ..) = database();
    assert_eq!(database.add_security(share_draft("DE0005140008", "Other")), Err(DepotError::SecurityTaken));
    let same_wkn = SecurityDraft { wkn: Some(Wkn::new("A1EWWW").unwrap()), ..named_draft("Other") };
    assert_eq!(database.add_security(same_wkn), Err(DepotError::SecurityTaken));
    // Another share class may share the name.
    assert!(database.add_security(share_draft("US0378331005", "Example Share")).is_ok());

    database.add_security(named_draft("Gold Coin")).unwrap();
    assert_eq!(database.add_security(named_draft("gold  COIN!")), Err(DepotError::SecurityTaken));
    assert!(database.add_security(share_draft("IE00B4L5Y983", "Gold Coin")).is_ok(), "identified");
}

#[test]
fn the_number_of_securities_is_bounded() {
    let (mut database, share, _) = database();
    let template = database.security(share).unwrap().clone();
    database.securities = (1..=MAX_SECURITIES as u64).map(|id| Security { id, ..template.clone() }).collect();
    assert_eq!(database.add_security(named_draft("One more")), Err(DepotError::TooManySecurities));
}

#[test]
fn a_used_security_keeps_its_quantity_kind_and_stays() {
    let (mut database, share, _) = database();
    let unused = database.add_security(named_draft("Unused")).unwrap();
    let as_bond =
        |name: &str| SecurityDraft { quantity_kind: QuantityKind::FaceAmount(Currency::EUR), ..named_draft(name) };
    assert_eq!(database.update_security(unused, as_bond("Unused Bond")), Ok(()));
    assert_eq!(database.security(unused).unwrap().quantity_kind, QuantityKind::FaceAmount(Currency::EUR));

    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert_eq!(database.update_security(share, as_bond("Example Share")), Err(DepotError::SecurityInUse));
    assert_eq!(database.update_security(share, share_draft("DE0005140008", "Renamed")), Ok(()), "its own ISIN");
    assert_eq!(database.remove_security(share), Err(DepotError::SecurityInUse));
    assert_eq!(database.remove_security(unused), Ok(()));
    assert_eq!(database.remove_security(unused), Err(DepotError::UnknownSecurity));
}

#[test]
fn entries_are_checked_before_anything_changes() {
    let (mut database, share, bond) = database();
    let payment = database.add_transaction(GIRO, Transaction { amount: eur(-100), ..Transaction::default() }).unwrap();
    let with_trade = |change: fn(&mut Trade)| {
        let mut draft = buy(share, 2, "1", 100);
        if let EntryKind::Buy(trade) = &mut draft.kind {
            change(trade);
        }
        draft
    };
    let cases: Vec<(EntryDraft, u64, DepotError)> = vec![
        (buy(share, 2, "1", 100), GIRO, DepotError::NotADepot),
        (buy(share, 2, "1", 100), 99, DepotError::UnknownAccount),
        (buy(99, 2, "1", 100), DEPOT, DepotError::UnknownSecurity),
        (buy(bond, 2, "1", 100), DEPOT, DepotError::QuantityKindMismatch),
        (buy(share, 2, "0", 100), DEPOT, DepotError::QuantityNotPositive),
        (buy(share, 2, "-1", 100), DEPOT, DepotError::QuantityNotPositive),
        (with_trade(|t| t.price = Some(percent("99"))), DEPOT, DepotError::InvalidPrice),
        (with_trade(|t| t.price = Some(per_unit("-1"))), DEPOT, DepotError::InvalidPrice),
        (with_trade(|t| t.fees = Some(usd(100))), DEPOT, DepotError::CurrencyMismatch),
        (with_trade(|t| t.settlement = Some(eur(-1))), DEPOT, DepotError::NegativeAmount),
        (with_trade(|t| t.fees = Some(eur(-1))), DEPOT, DepotError::NegativeAmount),
        (
            EntryDraft {
                kind: EntryKind::TransferIn { quantity: units("1"), cost: Some(usd(1)) },
                ..buy(share, 2, "1", 0)
            },
            DEPOT,
            DepotError::CurrencyMismatch,
        ),
        (
            EntryDraft { kind: EntryKind::Split { new: 2, old: 2 }, ..buy(share, 2, "1", 0) },
            DEPOT,
            DepotError::InvalidSplit,
        ),
        (
            EntryDraft { kind: EntryKind::Split { new: 0, old: 1 }, ..buy(share, 2, "1", 0) },
            DEPOT,
            DepotError::InvalidSplit,
        ),
        (
            EntryDraft { kind: EntryKind::Split { new: 2, old: 1 }, ..buy(bond, 2, "1", 0) },
            DEPOT,
            DepotError::InvalidSplit,
        ),
        (
            EntryDraft { settlement_date: Some(date(1)), ..buy(share, 2, "1", 100) },
            DEPOT,
            DepotError::SettlementBeforeTrade,
        ),
        (
            EntryDraft { payment: PaymentLink::Chosen(payment + 1), ..buy(share, 2, "1", 100) },
            DEPOT,
            DepotError::UnknownTransaction,
        ),
        (
            EntryDraft { note: Some("x".repeat(MAX_ENTRY_NOTE_CHARS + 1)), ..buy(share, 2, "1", 100) },
            DEPOT,
            DepotError::NoteTooLong,
        ),
        (EntryDraft { note: Some("a\u{1b}b".into()), ..buy(share, 2, "1", 100) }, DEPOT, DepotError::NoteInvalid),
    ];
    for (draft, account, error) in cases {
        assert_eq!(database.add_security_entry(account, draft.clone()), Err(error), "{draft:?}");
    }
    assert_eq!(database.security_entries(DEPOT).count(), 0);

    // Taxes may be refunds; the note is tidied.
    let refund = EntryDraft {
        payment: PaymentLink::Chosen(payment),
        note: Some("  Sparplan\nMai \t".into()),
        ..with_trade(|t| t.taxes = Some(eur(-500)))
    };
    let id = database.add_security_entry(DEPOT, refund).unwrap();
    let entry = database.security_entry(id).unwrap();
    assert_eq!((entry.source, entry.state), (EntrySource::Manual, EntryState::Counted));
    assert_eq!(entry.note.as_deref(), Some("Sparplan\nMai"));
    let blank = EntryDraft { note: Some("  ".into()), ..buy(share, 3, "1", 100) };
    let id = database.add_security_entry(DEPOT, blank).unwrap();
    assert_eq!(database.security_entry(id).unwrap().note, None);
}

#[test]
fn entries_that_make_the_holdings_uncomputable_are_refused() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    let split = EntryDraft { kind: EntryKind::Split { new: 1, old: 3 }, ..buy(share, 2, "1", 0) };
    assert_eq!(database.add_security_entry(DEPOT, split.clone()), Err(DepotError::InexactSplit), "1 / 3");
    let two = database.add_security_entry(DEPOT, buy(share, 1, "2", 200)).unwrap();
    assert_eq!(
        database.add_security_entry(DEPOT, split.clone()),
        Err(DepotError::InexactSplit),
        "3 / 3 is exact, but the purchases 1 / 3 and 2 / 3 aren't"
    );
    database.update_security_entry(two, buy(share, 1, "3", 300)).unwrap();
    let sale = database.add_security_entry(DEPOT, sell(share, 1, "1")).unwrap();
    let split = database.add_security_entry(DEPOT, split).unwrap();
    assert_eq!(database.depot_holdings(DEPOT, None).unwrap()[&share], dec("1"));
    assert!(database.depot_position(DEPOT, share).unwrap().is_ok());

    assert_eq!(database.remove_security_entry(sale), Err(DepotError::InexactSplit), "4 / 3");
    assert_eq!(database.set_security_entry_counted(sale, false), Err(DepotError::InexactSplit));
    assert_eq!(database.update_security_entry(two, buy(share, 1, "4", 300)), Err(DepotError::InexactSplit));
    database.remove_security_entry(split).unwrap();

    let huge = format!("{}", i64::MAX);
    assert_eq!(database.add_security_entry(DEPOT, buy(share, 9, &huge, 0)), Err(DepotError::HoldingsUncomputable));
}

#[test]
fn sales_beyond_the_holdings_are_recorded_as_negative_quantities() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.add_security_entry(DEPOT, sell(share, 2, "3")).unwrap();
    assert_eq!(database.depot_holdings(DEPOT, None).unwrap()[&share], dec("-2"));
    assert_eq!(database.depot_holdings(DEPOT, Some(date(1))).unwrap()[&share], dec("1"));
}

#[test]
fn of_a_bank_entry_only_what_the_bank_left_open_changes() {
    let (mut database, share, _) = database();
    let trade = Trade { quantity: units("5"), price: None, settlement: None, fees: None, taxes: None };
    let id = push_bank_entry(&mut database, share, EntryKind::Buy(trade.clone()));
    let current = |database: &Database| {
        let entry = database.security_entry(id).unwrap();
        EntryDraft {
            security_id: entry.security_id,
            date: entry.date,
            settlement_date: entry.settlement_date,
            kind: entry.kind.clone(),
            payment: entry.payment,
            note: entry.note.clone(),
        }
    };
    let completed =
        Trade { price: Some(per_unit("20")), settlement: Some(eur(10_100)), fees: Some(eur(100)), ..trade.clone() };
    let draft = EntryDraft { kind: EntryKind::Buy(completed), note: Some("Plan".into()), ..current(&database) };
    assert_eq!(database.update_security_entry(id, draft), Ok(()));
    let entry = database.security_entry(id).unwrap();
    assert!(matches!(entry.source, EntrySource::Bank { .. }), "still the bank's");
    assert_eq!(entry.note.as_deref(), Some("Plan"));

    let locked = [
        EntryDraft { date: date(4), ..current(&database) },
        EntryDraft { settlement_date: None, ..current(&database) },
        EntryDraft { kind: EntryKind::Buy(Trade { quantity: units("6"), ..trade.clone() }), ..current(&database) },
        EntryDraft { kind: EntryKind::Buy(Trade { settlement: Some(eur(1)), ..trade.clone() }), ..current(&database) },
        EntryDraft { kind: EntryKind::Sell(trade.clone()), ..current(&database) },
    ];
    for draft in locked {
        assert_eq!(database.update_security_entry(id, draft.clone()), Err(DepotError::BankEntryLocked), "{draft:?}");
    }
    assert_eq!(database.remove_security_entry(id), Err(DepotError::BankEntryNotRemovable));

    assert_eq!(database.set_security_entry_counted(id, false), Ok(()));
    assert_eq!(database.security_entry(id).unwrap().state, EntryState::Excluded);
    assert!(database.depot_holdings(DEPOT, None).unwrap().is_empty());
    assert_eq!(database.set_security_entry_counted(id, true), Ok(()));
    database.security_entries[0].state = EntryState::Reversed;
    assert_eq!(database.set_security_entry_counted(id, true), Err(DepotError::EntryReversed));
}

#[test]
fn a_bank_entry_s_changes_and_whether_it_counts_are_saved_together_or_not_at_all() {
    let (mut database, share, _) = database();
    let trade = Trade { quantity: units("5"), price: None, settlement: None, fees: None, taxes: None };
    let id = push_bank_entry(&mut database, share, EntryKind::Buy(trade.clone()));
    let draft = |note: &str| {
        let entry = database.security_entry(id).unwrap();
        EntryDraft {
            security_id: entry.security_id,
            date: entry.date,
            settlement_date: entry.settlement_date,
            kind: entry.kind.clone(),
            payment: entry.payment,
            note: Some(note.to_string()),
        }
    };
    let (noted, refused) = (draft("Plan"), EntryDraft { date: date(4), ..draft("Plan") });

    assert_eq!(database.update_security_entry_counted(id, refused, false), Err(DepotError::BankEntryLocked));
    let entry = database.security_entry(id).unwrap();
    assert_eq!((entry.state, entry.note.as_deref()), (EntryState::Counted, None), "nothing changed");

    assert_eq!(database.update_security_entry_counted(id, noted.clone(), false), Ok(()));
    let entry = database.security_entry(id).unwrap();
    assert_eq!((entry.state, entry.note.as_deref()), (EntryState::Excluded, Some("Plan")));
    assert!(database.depot_holdings(DEPOT, None).unwrap().is_empty());
    assert_eq!(database.update_security_entry_counted(id, noted.clone(), true), Ok(()));
    assert_eq!(database.security_entry(id).unwrap().state, EntryState::Counted);
    assert_eq!(database.update_security_entry(id, noted.clone()), Ok(()), "keeps whether it counts");
    assert_eq!(database.security_entry(id).unwrap().state, EntryState::Counted);

    database.security_entries[0].state = EntryState::Reversed;
    assert_eq!(database.update_security_entry_counted(id, noted, true), Err(DepotError::EntryReversed));
}

#[test]
fn a_used_security_keeps_its_currency() {
    let (mut database, share, _) = database();
    let unused = database.add_security(named_draft("Unused")).unwrap();
    let in_usd = |draft: SecurityDraft| SecurityDraft { currency: Some(usd(0).currency()), ..draft };
    assert_eq!(database.update_security(unused, in_usd(named_draft("Unused"))), Ok(()));
    assert_eq!(database.security(unused).unwrap().currency, Some(usd(0).currency()));
    assert!(!database.security_in_use(unused));

    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert!(database.security_in_use(share));
    let draft = share_draft("DE0005140008", "Example Share");
    assert_eq!(database.update_security(share, in_usd(draft.clone())), Err(DepotError::SecurityInUse));
    assert_eq!(
        database.update_security(share, SecurityDraft { currency: None, ..draft }),
        Err(DepotError::SecurityInUse)
    );
    assert_eq!(database.security(share).unwrap().currency, Some(Currency::EUR));
}

/// What the bank said beyond the fields isn't part of a draft: an edit
/// keeps it.
#[test]
fn editing_a_security_or_a_bank_entry_keeps_what_the_bank_said() {
    use crate::extras::keys;
    let (mut database, share, _) = database();
    let EntryDraft { kind, .. } = buy(share, 3, "10", 100_000);
    let entry = push_bank_entry(&mut database, share, kind);
    let extras = {
        let mut extras = BankExtras::builder();
        extras.text(keys::PRICE_MARKET, "XETR");
        extras.build()
    };
    database.securities.iter_mut().find(|security| security.id == share).unwrap().extras = extras.clone();
    database.security_entries[0].extras = extras.clone();

    let renamed = SecurityDraft { name: "Renamed".into(), ..share_draft("DE0005140008", "Example Share") };
    database.update_security(share, renamed).unwrap();
    database.set_security_entry_counted(entry, false).unwrap();

    assert_eq!(
        database.security(share).map(|security| (&*security.name, &security.extras)),
        Some(("Renamed", &extras))
    );
    assert_eq!(database.security_entry(entry).unwrap().extras, extras);
}

#[test]
fn the_identifiers_a_bank_reported_security_has_stay() {
    let (mut database, share, bond) = database();
    let wkn = |text: &str| Some(Wkn::new(text).unwrap());
    let as_stored = |database: &Database, id: u64| {
        let security = database.security(id).unwrap();
        SecurityDraft {
            isin: security.isin.clone(),
            wkn: security.wkn.clone(),
            name: security.name.clone(),
            currency: security.currency,
            quantity_kind: security.quantity_kind,
            kind: None,
        }
    };
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert!(!database.security_from_bank(share), "the user's own entry");
    assert_eq!(database.security_locks(share), IdentityLocks::default());

    push_bank_entry(
        &mut database,
        share,
        EntryKind::Buy(Trade { quantity: units("1"), price: None, settlement: None, fees: None, taxes: None }),
    );
    assert!(database.security_from_bank(share));
    assert_eq!(database.security_locks(share), IdentityLocks { isin: true, wkn: false, name: false });
    let changed_isin = SecurityDraft { isin: Some(Isin::new("US0378331005").unwrap()), ..as_stored(&database, share) };
    let without_isin = SecurityDraft { isin: None, wkn: wkn("514000"), ..as_stored(&database, share) };
    for draft in [changed_isin, without_isin] {
        assert_eq!(database.update_security(share, draft.clone()), Err(DepotError::BankIdentifierLocked), "{draft:?}");
    }
    let taken = SecurityDraft { wkn: wkn("A1EWWW"), ..as_stored(&database, share) };
    assert_eq!(database.update_security(share, taken), Err(DepotError::SecurityTaken), "the bond's WKN");
    let added = SecurityDraft { wkn: wkn("514000"), name: "Renamed".into(), ..as_stored(&database, share) };
    assert_eq!(database.update_security(share, added), Ok(()));
    assert_eq!(database.security_locks(share), IdentityLocks { isin: true, wkn: true, name: false }, "once added");

    database.add_depot_snapshot(bank_snapshot(1, None, vec![listed(bond, None)])).unwrap();
    assert_eq!(database.security_locks(bond), IdentityLocks { isin: false, wkn: true, name: false });
    let other_wkn = SecurityDraft { wkn: wkn("A0AAAA"), ..as_stored(&database, bond) };
    assert_eq!(database.update_security(bond, other_wkn), Err(DepotError::BankIdentifierLocked));
    let with_isin = SecurityDraft { isin: Some(Isin::new("US0378331005").unwrap()), ..as_stored(&database, bond) };
    assert_eq!(database.update_security(bond, with_isin), Ok(()));
}

#[test]
fn a_bank_reported_security_without_identifiers_keeps_its_name_and_gets_none() {
    let (mut database, ..) = database();
    let gold = database.add_security(named_draft("Gold Coin")).unwrap();
    let manual = DepotSnapshot { source: SnapshotSource::Manual, ..bank_snapshot(1, None, vec![listed(gold, None)]) };
    database.add_depot_snapshot(manual).unwrap();
    assert_eq!(database.security_locks(gold), IdentityLocks::default(), "prices the user recorded");

    database.add_depot_snapshot(bank_snapshot(2, None, vec![listed(gold, None)])).unwrap();
    assert_eq!(database.security_locks(gold), IdentityLocks { isin: true, wkn: true, name: true });
    let refused = [
        named_draft("Silver Coin"),
        SecurityDraft { isin: Some(Isin::new("US0378331005").unwrap()), ..named_draft("Gold Coin") },
        SecurityDraft { wkn: Some(Wkn::new("A0AAAA").unwrap()), ..named_draft("Gold Coin") },
    ];
    for draft in refused {
        assert_eq!(database.update_security(gold, draft.clone()), Err(DepotError::BankIdentifierLocked), "{draft:?}");
    }
    let compared_equal = SecurityDraft { kind: Some(SecurityKind::Other), ..named_draft("  gold  COIN ") };
    assert_eq!(database.update_security(gold, compared_equal), Ok(()));
    let security = database.security(gold).unwrap();
    assert_eq!((security.name.as_str(), security.kind), ("gold  COIN", SecurityKind::Other));
}

#[test]
fn what_another_security_has_already_is_named() {
    let (mut database, share, bond) = database();
    let gold = database.add_security(named_draft("Gold Coin")).unwrap();
    let cases = [
        (share_draft("DE0005140008", "Other"), None, Some((TakenBy::Isin, share))),
        (share_draft("DE0005140008", "Other"), Some(share), None),
        (
            SecurityDraft { wkn: Some(Wkn::new("A1EWWW").unwrap()), ..named_draft("Other") },
            None,
            Some((TakenBy::Wkn, bond)),
        ),
        (named_draft("gold coin!"), None, Some((TakenBy::Name, gold))),
        (named_draft("gold coin!"), Some(gold), None),
        (share_draft("IE00B4L5Y983", "Gold Coin"), None, None),
        (named_draft("Example Share"), None, None),
    ];
    for (draft, own_id, expected) in cases {
        let found = database.security_taken_by(&draft, own_id).map(|(taken, other)| (taken, other.id));
        assert_eq!(found, expected, "{draft:?} {own_id:?}");
    }
}

#[test]
fn a_manual_entry_can_be_changed_and_removed() {
    let (mut database, share, _) = database();
    let id = database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert_eq!(database.update_security_entry(id, sell(share, 2, "1")), Ok(()));
    assert!(matches!(database.security_entry(id).unwrap().kind, EntryKind::Sell(_)));
    assert_eq!(database.remove_security_entry(id), Ok(()));
    assert_eq!(database.remove_security_entry(id), Err(DepotError::UnknownEntry));
    assert_eq!(database.update_security_entry(id, buy(share, 1, "1", 100)), Err(DepotError::UnknownEntry));
}

#[test]
fn a_manual_snapshot_values_the_holdings_at_the_prices_entered() {
    let (mut database, share, bond) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "10", 100_500)).unwrap();
    let bond_buy =
        EntryDraft { kind: EntryKind::TransferIn { quantity: face("10000"), cost: None }, ..buy(bond, 1, "1", 0) };
    database.add_security_entry(DEPOT, bond_buy).unwrap();
    database.add_security_entry(DEPOT, buy(share, 8, "5", 60_500)).unwrap();

    database.record_manual_snapshot(DEPOT, date(5), &[(share, per_unit("101.234")), (bond, percent("98.5"))]).unwrap();

    let snapshot = database.depot_valuation(DEPOT).unwrap();
    assert_eq!(snapshot.source, SnapshotSource::Manual);
    let positions: Vec<(u64, Quantity, Option<Money>)> =
        snapshot.positions.iter().map(|p| (p.security_id, p.quantity, p.value)).collect();
    // Only the holdings of the 5th: the purchase on the 8th comes later.
    assert_eq!(positions, [(share, units("10"), Some(eur(101_234))), (bond, face("10000"), Some(eur(985_000)))]);
    assert_eq!(snapshot.total, Some(eur(1_086_234)));
    let depot = database.account(DEPOT).unwrap();
    assert_eq!((depot.balance, depot.balance_date), (eur(1_086_234), Some(date(5))));
    assert_balance_invariant(&database);
}

#[test]
fn manual_snapshots_follow_later_changes_of_the_entries() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "10", 1_000)).unwrap();
    database.record_manual_snapshot(DEPOT, date(5), &[(share, per_unit("100"))]).unwrap();
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(100_000));

    let late = database.add_security_entry(DEPOT, buy(share, 4, "2", 200)).unwrap();
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(120_000), "a purchase entered later");
    database.set_security_entry_counted(late, false).unwrap();
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(100_000));
    database.add_security_entry(DEPOT, sell(share, 2, "10")).unwrap();
    let snapshot = database.depot_valuation(DEPOT).unwrap();
    assert_eq!(snapshot.positions[0].quantity, units("0"), "the price entered stays");
    assert_eq!(snapshot.total, Some(eur(0)));
    assert_balance_invariant(&database);
}

#[test]
fn a_held_security_without_a_new_price_keeps_its_last_one() {
    let (mut database, share, _) = database();
    let other = database.add_security(share_draft("US0378331005", "Other Share")).unwrap();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.add_security_entry(DEPOT, buy(other, 1, "2", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(2), &[(share, per_unit("10")), (other, per_unit("1"))]).unwrap();
    database.record_manual_snapshot(DEPOT, date(9), &[(share, per_unit("11"))]).unwrap();

    let snapshot = database.depot_valuation(DEPOT).unwrap();
    let carried = snapshot.positions.iter().find(|p| p.security_id == other).unwrap();
    assert_eq!(
        (carried.price, carried.price_date, carried.value),
        (Some(per_unit("1")), Some(date(2)), Some(eur(200)))
    );
    assert_eq!(snapshot.total, Some(eur(1_300)));
}

#[test]
fn without_a_price_for_every_holding_the_total_is_unknown() {
    let (mut database, share, _) = database();
    let other = database.add_security(share_draft("US0378331005", "Other Share")).unwrap();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(2), &[(share, per_unit("10"))]).unwrap();
    database.add_security_entry(DEPOT, buy(other, 3, "2", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(4), &[(share, per_unit("12"))]).unwrap();

    let snapshots = database.depot_snapshots(DEPOT);
    assert_eq!(snapshots[1].total, None);
    let unpriced = snapshots[1].positions.iter().find(|p| p.security_id == other).unwrap();
    assert_eq!((unpriced.quantity, unpriced.price, unpriced.value), (units("2"), None, None));
    // The valuation stays the last known one.
    assert_eq!(database.depot_valuation(DEPOT).unwrap().as_of, date(2));
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(1_000));
}

#[test]
fn manual_snapshots_are_checked() {
    let (mut database, share, bond) = database();
    let cases = [
        (DEPOT, vec![(99, per_unit("1"))], DepotError::UnknownSecurity),
        (DEPOT, vec![(share, percent("1"))], DepotError::InvalidPrice),
        (DEPOT, vec![(bond, per_unit("1"))], DepotError::InvalidPrice),
        (DEPOT, vec![(share, per_unit("-1"))], DepotError::InvalidPrice),
        (DEPOT, vec![(share, per_unit("1")), (share, per_unit("2"))], DepotError::DuplicatePosition),
        (GIRO, vec![(share, per_unit("1"))], DepotError::NotADepot),
    ];
    for (account, prices, error) in cases {
        assert_eq!(database.record_manual_snapshot(account, date(1), &prices), Err(error));
    }
    assert!(database.depot_snapshots.is_empty());
}

#[test]
fn one_snapshot_per_day_is_kept_and_the_history_is_thinned() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("1"))]).unwrap();
    database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("2"))]).unwrap();
    assert_eq!(database.depot_snapshots(DEPOT).len(), 1);
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(200), "the newer one replaced it");

    let start = Date::new(2025, 1, 1).unwrap();
    for offset in 0..200 {
        let snapshot = bank_snapshot(1, Some(eur(offset)), Vec::new());
        database.add_depot_snapshot(DepotSnapshot { as_of: start.add_days(offset), ..snapshot }).unwrap();
    }
    let kept = database.depot_snapshots(DEPOT);
    assert!(kept.len() < 140, "{}", kept.len());
    assert!(kept.windows(2).all(|pair| pair[0].as_of < pair[1].as_of));
    assert_eq!(kept.last().unwrap().as_of, date(3), "the newest");
    assert_balance_invariant(&database);
}

#[test]
fn a_bank_valuation_in_another_currency_counts_but_leaves_the_balance() {
    let (mut database, ..) = database();
    database.add_depot_snapshot(bank_snapshot(1, Some(eur(5_000)), Vec::new())).unwrap();
    database.add_depot_snapshot(bank_snapshot(2, Some(usd(7_000)), Vec::new())).unwrap();
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(5_000));
    assert_eq!(database.total_balances(Some(&[DEPOT])).unwrap(), [usd(7_000)]);
    assert_balance_invariant(&database);
}

#[test]
fn bank_snapshots_are_checked() {
    let (mut database, share, _) = database();
    let position = SnapshotPosition {
        security_id: share,
        quantity: units("1"),
        price: None,
        price_date: None,
        value: None,
        bank_cost_price: None,
        bank_purchase_date: None,
        extras: BankExtras::default(),
    };
    let duplicate = bank_snapshot(1, None, vec![position.clone(), position.clone()]);
    assert_eq!(database.add_depot_snapshot(duplicate), Err(DepotError::DuplicatePosition));
    let unknown = bank_snapshot(1, None, vec![SnapshotPosition { security_id: 99, ..position.clone() }]);
    assert_eq!(database.add_depot_snapshot(unknown), Err(DepotError::UnknownSecurity));
    let many = bank_snapshot(1, None, vec![position; MAX_SNAPSHOT_POSITIONS + 1]);
    assert_eq!(database.add_depot_snapshot(many), Err(DepotError::TooManyPositions));
    assert_eq!(
        database.add_depot_snapshot(DepotSnapshot { account_id: GIRO, ..bank_snapshot(1, None, Vec::new()) }),
        Err(DepotError::NotADepot)
    );
}

#[test]
fn depot_data_is_only_used_while_the_account_is_a_depot() {
    let (mut database, ..) = database();
    database.add_depot_snapshot(bank_snapshot(1, Some(usd(7_000)), Vec::new())).unwrap();
    database.account_mut(DEPOT).unwrap().account_type = AccountType::Investment;
    assert_eq!(database.depot_valuation(DEPOT), None);
    assert_eq!(database.total_balances(Some(&[DEPOT])).unwrap(), [eur(0)]);
    assert_eq!(database.depot_snapshots(DEPOT).len(), 1, "kept");
}

#[test]
fn a_reference_account_is_another_account_that_is_no_depot() {
    use crate::ReferenceAccountError;
    let (mut database, ..) = database();
    let other_depot = database.add_account("Bank", "Depot 2".into(), AccountType::Depot, eur(0));
    let savings = database.add_account("Other Bank", "Savings".into(), AccountType::Savings, eur(0));
    for reference in [DEPOT, other_depot, 99] {
        assert_eq!(
            database.set_reference_account(DEPOT, Some(reference)),
            Err(ReferenceAccountError::InvalidReference)
        );
    }
    assert_eq!(database.set_reference_account(99, Some(GIRO)), Err(ReferenceAccountError::UnknownAccount));
    assert_eq!(database.set_reference_account(GIRO, Some(DEPOT)), Err(ReferenceAccountError::InvalidReference));
    assert!(database.reference_account(DEPOT).is_none());

    // A depot's clearing account, of any connection or none.
    assert_eq!(database.set_reference_account(DEPOT, Some(savings)), Ok(()));
    assert_eq!(database.reference_account(DEPOT).map(|account| account.id), Some(savings));
    assert_eq!(database.set_reference_account(DEPOT, Some(GIRO)), Ok(()));
    assert_eq!(database.reference_account(DEPOT).map(|account| account.id), Some(GIRO));
    // A savings account's account to transfer to.
    assert_eq!(database.set_reference_account(savings, Some(GIRO)), Ok(()));
    assert_eq!(database.account(savings).unwrap().reference_account_id(), Some(GIRO));
    assert_eq!(database.set_reference_account(DEPOT, None), Ok(()));
    assert!(database.reference_account(DEPOT).is_none());

    // One that became a depot no longer counts.
    database.account_mut(GIRO).unwrap().account_type = AccountType::Depot;
    assert!(database.reference_account(savings).is_none());
}

#[test]
fn deleting_a_depot_takes_its_data_and_the_securities_only_it_used() {
    let (mut database, share, bond) = database();
    let other_depot = database.add_account("Bank", "Depot 2".into(), AccountType::Depot, eur(0));
    let shared = database.add_security(share_draft("US0378331005", "Shared")).unwrap();
    let unused = database.add_security(named_draft("Never Used")).unwrap();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.add_security_entry(DEPOT, buy(shared, 1, "1", 100)).unwrap();
    database.add_security_entry(other_depot, buy(shared, 1, "1", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(2), &[(share, per_unit("1"))]).unwrap();
    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();
    let dividend = database.add_transaction(GIRO, Transaction { amount: eur(100), ..Transaction::default() }).unwrap();
    database.set_dividend_link(DEPOT, dividend, Some(share)).unwrap();

    assert!(database.remove_account(DEPOT));

    assert_eq!(database.security_entries.len(), 1);
    assert!(database.depot_snapshots.is_empty());
    assert!(database.depot_settings.is_empty());
    let left: Vec<u64> = database.securities().iter().map(|security| security.id).collect();
    assert_eq!(left, [bond, shared, unused], "only the share went with it");
}

#[test]
fn deleting_the_reference_account_or_a_payment_drops_the_links_to_it() {
    let (mut database, share, _) = database();
    let pay = |database: &mut Database| {
        database.add_transaction(GIRO, Transaction { amount: eur(-100), ..Transaction::default() }).unwrap()
    };
    let first = pay(&mut database);
    let dividend = Transaction { amount: eur(100), purpose: "Dividende DE0005140008".into(), ..Transaction::default() };
    let second = database.add_transaction(GIRO, dividend).unwrap();
    let entry = database
        .add_security_entry(DEPOT, EntryDraft { payment: PaymentLink::Chosen(first), ..buy(share, 1, "1", 100) })
        .unwrap();
    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();

    database.remove_transaction(first).unwrap();
    assert_eq!(database.security_entry(entry).unwrap().payment, PaymentLink::Open);
    assert_eq!(database.depot_settings(DEPOT).unwrap().dividends.len(), 1);
    database.remove_transactions(&HashSet::from([second])).unwrap();
    assert!(database.depot_settings(DEPOT).is_none_or(|settings| settings.dividends.is_empty()));

    let third = pay(&mut database);
    database
        .update_security_entry(entry, EntryDraft { payment: PaymentLink::Chosen(third), ..buy(share, 1, "1", 100) })
        .unwrap();
    assert!(database.remove_account(GIRO));
    assert_eq!(database.account(DEPOT).unwrap().reference_account_id(), None);
    assert_eq!(database.security_entry(entry).unwrap().payment, PaymentLink::Open);
}

#[test]
fn the_balance_history_adds_each_depot_from_its_first_snapshot_on() {
    let (mut database, ..) = database();
    let day = |month, day| Date::new(2026, month, day).unwrap();
    database
        .add_transaction(GIRO, Transaction { amount: eur(1_000), booking_date: day(1, 10), ..Transaction::default() })
        .unwrap();
    database
        .add_transaction(GIRO, Transaction { amount: eur(500), booking_date: day(3, 10), ..Transaction::default() })
        .unwrap();
    for (as_of, total) in [(day(2, 5), 10_000), (day(2, 20), 11_000), (day(4, 1), 9_000)] {
        database.add_depot_snapshot(DepotSnapshot { as_of, ..bank_snapshot(1, Some(eur(total)), Vec::new()) }).unwrap();
    }
    // A snapshot without a total adds nothing, not even a period.
    database.add_depot_snapshot(DepotSnapshot { as_of: day(5, 1), ..bank_snapshot(1, None, Vec::new()) }).unwrap();

    let history = database.balance_history(None, BalancePeriod::Month, day(4, 20)).unwrap();

    let point = |month, minor, missing| BalancePoint { period_start: day(month, 1), balance: eur(minor), missing };
    // Cash 1,000 then 1,500; the depot from February: the newest snapshot
    // of each month, carried forward. January says that it is missing.
    let points = [point(1, 1_000, 1), point(2, 12_000, 0), point(3, 12_500, 0), point(4, 10_500, 0)];
    assert_eq!(history.points, points);
    let [left_out] = &history.left_out[..] else { panic!("{:?}", history.left_out) };
    assert_eq!((left_out.account_id, left_out.since), (DEPOT, Some(day(2, 5))));
    assert_eq!(database.total_balances(None).unwrap(), [eur(10_500)]);

    let depot_only = database.balance_history(Some(&[DEPOT]), BalancePeriod::Month, day(4, 20)).unwrap();
    assert_eq!(depot_only.points, [point(2, 11_000, 0), point(3, 11_000, 0), point(4, 9_000, 0)]);
    assert_eq!(depot_only.left_out, []);
}

/// Its balance counts from today on, like that of any account with nothing
/// but one: the history ends on the total.
#[test]
fn a_depot_without_snapshots_has_no_past() {
    let (mut database, ..) = database();
    let day = |month, day| Date::new(2026, month, day).unwrap();
    database
        .add_transaction(GIRO, Transaction { amount: eur(1_000), booking_date: day(4, 1), ..Transaction::default() })
        .unwrap();
    let missing = |database: &Database| {
        let history = database.balance_history(None, BalancePeriod::Month, day(5, 9)).unwrap();
        history.points.iter().map(|point| (point.balance.minor(), point.missing)).collect::<Vec<_>>()
    };
    assert_eq!(missing(&database), [(1_000, 0)], "it holds nothing");
    database.account_mut(DEPOT).unwrap().balance = eur(50_000);
    assert_eq!(missing(&database), [(1_000, 1), (51_000, 0)]);
    assert_eq!(database.total_balances(None).unwrap(), [eur(51_000)]);
}

#[test]
fn a_dividend_payment_is_attributed_to_at_most_one_security() {
    let (mut database, share, bond) = database();
    let payment = database.add_transaction(GIRO, Transaction { amount: eur(500), ..Transaction::default() }).unwrap();

    assert_eq!(database.set_dividend_link(GIRO, payment, Some(share)), Err(DepotError::NotADepot));
    assert_eq!(database.set_dividend_link(DEPOT, 99, Some(share)), Err(DepotError::UnknownTransaction));
    assert_eq!(database.set_dividend_link(DEPOT, payment, Some(99)), Err(DepotError::UnknownSecurity));
    assert_eq!(database.set_dividend_link(DEPOT, payment, Some(share)), Ok(()));
    assert_eq!(database.set_dividend_link(DEPOT, payment, Some(share)), Ok(()), "again: nothing changes");
    assert_eq!(database.set_dividend_link(DEPOT, payment, Some(bond)), Err(DepotError::DividendTaken));
    assert_eq!(
        database.depot_settings(DEPOT).unwrap().dividends,
        [DividendLink { transaction_id: payment, security_id: share }]
    );
    assert_eq!(database.set_dividend_link(DEPOT, payment, None), Ok(()));
    assert!(database.depot_settings(DEPOT).unwrap().dividends.is_empty());
    assert_eq!(database.set_dividend_link(DEPOT, payment, Some(bond)), Ok(()));
}

#[test]
fn a_security_s_kind_is_guessed_until_the_user_chooses_one() {
    let (mut database, share, bond) = database();
    let kind = |database: &Database, id| {
        let security = database.security(id).unwrap();
        (security.kind, security.kind_source)
    };
    assert_eq!(kind(&database, share), (SecurityKind::Unknown, KindSource::Guessed));
    assert_eq!(kind(&database, bond), (SecurityKind::Bond, KindSource::User));

    let etf = database.add_security(share_draft("IE00B4L5Y983", "Core World UCITS ETF")).unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Etf, KindSource::Guessed));
    // A guess follows the name.
    database.update_security(etf, share_draft("IE00B4L5Y983", "Physical Gold ETC")).unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Etc, KindSource::Guessed));

    database.set_security_kind(etf, Some(SecurityKind::Fund)).unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Fund, KindSource::User));
    // A choice of the user's stays, whatever the name.
    database.update_security(etf, share_draft("IE00B4L5Y983", "Core World UCITS ETF")).unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Fund, KindSource::User));
    database
        .update_security(etf, SecurityDraft { kind: Some(SecurityKind::Stock), ..share_draft("IE00B4L5Y983", "X") })
        .unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Stock, KindSource::User));

    // Back to the guess.
    database.update_security(etf, share_draft("IE00B4L5Y983", "Core World UCITS ETF")).unwrap();
    database.set_security_kind(etf, None).unwrap();
    assert_eq!(kind(&database, etf), (SecurityKind::Etf, KindSource::Guessed));
    assert_eq!(database.set_security_kind(99, None), Err(DepotError::UnknownSecurity));
}

#[test]
fn a_manual_depot_s_position_is_what_the_entries_hold_at_the_newest_price() {
    use calc::{CostBasis, CostSource};
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "10", 100_500)).unwrap();
    database.record_manual_snapshot(DEPOT, date(10), &[(share, per_unit("110"))]).unwrap();
    database.add_security_entry(DEPOT, buy(share, 12, "5", 60_500)).unwrap();

    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, None);
    assert_eq!(
        figures.cost_basis,
        CostBasis { source: CostSource::Entries, cost: Some(eur(161_000)), bank_unused: None }
    );
    assert_eq!(figures.value, Some(eur(165_000)), "15 × 110,00");
    assert_eq!(figures.unrealised.unwrap().amount, eur(4_000));
    assert_eq!(database.depot_position(GIRO, share), None);
    assert_eq!(database.depot_position_ids(DEPOT), [share]);
}

#[test]
fn a_bank_depot_s_position_compares_the_entries_with_the_statement() {
    use calc::{CostSource, QuantityMatch};
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "15", 72_300)).unwrap();
    let listed = SnapshotPosition {
        security_id: share,
        quantity: units("25"),
        price: Some(per_unit("50")),
        price_date: None,
        value: Some(eur(125_000)),
        bank_cost_price: Some(per_unit("48.20")),
        bank_purchase_date: None,
        extras: BankExtras::default(),
    };
    database.add_depot_snapshot(bank_snapshot(20, Some(eur(125_000)), vec![listed])).unwrap();

    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert!(matches!(figures.quantity_match, Some(QuantityMatch::Fewer { .. })), "{figures:?}");
    assert_eq!((figures.cost_basis.source, figures.cost_basis.cost), (CostSource::Bank, Some(eur(120_500))));
    assert_eq!(figures.unrealised.unwrap().amount, eur(4_500));

    let missing = EntryDraft {
        kind: EntryKind::TransferIn { quantity: units("10"), cost: Some(eur(48_200)) },
        ..buy(share, 2, "1", 0)
    };
    database.add_security_entry(DEPOT, missing).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(QuantityMatch::Equal));
    assert_eq!((figures.cost_basis.source, figures.cost_basis.cost), (CostSource::Entries, Some(eur(120_500))));

    // The bank no longer lists it.
    database.add_depot_snapshot(bank_snapshot(21, Some(eur(0)), vec![])).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(QuantityMatch::NotListed { entries: dec("25") }));
    assert_eq!((figures.cost_basis.source, figures.value, figures.unrealised), (CostSource::Unknown, None, None));
}

fn listed(security_id: u64, value: Option<Money>) -> SnapshotPosition {
    SnapshotPosition {
        security_id,
        quantity: units("1"),
        price: None,
        price_date: None,
        value,
        bank_cost_price: None,
        bank_purchase_date: None,
        extras: BankExtras::default(),
    }
}

#[test]
fn a_position_history_starts_when_listed_counts_a_sale_as_zero_and_skips_unknown_values() {
    let (mut database, share, bond) = database();
    let snapshots = [
        (1, vec![listed(bond, Some(eur(100)))]),
        (2, vec![listed(bond, Some(eur(100))), listed(share, Some(eur(1_000)))]),
        (3, vec![listed(bond, Some(eur(100))), listed(share, None)]),
        (5, vec![listed(bond, Some(eur(100))), listed(share, Some(usd(1_300)))]),
        (6, vec![listed(bond, Some(eur(100))), listed(share, Some(eur(1_200)))]),
        (8, vec![listed(bond, Some(eur(100)))]),
    ];
    for (day, positions) in snapshots {
        database.add_depot_snapshot(bank_snapshot(day, None, positions)).unwrap();
    }

    let history = database.depot_position_history(DEPOT, share, BalancePeriod::Day);

    let point = |day, minor| BalancePoint { period_start: date(day), balance: eur(minor), missing: 0 };
    // Day 1: not yet listed; days 3 to 5: no value in euros, carried over.
    assert_eq!(
        history,
        [
            point(2, 1_000),
            point(3, 1_000),
            point(4, 1_000),
            point(5, 1_000),
            point(6, 1_200),
            point(7, 1_200),
            point(8, 0)
        ]
    );
    assert!(database.depot_position_history(GIRO, share, BalancePeriod::Day).is_empty(), "not a depot");
    assert!(database.depot_position_history(DEPOT, 999, BalancePeriod::Day).is_empty(), "never listed");
}

#[test]
fn a_position_history_takes_each_periods_newest_value() {
    let (mut database, share, _) = database();
    for (day, value) in [(4, 1_000), (5, 1_100), (11, 1_300)] {
        database.add_depot_snapshot(bank_snapshot(day, None, vec![listed(share, Some(eur(value)))])).unwrap();
    }

    let weeks = database.depot_position_history(DEPOT, share, BalancePeriod::Week);

    // 2026-05-04 is a Monday: the 4th and 5th share a week.
    assert_eq!(weeks.iter().map(|point| point.balance).collect::<Vec<_>>(), [eur(1_100), eur(1_300)]);
    assert_eq!(weeks[0].period_start, date(4));
}

#[test]
fn dividends_received_add_up_the_attributed_payments_in_the_depots_currency() {
    let (mut database, share, bond) = database();
    let pay = |database: &mut Database, minor| {
        let transaction = Transaction { amount: eur(minor), booking_date: date(3), ..Transaction::default() };
        database.add_transaction(GIRO, transaction).unwrap()
    };
    let first = pay(&mut database, 1_250);
    let second = pay(&mut database, 750);
    let in_dollars = {
        let transaction = Transaction { amount: usd(500), booking_date: date(3), ..Transaction::default() };
        database.add_transaction(GIRO, transaction).unwrap()
    };
    assert_eq!(database.depot_dividends(DEPOT, share), Ok(None), "none attributed");
    for transaction in [first, second, in_dollars] {
        database.set_dividend_link(DEPOT, transaction, Some(share)).unwrap();
    }

    assert_eq!(database.depot_dividends(DEPOT, share), Ok(Some(eur(2_000))));
    assert_eq!(database.depot_dividends(DEPOT, bond), Ok(None));
    assert_eq!(database.depot_dividends(GIRO, share), Ok(None), "not a depot");
}

#[test]
fn an_account_becomes_a_depot_only_without_transactions_and_stops_only_without_depot_data() {
    use AccountType::{Checking, Depot, Savings};
    let cases = [
        (Checking, Depot, false, false, Ok(())),
        (Checking, Depot, true, false, Err(AccountTypeError::HasTransactions)),
        (Depot, Checking, false, false, Ok(())),
        (Depot, Savings, false, true, Err(AccountTypeError::HasEntries)),
        (Depot, Depot, true, true, Ok(())),
        (Checking, Savings, true, false, Ok(())),
    ];
    for (current, target, transactions, depot_data, expected) in cases {
        assert_eq!(
            account_type_change(current, target, transactions, depot_data),
            expected,
            "{current:?} → {target:?}"
        );
    }
}

#[test]
fn changing_an_account_s_type_keeps_the_rules() {
    let (mut database, share, _) = database();
    database.account_mut(GIRO).unwrap().available_balance = Some(eur(100));
    database.add_transaction(GIRO, Transaction { amount: eur(-500), ..Transaction::default() }).unwrap();
    assert_eq!(database.set_account_type(GIRO, AccountType::Depot), Err(AccountTypeError::HasTransactions));
    assert_eq!(database.set_account_type(99, AccountType::Depot), Err(AccountTypeError::UnknownAccount));

    let empty = database.add_account("Bank", "Linked".into(), AccountType::Checking, eur(0));
    database.account_mut(empty).unwrap().available_balance = Some(eur(100));
    assert_eq!(database.set_account_type(empty, AccountType::Depot), Ok(()));
    let account = database.account(empty).unwrap();
    assert_eq!((account.account_type, account.available_balance), (AccountType::Depot, None));
    assert!(!database.has_depot_data(empty));
    assert_eq!(database.set_account_type(empty, AccountType::Investment), Ok(()));

    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert!(database.has_depot_data(DEPOT));
    assert_eq!(database.set_account_type(DEPOT, AccountType::Savings), Err(AccountTypeError::HasEntries));
    assert_eq!(database.account(DEPOT).unwrap().account_type, AccountType::Depot);
}

#[test]
fn deleting_a_depot_names_its_entries_and_snapshots() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.add_security_entry(DEPOT, buy(share, 2, "1", 100)).unwrap();
    database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("2"))]).unwrap();
    let deletion = database.account_deletion(DEPOT).unwrap();
    assert_eq!((deletion.security_entries, deletion.depot_snapshots), (2, 1));
    assert_eq!(database.account_deletion(GIRO).unwrap(), crate::AccountDeletion::default());
}

fn statement_position(security_id: u64, quantity: &str, cost_price: Option<&str>) -> SnapshotPosition {
    SnapshotPosition {
        security_id,
        quantity: units(quantity),
        price: None,
        price_date: None,
        value: None,
        bank_cost_price: cost_price.map(per_unit),
        bank_purchase_date: None,
        extras: BankExtras::default(),
    }
}

#[test]
fn what_the_entries_lack_is_estimated_from_the_bank_s_average_price() {
    let (mut database, share, _) = database();
    assert_eq!(database.missing_entry_date(DEPOT, share), None, "no statement");
    database.add_security_entry(DEPOT, buy(share, 10, "15", 72_300)).unwrap();
    database.add_depot_snapshot(bank_snapshot(20, None, vec![statement_position(share, "25", Some("48.20"))])).unwrap();

    // The day before the oldest entry, settled then.
    let estimate = database.bank_average_estimate(DEPOT, share).unwrap();
    assert_eq!((estimate.date, estimate.settlement_date), (date(9), Some(date(9))));
    assert_eq!(estimate.kind, EntryKind::TransferIn { quantity: units("10"), cost: Some(eur(48_200)) });
    database.add_security_entry(DEPOT, estimate).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(calc::QuantityMatch::Equal));
    assert_eq!(database.bank_average_estimate(DEPOT, share), None, "nothing left to explain");

    // The bank's purchase day wins; never after the statement.
    let mut position = statement_position(share, "30", Some("48.20"));
    position.bank_purchase_date = Some(date(28));
    database.add_depot_snapshot(bank_snapshot(21, None, vec![position])).unwrap();
    assert_eq!(database.missing_entry_date(DEPOT, share), Some(date(21)));
    // Without an average price there is no estimate.
    database.add_depot_snapshot(bank_snapshot(22, None, vec![statement_position(share, "30", None)])).unwrap();
    assert_eq!(database.bank_average_estimate(DEPOT, share), None);
    // A manual snapshot isn't a statement.
    let (mut manual, share, _) = self::database();
    manual.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("2"))]).unwrap();
    assert_eq!(manual.missing_entry_date(DEPOT, share), None);
}

#[test]
fn a_split_is_suggested_on_the_day_the_bank_s_quantity_changed_without_entries() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "10", 300_000)).unwrap();
    database.add_depot_snapshot(bank_snapshot(6, None, vec![statement_position(share, "10", None)])).unwrap();
    assert_eq!(database.suggested_split(DEPOT, share), None, "explained");
    database.add_depot_snapshot(bank_snapshot(13, None, vec![statement_position(share, "40", None)])).unwrap();
    database.add_depot_snapshot(bank_snapshot(20, None, vec![statement_position(share, "40", None)])).unwrap();
    assert_eq!(database.suggested_split(DEPOT, share), Some((4, 1, date(13))));

    let (new, old, day) = database.suggested_split(DEPOT, share).unwrap();
    let split = EntryDraft { kind: EntryKind::Split { new, old }, ..buy(share, day.day(), "1", 0) };
    database.add_security_entry(DEPOT, split).unwrap();
    assert_eq!(database.suggested_split(DEPOT, share), None);
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(calc::QuantityMatch::Equal));
}

fn priced(security_id: u64, quantity: &str, value: i64) -> SnapshotPosition {
    SnapshotPosition {
        security_id,
        quantity: units(quantity),
        price: None,
        price_date: None,
        value: Some(eur(value)),
        bank_cost_price: None,
        bank_purchase_date: None,
        extras: BankExtras::default(),
    }
}

#[test]
fn entries_after_the_statement_day_don_t_change_its_gain() {
    use calc::{CostSource, QuantityMatch};
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 4, "10", 90_000)).unwrap();
    database.add_depot_snapshot(bank_snapshot(20, Some(eur(100_000)), vec![priced(share, "10", 100_000)])).unwrap();
    // A savings plan's purchase on the statement's day (Wednesday 20 May),
    // settled on Friday: the statement doesn't hold it yet.
    database.add_security_entry(DEPOT, buy(share, 20, "1", 10_000)).unwrap();

    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();

    assert_eq!(figures.quantity_match, Some(QuantityMatch::Equal));
    assert_eq!((figures.cost_basis.source, figures.cost_basis.cost), (CostSource::Entries, Some(eur(90_000))));
    assert_eq!(figures.unrealised.unwrap().amount, eur(10_000), "no loss of the purchase's amount");

    // A sale after the statement: its value still holds what was sold.
    database.add_security_entry(DEPOT, sell(share, 25, "5")).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.cost_basis.cost, Some(eur(90_000)));
    assert_eq!(figures.unrealised.unwrap().amount, eur(10_000));

    // A statement that counts by trade date holds the purchase already.
    database.add_depot_snapshot(bank_snapshot(21, Some(eur(121_000)), vec![priced(share, "11", 121_000)])).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(QuantityMatch::Equal));
    assert_eq!(figures.cost_basis.cost, Some(eur(100_000)));
    assert_eq!(figures.unrealised.unwrap().amount, eur(21_000));
}

#[test]
fn a_carried_price_outlives_the_snapshot_it_came_from() {
    // The reported loss: thinning dropped the snapshot whose price a later
    // one carried; revaluing then lost the price, the total and the
    // balance.
    let (mut database, share, _) = database();
    let other = database.add_security(share_draft("US0378331005", "Other Share")).unwrap();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    database.add_security_entry(DEPOT, buy(other, 1, "2", 100)).unwrap();
    // Saturday and Sunday: one ISO week.
    database.record_manual_snapshot(DEPOT, date(2), &[(share, per_unit("10")), (other, per_unit("1"))]).unwrap();
    database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("11"))]).unwrap();

    // Months later: the 2nd is thinned away, the 3rd is its week's newest.
    let autumn = Date::new(2026, 9, 1).unwrap();
    database.record_manual_snapshot(DEPOT, autumn, &[(share, per_unit("12"))]).unwrap();

    let snapshots = database.depot_snapshots(DEPOT);
    assert_eq!(snapshots.iter().map(|snapshot| snapshot.as_of).collect::<Vec<_>>(), [date(3), autumn]);
    for snapshot in snapshots {
        let carried = snapshot.positions.iter().find(|p| p.security_id == other).unwrap();
        assert_eq!((carried.price, carried.price_date), (Some(per_unit("1")), Some(date(2))), "{}", snapshot.as_of);
        assert_eq!(carried.value, Some(eur(200)));
    }
    assert_eq!(database.depot_valuation(DEPOT).unwrap().as_of, autumn);
    assert_eq!(database.account(DEPOT).unwrap().balance, eur(1_400));
    assert_balance_invariant(&database);
}

#[test]
fn prices_for_a_day_the_history_wouldn_t_keep_are_refused() {
    let (mut database, share, _) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    let autumn = Date::new(2026, 9, 1).unwrap();
    database.record_manual_snapshot(DEPOT, autumn, &[(share, per_unit("12"))]).unwrap();
    database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("11"))]).unwrap();

    // Its week's newest record (the 3rd) would replace it at once.
    assert_eq!(
        database.record_manual_snapshot(DEPOT, date(2), &[(share, per_unit("10"))]),
        Err(DepotError::SnapshotNotKept)
    );

    assert_eq!(database.depot_snapshots(DEPOT).len(), 2, "nothing changed");
    assert_eq!(database.record_manual_snapshot(DEPOT, date(3), &[(share, per_unit("9"))]), Ok(()), "replaced");
}

#[test]
fn an_incomplete_statement_says_nothing_about_what_it_leaves_out() {
    use calc::QuantityMatch;
    let (mut database, share, bond) = database();
    database.add_security_entry(DEPOT, buy(share, 1, "10", 90_000)).unwrap();
    let complete = vec![priced(share, "10", 100_000), priced(bond, "1", 5_000)];
    database.add_depot_snapshot(bank_snapshot(10, Some(eur(105_000)), complete)).unwrap();
    // Positions the backend couldn't read: the share is left out.
    let incomplete = DepotSnapshot { incomplete: true, ..bank_snapshot(11, None, vec![priced(bond, "1", 5_100)]) };
    database.add_depot_snapshot(incomplete).unwrap();

    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(QuantityMatch::Equal), "not sold: compared with the 10th");
    assert_eq!(figures.value, Some(eur(100_000)));
    assert_eq!(database.position_statement(DEPOT, share).map(|s| s.as_of), Some(date(10)));
    assert_eq!(database.position_statement(DEPOT, bond).map(|s| s.as_of), Some(date(11)));
    assert_eq!(database.depot_position_ids(DEPOT), [share, bond]);
    let history = database.depot_position_history(DEPOT, share, BalancePeriod::Day);
    let balances: Vec<Money> = history.iter().map(|point| point.balance).collect();
    assert_eq!(balances, [eur(100_000)], "no zero for the 11th");

    // A complete statement without it: sold.
    database.add_depot_snapshot(bank_snapshot(12, Some(eur(5_100)), vec![priced(bond, "1", 5_100)])).unwrap();
    let figures = database.depot_position(DEPOT, share).unwrap().unwrap();
    assert_eq!(figures.quantity_match, Some(QuantityMatch::NotListed { entries: dec("10") }));
    let history = database.depot_position_history(DEPOT, share, BalancePeriod::Day);
    assert_eq!(history.last().map(|point| point.balance), Some(eur(0)));
}

#[test]
fn a_depot_without_entries_becomes_another_type_without_its_snapshots() {
    let (mut database, share, _) = database();
    database.add_depot_snapshot(bank_snapshot(1, Some(eur(5_000)), vec![priced(share, "1", 5_000)])).unwrap();
    assert_eq!(database.depot_snapshots(DEPOT).len(), 1);

    assert_eq!(database.set_account_type(DEPOT, AccountType::Checking), Ok(()));

    assert_eq!(database.account(DEPOT).unwrap().account_type, AccountType::Checking);
    assert!(database.depot_snapshots(DEPOT).is_empty());
    assert!(!database.has_depot_data(DEPOT));
    assert_eq!(database.set_account_type(DEPOT, AccountType::Depot), Ok(()), "and back");
    database.add_security_entry(DEPOT, buy(share, 1, "1", 100)).unwrap();
    assert_eq!(database.set_account_type(DEPOT, AccountType::Checking), Err(AccountTypeError::HasEntries));
}

#[test]
fn clearing_a_reference_account_is_remembered() {
    let (mut database, ..) = database();
    let unset = |database: &Database| database.account(DEPOT).unwrap().reference_unset();
    assert!(unset(&database));
    database.set_reference_account(DEPOT, None).unwrap();
    assert!(unset(&database), "none to clear: still none chosen");

    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();
    database.set_reference_account(DEPOT, None).unwrap();
    assert!(!unset(&database), "the user cleared it");
    assert_eq!(database.reference_account(DEPOT), None);

    // A deleted reference account leaves none chosen.
    database.set_reference_account(DEPOT, Some(GIRO)).unwrap();
    assert!(database.remove_account(GIRO));
    assert!(unset(&database));
}
