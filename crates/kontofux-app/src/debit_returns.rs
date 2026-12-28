/* debit_returns.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Returning a direct debit ("Returnable Direct Debits", the GNOME app's
// `returnable_debits_view`): what a debit of the bank's list says about
// itself and whether it can still be returned, which one a transaction is,
// and every detail of a return for its review.
//
// The bank's list isn't kept: what can be returned changes by the day. Only
// what it says about returns already sent is noted
// (`App::note_listed_debits`).

use kontofux_banking::{HeldListing, OrderKind, OrderSummary};
use kontofux_core::extras::Moment;
use kontofux_core::{
    Database, Date, DebitDetails, HeldPayment, NotReturnable, PaymentOrder, PaymentOrderKind, PaymentOrderState,
    ReturnReason, ReturnableDebit, Settings, Timestamp,
};

use crate::application::App;
use crate::change::Change;
use crate::dates::{format_date, format_moment};
use crate::i18n::gettext;
use crate::payment_form::format_amount;

/// The longest any payer can have a direct debit taken back, in days: 13
/// months, for one without a mandate.
const RETURNABLE_DAYS: i64 = 400;

/// Whether the details of a transaction offer to return it: it may be a
/// direct debit, the account's bank takes returns, none was sent for it, and
/// it isn't too old for any. The bank's list has the last word.
pub fn offers_return(database: &Database, transaction_id: u64, today: Date) -> bool {
    database.transaction(transaction_id).is_some_and(|tx| {
        tx.booking_date >= today.add_days(-RETURNABLE_DAYS)
            && database.offers_debit_returns(tx.account_id)
            && database.is_returnable_debit(transaction_id)
            && database.return_of_booking(transaction_id).is_none()
    })
}

/// Whether a listed debit can be returned, or why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebitStatus {
    Returnable,
    /// The bank lists it as returned, on this day if it says so.
    Returned(Option<Date>),
    BusinessToBusiness,
    /// The user returned it with Kontofux, or one with the same data, which
    /// can't be told apart ([`Database::earlier_return`]).
    Accepted,
    /// The same, but nobody knows whether the bank carried it out.
    Unknown,
}

impl DebitStatus {
    /// Of `debit`, which the bank listed for the account.
    pub fn of(database: &Database, account_id: u64, debit: &ReturnableDebit) -> Self {
        match debit.check_returnable() {
            Err(NotReturnable::Returned) => Self::Returned(debit.returned_on),
            Err(NotReturnable::BusinessToBusiness) => Self::BusinessToBusiness,
            Ok(()) => match database.earlier_return(account_id, debit).map(PaymentOrder::state) {
                None => Self::Returnable,
                Some(PaymentOrderState::Accepted) => Self::Accepted,
                Some(_) => Self::Unknown,
            },
        }
    }

    /// Why the debit can't be returned, as a sentence; `None` if it can.
    pub fn text(self) -> Option<String> {
        Some(match self {
            Self::Returnable => return None,
            // Translators: {date} is a day.
            Self::Returned(Some(date)) => gettext("Returned on {date}.").replace("{date}", &format_date(date)),
            Self::Returned(None) => gettext("Returned already."),
            Self::BusinessToBusiness => {
                gettext("A direct debit between companies: your bank doesn't take it back.")
            }
            Self::Accepted => gettext("Your bank accepted the return of this direct debit, or of one with the same details."),
            Self::Unknown => gettext(
                "The return of this direct debit, or of one with the same details, was sent, but it isn't known whether your bank has carried it out. Check with your bank, then record what you found in Payment Orders.",
            ),
        })
    }
}

/// The lines below the creditor in a debit's row: amount and day, the
/// purpose, and why it can't be returned.
pub fn row_lines(settings: Settings, debit: &ReturnableDebit, status: Option<DebitStatus>) -> String {
    let amount = format_amount(settings, debit.payment.amount);
    let what = format!("{amount} · {}", format_date(debit.details.booked_on));
    let purpose = Some(debit.payment.purpose.clone()).filter(|text| !text.trim().is_empty());
    let lines = [Some(what), purpose, status.and_then(DebitStatus::text)];
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

/// Whom a debit paid, for its row: the name, or what else the bank says.
pub fn creditor(debit: &ReturnableDebit) -> String {
    let DebitDetails { creditor_id, .. } = &debit.details;
    let names = [Some(&debit.payment.payee_name), creditor_id.as_ref(), Some(&debit.payment.payee_iban)];
    let named = names.into_iter().flatten().find(|name| !name.trim().is_empty());
    // Translators: a direct debit whose creditor the bank doesn't name.
    named.cloned().unwrap_or_else(|| gettext("Unknown Creditor"))
}

/// The debit of the bank's list `listed` that is the transaction, if it can
/// be returned.
///
/// # Errors
///
/// Why it can't, or why it isn't clear which one it is, as a sentence.
pub fn debit_of_transaction(
    database: &Database,
    account_id: u64,
    transaction_id: u64,
    listed: &[ReturnableDebit],
) -> Result<ReturnableDebit, String> {
    let debit = database.listed_debit_of(transaction_id, listed).ok_or_else(|| {
        gettext(
            "Kontofux found no direct debit in your bank's list that is clearly this transaction. If you see it in the list, return it there. If not, your bank may no longer take it back; ask your bank.",
        )
    })?;
    match DebitStatus::of(database, account_id, debit).text() {
        None => Ok(debit.clone()),
        Some(why) => Err(why),
    }
}

/// Why the user returns a debit, as the user is asked.
pub fn reason_text(reason: ReturnReason) -> String {
    match reason {
        ReturnReason::Disputed => gettext("You object to the direct debit"),
        ReturnReason::NoMandate => gettext("You gave no mandate for it"),
    }
}

/// When the user may give a reason.
pub fn reason_note(reason: ReturnReason) -> String {
    match reason {
        ReturnReason::Disputed => {
            gettext("Within eight weeks after the booking, without having to say why.")
        }
        ReturnReason::NoMandate => gettext(
            "You never allowed the creditor to collect money from this account, or withdrew it. Possible for 13 months.",
        ),
    }
}

/// Every detail of a debit (title, value), without what the bank doesn't
/// say.
pub fn debit_rows(settings: Settings, payment: &HeldPayment, details: &DebitDetails) -> Vec<(String, String)> {
    let some = |text: &Option<String>| text.clone().unwrap_or_default();
    let booked = Moment { date: details.booked_on, time: details.booked_time };
    [
        // Translators: who collected a direct debit.
        (gettext("Creditor"), payment.payee_name.clone()),
        (gettext("IBAN"), kontofux_core::sepa::normalize_iban(&payment.payee_iban)),
        (gettext("BIC"), some(&payment.payee_bic)),
        (gettext("Amount"), format_amount(settings, payment.amount)),
        (gettext("Booking Date"), format_moment(booked)),
        (gettext("Value Date"), details.value_date.map(format_date).unwrap_or_default()),
        (gettext("Purpose"), payment.purpose.clone()),
        (gettext("Mandate Reference"), some(&details.mandate_reference)),
        (gettext("Creditor ID"), some(&details.creditor_id)),
        (gettext("End-to-End Reference"), some(&payment.end_to_end_reference)),
        (gettext("Bank Reference"), some(&details.bank_id)),
        (gettext("Transaction Code"), some(&details.transaction_code)),
    ]
    .into_iter()
    .filter(|(_, value)| !value.trim().is_empty())
    .collect()
}

/// The rows of a return's review (title, value): the debit as the prepared
/// order names it, the reason and the price; `None` for any other order. The
/// backend may leave out of the message what the bank doesn't ask for.
pub fn review_rows(settings: Settings, summary: &OrderSummary) -> Option<Vec<(String, String)>> {
    let OrderKind::ReturnDebit { details, reason } = &summary.kind else { return None };
    let payment = HeldPayment {
        payee_name: summary.payee_name.clone(),
        payee_iban: summary.payee_iban.clone(),
        payee_bic: summary.payee_bic.clone(),
        amount: summary.amount,
        purpose: summary.purpose.clone(),
        end_to_end_reference: summary.end_to_end_reference.clone(),
    };
    let mut rows = debit_rows(settings, &payment, details);
    rows.push((gettext("Reason"), reason_text(*reason)));
    if let Some(price) = summary.price {
        // Translators: what the bank charges the user for an order.
        rows.push((gettext("Your Bank Charges"), format_amount(settings, price)));
    }
    Some(rows)
}

/// What Payment Orders says about the debit a return names, besides what
/// every order has; nothing for any other order.
pub fn order_rows(order: &PaymentOrder) -> Vec<(String, String)> {
    let PaymentOrderKind::DirectDebitReturn(debit) = order.kind() else { return Vec::new() };
    let some = |text: &Option<String>| text.clone().unwrap_or_default();
    let reason = debit.reason.as_deref().unwrap_or_default();
    let reason = ReturnReason::from_code(reason).map_or_else(|| reason.to_owned(), reason_text);
    [
        (gettext("Booking Date"), format_date(debit.booked_on)),
        (gettext("Mandate Reference"), some(&debit.mandate_reference)),
        (gettext("Creditor ID"), some(&debit.creditor_id)),
        (gettext("Reason"), reason),
    ]
    .into_iter()
    .filter(|(_, value)| !value.trim().is_empty())
    .collect()
}

/// What the question before removing `order` from Payment Orders says.
pub fn removal_text(order: Option<&PaymentOrder>) -> String {
    let text = gettext("This only removes Kontofux's record; it changes nothing at your bank.");
    let returned = order.is_some_and(|order| {
        matches!(order.kind(), PaymentOrderKind::DirectDebitReturn(_)) && *order.state() == PaymentOrderState::Accepted
    });
    if returned {
        // Kontofux keeps a debit from being returned twice by that record.
        format!("{text} {}", gettext("Kontofux then no longer knows that this direct debit was returned."))
    } else {
        text
    }
}

impl App {
    /// Notes what the bank's list just fetched for the account says about the
    /// returns whose outcome isn't known; nothing if it lacks any debit, as
    /// the one it lacks may be the one returned. Saves only if it says
    /// anything.
    pub fn note_listed_debits(&self, account_id: u64, listing: &HeldListing<ReturnableDebit>) {
        if listing.cut_short || listing.left_out > 0 {
            return;
        }
        let _ = self.try_mutate(Change::Hidden, |database| {
            database.confirm_listed_returns(account_id, &listing.orders, Timestamp::now()).then_some(()).ok_or(())
        });
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::test_support::no_bank_services;
    use kontofux_core::{
        AccountType, Availability, BackendId, BankAccount, BankExtras, BankService, BookingStatus, ConnectionKind,
        Currency, FinTsPinTan, LinkDecision, Money, PaymentOutcome, Transaction,
    };

    use super::*;

    const NOW: Timestamp = Timestamp(1_780_000_000);

    fn day() -> Date {
        Date::new(2026, 5, 15).unwrap()
    }

    /// A database with a linked account whose bank offers returns, and its id.
    fn database() -> (Database, u64) {
        let mut db = Database::empty();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("1".into()));
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let bank_account = BankAccount { backend_ref: Some("1.a".into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(account))]).unwrap();
        offer(&mut db, Availability::Offered);
        (db, account)
    }

    fn offer(db: &mut Database, availability: Availability) {
        let mut services = no_bank_services();
        services.more.set(BankService::ReturnableDebits, Availability::Offered, false);
        services.more.set(BankService::DirectDebitReturn, availability, false);
        db.account_links.iter_mut().for_each(|link| link.services = Some(services));
    }

    fn debit(id: &str) -> ReturnableDebit {
        ReturnableDebit {
            payment: HeldPayment {
                payee_name: "Stadtwerke".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: Some("BYLADEM1001".into()),
                amount: Money::from_minor(7_800, Currency::EUR),
                purpose: "Abschlag".into(),
                end_to_end_reference: Some(format!("E2E-{id}")),
            },
            details: DebitDetails {
                booked_on: day(),
                booked_time: None,
                bank_id: Some(id.into()),
                transaction_code: Some("NDDT+105".into()),
                mandate_reference: Some("MANDAT".into()),
                creditor_id: Some("DE98ZZZ09999999999".into()),
                value_date: Some(day().add_days(1)),
            },
            returned: false,
            returned_on: None,
        }
    }

    fn booked(db: &mut Database, account: u64, debit: &ReturnableDebit) -> u64 {
        let tx = Transaction {
            amount: debit.payment.amount.checked_neg().unwrap(),
            booking_date: debit.details.booked_on,
            status: BookingStatus::Booked,
            end_to_end_reference: debit.payment.end_to_end_reference.clone(),
            mandate_reference: debit.details.mandate_reference.clone(),
            transaction_code: Some("105".into()),
            ..Transaction::default()
        };
        db.add_transaction(account, tx).unwrap()
    }

    /// Sends the return of `debit`; its outcome is `state`.
    fn returned(db: &mut Database, account: u64, debit: &ReturnableDebit, tx: Option<u64>, state: PaymentOrderState) {
        let order = PaymentOrder::for_returned_debit(account, debit, ReturnReason::Disputed, tx, NOW).unwrap();
        let id = db.add_payment_order(order, NOW).unwrap();
        let outcome = PaymentOutcome {
            state,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: BankExtras::default(),
        };
        db.record_payment_outcome(id, outcome, NOW).unwrap();
    }

    #[test]
    fn each_listed_debit_says_whether_it_can_be_returned() {
        let (mut db, account) = database();
        let status = |db: &Database, debit: &ReturnableDebit| DebitStatus::of(db, account, debit);
        let open = debit("1");
        assert_eq!(status(&db, &open), DebitStatus::Returnable);
        assert_eq!(DebitStatus::Returnable.text(), None);
        let mut gone = debit("2");
        gone.returned = true;
        assert_eq!(status(&db, &gone), DebitStatus::Returned(None));
        gone.returned_on = Some(day());
        assert!(status(&db, &gone).text().unwrap().contains(&format_date(day())));
        let mut company = debit("3");
        company.details.transaction_code = Some("NDDT+104".into());
        assert!(status(&db, &company).text().unwrap().contains("between companies"));

        returned(&mut db, account, &open, None, PaymentOrderState::Unknown);
        assert!(status(&db, &open).text().unwrap().contains("isn't known"));
        returned(&mut db, account, &debit("4"), None, PaymentOrderState::Accepted);
        assert_eq!(status(&db, &debit("4")), DebitStatus::Accepted);
        assert_eq!(status(&db, &debit("5")), DebitStatus::Returnable, "another one");
        let renamed =
            ReturnableDebit { details: DebitDetails { bank_id: Some("9".into()), ..debit("4").details }, ..debit("4") };
        let text = status(&db, &renamed).text().unwrap();
        assert!(text.contains("or of one with the same details"), "true for a twin, too: {text}");
    }

    #[test]
    fn a_transaction_offers_its_return_only_where_it_can_be_one() {
        let (mut db, account) = database();
        let tx = booked(&mut db, account, &debit("1"));
        assert!(offers_return(&db, tx, day()));
        assert!(offers_return(&db, tx, day().add_days(RETURNABLE_DAYS)));
        assert!(!offers_return(&db, tx, day().add_days(RETURNABLE_DAYS + 1)), "too old");
        assert!(!offers_return(&db, 999, day()));
        offer(&mut db, Availability::NotOffered);
        assert!(!offers_return(&db, tx, day()), "the bank doesn't take returns");
        offer(&mut db, Availability::BankDecides);
        assert!(offers_return(&db, tx, day()));
        returned(&mut db, account, &debit("1"), Some(tx), PaymentOrderState::Unknown);
        assert!(!offers_return(&db, tx, day()), "it may be returned already");
    }

    /// Only where exactly one listed debit fits, and it can be returned.
    #[test]
    fn a_transactions_debit_is_found_only_if_it_is_clear_which_it_is() {
        let (mut db, account) = database();
        let tx = booked(&mut db, account, &debit("1"));
        let find = |db: &Database, listed: &[ReturnableDebit]| debit_of_transaction(db, account, tx, listed);
        assert_eq!(find(&db, &[debit("2"), debit("1")]), Ok(debit("1")));
        assert!(find(&db, &[debit("2")]).unwrap_err().contains("no direct debit"));
        assert!(find(&db, &[]).is_err());
        let twin = |id: &str| ReturnableDebit {
            details: DebitDetails { bank_id: Some(id.into()), ..debit("1").details },
            ..debit("1")
        };
        assert!(find(&db, &[twin("a"), twin("b")]).unwrap_err().contains("clearly this"));
        let gone = ReturnableDebit { returned: true, ..debit("1") };
        assert!(find(&db, &[gone]).unwrap_err().contains("Returned"));
        returned(&mut db, account, &debit("1"), Some(tx), PaymentOrderState::Accepted);
        assert!(find(&db, &[debit("1")]).is_err());
    }

    /// Whatever the bank listed is on the review page, as the prepared order
    /// sends it, with the reason and the price.
    #[test]
    fn the_review_shows_everything_that_is_sent() {
        let ReturnableDebit { payment, details, .. } = debit("ID-1");
        let summary = OrderSummary {
            kind: OrderKind::ReturnDebit { details, reason: ReturnReason::NoMandate },
            account_iban: None,
            ordering_name: String::new(),
            payee_name: payment.payee_name,
            payee_iban: payment.payee_iban,
            payee_bic: payment.payee_bic,
            amount: payment.amount,
            purpose: payment.purpose,
            end_to_end_reference: payment.end_to_end_reference,
            price: Some(Money::from_minor(35, Currency::EUR)),
        };
        let settings = Settings::default();
        let rows = review_rows(settings, &summary).unwrap();
        let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
        let amount = |minor| format_amount(settings, Money::from_minor(minor, Currency::EUR));
        let (booked, valued) = (format_date(day()), format_date(day().add_days(1)));
        assert_eq!(
            values,
            [
                "Stadtwerke",
                "DE02120300000000202051",
                "BYLADEM1001",
                &amount(7_800),
                &booked,
                &valued,
                "Abschlag",
                "MANDAT",
                "DE98ZZZ09999999999",
                "E2E-ID-1",
                "ID-1",
                "NDDT+105",
                "You gave no mandate for it",
                &amount(35),
            ]
        );
        let bare = OrderSummary {
            payee_iban: String::new(),
            payee_bic: None,
            end_to_end_reference: None,
            price: None,
            ..summary.clone()
        };
        assert_eq!(review_rows(settings, &bare).unwrap().len(), rows.len() - 4, "nothing is made up");
        let other = OrderSummary { kind: OrderKind::DeleteScheduled, ..summary };
        assert_eq!(review_rows(settings, &other), None);
    }

    #[test]
    fn a_row_says_what_was_debited_and_why_it_cant_be_returned() {
        let settings = Settings::default();
        let mut listed = debit("1");
        let what = format!("{} · {}", format_amount(settings, listed.payment.amount), format_date(day()));
        assert_eq!(row_lines(settings, &listed, Some(DebitStatus::Returnable)), format!("{what}\nAbschlag"));
        listed.payment.purpose.clear();
        assert_eq!(row_lines(settings, &listed, None), what);
        assert!(row_lines(settings, &listed, Some(DebitStatus::BusinessToBusiness)).contains("between companies"));
    }

    #[test]
    fn payment_orders_names_the_debit_and_the_reason() {
        let order = PaymentOrder::for_returned_debit(1, &debit("1"), ReturnReason::Disputed, None, NOW).unwrap();
        let values: Vec<String> = order_rows(&order).into_iter().map(|(_, value)| value).collect();
        assert_eq!(values, [&format_date(day()), "MANDAT", "DE98ZZZ09999999999", "You object to the direct debit"]);
    }

    #[test]
    fn removing_an_accepted_return_says_what_is_forgotten() {
        let (mut db, account) = database();
        returned(&mut db, account, &debit("1"), None, PaymentOrderState::Accepted);
        returned(&mut db, account, &debit("2"), None, PaymentOrderState::Rejected { reason: None });
        let texts: Vec<String> = db.payment_orders().map(|order| removal_text(Some(order))).collect();
        let forgets: Vec<bool> = texts.iter().map(|text| text.contains("no longer knows")).collect();
        assert_eq!(forgets, [false, true], "newest first");
        assert!(texts.iter().all(|text| text.contains("changes nothing at your bank")));
        assert_eq!(removal_text(None), texts[0]);
    }

    #[test]
    fn a_creditor_without_a_name_is_told_by_what_the_bank_says() {
        let mut debit = debit("1");
        assert_eq!(creditor(&debit), "Stadtwerke");
        debit.payment.payee_name.clear();
        assert_eq!(creditor(&debit), "DE98ZZZ09999999999");
        debit.details.creditor_id = None;
        assert_eq!(creditor(&debit), "DE02120300000000202051");
        debit.payment.payee_iban.clear();
        assert_eq!(creditor(&debit), "Unknown Creditor");
    }
}
