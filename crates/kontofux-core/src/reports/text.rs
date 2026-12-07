/* text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Text normalisation shared by rule texts and transaction texts, so both
// sides of every comparison are written the same way.

use crate::sepa::has_valid_iban_check_digits;

/// Longest normalised transaction text, in bytes, that rules look at: a
/// bound on the work per transaction whatever a bank sends.
pub const MAX_TRANSACTION_TEXT_LEN: usize = 512;

/// `input` the way rules compare text: Unicode lower case; ä, ö, ü and ß
/// spelled ae, oe, ue and ss (as banks transliterate them, also from
/// decomposed umlauts); every run of other characters than letters and
/// digits one space; no space at either end.
pub fn normalize_text(input: &str) -> String {
    normalize_capped(input, usize::MAX)
}

/// [`normalize_text`], at most `cap` bytes long. A word the cap would cut
/// is left out entirely, so that a cut can't create a word that wasn't
/// there ("projekt" cut to "pro").
pub(crate) fn normalize_capped(input: &str, cap: usize) -> String {
    let mut out = String::with_capacity(input.len().min(cap));
    let mut space_pending = false;
    for c in input.chars() {
        // A combining diaeresis after a, o or u is an umlaut written in
        // two characters.
        if c == '\u{308}' && !space_pending && matches!(out.as_bytes().last(), Some(b'a' | b'o' | b'u')) {
            if !push_word_part(&mut out, "e", false, cap) {
                return out;
            }
            continue;
        }
        for lower in c.to_lowercase() {
            if !lower.is_alphanumeric() {
                space_pending |= !out.is_empty();
                continue;
            }
            let mut buffer = [0u8; 4];
            let part = match lower {
                'ä' => "ae",
                'ö' => "oe",
                'ü' => "ue",
                'ß' => "ss",
                other => other.encode_utf8(&mut buffer),
            };
            if !push_word_part(&mut out, part, space_pending, cap) {
                return out;
            }
            space_pending = false;
        }
    }
    out
}

/// Appends `part` (after a space if `new_word`) unless that would exceed
/// `cap`; then drops an unfinished word from `out` and returns `false`.
fn push_word_part(out: &mut String, part: &str, new_word: bool, cap: usize) -> bool {
    let needed = part.len() + usize::from(new_word);
    if out.len().saturating_add(needed) > cap {
        if !new_word {
            let word_start = out.rfind(' ').unwrap_or(0);
            out.truncate(word_start);
        }
        return false;
    }
    if new_word {
        out.push(' ');
    }
    out.push_str(part);
    true
}

/// Whether `haystack[start..end]` (a match in a [`normalize_text`]ed text)
/// is a whole sequence of words: "jet" in "jet tankstelle", not in
/// "projekt".
pub(crate) fn is_whole_words(haystack: &[u8], start: usize, end: usize) -> bool {
    (start == 0 || haystack.get(start - 1) == Some(&b' '))
        && (end == haystack.len() || haystack.get(end) == Some(&b' '))
}

/// An identifier (creditor id, mandate reference, transaction code) the
/// way it is stored and compared: ASCII upper case, without white space.
pub(crate) fn normalize_identifier(input: &str) -> String {
    input.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Whether `id`, a [`normalize_identifier`]ed text, is a syntactically
/// valid SEPA creditor identifier: country code, two check digits, a
/// three-character business code and a national identifier of up to 28
/// characters, with check digits computed like an IBAN's over country,
/// check digits and national identifier (the business code doesn't count).
pub(crate) fn is_valid_creditor_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if !(8..=35).contains(&bytes.len())
        || !bytes.iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        || !bytes[..2].iter().all(u8::is_ascii_uppercase)
        || !bytes[2..4].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    has_valid_iban_check_digits(&format!("{}{}", &id[..4], &id[7..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_folds_case_umlauts_and_punctuation() {
        for (input, expected) in [
            ("REWE Markt GmbH", "rewe markt gmbh"),
            ("Müller-Lüdenscheidt", "mueller luedenscheidt"),
            ("STRAßE", "strasse"),
            ("ẞ", "ss"),
            ("Ärzte, Öl & Übel", "aerzte oel uebel"),
            ("Mu\u{308}ller", "mueller"),
            ("  ..McDonald's!!  ", "mcdonald s"),
            ("SVWZ+Miete 05/2026", "svwz miete 05 2026"),
            ("Café", "café"),
            ("", ""),
            ("+++", ""),
            ("\u{308}x", "x"),
        ] {
            assert_eq!(normalize_text(input), expected, "{input:?}");
        }
    }

    #[test]
    fn the_cap_drops_a_word_it_would_cut() {
        assert_eq!(normalize_capped("abc projekt", 7), "abc");
        assert_eq!(normalize_capped("abc projekt", 11), "abc projekt");
        assert_eq!(normalize_capped("abc def", 3), "abc");
        assert_eq!(normalize_capped("abc def", 4), "abc");
        assert_eq!(normalize_capped("projekt", 3), "");
        // A two-byte replacement never splits.
        assert_eq!(normalize_capped("aä", 2), "");
        let long = "wort ".repeat(500);
        let capped = normalize_capped(&long, MAX_TRANSACTION_TEXT_LEN);
        assert!(capped.len() <= MAX_TRANSACTION_TEXT_LEN);
        assert!(capped.split(' ').all(|word| word == "wort"));
    }

    #[test]
    fn whole_words_only() {
        let text = b"projekt jet tankstelle";
        assert!(is_whole_words(text, 8, 11));
        assert!(is_whole_words(text, 8, 22));
        assert!(is_whole_words(text, 0, 7));
        assert!(!is_whole_words(text, 4, 7), "\"jek\" inside a word");
        assert!(!is_whole_words(text, 0, 3));
    }

    #[test]
    fn creditor_ids_are_checked() {
        assert!(is_valid_creditor_id("DE98ZZZ09999999999"));
        assert!(is_valid_creditor_id("DE09ZZZ00000000001"));
        assert!(is_valid_creditor_id("LU83ZZZ0000000000000000000001"));
        assert!(is_valid_creditor_id(&normalize_identifier(" de98 zzz0 9999 9999 99 ")));
        for invalid in
            ["DE97ZZZ09999999999", "DE98ZZZ", "D198ZZZ09999999999", "DE9XZZZ09999999999", "DE98ZZZ0999999999-"]
        {
            assert!(!is_valid_creditor_id(invalid), "{invalid}");
        }
    }
}
