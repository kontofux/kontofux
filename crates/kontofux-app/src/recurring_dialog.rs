/* recurring_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The checks of "Mark as Recurring" (the GNOME app's `recurring_dialog`
// is the dialog): why transactions can't be marked as one recurring
// payment, which one they may belong to, what that does, and when the next
// payment may be.

use kontofux_core::reports::{
    Cadence, Continued, Direction, ProposalError, RecurringProposal, RecurringSeries, SeriesStatus,
};
use kontofux_core::{Date, Money, Settings};

use crate::dates;
use crate::i18n::gettext;
use crate::report_text::{cadence_text, money_text};

/// The next payment may lie at most this many days ahead.
pub const MAX_DAYS_AHEAD: i64 = 4 * 366;

/// The position of `cadence` in the "Repeats" list ([`Cadence::ALL`]).
pub fn cadence_position(cadence: Cadence) -> u32 {
    Cadence::ALL.iter().position(|&c| c == cadence).unwrap_or(2) as u32
}

/// The entries of "Belongs To": the recurring payment of its own (`existing`:
/// the one it is in already), then `candidates`, e.g. "Allianz · 480,00 € ·
/// Yearly", with the name of the account (`account_name`) where they would be
/// the same.
pub fn belongs_to_entries(
    existing: bool,
    candidates: &[RecurringSeries],
    account_name: impl Fn(u64) -> Option<String>,
    settings: Settings,
) -> Vec<String> {
    let own = if existing { gettext("This Recurring Payment") } else { gettext("New Recurring Payment") };
    let entry = |series: &RecurringSeries| {
        let mut parts =
            vec![series.name.clone(), money_text(settings, series.expected_amount), cadence_text(series.cadence)];
        if series.status == SeriesStatus::Ended {
            // Translators: a recurring payment that has ended, after its
            // payee, amount and rhythm.
            parts.push(gettext("ended"));
        }
        parts.join(" · ")
    };
    let entries: Vec<String> = candidates.iter().map(entry).collect();
    let named = candidates.iter().zip(&entries).map(|(series, text)| {
        let is_same = entries.iter().filter(|other| *other == text).count() > 1;
        match account_name(series.account).filter(|_| is_same) {
            Some(account) => format!("{text} · {account}"),
            None => text.clone(),
        }
    });
    std::iter::once(own).chain(named).collect()
}

/// What marking `proposal` with the expected `amount` (`None` while it can't
/// be read) does.
pub fn description(proposal: &RecurringProposal, amount: Option<Money>, settings: Settings) -> String {
    if let Some(continued) = proposal.continued() {
        return continued_text(continued, amount, settings);
    }
    match proposal.key.direction {
        // Translators: {payee} e.g. "Spotify AB".
        Direction::Out => gettext(
            "Payments to “{payee}” of about this amount count as this recurring payment. The forecast and the fixed costs expect the next one at once.",
        ),
        Direction::In => gettext(
            "Payments from “{payee}” of about this amount count as this recurring payment. The forecast expects the next one at once.",
        ),
    }
    .replace("{payee}", &proposal.name)
}

fn continued_text(continued: &Continued, amount: Option<Money>, settings: Settings) -> String {
    let text = if !continued.goes_on {
        // Translators: {payee} e.g. "Spotify AB".
        gettext("Adds this older payment to “{payee}”. What is expected next stays as set here.")
    } else if let Some(amount) = amount.filter(|amount| *amount != continued.amount) {
        // Translators: {payee} e.g. "Allianz", {before} and {now} are amounts.
        gettext("Continues “{payee}”: {before} → {now}. Its earlier payments stay with it.")
            .replace("{before}", &money_text(settings, continued.amount))
            .replace("{now}", &money_text(settings, amount))
    } else {
        // Translators: {payee} e.g. "Allianz".
        gettext("Continues “{payee}”. Its earlier payments stay with it.")
    };
    text.replace("{payee}", &continued.name)
}

/// Why transactions can't be marked as one recurring payment, in words.
pub fn proposal_error_message(error: ProposalError) -> String {
    match error {
        ProposalError::NoPayee => gettext("This transaction names no counterparty to recognise its payments by."),
        ProposalError::Mixed => {
            gettext("Only payments of one counterparty in one direction can be marked as one recurring payment.")
        }
    }
}

/// What is wrong with the next date `next`, if anything: it must follow
/// the latest payment `last` and lie at most four years after `today`.
pub fn next_date_problem(next: Date, last: Date, today: Date) -> Option<String> {
    if next <= last {
        // Translators: {date} e.g. "3 Nov 2026".
        Some(
            gettext("The next payment must come after the latest one on {date}.")
                .replace("{date}", &dates::format_date(last)),
        )
    } else if next > today.add_days(MAX_DAYS_AHEAD) {
        Some(gettext("The next payment must lie within the next four years."))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::reports::Analysis;
    use kontofux_core::{AccountType, Currency, Database, Transaction};

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn every_cadence_has_its_place_in_the_list() {
        for (index, &cadence) in Cadence::ALL.iter().enumerate() {
            assert_eq!(cadence_position(cadence) as usize, index);
        }
    }

    #[test]
    fn the_next_payment_follows_the_latest_and_lies_within_four_years() {
        let (last, today) = (date(2026, 10, 3), date(2026, 11, 17));
        assert!(next_date_problem(date(2026, 10, 3), last, today).is_some(), "not on the latest");
        assert!(next_date_problem(date(2026, 9, 1), last, today).is_some(), "not before it");
        assert_eq!(next_date_problem(date(2026, 11, 3), last, today), None, "also in the past");
        assert_eq!(next_date_problem(date(2030, 11, 17), last, today), None);
        assert!(next_date_problem(date(2031, 1, 1), last, today).is_some());
    }

    #[test]
    fn every_reason_a_proposal_fails_has_a_message() {
        for error in [ProposalError::NoPayee, ProposalError::Mixed] {
            assert!(!proposal_error_message(error).is_empty());
        }
    }

    /// 480 € a year to "Allianz" of 2023 to 2025, 560 € to "Allianz SE" in
    /// 2026, and one to it in 2022.
    fn insured() -> (Database, Analysis, Vec<u64>) {
        let mut database = Database::default();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let payments = [
            ("Allianz", -48_000, 2023),
            ("Allianz", -48_000, 2024),
            ("Allianz", -48_000, 2025),
            ("Allianz SE", -56_000, 2026),
            ("Früher & Co", -30_000, 2022),
        ];
        let mut ids = Vec::new();
        for (payee, minor, year) in payments {
            let payment = Transaction {
                counterparty: payee.into(),
                amount: eur(minor),
                booking_date: date(year, 12, 4),
                ..Transaction::default()
            };
            ids.push(database.add_transaction(account, payment).unwrap());
        }
        let analysis = Analysis::build(&database, date(2026, 12, 10));
        (database, analysis, ids)
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn a_payment_can_belong_to_a_recurring_payment_there_is() {
        let settings = Settings::default();
        let (database, analysis, ids) = insured();
        let proposal = analysis.recurring_proposal(&[database.transaction(ids[3]).unwrap()]).unwrap();
        assert!(description(&proposal, None, settings).starts_with("Payments to “Allianz SE”"));
        let mut candidates: Vec<RecurringSeries> =
            analysis.recurring_candidates(&proposal).into_iter().cloned().collect();
        let amount = money_text(settings, eur(48_000));
        let entries = belongs_to_entries(false, &candidates, |_| None, settings);
        assert_eq!(entries, ["New Recurring Payment".to_string(), format!("Allianz · {amount} · Yearly")]);

        let joined = analysis.joined(&proposal, &candidates[0]).unwrap();
        let text = description(&joined, Some(eur(56_000)), settings);
        assert!(text.contains(&format!("“Allianz”: {amount} → {}", money_text(settings, eur(56_000)))), "{text}");
        for unchanged in [None, Some(eur(48_000))] {
            assert!(description(&joined, unchanged, settings).starts_with("Continues “Allianz”. "));
        }

        let older = analysis.recurring_proposal(&[database.transaction(ids[4]).unwrap()]).unwrap();
        let joined = analysis.joined(&older, &candidates[0]).unwrap();
        assert!(description(&joined, None, settings).contains("older payment"));

        candidates[0].status = SeriesStatus::Ended;
        let entries = belongs_to_entries(true, &candidates, |_| None, settings);
        assert_eq!(entries, ["This Recurring Payment".to_string(), format!("Allianz · {amount} · Yearly · ended")]);

        // The same contract on two accounts.
        candidates.push(RecurringSeries { account: 7, ..candidates[0].clone() });
        let entries = belongs_to_entries(true, &candidates, |id| Some(format!("Account {id}")), settings);
        assert_eq!(entries[2], format!("Allianz · {amount} · Yearly · ended · Account 7"));
        assert_ne!(entries[1], entries[2]);
    }
}
