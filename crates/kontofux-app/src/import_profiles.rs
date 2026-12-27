/* import_profiles.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the "Import Profiles" page of the import dialog decides and says:
// the user's saved ways of reading table files, to export (structure only:
// `kontofux_import::export` refuses any text that looks like data from a
// file, and the dialog shows what will be written), to delete (undoable),
// and profiles someone exported to add. A profile file is untrusted: the
// bank helper parses it (`kontofux_banking_app::import::profile_request`),
// the app only checks the limits of what came back.

use kontofux_banking::{BankErrorKind, FileContent, Response};
use kontofux_core::import_profile::ImportProfile;
use kontofux_core::Database;
use kontofux_import::ExportError;

use crate::application::App;
use crate::bank_service::BankFailure;
use crate::change::Change;
use crate::i18n::{gettext, ngettext};
use crate::import_dialog::distinct_profile_name;
use crate::undo::UndoToken;

/// One of the user's profiles, as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEntry {
    pub id: u64,
    pub name: String,
    /// How many columns, and the account its last file went into.
    pub subtitle: String,
}

/// The user's import profiles, in the order they were saved.
pub fn profile_entries(database: &Database) -> Vec<ProfileEntry> {
    database
        .import_profiles()
        .iter()
        .map(|saved| {
            let columns = saved.profile.columns.len();
            let columns = ngettext("{n} column", "{n} columns", u32::try_from(columns).unwrap_or(u32::MAX))
                .replace("{n}", &columns.to_string());
            let account = saved.last_account.and_then(|id| database.account(id)).map(|account| {
                // Translators: {account} is the account the last file read
                // with an import profile went into.
                gettext("Last used for “{account}”").replace("{account}", &account.name)
            });
            ProfileEntry {
                id: saved.id,
                name: saved.profile.name.clone(),
                subtitle: [Some(columns), account].into_iter().flatten().collect::<Vec<_>>().join(" · "),
            }
        })
        .collect()
}

/// The profile file of the user's profile `id`, to show before writing it.
///
/// # Errors
///
/// Why it can't be exported, as the dialog says it.
pub fn export_text(database: &Database, id: u64) -> Result<String, String> {
    let saved = database.import_profile(id).ok_or_else(|| gettext("The profile no longer exists."))?;
    kontofux_import::export(&saved.profile).map_err(|error| match error {
        // Translators: {text} is a text of an import profile, e.g. a column
        // name, that looks like an IBAN, an amount or a date from a file.
        ExportError::LooksLikeData(text) => {
            gettext("“{text}” looks like data from a bank file, so the profile isn’t exported. Save it again with other column names.")
                .replace("{text}", &text)
        }
        ExportError::Invalid(_) => gettext("The profile can’t be exported."),
    })
}

/// The name the export suggests for the file of the profile `name`: the
/// name with only letters, digits, spaces and dashes, and `.toml`.
pub fn export_file_name(name: &str) -> String {
    let kept: String =
        name.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' }).take(64).collect();
    let kept = kept.trim().trim_matches('_');
    match kept {
        "" => "import-profile.toml".to_owned(),
        kept => format!("{kept}.toml"),
    }
}

/// What the bank helper's answer to reading a profile file is.
///
/// # Errors
///
/// What to tell the user if it holds no profile.
pub fn read_profile(read: Result<Response, BankFailure>) -> Result<ImportProfile, String> {
    match read {
        Ok(Response::Imported(FileContent::Profile(profile))) if profile.check().is_ok() => Ok(profile),
        Ok(_) => Err(gettext("The bank helper did not respond correctly.")),
        Err(BankFailure::Bank(error)) if error.kind == BankErrorKind::InvalidRequest => {
            log::warn!("Could not read an import profile file: {error}");
            Err(gettext("The file is not an import profile Kontofux can read."))
        }
        Err(failure) => Err(failure.user_message()),
    }
}

impl App {
    /// Adds `profile`, read from a profile file, to the user's profiles,
    /// under a name none of them has; the name it got. `None` while
    /// locked.
    pub fn add_import_profile(&self, profile: ImportProfile) -> Option<String> {
        self.mutate(Change::Hidden, |db| {
            let name = distinct_profile_name(db, &profile.name, None);
            db.add_import_profile(ImportProfile { name: name.clone(), ..profile }, None);
            name
        })
    }

    /// Deletes the user's profile `id`, with the undo of the change; `None`
    /// while locked or if there is no such profile.
    pub fn delete_import_profile(&self, id: u64) -> Option<UndoToken> {
        let found = self.with_database(|db| db.import_profile(id).is_some())?;
        if !found {
            return None;
        }
        let (_, token) = self
            .mutate_with_undo(Change::Hidden, |db| Ok::<_, std::convert::Infallible>(db.remove_import_profile(id)))?
            .ok()?;
        Some(token)
    }
}

/// What the toast says after the profile `name` was deleted.
pub fn deleted_text(name: &str) -> String {
    gettext("Deleted “{name}”").replace("{name}", name)
}

/// What the toast says after a profile file was added as `name`.
pub fn added_text(name: &str) -> String {
    gettext("Added “{name}”").replace("{name}", name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::BankError;
    use kontofux_core::import_profile::{ColumnRole, DateFormat, DateSeparator, NumberFormat, SignRule};
    use kontofux_core::{AccountType, Currency, Money};

    fn profile(header: &[&str]) -> ImportProfile {
        ImportProfile {
            name: "My Bank".into(),
            header: header.iter().map(|cell| (*cell).to_owned()).collect(),
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: DateFormat::DayMonthYear(DateSeparator::Dot),
            number_format: NumberFormat::DecimalComma,
            sign: SignRule::Signed,
            columns: vec![ColumnRole::BookingDate, ColumnRole::Amount],
            status_values: vec![],
            metadata: vec![],
        }
    }

    #[test]
    fn profiles_are_listed_and_exported_only_without_data() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let clean = db.add_import_profile(profile(&["Datum", "Betrag"]), Some(giro));
        let leaky = db.add_import_profile(profile(&["Datum", "DE89370400440532013000"]), None);

        let entries = profile_entries(&db);
        assert_eq!(entries[0].subtitle, "2 columns · Last used for “Giro”");
        assert_eq!(entries[1].subtitle, "2 columns");
        let text = export_text(&db, clean).unwrap();
        assert!(text.contains("name = \"My Bank\""), "{text}");
        let refused = export_text(&db, leaky).unwrap_err();
        assert!(refused.starts_with("“DE89370400440532013000” looks like data"), "{refused}");
        assert_eq!(export_text(&db, 99).unwrap_err(), "The profile no longer exists.");
    }

    #[test]
    fn an_export_s_file_name_is_plain() {
        assert_eq!(export_file_name("Sparkasse Giro"), "Sparkasse Giro.toml");
        assert_eq!(export_file_name("../../etc/passwd"), "etc_passwd.toml");
        assert_eq!(export_file_name("///"), "import-profile.toml");
        assert_eq!(export_file_name(&"x".repeat(300)).len(), 64 + ".toml".len());
    }

    #[test]
    fn only_a_valid_profile_from_the_helper_is_taken() {
        let good = profile(&["Datum", "Betrag"]);
        let answer = |profile: ImportProfile| Ok(Response::Imported(FileContent::Profile(profile)));
        assert_eq!(read_profile(answer(good.clone())), Ok(good.clone()));
        let broken = ImportProfile { columns: vec![ColumnRole::Amount], ..good };
        assert!(read_profile(answer(broken)).is_err(), "columns and header don't match");
        let refused = Err(BankFailure::Bank(BankError::new(BankErrorKind::InvalidRequest, "bad toml")));
        assert_eq!(read_profile(refused).unwrap_err(), "The file is not an import profile Kontofux can read.");
    }
}
