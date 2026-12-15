/* payment_form.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the transfer and standing order forms say (the GNOME app's
// `payment_form` holds their rows): the translated texts for what the
// SEPA checks (`kontofux_core::sepa`) find wrong, and how a standing
// order's schedule reads.

use kontofux_core::sepa::{self, AmountError, DateError, IbanError, ScheduleError, TextError};
use kontofux_core::{PaymentProblem, StandingOrderPeriod, StandingOrderSchedule};

use crate::i18n::{gettext, ngettext};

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
pub fn weekday_name(day: u8) -> String {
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
pub fn month_day_name(day: u8) -> String {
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
}
