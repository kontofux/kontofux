/* consent.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The consents behind the accounts: each bank connection at
//! open-banking.io is a consent the user gave that bank, valid until a day
//! (mostly 180 days), created and renewed only in their web app.
//!
//! An account whose consent ended (or that the service marks as needing a
//! reconnect) fails with `consent-expired`; a consent ending within
//! [`NOTE_DAYS`] days is said with `consent-expires`, so Kontofux reminds
//! the user in time.

use std::collections::HashMap;

use kontofux_plugin_sdk::types::Date;

use crate::api::ConnectionWire;

/// How many days before its end a consent is said to end.
pub const NOTE_DAYS: i64 = 14;

/// What the consent behind one account says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// It works, until that day if the service says.
    Live(Option<Date>),
    Ended,
}

/// The consents of the user's connections, by account id.
#[derive(Debug, Default)]
pub struct Consents {
    by_account: HashMap<String, Consent>,
}

impl Consents {
    /// The consents of `connections` as of `today`.
    ///
    /// The service's `isLive` decides where it says it (its `status` stays
    /// "Active" after the end); else a connection is live while "Active"
    /// and not past its day.
    pub fn of(connections: &[ConnectionWire], today: Date) -> Self {
        let mut by_account = HashMap::new();
        for connection in connections {
            let until = connection.valid_until.as_deref().and_then(Date::parse_iso);
            let live = connection
                .is_live
                .unwrap_or_else(|| connection.status == "Active" && until.is_none_or(|until| until >= today));
            let consent = if live { Consent::Live(until) } else { Consent::Ended };
            for id in &connection.account_ids {
                // An account under two connections: the one that works.
                let known = by_account.entry(id.clone()).or_insert(consent);
                if *known == Consent::Ended {
                    *known = consent;
                }
            }
        }
        Consents { by_account }
    }

    /// The consent behind the account `id`; one the service lists under no
    /// connection counts as live (its own `needsReconnect` still applies).
    pub fn of_account(&self, id: &str) -> Consent {
        self.by_account.get(id).copied().unwrap_or(Consent::Live(None))
    }

    /// The first day a live consent of the accounts `ids` ends, if that is
    /// within [`NOTE_DAYS`] days of `today`.
    pub fn ending_soon<'a>(&self, ids: impl IntoIterator<Item = &'a str>, today: Date) -> Option<Date> {
        let soon = today.add_days(NOTE_DAYS)?;
        ids.into_iter()
            .filter_map(|id| match self.of_account(id) {
                // The service says it still works past its day: nothing to
                // say (it would read as ended while it works).
                Consent::Live(Some(until)) if until <= soon && until >= today => Some(until),
                _ => None,
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: u8) -> Date {
        Date::new(2026, 12, day).unwrap()
    }

    fn connection(until: &str, status: &str, is_live: Option<bool>, ids: &[&str]) -> ConnectionWire {
        ConnectionWire {
            valid_until: Some(until.into()),
            status: status.into(),
            is_live,
            account_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn the_service_s_word_decides_where_it_says_it() {
        let consents = Consents::of(
            &[
                connection("2026-12-30T16:00:00.000Z", "Active", Some(false), &["a"]),
                connection("2026-12-01T16:00:00.000Z", "Active", Some(true), &["b"]),
            ],
            day(19),
        );
        assert_eq!(consents.of_account("a"), Consent::Ended);
        assert_eq!(consents.of_account("b"), Consent::Live(Some(day(1))));
    }

    #[test]
    fn without_it_an_active_connection_lives_until_its_day() {
        let consents = Consents::of(
            &[
                connection("2026-12-19", "Active", None, &["today"]),
                connection("2026-12-18", "Active", None, &["past"]),
                connection("2027-06-01", "Revoked", None, &["revoked"]),
            ],
            day(19),
        );
        assert_eq!(consents.of_account("today"), Consent::Live(Some(day(19))));
        assert_eq!(consents.of_account("past"), Consent::Ended);
        assert_eq!(consents.of_account("revoked"), Consent::Ended);
        assert_eq!(consents.of_account("unlisted"), Consent::Live(None));
    }

    #[test]
    fn the_first_end_within_two_weeks_is_said() {
        let consents = Consents::of(
            &[
                connection("2027-01-02", "Active", Some(true), &["a"]),
                connection("2027-01-03", "Active", Some(true), &["b"]),
                connection("2027-01-01", "Active", Some(false), &["ended"]),
            ],
            day(19),
        );
        assert_eq!(consents.ending_soon(["b", "a", "ended"], day(19)), Date::new(2027, 1, 2));
        assert_eq!(consents.ending_soon(["b"], day(19)), None, "15 days ahead");
        assert_eq!(consents.ending_soon(["b"], day(20)), Date::new(2027, 1, 3), "14 days ahead");
        assert_eq!(consents.ending_soon(["ended", "unlisted"], day(19)), None);
    }

    #[test]
    fn a_consent_the_service_says_works_past_its_day_ends_nothing() {
        let consents = Consents::of(&[connection("2026-12-18T16:00:00.000Z", "Active", Some(true), &["a"])], day(19));
        assert_eq!(consents.of_account("a"), Consent::Live(Some(day(18))));
        assert_eq!(consents.ending_soon(["a"], day(19)), None);
    }
}
