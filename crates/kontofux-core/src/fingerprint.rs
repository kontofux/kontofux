/* fingerprint.rs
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

// Content fingerprints for recognising a transaction that is imported or
// synced again, used for duplicate detection whenever the source supplied no
// stable reference of its own (see `TransactionProvenance::bank_ref`).
//
// Fingerprints are persisted, so the algorithm of a scheme is frozen
// forever: changing what is hashed or how text is normalised would make
// every stored fingerprint stop matching, and re-imports would duplicate
// transactions. Any change needs a new `FingerprintScheme` variant (and, if
// stored fingerprints should follow, a schema migration recomputing them).
//
// Scheme `V1` ("fp1"):
//   BLAKE2s-256 over a length-prefixed, domain-separated encoding of
//     - the booking date as "YYYY-MM-DD",
//     - the amount as little-endian i64 minor units,
//     - the currency code,
//     - the counterparty and the purpose, each trimmed with every run of
//       whitespace collapsed to one space (exports of the same booking
//       differ in line wrapping), case preserved;
//   truncated to 128 bits. A cryptographic hash (instead of e.g. FNV) means
//   a counterparty can't craft remittance text that collides with another
//   booking and gets it hidden as a "duplicate".
//
// Identical bookings (two 4.20 EUR coffees on the same day) have identical
// content, so a fingerprint alone would merge them. Each fingerprint
// therefore carries an occurrence index: the n-th booking with the same
// content within one statement/sync batch gets occurrence n. Re-importing
// an overlapping statement then matches occurrence by occurrence, so
// identical bookings are neither merged nor duplicated.

use std::collections::HashMap;
use std::fmt;

use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};

use crate::{Date, Money};

/// Which fingerprint algorithm produced a [`FingerprintKey`]. Keys of
/// different schemes never match each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FingerprintScheme {
    /// See the module documentation.
    V1,
}

/// The content-derived part of a fingerprint.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FingerprintKey {
    pub scheme: FingerprintScheme,
    pub digest: [u8; 16],
}

/// A [`FingerprintKey`] plus the occurrence index that keeps identical
/// bookings within one batch apart. See the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TransactionFingerprint {
    pub key: FingerprintKey,
    pub occurrence: u32,
}

/// Domain separation tag for scheme V1.
const V1_DOMAIN: &[u8] = b"kontofux transaction fingerprint v1\0";

impl FingerprintKey {
    /// Computes the current scheme's key for a booking.
    pub fn compute(booking_date: Date, amount: Money, counterparty: &str, purpose: &str) -> Self {
        Self::of_booking(booking_date, amount, counterparty).with_purpose([normalize_text(purpose).as_str()])
    }

    /// What the keys of a booking with any purpose have in common: for
    /// computing many of them ([`BookingKeys::with_purpose`]).
    pub(crate) fn of_booking(booking_date: Date, amount: Money, counterparty: &str) -> BookingKeys {
        let mut hasher = Blake2s256::new();
        hasher.update(V1_DOMAIN);
        let date = format!("{:04}-{:02}-{:02}", booking_date.year(), booking_date.month(), booking_date.day());
        update_field(&mut hasher, date.as_bytes());
        update_field(&mut hasher, &amount.minor().to_le_bytes());
        update_field(&mut hasher, amount.currency().as_str().as_bytes());
        update_field(&mut hasher, normalize_text(counterparty).as_bytes());
        BookingKeys(hasher)
    }
}

/// The keys of one booking's date, amount and counterparty with a purpose
/// still to come ([`FingerprintKey::of_booking`]).
#[derive(Clone)]
pub(crate) struct BookingKeys(Blake2s256);

impl BookingKeys {
    /// The key with the purpose made of `pieces`, each normalised already
    /// ([`normalize_text`]): as [`FingerprintKey::compute`] with the pieces
    /// joined by line breaks, without a text made for it.
    pub(crate) fn with_purpose<'a>(&self, pieces: impl IntoIterator<Item = &'a str> + Clone) -> FingerprintKey {
        let words = || pieces.clone().into_iter().filter(|piece| !piece.is_empty());
        let len = words().map(str::len).sum::<usize>() + words().count().saturating_sub(1);
        let mut hasher = self.0.clone();
        hasher.update((len as u64).to_le_bytes());
        for (index, piece) in words().enumerate() {
            if index > 0 {
                hasher.update(b" ");
            }
            hasher.update(piece.as_bytes());
        }
        let hash = hasher.finalize();

        let mut digest = [0u8; 16];
        digest.copy_from_slice(&hash[..16]);
        FingerprintKey { scheme: FingerprintScheme::V1, digest }
    }
}

impl fmt::Debug for FingerprintKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for FingerprintKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.scheme {
            FingerprintScheme::V1 => f.write_str("fp1:")?,
        }
        self.digest.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FingerprintKey {
    /// Reads what `Display` writes; `None` for anything else.
    fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix("fp1:")?.as_bytes();
        let mut digest = [0u8; 16];
        if digits.len() != 2 * digest.len() {
            return None;
        }
        for (byte, pair) in digest.iter_mut().zip(digits.chunks_exact(2)) {
            let digit = |digit: u8| char::from(digit).to_digit(16).and_then(|value| u8::try_from(value).ok());
            *byte = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Some(FingerprintKey { scheme: FingerprintScheme::V1, digest })
    }
}

impl TransactionFingerprint {
    /// Reads what `Display` writes; `None` for anything else.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (key, occurrence) = text.split_once('#')?;
        Some(Self { key: FingerprintKey::parse(key)?, occurrence: occurrence.parse().ok()? })
    }
}

impl fmt::Display for TransactionFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.key, self.occurrence)
    }
}

/// Assigns occurrence indices to a batch of keys in order: the first key
/// with given content gets 0, the next identical one 1, and so on.
#[derive(Debug, Default)]
pub(crate) struct OccurrenceCounter(HashMap<FingerprintKey, u32>);

impl OccurrenceCounter {
    pub(crate) fn next(&mut self, key: FingerprintKey) -> TransactionFingerprint {
        let count = self.0.entry(key).or_insert(0);
        let occurrence = *count;
        *count = count.saturating_add(1);
        TransactionFingerprint { key, occurrence }
    }
}

fn update_field(hasher: &mut Blake2s256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// `text` as a key reads it: its words, each separated by one space.
pub(crate) fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Currency;

    fn date(day: u32) -> Date {
        Date::new(2026, 5, day).unwrap()
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn v1_is_frozen() {
        // A change here means stored fingerprints no longer match: never
        // update this value, add a new scheme instead.
        let key = FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment");
        assert_eq!(key.to_string(), "fp1:ae451944d965021c58951cd0af063c74");
    }

    #[test]
    fn a_fingerprint_is_read_back_from_its_text() {
        let key = FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment");
        for occurrence in [0, 7, u32::MAX] {
            let fingerprint = TransactionFingerprint { key, occurrence };
            assert_eq!(TransactionFingerprint::parse(&fingerprint.to_string()), Some(fingerprint));
        }
        let hex = "ae451944d965021c58951cd0af063c74";
        let others = [
            String::new(),
            format!("fp1:{hex}"),
            format!("{hex}#0"),
            format!("fp2:{hex}#0"),
            format!("fp1:{hex}00#0"),
            format!("fp1:{}#0", &hex[2..]),
            format!("fp1:{}\u{e4}#0", &hex[2..]),
            format!("fp1:{hex}#-1"),
            format!("fp1:{hex}#4294967296"),
        ];
        for text in others {
            assert_eq!(TransactionFingerprint::parse(&text), None, "{text:?}");
        }
    }

    #[test]
    fn whitespace_differences_do_not_change_the_key() {
        let a = FingerprintKey::compute(date(3), eur(-420), "Coffee  Shop", "Card\npayment ");
        let b = FingerprintKey::compute(date(3), eur(-420), " Coffee Shop", "Card payment");
        assert_eq!(a, b);
    }

    #[test]
    fn every_hashed_field_changes_the_key() {
        let base = FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment");
        let usd = Money::from_minor(-420, Currency::new("USD").unwrap());
        for other in [
            FingerprintKey::compute(date(4), eur(-420), "Coffee Shop", "Card payment"),
            FingerprintKey::compute(date(3), eur(-421), "Coffee Shop", "Card payment"),
            FingerprintKey::compute(date(3), usd, "Coffee Shop", "Card payment"),
            FingerprintKey::compute(date(3), eur(-420), "coffee shop", "Card payment"),
            FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment 2"),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn fields_cannot_be_shifted_into_each_other() {
        let a = FingerprintKey::compute(date(3), eur(1), "AB", "C");
        let b = FingerprintKey::compute(date(3), eur(1), "A", "BC");
        assert_ne!(a, b);
    }

    #[test]
    fn keys_of_pieces_are_those_of_the_pieces_joined() {
        let booking = FingerprintKey::of_booking(date(3), eur(-420), " Coffee  Shop");
        for pieces in [&[][..], &[""], &["Card", "payment"], &["", " Card  payment ", "", "of\tMay"], &["Card", ""]] {
            let normal: Vec<String> = pieces.iter().map(|piece| normalize_text(piece)).collect();
            let key = booking.with_purpose(normal.iter().map(String::as_str));
            assert_eq!(
                key,
                FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", &pieces.join("\n")),
                "{pieces:?}"
            );
        }
    }

    #[test]
    fn occurrence_counter_numbers_identical_keys_in_order() {
        let coffee = FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "");
        let rent = FingerprintKey::compute(date(3), eur(-85_000), "Landlord", "");
        let mut counter = OccurrenceCounter::default();

        let occurrences: Vec<u32> =
            [coffee, rent, coffee, coffee].into_iter().map(|key| counter.next(key).occurrence).collect();

        assert_eq!(occurrences, vec![0, 0, 1, 2]);
    }
}
