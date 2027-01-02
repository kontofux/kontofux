/* exemption_orders.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The exemption orders of a login ("Exemption Orders", the GNOME app's
// `exemption_orders_view`): what an entry of the bank's list says and whether
// the user can change it, what the forms take, and every detail of an order on
// it for its review, the dialogs that authorise it, and Payment Orders.
//
// The bank's list isn't kept; only what it says about orders already sent is
// noted (`App::note_listed_exemption_orders`). All of it is tax data: nothing
// here prints it. No text names the legal limit, which changes with the law,
// and nothing concludes that the partner agrees: only the user's switch says
// so.

use kontofux_banking::{HeldListing, OrderKind, OrderSummary};
use kontofux_core::{
    Currency, Date, ExemptionChange, ExemptionDetails, ExemptionList, ExemptionPlace, ExemptionProblem,
    HeldExemptionOrder, ListedExemptionOrder, MaritalStatus, Money, NumberFormat, PaymentOrder, Settings, Timestamp,
};

use crate::amount_entry::parse_amount_text;
use crate::application::App;
use crate::change::Change;
use crate::dates::format_date;
use crate::held_orders::ListState;
use crate::i18n::gettext;
use crate::payment_form::{amount_problem_text, format_amount};

/// How an amount is shown: in the user's number format, with its currency.
pub type ShowAmount<'a> = &'a dyn Fn(Money) -> String;

/// What a marital status is called.
pub fn status_label(status: MaritalStatus) -> String {
    match status {
        // Translators: marital status.
        MaritalStatus::Single => gettext("Single"),
        // Translators: marital status; taxed together ("zusammenveranlagt"),
        // married or in a civil partnership.
        MaritalStatus::MarriedJointly => gettext("Married, taxed jointly"),
        // Translators: marital status; taxed each on their own
        // ("einzeln veranlagt"), married or in a civil partnership.
        MaritalStatus::MarriedSeparately => gettext("Married, taxed separately"),
        // Translators: marital status.
        MaritalStatus::Divorced => gettext("Divorced"),
        // Translators: marital status ("dauernd getrennt lebend").
        MaritalStatus::Separated => gettext("Permanently separated"),
        // Translators: marital status.
        MaritalStatus::Widowed => gettext("Widowed"),
    }
}

/// What an entry is listed as: its amount, or what else it is.
pub fn entry_title(entry: &ListedExemptionOrder, show: ShowAmount) -> String {
    match entry.amount {
        // Translators: a certificate of the tax office that all investment
        // income is paid untaxed ("Nichtveranlagungsbescheinigung").
        _ if entry.certificate => gettext("Non-assessment certificate"),
        // Translators: {amount} a year is exempted from tax.
        Some(amount) => gettext("{amount} a year").replace("{amount}", &show(amount)),
        None => gettext("Exemption order"),
    }
}

/// The period an order holds.
fn period_text(from: Date, to: Option<Date>) -> String {
    match to {
        // Translators: a period; both are dates.
        Some(to) => gettext("{from} to {to}").replace("{from}", &format_date(from)).replace("{to}", &format_date(to)),
        None => gettext("from {date}").replace("{date}", &format_date(from)),
    }
}

/// The line below an entry's title: what it says, and why it can't be changed
/// here, if that is so.
pub fn entry_line(entry: &ListedExemptionOrder, show: ShowAmount) -> String {
    let amount = |text: String, amount: Option<Money>| amount.map(|amount| text.replace("{amount}", &show(amount)));
    let elsewhere = entry.place == ExemptionPlace::OtherInstitution;
    let institution = entry.institution.clone().or_else(|| entry.bank_code.clone());
    let said = [
        Some(period_text(entry.valid_from, entry.valid_to)),
        entry.marital_status.map(status_label),
        // Translators: so much of an exemption order was used this year.
        amount(gettext("{amount} used"), entry.used),
        // Translators: so much of an exemption order is left this year.
        amount(gettext("{amount} left"), entry.remaining),
        institution.filter(|_| elsewhere),
        unchangeable_text(entry),
    ];
    said.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// Why no order can change or delete an entry; `None` if one can.
fn unchangeable_text(entry: &ListedExemptionOrder) -> Option<String> {
    if entry.certificate {
        return Some(gettext("Issued by the tax office"));
    }
    if entry.place == ExemptionPlace::Unclear {
        return Some(gettext("Your bank doesn't say at which institution it is, so it can't be changed here"));
    }
    if entry.has_unread_entry {
        // Translators: many banks list one exemption order several times.
        return Some(gettext(
            "Your bank lists it more than once, and Kontofux can't read every entry, so it can't be changed here",
        ));
    }
    entry.held().is_none().then(|| gettext("Your bank doesn't say enough about it to change it here"))
}

/// What an order on `entry` names, if one can: only the latest entry of an
/// order, since the bank changes and deletes all entries of it together.
pub fn orderable(entry: &ListedExemptionOrder, list: &[ListedExemptionOrder]) -> Option<HeldExemptionOrder> {
    entry.held().filter(|_| entry.is_latest_in(list))
}

/// A row of a form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormRow {
    Amount,
    MaritalStatus,
    PartnerConsent,
}

/// What is wrong with a form: each with its row, unless that one marks itself.
pub type Problems = Vec<(Option<FormRow>, String)>;

/// What the form of a new or changed order holds.
#[derive(Clone, PartialEq, Eq)]
pub struct ExemptionForm {
    pub amount: String,
    /// The days, or what is wrong with what was typed.
    pub valid_from: Result<Date, String>,
    pub valid_to: Result<Option<Date>, String>,
    pub marital_status: Option<MaritalStatus>,
    /// The user turned on the switch that the partner agrees.
    pub partner_consent: bool,
}

impl ExemptionForm {
    /// The new order the form describes, or what `changed` is to say.
    ///
    /// # Errors
    ///
    /// What is wrong, in the order of the rows.
    pub fn check(
        &self,
        changed: Option<&HeldExemptionOrder>,
        format: NumberFormat,
    ) -> Result<ExemptionDetails, Problems> {
        let mut problems = Problems::new();
        let amount = parse_amount_text(format, &self.amount, Currency::EUR);
        match amount {
            Err(error) => problems.push((Some(FormRow::Amount), amount_problem_text(error, format))),
            Ok(amount) if amount.is_negative() => {
                problems.push((Some(FormRow::Amount), gettext("The amount can't be negative.")));
            }
            Ok(_) => {}
        }
        problems.extend(self.valid_from.as_ref().err().map(|text| (None, text.clone())));
        problems.extend(self.valid_to.as_ref().err().map(|text| (None, text.clone())));
        let status = declared_status(self.marital_status, self.partner_consent, &mut problems);
        let (Ok(amount), Ok(valid_from), Ok(valid_to), Some((marital_status, partner_consent)), true) =
            (amount, &self.valid_from, &self.valid_to, status, problems.is_empty())
        else {
            return Err(problems);
        };
        let details =
            ExemptionDetails { amount, valid_from: *valid_from, valid_to: *valid_to, marital_status, partner_consent };
        let problem = match details.check(changed) {
            Ok(()) => return Ok(details),
            Err(ExemptionProblem::ValidTo) => gettext("The last day is before the first one."),
            Err(ExemptionProblem::Unchanged) => gettext("You haven't changed anything."),
            // Said above already; should the two ever differ, nothing is sent.
            Err(ExemptionProblem::Amount | ExemptionProblem::PartnerConsent) => gettext("The order is not valid."),
        };
        Err(vec![(None, problem)])
    }
}

// Tax data is in no log.
impl std::fmt::Debug for ExemptionForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExemptionForm").finish_non_exhaustive()
    }
}

/// The marital status and the partner's agreement as the user states them;
/// `None`, and what is missing in `problems`, if the order can't be given so.
/// The agreement only counts for a joint order: its switch isn't there for
/// another.
fn declared_status(
    status: Option<MaritalStatus>,
    partner_consent: bool,
    problems: &mut Problems,
) -> Option<(MaritalStatus, bool)> {
    let Some(status) = status else {
        problems.push((Some(FormRow::MaritalStatus), gettext("Choose the marital status the order is given for.")));
        return None;
    };
    if status.is_joint() && !partner_consent {
        let text = gettext("A joint exemption order needs your partner's consent. Turn on the switch if you have it.");
        problems.push((Some(FormRow::PartnerConsent), text));
        return None;
    }
    Some((status, status.is_joint()))
}

/// Whether the bank must be told more to delete `held` than it listed: the
/// marital status it doesn't say, or that the partner agrees.
pub fn deletion_needs_form(held: &HeldExemptionOrder) -> bool {
    held.marital_status.is_none_or(MaritalStatus::is_joint)
}

/// The deletion of `held`, for which the user states `status` where the bank
/// doesn't say it, and whether the partner agrees.
///
/// # Errors
///
/// What is missing.
pub fn deletion(
    held: HeldExemptionOrder,
    status: Option<MaritalStatus>,
    partner_consent: bool,
) -> Result<ExemptionChange, Problems> {
    let mut problems = Problems::new();
    let stated = declared_status(held.marital_status.or(status), partner_consent, &mut problems);
    let Some((status, partner_consent)) = stated else { return Err(problems) };
    let held = HeldExemptionOrder { marital_status: Some(status), ..held };
    Ok(ExemptionChange::Delete { held, partner_consent })
}

/// What kind of order it is.
pub fn kind_label(order: &ExemptionChange) -> String {
    match order {
        ExemptionChange::Create(_) => gettext("New exemption order"),
        ExemptionChange::Change { .. } => gettext("Exemption order change"),
        ExemptionChange::Delete { .. } => gettext("Exemption order deletion"),
    }
}

fn until_text(valid_to: Option<Date>) -> String {
    // Translators: how long an exemption order holds: without an end.
    valid_to.map_or_else(|| gettext("Until revoked"), format_date)
}

/// Every detail of an order (title, value): who holds it, if that is another
/// institution than the login's bank (the bank code `elsewhere`), what it
/// declares, what the bank listed before where it changes that, and how the bank
/// calls it.
pub fn detail_rows(order: &ExemptionChange, elsewhere: Option<&str>, show: ShowAmount) -> Vec<(String, String)> {
    let (valid_from, valid_to) = match (order.details(), order.held()) {
        (Some(details), _) => (details.valid_from, details.valid_to),
        (None, Some(held)) => (held.valid_from, held.valid_to),
        (None, None) => return Vec::new(),
    };
    let (status, partner_consent) = order.declared();
    // Translators: {bank_code} is a German bank code ("Bankleitzahl").
    let institution = |code| gettext("Another institution, bank code {bank_code}").replace("{bank_code}", code);
    let mut rows = vec![
        // Translators: the institution that holds an exemption order.
        (gettext("Held At"), elsewhere.map(institution)),
        // Translators: the amount of an exemption order, for each year.
        (gettext("Amount a Year"), Some(show(order.amount()))),
        (gettext("Valid From"), Some(format_date(valid_from))),
        (gettext("Valid Until"), Some(until_text(valid_to))),
        (gettext("Marital Status"), status.map(status_label)),
        // Translators: the partner's agreement to a joint exemption order.
        (gettext("Partner’s Consent"), partner_consent.then(|| gettext("Given"))),
    ];
    if let Some(held) = order.held() {
        let differs = |same: bool| order.details().is_some() && !same;
        let former_status = held.marital_status.filter(|former| differs(Some(*former) == status));
        rows.extend([
            // Translators: what an exemption order said before a change.
            (gettext("Amount Before"), differs(held.amount == order.amount()).then(|| show(held.amount))),
            (
                gettext("Valid From Before"),
                differs(held.valid_from == valid_from).then(|| format_date(held.valid_from)),
            ),
            (gettext("Valid Until Before"), differs(held.valid_to == valid_to).then(|| until_text(held.valid_to))),
            (gettext("Marital Status Before"), former_status.map(status_label)),
            (gettext("Submitted On"), held.submitted.map(format_date)),
            (gettext("Bank Code"), held.bank_code.clone().filter(|_| elsewhere.is_none())),
            (gettext("Bank’s Order ID"), Some(held.id.clone())),
        ]);
    }
    rows.into_iter().filter_map(|(title, value)| Some((title, value?))).collect()
}

/// The rows of the review (title, value) of `order`, as the prepared order
/// names it, and the price; `None` for any other order.
pub fn review_rows(settings: Settings, order: &PaymentOrder, summary: &OrderSummary) -> Option<Vec<(String, String)>> {
    let OrderKind::Exemption(change) = &summary.kind else { return None };
    let show = |amount| format_amount(settings, amount);
    let price = summary.price.map(|price| (gettext("Your Bank Charges"), show(price)));
    Some(detail_rows(change, order.exemption_elsewhere(), &show).into_iter().chain(price).collect())
}

/// What Payment Orders says about the order; nothing for any other order.
pub fn order_rows(settings: Settings, order: &PaymentOrder) -> Vec<(String, String)> {
    let show = |amount| format_amount(settings, amount);
    let rows = |change| detail_rows(&change, order.exemption_elsewhere(), &show);
    order.exemption_change().map(rows).unwrap_or_default()
}

/// The list an order is held to: the one shown, if it was fetched since the
/// last order.
pub fn current_list(shown: &ListState<ListedExemptionOrder>) -> Option<ExemptionList<'_>> {
    shown.is_current().then(|| ExemptionList { entries: shown.orders(), complete: shown.is_complete() })
}

impl App {
    /// Notes what the bank's list just fetched through the connection says
    /// about the orders on it whose outcome isn't known. Saves only if it says
    /// anything.
    pub fn note_listed_exemption_orders(&self, connection_id: u64, listing: &HeldListing<ListedExemptionOrder>) {
        let complete = !listing.cut_short && listing.left_out == 0;
        let list = ExemptionList { entries: &listing.orders, complete };
        let _ = self.try_mutate(Change::Hidden, |database| {
            database.confirm_exemption_orders(connection_id, list, Timestamp::now()).then_some(()).ok_or(())
        });
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{offline_demo, DecimalSeparator};

    use super::*;

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);

    fn show(amount: Money) -> String {
        format!("{} EUR", amount.to_plain_string())
    }

    fn day(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    /// This year's order, the same for last year, and one at a fund company
    /// without a marital status.
    fn entries() -> [ListedExemptionOrder; 3] {
        offline_demo::exemption_orders(day(2027, 1, 2)).try_into().unwrap()
    }

    fn held() -> HeldExemptionOrder {
        entries()[0].held().unwrap()
    }

    fn form() -> ExemptionForm {
        ExemptionForm {
            amount: "77,50 €".into(),
            valid_from: Ok(day(2027, 1, 1)),
            valid_to: Ok(None),
            marital_status: Some(MaritalStatus::Single),
            partner_consent: false,
        }
    }

    fn titles(rows: &[(String, String)]) -> Vec<&str> {
        rows.iter().map(|(title, _)| title.as_str()).collect()
    }

    fn rows_of(problems: Problems) -> Vec<Option<FormRow>> {
        assert!(problems.iter().all(|(_, text)| !text.is_empty()));
        problems.into_iter().map(|(row, _)| row).collect()
    }

    #[test]
    fn an_entry_says_what_the_bank_lists() {
        let [current, last_year, of_funds] = entries();
        assert_eq!(entry_title(&current, &show), "400.00 EUR a year");
        let from = format_date(day(2027, 1, 1));
        let line = entry_line(&current, &show);
        assert_eq!(line, format!("from {from} · Single · 123.45 EUR used · 276.55 EUR left"));
        let (first, last) = (format_date(day(2026, 1, 1)), format_date(day(2026, 12, 31)));
        assert!(entry_line(&last_year, &show).starts_with(&format!("{first} to {last} · Single · ")));
        assert_eq!(entry_line(&of_funds, &show), format!("from {from} · Demo Fonds"));
        let unnamed = ListedExemptionOrder { institution: None, ..of_funds };
        assert!(entry_line(&unnamed, &show).ends_with("· 87654321"));
    }

    /// What no order can be sent for has no buttons, and says why.
    #[test]
    fn only_what_the_bank_says_enough_about_can_be_ordered() {
        let [current, last_year, of_funds] = entries();
        let list = entries();
        assert_eq!(orderable(&current, &list), current.held());
        assert_eq!(orderable(&of_funds, &list), of_funds.held());
        assert_eq!(orderable(&last_year, &list), None, "goes with the current one");
        assert!([&current, &last_year, &of_funds].iter().all(|entry| unchangeable_text(entry).is_none()));

        let unclear = ListedExemptionOrder { place: ExemptionPlace::Unclear, ..current.clone() };
        let certificate = ListedExemptionOrder { certificate: true, amount: None, ..current.clone() };
        let without_id = ListedExemptionOrder { id: None, ..current.clone() };
        let with_unread = ListedExemptionOrder { has_unread_entry: true, ..current.clone() };
        let without_amount = ListedExemptionOrder { amount: None, ..current };
        for (entry, title, why) in [
            (unclear, "400.00 EUR a year", "at which institution"),
            (certificate, "Non-assessment certificate", "Issued by the tax office"),
            (without_id, "400.00 EUR a year", "doesn't say enough"),
            (with_unread, "400.00 EUR a year", "can't read every entry"),
            (without_amount, "Exemption order", "doesn't say enough"),
        ] {
            assert_eq!(orderable(&entry, std::slice::from_ref(&entry)), None);
            assert_eq!(entry_title(&entry, &show), title);
            assert!(entry_line(&entry, &show).contains(why), "{why}");
        }
    }

    #[test]
    fn the_form_takes_what_an_order_can_declare() {
        let details = form().check(None, COMMA).unwrap();
        assert_eq!(details.amount, Money::from_minor(7_750, Currency::EUR));
        assert_eq!((details.valid_from, details.valid_to), (day(2027, 1, 1), None));
        assert_eq!((details.marital_status, details.partner_consent), (MaritalStatus::Single, false));
        let nothing = ExemptionForm { amount: "0".into(), ..form() };
        assert!(nothing.check(None, COMMA).is_ok(), "zero is an amount, too");

        let wrong = ExemptionForm {
            amount: "x".into(),
            valid_from: Err("No first day.".into()),
            valid_to: Err("No last day.".into()),
            marital_status: None,
            partner_consent: false,
        };
        let problems = wrong.check(None, COMMA).unwrap_err();
        assert_eq!((problems[1].1.as_str(), problems[2].1.as_str()), ("No first day.", "No last day."));
        assert_eq!(rows_of(problems), [Some(FormRow::Amount), None, None, Some(FormRow::MaritalStatus)]);
        let negative = ExemptionForm { amount: "-1".into(), ..form() };
        assert_eq!(rows_of(negative.check(None, COMMA).unwrap_err()), [Some(FormRow::Amount)]);
        let backwards = ExemptionForm { valid_to: Ok(Some(day(2026, 12, 31))), ..form() };
        let problem = backwards.check(None, COMMA).unwrap_err();
        assert!(problem[0].1.contains("before the first"));
    }

    /// Only the user says that the partner agrees.
    #[test]
    fn a_joint_order_needs_the_switch_and_no_other_order_has_it() {
        let joint = ExemptionForm { marital_status: Some(MaritalStatus::MarriedJointly), ..form() };
        assert_eq!(rows_of(joint.check(None, COMMA).unwrap_err()), [Some(FormRow::PartnerConsent)]);
        let agreed = ExemptionForm { partner_consent: true, ..joint };
        assert!(agreed.check(None, COMMA).unwrap().partner_consent);
        for status in MaritalStatus::ALL.into_iter().filter(|status| !status.is_joint()) {
            let other = ExemptionForm { marital_status: Some(status), partner_consent: true, ..form() };
            assert!(!other.check(None, COMMA).unwrap().partner_consent, "{status:?}");
        }
    }

    #[test]
    fn a_change_must_change_something() {
        let held = held();
        let same = ExemptionForm { amount: "400".into(), ..form() };
        let problems = same.check(Some(&held), COMMA).unwrap_err();
        assert_eq!(problems[0].1, "You haven't changed anything.");
        assert!(form().check(Some(&held), COMMA).is_ok());
    }

    /// The bank's own status is never replaced by the user's.
    #[test]
    fn a_deletion_asks_only_for_what_the_bank_doesnt_say() {
        let (single, unsaid) = (held(), entries()[2].held().unwrap());
        assert!(!deletion_needs_form(&single) && deletion_needs_form(&unsaid));
        let order = deletion(single.clone(), Some(MaritalStatus::Widowed), true).unwrap();
        assert!(order == ExemptionChange::Delete { held: single.clone(), partner_consent: false });

        assert_eq!(rows_of(deletion(unsaid.clone(), None, true).unwrap_err()), [Some(FormRow::MaritalStatus)]);
        let order = deletion(unsaid.clone(), Some(MaritalStatus::Widowed), false).unwrap();
        assert_eq!(order.declared(), (Some(MaritalStatus::Widowed), false));
        assert!(order.is_valid());

        let joint = HeldExemptionOrder { marital_status: Some(MaritalStatus::MarriedJointly), ..single };
        assert!(deletion_needs_form(&joint));
        assert_eq!(rows_of(deletion(joint.clone(), None, false).unwrap_err()), [Some(FormRow::PartnerConsent)]);
        assert_eq!(deletion(joint, None, true).unwrap().declared(), (Some(MaritalStatus::MarriedJointly), true));
    }

    #[test]
    fn an_order_says_everything_it_names() {
        const OF_BANK: [&str; 3] = ["Submitted On", "Bank Code", "Bank’s Order ID"];
        const DECLARED: [&str; 4] = ["Amount a Year", "Valid From", "Valid Until", "Marital Status"];
        let joint = ExemptionForm {
            valid_from: Ok(day(2027, 2, 1)),
            valid_to: Ok(Some(day(2029, 12, 31))),
            marital_status: Some(MaritalStatus::MarriedJointly),
            partner_consent: true,
            ..form()
        };
        let joint = joint.check(None, COMMA).unwrap();
        let new = detail_rows(&ExemptionChange::Create(joint.clone()), None, &show);
        assert_eq!(titles(&new), [&DECLARED[..], &["Partner’s Consent"]].concat());
        assert_eq!(new[0].1, "77.50 EUR");
        assert_eq!(new[2].1, format_date(day(2029, 12, 31)));

        let change = ExemptionChange::Change { held: held(), details: joint };
        let rows = detail_rows(&change, None, &show);
        let before = ["Amount Before", "Valid From Before", "Valid Until Before", "Marital Status Before"];
        assert_eq!(titles(&rows), [&DECLARED[..], &["Partner’s Consent"], &before, &OF_BANK].concat());
        assert_eq!((rows[5].1.as_str(), rows[7].1.as_str()), ("400.00 EUR", "Until revoked"));
        let lowered = ExemptionChange::Change { held: held(), details: form().check(None, COMMA).unwrap() };
        let rows = detail_rows(&lowered, None, &show);
        assert_eq!(titles(&rows), [&DECLARED[..], &["Amount Before"], &OF_BANK].concat(), "only what it changes");

        let deletion = ExemptionChange::Delete { held: held(), partner_consent: false };
        let rows = detail_rows(&deletion, None, &show);
        assert_eq!(titles(&rows), [&DECLARED[..], &OF_BANK].concat());
        assert_eq!((rows[0].1.as_str(), rows[6].1.as_str()), ("400.00 EUR", "1"));
    }

    /// An order that isn't at the connection's bank says so first, in the review
    /// and in Payment Orders, with the bank code once.
    #[test]
    fn an_order_held_elsewhere_says_so() {
        let entries = entries();
        let list = Some(ExemptionList { entries: &entries, complete: true });
        let settings = Settings::default();
        let single = Some(MaritalStatus::Single);
        for (entry, elsewhere) in [(0, false), (2, true)] {
            let change = deletion(entries[entry].held().unwrap(), single, false).unwrap();
            let order = PaymentOrder::for_exemption(1, &change, list, Timestamp(1_798_880_400)).unwrap();
            let rows = review_rows(settings, &order, &summary_of(&change)).unwrap();
            assert_eq!(rows, order_rows(settings, &order));
            let said = rows[0] == ("Held At".into(), "Another institution, bank code 87654321".into());
            assert_eq!(said, elsewhere);
            assert_eq!(titles(&rows).contains(&"Bank Code"), !elsewhere);
        }
    }

    fn summary_of(change: &ExemptionChange) -> OrderSummary {
        OrderSummary {
            kind: OrderKind::Exemption(Box::new(change.clone())),
            account_iban: None,
            ordering_name: String::new(),
            payee_name: String::new(),
            payee_iban: String::new(),
            payee_bic: None,
            amount: change.amount(),
            purpose: String::new(),
            end_to_end_reference: None,
            price: None,
        }
    }

    /// Payment Orders has every detail the review had.
    #[test]
    fn a_stored_order_says_the_same_as_its_review() {
        let settings = Settings::default();
        let entries = entries();
        let change = ExemptionChange::Change { held: held(), details: form().check(None, COMMA).unwrap() };
        let list = Some(ExemptionList { entries: &entries, complete: true });
        let order = PaymentOrder::for_exemption(1, &change, list, Timestamp(1_798_880_400)).unwrap();
        let mut summary = summary_of(&change);
        assert_eq!(review_rows(settings, &order, &summary), Some(order_rows(settings, &order)));
        summary.price = Some(Money::from_minor(1, Currency::EUR));
        assert_eq!(review_rows(settings, &order, &summary).unwrap().last().unwrap().0, "Your Bank Charges");
        assert_eq!(kind_label(&change), crate::payment_orders_view::kind_label(order.kind()));
    }

    #[test]
    fn an_order_is_held_only_to_a_list_fetched_since_the_last_one() {
        assert!(current_list(&ListState::default()).is_none());
        for cut_short in [false, true] {
            let listing = HeldListing { orders: entries().to_vec(), cut_short, left_out: 0 };
            let mut state = ListState::fetched(listing, Timestamp(1_798_880_400));
            let list = current_list(&state).unwrap();
            assert_eq!((list.entries.len(), list.complete), (3, !cut_short));
            state.order_sent();
            assert!(current_list(&state).is_none() && !state.orders().is_empty(), "shown, but old");
        }
    }

    #[test]
    fn nothing_of_a_form_is_printed() {
        let text = format!("{:?}", form());
        assert!(!text.contains("77") && !text.contains("Single"), "{text}");
    }
}
