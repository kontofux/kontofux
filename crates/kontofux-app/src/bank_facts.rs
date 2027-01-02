/* bank_facts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the bank says about an account, shown in the account dialog (the
// GNOME app's `account_dialog`), free of GTK so that it can be tested: what
// came with its latest balance, and the credit line and interest conditions
// its newest statement names. Read when the dialog opens.
//
// The balance of the pending transactions is only shown: some banks send the
// account's balance including them in its place, so it is never added to one.
// Where Kontofux has none of the transactions, the row says so: else the
// user looks for them. Not why: the bank may have sent none, or entries that
// aren't marked as pending or are in another currency.
// The amount that can be seized is stored, but not shown.

use crate::i18n::{gettext, ngettext};
use kontofux_core::extras::{keys, ExactAmount, Record};
use kontofux_core::{Account, BankExtras, Database, Settings, StatementRecord, Transaction, TransactionSource};

use crate::bank_details::{exact_text, interest_rate_text};
use crate::dates::{format_date, format_moment};

/// A value the bank gives for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankFact {
    pub title: String,
    pub value: String,
    /// A negative amount.
    pub negative: bool,
}

/// What the bank says about an account, and as of when.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BankFacts {
    pub as_of: Option<String>,
    pub facts: Vec<BankFact>,
}

fn fact(title: String, value: Option<String>) -> Option<BankFact> {
    Some(BankFact { title, value: value?, negative: false })
}

/// What the bank says about `account`; no facts if that is nothing.
pub fn bank_facts(database: &Database, account: &Account, settings: Settings) -> BankFacts {
    let extras = &account.extras;
    let amount = |amount: Option<ExactAmount>| amount.map(|amount| exact_text(amount, settings));
    let pending = extras.get(keys::PENDING_BALANCE);
    let pending_text = amount(pending).map(|sum| match has_only_the_sum(database, account) {
        // Translators: below the sum of the pending transactions ("Vorgemerkte
        // Umsätze") in the account's details.
        true => format!("{sum}\n{}", gettext("Kontofux has no single transactions for this sum.")),
        false => sum,
    });
    let credit_line = amount(extras.get(keys::CREDIT_LINE)).or_else(|| {
        let of_statement = |extras: &BankExtras| !extras.records(keys::CREDIT_LINES).is_empty();
        credit_lines(database.newest_statement(account.id, of_statement)?, settings)
    });
    let mut facts: Vec<BankFact> = [
        // Translators: the bank's name for a kind of account, e.g.
        // "Girokonto Komfort".
        fact(gettext("Account Product"), extras.text(keys::PRODUCT_NAME).map(str::to_owned)),
        // Translators: the amount of the transactions the bank announced but
        // hasn't booked yet ("Vorgemerkte Umsätze").
        fact(gettext("Pending Transactions"), pending_text)
            .map(|fact| BankFact { negative: pending.is_some_and(|amount| amount.value.is_negative()), ..fact }),
        // Translators: how much the bank lets the account be overdrawn
        // ("Kreditlinie").
        fact(gettext("Credit Line"), credit_line),
        // Translators: how much of the money available was used already
        // ("Bereits verfügt").
        fact(gettext("Already Used"), amount(extras.get(keys::USED_AMOUNT))),
        // Translators: how much the account is overdrawn beyond its credit
        // line ("Überziehung").
        fact(gettext("Overdraft Beyond the Credit Line"), amount(extras.get(keys::OVERDRAFT))),
        // Translators: the day a credit card account is charged
        // ("Fälligkeit").
        fact(gettext("Due Date"), extras.get(keys::DUE_DATE).map(format_date)),
    ]
    .into_iter()
    .flatten()
    .collect();
    facts.extend(extras.records(keys::ACCOUNT_LIMITS).iter().filter_map(|limit| limit_fact(limit, settings)));
    let with_rates = |extras: &BankExtras| !extras.records(keys::INTEREST_RATES).is_empty();
    let statement = database.newest_statement(account.id, with_rates);
    facts.extend(statement.map(|statement| interest_conditions(statement, settings)));
    BankFacts { as_of: extras.get(keys::BALANCE_AT).map(format_moment).filter(|_| !facts.is_empty()), facts }
}

/// Whether Kontofux has none of the pending transactions whose sum the bank
/// named for `account`, though its transactions were read completely up to
/// the day of that balance (an incomplete read leaves pending ones out), and
/// not because the user deleted one.
fn has_only_the_sum(database: &Database, account: &Account) -> bool {
    let read_through = database.account_link(account.id).and_then(|link| link.synced_through);
    let complete = read_through.is_some_and(|through| account.balance_date.is_some_and(|day| day <= through));
    let of_account = |tx: &&Transaction| tx.provenance.origin_account_id.unwrap_or(tx.account_id) == account.id;
    complete
        && !database
            .transactions
            .iter()
            .filter(of_account)
            .any(|tx| !tx.status.is_booked() && tx.provenance.source != TransactionSource::Manual)
        && !database.dismissed_bookings.iter().any(|deleted| deleted.account_id == account.id && !deleted.booked)
}

/// The credit lines `statement` names, and its day.
fn credit_lines(statement: &StatementRecord, settings: Settings) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in statement.extras.records(keys::CREDIT_LINES) {
        let Some(amount) = line.get(keys::AMOUNT) else { continue };
        let name = line.text(keys::LABEL).map(|name| format!("{name}: ")).unwrap_or_default();
        let line = format!("{name}{}", exact_text(amount, settings));
        // A bank repeats it with each balance.
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    (!lines.is_empty()).then(|| with_day(lines, statement))
}

/// The interest rates `statement` names, and its day.
fn interest_conditions(statement: &StatementRecord, settings: Settings) -> BankFact {
    let extras = &statement.extras;
    let lines = extras.records(keys::INTEREST_RATES).iter().filter_map(|rate| {
        let number = rate.get(keys::INTEREST_NUMBER);
        let of = extras.records(keys::INTEREST).iter().find(|of| of.get(keys::INTEREST_NUMBER) == number);
        let name = of.and_then(|of| of.text(keys::KIND_CODE)).map(|name| format!("{name}: ")).unwrap_or_default();
        let range = balance_range(rate, settings).map(|range| format!(" ({range})")).unwrap_or_default();
        Some(format!("{name}{}{range}", interest_rate_text(rate, settings)?))
    });
    let value = with_day(lines.collect(), statement);
    BankFact { title: gettext("Interest Rates"), value, negative: false }
}

/// The balances an interest rate is for: credit or debit balances, and from
/// and up to which amount.
fn balance_range(rate: &Record, settings: Settings) -> Option<String> {
    let limit = |key| rate.get(key).filter(|limit: &ExactAmount| !limit.value.is_zero());
    let text = |limit: ExactAmount| exact_text(limit, settings);
    let range = match (limit(keys::FROM_BALANCE), limit(keys::TO_BALANCE)) {
        (Some(from), Some(to)) => Some(format!("{} – {}", text(from), text(to))),
        // Translators: an interest rate is for balances from {amount} on.
        (Some(from), None) => Some(gettext("from {amount}").replace("{amount}", &text(from))),
        // Translators: an interest rate is for balances up to {amount}.
        (None, Some(to)) => Some(gettext("up to {amount}").replace("{amount}", &text(to))),
        (None, None) => None,
    };
    match (rate.get(keys::SIDE), range) {
        // Translators: an interest rate is for a credit balance ("Guthaben")
        // in the range {range}, e.g. "up to 10,000.00 €".
        (Some(1), Some(range)) => Some(gettext("credit balance {range}").replace("{range}", &range)),
        (Some(1), None) => Some(gettext("credit balance")),
        // Translators: an interest rate is for a debit balance, an overdraft
        // ("Überziehung"), in the range {range}, e.g. "up to 2,000.00 €".
        (Some(2), Some(range)) => Some(gettext("debit balance {range}").replace("{range}", &range)),
        (Some(2), None) => Some(gettext("debit balance")),
        (_, range) => range,
    }
}

fn with_day(mut lines: Vec<String>, statement: &StatementRecord) -> String {
    lines.push(as_of(&format_date(statement.day)));
    lines.join("\n")
}

/// "As of 2026-04-15".
pub fn as_of(day: &str) -> String {
    // Translators: the day (and time) the bank's figures are of.
    gettext("As of {date}").replace("{date}", day)
}

/// A limit the bank states for what leaves the account.
fn limit_fact(limit: &Record, settings: Settings) -> Option<BankFact> {
    let title = match limit.get(keys::LIMITED_ORDERS) {
        Some(1) => gettext("Limit for Transfers"),
        Some(2) => gettext("Limit for Instant Transfers"),
        _ => gettext("Account Limit"),
    };
    let amount = limit.get(keys::AMOUNT).map(|amount| exact_text(amount, settings));
    let days = limit.get(keys::LIMIT_DAYS).and_then(|days| u32::try_from(days).ok());
    let value = match (amount, limit.get(keys::LIMIT_KIND), days) {
        // Translators: the most money that may leave an account.
        (Some(amount), Some(1), _) => gettext("{amount} per order").replace("{amount}", &amount),
        (Some(amount), Some(2), _) => gettext("{amount} per day").replace("{amount}", &amount),
        (Some(amount), Some(3), _) => gettext("{amount} per week").replace("{amount}", &amount),
        (Some(amount), Some(4), _) => gettext("{amount} per month").replace("{amount}", &amount),
        (Some(amount), _, None) => amount,
        (Some(amount), _, Some(days)) => {
            ngettext("{amount} within {n} day", "{amount} within {n} days", days).replace("{amount}", &amount)
        }
        // Translators: a limit applies to a time of so many days; the bank
        // doesn't say the amount.
        (None, _, Some(days)) => ngettext("Within {n} day", "Within {n} days", days),
        (None, _, None) => return None,
    };
    fact(title, Some(value.replace("{n}", &days.unwrap_or_default().to_string())))
}

#[cfg(test)]
mod tests {
    use kontofux_core::extras::{ExtrasBuilder, Moment, RecordBuilder, TimeOfDay};
    use kontofux_core::{
        AccountType, BankAccount, BookingStatus, ConnectionKind, Currency, Date, FinTsPinTan, LinkDecision, Money,
        TransactionProvenance,
    };

    use super::*;

    fn eur(value: &str) -> Option<ExactAmount> {
        Some(ExactAmount { value: value.parse().unwrap(), currency: Currency::EUR })
    }

    fn record(set: impl FnOnce(&mut RecordBuilder)) -> Record {
        let mut record = Record::builder();
        set(&mut record);
        record.build().unwrap()
    }

    const DAY: Date = Date::new(2026, 12, 11).unwrap();

    /// "title: value" of what the bank says of the demo's main account with
    /// these extras.
    fn facts(set: impl FnOnce(&mut ExtrasBuilder)) -> Vec<String> {
        let mut extras = BankExtras::builder();
        set(&mut extras);
        let database = Database::empty();
        shown(bank_facts(&database, &account(extras.build()), Settings::default()))
    }

    fn account(extras: BankExtras) -> Account {
        let database = kontofux_core::test_support::demo_database(DAY);
        let mut account = database.account(1).unwrap().clone();
        account.extras = extras;
        account
    }

    fn shown(facts: BankFacts) -> Vec<String> {
        facts.facts.into_iter().map(|fact| format!("{}: {}", fact.title, fact.value)).collect()
    }

    #[test]
    fn an_account_the_bank_says_nothing_about_has_no_facts() {
        let at = Moment { date: DAY, time: None };
        let said_when = account(BankExtras::builder().put(keys::BALANCE_AT, at).clone().build());
        for account in [account(BankExtras::default()), said_when] {
            let facts = bank_facts(&Database::empty(), &account, Settings::default());
            assert_eq!(facts, BankFacts::default());
        }
    }

    #[test]
    fn what_comes_with_the_balance_is_shown_in_order_and_with_its_day() {
        let mut extras = BankExtras::builder();
        extras
            .put(keys::BALANCE_AT, Moment { date: DAY, time: TimeOfDay::new(29_700, None).ok() })
            .text(keys::PRODUCT_NAME, "Girokonto Komfort")
            .put(keys::PENDING_BALANCE, eur("-45"))
            .put(keys::CREDIT_LINE, eur("2000"))
            .put(keys::USED_AMOUNT, eur("100"))
            .put(keys::OVERDRAFT, eur("25"))
            .put(keys::SEIZABLE_AMOUNT, eur("1500"))
            .put(keys::DUE_DATE, DAY);
        let facts = bank_facts(&Database::empty(), &account(extras.build()), Settings::default());
        assert_eq!(facts.as_of.as_deref(), Some("2026-12-11 08:15"));
        let negative: Vec<&str> = facts.facts.iter().filter(|f| f.negative).map(|f| f.title.as_str()).collect();
        assert_eq!(negative, ["Pending Transactions"]);
        let expected = [
            "Account Product: Girokonto Komfort",
            "Pending Transactions: -45,00 €",
            "Credit Line: 2.000,00 €",
            "Already Used: 100,00 €",
            "Overdraft Beyond the Credit Line: 25,00 €",
            "Due Date: 2026-12-11",
        ];
        assert_eq!(shown(facts), expected, "the seizable amount isn't shown");
    }

    #[test]
    fn limits_say_for_what_and_how_long() {
        let limit = |orders: Option<i64>, kind: i64, amount, days: Option<i64>| {
            record(|limit| {
                limit
                    .put(keys::LIMITED_ORDERS, orders)
                    .put(keys::LIMIT_KIND, kind)
                    .put(keys::AMOUNT, amount)
                    .put(keys::LIMIT_DAYS, days);
            })
        };
        let limits = vec![
            limit(None, 4, eur("10000"), None),
            limit(Some(1), 2, eur("5000"), None),
            limit(Some(2), 1, eur("1000"), None),
            limit(None, 5, None, Some(30)),
            limit(None, 0, eur("7"), None),
            limit(None, 5, eur("7"), Some(1)),
            limit(None, 5, None, None),
        ];
        assert_eq!(
            facts(|extras| _ = extras.records(keys::ACCOUNT_LIMITS, limits)),
            [
                "Account Limit: 10.000,00 € per month",
                "Limit for Transfers: 5.000,00 € per day",
                "Limit for Instant Transfers: 1.000,00 € per order",
                "Account Limit: Within 30 days",
                "Account Limit: 7,00 €",
                "Account Limit: 7,00 € within 1 day",
            ]
        );
    }

    /// Only a statement has the conditions, and the credit line where the
    /// balance comes without one.
    #[test]
    fn the_newest_statement_gives_interest_rates_and_the_credit_line() {
        let mut said = BankExtras::builder();
        let line = |number| {
            record(|line| {
                line.put(keys::BALANCE_NUMBER, number).text(keys::LABEL, "Dispo").put(keys::AMOUNT, eur("2000"));
            })
        };
        let on = |side: Option<i64>, percent: &str, from, to| {
            record(|rate| {
                rate.put(keys::INTEREST_NUMBER, 1)
                    .put(keys::INTEREST_RATE, percent.parse::<kontofux_core::Decimal>().ok())
                    .put(keys::FROM_BALANCE, from)
                    .put(keys::TO_BALANCE, to)
                    .put(keys::SIDE, side);
            })
        };
        let rate = |percent, from, to| on(None, percent, from, to);
        said.records(keys::CREDIT_LINES, vec![line(1), line(2)])
            .records(
                keys::INTEREST,
                vec![record(|of| _ = of.put(keys::INTEREST_NUMBER, 1).text(keys::KIND_CODE, "Dispo"))],
            )
            .records(
                keys::INTEREST_RATES,
                vec![
                    rate("9.75", eur("0"), eur("2000")),
                    rate("14", eur("2000"), None),
                    rate("1", eur("1"), eur("2")),
                    on(Some(1), "0.5", None, eur("10000")),
                    on(Some(2), "9.75", None, None),
                ],
            );
        let statement = StatementRecord { account_id: 1, day: DAY, extras: said.build() };
        assert_eq!(
            credit_lines(&statement, Settings::default()).as_deref(),
            Some("Dispo: 2.000,00 €\nAs of 2026-12-11")
        );
        let expected = "Dispo: 9,75 % (up to 2.000,00 €)\nDispo: 14,00 % (from 2.000,00 €)\n\
                        Dispo: 1,00 % (1,00 € – 2,00 €)\nDispo: 0,50 % (credit balance up to 10.000,00 €)\n\
                        Dispo: 9,75 % (debit balance)\nAs of 2026-12-11";
        assert_eq!(interest_conditions(&statement, Settings::default()).value, expected);
    }

    /// The row of the pending transactions of an account whose bank named a
    /// sum of them, after `change`d what was read.
    fn pending_row(change: impl FnOnce(&mut Database)) -> String {
        let mut database = Database::empty();
        let id = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let settings = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "00000000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let backend = kontofux_core::BackendId::new("fake").unwrap();
        let connection = database.add_bank_connection("Bank".into(), settings, backend, None);
        let remote = BankAccount { backend_ref: Some("1".into()), ..BankAccount::default() };
        database.link_bank_accounts(connection, &[(remote, LinkDecision::Link(id))]).unwrap();
        database.account_links[0].synced_through = Some(DAY);
        let account = database.account_mut(id).unwrap();
        account.balance_date = Some(DAY);
        account.extras = BankExtras::builder().put(keys::PENDING_BALANCE, eur("-45")).clone().build();
        change(&mut database);
        shown(bank_facts(&database, database.account(id).unwrap(), Settings::default())).remove(0)
    }

    fn from_bank(status: BookingStatus) -> Transaction {
        let source = TransactionSource::BankSync { connection_id: 1 };
        let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
        Transaction { id: 1, account_id: 1, status, provenance, booking_date: DAY, ..Transaction::default() }
    }

    #[test]
    fn a_sum_of_pending_transactions_without_any_says_so() {
        const ONLY_THE_SUM: &str = "Pending Transactions: -45,00 €\nKontofux has no single transactions for this sum.";
        assert_eq!(pending_row(|_| {}), ONLY_THE_SUM);
        assert_eq!(pending_row(|db| db.transactions.push(from_bank(BookingStatus::Booked))), ONLY_THE_SUM);
        let by_hand = Transaction { provenance: Default::default(), ..from_bank(BookingStatus::Pending) };
        assert_eq!(pending_row(|db| db.transactions.push(by_hand)), ONLY_THE_SUM);
        let elsewhere = Transaction { account_id: 2, ..from_bank(BookingStatus::Pending) };
        assert_eq!(pending_row(|db| db.transactions.push(elsewhere)), ONLY_THE_SUM);
    }

    #[test]
    fn a_sum_with_pending_transactions_or_without_a_complete_read_stands_alone() {
        const SUM: &str = "Pending Transactions: -45,00 €";
        for status in [BookingStatus::Pending, BookingStatus::Future] {
            assert_eq!(pending_row(|db| db.transactions.push(from_bank(status))), SUM);
        }
        let deleted = |db: &mut Database| {
            db.transactions.push(from_bank(BookingStatus::Pending));
            db.transactions.make_mut(0).provenance.bank_ref = Some("R".into());
            db.remove_transaction(1).unwrap();
        };
        assert_eq!(pending_row(deleted), SUM, "deleted by the user");
        let through = |day| pending_row(|db| db.account_links[0].synced_through = day);
        assert_eq!(through(None), SUM, "no transactions read");
        assert_eq!(through(Some(DAY.add_days(-1))), SUM, "the read of that day was incomplete");
        assert_eq!(pending_row(|db| db.account_links.clear()), SUM);
    }

    /// What the demo shows, to try the dialog in dev mode.
    #[test]
    fn the_demo_bank_says_something_about_its_accounts() {
        let database = kontofux_core::test_support::demo_database(DAY);
        let of = |id| shown(bank_facts(&database, database.account(id).unwrap(), Settings::default()));
        assert_eq!(
            of(1),
            [
                "Account Product: Girokonto Komfort",
                "Pending Transactions: -145,67 €",
                "Credit Line: 2.000,00 €",
                "Limit for Transfers: 5.000,00 € per day",
                "Interest Rates: Dispositionskredit: 9,75 % (debit balance up to 2.000,00 €)\nAs of 2026-12-10",
            ]
        );
        assert_eq!(of(5), ["Account Product: Visa Classic", "Credit Line: 3.000,00 €", "Due Date: 2026-12-22"]);
        assert!(of(3).is_empty());
    }
}
