/* transaction_details.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What an expanded transaction shows, free of GTK so that it can be tested.
// Read from the database when a row is expanded, never while the list
// scrolls: it looks through the payment orders and, for the payment of a
// purchase or sale, the entries of its securities account.
//
// The order is what people look for: who, how much, what for and when, on
// which account; the payments of a batch; then (in the GNOME app's
// `transactions`) what they can change; then, behind a heading to open, what only helps with
// a question to the bank: references, and its technical codes last. Each part
// is a function returning its rows, and a row without a value is left out.
// What the bank says beyond the fields is in `crate::bank_details`.
//
// Where the bank doesn't say whose account the money went to, two others
// may know it: the transfer sent with Kontofux that the transaction booked,
// and for a transfer between the user's accounts the other account. They
// only fill in what the bank left out, and only if the bank names no other
// IBAN, and the row says so.

use crate::i18n::{gettext, ngettext};
use crate::instant_status;
use kontofux_core::extras::keys;
use kontofux_core::reports::{Transfer, TransferCounterpart, TransferFound};
use kontofux_core::sepa::{normalize_iban, validate_any_iban};
use kontofux_core::{Database, PossibleDuplicateOf, Settings, Transaction, TransactionSource};

use crate::bank_details::{self, plain_row, row, Section};
use crate::dates::{format_date, format_timestamp};
use crate::depot_rows::action_text;
use crate::detail_row::DetailTexts;
use crate::iban_text::{IbanText, Piece};
use crate::purpose_text;
use crate::transaction_rows::provisional_label;

/// What to show of a transaction, besides what can be changed about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransactionDetails {
    /// Who, how much, what for, when, on which account.
    pub payment: Vec<DetailTexts>,
    /// The payments of a batch the bank booked as one.
    pub batch: Section,
    /// References and technical codes, for below what can be changed.
    pub more: Section,
    /// Offers to return the transaction's direct debit.
    pub returnable: bool,
}

/// What the list the transaction is in knows about it.
#[derive(Debug, Clone, Copy, Default)]
pub struct DetailsContext {
    /// It moved money between the user's accounts.
    pub transfer: Option<Transfer>,
    /// The list has transactions of several accounts.
    pub several_accounts: bool,
    pub settings: Settings,
}

/// The details of `tx`.
pub fn transaction_details(database: &Database, tx: &Transaction, context: DetailsContext) -> TransactionDetails {
    let settings = context.settings;
    let owner = database.account(tx.account_id).and_then(|account| account.owner.as_deref());
    TransactionDetails {
        payment: [
            possible_duplicate_row(database, tx, settings).into_iter().collect(),
            also_reported_row(tx).into_iter().collect(),
            other_side_rows(database, tx, context.transfer),
            bank_details::amount_rows(tx, settings),
            instant_status_row(database, tx).into_iter().collect(),
            bank_details::return_rows(tx),
            payment_rows(tx),
            bank_details::purpose_rows(&tx.extras, settings),
            bank_details::card_rows(&tx.extras),
            booking_rows(tx),
            bank_details::batch_row(tx, settings).into_iter().collect(),
            own_side_rows(database, tx, context),
        ]
        .concat(),
        batch: bank_details::batch_section(tx, settings),
        more: Section {
            // Translators: heads references and codes the bank sent with a
            // transaction, shown when it is opened.
            title: gettext("More From the Bank"),
            subtitle: gettext("References and technical details"),
            rows: [
                reference_rows(tx),
                bank_details::reference_rows(&tx.extras),
                bank_details::bank_rows(&tx.extras, owner, settings),
                code_rows(tx),
            ]
            .concat(),
        },
        returnable: crate::debit_returns::offers_return(database, tx.id, crate::dates::today()),
    }
}

/// Why an entry is marked as a possible duplicate, and what the user can do
/// about it; `None` for any other. Deleting one of two is only advised where
/// another is there.
fn possible_duplicate_row(database: &Database, tx: &Transaction, settings: Settings) -> Option<DetailTexts> {
    let text = match database.possible_duplicate_of(tx)? {
        PossibleDuplicateOf::Booking => gettext(
            "When this transaction was added, the account had a booking from another source that looks the same. If it is the same booking, delete one of them; if not, mark this one reviewed.",
        ),
        PossibleDuplicateOf::Total { amount, day, whole } => match whole {
            true => gettext(
                // Translators: shown at one payment of a collective booking
                // ("Sammelbuchung"). {amount} and {date} are those of the total.
                "This is one payment of a collective booking. The account also has the whole booking as one total from another source: {amount} on {date}. Keep either the total or all the payments: delete the total or every payment, and mark what you keep reviewed. If they are different bookings, mark this one reviewed.",
            ),
            false => gettext(
                // Translators: shown at one payment of a collective booking
                // ("Sammelbuchung") of which others were deleted. {amount} and
                // {date} are those of the total.
                "This is one payment of a collective booking. The account also has the whole booking as one total from another source: {amount} on {date}. The payments that are left no longer add up to it, for example because you deleted one. So keep the total, and delete the payments that are left. If they are different bookings, mark this one reviewed.",
            ),
        }
        .replace("{amount}", &crate::report_text::money_text(settings, amount.checked_abs().unwrap_or(amount)))
        .replace("{date}", &format_date(day)),
        PossibleDuplicateOf::PerhapsTotal => gettext(
            // Translators: shown at one payment of a collective booking
            // ("Sammelbuchung") of which others were deleted.
            "This is one payment of a collective booking, and not all of its payments are there any more. If the account also has the whole booking as one total, keep the total and delete the payments that are left. If not, mark this one reviewed.",
        ),
        PossibleDuplicateOf::Payments { count, whole: true } => ngettext(
            // Translators: shown at the total of a collective booking
            // ("Sammelbuchung"); {n} is the number of its payments.
            "This is the total of a collective booking. The account also has its {n} payment one by one from another source. Keep either the total or all the payments: delete the total or every payment, and mark what you keep reviewed. If they are different bookings, mark this one reviewed.",
            "This is the total of a collective booking. The account also has its {n} payments one by one from another source. Keep either the total or all the payments: delete the total or every payment, and mark what you keep reviewed. If they are different bookings, mark this one reviewed.",
            u32::try_from(count).unwrap_or(u32::MAX),
        )
        .replace("{n}", &count.to_string()),
        PossibleDuplicateOf::Payments { count, whole: false } => ngettext(
            // Translators: shown at the total of a collective booking
            // ("Sammelbuchung") of which payments were deleted; {n} is the
            // number of those left.
            "The account also has {n} payment of a collective booking from another source, but not the whole booking. If this transaction is its total, keep this one and delete that payment. If not, mark this one reviewed.",
            "The account also has {n} payments of a collective booking from another source, but not the whole booking. If this transaction is its total, keep this one and delete those payments. If not, mark this one reviewed.",
            u32::try_from(count).unwrap_or(u32::MAX),
        )
        .replace("{n}", &count.to_string()),
        PossibleDuplicateOf::BothReported => gettext(
            "When this transaction was added, the account had a booking from another source that looks the same. But your bank has reported both, so they are two bookings: keep both, and mark this one reviewed.",
        ),
        PossibleDuplicateOf::Gone => gettext(
            "When this transaction was added, the account seemed to have it already. Now no other booking looks the same. If it isn't there in another form, mark it reviewed.",
        ),
    };
    Some(DetailTexts::new(crate::transaction_rows::possible_duplicate_label(), &text))
}

/// How the bank reports a booking the account has from a file or an earlier
/// connection, where its own was left out as the same one: a wrong match shows
/// here, and nowhere else. `None` for any other.
fn also_reported_row(tx: &Transaction) -> Option<DetailTexts> {
    let reported = kontofux_core::also_reported(tx)?;
    let day = format_date(reported.day);
    let text = match &reported.counterparty {
        // Translators: how the bank reports a booking: its day and who the
        // money went to or came from.
        Some(name) => gettext("On {date}: {name}").replace("{date}", &day).replace("{name}", name),
        None => gettext("On {date}").replace("{date}", &day),
    };
    // Translators: heads the bank's version of a booking that the account
    // has from a statement file or an earlier connection already, and that
    // was therefore left out.
    Some(DetailTexts::new(gettext("Also Reported by Your Bank"), &text))
}

/// Whether the instant transfer sent with Kontofux that `tx` booked arrived;
/// `None` for any other transaction (of a transfer sent elsewhere Kontofux
/// knows no status). Where its order was removed, as it stood then.
fn instant_status_row(database: &Database, tx: &Transaction) -> Option<DetailTexts> {
    match database.payment_order_booked_by(tx.id) {
        Some(order) => instant_status::order_row(order),
        None => tx.kept_instant_report().map(instant_status::kept_row),
    }
}

// ---------------------------------------------------------------------------
// The other side
// ---------------------------------------------------------------------------

/// Who says something about the other side of a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The bank (or the user, who entered or edited the transaction).
    Transaction,
    /// The transfer sent with Kontofux that the transaction booked.
    Order,
    /// The user's account of this name, between which and the transaction's
    /// own the money moved.
    OwnAccount(String),
}

/// Something about the other side and who says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub text: String,
    pub(crate) origin: Origin,
}

/// The other side of a transaction as far as it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtherSide {
    pub name: Option<Known>,
    /// Plain if it is a valid IBAN, else as the bank sent it.
    pub iban: Option<Known>,
    pub bic: Option<Known>,
}

/// The other side as one source names it.
struct Party<'a> {
    name: Option<&'a str>,
    iban: Option<&'a str>,
    bic: Option<&'a str>,
}

impl OtherSide {
    /// The other side of `tx`: what the transaction says (also the IBAN it
    /// learned from another source), completed by the transfer it booked,
    /// also one no longer in the history, else (if it is a `transfer` between the user's
    /// accounts) by the other account. Either only counts if the bank names
    /// no other IBAN.
    pub fn of(database: &Database, tx: &Transaction, transfer: Option<Transfer>) -> Self {
        let mut known = OtherSide::default();
        known.fill_in(
            Party {
                name: Some(&tx.counterparty),
                iban: tx.extras.text(keys::LEARNED_IBAN).or(tx.counterparty_iban.as_deref()),
                bic: tx.counterparty_bic.as_deref(),
            },
            &Origin::Transaction,
        );
        if let Some(order) = database.payment_order_booked_by(tx.id) {
            let payee =
                Party { name: Some(order.payee_name()), iban: Some(order.payee_iban()), bic: order.payee_bic() };
            known.fill_in(payee, &Origin::Order);
        } else if let Some(iban) = tx.extras.text(keys::ORDER_PAYEE_IBAN) {
            let payee = Party {
                name: tx.extras.text(keys::ORDER_PAYEE_NAME),
                iban: Some(iban),
                bic: tx.extras.text(keys::ORDER_PAYEE_BIC),
            };
            known.fill_in(payee, &Origin::Order);
        } else if let Some((party, account)) = transfer.and_then(|transfer| own_account(database, transfer)) {
            known.fill_in(party, &Origin::OwnAccount(account.to_owned()));
        }
        known
    }

    /// Takes from `party` what isn't known yet, unless it is another one:
    /// its IBAN isn't the one known.
    fn fill_in(&mut self, party: Party<'_>, origin: &Origin) {
        let known = |text: Option<&str>| {
            let text = text.map(str::trim).filter(|text| !text.is_empty())?;
            Some(Known { text: text.to_owned(), origin: origin.clone() })
        };
        let iban = known(party.iban)
            .map(|iban| Known { text: validate_any_iban(&iban.text).unwrap_or(iban.text), origin: iban.origin });
        if let (Some(ours), Some(theirs)) = (&self.iban, &iban) {
            if normalize_iban(&ours.text) != normalize_iban(&theirs.text) {
                return;
            }
        }
        self.name = self.name.take().or_else(|| known(party.name));
        self.iban = self.iban.take().or(iban);
        self.bic = self.bic.take().or_else(|| known(party.bic));
    }
}

/// The user's other account of `transfer`, and what they call it, if it has
/// an IBAN. Not a securities account: the money for a purchase goes to the
/// bank's account, not to the one the securities are on.
fn own_account(database: &Database, transfer: Transfer) -> Option<(Party<'_>, &str)> {
    if transfer.found == TransferFound::DepotEntry {
        return None;
    }
    match transfer.counterpart {
        TransferCounterpart::Account(id) => {
            let account = database.account(id).filter(|account| account.iban.is_some())?;
            let party =
                Party { name: account.owner.as_deref(), iban: account.iban.as_deref(), bic: account.bic.as_deref() };
            Some((party, &account.name))
        }
        TransferCounterpart::OtherAccount(id) => {
            let account = database.other_accounts().iter().find(|account| account.id == id)?;
            Some((Party { name: None, iban: Some(&account.iban), bic: None }, &account.name))
        }
        TransferCounterpart::Unknown => None,
    }
}

/// What the other side of a transaction is to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The money went to them.
    Recipient,
    /// The money came from them.
    Payer,
    /// Neither can be said.
    Unclear,
}

/// Who the other side of `tx` is. A return's or a reversal's statement names
/// the parties of the original payment, so the money may come back from its
/// recipient (see `Transaction::is_return_or_reversal`); and money in by a
/// direct debit is either one the user collected or one given back. Those
/// name neither.
fn role(tx: &Transaction) -> Role {
    let says = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.trim().is_empty());
    let by_debit = says(&tx.mandate_reference) || says(&tx.creditor_id);
    match tx.amount {
        _ if tx.is_return_or_reversal() => Role::Unclear,
        amount if amount.is_negative() => Role::Recipient,
        amount if amount.is_zero() || by_debit => Role::Unclear,
        _ => Role::Payer,
    }
}

/// Who the other side is: its name in full, IBAN and BIC, without an IBAN its
/// account number and bank code, and on whose behalf it paid or was paid.
fn other_side_rows(database: &Database, tx: &Transaction, transfer: Option<Transfer>) -> Vec<DetailTexts> {
    let side = OtherSide::of(database, tx, transfer);
    let role = role(tx);
    let (name, iban, bic) = match role {
        Role::Recipient => (gettext("Recipient"), gettext("Recipient IBAN"), gettext("Recipient BIC")),
        // Translators: who money came from, as banks call them on a
        // statement (the other way round it is the "Recipient").
        Role::Payer => (gettext("Payer"), gettext("Payer IBAN"), gettext("Payer BIC")),
        Role::Unclear => (gettext("Counterparty"), gettext("Counterparty IBAN"), gettext("Counterparty BIC")),
    };
    // The bank may give the old number beside an IBAN: it says the same.
    let old_number = side.iban.is_none().then_some(&tx.extras);
    let old_number = |key| old_number.and_then(|extras| extras.text(key));
    let number = [
        plain_row(gettext("Account Number"), old_number(keys::ACCOUNT_NUMBER)),
        plain_row(gettext("Bank Code"), old_number(keys::BANK_CODE)),
    ];
    let ultimate = match role {
        // Translators: on whose behalf the recipient of a payment is paid,
        // e.g. the shop behind a payment service ("Abweichender Empfänger").
        Role::Recipient => gettext("Ultimate Recipient"),
        // Translators: on whose behalf the payer pays ("Abweichender
        // Auftraggeber").
        Role::Payer => gettext("Ultimate Payer"),
        Role::Unclear => gettext("Ultimate Counterparty"),
    };
    [(name, side.name), (iban, side.iban), (bic, side.bic)]
        .into_iter()
        .filter_map(|(title, known)| {
            let Known { text, origin } = known?;
            Some(DetailTexts::new(title, &text).with_note(origin_text(&origin)))
        })
        .chain(number.into_iter().flatten())
        .chain(row(ultimate, tx.extras.text(keys::ULTIMATE_PARTY)))
        .collect()
}

/// Who says something about the other side, if it isn't the transaction.
fn origin_text(origin: &Origin) -> Option<String> {
    match origin {
        Origin::Transaction => None,
        // Translators: below a recipient's name, IBAN or BIC the bank didn't
        // send, taken from the transfer the user sent with Kontofux.
        Origin::Order => Some(gettext("From your transfer")),
        // Translators: below the IBAN or BIC of the other side that the bank
        // didn't send, taken from the user's account {account}.
        Origin::OwnAccount(account) => {
            Some(gettext("From the details of your account “{account}”").replace("{account}", account))
        }
    }
}

// ---------------------------------------------------------------------------
// The payment, its booking and the user's side
// ---------------------------------------------------------------------------

/// What the payment is for: the bank's text in its lines and the user's.
fn payment_rows(tx: &Transaction) -> Vec<DetailTexts> {
    let purpose = purpose_text::purpose_lines(tx.whole_purpose()).join("\n");
    [row(gettext("Purpose"), Some(&purpose)), row(gettext("Comment"), tx.comment.as_deref())]
        .into_iter()
        .flatten()
        .collect()
}

/// When and how it was booked.
fn booking_rows(tx: &Transaction) -> Vec<DetailTexts> {
    let status = provisional_label(tx.status).unwrap_or_else(|| gettext("Booked"));
    let reviewed = if tx.checkmark { gettext("Yes") } else { gettext("No") };
    [
        row(gettext("Booking Date"), Some(&format_date(tx.booking_date))),
        row(gettext("Value Date"), tx.value_date.map(format_date).as_deref()),
        row(gettext("Booking Text"), tx.booking_text.as_deref()),
        row(gettext("Status"), Some(&status)),
        row(gettext("Reviewed"), Some(&reviewed)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The user's account (where the list doesn't say), and what in Kontofux
/// the transaction belongs to.
fn own_side_rows(database: &Database, tx: &Transaction, context: DetailsContext) -> Vec<DetailTexts> {
    let account = database.account(tx.account_id).filter(|_| context.several_accounts).map(|account| {
        let iban = account.iban.clone().map(Piece::Iban);
        let value = IbanText::join(std::iter::once(Piece::Text(account.name.clone())).chain(iban), " · ");
        // Translators: the user's account a transaction is on.
        DetailTexts::of(gettext("Your Account"), value)
    });
    let sent = database.payment_order_booked_by(tx.id).map(|order| {
        let kind = crate::payment_orders_view::kind_label(order.kind());
        // Translators: when a transaction's transfer was sent, e.g. "Instant
        // transfer · 11.12.2026 14:05".
        DetailTexts::new(gettext("Sent With Kontofux"), &format!("{kind} · {}", format_timestamp(order.created_at())))
    });
    [account, sent, security_row(database, tx, context)].into_iter().flatten().collect()
}

/// The purchase or sale of securities `tx` paid for.
fn security_row(database: &Database, tx: &Transaction, context: DetailsContext) -> Option<DetailTexts> {
    let transfer = context.transfer.filter(|transfer| transfer.found == TransferFound::DepotEntry)?;
    let TransferCounterpart::Account(depot) = transfer.counterpart else { return None };
    let entry = database.security_entries(depot).find(|entry| entry.payment.transaction() == Some(tx.id))?;
    let security = database.security(entry.security_id)?;
    let value = format!("{} · {}", security.name, action_text(&entry.kind, context.settings));
    // Translators: the purchase or sale of securities a transaction paid for.
    Some(DetailTexts::new(gettext("Securities"), &value))
}

// ---------------------------------------------------------------------------
// References and codes
// ---------------------------------------------------------------------------

/// What identifies the payment, e.g. for a question to the bank or payee.
fn reference_rows(tx: &Transaction) -> Vec<DetailTexts> {
    // "#" and a number: a part of a batch, numbered by Kontofux.
    let bank_reference =
        tx.provenance.bank_ref.as_deref().filter(|reference| !bank_details::is_numbered_part(reference));
    [
        row(gettext("Mandate Reference"), tx.mandate_reference.as_deref()),
        row(gettext("Creditor ID"), tx.creditor_id.as_deref()),
        row(gettext("End-to-End Reference"), tx.end_to_end_reference.as_deref()),
        row(gettext("Customer Reference"), tx.customer_reference.as_deref()),
        row(gettext("Batch Reference"), tx.batch_reference.as_deref()),
        row(gettext("Bank Reference"), bank_reference),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The bank's technical codes, and how the transaction got into Kontofux
/// unless the user entered it.
fn code_rows(tx: &Transaction) -> Vec<DetailTexts> {
    // The bank gives a code or, rarely, words.
    let purpose_code = tx.purpose_code.as_deref().or(tx.extras.text(keys::PURPOSE_TEXT));
    let source = match tx.provenance.source {
        TransactionSource::Manual => None,
        TransactionSource::FileImport(_) => Some(gettext("Imported from a file")),
        TransactionSource::BankSync { .. } => Some(gettext("Online banking")),
    };
    let mut rows: Vec<DetailTexts> = [
        row(gettext("Purpose Code"), purpose_code),
        row(gettext("Transaction Code"), tx.transaction_code.as_deref()),
        row(gettext("Booking Key"), tx.booking_key.as_deref()),
        row(gettext("Text Key Extension"), tx.text_key_extension.as_deref()),
        row(gettext("Primanota Number"), tx.primanota_number.as_deref()),
    ]
    .into_iter()
    .flatten()
    .collect();
    rows.extend(bank_details::code_rows(&tx.extras));
    // Translators: how a transaction got into Kontofux.
    rows.extend(row(gettext("Source"), source.as_deref()));
    rows
}

#[cfg(test)]
mod tests {
    use kontofux_core::{
        AccountType, BookingStatus, Currency, Date, ImportFormat, InstantStatus, Money, PaymentDraft, PaymentOrder,
        PaymentOrderKind, PaymentOrderState, PaymentOutcome, PaymentRules, Timestamp, TransactionProvenance,
    };

    use super::*;

    const BANKS_IBAN: &str = "DE89370400440532013000";
    const PAYEE_IBAN: &str = "DE02120300000000202051";
    const MAIN_IBAN: &str = "DE79123456780012340001";
    const SAVINGS_IBAN: &str = "DE25123456780012340003";
    /// 2026-11-16 12:00 UTC.
    const NOW: Timestamp = Timestamp(1_794_830_400);

    fn day(day: u32) -> Date {
        Date::new(2026, 11, day).unwrap()
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn text(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    /// A main (1) and a savings account (2).
    fn database() -> Database {
        let mut database = Database::empty();
        for (name, kind, iban) in
            [("Main Account", AccountType::Checking, MAIN_IBAN), ("Rainy Days", AccountType::Savings, SAVINGS_IBAN)]
        {
            let id = database.add_account("Bank", name.into(), kind, Money::zero(Currency::EUR));
            let account = database.account_groups.iter_mut().flat_map(|group| &mut group.accounts);
            let account = account.into_iter().find(|account| account.id == id).unwrap();
            account.iban = text(iban);
            account.bic = text("DEMODEFFXXX");
            account.owner = text("Alex Example");
        }
        database
    }

    /// Sends 123,45 € from the main account to Erika and returns the order's
    /// reference.
    fn send(database: &mut Database) -> String {
        send_as(database, PaymentOrderKind::Transfer, None)
    }

    /// As [`send`], as an order of `kind` for which the bank reported the
    /// `instant_status`.
    fn send_as(database: &mut Database, kind: PaymentOrderKind, instant_status: Option<InstantStatus>) -> String {
        let draft = PaymentDraft {
            account_id: 1,
            kind,
            payee_name: "Erika Mustermann".into(),
            payee_iban: PAYEE_IBAN.into(),
            payee_bic: text("BYLADEM1001"),
            amount: eur(12_345),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules { today: day(16), instant_transfers: true, dated_transfers: false };
        let order = PaymentOrder::validate_draft(&draft, rules, || "KFXREFERENCE".into(), NOW).unwrap();
        let id = database.add_payment_order(order, NOW).unwrap();
        let outcome = PaymentOutcome {
            state: PaymentOrderState::Accepted,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status,
            extras: kontofux_core::BankExtras::default(),
        };
        database.record_payment_outcome(id, outcome, NOW).unwrap();
        database.payment_order(id).unwrap().end_to_end_reference().to_owned()
    }

    /// The booking of the transfer [`send`] sent, as `tx` has it otherwise,
    /// in a database that has recognised it.
    fn booked(tx: Transaction) -> (Database, Transaction) {
        booked_as(tx, PaymentOrderKind::Transfer, None)
    }

    /// As [`booked`], of a transfer sent with [`send_as`].
    fn booked_as(
        tx: Transaction,
        kind: PaymentOrderKind,
        instant_status: Option<InstantStatus>,
    ) -> (Database, Transaction) {
        let mut database = database();
        let reference = send_as(&mut database, kind, instant_status);
        let tx =
            Transaction { amount: eur(-12_345), booking_date: day(17), end_to_end_reference: Some(reference), ..tx };
        let id = database.add_transaction(1, tx).unwrap();
        assert_eq!(database.reconcile_payment_orders(1, NOW).matched.len(), 1);
        let tx = database.transaction(id).unwrap().clone();
        (database, tx)
    }

    /// The rows as "title: value (note)".
    fn shown(rows: &[DetailTexts]) -> Vec<String> {
        let line = |texts: &DetailTexts| {
            let note = texts.note.as_ref().map(|note| format!(" ({note})")).unwrap_or_default();
            let amount = texts.amount.iter().map(|amount| amount.text.as_str());
            let value: Vec<&str> = amount.chain([texts.value.text.as_str()]).filter(|text| !text.is_empty()).collect();
            format!("{}: {}{note}", texts.title, value.join("\n"))
        };
        rows.iter().map(line).collect()
    }

    fn other_side(database: &Database, tx: &Transaction, transfer: Option<Transfer>) -> Vec<String> {
        shown(&other_side_rows(database, tx, transfer))
    }

    /// A possible duplicate says so first, with what to do; the card
    /// holder of a card account is among the card's rows.
    #[test]
    fn a_possible_duplicate_and_the_card_holder_are_shown() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.mark(keys::POSSIBLE_DUPLICATE, true).text(keys::CARD_HOLDER, "Erika Mustermann");
        let tx = Transaction {
            account_id: 1,
            amount: eur(-1_250),
            counterparty: "Café".into(),
            booking_date: day(16),
            extras: extras.build(),
            ..Transaction::default()
        };
        let rows = shown(&transaction_details(&Database::default(), &tx, DetailsContext::default()).payment);
        assert!(rows[0].starts_with("Possible duplicate: When this transaction was added"), "{rows:#?}");
        let mut beside = database();
        let id = beside.add_transaction(1, Transaction { extras: Default::default(), ..tx.clone() }).unwrap();
        beside.transaction_mut(id).unwrap().provenance.source = TransactionSource::FileImport(ImportFormat::Camt);
        let twice = shown(&transaction_details(&beside, &tx, DetailsContext::default()).payment);
        assert!(twice[0].contains("If it is the same booking, delete one of them"), "{twice:#?}");
        assert!(rows.contains(&"Card Holder: Erika Mustermann".to_owned()), "{rows:#?}");
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(keys::ALSO_REPORTED_AS, "2 2026-05-17 fp1:00112233445566778899aabbccddeeff#0 B1\nCAFE 12");
        let noted = Transaction { extras: extras.build(), ..tx.clone() };
        let rows = shown(&transaction_details(&Database::default(), &noted, DetailsContext::default()).payment);
        assert_eq!(rows[0], "Also Reported by Your Bank: On 2026-05-17: CAFE 12");
        let plain = Transaction { extras: kontofux_core::BankExtras::default(), ..tx };
        let rows = shown(&transaction_details(&Database::default(), &plain, DetailsContext::default()).payment);
        assert!(rows.iter().all(|row| !row.starts_with("Possible") && !row.starts_with("Card Holder")), "{rows:#?}");
    }

    /// A payment of a collective booking, or its total, isn't to be deleted
    /// alone for the other version of it.
    #[test]
    fn a_collective_booking_there_twice_says_what_belongs_together() {
        let first_row = |database: &Database, id| {
            let tx = database.transaction(id).unwrap();
            shown(&transaction_details(database, tx, DetailsContext::default()).payment).remove(0)
        };
        for total_marked in [false, true] {
            let mut database = database();
            let mut add = |minor, bank_ref: &str, format, marked| {
                let tx = Transaction { amount: eur(minor), booking_date: day(16), ..Transaction::default() };
                let id = database.add_transaction(1, tx).unwrap();
                let tx = database.transaction_mut(id).unwrap();
                tx.provenance.source = TransactionSource::FileImport(format);
                tx.provenance.bank_ref = text(bank_ref);
                let mut extras = kontofux_core::BankExtras::builder();
                extras.put(keys::BATCH_COUNT, 2).mark(keys::POSSIBLE_DUPLICATE, marked);
                tx.extras = extras.build();
                id
            };
            let total = add(-120_000, "T1", ImportFormat::Mt940, total_marked);
            let payments = [(-100_000, "B1#0"), (-20_000, "B1#1")]
                .map(|(minor, bank_ref)| add(minor, bank_ref, ImportFormat::Camt, !total_marked));
            if total_marked {
                let row = first_row(&database, total);
                database.remove_transaction(payments[1]).unwrap();
                let rest = first_row(&database, total);
                assert!(rest.contains("has 1 payment of a collective booking"), "{rest}");
                assert!(rest.contains("keep this one and delete that payment"), "{rest}");
                database.remove_transaction(payments[0]).unwrap();
                let alone = first_row(&database, total);
                assert!(alone.contains("no other booking looks the same") && !alone.contains("delete"), "{alone}");
                assert!(row.starts_with("Possible duplicate: This is the total of a collective booking."), "{row}");
                assert!(row.contains("its 2 payments one by one"), "{row}");
                continue;
            }
            for payment in payments {
                let row = first_row(&database, payment);
                assert!(row.starts_with("Possible duplicate: This is one payment of a collective booking."), "{row}");
                assert!(row.contains("1.200,00 €") && !row.contains("-1.200") && row.contains("16"), "{row}");
            }
            database.remove_transaction(payments[1]).unwrap();
            let row = first_row(&database, payments[0]);
            assert!(row.contains("not all of its payments are there any more"), "{row}");
            assert!(row.contains("keep the total and delete the payments that are left"), "{row}");
            let named = kontofux_core::extras::ExactAmount::of(eur(-120_000)).unwrap();
            let tx = database.transaction_mut(payments[0]).unwrap();
            tx.extras = tx.extras.edit().put(keys::BATCH_TOTAL, named).clone().build();
            let row = first_row(&database, payments[0]);
            assert!(row.contains("1.200,00 €") && row.contains("So keep the total"), "{row}");
            database.remove_transaction(total).unwrap();
            let row = first_row(&database, payments[0]);
            assert!(row.contains("no other booking looks the same") && !row.contains("delete"), "{row}");
        }
    }

    /// Two bookings the bank reported both are to be kept.
    #[test]
    fn a_booking_that_stands_for_another_is_not_to_be_deleted() {
        let mut database = database();
        let mut add = |source, change: &dyn Fn(&mut kontofux_core::extras::ExtrasBuilder)| {
            let tx = Transaction { amount: eur(-290), booking_date: day(16), ..Transaction::default() };
            let id = database.add_transaction(1, tx).unwrap();
            let tx = database.transaction_mut(id).unwrap();
            tx.provenance.source = source;
            let mut extras = kontofux_core::BankExtras::builder();
            change(&mut extras);
            tx.extras = extras.build();
            id
        };
        add(TransactionSource::FileImport(ImportFormat::Camt), &|extras| {
            extras.text(keys::ALSO_REPORTED_AS, "2 2026-05-17 fp1:00112233445566778899aabbccddeeff#0 B1");
        });
        let marked = add(TransactionSource::BankSync { connection_id: 2 }, &|extras| {
            extras.mark(keys::POSSIBLE_DUPLICATE, true);
        });
        let tx = database.transaction(marked).unwrap();
        let row = shown(&transaction_details(&database, tx, DetailsContext::default()).payment).remove(0);
        assert!(row.contains("your bank has reported both") && !row.contains("delete"), "{row}");
    }

    #[test]
    fn the_details_start_with_the_other_side_and_end_with_the_codes() {
        let tx = Transaction {
            account_id: 1,
            amount: eur(-9_900),
            counterparty: "Stadtwerke Musterstadt".into(),
            purpose: "Abschlag November".into(),
            booking_date: day(16),
            value_date: Some(day(17)),
            counterparty_iban: text("DE89 3704 0044 0532 0130 00"),
            counterparty_bic: text("COBADEFFXXX"),
            comment: text("Flat"),
            mandate_reference: text("STW-4711"),
            creditor_id: text("DE98ZZZ09999999999"),
            end_to_end_reference: text("E2E-1"),
            customer_reference: text("CUST-1"),
            purpose_code: text("ELEC"),
            transaction_code: text("105"),
            booking_key: text("NDDT"),
            booking_text: text("Lastschrift"),
            text_key_extension: text("992"),
            primanota_number: text("9310"),
            batch_reference: text("BATCH-1"),
            provenance: TransactionProvenance {
                source: TransactionSource::FileImport(ImportFormat::Camt),
                bank_ref: text("BREF-1"),
                ..TransactionProvenance::default()
            },
            ..Transaction::default()
        };
        let several = DetailsContext { several_accounts: true, ..DetailsContext::default() };

        let details = transaction_details(&database(), &tx, several);

        assert_eq!(
            shown(&details.payment),
            [
                "Recipient: Stadtwerke Musterstadt",
                "Recipient IBAN: DE89370400440532013000",
                "Recipient BIC: COBADEFFXXX",
                "Purpose: Abschlag November",
                "Comment: Flat",
                &format!("Booking Date: {}", format_date(day(16))),
                &format!("Value Date: {}", format_date(day(17))),
                "Booking Text: Lastschrift",
                "Status: Booked",
                "Reviewed: No",
                &format!("Your Account: Main Account · {MAIN_IBAN}"),
            ]
        );
        assert_eq!(
            shown(&details.more.rows),
            [
                "Mandate Reference: STW-4711",
                "Creditor ID: DE98ZZZ09999999999",
                "End-to-End Reference: E2E-1",
                "Customer Reference: CUST-1",
                "Batch Reference: BATCH-1",
                "Bank Reference: BREF-1",
                "Purpose Code: ELEC",
                "Transaction Code: 105",
                "Booking Key: NDDT",
                "Text Key Extension: 992",
                "Primanota Number: 9310",
                "Source: Imported from a file",
            ]
        );
    }

    /// What the demo shows of the transaction at `account` with this
    /// counterparty and amount, as "title: value (note)"; a section's rows
    /// are indented below its title.
    fn demo(counterparty: &str, minor: i64) -> Vec<String> {
        let database = kontofux_core::test_support::demo_database(Date::new(2026, 12, 11).unwrap());
        let mut tx =
            database.transactions.iter().filter(|tx| tx.counterparty == counterparty && tx.amount == eur(minor));
        let details = transaction_details(&database, tx.next_back().expect("in the demo"), DetailsContext::default());
        let section = |section: &Section| {
            let heading = format!("{} [{}]", section.title, section.subtitle);
            let rows = shown(&section.rows).into_iter().map(|row| format!("  {row}"));
            std::iter::once(heading).chain(rows).filter(|_| !section.rows.is_empty()).collect::<Vec<_>>()
        };
        [shown(&details.payment), section(&details.batch), section(&details.more)].concat()
    }

    /// All a person sees of each kind a bank says more about, in this order.
    #[test]
    fn the_demo_shows_what_banks_say_of_each_kind_of_payment() {
        let kinds: [(&str, i64, &[&str]); 6] = [
            (
                "HUDSON INN NEW YORK",
                -12_097,
                &[
                    "Recipient: HUDSON INN NEW YORK",
                    "Amount in Foreign Currency: 129,00 $ (Exchange rate: 1 EUR = 1,0850 USD)",
                    "Amount Before Fees: 118,89 €",
                    "Fees: 2,08 € (Auslandseinsatzentgelt (1,75 %))",
                    "Purpose: Hotel 2 Nights",
                    "Paid On: 2026-11-10 18:32",
                    "Card: VISA · •••• 4321",
                    "Booking Date: 2026-11-12",
                    "Booking Text: Kartenzahlung Ausland",
                    "Status: Booked",
                    "Reviewed: No",
                    "More From the Bank [References and technical details]",
                    "  Card Payment Reference: POS-4711-2209",
                    "  Address: 123 Example Street\n10001 New York\nUS",
                    "  Card Terminal: Hudson Inn Front Desk · T-0815-01",
                    "  Transaction Code: 106",
                    "  ISO Transaction Code: PMNT/CCRD/POSD",
                ],
            ),
            (
                "PayPal Europe S.a.r.l. et Cie S.C.A",
                -6_490,
                &[
                    "Recipient: PayPal Europe S.a.r.l. et Cie S.C.A",
                    "Recipient IBAN: DE05500105170000000008",
                    "Ultimate Recipient: Fahrradladen Musterstadt",
                    "Purpose: 1000000004711 PP.1234.PP\nIhr Einkauf bei Fahrradladen Musterstadt",
                    "Booking Date: 2026-11-13",
                    "Booking Text: Lastschrift",
                    "Status: Booked",
                    "Reviewed: No",
                    "More From the Bank [References and technical details]",
                    "  Mandate Reference: PP-5XK2-J9",
                    "  Creditor ID: DE41ZZZ00000000007",
                    "  End-to-End Reference: 1000000004711",
                    "  Transaction Code: 105",
                    "  Payment Scheme: SEPA Core Direct Debit",
                    "  ISO Transaction Code: PMNT/RDDT/ESDD",
                ],
            ),
            (
                "Musterverlag Abo-Service",
                3_990,
                &[
                    "Counterparty: Musterverlag Abo-Service",
                    "Return Reason: Erstattung auf Wunsch des Zahlers (Code MD06)",
                    "Purpose: Zeitschrift Jahresabo",
                    "Booking Date: 2026-11-16",
                    "Booking Text: Lastschrift Wiedergutschrift",
                    "Status: Booked",
                    "Reviewed: No",
                    "More From the Bank [References and technical details]",
                    "  Mandate Reference: ABO-2209",
                    "  Creditor ID: DE84ZZZ00000000009",
                    "  Returned By: Alex Example",
                    "  Transaction Code: 181",
                    "  ISO Transaction Code: PMNT/RDDT/UPDD",
                ],
            ),
            (
                "Kleingartenverein Sonnenschein",
                -8_500,
                &[
                    "Recipient: Kleingartenverein Sonnenschein",
                    "Account Number: 0000471100",
                    "Bank Code: 12345678",
                    "Purpose: Pacht Parzelle 12",
                    "Booking Date: 2026-11-06",
                    "Booking Text: Überweisung",
                    "Status: Booked",
                    "Reviewed: Yes",
                    "More From the Bank [References and technical details]",
                    "  Transaction Code: 020",
                ],
            ),
            (
                "",
                -7_200,
                &[
                    "Booking Date: 2026-11-20",
                    "Booking Text: Sammelüberweisung",
                    "Status: Booked",
                    "Reviewed: No",
                    "Payments in This Batch [3 payments]",
                    "  Erika Mustermann: 25,00 €\nDE53123456780000004300\nAnteil Geburtstagsgeschenk",
                    "  Sportverein Musterstadt e.V.: 34,50 €\nDE26123456780000004301\nTrikot Nr. 7",
                    "  Max Beispiel: DE97500105170000000001\nFahrtkosten",
                    "More From the Bank [References and technical details]",
                    "  Batch Reference: SAMMLER-0001",
                    "  Batch Message ID: KFX-DEMO-BATCH-1",
                    "  Transaction Code: 191",
                    "  ISO Transaction Code: PMNT/ICDT/ESCT",
                ],
            ),
            (
                "ACME Software GmbH",
                338_250,
                &[
                    "Payer: ACME Software GmbH",
                    "Payer IBAN: DE97500105170000000001",
                    "Purpose: LOHN/GEHALT 11/2026",
                    "Booking Date: 2026-11-30",
                    "Booking Text: Lohn, Gehalt, Rente",
                    "Status: Booked",
                    "Reviewed: No",
                    "More From the Bank [References and technical details]",
                    "  Purpose Code: SALA",
                    "  Transaction Code: 153",
                    "  ISO Transaction Code: PMNT/RCDT/SALA",
                ],
            ),
        ];
        for (counterparty, minor, expected) in kinds {
            assert_eq!(demo(counterparty, minor), expected, "{counterparty}");
        }
    }

    #[test]
    fn an_old_account_number_is_shown_only_without_an_iban() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(keys::ACCOUNT_NUMBER, PAYEE_IBAN).text(keys::ULTIMATE_PARTY, "Shop");
        let tx = Transaction { amount: eur(1), extras: extras.build(), ..Transaction::default() };
        let rows = other_side_rows(&database(), &tx, None);
        assert_eq!(shown(&rows), [&format!("Account Number: {PAYEE_IBAN}"), "Ultimate Payer: Shop"]);
        assert_eq!(rows[0].value.iban, None, "may be an invalid IBAN: not shown as one");

        let tx = Transaction { counterparty_iban: text(BANKS_IBAN), ..tx };
        assert_eq!(other_side(&database(), &tx, None), [&format!("Payer IBAN: {BANKS_IBAN}"), "Ultimate Payer: Shop"]);
    }

    /// An earlier version lost a part of the purpose; what the user wrote
    /// since is shown instead of what the bank said.
    #[test]
    fn a_purpose_learned_later_is_shown_unless_the_transaction_was_edited() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(keys::LEARNED_PURPOSE, "Rent\nFlat 7");
        let mut tx = Transaction { purpose: "Rent".into(), extras: extras.build(), ..Transaction::default() };
        tx.provenance.fingerprint =
            Some(kontofux_core::TransactionFingerprint { key: tx.fingerprint_key(), occurrence: 0 });
        assert_eq!(shown(&payment_rows(&tx)), ["Purpose: Rent\nFlat 7"]);
        tx.purpose = "My flat".into();
        assert_eq!(shown(&payment_rows(&tx)), ["Purpose: My flat"]);
    }

    #[test]
    fn a_row_without_a_value_is_left_out() {
        let tx = Transaction {
            counterparty: "  ".into(),
            counterparty_iban: text(""),
            comment: text(" "),
            status: BookingStatus::Future,
            checkmark: true,
            booking_date: day(16),
            provenance: TransactionProvenance { bank_ref: text("BATCH#2"), ..TransactionProvenance::default() },
            ..Transaction::default()
        };
        let details = transaction_details(&database(), &tx, DetailsContext::default());
        let date = format!("Booking Date: {}", format_date(day(16)));
        assert_eq!(shown(&details.payment), [date.as_str(), "Status: Future", "Reviewed: Yes"]);
        assert!(details.batch.rows.is_empty() && details.more.rows.is_empty(), "{details:?}");
    }

    #[test]
    fn the_transfer_sent_fills_in_what_the_bank_left_out() {
        let (database, tx) = booked(Transaction::default());
        assert_eq!(
            other_side(&database, &tx, None),
            [
                "Recipient: Erika Mustermann (From your transfer)",
                &format!("Recipient IBAN: {PAYEE_IBAN} (From your transfer)"),
                "Recipient BIC: BYLADEM1001 (From your transfer)",
            ]
        );
        let sent = format!("Sent With Kontofux: Transfer · {}", format_timestamp(NOW));
        assert_eq!(shown(&own_side_rows(&database, &tx, DetailsContext::default())), [sent]);
    }

    #[test]
    fn what_the_bank_sent_stays() {
        // The same IBAN in the bank's spelling, the name cut short by it.
        let (database, tx) = booked(Transaction {
            counterparty: "ERIKA MUSTERM".into(),
            counterparty_iban: text("de02 1203 0000 0000 2020 51"),
            ..Transaction::default()
        });
        assert_eq!(
            other_side(&database, &tx, None),
            [
                "Recipient: ERIKA MUSTERM",
                &format!("Recipient IBAN: {PAYEE_IBAN}"),
                "Recipient BIC: BYLADEM1001 (From your transfer)",
            ]
        );
    }

    #[test]
    fn another_iban_from_the_bank_is_shown_alone() {
        let (database, tx) = booked(Transaction { counterparty_iban: text(BANKS_IBAN), ..Transaction::default() });
        assert_eq!(other_side(&database, &tx, None), [format!("Recipient IBAN: {BANKS_IBAN}")]);
    }

    #[test]
    fn a_transfer_between_own_accounts_has_the_other_accounts_iban() {
        let mut database = database();
        let elsewhere = database
            .add_other_account("Building Savings", PAYEE_IBAN, kontofux_core::reports::OtherAccountKind::Savings)
            .unwrap();
        let tx =
            Transaction { account_id: 1, amount: eur(-100), counterparty: "Alex".into(), ..Transaction::default() };
        let transfer = |counterpart, found| Some(Transfer { counterpart, found });

        let pair = transfer(TransferCounterpart::Account(2), TransferFound::Pair);
        let note = "(From the details of your account “Rainy Days”)";
        assert_eq!(
            other_side(&database, &tx, pair),
            [
                "Recipient: Alex",
                &format!("Recipient IBAN: {SAVINGS_IBAN} {note}"),
                &format!("Recipient BIC: DEMODEFFXXX {note}"),
            ]
        );
        let outside = transfer(TransferCounterpart::OtherAccount(elsewhere), TransferFound::Marked);
        assert_eq!(other_side(&database, &tx, outside).len(), 2);
        // Nobody knows, or it isn't the account the money went to.
        for transfer in [
            None,
            transfer(TransferCounterpart::Unknown, TransferFound::Marked),
            transfer(TransferCounterpart::Account(2), TransferFound::DepotEntry),
        ] {
            assert_eq!(other_side(&database, &tx, transfer), ["Recipient: Alex"], "{transfer:?}");
        }
        // The bank names another account.
        let tx = Transaction { counterparty_iban: text(BANKS_IBAN), ..tx };
        assert_eq!(other_side(&database, &tx, pair), ["Recipient: Alex", &format!("Recipient IBAN: {BANKS_IBAN}")]);
    }

    #[test]
    fn the_other_side_is_named_by_where_the_money_went() {
        let tx = |minor| Transaction { amount: eur(minor), ..Transaction::default() };
        let code = |minor, code: &str| Transaction { transaction_code: text(code), ..tx(minor) };
        let with = |minor, set: fn(&mut kontofux_core::extras::ExtrasBuilder)| {
            let mut extras = kontofux_core::BankExtras::builder();
            set(&mut extras);
            Transaction { extras: extras.build(), ..tx(minor) }
        };
        for (tx, expected) in [
            (tx(-1), Role::Recipient),
            (tx(1), Role::Payer),
            (tx(0), Role::Unclear),
            // A direct debit paid.
            (Transaction { mandate_reference: text("M-1"), ..tx(-1) }, Role::Recipient),
            // One collected, or given back.
            (Transaction { mandate_reference: text("M-1"), ..tx(1) }, Role::Unclear),
            (Transaction { creditor_id: text("DE98ZZZ09999999999"), ..tx(1) }, Role::Unclear),
            // A transfer that came back from its recipient.
            (Transaction { return_reason: text("AC04"), ..tx(1) }, Role::Unclear),
            (code(1, "159"), Role::Unclear),
            (code(-1, "109"), Role::Unclear),
            (code(1, "166"), Role::Payer),
            (code(-1, "116"), Role::Recipient),
            // What the bank says beyond the fields: a reversal, a return in
            // its words or by whom, an ISO code of a return (of the payment
            // or of the whole booking).
            (with(1, |extras| _ = extras.mark(keys::REVERSAL, true)), Role::Unclear),
            (with(-1, |extras| _ = extras.mark(keys::REVERSAL, true)), Role::Unclear),
            (with(1, |extras| _ = extras.text(keys::RETURN_TEXT, "Konto erloschen")), Role::Unclear),
            (with(-1, |extras| _ = extras.text(keys::RETURN_ORIGINATOR, "Bank")), Role::Unclear),
            (with(1, |extras| _ = extras.text(keys::ISO_CODE, "PMNT/RCDT/RRTN")), Role::Unclear),
            (with(-1, |extras| _ = extras.text(keys::BOOKING_ISO_CODE, "PMNT/RDDT/UPDD")), Role::Unclear),
            (with(1, |extras| _ = extras.text(keys::ISO_CODE, "PMNT/RCDT/ESCT")), Role::Payer),
            (with(-1, |extras| _ = extras.text(keys::ISO_CODE, "PMNT/RDDT/ESDD")), Role::Recipient),
        ] {
            assert_eq!(role(&tx), expected, "{tx:?}");
        }
    }

    /// The adapter's fixture `bank-data.camt.xml`, entry REF-3: a direct
    /// debit to PayPal for a shop, reversed. PayPal was paid, not the payer
    /// of the money that comes back.
    #[test]
    fn a_reversal_names_the_parties_of_what_it_takes_back_neither_way() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras
            .mark(keys::REVERSAL, true)
            .text(keys::ULTIMATE_PARTY, "Bookshop Example")
            .text(keys::ISO_CODE, "PMNT/RDDT/ESDD")
            .text(keys::BOOKING_ISO_CODE, "PMNT/RDDT/UPDD");
        let tx = Transaction {
            amount: eur(1_999),
            counterparty: "PayPal Europe".into(),
            transaction_code: text("105"),
            extras: extras.build(),
            ..Transaction::default()
        };
        let expected = ["Counterparty: PayPal Europe", "Ultimate Counterparty: Bookshop Example"];
        assert_eq!(other_side(&database(), &tx, None), expected);
    }

    #[test]
    fn a_booked_instant_transfer_says_whether_it_arrived_below_the_recipient() {
        let statuses = [
            (Some(InstantStatus::Executed), "Received by Payee"),
            (Some(InstantStatus::InProcess), "Not Confirmed When Last Asked"),
            (Some(InstantStatus::Failed), "Failed"),
            // The booking alone doesn't make it received.
            (None, "Not Reported by Bank"),
        ];
        for (reported, expected) in statuses {
            let tx = Transaction { purpose: "Rechnung 4711".into(), ..Transaction::default() };
            let (database, tx) = booked_as(tx, PaymentOrderKind::InstantTransfer, reported);
            let rows = transaction_details(&database, &tx, DetailsContext::default()).payment;
            let titles: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
            let at = titles.iter().position(|title| *title == "Instant Transfer Status").expect("shown");
            assert_eq!(rows[at].value.text, expected);
            assert_eq!(titles[at - 1], "Recipient BIC", "{titles:?}");
            assert_eq!(titles[at + 1], "Purpose", "{titles:?}");
        }
    }

    /// The status outlives the order it was sent as.
    #[test]
    fn the_instant_status_stays_when_the_order_is_removed() {
        for status in [InstantStatus::Executed, InstantStatus::InProcess, InstantStatus::Failed] {
            let (mut database, tx) = booked_as(Transaction::default(), PaymentOrderKind::InstantTransfer, Some(status));
            let row = |database: &Database| {
                let rows =
                    transaction_details(database, database.transaction(tx.id).unwrap(), DetailsContext::default());
                shown(&rows.payment).into_iter().find(|row| row.starts_with("Instant Transfer Status"))
            };
            let before = row(&database);
            assert!(before.is_some());
            let order = database.payment_order_booked_by(tx.id).unwrap().id();
            database.remove_payment_order(order).unwrap();
            assert_eq!(row(&database), before, "{status:?}");
        }
    }

    #[test]
    fn a_transaction_without_an_instant_transfer_has_no_instant_status() {
        let elsewhere = Transaction { account_id: 1, amount: eur(-12_345), ..Transaction::default() };
        for (database, tx) in [booked(Transaction::default()), (database(), elsewhere)] {
            let rows = shown(&transaction_details(&database, &tx, DetailsContext::default()).payment);
            assert!(rows.iter().all(|row| !row.starts_with("Instant Transfer Status")), "{rows:#?}");
        }
    }

    /// The payee of a sent transfer doesn't go with the order's record.
    #[test]
    fn an_order_removed_from_the_history_leaves_who_its_transfer_went_to() {
        let mut database = database();
        let reference = send(&mut database);
        let booking = Transaction {
            amount: eur(-12_345),
            booking_date: Date::new(2026, 11, 17).unwrap(),
            end_to_end_reference: Some(reference),
            ..Transaction::default()
        };
        let id = database.add_transaction(1, booking).unwrap();
        let [order] = database.reconcile_payment_orders(1, NOW).matched[..] else { panic!("not matched") };
        let before = other_side(&database, database.transaction(id).unwrap(), None);
        assert!(before.len() >= 2, "{before:?}");

        database.remove_payment_order(order).unwrap();

        assert_eq!(other_side(&database, database.transaction(id).unwrap(), None), before);
    }

    #[test]
    fn an_iban_learned_from_another_source_is_the_banks() {
        let mut learned = kontofux_core::BankExtras::builder();
        learned.text(keys::LEARNED_IBAN, BANKS_IBAN);
        let tx = Transaction {
            counterparty: "Alex".into(),
            amount: eur(-1),
            extras: learned.build(),
            ..Transaction::default()
        };
        let expected = ["Recipient: Alex".to_owned(), format!("Recipient IBAN: {BANKS_IBAN}")];
        assert_eq!(other_side(&database(), &tx, None), expected);
    }

    #[test]
    fn a_booking_without_the_orders_reference_takes_nothing_from_it() {
        let mut database = database();
        send(&mut database);
        let id = database.add_transaction(1, Transaction { amount: eur(-12_345), ..Transaction::default() }).unwrap();
        // Its booking has no reference: it may be another payment.
        assert!(database.reconcile_payment_orders(1, NOW).matched.is_empty());
        let tx = database.transaction(id).unwrap();
        assert!(other_side(&database, tx, None).is_empty());
    }
}
