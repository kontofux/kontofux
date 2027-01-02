/* iban_rows.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The rules of a payment form's IBAN and BIC rows (the GNOME app's
// `iban_rows` holds the rows): what the app filled in goes when the IBAN
// changes, what the user typed stays, and a looked-up BIC fills only an
// empty row.

use kontofux_core::sepa;

/// Whether a row's `text` is the one the app filled in (`auto`), so that
/// it goes when the IBAN changes; what the user typed stays.
pub fn is_auto_filled(text: &str, auto: Option<&str>) -> bool {
    auto.is_some_and(|auto| auto == text.trim())
}

/// Whether the IBAN row's `text` is another IBAN than `previous`
/// (normalised). Spaces and case are no change.
pub fn is_other_iban(previous: &str, text: &str) -> bool {
    sepa::normalize_iban(text) != previous
}

/// The BIC to fill in after a lookup found `found` for the bank of `iban`
/// (normalised): only into an empty row, and not for the IBAN `left_out`, whose
/// entry is without one.
pub fn bic_to_fill(text: &str, found: Option<&str>, iban: &str, left_out: Option<&str>) -> Option<String> {
    found.filter(|_| text.trim().is_empty() && left_out != Some(iban)).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_auto_filled_bic_goes_with_the_iban_but_a_typed_one_stays() {
        // Filled in for bank A, then the IBAN changed to bank B.
        assert!(is_auto_filled("BYLADEM1001", Some("BYLADEM1001")));
        assert!(is_auto_filled(" BYLADEM1001 ", Some("BYLADEM1001")));
        // The user typed their own, or edited the one filled in.
        assert!(!is_auto_filled("COBADEFFXXX", None));
        assert!(!is_auto_filled("COBADEFFXXX", Some("BYLADEM1001")));
        // The same for a name filled in for a recognised IBAN.
        assert!(is_auto_filled("Erika Mustermann", Some("Erika Mustermann")));
        assert!(!is_auto_filled("Erika Musterfrau", Some("Erika Mustermann")));
        // A lookup fills only an empty row.
        let (own, other) = ("DE02120300000000202051", "DE89370400440532013000");
        let found = Some("BYLADEM1001");
        for (text, found, left_out, filled) in [
            ("", found, None, found),
            ("  ", found, None, found),
            ("COBADEFFXXX", found, None, None),
            ("", None, None, None),
            ("", found, Some(own), None),
            ("", found, Some(other), found),
        ] {
            assert_eq!(bic_to_fill(text, found, own, left_out).as_deref(), filled, "{text:?} {left_out:?}");
        }
    }

    #[test]
    fn spaces_and_case_are_no_change_of_the_iban() {
        const IBAN: &str = "DE02120300000000202051";
        for (previous, text, other) in [
            (IBAN, "DE02 1203 0000 0000 2020 51", false),
            (IBAN, "de02120300000000202051", false),
            (IBAN, " DE02 1203 0000 0000 2020 51 ", false),
            (IBAN, "DE02 1203 0000 0000 2020 5", true),
            (IBAN, "DE89370400440532013000", true),
            (IBAN, "", true),
            ("", "", false),
            ("", "D", true),
            ("DE0212", "de02 12", false),
        ] {
            assert_eq!(is_other_iban(previous, text), other, "{previous:?} → {text:?}");
        }
    }
}
