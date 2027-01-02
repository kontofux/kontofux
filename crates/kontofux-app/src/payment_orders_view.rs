/* payment_orders_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Payment Orders" says and lists (the GNOME app's
// `payment_orders_view` is the view): the orders' kinds, states and
// outcomes in words, and which orders of the history are listed: every
// order that needs the user's attention, and a page of the newest others.

use kontofux_banking_app::orders::UnrecognisedOrder;
use kontofux_core::extras::keys;
use kontofux_core::{
    BankExtras, Database, InstantStatus, LoginOrder, NotSentReason, OtherOrderKind, PaymentOrder, PaymentOrderKind,
    PaymentOrderState, Settings, TrackedStatus,
};

use crate::bank_details::plain_row as plain_row_of;
use crate::dates::format_timestamp;
use crate::detail_row::DetailTexts;
use crate::i18n::gettext;
use crate::payment_dialog::similar_order_line;
use crate::payment_form::format_amount;

/// What kind of payment order `kind` is, e.g. "Instant transfer".
pub fn kind_label(kind: &PaymentOrderKind) -> String {
    match kind {
        PaymentOrderKind::Transfer => gettext("Transfer"),
        PaymentOrderKind::InstantTransfer => gettext("Instant transfer"),
        PaymentOrderKind::StandingOrder(_) => gettext("New standing order"),
        PaymentOrderKind::StandingOrderChange { .. } => gettext("Standing order change"),
        PaymentOrderKind::StandingOrderSuspension { .. } => gettext("Standing order suspension"),
        PaymentOrderKind::StandingOrderDeletion { .. } => gettext("Standing order deletion"),
        PaymentOrderKind::ScheduledTransferChange { .. } => gettext("Scheduled transfer change"),
        PaymentOrderKind::ScheduledTransferDeletion { .. } => gettext("Scheduled transfer deletion"),
        // Translators: a transfer between accounts at the same bank
        // ("Umbuchung").
        PaymentOrderKind::InternalTransfer => gettext("Internal transfer"),
        // Translators: one order that pays several recipients
        // ("Sammelüberweisung").
        PaymentOrderKind::CollectiveTransfer { instant: false, .. } => gettext("Collective transfer"),
        PaymentOrderKind::CollectiveTransfer { instant: true, .. } => gettext("Instant collective transfer"),
        // Translators: an order that gives a direct debit back
        // ("Lastschriftrückgabe").
        PaymentOrderKind::DirectDebitReturn(_) => gettext("Return of a direct debit"),
        PaymentOrderKind::Other(other) => match other.kind() {
            // Translators: a recipient the bank asks no TAN for
            // ("Vertrauensempfänger").
            Some(OtherOrderKind::TrustedPayeeAddition) => gettext("New trusted recipient"),
            Some(OtherOrderKind::TrustedPayeeChange) => gettext("Trusted recipient change"),
            Some(OtherOrderKind::TrustedPayeeRemoval) => gettext("Trusted recipient removal"),
            // Translators: tells the bank to pay interest untaxed up to an
            // amount ("Freistellungsauftrag").
            Some(OtherOrderKind::ExemptionOrderCreation) => gettext("New exemption order"),
            Some(OtherOrderKind::ExemptionOrderChange) => gettext("Exemption order change"),
            Some(OtherOrderKind::ExemptionOrderRemoval) => gettext("Exemption order deletion"),
            None => gettext("Order of a newer Kontofux version"),
        },
    }
}

/// What an order is listed as: whom it pays, or what kind of order it is
/// if it names nobody.
pub fn order_title(order: &PaymentOrder) -> String {
    match order.payee_name() {
        "" => kind_label(order.kind()),
        name => name.to_owned(),
    }
}

/// Where `order` was sent from: a title and the account's name, or the
/// bank's for an order that was given to a login.
pub fn sent_from(database: &Database, order: &PaymentOrder) -> (String, String) {
    if let Some(account) = database.account(order.account_id()) {
        return (gettext("From Account"), account.name.clone());
    }
    let connection = order.login_connection().and_then(|id| database.bank_connection(id));
    (gettext("Bank"), connection.map(|connection| connection.name.clone()).unwrap_or_default())
}

/// The line below an order's title: what it moves (or, for an order that
/// pays nothing, what kind it is), its state and when it was made.
pub fn order_line(settings: Settings, order: &PaymentOrder) -> String {
    let what = if order.is_for_login() { kind_label(order.kind()) } else { format_amount(settings, order.amount()) };
    // Translators: "<amount> · <state> · <date>" of a payment order.
    gettext("{amount} · {state} · {date}")
        .replace("{amount}", &what)
        .replace("{state}", &order_state_label(order))
        .replace("{date}", &format_timestamp(order.created_at()))
}

/// An order the user has to check, in one line with others.
pub fn unsettled_line(settings: Settings, order: &PaymentOrder) -> String {
    if !order.is_for_login() {
        return similar_order_line(&format_amount(settings, order.amount()), order);
    }
    // Names nobody and no amount as if it were paid.
    match order.payee_name() {
        "" => order_line(settings, order),
        // Translators: {payee} is a recipient, {order} says what kind of order
        // on them it is, its state and when it was made.
        name => gettext("{payee}: {order}").replace("{payee}", name).replace("{order}", &order_line(settings, order)),
    }
}

/// What the user does about an order whose outcome is unknown: a title and a
/// text.
pub fn unknown_texts(order: &PaymentOrder) -> (String, String) {
    match order.login_order() {
        Some(LoginOrder::TrustedPayee(_)) => {
            return (
                gettext("Check Your Bank's List"),
                gettext(
                    "Kontofux couldn't tell whether the bank has carried out this order. Fetch your bank's list of trusted recipients, then record what you found. Don't send the order again before.",
                ),
            );
        }
        Some(LoginOrder::Exemption(_)) => {
            return (
                gettext("Check Your Bank's List"),
                gettext(
                    "Kontofux couldn't tell whether the bank has carried out this order. Fetch your bank's list of exemption orders, then record what you found. Don't send the order again before.",
                ),
            );
        }
        None => {}
    }
    (
        gettext("Check Your Account"),
        gettext(
            "Kontofux couldn't tell whether the bank executed this order. Check your account, then record what you found. Don't send the order again before.",
        ),
    )
}

/// A state's label.
pub fn state_label(state: &PaymentOrderState) -> String {
    match state {
        PaymentOrderState::Draft => gettext("Draft"),
        PaymentOrderState::Validated => gettext("Checked"),
        PaymentOrderState::Sending => gettext("Sending"),
        PaymentOrderState::Accepted => gettext("Accepted by the bank"),
        PaymentOrderState::Rejected { .. } => gettext("Refused by the bank"),
        PaymentOrderState::NotSent { .. } => gettext("Not sent"),
        PaymentOrderState::Unknown => gettext("Outcome unknown"),
        PaymentOrderState::Cancelled => gettext("Cancelled"),
    }
}

/// Where an order stands, for its row: its state, unless it is an instant
/// transfer that failed after the bank had accepted it.
pub fn order_state_label(order: &PaymentOrder) -> String {
    match (order.state(), order.instant_status()) {
        (PaymentOrderState::Accepted, Some(InstantStatus::Failed)) => gettext("Instant transfer failed"),
        (state, _) => state_label(state),
    }
}

/// Why an order never reached the bank, as a sentence.
pub fn not_sent_text(reason: NotSentReason) -> String {
    match reason {
        NotSentReason::NotStarted => gettext("Kontofux could not hand it to the bank."),
        NotSentReason::Network => gettext("Your bank could not be reached."),
        NotSentReason::Security => gettext("The connection to your bank was not secure."),
        NotSentReason::BadCredentials => gettext("Your bank did not accept the PIN or login name."),
        NotSentReason::AccessBlocked => gettext("Your bank has blocked the online banking access."),
        NotSentReason::Refused => gettext("Your bank's rules for this account did not allow it."),
        NotSentReason::Cancelled => gettext("It was cancelled before it was sent."),
        NotSentReason::Stale => gettext("Your bank's parameters changed after you reviewed it."),
        NotSentReason::OrdersUnsettled => gettext("Orders whose outcome is unknown had to be checked first."),
        NotSentReason::Other => gettext("An error occurred before it was sent."),
    }
}

/// The warning for an order recorded as not executed whose booking showed
/// it was executed after all.
pub fn executed_despite_text(previous: &PaymentOrderState) -> String {
    // Translators: {state} is how the order was recorded, e.g. "Not sent".
    gettext(
        "Kontofux had recorded this order as “{state}”, but its booking arrived: your bank executed it. If you sent it again, check your account for a double payment.",
    )
    .replace("{state}", &state_label(previous))
}

/// "Bank order of (date): outcome unknown", for an order the bank keeps
/// that Kontofux doesn't know.
pub fn unrecognised_title(found: &UnrecognisedOrder) -> String {
    let status = match found.order.status {
        TrackedStatus::Accepted => gettext("accepted by the bank"),
        TrackedStatus::InDoubt(_) => gettext("outcome unknown"),
    };
    // Translators: {date} when the order was sent, {status} e.g. "outcome
    // unknown".
    gettext("Bank order of {date}: {status}")
        .replace("{date}", &format_timestamp(found.order.recorded_at))
        .replace("{status}", &status)
}

pub fn count_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// How many orders the history shows at first (besides those that need
/// attention), and how many more each "Show Older Orders" adds.
pub const PAGE_SIZE: usize = 50;

/// The orders of the history that are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    /// Their ids, newest first.
    pub ids: Vec<u64>,
    /// Older ones are left for "Show Older Orders".
    pub has_older: bool,
}

impl Listed {
    /// Of `history` (newest first: each order's id and whether it needs
    /// the user's attention), every order that needs attention and the
    /// `limit` newest others.
    pub fn of(history: impl IntoIterator<Item = (u64, bool)>, limit: usize) -> Self {
        let mut listed = Listed::default();
        let mut others = 0;
        for (id, needs_attention) in history {
            if !needs_attention {
                if others == limit {
                    listed.has_older = true;
                    continue;
                }
                others += 1;
            }
            listed.ids.push(id);
        }
        listed
    }

    /// Where the orders are that this list has and `shown` doesn't, as
    /// (position, id) in this list, so that inserting them in this order
    /// turns `shown` into it; `None` if that isn't possible (an order
    /// shown is gone from the list).
    pub fn added_to(&self, shown: &[u64]) -> Option<Vec<(usize, u64)>> {
        let mut shown = shown.iter().peekable();
        let added = self.ids.iter().copied().enumerate().filter(|(_, id)| shown.next_if_eq(&id).is_none()).collect();
        shown.next().is_none().then_some(added)
    }
}

/// Whether an order needs the user's attention: it is always listed, and
/// its row opens expanded.
pub fn needs_attention(order: &PaymentOrder) -> bool {
    *order.state() == PaymentOrderState::Unknown
        || order.executed_despite().is_some()
        || order.instant_status() == Some(InstantStatus::Failed)
}

/// What the bank asks for in a question about the order.
pub fn reference_rows(extras: &BankExtras) -> Vec<DetailTexts> {
    [
        // Translators: the bank's number of a transfer or a standing order
        // ("Auftragsidentifikation").
        plain_row_of(gettext("Bank’s Order ID"), extras.text(keys::ORDER_ID)),
        // Translators: the bank's reference of a transfer it took on
        // ("Verarbeitungsreferenz").
        plain_row_of(gettext("Processing Reference"), extras.text(keys::PROCESSING_REFERENCE)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use kontofux_core::{PaymentOrderKind, Timestamp};

    use super::*;

    #[test]
    fn every_state_has_a_label() {
        let states = [
            PaymentOrderState::Draft,
            PaymentOrderState::Validated,
            PaymentOrderState::Sending,
            PaymentOrderState::Accepted,
            PaymentOrderState::Rejected { reason: None },
            PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None },
            PaymentOrderState::Unknown,
            PaymentOrderState::Cancelled,
        ];
        let labels: Vec<String> = states.iter().map(state_label).collect();
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[..index].contains(label), "{label}");
        }
    }

    /// An instant transfer the bank accepted and that failed afterwards isn't
    /// "accepted": the payee has no money.
    #[test]
    fn a_failed_instant_transfer_says_so_in_its_row() {
        use kontofux_core::{AccountType, Currency, Money, PaymentOutcome};
        let statuses = [
            (Some(InstantStatus::Executed), "Accepted by the bank"),
            (Some(InstantStatus::Failed), "Instant transfer failed"),
            (None, "Accepted by the bank"),
        ];
        for (instant_status, label) in statuses {
            let mut database = Database::empty();
            let zero = Money::zero(Currency::EUR);
            let account = database.add_account("Bank", "Checking".into(), AccountType::Checking, zero);
            let now = Timestamp(1_794_830_400);
            let id = database.add_payment_order(order_of(PaymentOrderKind::InstantTransfer, account), now).unwrap();
            assert_eq!(order_state_label(database.payment_order(id).unwrap()), "Sending");
            let outcome = PaymentOutcome {
                state: PaymentOrderState::Accepted,
                payee_verification: None,
                payee_warning_accepted: false,
                instant_status,
                extras: BankExtras::default(),
            };
            database.record_payment_outcome(id, outcome, now).unwrap();
            assert_eq!(order_state_label(database.payment_order(id).unwrap()), label, "{instant_status:?}");
        }
    }

    /// An order that pays nothing has no amount, and the bank's list tells
    /// what became of it, not an account.
    #[test]
    fn an_order_on_a_trusted_recipient_says_what_it_is() {
        use kontofux_core::{offline_demo, TrustedPayeeList, TrustedPayeeOrder};
        let entries = offline_demo::trusted_payees();
        let list = TrustedPayeeList { entries: &entries, complete: true };
        let removal = |entry: usize| {
            let order = TrustedPayeeOrder::Remove(entries[entry].clone());
            PaymentOrder::for_trusted_payee(1, &order, Some(list), Timestamp(1_794_830_400)).unwrap()
        };
        let line = order_line(Settings::default(), &removal(0));
        assert!(line.starts_with("Trusted recipient removal · Checked · "), "{line}");
        assert_eq!(Some(order_title(&removal(0))), entries[0].name);
        assert_eq!(order_title(&removal(1)), "Trusted recipient removal");
        let name = entries[0].name.as_deref().unwrap();
        let line = unsettled_line(Settings::default(), &removal(0));
        assert!(line.starts_with(&format!("{name}: Trusted recipient removal · Checked · ")), "{line}");
        assert_eq!(unsettled_line(Settings::default(), &removal(1)), order_line(Settings::default(), &removal(1)));
        assert!(unknown_texts(&removal(0)).1.contains("list of trusted recipients"));

        let transfer = order_of(PaymentOrderKind::Transfer, 1);
        let line = order_line(Settings::default(), &transfer);
        assert!(line.contains("123") && !line.contains("Transfer"), "{line}");
        let line = unsettled_line(Settings::default(), &transfer);
        assert!(line.contains("123") && line.contains(" to Erika Mustermann on "), "{line}");
        assert!(unknown_texts(&transfer).1.contains("Check your account"));
    }

    /// The amount of an exemption order isn't paid: the line doesn't look as
    /// if it were.
    #[test]
    fn an_exemption_order_says_what_it_is() {
        use kontofux_core::{offline_demo, ExemptionChange, ExemptionList};
        let entries = offline_demo::exemption_orders(kontofux_core::Date::new(2027, 1, 2).unwrap());
        let deletion = ExemptionChange::Delete { held: entries[0].held().unwrap(), partner_consent: false };
        let list = Some(ExemptionList { entries: &entries, complete: true });
        let order = PaymentOrder::for_exemption(1, &deletion, list, Timestamp(1_798_880_400)).unwrap();
        let line = order_line(Settings::default(), &order);
        assert!(line.starts_with("Exemption order deletion · Checked · "), "{line}");
        assert_eq!(order_title(&order), "Exemption order deletion");
        assert_eq!(unsettled_line(Settings::default(), &order), line, "no amount, as if it were paid");
        assert!(unknown_texts(&order).1.contains("list of exemption orders"));
    }

    /// An order of the history, of `kind` for `account_id`.
    fn order_of(kind: PaymentOrderKind, account_id: u64) -> PaymentOrder {
        use kontofux_core::{Currency, Date, Money, PaymentDraft, PaymentRules};
        let draft = PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, Currency::EUR),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules =
            PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: false, dated_transfers: false };
        let order = PaymentOrder::validate_draft(&draft, rules, || "REF1".into(), Timestamp(1_794_830_400)).unwrap();
        order.with_kind_for_tests(kind, account_id)
    }

    /// Also those no version sends yet, and one of a newer version.
    #[test]
    fn every_kind_without_a_payee_has_a_title() {
        let labels: Vec<String> = kontofux_core::test_support::unsent_order_kinds(1).iter().map(kind_label).collect();
        for (index, label) in labels.iter().enumerate() {
            assert!(!label.is_empty() && !labels[..index].contains(label), "{label}");
        }
        assert_eq!(labels.last().unwrap(), "Order of a newer Kontofux version");
    }

    #[test]
    fn an_order_for_a_login_names_its_bank() {
        use kontofux_core::{AccountType, BackendId, ConnectionKind, Currency, FinTsPinTan, Money};
        let mut database = Database::empty();
        let account =
            database.add_account("Bank", "Checking".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.invalid/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let bank = database.add_bank_connection("Demo Bank".into(), kind, BackendId::new("fake").unwrap(), None);
        let login_kind = || kontofux_core::test_support::unsent_order_kinds(bank).pop().unwrap();

        assert_eq!(
            sent_from(&database, &order_of(PaymentOrderKind::Transfer, account)),
            ("From Account".into(), "Checking".into())
        );
        assert_eq!(sent_from(&database, &order_of(login_kind(), 0)), ("Bank".into(), "Demo Bank".into()));
        database.remove_bank_connection(bank).unwrap();
        assert_eq!(sent_from(&database, &order_of(login_kind(), 0)), ("Bank".into(), String::new()));
        assert_eq!(order_title(&order_of(login_kind(), 0)), "Erika Mustermann", "whom it names");
    }

    #[test]
    fn every_reason_for_not_sending_has_its_own_text() {
        let reasons = [
            NotSentReason::NotStarted,
            NotSentReason::Network,
            NotSentReason::Security,
            NotSentReason::BadCredentials,
            NotSentReason::AccessBlocked,
            NotSentReason::Refused,
            NotSentReason::Cancelled,
            NotSentReason::Stale,
            NotSentReason::OrdersUnsettled,
            NotSentReason::Other,
        ];
        let texts: Vec<String> = reasons.into_iter().map(not_sent_text).collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!texts[..index].contains(text), "{text}");
        }
    }

    /// A history of the orders `newest` down to 1; those of `attention`
    /// need it.
    fn history(newest: u64, attention: &'static [u64]) -> impl Iterator<Item = (u64, bool)> {
        (1..=newest).rev().map(move |id| (id, attention.contains(&id)))
    }

    #[test]
    fn the_history_is_listed_up_to_the_limit() {
        assert_eq!(Listed::of(history(0, &[]), 3), Listed { ids: vec![], has_older: false });
        assert_eq!(Listed::of(history(2, &[]), 3), Listed { ids: vec![2, 1], has_older: false });
        assert_eq!(Listed::of(history(3, &[]), 3), Listed { ids: vec![3, 2, 1], has_older: false });
        assert_eq!(Listed::of(history(5, &[]), 3), Listed { ids: vec![5, 4, 3], has_older: true });
    }

    #[test]
    fn orders_needing_attention_are_always_listed() {
        // (orders, those needing attention, limit) -> listed, more left
        type Case = (u64, &'static [u64], usize, &'static [u64], bool);
        let cases: [Case; 5] = [
            (9, &[2], 3, &[9, 8, 7, 2], true),
            (9, &[1, 4, 8], 3, &[9, 8, 7, 6, 4, 1], true),
            // They don't count towards the page.
            (5, &[5, 4], 3, &[5, 4, 3, 2, 1], false),
            (4, &[1], 3, &[4, 3, 2, 1], false),
            (3, &[1, 2, 3], 0, &[3, 2, 1], false),
        ];
        for (newest, attention, limit, ids, has_older) in cases {
            let listed = Listed::of(history(newest, attention), limit);
            assert_eq!(listed, Listed { ids: ids.to_vec(), has_older }, "{newest} {attention:?} {limit}");
        }
    }

    #[test]
    fn an_older_page_goes_between_the_orders_shown() {
        let shown = Listed::of(history(9, &[2, 5]), 2);
        assert_eq!(shown.ids, [9, 8, 5, 2]);
        let next = Listed::of(history(9, &[2, 5]), 4);
        let added = next.added_to(&shown.ids).unwrap();
        assert_eq!(added, [(2, 7), (3, 6)]);

        let mut list = shown.ids;
        for (position, id) in added {
            list.insert(position, id);
        }

        assert_eq!(list, next.ids);
        assert_eq!(next.added_to(&list), Some(vec![]));
    }

    #[test]
    fn a_shown_order_that_is_gone_needs_a_new_list() {
        let next = Listed::of(history(9, &[]), 4);
        assert_eq!(next.added_to(&[9, 8, 2]), None, "no longer needs attention");
        assert_eq!(next.added_to(&[10, 9]), None, "removed");
        assert_eq!(next.added_to(&[8, 7]), Some(vec![(0, 9), (3, 6)]), "a new order");
    }

    #[test]
    fn only_orders_needing_attention_open_expanded() {
        use kontofux_core::{AccountType, Currency, Database, Date, Money, PaymentDraft, PaymentRules};

        let now = Timestamp(1_794_830_400);
        let mut database = Database::empty();
        let account_id =
            database.add_account("Bank", "Checking".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let draft = PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, Currency::EUR),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules =
            PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: false, dated_transfers: false };
        let order = PaymentOrder::validate_draft(&draft, rules, || "REF1".into(), now).unwrap();
        assert!(!needs_attention(&order), "{:?}", order.state());
        let id = database.add_payment_order(order, now).unwrap();
        assert!(!needs_attention(database.payment_order(id).unwrap()), "being sent");

        database.record_payment_in_doubt(id, now).unwrap();

        assert!(needs_attention(database.payment_order(id).unwrap()), "outcome unknown");
    }

    #[test]
    fn an_order_executed_after_all_names_how_it_was_recorded() {
        let text = executed_despite_text(&PaymentOrderState::Cancelled);
        assert!(text.contains("“Cancelled”") && text.contains("double payment"), "{text}");
    }
}
