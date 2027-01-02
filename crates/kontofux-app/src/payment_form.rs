/* payment_form.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the transfer and standing order forms say and check (the GNOME
// app's `payment_form` holds their rows): the translated texts for what
// the SEPA checks (`kontofux_core::sepa`) find wrong, how a standing
// order's schedule reads and which execution days it offers, and
// `validate_input`, through which both forms turn what they hold into a
// validated order (`kontofux_core::PaymentOrder::validate_draft`) or say
// what is wrong; the IBAN of the account the money leaves from is
// refused.

use kontofux_core::sepa::{self, AmountError, DateError, IbanError, ScheduleError, TextError};
use kontofux_core::{
    generate_end_to_end_reference, Currency, Database, Date, Money, NumberFormat, ParseMoneyError, PaymentDraft,
    PaymentOrder, PaymentOrderKind, PaymentProblem, PaymentRules, Settings, StandingOrderPeriod, StandingOrderSchedule,
    Timestamp,
};

use crate::amount_entry::amount_error_message;
use crate::i18n::{gettext, ngettext};
use crate::recipient_picker;

/// A character for a message: quoted, or named if invisible.
fn character(c: char) -> String {
    match c {
        ' ' => gettext("a space"),
        c if c.is_control() || c.is_whitespace() => gettext("an invisible character"),
        // Translators: a character quoted in a message, e.g. “é”.
        c => gettext("“{c}”").replace("{c}", &c.to_string()),
    }
}

/// A text field of a payment form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextField {
    PayeeName,
    Purpose,
    Reference,
}

/// Whole sentences per field: languages inflect the field's name
/// differently in each sentence.
fn text_problem(error: TextError, field: TextField) -> String {
    match (error, field) {
        (TextError::Empty, TextField::PayeeName) => gettext("Enter the recipient's name."),
        (TextError::Empty, TextField::Purpose) => gettext("Enter a purpose."),
        (TextError::Empty, TextField::Reference) => gettext("Enter a reference or leave the field empty."),
        (TextError::TooLong { max }, field) => {
            let n = max as u32;
            match field {
                TextField::PayeeName => ngettext(
                    "The recipient's name may have at most {max} character.",
                    "The recipient's name may have at most {max} characters.",
                    n,
                ),
                TextField::Purpose => ngettext(
                    "The purpose may have at most {max} character.",
                    "The purpose may have at most {max} characters.",
                    n,
                ),
                TextField::Reference => ngettext(
                    "The reference may have at most {max} character.",
                    "The reference may have at most {max} characters.",
                    n,
                ),
            }
            .replace("{max}", &max.to_string())
        }
        (TextError::InvalidCharacter(c), field) => {
            let sentence = match field {
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::PayeeName => {
                    gettext("The recipient's name contains {char}, which SEPA payments don't allow.")
                }
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::Purpose => gettext("The purpose contains {char}, which SEPA payments don't allow."),
                // Translators: {char} is a quoted character or e.g. "a space".
                TextField::Reference => gettext("The reference contains {char}, which references don't allow."),
            };
            sentence.replace("{char}", &character(c))
        }
        (TextError::Reserved, _) => gettext("A reference must not start with “/”, contain “//”, or be “NOTPROVIDED”."),
    }
}

fn date_problem(error: DateError) -> String {
    match error {
        DateError::NotInFuture => gettext("The date must be tomorrow or later."),
        DateError::TooFarAhead => gettext("The date may be at most a year ahead."),
        DateError::EndsBeforeStart => gettext("The last execution must not be before the first."),
        DateError::EndTooFarAhead => gettext("The last execution may be at most 50 years ahead."),
        DateError::NotOnExecutionDay => gettext("The first execution must fall on the day of execution."),
        DateError::NotInSchedule => gettext("The last execution must be a day on which the standing order runs."),
    }
}

/// What is wrong with an IBAN, in the user's words.
pub fn iban_problem(error: IbanError) -> String {
    match error {
        IbanError::Empty => gettext("Enter the recipient's IBAN."),
        IbanError::InvalidCharacters => gettext("An IBAN consists of letters and digits only."),
        IbanError::NotSepaCountry => gettext("This IBAN is not from a country that takes part in SEPA."),
        IbanError::WrongLength { expected } => ngettext(
            "An IBAN from this country has {n} character.",
            "An IBAN from this country has {n} characters.",
            expected as u32,
        )
        .replace("{n}", &expected.to_string()),
        IbanError::Checksum => gettext("The IBAN's check digits don't match. Please check it for typos."),
    }
}

/// What is wrong, in the user's words.
pub fn problem_text(problem: PaymentProblem) -> String {
    match problem {
        PaymentProblem::PayeeName(error) => text_problem(error, TextField::PayeeName),
        PaymentProblem::PayeeIban(error) => iban_problem(error),
        PaymentProblem::PayeeBic(_) => gettext("The BIC is not valid. Leave it empty if you don't know it."),
        PaymentProblem::Amount(error) => match error {
            AmountError::NotPositive => gettext("Enter an amount greater than zero."),
            AmountError::NotEuro => gettext("SEPA payments are made in euro."),
            AmountError::TooLarge => gettext("The amount is too large for a SEPA payment."),
        },
        PaymentProblem::Purpose(error) => text_problem(error, TextField::Purpose),
        PaymentProblem::EndToEndReference(error) => text_problem(error, TextField::Reference),
        PaymentProblem::ExecutionDate(error) => date_problem(error),
        PaymentProblem::Schedule(error) => match error {
            ScheduleError::Cycle => gettext("Choose a valid interval."),
            ScheduleError::ExecutionDay => gettext("Choose a valid day of execution."),
            ScheduleError::MissingFirstExecution => gettext("Choose the date of the first execution."),
            ScheduleError::FirstExecution(error) | ScheduleError::LastExecution(error) => date_problem(error),
        },
        PaymentProblem::InstantUnavailable => gettext("Your bank connection doesn't offer instant transfers."),
        PaymentProblem::DatedUnavailable => gettext("Your bank connection doesn't offer scheduled transfers."),
        PaymentProblem::DateNotAllowed => gettext("Instant transfers and standing orders have no execution date."),
        PaymentProblem::DateRequired => gettext("Choose the date of the transfer."),
        PaymentProblem::NotEntered => gettext("This order can't be entered here."),
    }
}

/// The name of a weekday, 1 = Monday.
pub(crate) fn weekday_name(day: u8) -> String {
    match day {
        1 => gettext("Monday"),
        2 => gettext("Tuesday"),
        3 => gettext("Wednesday"),
        4 => gettext("Thursday"),
        5 => gettext("Friday"),
        6 => gettext("Saturday"),
        _ => gettext("Sunday"),
    }
}

/// The day of the month a monthly standing order runs on, in words.
fn month_day_name(day: u8) -> String {
    match day {
        sepa::LAST_DAY_OF_MONTH => gettext("the last day"),
        sepa::SECOND_TO_LAST_DAY_OF_MONTH => gettext("the second-to-last day"),
        sepa::THIRD_TO_LAST_DAY_OF_MONTH => gettext("the third-to-last day"),
        // Translators: a day of the month, e.g. "day 15".
        day => gettext("day {day}").replace("{day}", &day.to_string()),
    }
}

/// When a standing order runs, e.g. "Every month on day 1".
pub fn schedule_text(schedule: &StandingOrderSchedule) -> String {
    let cycle = u32::from(schedule.cycle);
    match schedule.period {
        StandingOrderPeriod::Monthly => {
            // Translators: {day} is e.g. "day 15" or "the last day".
            ngettext("Every month on {day}", "Every {n} months on {day}", cycle)
                .replace("{n}", &cycle.to_string())
                .replace("{day}", &month_day_name(schedule.execution_day))
        }
        StandingOrderPeriod::Weekly => {
            // Translators: {day} is a weekday.
            ngettext("Every week on {day}", "Every {n} weeks on {day}", cycle)
                .replace("{n}", &cycle.to_string())
                .replace("{day}", &weekday_name(schedule.execution_day))
        }
    }
}

/// An amount with its currency, in the user's number format.
pub fn format_amount(settings: Settings, amount: Money) -> String {
    format!("{} {}", settings.format_money(amount), crate::i18n::currency_symbol(amount.currency().as_str()))
}

/// What a payment form's input is wrong in: the texts to show (one per
/// line), the problems for marking rows, whether the amount couldn't be
/// read at all, whether the payee is the account sending, and whether the
/// reference is another order's.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FormProblems {
    pub texts: Vec<String>,
    pub problems: Vec<PaymentProblem>,
    pub amount_unparsable: bool,
    pub payee_is_sender: bool,
    pub reference_taken: bool,
}

/// Why an amount didn't parse, with an example in the user's format.
pub(crate) fn amount_problem_text(error: ParseMoneyError, format: NumberFormat) -> String {
    let not_a_number = gettext("Enter the amount as a number, for example {example}.");
    amount_error_message(error, &not_a_number, format, Currency::EUR)
}

/// Turns what a payment form holds into a validated order of `kind` from
/// `account_id`, executed on `execution_date` (`None`: as soon as
/// possible), or says what is wrong. The transfer and standing order forms
/// both go through here.
pub fn validate_input(
    input: PayeeInput,
    kind: PaymentOrderKind,
    account_id: u64,
    execution_date: Option<Date>,
    rules: PaymentRules,
    format: NumberFormat,
    now: Timestamp,
) -> Result<PaymentOrder, FormProblems> {
    let amount_problem = input.amount.err().map(|error| amount_problem_text(error, format));
    let payee_is_sender = recipient_picker::is_sender_iban(&input.sender_ibans, &input.iban);
    let draft = PaymentDraft {
        account_id,
        kind,
        payee_name: input.name,
        payee_iban: input.iban,
        payee_bic: input.bic,
        amount: input.amount.unwrap_or(Money::zero(Currency::EUR)),
        purpose: input.purpose,
        end_to_end_reference: input.reference,
        requested_execution_date: execution_date,
    };
    match PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, now) {
        Ok(order) if amount_problem.is_none() && !payee_is_sender => Ok(order),
        result => {
            let problems = result.err().unwrap_or_default();
            let mut texts: Vec<String> = problems.iter().map(|p| problem_text(*p)).collect();
            let amount_unparsable = amount_problem.is_some();
            if let Some(amount_problem) = amount_problem {
                // "Not positive" says less than "not a number".
                let not_positive = problem_text(PaymentProblem::Amount(AmountError::NotPositive));
                texts.retain(|text| *text != not_positive);
                texts.insert(0, amount_problem);
            }
            if payee_is_sender {
                texts.push(recipient_picker::same_account_text());
            }
            Err(FormProblems { texts, problems, amount_unparsable, payee_is_sender, reference_taken: false })
        }
    }
}

/// `order` as entered in a form, unless its end-to-end reference is one
/// Kontofux generated for another order: it couldn't be stored, which the
/// user would only learn after the review.
pub fn check_reference(database: &Database, order: PaymentOrder) -> Result<PaymentOrder, FormProblems> {
    if !database.is_reference_taken(&order) {
        return Ok(order);
    }
    // Translators: {reference} is a payment's end-to-end reference.
    let taken = gettext("The reference “{reference}” belongs to another order in Payment Orders.")
        .replace("{reference}", order.end_to_end_reference());
    let is_new = match order.kind() {
        PaymentOrderKind::Transfer
        | PaymentOrderKind::InstantTransfer
        | PaymentOrderKind::StandingOrder(_)
        | PaymentOrderKind::InternalTransfer => true,
        PaymentOrderKind::StandingOrderChange { .. }
        | PaymentOrderKind::StandingOrderSuspension { .. }
        | PaymentOrderKind::StandingOrderDeletion { .. }
        | PaymentOrderKind::ScheduledTransferChange { .. }
        | PaymentOrderKind::ScheduledTransferDeletion { .. }
        | PaymentOrderKind::CollectiveTransfer { .. }
        | PaymentOrderKind::DirectDebitReturn(_)
        | PaymentOrderKind::Other(_) => false,
    };
    // The reference of an order the bank holds can't be edited.
    let text = if is_new {
        format!("{taken} {}", gettext("Enter another one, or leave the field empty and Kontofux makes one."))
    } else {
        taken
    };
    Err(FormProblems { texts: vec![text], reference_taken: true, ..FormProblems::default() })
}

/// What the payee rows hold.
pub struct PayeeInput {
    pub name: String,
    pub iban: String,
    pub bic: Option<String>,
    /// Why the amount isn't a valid amount, if it isn't.
    pub amount: Result<Money, ParseMoneyError>,
    pub purpose: String,
    pub reference: Option<String>,
    /// The sending account's IBANs (normalised), which the payee's must
    /// not be.
    pub sender_ibans: Vec<String>,
}

/// A warning for an execution date on which SEPA payments aren't settled
/// (a weekend or a TARGET closing day): the bank then carries the order
/// out on another day. Only a hint: banks accept such dates.
pub fn business_day_hint(date: Option<Date>) -> Option<String> {
    date.filter(|date| !date.is_sepa_business_day()).map(|_| {
        gettext("This is a weekend or bank holiday: your bank may carry the order out on the next business day.")
    })
}

/// The execution days offered for `period`: (FinTS value, label).
fn execution_days(period: StandingOrderPeriod) -> Vec<(u8, String)> {
    match period {
        StandingOrderPeriod::Weekly => (1..=7).map(|day| (day, weekday_name(day))).collect(),
        StandingOrderPeriod::Monthly => (1..=30)
            .map(|day| (day, day.to_string()))
            .chain([
                (sepa::THIRD_TO_LAST_DAY_OF_MONTH, gettext("Third-to-Last Day of the Month")),
                (sepa::SECOND_TO_LAST_DAY_OF_MONTH, gettext("Second-to-Last Day of the Month")),
                (sepa::LAST_DAY_OF_MONTH, gettext("Last Day of the Month")),
            ])
            .collect(),
    }
}

/// The execution days to offer for `period`, with `existing` (the day the
/// bank has for the order being changed) added if the standard choices
/// lack it — so the form never shows another day than the bank's.
pub fn day_options(period: StandingOrderPeriod, existing: Option<u8>) -> Vec<(u8, String)> {
    let mut days = execution_days(period);
    if let Some(day) = existing.filter(|day| !days.iter().any(|(value, _)| value == day)) {
        let label = match period {
            StandingOrderPeriod::Weekly => weekday_name(day),
            StandingOrderPeriod::Monthly if day <= 31 => day.to_string(),
            StandingOrderPeriod::Monthly => month_day_name(day),
        };
        days.push((day, label));
    }
    days
}

/// The largest interval the interval row offers for `period`: the usual
/// limit, or the bank's interval of the order being changed if larger.
pub fn cycle_limit(period: StandingOrderPeriod, existing: Option<u8>) -> u8 {
    let usual = match period {
        StandingOrderPeriod::Monthly => 12,
        StandingOrderPeriod::Weekly => 52,
    };
    existing.map_or(usual, |cycle| cycle.max(usual))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_problem_has_a_message() {
        let problems = [
            PaymentProblem::PayeeName(TextError::Empty),
            PaymentProblem::PayeeName(TextError::TooLong { max: 70 }),
            PaymentProblem::PayeeName(TextError::InvalidCharacter('é')),
            PaymentProblem::PayeeIban(IbanError::Checksum),
            PaymentProblem::PayeeIban(IbanError::WrongLength { expected: 22 }),
            PaymentProblem::PayeeIban(IbanError::NotSepaCountry),
            PaymentProblem::Amount(AmountError::NotPositive),
            PaymentProblem::Purpose(TextError::Empty),
            PaymentProblem::EndToEndReference(TextError::Reserved),
            PaymentProblem::ExecutionDate(DateError::NotInFuture),
            PaymentProblem::Schedule(ScheduleError::MissingFirstExecution),
            PaymentProblem::InstantUnavailable,
            PaymentProblem::DatedUnavailable,
            PaymentProblem::DateNotAllowed,
        ];
        let texts: Vec<String> = problems.iter().map(|p| problem_text(*p)).collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!text.is_empty());
            assert!(!texts[..index].contains(text), "{text}");
        }
        assert_eq!(problem_text(problems[1]), "The recipient's name may have at most 70 characters.");
        assert_eq!(problem_text(problems[2]), "The recipient's name contains “é”, which SEPA payments don't allow.");
        assert_eq!(problem_text(problems[4]), "An IBAN from this country has 22 characters.");
    }

    #[test]
    fn invisible_characters_are_named() {
        assert_eq!(character(' '), "a space");
        assert_eq!(character('\t'), "an invisible character");
        assert_eq!(character('@'), "“@”");
    }

    fn schedule(period: StandingOrderPeriod, cycle: u8, day: u8) -> StandingOrderSchedule {
        StandingOrderSchedule { period, cycle, execution_day: day, first_execution: None, last_execution: None }
    }

    #[test]
    fn schedules_read_naturally() {
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Monthly, 1, 15)), "Every month on day 15");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Monthly, 3, 99)), "Every 3 months on the last day");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Weekly, 1, 5)), "Every week on Friday");
        assert_eq!(schedule_text(&schedule(StandingOrderPeriod::Weekly, 2, 1)), "Every 2 weeks on Monday");
    }

    #[test]
    fn execution_dates_off_business_days_get_a_hint() {
        let day = |y, m, d| Date::new(y, m, d);
        // A Saturday, Good Friday 2026 and Christmas.
        for date in [day(2026, 5, 9), day(2026, 4, 3), day(2026, 12, 25)] {
            assert!(business_day_hint(date).is_some_and(|hint| hint.contains("next business day")), "{date:?}");
        }
        assert_eq!(business_day_hint(day(2026, 5, 8)), None);
        assert_eq!(business_day_hint(None), None);
    }

    #[test]
    fn execution_days_follow_fints() {
        let monthly = execution_days(StandingOrderPeriod::Monthly);
        assert_eq!(monthly.len(), 33);
        assert!(monthly.iter().any(|d| d.0 == sepa::THIRD_TO_LAST_DAY_OF_MONTH));
        assert_eq!(monthly.first().map(|d| d.0), Some(1));
        assert_eq!(monthly.last().map(|d| d.0), Some(sepa::LAST_DAY_OF_MONTH));
        let weekly: Vec<u8> = execution_days(StandingOrderPeriod::Weekly).iter().map(|d| d.0).collect();
        assert_eq!(weekly, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn the_banks_own_day_and_interval_are_kept_when_changing_an_order() {
        let monthly = StandingOrderPeriod::Monthly;
        for day in [31, sepa::THIRD_TO_LAST_DAY_OF_MONTH, sepa::SECOND_TO_LAST_DAY_OF_MONTH, 15] {
            let days = day_options(monthly, Some(day));
            assert_eq!(days.iter().filter(|(value, _)| *value == day).count(), 1, "{day}");
        }
        assert_eq!(day_options(monthly, Some(31)).last().map(|(day, label)| (*day, label.as_str())), Some((31, "31")));
        assert_eq!(day_options(monthly, None), execution_days(monthly));
        assert_eq!(day_options(monthly, Some(15)), execution_days(monthly), "already offered");
        assert_eq!(cycle_limit(monthly, Some(24)), 24);
        assert_eq!(cycle_limit(monthly, Some(3)), 12);
        assert_eq!(cycle_limit(StandingOrderPeriod::Weekly, None), 52);
    }

    fn input(amount: Result<Money, ParseMoneyError>) -> PayeeInput {
        PayeeInput {
            name: "Erika Mustermann".into(),
            iban: "DE02 1203 0000 0000 2020 51".into(),
            bic: None,
            amount,
            purpose: "Rent".into(),
            reference: None,
            sender_ibans: vec!["DE89370400440532013000".into()],
        }
    }

    fn rules() -> PaymentRules {
        PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: false, dated_transfers: false }
    }

    #[test]
    fn form_input_becomes_a_validated_order() {
        let amount = Money::from_minor(12_345, Currency::EUR);
        let order = validate_input(
            input(Ok(amount)),
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap();
        assert_eq!((order.account_id(), order.amount(), order.payee_iban()), (4, amount, "DE02120300000000202051"));
    }

    #[test]
    fn an_unreadable_amount_is_explained_once_and_first() {
        let unreadable = Err(ParseMoneyError::Invalid);
        let found = validate_input(
            PayeeInput { name: String::new(), ..input(unreadable) },
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap_err();
        assert!(found.amount_unparsable);
        assert_eq!(found.texts.len(), 2, "{:?}", found.texts);
        assert!(found.texts[0].contains("as a number"), "{:?}", found.texts);
        assert!(!found.texts.contains(&problem_text(PaymentProblem::Amount(AmountError::NotPositive))));
        assert!(found.problems.contains(&PaymentProblem::PayeeName(TextError::Empty)));
        // A valid draft with an unreadable amount is no order either.
        let found = validate_input(
            input(Err(ParseMoneyError::Invalid)),
            PaymentOrderKind::Transfer,
            4,
            None,
            rules(),
            NumberFormat::default(),
            Timestamp(0),
        )
        .unwrap_err();
        assert_eq!(found.texts.len(), 1);
    }

    #[test]
    fn a_payment_to_the_sending_account_is_refused() {
        let to = |iban: &str| {
            validate_input(
                PayeeInput { iban: iban.into(), ..input(Ok(Money::from_minor(100, Currency::EUR))) },
                PaymentOrderKind::Transfer,
                4,
                None,
                rules(),
                NumberFormat::default(),
                Timestamp(0),
            )
        };

        let found = to("de89 3704 0044 0532 0130 00").unwrap_err();

        assert!(found.payee_is_sender);
        assert_eq!(found.texts, ["This is the account the money leaves from."]);
        assert!(found.problems.is_empty());
        assert!(to("DE02 1203 0000 0000 2020 51").is_ok(), "another account");
    }

    /// Regression: such a reference was refused only after the review, with
    /// "could not be stored".
    #[test]
    fn a_reference_of_another_order_is_named_before_the_review() {
        let entered = |reference: Option<&str>| {
            let amount = Ok(Money::from_minor(100, Currency::EUR));
            validate_input(
                PayeeInput { reference: reference.map(str::to_owned), ..input(amount) },
                PaymentOrderKind::Transfer,
                1,
                None,
                rules(),
                NumberFormat::default(),
                Timestamp(0),
            )
            .unwrap()
        };
        let mut database = Database::empty();
        let checking = kontofux_core::AccountType::Checking;
        database.add_account("Bank", "Main Account".into(), checking, Money::zero(Currency::EUR));
        for reference in ["KFX4711", "INV-1"] {
            let order = check_reference(&database, entered(Some(reference))).expect("not used yet");
            database.add_payment_order(order, Timestamp(0)).unwrap();
        }

        let found = check_reference(&database, entered(Some("KFX4711"))).unwrap_err();

        assert!(found.reference_taken && found.problems.is_empty());
        let [text] = found.texts.as_slice() else { panic!("{:?}", found.texts) };
        assert!(text.contains("“KFX4711”") && text.contains("leave the field empty"), "{text}");
        assert!(check_reference(&database, entered(Some("INV-1"))).is_ok(), "the user's own may repeat");
        assert!(check_reference(&database, entered(None)).is_ok());
    }
}
