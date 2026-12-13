/* extras/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::keys::*;
use super::*;
use crate::Money;

fn date(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

fn amount(value: &str, currency: &str) -> ExactAmount {
    ExactAmount { value: value.parse().unwrap(), currency: Currency::new(currency).unwrap() }
}

fn moment() -> Moment {
    Moment { date: date(4), time: Some(TimeOfDay::new(45_296, Some(-330)).unwrap()) }
}

fn record(name: &str) -> Record {
    let mut record = Record::builder();
    record.text(NAME, name).put(AMOUNT, amount("-12.50", "EUR"));
    record.build().unwrap()
}

/// One value of every shape.
fn every_shape() -> BankExtras {
    let mut extras = BankExtras::builder();
    extras
        .mark(REVERSAL, true)
        .put(BATCH_COUNT, -3)
        .text(ISO_CODE, "PMNT/RCDT/ESCT")
        .put(DUE_DATE, date(3))
        .put(BALANCE_AT, moment())
        .put(EXCHANGE_RATE, "1.08315".parse::<Decimal>().unwrap())
        .put(EXCHANGE_FROM, Currency::EUR)
        .put(ORIGINAL_AMOUNT, amount("12.345", "USD"))
        .records(PARTS, vec![record("Erika Mustermann"), record("Max Mustermann")]);
    extras.build()
}

fn encoded<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    postcard::to_stdvec(value).unwrap()
}

/// The table of keys and shapes is part of the on-disk format: a line is
/// only ever added here, never changed or removed.
#[test]
fn the_number_and_shape_of_every_key_are_fixed() {
    let table: Vec<String> = ALL
        .iter()
        .map(|key| match key.records {
            Some(scope) => format!("{} {} {:?} of {scope:?}", key.number, key.name, key.shape),
            None => format!("{} {} {:?}", key.number, key.name, key.shape),
        })
        .collect();
    assert_eq!(table.join("\n"), include_str!("keys.txt").trim_end());
    assert!(ALL.windows(2).all(|pair| pair[0].number < pair[1].number), "sorted by number, each used once");
}

#[test]
fn the_encoding_of_every_shape_is_fixed() {
    let date = [0xd4, 0x1f, 5, 4];
    let one = |key: u16, value: &[u8]| [&[1, u8::try_from(key).unwrap()], value].concat();
    let extras = |set: &dyn Fn(&mut ExtrasBuilder)| {
        let mut extras = BankExtras::builder();
        set(&mut extras);
        encoded(&extras.build())
    };
    assert_eq!(encoded(&BankExtras::default()), [0], "nothing costs one byte");
    assert_eq!(extras(&|e| _ = e.mark(REVERSAL, true)), one(6, &[0, 0]));
    assert_eq!(extras(&|e| _ = e.put(BATCH_COUNT, 12)), one(20, &[0, 1, 24]));
    assert_eq!(extras(&|e| _ = e.text(ISO_CODE, "ab")), one(1, &[0, 2, 2, b'a', b'b']));
    assert_eq!(extras(&|e| _ = e.put(DUE_DATE, self::date(4))), one(82, &[&[0, 3], &date[..]].concat()));
    let with_time = [&[0, 4], &date[..], &[1, 0xf0, 0xe1, 2, 1, 0x93, 5]].concat();
    assert_eq!(extras(&|e| _ = e.put(BALANCE_AT, moment())), one(75, &with_time));
    let without_time = Moment { time: None, ..moment() };
    assert_eq!(extras(&|e| _ = e.put(BALANCE_AT, without_time)), one(75, &[&[0, 4], &date[..], &[0]].concat()));
    assert_eq!(extras(&|e| _ = e.put(EXCHANGE_RATE, Decimal::new(15, 1).unwrap())), one(91, &[0, 5, 30, 1]));
    assert_eq!(extras(&|e| _ = e.put(EXCHANGE_FROM, Currency::EUR)), one(92, &[0, 6, 3, b'E', b'U', b'R']));
    assert_eq!(extras(&|e| _ = e.put(CHARGES, amount("1.5", "EUR"))), one(3, &[0, 7, 30, 1, 3, b'E', b'U', b'R']));
    let mut name = Record::builder();
    name.text(NAME, "A");
    let names = vec![name.build().unwrap()];
    assert_eq!(extras(&|e| _ = e.records(PARTS, names.clone())), one(22, &[1, 1, 1, 30, 2, 1, b'A']));
}

#[test]
fn every_shape_is_read_back() {
    let extras = every_shape();
    let decoded: BankExtras = postcard::from_bytes(&encoded(&extras)).unwrap();

    assert_eq!(decoded, extras);
    assert!(decoded.has(REVERSAL));
    assert_eq!(decoded.get(BATCH_COUNT), Some(-3));
    assert_eq!(decoded.text(ISO_CODE), Some("PMNT/RCDT/ESCT"));
    assert_eq!(decoded.get(DUE_DATE), Some(date(3)));
    assert_eq!(decoded.get(BALANCE_AT), Some(moment()));
    assert_eq!(decoded.get(EXCHANGE_RATE).map(|rate| rate.to_string()).as_deref(), Some("1.08315"));
    assert_eq!(decoded.get(EXCHANGE_FROM), Some(Currency::EUR));
    assert_eq!(decoded.get(ORIGINAL_AMOUNT), Some(amount("12.345", "USD")));
    let names: Vec<_> = decoded.records(PARTS).iter().map(|part| part.text(NAME)).collect();
    assert_eq!(names, [Some("Erika Mustermann"), Some("Max Mustermann")]);
}

#[test]
fn what_is_missing_reads_as_nothing() {
    let extras = BankExtras::default();
    assert!(extras.is_empty() && !extras.has(REVERSAL));
    assert_eq!((extras.get(CHARGES), extras.text(ISO_CODE), extras.records(PARTS).len()), (None, None, 0));
}

/// Data with more levels than a list of records has: a batch whose
/// payments have several invoices each, as two lists, the second naming
/// the payment its records belong to.
#[test]
fn the_lists_of_a_record_are_kept_beside_it() {
    let invoice = |owner, number: &str| {
        nested(owner, REFERRED_DOCUMENTS, |invoice| _ = invoice.text(DOCUMENT_NUMBER, number).put(DAY, date(1)))
    };
    let mut extras = BankExtras::builder();
    let rate = nested(2, EXCHANGE_RATES, |rate| _ = rate.put(EXCHANGE_FROM, Currency::EUR));
    extras.records(PARTS, vec![record("A"), record("B")]);
    extras.records(NESTED, vec![invoice(1, "R-1"), invoice(2, "R-2"), rate, invoice(2, "R-3")]);

    let decoded: BankExtras = postcard::from_bytes(&encoded(&extras.build())).unwrap();

    assert_eq!(decoded.check(Scope::Transaction), Ok(()));
    let numbers = |owner| -> Vec<_> {
        decoded.nested(REFERRED_DOCUMENTS, owner).map(|invoice| invoice.text(DOCUMENT_NUMBER).unwrap()).collect()
    };
    assert_eq!((numbers(1), numbers(2), numbers(3)), (vec!["R-1"], vec!["R-2", "R-3"], vec![]));
    assert_eq!(decoded.nested(EXCHANGE_RATES, 2).count(), 1);
}

/// A nested record has what the list it names has, nothing else.
#[test]
fn nested_records_are_checked_as_what_they_are() {
    let of = |owner, list, set: &dyn Fn(&mut RecordBuilder)| {
        check(Scope::Transaction, |e| _ = e.records(NESTED, vec![nested(owner, list, set)]))
    };
    assert_eq!(of(1, EXCHANGE_RATES, &|r| _ = r.put(EXCHANGE_FROM, Currency::EUR)), Ok(()));
    assert_eq!(of(1, EXCHANGE_RATES, &|r| _ = r.text(LABEL, "x")), Err("a key that doesn't belong here"));
    for (owner, list) in [(0, EXCHANGE_RATES), (1, NESTED), (1, Key::new(ISO_CODE.number())), (1, Key::new(65_000))] {
        assert_eq!(of(owner, list, &|_| ()), Err("a nested record of no list"), "{owner} {}", list.number());
    }
}

/// A database written by a newer build: what this one doesn't know stays.
#[test]
fn unknown_keys_survive_an_edit() {
    const NEWER: Key<str> = Key::new(65_000);
    assert!(spec(NEWER.number()).is_none());
    let mut newer = BankExtras::builder();
    newer.text(NEWER, "from the future").text(ISO_CODE, "a");
    let stored = encoded(&newer.build());

    let read: BankExtras = postcard::from_bytes(&stored).unwrap();
    let mut edited = read.edit();
    edited.text(ISO_CODE, "b").put(BATCH_COUNT, 2);
    let edited: BankExtras = postcard::from_bytes(&encoded(&edited.build())).unwrap();

    assert_eq!(edited.text(NEWER), Some("from the future"));
    assert_eq!((edited.text(ISO_CODE), edited.get(BATCH_COUNT)), (Some("b"), Some(2)));
    assert_eq!(read.text(ISO_CODE), Some("a"), "the original is unchanged");
}

#[test]
fn keys_out_of_order_or_twice_are_refused() {
    let item = |key: u8| [key, 0, 0];
    for (keys, valid) in [([1u8, 2], true), ([2, 1], false), ([2, 2], false)] {
        let set = [&[2][..], &item(keys[0]), &item(keys[1])].concat();
        assert_eq!(postcard::from_bytes::<BankExtras>(&set).is_ok(), valid, "{keys:?}");
        let records = [&[1, 22, 1, 1, 2][..], &[keys[0], 0, keys[1], 0]].concat();
        assert_eq!(postcard::from_bytes::<BankExtras>(&records).is_ok(), valid, "a record with {keys:?}");
    }
}

#[test]
fn values_that_dont_exist_are_refused() {
    let moment = encoded(&{
        let mut extras = BankExtras::builder();
        extras.put(BALANCE_AT, moment());
        extras.build()
    });
    let with = |at: usize, byte: u8| {
        let mut bytes = moment.clone();
        bytes[at] = byte;
        postcard::from_bytes::<BankExtras>(&bytes)
    };
    assert!(with(7, 31).is_ok(), "31 May");
    assert!(with(7, 32).is_err(), "32 May");
    assert!(with(11, 6).is_err(), "a time after midnight");
    assert!(with(3, 8).is_err(), "an unknown shape");
}

#[test]
fn times_of_day_exist() {
    assert!(TimeOfDay::new(86_399, Some(14 * 60)).is_ok());
    assert!(TimeOfDay::new(86_400, None).is_err());
    assert!(TimeOfDay::new(0, Some(14 * 60 + 1)).is_err());
    assert!(TimeOfDay::new(0, Some(i16::MIN)).is_err());
}

#[test]
fn exact_amounts_become_money_only_exactly() {
    for minor in [0, -1, 1_250, i64::MAX] {
        let of_yen = Money::from_minor(minor, Currency::new("JPY").unwrap());
        for money in [Money::from_minor(minor, Currency::EUR), of_yen] {
            assert_eq!(ExactAmount::of(money).unwrap().to_money(), Some(money));
        }
    }
    assert_eq!(ExactAmount::of(Money::from_minor(i64::MIN, Currency::EUR)), None);
    let money = |value: &str, currency: &str| amount(value, currency).to_money();
    let of = |minor, currency: &str| Some(Money::from_minor(minor, Currency::new(currency).unwrap()));
    assert_eq!(money("12.5", "EUR"), of(1_250, "EUR"));
    assert_eq!(money("-12.5000", "EUR"), of(-1_250, "EUR"));
    assert_eq!(money("500", "JPY"), of(500, "JPY"));
    assert_eq!(money("12.345", "EUR"), None);
    assert_eq!(money("9223372036854775807", "EUR"), None, "beyond 64 bits in cents");
    assert_eq!(amount("-1.50", "EUR").abs(), amount("1.5", "EUR"));
}

#[test]
fn blank_values_are_left_out_and_texts_cut() {
    let mut extras = BankExtras::builder();
    extras.text(ISO_CODE, " ").text(BANK_CODE, None).put(CHARGES, None).mark(REVERSAL, false).records(PARTS, vec![]);
    assert!(extras.clone().build().is_empty());
    assert!(Record::builder().build().is_none());

    extras.text(ISO_CODE, &*format!("a\0b{}", "ä".repeat(MAX_TEXT)));
    let text = extras.build();
    let text = text.text(ISO_CODE).unwrap();
    assert!(text.starts_with("abä") && text.len() <= MAX_TEXT && text.len() > MAX_TEXT - 2);
}

#[test]
fn filling_adds_only_what_is_missing() {
    let build = |set: &dyn Fn(&mut ExtrasBuilder)| {
        let mut extras = BankExtras::builder();
        set(&mut extras);
        extras.build()
    };
    let mut stored = build(&|e| _ = e.text(ISO_CODE, "stored").put(BATCH_COUNT, 3));
    let other = build(&|e| _ = e.text(ISO_CODE, "other").text(BANK_CODE, "12030000").mark(REVERSAL, true));

    assert!(stored.fill_from(&other));
    assert_eq!((stored.text(ISO_CODE), stored.text(BANK_CODE)), (Some("stored"), Some("12030000")));
    assert!(stored.has(REVERSAL) && stored.get(BATCH_COUNT) == Some(3));
    assert_eq!(postcard::from_bytes::<BankExtras>(&encoded(&stored)).unwrap(), stored, "still sorted");

    let before = stored.clone();
    assert!(!stored.fill_from(&other), "nothing left to add");
    assert!(Arc::ptr_eq(stored.0.as_ref().unwrap(), before.0.as_ref().unwrap()), "nothing copied");
    assert!(!stored.fill_from(&BankExtras::default()));
}

/// The bank's parts are complete: "3 left out" of another source, which
/// names other parts, would say they aren't.
#[test]
fn filling_never_mixes_the_parts_of_two_sources() {
    let parts = |left_out: Option<i64>| {
        let mut extras = BankExtras::builder();
        extras.records(PARTS, vec![record("A")]).put(PARTS_LEFT_OUT, left_out);
        extras.build()
    };
    let mut complete = parts(None);
    assert!(!complete.fill_from(&parts(Some(3))));
    let mut none = BankExtras::default();
    assert!(none.fill_from(&parts(Some(3))));
    assert_eq!((none.records(PARTS).len(), none.get(PARTS_LEFT_OUT)), (1, Some(3)));
}

/// Names, accounts and amounts never get into a log or a panic.
#[test]
fn debug_names_keys_and_shapes_but_no_value() {
    let text = format!("{:?}", every_shape());
    assert!(text.contains("ISO_CODE: Text") && text.contains("PARTS: Records(2)"), "{text}");
    for value in ["PMNT", "12", "USD", "EUR", "Mustermann", "2026", "1.08"] {
        assert!(!text.contains(value), "{value} in {text}");
    }
    assert_eq!(format!("{:?}", record("Erika")), "{NAME: Text, AMOUNT: Amount}");
}

// -- What may cross from the helper ------------------------------------------------

fn check(scope: Scope, set: impl FnOnce(&mut ExtrasBuilder)) -> Result<(), &'static str> {
    let mut extras = BankExtras::builder();
    set(&mut extras);
    extras.build().check(scope)
}

/// A value of `key`'s shape, as large as its limits allow for a text.
fn sample(key: &KeySpec) -> Value {
    Value::Plain(match key.shape {
        Shape::Flag => Scalar::Flag,
        Shape::Number => Scalar::Number(i64::MIN),
        Shape::Text => Scalar::Text("x".repeat(key.max_text).into()),
        Shape::Date => Scalar::Date(Date::new(9999, 12, 31).unwrap()),
        Shape::Moment => Scalar::Moment(moment()),
        Shape::Decimal => Scalar::Decimal(Decimal::new(-i64::MAX, 18).unwrap()),
        Shape::Currency => Scalar::Currency(Currency::EUR),
        Shape::Amount => {
            Scalar::Amount(ExactAmount { value: Decimal::new(-i64::MAX, 18).unwrap(), currency: Currency::EUR })
        }
        Shape::Records => {
            let field = |field: &KeySpec| match sample(field) {
                Value::Plain(value) => Item { key: field.number, value },
                Value::Records(_) => panic!("{}: a list in a record", field.name),
            };
            let scope = key.records.unwrap();
            if scope == Scope::Nested {
                return Value::Records(
                    [nested(1, EXCHANGE_RATES, |rate| _ = rate.put(EXCHANGE_FROM, Currency::EUR))].into(),
                );
            }
            let fields: Box<[_]> = ALL.iter().filter(|f| f.scopes & scope.bit() != 0).map(field).collect();
            assert!(!fields.is_empty(), "{}: records without fields", key.name);
            return Value::Records([Record(fields)].into());
        }
    })
}

/// A record of `list` that belongs to the `owner`th record of another one.
fn nested(owner: i64, list: Key<[Record]>, set: impl FnOnce(&mut RecordBuilder)) -> Record {
    let mut record = Record::builder();
    record.put(OWNER_NUMBER, owner).put(LIST, i64::from(list.number()));
    set(&mut record);
    record.build().unwrap()
}

const HOLDERS: [Scope; 9] = [
    Scope::Transaction,
    Scope::Account,
    Scope::Statement,
    Scope::Security,
    Scope::Holdings,
    Scope::Position,
    Scope::Movement,
    Scope::Document,
    Scope::Order,
];

/// Every key with a value as large as it may be, in every scope: admitted
/// exactly where the table says, and never larger than estimated.
#[test]
fn a_key_is_admitted_only_where_it_belongs() {
    for key in ALL {
        let extras = BankExtras(Some([Item { key: key.number, value: sample(key) }].into()));
        for scope in HOLDERS {
            assert_eq!(extras.check(scope).is_ok(), key.scopes & scope.bit() != 0, "{} in {scope:?}", key.name);
        }
        let length = encoded(&extras).len();
        assert!((length..length + 100 + length / 4).contains(&extras.size()), "{}: {length} bytes", key.name);
    }
}

#[test]
fn what_only_the_app_adds_never_comes_from_the_helper() {
    for key in [LEARNED_IBAN, LEARNED_PURPOSE, ORDER_PAYEE_NAME, ORDER_PAYEE_IBAN, ORDER_PAYEE_BIC] {
        assert_eq!(check(Scope::Transaction, |e| _ = e.text(key, "x")), Err("a key that doesn't belong here"));
    }
    assert!(check(Scope::Account, |e| _ = e.put(READ_EARLIER_THROUGH, 1)).is_err());
}

/// A later balance replaces all the bank said with the earlier one, but
/// neither the app's note nor what another version stored.
#[test]
fn an_update_replaces_only_what_the_bank_says_about_the_scope() {
    let unknown: Key<i64> = Key::new(65_000);
    let mut stored = BankExtras::builder();
    stored.text(PRODUCT_NAME, "Giro").put(DUE_DATE, date(1)).put(READ_EARLIER_THROUGH, 7).put(unknown, 1);
    let mut latest = BankExtras::builder();
    latest.text(PRODUCT_NAME, "Giro Plus").put(READ_EARLIER_THROUGH, 99);

    let updated = stored.clone().build().updated(Scope::Account, &latest.build());

    let mut expected = BankExtras::builder();
    expected.text(PRODUCT_NAME, "Giro Plus").put(READ_EARLIER_THROUGH, 7).put(unknown, 1);
    assert_eq!(updated, expected.build());
    assert!(BankExtras::default().updated(Scope::Account, &BankExtras::default()).is_empty());
}

#[test]
fn unknown_keys_and_other_shapes_are_refused() {
    assert_eq!(check(Scope::Transaction, |e| _ = e.text(Key::new(65_000), "x")), Err("unknown key"));
    let other_shape: Key<i64> = Key::new(ISO_CODE.number());
    assert_eq!(check(Scope::Transaction, |e| _ = e.put(other_shape, 1)), Err("a value of another shape"));
}

#[test]
fn texts_lists_and_sets_are_bounded() {
    let text = |text: &str| {
        let item = Item { key: ISO_CODE.number(), value: Value::Plain(Scalar::Text(text.into())) };
        BankExtras(Some([item].into())).check(Scope::Transaction)
    };
    assert!(text(&"x".repeat(MAX_TEXT)).is_ok());
    for bad in [&"x".repeat(MAX_TEXT + 1), "", " ", "a\0"] {
        assert!(text(bad).is_err(), "{} bytes", bad.len());
    }

    let parts = |count| check(Scope::Transaction, |e| _ = e.records(PARTS, vec![record("A"); count]));
    assert!(parts(MAX_EXTRAS_RECORDS).is_ok());
    assert!(parts(MAX_EXTRAS_RECORDS + 1).is_err());
    let empty = |value| BankExtras(Some([Item { key: PARTS.number(), value }].into())).check(Scope::Transaction);
    assert!(empty(Value::Records([].into())).is_err());
    assert!(empty(Value::Records([Record([].into())].into())).is_err());

    let mut large = Record::builder();
    large.text(PURPOSE, &*"x".repeat(MAX_NOTE));
    let large = large.build().unwrap();
    assert!(check(Scope::Transaction, |e| _ = e.records(PARTS, vec![large.clone(); 31])).is_ok());
    assert_eq!(check(Scope::Transaction, |e| _ = e.records(PARTS, vec![large; 32])), Err("too large"));
}

/// No set and no record can have more values than there are keys for it:
/// the limit leaves room for new ones.
#[test]
fn the_most_values_one_set_may_have_exceed_its_keys() {
    for bit in 0..u64::BITS {
        let keys = ALL.iter().filter(|key| key.scopes & (1_u64 << bit) != 0).count();
        assert!(keys * 2 <= MAX_EXTRAS_ITEMS, "{keys} keys in one scope");
    }
}

/// Entries of a statement joined with those of another read of it: each
/// keeps what is nested in it, numbered on as the lists are.
#[test]
fn entries_joined_keep_what_is_nested_in_them() {
    let rate = |owner: i64, from: &str| {
        let mut record = Record::builder();
        record.put(LIST, i64::from(EXCHANGE_RATES.number())).put(OWNER_NUMBER, owner);
        record.put(EXCHANGE_FROM, Currency::new(from).unwrap());
        record.build().unwrap()
    };
    let set = |information: Vec<Record>, unusable: Vec<Record>, nested: Vec<Record>| {
        let mut extras = BankExtras::builder();
        extras.records(INFORMATION_ENTRIES, information).records(UNUSABLE_ENTRIES, unusable).records(NESTED, nested);
        extras.build()
    };
    let lists = [INFORMATION_ENTRIES, UNUSABLE_ENTRIES];
    let latest = set(vec![], vec![record("b")], vec![rate(1, "USD")]);
    let stored = set(vec![record("a")], vec![record("b")], vec![rate(1, "CHF"), rate(2, "USD")]);

    let joined = latest.with_entries_of(&stored, &lists, Scope::Statement).unwrap();

    assert_eq!(joined, set(vec![record("a")], vec![record("b")], vec![rate(1, "CHF"), rate(2, "USD")]));
    assert_eq!(stored.with_entries_of(&latest, &lists, Scope::Statement), Some(stored.clone()), "nothing more");
    let full = set(vec![], (0..MAX_EXTRAS_RECORDS).map(|n| record(&n.to_string())).collect(), vec![]);
    assert_eq!(full.with_entries_of(&stored, &lists, Scope::Statement), None, "no room");
}
