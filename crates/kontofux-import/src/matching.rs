/* matching.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Recognising a table's format by its header: a profile matches a row
//! whose normalised cells are exactly the profile's header, in its order,
//! with the preamble labels it names before it (exact), or one that holds
//! most of the profile's columns by name, among them its dates and amounts
//! (similar: the bank added or dropped a column).

use kontofux_model::import_profile::ColumnRole;
use kontofux_model::ImportProfile;

use crate::header::token;

/// Where a profile comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileOrigin {
    /// One of the user's, by its id in the database.
    Saved(u64),
    /// One built into Kontofux.
    BuiltIn { id: String, version: u32 },
}

/// A profile detection may recognise a file by.
#[derive(Debug, Clone, Copy)]
pub struct ProfileCandidate<'a> {
    pub origin: &'a ProfileOrigin,
    pub profile: &'a ImportProfile,
}

/// The least share of columns a similar profile must have by name.
pub(crate) const SIMILAR_SHARE_PERCENT: usize = 75;

/// A header as compared: its cells' [`token`]s, and the labels of the rows
/// before it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fingerprint {
    pub header: Vec<String>,
    pub labels: Vec<String>,
}

impl Fingerprint {
    pub fn new<'a>(header: impl IntoIterator<Item = &'a str>, labels: impl IntoIterator<Item = &'a str>) -> Self {
        Fingerprint {
            header: header.into_iter().map(token).collect(),
            labels: labels.into_iter().map(token).filter(|label| !label.is_empty()).collect(),
        }
    }

    pub fn of_profile(profile: &ImportProfile) -> Self {
        Self::new(profile.header.iter().map(String::as_str), profile.preamble_labels.iter().map(String::as_str))
    }

    /// Whether `self` (a file's header) is exactly `profile`'s: the same
    /// cells in the same order, and every label the profile names among
    /// the file's. A profile without header names never matches.
    pub fn matches_exactly(&self, profile: &Fingerprint) -> bool {
        profile.header.iter().any(|cell| !cell.is_empty())
            && self.header == profile.header
            && profile.labels.iter().all(|label| self.labels.contains(label))
    }

    /// For a file's header that isn't exactly `profile`'s: the role of
    /// each of its columns by the profile's column of the same name (the
    /// n-th of a repeated name is the profile's n-th), if most columns are
    /// found and every date and amount column of the profile is among
    /// them.
    pub fn similar_roles(&self, profile: &Fingerprint, roles: &[ColumnRole]) -> Option<Vec<ColumnRole>> {
        let mut used = vec![false; profile.header.len()];
        let mut found = Vec::with_capacity(self.header.len());
        for cell in &self.header {
            let at = (!cell.is_empty())
                .then(|| profile.header.iter().enumerate().position(|(i, name)| !used[i] && name == cell))
                .flatten();
            if let Some(at) = at {
                used[at] = true;
            }
            found.push(at.and_then(|at| roles.get(at).copied()));
        }
        let matched = found.iter().filter(|role| role.is_some()).count();
        let widest = self.header.len().max(profile.header.len());
        if widest == 0 || matched * 100 < widest * SIMILAR_SHARE_PERCENT {
            return None;
        }
        let essential = |role: &ColumnRole| {
            matches!(role, ColumnRole::BookingDate | ColumnRole::Amount | ColumnRole::Debit | ColumnRole::Credit)
        };
        let all_essential_found = roles.iter().zip(&used).all(|(role, &used)| used || !essential(role));
        let any_essential = roles.iter().any(essential);
        (all_essential_found && any_essential)
            .then(|| found.into_iter().map(|role| role.unwrap_or(ColumnRole::Ignore)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColumnRole::*;

    fn print(header: &[&str], labels: &[&str]) -> Fingerprint {
        Fingerprint::new(header.iter().copied(), labels.iter().copied())
    }

    #[test]
    fn an_exact_match_needs_the_same_cells_in_order_and_the_labels() {
        let profile = print(&["Buchung", "Betrag", "Währung"], &["IBAN"]);
        assert!(print(&["buchung", " Betrag ", "Waehrung"], &["IBAN", "Kunde"]).matches_exactly(&profile));
        assert!(!print(&["Buchung", "Betrag", "Währung"], &[]).matches_exactly(&profile), "label missing");
        assert!(!print(&["Betrag", "Buchung", "Währung"], &["IBAN"]).matches_exactly(&profile), "order");
        assert!(!print(&["Buchung", "Betrag"], &["IBAN"]).matches_exactly(&profile));
        let headerless = print(&["", ""], &[]);
        assert!(!print(&["", ""], &[]).matches_exactly(&headerless));
    }

    #[test]
    fn a_similar_header_keeps_the_roles_by_name() {
        let profile = print(&["Buchung", "Valuta", "Text", "Saldo", "Währung", "Betrag", "Währung"], &[]);
        let roles = [BookingDate, ValueDate, Purpose, Balance, Ignore, Amount, Currency];
        // A tag column was added, the columns moved.
        let file = print(&["Buchung", "Valuta", "Text", "Tag", "Saldo", "Währung", "Betrag", "Währung"], &[]);
        assert_eq!(
            file.similar_roles(&profile, &roles),
            Some(vec![BookingDate, ValueDate, Purpose, Ignore, Balance, Ignore, Amount, Currency])
        );
        // Without the amount it is no match.
        let no_amount = print(&["Buchung", "Valuta", "Text", "Saldo", "Währung", "Währung"], &[]);
        assert_eq!(no_amount.similar_roles(&profile, &roles), None);
        // Too few columns in common.
        let other = print(&["Buchung", "Betrag", "A", "B", "C"], &[]);
        assert_eq!(other.similar_roles(&profile, &roles), None);
    }
}
