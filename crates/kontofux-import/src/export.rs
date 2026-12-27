/* export.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Writing a profile as a profile file to share ([`crate::profile`] reads
//! it back): structure only, never a value from a file.
//!
//! A profile holds the header's names, the roles, the formats and rules,
//! the labels of preamble rows Kontofux knows, and the status and direction
//! texts with their meanings, and no cell of a booking or a preamble
//! value (`Mapping::to_profile` builds it so). As a second line of defence
//! every text is checked before it is written: one that looks like data
//! (an IBAN, an amount, a date, an e-mail address, a long number) blocks
//! the export, so a header made of a booking's cells (a file without a
//! header row) or a label that is a name and account number never leaves.

use std::fmt::Write as _;

use kontofux_model::import_profile::ProfileError;
use kontofux_model::ImportProfile;

use crate::profile::{
    column_role_name, date_format_name, delimiter_name, encoding_name, number_format_name, preamble_field_name,
    sign_rule_name, status_meaning_name, FORMAT, FORMAT_VERSION,
};
use crate::values;

/// Why a profile can't be exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// It breaks the limits every profile keeps.
    Invalid(ProfileError),
    /// This text of it looks like data from a file: the dialog shows it.
    LooksLikeData(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExportError::Invalid(error) => write!(f, "invalid profile: {error}"),
            ExportError::LooksLikeData(_) => f.write_str("a text of the profile looks like data from a file"),
        }
    }
}

impl std::error::Error for ExportError {}

/// Whether `text` looks like a value from a file rather than a name: it
/// holds an IBAN, an e-mail address or four digits in a row, or is a date
/// or a number.
pub fn looks_like_data(text: &str) -> bool {
    let text = text.trim();
    let digits_in_a_row = text.split(|c: char| !c.is_ascii_digit()).any(|run| run.len() >= 4);
    let email = text.split_once('@').is_some_and(|(name, domain)| !name.is_empty() && domain.contains('.'));
    let today = kontofux_model::Date::new(2000, 1, 1).unwrap_or(kontofux_model::Date::MIN);
    let date = values::date_formats().any(|format| values::parse_date(text, format, today).is_some());
    let number = text.contains(|c: char| c.is_ascii_digit()) && {
        let (comma, point) = values::amount_formats(text);
        comma || point
    };
    digits_in_a_row || email || date || number || values::find_iban(text).is_some()
}

/// `profile` as a profile file: format, name, formats and rules, the
/// header and labels (`[match]`), the direction texts, statuses and
/// preamble fields. Built-in profiles' id, version and sources aren't
/// written: an export is the user's.
///
/// # Errors
///
/// If the profile breaks [`ImportProfile::check`]'s limits, or a text of
/// it [`looks_like_data`].
pub fn export(profile: &ImportProfile) -> Result<String, ExportError> {
    profile.check().map_err(ExportError::Invalid)?;
    if let Some(text) = profile.texts().find(|text| looks_like_data(text)) {
        return Err(ExportError::LooksLikeData(text.to_owned()));
    }
    let mut out = String::new();
    // Writing to a String can't fail.
    let _ = writeln!(out, "format = {}", quoted(FORMAT));
    let _ = writeln!(out, "format_version = {FORMAT_VERSION}");
    let _ = writeln!(out, "name = {}", quoted(&profile.name));
    if let Some(encoding) = profile.encoding {
        let _ = writeln!(out, "encoding = {}", quoted(encoding_name(encoding)));
    }
    if let Some(delimiter) = profile.delimiter {
        let _ = writeln!(out, "delimiter = {}", quoted(delimiter_name(delimiter)));
    }
    let _ = writeln!(out, "date_format = {}", quoted(&date_format_name(profile.date_format)));
    let _ = writeln!(out, "number_format = {}", quoted(number_format_name(profile.number_format)));
    let _ = writeln!(out, "sign = {}", quoted(sign_rule_name(&profile.sign)));
    let roles: Vec<&str> = profile.columns.iter().map(|role| column_role_name(*role)).collect();
    let _ = writeln!(out, "columns = {}", list(roles.iter().copied()));
    let _ = writeln!(out, "\n[match]");
    let _ = writeln!(out, "header = {}", list(profile.header.iter().map(String::as_str)));
    if !profile.preamble_labels.is_empty() {
        let _ = writeln!(out, "preamble_labels = {}", list(profile.preamble_labels.iter().map(String::as_str)));
    }
    if let kontofux_model::import_profile::SignRule::Direction { outgoing, incoming } = &profile.sign {
        let _ = writeln!(out, "\n[direction]");
        let _ = writeln!(out, "outgoing = {}", list(outgoing.iter().map(String::as_str)));
        let _ = writeln!(out, "incoming = {}", list(incoming.iter().map(String::as_str)));
    }
    for status in &profile.status_values {
        let _ = writeln!(out, "\n[[status]]\ntext = {}", quoted(&status.text));
        let _ = writeln!(out, "meaning = {}", quoted(status_meaning_name(status.meaning)));
    }
    for value in &profile.metadata {
        let _ = writeln!(out, "\n[[metadata]]\nlabel = {}", quoted(&value.label));
        let _ = writeln!(out, "field = {}", quoted(preamble_field_name(value.field)));
    }
    Ok(out)
}

/// `text` as a TOML basic string.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<String> = items.map(quoted).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::parse;
    use kontofux_model::import_profile::{
        ColumnRole, DateFormat, DateSeparator, Delimiter, NumberFormat, PreambleField, PreambleValue, SignRule,
        StatusMeaning, StatusValue, TextEncoding,
    };

    fn profile() -> ImportProfile {
        ImportProfile {
            name: "Musterbank \"Giro\" \\ Konto".into(),
            header: ["Buchungstag", "Verwendungszweck", "Betrag (€)", "S/H"].map(String::from).to_vec(),
            preamble_labels: vec!["Kontonummer".into()],
            encoding: Some(TextEncoding::Iso8859_15),
            delimiter: Some(Delimiter::Tab),
            date_format: DateFormat::DayMonthShortYear(DateSeparator::Dot),
            number_format: NumberFormat::DecimalComma,
            sign: SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] },
            columns: vec![ColumnRole::BookingDate, ColumnRole::Purpose, ColumnRole::Amount, ColumnRole::Direction],
            status_values: vec![StatusValue { text: "Vorgemerkt".into(), meaning: StatusMeaning::Pending }],
            metadata: vec![PreambleValue { label: "Kontonummer".into(), field: PreambleField::Iban }],
        }
    }

    #[test]
    fn an_export_reads_back_as_the_same_profile() {
        let written = export(&profile()).unwrap();
        let read = parse(written.as_bytes()).unwrap();
        assert_eq!(read.profile, profile());
        assert_eq!((read.id, read.version, read.sources.len()), (None, None, 0));
        let minimal = ImportProfile {
            encoding: None,
            delimiter: None,
            sign: SignRule::Signed,
            status_values: vec![],
            metadata: vec![],
            preamble_labels: vec![],
            ..profile()
        };
        assert_eq!(parse(export(&minimal).unwrap().as_bytes()).unwrap().profile, minimal);
    }

    #[test]
    fn texts_that_look_like_data_block_the_export() {
        for data in [
            "DE89 3704 0044 0532 0130 00",
            "Konto DE89370400440532013000",
            "erika@example.org",
            "31.12.2026",
            "2026-12-31",
            "-1.234,56",
            "12,50",
            "0532013000",
            "Saldo 2026",
        ] {
            assert!(looks_like_data(data), "{data}");
            let mut header = profile();
            header.header[1] = data.into();
            assert_eq!(export(&header), Err(ExportError::LooksLikeData(data.into())), "{data}");
            let mut label = profile();
            label.preamble_labels[0] = data.into();
            assert!(export(&label).is_err(), "{data}");
        }
        for name in [
            "Betrag (EUR)",
            "Kontonummer/IBAN",
            "BIC (SWIFT-Code)",
            "Zahlungsempfänger*in",
            "Amount (EUR)",
            "S/H",
            "E-Mail",
        ] {
            assert!(!looks_like_data(name), "{name}");
        }
        let invalid = ImportProfile { name: String::new(), ..profile() };
        assert!(matches!(export(&invalid), Err(ExportError::Invalid(_))));
    }
}
