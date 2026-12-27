/* profile.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The profile file format: an [`ImportProfile`] as a TOML file, which
//! people exchange (a profile the user exported) and which the profiles
//! built into Kontofux are written in.
//!
//! ```toml
//! format = "kontofux-import-profile"
//! format_version = 1
//! name = "Musterbank Girokonto"
//! encoding = "windows-1252"        # optional: recognised from the file
//! delimiter = ";"                  # optional: ";", ",", "\t" or "|"
//! date_format = "dd.mm.yyyy"       # also dd.mm.yy, mm/dd/yyyy, yyyy-mm-dd, iso-timestamp, …
//! number_format = "decimal-comma"  # or "decimal-point"
//! sign = "signed"                  # reversed, debit-credit, direction, soll-haben-suffix, amount-plus-fee
//! columns = ["booking-date", "value-date", "counterparty", "purpose", "amount", "currency"]
//!
//! [match]
//! header = ["Buchung", "Valuta", "Auftraggeber/Empfänger", "Verwendungszweck", "Betrag", "Währung"]
//! preamble_labels = ["IBAN", "Kontoname"]
//!
//! [[status]]
//! text = "Vorgemerkt"
//! meaning = "pending"              # booked, pending, skip
//!
//! [[metadata]]
//! label = "IBAN"
//! field = "iban"                   # iban, period, balance
//! ```
//!
//! With `sign = "direction"` a table `[direction]` lists the `outgoing`
//! and `incoming` texts. Built-in profiles also carry `id`, `version`,
//! `verified` ("2026-12") and `sources`.
//!
//! A profile file from elsewhere is untrusted: it is parsed only in the
//! bank helper, at most [`MAX_PROFILE_FILE_LEN`] bytes, against this exact
//! schema (unknown keys are refused), and the profile must keep
//! [`ImportProfile::check`]'s limits.

use kontofux_model::import_profile::{
    ColumnRole, DateFormat, DateSeparator, Delimiter, NumberFormat, PreambleField, PreambleValue, SignRule,
    StatusMeaning, StatusValue, TextEncoding, MAX_TEXT_LEN,
};
use kontofux_model::ImportProfile;
use serde::Deserialize;

/// Largest profile file, in bytes.
pub const MAX_PROFILE_FILE_LEN: usize = 64 << 10;
/// The value of a profile file's `format` key.
pub const FORMAT: &str = "kontofux-import-profile";
/// The newest `format_version` this version reads.
pub const FORMAT_VERSION: u32 = 1;
/// Most `sources` of a built-in profile.
pub const MAX_SOURCES: usize = 16;
/// Longest `id` of a built-in profile, in bytes.
pub const MAX_ID_LEN: usize = 64;

/// A profile read from a profile file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFile {
    /// A built-in profile's id: lowercase letters, digits and `-`.
    pub id: Option<String>,
    /// A built-in profile's version, raised when its bank changed the
    /// format.
    pub version: Option<u32>,
    /// When a built-in profile was last checked against a real file:
    /// (year, month).
    pub verified: Option<(u16, u8)>,
    /// Where a built-in profile's facts come from.
    pub sources: Vec<String>,
    pub profile: ImportProfile,
}

/// Why a profile file can't be read. The detail is for the log: it names
/// the problem and where it is, never the file's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFileError(pub String);

impl std::fmt::Display for ProfileFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProfileFileError {}

fn error(detail: impl Into<String>) -> ProfileFileError {
    ProfileFileError(detail.into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    format: String,
    format_version: u32,
    id: Option<String>,
    name: String,
    version: Option<u32>,
    verified: Option<String>,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(rename = "match")]
    matching: RawMatch,
    encoding: Option<String>,
    delimiter: Option<String>,
    date_format: String,
    number_format: String,
    sign: String,
    direction: Option<RawDirection>,
    columns: Vec<String>,
    #[serde(default)]
    status: Vec<RawStatus>,
    #[serde(default)]
    metadata: Vec<RawMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMatch {
    header: Vec<String>,
    #[serde(default)]
    preamble_labels: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDirection {
    outgoing: Vec<String>,
    incoming: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStatus {
    text: String,
    meaning: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMetadata {
    label: String,
    field: String,
}

/// Reads a profile file.
///
/// # Errors
///
/// If the file is larger than [`MAX_PROFILE_FILE_LEN`], isn't UTF-8 TOML
/// of this schema, is of a newer format version, names an unknown value,
/// or its profile breaks [`ImportProfile::check`]'s limits.
pub fn parse(data: &[u8]) -> Result<ProfileFile, ProfileFileError> {
    if data.len() > MAX_PROFILE_FILE_LEN {
        return Err(error("the profile file is too large"));
    }
    let text = std::str::from_utf8(data).map_err(|_| error("the profile file isn't UTF-8 text"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: RawFile = toml::from_str(text).map_err(|e| {
        // What and where, never the file's text: the message is cut before
        // anything it quotes from the file (a key, a value).
        let message = e.message().lines().next().unwrap_or_default();
        let message = message.split(['`', '\'', '"']).next().unwrap_or_default().trim_end_matches([' ', ',', ':']);
        let at = e.span().map(|span| format!(" (at byte {})", span.start)).unwrap_or_default();
        error(format!("not a profile file: {message}{at}"))
    })?;
    if raw.format != FORMAT {
        return Err(error("not a Kontofux import profile"));
    }
    if raw.format_version == 0 || raw.format_version > FORMAT_VERSION {
        return Err(error(format!("profile file format version {} isn't supported", raw.format_version)));
    }
    let file = convert(raw)?;
    file.profile.check().map_err(|e| error(format!("invalid profile: {e}")))?;
    Ok(file)
}

fn convert(raw: RawFile) -> Result<ProfileFile, ProfileFileError> {
    if let Some(id) = &raw.id {
        let valid = !id.is_empty()
            && id.len() <= MAX_ID_LEN
            && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !id.starts_with('-');
        if !valid {
            return Err(error("invalid profile id"));
        }
    }
    if raw.sources.len() > MAX_SOURCES
        || raw.sources.iter().any(|source| source.len() > MAX_TEXT_LEN || source.chars().any(char::is_control))
    {
        return Err(error("invalid sources"));
    }
    let verified = raw.verified.as_deref().map(year_month).transpose()?;
    let sign = match (raw.sign.as_str(), raw.direction) {
        ("direction", Some(RawDirection { outgoing, incoming })) => SignRule::Direction { outgoing, incoming },
        ("direction", None) => return Err(error("sign \"direction\" needs a [direction] table")),
        (_, Some(_)) => return Err(error("a [direction] table needs sign \"direction\"")),
        (name, None) => sign_rule(name).ok_or_else(|| error("unknown sign rule"))?,
    };
    let columns = raw
        .columns
        .iter()
        .map(|name| column_role(name).ok_or_else(|| error("unknown column role")))
        .collect::<Result<Vec<_>, _>>()?;
    let status_values = raw
        .status
        .into_iter()
        .map(|status| {
            let meaning = status_meaning(&status.meaning).ok_or_else(|| error("unknown status meaning"))?;
            Ok(StatusValue { text: status.text, meaning })
        })
        .collect::<Result<Vec<_>, ProfileFileError>>()?;
    let metadata = raw
        .metadata
        .into_iter()
        .map(|value| {
            let field = preamble_field(&value.field).ok_or_else(|| error("unknown preamble field"))?;
            Ok(PreambleValue { label: value.label, field })
        })
        .collect::<Result<Vec<_>, ProfileFileError>>()?;
    let profile = ImportProfile {
        name: raw.name,
        header: raw.matching.header,
        preamble_labels: raw.matching.preamble_labels,
        encoding: raw
            .encoding
            .as_deref()
            .map(|name| encoding(name).ok_or_else(|| error("unknown encoding")))
            .transpose()?,
        delimiter: raw
            .delimiter
            .as_deref()
            .map(|name| delimiter(name).ok_or_else(|| error("unknown delimiter")))
            .transpose()?,
        date_format: date_format(&raw.date_format).ok_or_else(|| error("unknown date format"))?,
        number_format: number_format(&raw.number_format).ok_or_else(|| error("unknown number format"))?,
        sign,
        columns,
        status_values,
        metadata,
    };
    Ok(ProfileFile { id: raw.id, version: raw.version, verified, sources: raw.sources, profile })
}

/// `"2026-12"` as (2026, 12).
fn year_month(text: &str) -> Result<(u16, u8), ProfileFileError> {
    let invalid = || error("verified isn't a year and month like \"2026-12\"");
    let (year, month) = text.split_once('-').ok_or_else(invalid)?;
    if year.len() != 4 || month.len() != 2 || !(year.bytes().chain(month.bytes())).all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let (year, month) = (year.parse().map_err(|_| invalid())?, month.parse().map_err(|_| invalid())?);
    if !(1..=12).contains(&month) {
        return Err(invalid());
    }
    Ok((year, month))
}

/// The names of the values in a profile file: each pair is a value and its
/// name, read and written the same way.
const ENCODINGS: [(TextEncoding, &str); 5] = [
    (TextEncoding::Utf8, "utf-8"),
    (TextEncoding::Utf16Le, "utf-16le"),
    (TextEncoding::Utf16Be, "utf-16be"),
    (TextEncoding::Windows1252, "windows-1252"),
    (TextEncoding::Iso8859_15, "iso-8859-15"),
];
const DELIMITERS: [(Delimiter, &str); 4] =
    [(Delimiter::Semicolon, ";"), (Delimiter::Comma, ","), (Delimiter::Tab, "\t"), (Delimiter::Pipe, "|")];
const NUMBER_FORMATS: [(NumberFormat, &str); 2] =
    [(NumberFormat::DecimalComma, "decimal-comma"), (NumberFormat::DecimalPoint, "decimal-point")];
const SIGN_RULES: [(SignRule, &str); 5] = [
    (SignRule::Signed, "signed"),
    (SignRule::Reversed, "reversed"),
    (SignRule::DebitCredit, "debit-credit"),
    (SignRule::SollHabenSuffix, "soll-haben-suffix"),
    (SignRule::AmountPlusFee, "amount-plus-fee"),
];
const COLUMN_ROLES: [(ColumnRole, &str); 25] = [
    (ColumnRole::Ignore, "ignore"),
    (ColumnRole::BookingDate, "booking-date"),
    (ColumnRole::ValueDate, "value-date"),
    (ColumnRole::Amount, "amount"),
    (ColumnRole::Debit, "debit"),
    (ColumnRole::Credit, "credit"),
    (ColumnRole::Direction, "direction"),
    (ColumnRole::Currency, "currency"),
    (ColumnRole::Counterparty, "counterparty"),
    (ColumnRole::CounterpartyIban, "counterparty-iban"),
    (ColumnRole::CounterpartyBic, "counterparty-bic"),
    (ColumnRole::Purpose, "purpose"),
    (ColumnRole::BookingText, "booking-text"),
    (ColumnRole::EndToEndReference, "end-to-end-reference"),
    (ColumnRole::MandateReference, "mandate-reference"),
    (ColumnRole::CreditorId, "creditor-id"),
    (ColumnRole::Reference, "reference"),
    (ColumnRole::Status, "status"),
    (ColumnRole::Balance, "balance"),
    (ColumnRole::Fee, "fee"),
    (ColumnRole::OriginalAmount, "original-amount"),
    (ColumnRole::OriginalCurrency, "original-currency"),
    (ColumnRole::CardHolder, "card-holder"),
    (ColumnRole::Payer, "payer"),
    (ColumnRole::Payee, "payee"),
];
const STATUS_MEANINGS: [(StatusMeaning, &str); 3] =
    [(StatusMeaning::Booked, "booked"), (StatusMeaning::Pending, "pending"), (StatusMeaning::Skip, "skip")];
const PREAMBLE_FIELDS: [(PreambleField, &str); 3] =
    [(PreambleField::Iban, "iban"), (PreambleField::Period, "period"), (PreambleField::Balance, "balance")];

fn find<T: Clone>(table: &[(T, &str)], name: &str) -> Option<T> {
    table.iter().find(|(_, known)| *known == name).map(|(value, _)| value.clone())
}

fn name_of<T: PartialEq>(table: &[(T, &'static str)], value: &T) -> &'static str {
    table.iter().find(|(known, _)| known == value).map_or("", |(_, name)| name)
}

fn encoding(name: &str) -> Option<TextEncoding> {
    find(&ENCODINGS, name)
}

fn delimiter(name: &str) -> Option<Delimiter> {
    match name {
        "tab" => Some(Delimiter::Tab),
        name => find(&DELIMITERS, name),
    }
}

fn number_format(name: &str) -> Option<NumberFormat> {
    find(&NUMBER_FORMATS, name)
}

fn sign_rule(name: &str) -> Option<SignRule> {
    find(&SIGN_RULES, name)
}

fn column_role(name: &str) -> Option<ColumnRole> {
    find(&COLUMN_ROLES, name)
}

fn status_meaning(name: &str) -> Option<StatusMeaning> {
    find(&STATUS_MEANINGS, name)
}

fn preamble_field(name: &str) -> Option<PreambleField> {
    find(&PREAMBLE_FIELDS, name)
}

/// `"dd.mm.yyyy"` and the like, or `"iso-timestamp"`.
fn date_format(name: &str) -> Option<DateFormat> {
    if name == "iso-timestamp" {
        return Some(DateFormat::IsoTimestamp);
    }
    let separator = match name.bytes().find(|b| !b.is_ascii_alphabetic())? {
        b'.' => DateSeparator::Dot,
        b'-' => DateSeparator::Dash,
        b'/' => DateSeparator::Slash,
        _ => return None,
    };
    let format = match name.split(['.', '-', '/']).collect::<Vec<_>>().as_slice() {
        ["dd", "mm", "yyyy"] => DateFormat::DayMonthYear(separator),
        ["dd", "mm", "yy"] => DateFormat::DayMonthShortYear(separator),
        ["mm", "dd", "yyyy"] => DateFormat::MonthDayYear(separator),
        ["mm", "dd", "yy"] => DateFormat::MonthDayShortYear(separator),
        ["yyyy", "mm", "dd"] => DateFormat::YearMonthDay(separator),
        _ => return None,
    };
    // One separator throughout.
    (date_format_name(format) == name).then_some(format)
}

/// How a date format is named in a profile file.
pub fn date_format_name(format: DateFormat) -> String {
    let (parts, separator) = match format {
        DateFormat::IsoTimestamp => return "iso-timestamp".to_owned(),
        DateFormat::DayMonthYear(s) => (["dd", "mm", "yyyy"], s),
        DateFormat::DayMonthShortYear(s) => (["dd", "mm", "yy"], s),
        DateFormat::MonthDayYear(s) => (["mm", "dd", "yyyy"], s),
        DateFormat::MonthDayShortYear(s) => (["mm", "dd", "yy"], s),
        DateFormat::YearMonthDay(s) => (["yyyy", "mm", "dd"], s),
    };
    let separator = match separator {
        DateSeparator::Dot => ".",
        DateSeparator::Dash => "-",
        DateSeparator::Slash => "/",
    };
    parts.join(separator)
}

/// How the other values are named in a profile file.
pub fn encoding_name(value: TextEncoding) -> &'static str {
    name_of(&ENCODINGS, &value)
}

pub fn delimiter_name(value: Delimiter) -> &'static str {
    name_of(&DELIMITERS, &value)
}

pub fn number_format_name(value: NumberFormat) -> &'static str {
    name_of(&NUMBER_FORMATS, &value)
}

/// `"direction"` for [`SignRule::Direction`], whose texts go into the
/// `[direction]` table.
pub fn sign_rule_name(value: &SignRule) -> &'static str {
    match value {
        SignRule::Direction { .. } => "direction",
        other => name_of(&SIGN_RULES, other),
    }
}

pub fn column_role_name(value: ColumnRole) -> &'static str {
    name_of(&COLUMN_ROLES, &value)
}

pub fn status_meaning_name(value: StatusMeaning) -> &'static str {
    name_of(&STATUS_MEANINGS, &value)
}

pub fn preamble_field_name(value: PreambleField) -> &'static str {
    name_of(&PREAMBLE_FIELDS, &value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ING_LIKE: &str = r#"
format = "kontofux-import-profile"
format_version = 1
id = "musterbank-giro"
name = "Musterbank Girokonto"
version = 2
verified = "2026-12"
sources = ["Musterbank's help pages"]
encoding = "windows-1252"
delimiter = ";"
date_format = "dd.mm.yyyy"
number_format = "decimal-comma"
sign = "signed"
columns = ["booking-date", "value-date", "counterparty", "purpose", "balance", "ignore", "amount", "currency"]

[match]
header = ["Buchung", "Valuta", "Auftraggeber/Empfänger", "Verwendungszweck", "Saldo", "Währung", "Betrag", "Währung"]
preamble_labels = ["IBAN", "Kontoname"]

[[status]]
text = "Vorgemerkt"
meaning = "pending"

[[metadata]]
label = "IBAN"
field = "iban"
"#;

    #[test]
    fn a_profile_file_is_read_completely() {
        let file = parse(ING_LIKE.as_bytes()).unwrap();
        assert_eq!(file.id.as_deref(), Some("musterbank-giro"));
        assert_eq!((file.version, file.verified), (Some(2), Some((2026, 12))));
        assert_eq!(file.sources, ["Musterbank's help pages"]);
        let profile = file.profile;
        assert_eq!(profile.name, "Musterbank Girokonto");
        assert_eq!(profile.header.len(), 8);
        assert_eq!(profile.header[2], "Auftraggeber/Empfänger");
        assert_eq!(profile.preamble_labels, ["IBAN", "Kontoname"]);
        assert_eq!(profile.encoding, Some(TextEncoding::Windows1252));
        assert_eq!(profile.delimiter, Some(Delimiter::Semicolon));
        assert_eq!(profile.date_format, DateFormat::DayMonthYear(DateSeparator::Dot));
        assert_eq!(profile.number_format, NumberFormat::DecimalComma);
        assert_eq!(profile.sign, SignRule::Signed);
        assert_eq!(profile.columns[0], ColumnRole::BookingDate);
        assert_eq!(profile.columns[6], ColumnRole::Amount);
        assert_eq!(profile.status_values, [StatusValue { text: "Vorgemerkt".into(), meaning: StatusMeaning::Pending }]);
        assert_eq!(profile.metadata, [PreambleValue { label: "IBAN".into(), field: PreambleField::Iban }]);
    }

    /// A user's export has only the profile: no id, version or sources,
    /// and what is recognised from the file may be left out.
    #[test]
    fn a_minimal_profile_file_is_read() {
        let minimal = r#"
format = "kontofux-import-profile"
format_version = 1
name = "Meine Bank"
date_format = "yyyy-mm-dd"
number_format = "decimal-point"
sign = "direction"
columns = ["booking-date", "amount", "direction"]
[match]
header = ["Date", "Amount", "Type"]
[direction]
outgoing = ["DBIT"]
incoming = ["CRDT"]
"#;
        let file = parse(minimal.as_bytes()).unwrap();
        assert_eq!((file.id, file.version, file.verified), (None, None, None));
        let profile = file.profile;
        assert_eq!((profile.encoding, profile.delimiter), (None, None));
        assert_eq!(profile.sign, SignRule::Direction { outgoing: vec!["DBIT".into()], incoming: vec!["CRDT".into()] });
        assert!(profile.preamble_labels.is_empty() && profile.status_values.is_empty());
    }

    #[test]
    fn a_byte_order_mark_is_allowed() {
        let mut data = "\u{feff}".as_bytes().to_vec();
        data.extend_from_slice(ING_LIKE.as_bytes());
        assert!(parse(&data).is_ok());
    }

    fn with(replace: &str, by: &str) -> Result<ProfileFile, ProfileFileError> {
        assert!(ING_LIKE.contains(replace), "{replace}");
        parse(ING_LIKE.replacen(replace, by, 1).as_bytes())
    }

    #[test]
    fn anything_beyond_the_schema_is_refused() {
        for (replace, by) in [
            ("format = \"kontofux-import-profile\"", "format = \"other\""),
            ("format_version = 1", "format_version = 2"),
            ("format_version = 1", "format_version = 0"),
            ("format_version = 1", "format_version = -1"),
            ("format_version = 1\n", ""),
            ("name = \"Musterbank Girokonto\"\n", ""),
            ("sign = \"signed\"", "sign = \"signed\"\nscript = \"rm -rf\""),
            ("sign = \"signed\"", "sign = \"maybe\""),
            ("sign = \"signed\"", "sign = \"direction\""),
            ("encoding = \"windows-1252\"", "encoding = \"ebcdic\""),
            ("delimiter = \";\"", "delimiter = \";;\""),
            ("date_format = \"dd.mm.yyyy\"", "date_format = \"dd.mm/yyyy\""),
            ("date_format = \"dd.mm.yyyy\"", "date_format = \"yyyy\""),
            ("number_format = \"decimal-comma\"", "number_format = \"roman\""),
            ("\"booking-date\", \"value-date\"", "\"booking-date\", \"when\""),
            ("meaning = \"pending\"", "meaning = \"maybe\""),
            ("field = \"iban\"", "field = \"pin\""),
            ("id = \"musterbank-giro\"", "id = \"Muster Bank\""),
            ("id = \"musterbank-giro\"", "id = \"-x\""),
            ("verified = \"2026-12\"", "verified = \"2026-13\""),
            ("verified = \"2026-12\"", "verified = \"December\""),
            ("columns = [\"booking-date\", ", "columns = ["),
            ("name = \"Musterbank Girokonto\"", "name = \"two\\nlines\""),
            ("name = \"Musterbank Girokonto\"", "name = \"\""),
            ("[match]", "[matching]"),
            ("[[status]]", "[[status]]\nextra = 1"),
            ("format_version = 1", "format_version = \"1\""),
        ] {
            assert!(with(replace, by).is_err(), "{replace} → {by}");
        }
    }

    #[test]
    fn a_direction_table_comes_only_with_the_direction_rule() {
        let table = "\n[direction]\noutgoing = [\"S\"]\nincoming = [\"H\"]\n";
        assert!(parse(format!("{ING_LIKE}{table}").as_bytes()).is_err());
        let direction = ING_LIKE.replace("sign = \"signed\"", "sign = \"direction\"");
        let file = parse(format!("{direction}{table}").as_bytes()).unwrap();
        assert_eq!(file.profile.sign, SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] });
    }

    #[test]
    fn large_files_bad_text_and_broken_toml_are_refused() {
        let mut large = ING_LIKE.as_bytes().to_vec();
        large.resize(MAX_PROFILE_FILE_LEN + 1, b' ');
        assert!(parse(&large).unwrap_err().0.contains("too large"));
        let mut latin1 = ING_LIKE.as_bytes().to_vec();
        latin1.push(0xE4);
        assert!(parse(&latin1).is_err());
        assert!(parse(b"[match\nheader = ").is_err());
        assert!(parse(b"").is_err());
    }

    /// The log gets what is wrong and where, not the file's text.
    #[test]
    fn errors_dont_quote_the_file() {
        let secret = "DE02120300000000202051";
        let error = with("sign = \"signed\"", &format!("sign = \"signed\"\n{secret} = 1")).unwrap_err();
        assert!(!error.0.contains(secret), "{}", error.0);
        assert!(!error.0.contains('\n'));
        assert!(error.0.contains("unknown field"), "{}", error.0);
        let value = with("name = \"Musterbank Girokonto\"", &format!("name = {secret}")).unwrap_err();
        assert!(!value.0.contains(secret), "{}", value.0);
    }

    #[test]
    fn every_value_is_read_by_the_name_it_is_written_with() {
        for (value, name) in ENCODINGS {
            assert_eq!((encoding(name), encoding_name(value)), (Some(value), name));
        }
        for (value, name) in DELIMITERS {
            assert_eq!((delimiter(name), delimiter_name(value)), (Some(value), name));
        }
        assert_eq!(delimiter("tab"), Some(Delimiter::Tab));
        for (value, name) in NUMBER_FORMATS {
            assert_eq!((number_format(name), number_format_name(value)), (Some(value), name));
        }
        for (value, name) in SIGN_RULES {
            assert_eq!(sign_rule_name(&value), name);
            assert_eq!(sign_rule(name), Some(value));
        }
        for (value, name) in COLUMN_ROLES {
            assert_eq!((column_role(name), column_role_name(value)), (Some(value), name));
        }
        for (value, name) in STATUS_MEANINGS {
            assert_eq!((status_meaning(name), status_meaning_name(value)), (Some(value), name));
        }
        for (value, name) in PREAMBLE_FIELDS {
            assert_eq!((preamble_field(name), preamble_field_name(value)), (Some(value), name));
        }
        let separators = [DateSeparator::Dot, DateSeparator::Dash, DateSeparator::Slash];
        for separator in separators {
            for format in [
                DateFormat::DayMonthYear(separator),
                DateFormat::DayMonthShortYear(separator),
                DateFormat::MonthDayYear(separator),
                DateFormat::MonthDayShortYear(separator),
                DateFormat::YearMonthDay(separator),
                DateFormat::IsoTimestamp,
            ] {
                assert_eq!(date_format(&date_format_name(format)), Some(format), "{format:?}");
            }
        }
        assert_eq!(date_format_name(DateFormat::MonthDayShortYear(DateSeparator::Slash)), "mm/dd/yy");
    }

    /// No two values share a name.
    #[test]
    fn names_are_unique() {
        let names: Vec<&str> = COLUMN_ROLES.iter().map(|(_, name)| *name).collect();
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len());
    }
}
