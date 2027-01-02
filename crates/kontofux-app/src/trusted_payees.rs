/* trusted_payees.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The recipients a login trusts ("Trusted Recipients", the GNOME app's
// `trusted_payees_view`): the bank may carry out transfers to them without
// asking for a TAN. What an entry of the bank's list says about itself, what
// the form takes, and every detail of an order on the list for its review, the
// dialogs that authorise it, and Payment Orders.
//
// The bank's list isn't kept: whoever may be paid without a TAN is the bank's
// to say, each time. Only what it says about orders already sent is noted
// (`App::note_listed_trusted_payees`).

use kontofux_banking::{HeldListing, OrderKind, OrderSummary};
use kontofux_core::sepa;
use kontofux_core::{
    PaymentOrder, PaymentProblem, Settings, Timestamp, TrustedPayee, TrustedPayeeDetails, TrustedPayeeList,
    TrustedPayeeOrder, TrustedPayeeParts, TrustedPayeeProblem, TrustedPayeeRefusal, MAX_ENTRY_NAME_LEN,
};

use crate::application::App;
use crate::change::Change;
use crate::held_orders::ListState;
use crate::i18n::{gettext, ngettext};
use crate::payment_form::{format_amount, problem_text};

/// What an entry is listed as: the user's name for it, or what else it says.
pub fn entry_title(entry: &TrustedPayee) -> String {
    let named = [&entry.entry_name, &entry.name, &entry.iban].into_iter().flatten().next();
    // Translators: a trusted recipient the bank names only by its own {id}.
    named.cloned().unwrap_or_else(|| gettext("Entry {id}").replace("{id}", &entry.id))
}

/// The line below an entry's title: the recipient and the IBAN, as far as the
/// bank says them and the title doesn't.
pub fn entry_line(entry: &TrustedPayee) -> String {
    let title = entry_title(entry);
    let said: Vec<&str> =
        [&entry.name, &entry.iban].into_iter().flatten().map(String::as_str).filter(|text| *text != title).collect();
    if said.is_empty() && entry.iban.is_none() {
        return gettext("Your bank doesn't say whom this entry is about.");
    }
    said.join(" · ")
}

/// Whether the form can change the entry: the bank lets `changeable` of it be
/// changed, and it says the rest, which stays.
pub fn can_change(entry: &TrustedPayee, changeable: Option<TrustedPayeeParts>) -> bool {
    changeable.is_some_and(|parts| {
        !parts.is_empty()
            && (parts.entry_name || entry.entry_name.is_some())
            && (parts.name || entry.name.is_some())
            && (parts.account || entry.iban.is_some())
    })
}

/// Why some rows of the form can't be edited; `None` if all can.
pub fn restriction_text(changeable: TrustedPayeeParts) -> Option<String> {
    let all = TrustedPayeeParts { entry_name: true, name: true, account: true };
    (changeable != all).then(|| {
        gettext("Your bank doesn't let you change everything about an entry. For anything else, remove it and add a new one.")
    })
}

/// A row of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormRow {
    EntryName,
    Name,
    Iban,
    Bic,
}

/// What the form holds.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TrustedPayeeForm {
    pub entry_name: String,
    pub name: String,
    pub iban: String,
    pub bic: String,
}

impl TrustedPayeeForm {
    /// The form to change `entry` with.
    pub fn of(entry: &TrustedPayee) -> Self {
        let text = |text: &Option<String>| text.clone().unwrap_or_default();
        Self {
            entry_name: text(&entry.entry_name),
            name: text(&entry.name),
            iban: text(&entry.iban),
            bic: text(&entry.bic),
        }
    }

    /// The new entry the form describes, or what `changed` is to say, of which
    /// the bank lets `changeable` be changed. What the entry says already stays
    /// exactly as it is, also a BIC left out.
    ///
    /// # Errors
    ///
    /// What is wrong, in the order of the rows, each with its row if it has
    /// one.
    pub fn check(
        &self,
        changed: Option<(&TrustedPayee, TrustedPayeeParts)>,
    ) -> Result<TrustedPayeeDetails, Vec<(Option<FormRow>, String)>> {
        let entry = changed.map(|(entry, _)| entry);
        let listed = |text: &str, of: fn(&TrustedPayee) -> &Option<String>| {
            entry.and_then(|entry| of(entry).clone()).filter(|listed| listed == text)
        };
        let mut problems = Vec::new();
        let entry_name = self.entry_name.trim().to_owned();
        if let Some(problem) = entry_name_problem(&entry_name) {
            problems.push((Some(FormRow::EntryName), problem));
        }
        let name = listed(self.name.trim(), |entry| &entry.name).map_or_else(|| sepa::validate_name(&self.name), Ok);
        if let Err(error) = &name {
            problems.push((Some(FormRow::Name), problem_text(PaymentProblem::PayeeName(*error))));
        }
        let normalized = sepa::normalize_iban(&self.iban);
        let same_iban = listed(&normalized, |entry| &entry.iban);
        let keeps_account = same_iban.is_some();
        let iban = same_iban.map_or_else(|| sepa::validate_iban(&self.iban), Ok);
        if let Err(error) = &iban {
            problems.push((Some(FormRow::Iban), problem_text(PaymentProblem::PayeeIban(*error))));
        }
        let bic = match self.bic.trim() {
            "" if keeps_account => Ok(entry.and_then(|entry| entry.bic.clone())),
            "" => Ok(None),
            bic => listed(bic, |entry| &entry.bic).map_or_else(|| sepa::validate_bic(bic), Ok).map(Some),
        };
        if let Err(error) = &bic {
            problems.push((Some(FormRow::Bic), problem_text(PaymentProblem::PayeeBic(*error))));
        }
        let (Ok(name), Ok(iban), Ok(bic), true) = (name, iban, bic, problems.is_empty()) else { return Err(problems) };
        let details = TrustedPayeeDetails { entry_name, name, iban, bic };
        if let Some((entry, changeable)) = changed {
            if !changeable.allow(entry.changed_to(&details)) {
                return Err(vec![(None, gettext("Your bank doesn't let you change this part of the entry."))]);
            }
        }
        match details.check(entry) {
            Ok(()) => Ok(details),
            Err(TrustedPayeeProblem::Unchanged) => Err(vec![(None, gettext("You haven't changed anything."))]),
            // Said above already; should the two ever differ, nothing is sent.
            Err(_) => Err(vec![(None, gettext("The order is not valid."))]),
        }
    }
}

// Whom the user trusts is in no log.
impl std::fmt::Debug for TrustedPayeeForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrustedPayeeForm").finish_non_exhaustive()
    }
}

fn entry_name_problem(entry_name: &str) -> Option<String> {
    if entry_name.is_empty() {
        return Some(gettext("Enter a name for the entry."));
    }
    if entry_name.chars().count() > MAX_ENTRY_NAME_LEN {
        let max = MAX_ENTRY_NAME_LEN as u32;
        let text = ngettext(
            "The name of the entry may have at most {max} character.",
            "The name of the entry may have at most {max} characters.",
            max,
        );
        return Some(text.replace("{max}", &max.to_string()));
    }
    entry_name.contains(char::is_control).then(|| gettext("The name of the entry contains an invisible character."))
}

/// What kind of order it is.
pub fn kind_label(order: &TrustedPayeeOrder) -> String {
    match order {
        TrustedPayeeOrder::Add(_) => gettext("New trusted recipient"),
        TrustedPayeeOrder::Change { .. } => gettext("Trusted recipient change"),
        TrustedPayeeOrder::Remove(_) => gettext("Trusted recipient removal"),
    }
}

/// What an order makes an entry say, or what the removed one says: entry name,
/// name, IBAN and BIC, empty where the bank doesn't say it.
fn named(order: &TrustedPayeeOrder) -> [String; 4] {
    let some = |text: &Option<String>| text.clone().unwrap_or_default();
    match order {
        TrustedPayeeOrder::Add(details) | TrustedPayeeOrder::Change { details, .. } => {
            [details.entry_name.clone(), details.name.clone(), details.iban.clone(), some(&details.bic)]
        }
        TrustedPayeeOrder::Remove(entry) => {
            [some(&entry.entry_name), some(&entry.name), some(&entry.iban), some(&entry.bic)]
        }
    }
}

/// What a changed entry said before where the order changes it, and the bank's
/// id of an entry it says too little about.
fn former_rows(order: &TrustedPayeeOrder) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let TrustedPayeeOrder::Change { entry, details } = order {
        let changed = entry.changed_to(details);
        rows = vec![
            // Translators: what a trusted recipient's entry was called before a
            // change.
            (gettext("Name of the Entry Before"), entry.entry_name.clone().filter(|_| changed.entry_name)),
            (gettext("Recipient Before"), entry.name.clone().filter(|_| changed.name)),
            (gettext("IBAN Before"), entry.iban.clone().filter(|iban| *iban != details.iban)),
            (gettext("BIC Before"), entry.bic.clone().filter(|_| changed.account && entry.bic != details.bic)),
        ];
    }
    if let Some(entry) = order.entry().filter(|entry| entry.name.is_none() || entry.iban.is_none()) {
        // Translators: the bank's own number of a trusted recipient's entry.
        rows.push((gettext("Bank’s Entry ID"), Some(entry.id.clone())));
    }
    rows.into_iter().filter_map(|(title, value)| Some((title, value?))).collect()
}

/// Every detail of an order (title, value), without what the bank doesn't say.
pub fn detail_rows(order: &TrustedPayeeOrder) -> Vec<(String, String)> {
    let [entry_name, name, iban, bic] = named(order);
    let rows = [
        // Translators: the user's own name for an entry of the recipients a
        // login trusts.
        (gettext("Name of the Entry"), entry_name),
        (gettext("Recipient"), name),
        (gettext("IBAN"), iban),
        (gettext("BIC"), bic),
    ];
    rows.into_iter().chain(former_rows(order)).filter(|(_, value)| !value.is_empty()).collect()
}

/// The rows of an order's review (title, value), as the prepared order names
/// it, and the price; `None` for any other order.
pub fn review_rows(settings: Settings, summary: &OrderSummary) -> Option<Vec<(String, String)>> {
    let OrderKind::TrustedPayee(order) = &summary.kind else { return None };
    let price = summary.price.map(|price| (gettext("Your Bank Charges"), format_amount(settings, price)));
    Some(detail_rows(order).into_iter().chain(price).collect())
}

/// What Payment Orders says about the entry, besides the recipient and the
/// IBAN, which every order has; nothing for any other order.
pub fn order_rows(order: &PaymentOrder) -> Vec<(String, String)> {
    let Some(order) = order.trusted_payee_order() else { return Vec::new() };
    let [entry_name, _, _, bic] = named(&order);
    let rows = [(gettext("Name of the Entry"), entry_name), (gettext("BIC"), bic)];
    rows.into_iter().filter(|(_, value)| !value.is_empty()).chain(former_rows(&order)).collect()
}

/// The list an order is held to: the one shown, if it was fetched since the
/// last order.
pub fn current_list(shown: &ListState<TrustedPayee>) -> Option<TrustedPayeeList<'_>> {
    shown.is_current().then(|| TrustedPayeeList { entries: shown.orders(), complete: shown.is_complete() })
}

/// Why an order can't be given by the list shown, as a sentence.
pub fn refusal_text(refusal: TrustedPayeeRefusal) -> String {
    match refusal {
        TrustedPayeeRefusal::AlreadyListed => gettext("Your bank's list has the same entry already."),
        TrustedPayeeRefusal::NotListed => {
            gettext("Your bank's list may have changed, or has this entry twice. Fetch it again.")
        }
        TrustedPayeeRefusal::NoList => {
            gettext("Fetch your bank's list first: Kontofux compares your order with what the list has now.")
        }
        TrustedPayeeRefusal::Invalid => gettext("The order is not valid."),
    }
}

/// That nobody knows what became of an order on the list shown.
pub fn open_order_text() -> String {
    gettext("It isn't known whether your bank has carried out an order of yours on this list. See Payment Orders.")
}

impl App {
    /// Notes what the bank's list just fetched through the connection says
    /// about the orders on it whose outcome isn't known. Saves only if it says
    /// anything.
    pub fn note_listed_trusted_payees(&self, connection_id: u64, listing: &HeldListing<TrustedPayee>) {
        let complete = !listing.cut_short && listing.left_out == 0;
        let list = TrustedPayeeList { entries: &listing.orders, complete };
        let _ = self.try_mutate(Change::Hidden, |database| {
            database.confirm_trusted_payees(connection_id, list, Timestamp::now()).then_some(()).ok_or(())
        });
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::offline_demo::trusted_payees;

    use super::*;

    const ALL: TrustedPayeeParts = TrustedPayeeParts { entry_name: true, name: true, account: true };
    const NAMES: TrustedPayeeParts = TrustedPayeeParts { account: false, ..ALL };
    const OTHER_IBAN: &str = "DE89370400440532013000";

    fn entry() -> TrustedPayee {
        let [entry, _] = trusted_payees();
        TrustedPayee { bic: Some("BYLADEM1001".into()), ..entry }
    }

    fn bare() -> TrustedPayee {
        let [_, bare] = trusted_payees();
        bare
    }

    fn rows_of(found: Vec<(Option<FormRow>, String)>) -> Vec<Option<FormRow>> {
        assert!(found.iter().all(|(_, text)| !text.is_empty()));
        found.into_iter().map(|(row, _)| row).collect()
    }

    #[test]
    fn an_entry_is_named_by_what_the_bank_says() {
        let entry = entry();
        let (name, iban) = (entry.name.clone().unwrap(), entry.iban.clone().unwrap());
        assert_eq!(entry_title(&entry), "Miete");
        assert_eq!(entry_line(&entry), format!("{name} · {iban}"));
        let unnamed = TrustedPayee { entry_name: None, ..entry.clone() };
        assert_eq!((entry_title(&unnamed), entry_line(&unnamed)), (name, iban.clone()));
        let only_iban = TrustedPayee { name: None, ..unnamed };
        assert_eq!((entry_title(&only_iban), entry_line(&only_iban)), (iban, String::new()));
        assert_eq!(entry_title(&bare()), "Entry 2");
        assert!(entry_line(&bare()).contains("doesn't say"));
    }

    #[test]
    fn an_entry_can_be_changed_if_the_bank_says_what_stays() {
        assert!(can_change(&entry(), Some(NAMES)) && can_change(&bare(), Some(ALL)));
        assert!(!can_change(&entry(), None) && !can_change(&entry(), Some(TrustedPayeeParts::default())));
        assert!(!can_change(&bare(), Some(NAMES)), "without its IBAN");
        let account = TrustedPayeeParts { account: true, ..TrustedPayeeParts::default() };
        assert!(can_change(&entry(), Some(account)));
        for missing in [TrustedPayee { entry_name: None, ..entry() }, TrustedPayee { name: None, ..entry() }] {
            assert!(!can_change(&missing, Some(account)));
        }
        assert_eq!(restriction_text(ALL), None);
        assert!(restriction_text(NAMES).unwrap().contains("remove it and add a new one"));
    }

    #[test]
    fn the_form_takes_a_recipient_as_for_a_transfer() {
        let form = TrustedPayeeForm {
            entry_name: " Oma ".into(),
            name: " Erika Mustermann ".into(),
            iban: "de89 3704 0044 0532 0130 00".into(),
            bic: String::new(),
        };
        let details = form.check(None).unwrap();
        assert_eq!((details.entry_name.as_str(), details.name.as_str()), ("Oma", "Erika Mustermann"));
        assert_eq!((details.iban.as_str(), &details.bic), (OTHER_IBAN, &None));

        let empty = TrustedPayeeForm::default().check(None).unwrap_err();
        assert_eq!(rows_of(empty), [FormRow::EntryName, FormRow::Name, FormRow::Iban].map(Some));
        let wrong = TrustedPayeeForm { iban: "DE88370400440532013000".into(), bic: "X".into(), ..form.clone() };
        assert_eq!(rows_of(wrong.check(None).unwrap_err()), [FormRow::Iban, FormRow::Bic].map(Some));
        for entry_name in ["ä".repeat(71), "a\u{7}b".into()] {
            let wrong = TrustedPayeeForm { entry_name, ..form.clone() };
            assert_eq!(rows_of(wrong.check(None).unwrap_err()), [Some(FormRow::EntryName)]);
        }
    }

    /// What the user leaves alone is sent as the bank has it, and only what
    /// the bank lets change is changed.
    #[test]
    fn a_change_touches_only_what_the_user_changed() {
        let odd = TrustedPayee { name: Some("Max § Vermieter".into()), ..entry() };
        let form = TrustedPayeeForm::of(&odd);
        assert_eq!(rows_of(form.check(Some((&odd, ALL))).unwrap_err()), [None], "nothing changed");

        let renamed = TrustedPayeeForm { entry_name: "Wohnung".into(), ..form.clone() };
        let details = renamed.check(Some((&odd, NAMES))).unwrap();
        assert_eq!(details.entry_name, "Wohnung");
        assert_eq!((Some(&details.name), Some(&details.iban)), (odd.name.as_ref(), odd.iban.as_ref()));
        assert_eq!(details.bic, odd.bic);

        let without_bic = TrustedPayeeForm { bic: String::new(), ..renamed.clone() };
        assert_eq!(without_bic.check(Some((&odd, NAMES))).unwrap().bic, odd.bic, "the account's own");
        let moved = TrustedPayeeForm { iban: OTHER_IBAN.into(), ..without_bic };
        assert_eq!(moved.check(Some((&odd, ALL))).unwrap().bic, None, "not the old account's");
        assert_eq!(rows_of(moved.check(Some((&odd, NAMES))).unwrap_err()), [None]);
        let own_name = TrustedPayeeParts { name: false, ..NAMES };
        let other_name = TrustedPayeeForm { name: "Max".into(), ..renamed };
        assert_eq!(rows_of(other_name.check(Some((&odd, own_name))).unwrap_err()), [None]);
    }

    #[test]
    fn an_order_says_everything_it_names() {
        let titles = |rows: &[(String, String)]| rows.iter().map(|(title, _)| title.clone()).collect::<Vec<_>>();
        let removal = detail_rows(&TrustedPayeeOrder::Remove(entry()));
        assert_eq!(titles(&removal), ["Name of the Entry", "Recipient", "IBAN", "BIC"]);
        assert_eq!(removal[2].1, entry().iban.unwrap());
        let bare = detail_rows(&TrustedPayeeOrder::Remove(bare()));
        assert_eq!(bare, [("Bank’s Entry ID".to_owned(), "2".to_owned())]);

        let details = TrustedPayeeForm {
            iban: OTHER_IBAN.into(),
            name: "Erika Mustermann".into(),
            bic: String::new(),
            ..TrustedPayeeForm::of(&entry())
        };
        let details = details.check(Some((&entry(), ALL))).unwrap();
        let change = TrustedPayeeOrder::Change { entry: entry(), details: details.clone() };
        let rows = detail_rows(&change);
        assert_eq!(
            titles(&rows),
            ["Name of the Entry", "Recipient", "IBAN", "Recipient Before", "IBAN Before", "BIC Before"]
        );
        assert_eq!((&rows[2].1, &rows[4].1), (&details.iban, &entry().iban.unwrap()));

        let order = PaymentOrder::for_trusted_payee(
            1,
            &change,
            Some(TrustedPayeeList { entries: &[entry()], complete: true }),
            Timestamp(1_780_000_000),
        )
        .unwrap();
        let kept = order_rows(&order);
        assert_eq!(titles(&kept), ["Name of the Entry", "Recipient Before", "IBAN Before", "BIC Before"]);
        assert_eq!(kind_label(&change), crate::payment_orders_view::kind_label(order.kind()));
    }

    /// Only what changes has a value before.
    #[test]
    fn a_change_of_the_bic_alone_says_so() {
        let without = TrustedPayee { bic: None, ..entry() };
        for (from, bic, before) in
            [(without, "BYLADEM1001", None), (entry(), "COBADEFFXXX", Some("BYLADEM1001".to_owned()))]
        {
            let form = TrustedPayeeForm { bic: bic.into(), ..TrustedPayeeForm::of(&from) };
            let details = form.check(Some((&from, ALL))).unwrap();
            let change = TrustedPayeeOrder::Change { entry: from.clone(), details };
            let before = before.map(|bic| ("BIC Before".to_owned(), bic));
            assert_eq!(former_rows(&change), before.into_iter().collect::<Vec<_>>());
            let list = [from];
            let list = Some(TrustedPayeeList { entries: &list, complete: true });
            assert!(PaymentOrder::for_trusted_payee(1, &change, list, Timestamp(1_780_000_000)).is_ok());
        }
    }

    /// A list not fetched yet, or read before the last order, is none.
    #[test]
    fn an_order_is_held_only_to_a_list_fetched_since_the_last_one() {
        assert!(current_list(&ListState::default()).is_none());
        for cut_short in [false, true] {
            let listing = HeldListing { orders: vec![entry()], cut_short, left_out: 0 };
            let mut state = ListState::fetched(listing, Timestamp(1_780_000_000));
            let list = current_list(&state).unwrap();
            assert_eq!((list.entries, list.complete), (&[entry()][..], !cut_short));
            state.order_sent();
            assert!(current_list(&state).is_none() && !state.orders().is_empty(), "shown, but old");
        }
    }

    #[test]
    fn nothing_of_a_form_is_printed() {
        let text = format!("{:?}", TrustedPayeeForm::of(&entry()));
        assert!(!text.contains("Miete") && !text.contains("DE"), "{text}");
    }
}
