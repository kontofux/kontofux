/* payee.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The demo bank's Verification of Payee: the name the user gave against
//! the holder the demo bank knows for the IBAN
//! ([`kontofux_model::offline_demo::HOLDERS`]).
//!
//! - the same name (case, spacing and punctuation between words aside):
//!   a match;
//! - nearly the same (the same letters, up to two typos, or some of the
//!   holder's words, like a first name alone): a close match, naming the
//!   holder;
//! - another name: no match;
//! - an IBAN the demo bank doesn't know: the check isn't possible.

use kontofux_model::offline_demo;
use kontofux_model::PayeeVerification;

/// Most typos a close match may have.
const MAX_TYPOS: usize = 2;

/// The check of `name` as the payee of `iban`.
pub fn verify(iban: &str, name: &str) -> PayeeVerification {
    let Some(holder) = offline_demo::holder(iban) else {
        return PayeeVerification::NotPossible;
    };
    if words(name) == words(holder.name) {
        PayeeVerification::Match
    } else if is_close(name, holder.name) {
        PayeeVerification::CloseMatch { suggested_name: Some(holder.name.to_owned()) }
    } else {
        PayeeVerification::NoMatch
    }
}

/// The bank's notice about sending despite the result `result`, if it
/// needs the user's confirmation (everything but a match).
pub fn notice(result: &PayeeVerification) -> Option<String> {
    let finding = match result {
        PayeeVerification::Match => return None,
        PayeeVerification::CloseMatch { .. } => "The name differs slightly from the account holder's.",
        PayeeVerification::NoMatch => "The name does not match the account holder's.",
        PayeeVerification::NotPossible | PayeeVerification::NoDeviationReported => {
            "The payee's bank could not check the name."
        }
    };
    Some(format!(
        "Demo bank (offline): {finding} If you send the order anyway, the money may reach someone else. \
         (Nothing is sent in demo mode.)"
    ))
}

/// The words of `name`, lowercase, without punctuation.
fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect()
}

/// `name` lowercase with letters and digits only.
fn letters(name: &str) -> Vec<char> {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether `given` is nearly `registered`: the same letters, a few typos,
/// or all of one's words among the other's.
fn is_close(given: &str, registered: &str) -> bool {
    let (given_letters, registered_letters) = (letters(given), letters(registered));
    if given_letters.is_empty() {
        return false;
    }
    let (given_words, registered_words) = (words(given), words(registered));
    let within = |part: &[String], whole: &[String]| part.iter().all(|word| whole.contains(word));
    distance(&given_letters, &registered_letters) <= MAX_TYPOS
        || within(&given_words, &registered_words)
        || within(&registered_words, &given_words)
}

/// The edit distance of `a` and `b` (insertions, deletions,
/// substitutions). Names are short (SEPA: at most 70 characters).
fn distance(a: &[char], b: &[char]) -> usize {
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = Vec::with_capacity(b.len() + 1);
        current.push(i + 1);
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERIKA: &str = "DE53123456780000004300";
    const CLUB: &str = "DE26123456780000004301";
    const JOINT: &str = offline_demo::ACCOUNTS[1].iban;

    fn close(name: &str) -> PayeeVerification {
        PayeeVerification::CloseMatch { suggested_name: Some(name.to_owned()) }
    }

    #[test]
    fn names_are_checked_against_the_demo_holders() {
        for (iban, name, expected) in [
            (ERIKA, "Erika Mustermann", PayeeVerification::Match),
            (ERIKA, "  erika   MUSTERMANN ", PayeeVerification::Match),
            ("de53 1234 5678 0000 0043 00", "Erika Mustermann", PayeeVerification::Match),
            (ERIKA, "Erika Musterman", close("Erika Mustermann")),
            (ERIKA, "Erika", close("Erika Mustermann")),
            (ERIKA, "Frau Erika Mustermann", close("Erika Mustermann")),
            (CLUB, "Sportverein Musterstadt eV", close("Sportverein Musterstadt e.V.")),
            (CLUB, "Sportverein Musterstadt e. V.", PayeeVerification::Match),
            (JOINT, "Alex Example", close("Alex Example, Alex Partner")),
            (ERIKA, "Max Mustermann", PayeeVerification::NoMatch),
            (ERIKA, "...", PayeeVerification::NoMatch),
            ("DE89370400440532013000", "Erika Mustermann", PayeeVerification::NotPossible),
        ] {
            assert_eq!(verify(iban, name), expected, "{name:?} for {iban}");
        }
    }

    #[test]
    fn the_demo_login_s_own_accounts_are_known() {
        let main = offline_demo::ACCOUNTS[0];
        assert_eq!(verify(main.iban, main.owner), PayeeVerification::Match);
    }

    #[test]
    fn only_a_match_needs_no_confirmation() {
        assert_eq!(notice(&PayeeVerification::Match), None);
        for result in [close("X"), PayeeVerification::NoMatch, PayeeVerification::NotPossible] {
            let notice = notice(&result).unwrap();
            assert!(notice.starts_with("Demo bank (offline): ") && notice.contains("Nothing is sent"), "{notice}");
            assert!(!notice.contains('\n'), "{notice}");
        }
    }

    #[test]
    fn the_edit_distance_counts_each_change() {
        let d = |a: &str, b: &str| distance(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>());
        assert_eq!(d("", ""), 0);
        assert_eq!(d("abc", ""), 3);
        assert_eq!(d("kitten", "sitting"), 3);
        assert_eq!(d("müller", "muller"), 1, "characters, not bytes");
    }
}
