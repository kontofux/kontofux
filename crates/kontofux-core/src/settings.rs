/* settings.rs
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

// Application-wide user preferences (language, number and date formats), stored
// as plain, unencrypted XML alongside the database file. Unlike the
// database these aren't secret and don't need a password to read or
// change, so they're persisted completely independently of the database
// session, and can be read/written directly on the main thread (no slow
// key derivation involved, unlike the database).

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::de::{DeserializeOwned, IntoDeserializer};
use serde::{Deserialize, Deserializer, Serialize};

use crate::fs_atomic::{self, write_atomically};
use crate::{Money, NumberFormat};

/// The language of the user interface.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// The desktop's language (the locale's), English where Kontofux has no
    /// translation for it.
    #[default]
    System,
    English,
    German,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecimalSeparator {
    #[default]
    Comma,
    Period,
}

impl DecimalSeparator {
    pub const fn as_char(self) -> char {
        match self {
            DecimalSeparator::Comma => ',',
            DecimalSeparator::Period => '.',
        }
    }

    /// The other one, which groups thousands when this one separates the
    /// decimals.
    pub const fn other(self) -> Self {
        match self {
            DecimalSeparator::Comma => DecimalSeparator::Period,
            DecimalSeparator::Period => DecimalSeparator::Comma,
        }
    }
}

/// How a date in numbers is shown and typed: the order of day, month and
/// year, and what separates them. Only for people: files, the bank and
/// everything else machines read have formats of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateStyle {
    /// 31.12.2026
    #[serde(rename = "dd.mm.yyyy")]
    DayMonthYearDots,
    /// 31/12/2026
    #[serde(rename = "dd/mm/yyyy")]
    DayMonthYearSlashes,
    /// 31-12-2026
    #[serde(rename = "dd-mm-yyyy")]
    DayMonthYearDashes,
    /// 12/31/2026
    #[serde(rename = "mm/dd/yyyy")]
    MonthDayYear,
    /// 2026-12-31 (ISO 8601)
    #[serde(rename = "yyyy-mm-dd")]
    YearMonthDay,
}

impl DateStyle {
    /// Every choice, in the order of the dropdown.
    pub const ALL: [DateStyle; 5] = [
        DateStyle::DayMonthYearDots,
        DateStyle::DayMonthYearSlashes,
        DateStyle::DayMonthYearDashes,
        DateStyle::MonthDayYear,
        DateStyle::YearMonthDay,
    ];
}

/// How long Kontofux may go unused before it locks the database again.
/// Locking on a screen lock or suspend is independent of this.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoLock {
    #[serde(rename = "never")]
    Never,
    #[serde(rename = "5-minutes")]
    After5Minutes,
    #[default]
    #[serde(rename = "15-minutes")]
    After15Minutes,
    #[serde(rename = "30-minutes")]
    After30Minutes,
    #[serde(rename = "1-hour")]
    After1Hour,
}

impl AutoLock {
    /// Every choice, shortest first (`Never` last).
    pub const ALL: [AutoLock; 5] = [
        AutoLock::After5Minutes,
        AutoLock::After15Minutes,
        AutoLock::After30Minutes,
        AutoLock::After1Hour,
        AutoLock::Never,
    ];

    /// The inactivity after which to lock; `None` for [`AutoLock::Never`].
    pub const fn timeout(self) -> Option<Duration> {
        match self {
            AutoLock::Never => None,
            AutoLock::After5Minutes => Some(Duration::from_secs(5 * 60)),
            AutoLock::After15Minutes => Some(Duration::from_secs(15 * 60)),
            AutoLock::After30Minutes => Some(Duration::from_secs(30 * 60)),
            AutoLock::After1Hour => Some(Duration::from_secs(60 * 60)),
        }
    }
}

/// Which colours mark meaning (negative amounts and spending, income,
/// warnings, categories).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorPalette {
    /// The desktop's: red for negative and over, green for positive.
    #[default]
    #[serde(rename = "standard")]
    Standard,
    /// Safe with red-green colour blindness (protanopia, deuteranopia):
    /// orange-red for negative and over, blue for positive.
    #[serde(rename = "red-green-safe")]
    RedGreenSafe,
}

/// User-configurable preferences, persisted as plain XML at
/// `settings.xml` in the app-data directory chosen by the frontend (see
/// `save`/`load_or_create`).
/// How the chipTAN flicker code is shown. Users adjust it until their TAN
/// generator reads it reliably, so it is remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", from = "LenientFlickerSettings")]
pub struct FlickerSettings {
    /// Width of the flicker graphic in logical pixels, matching the
    /// distance of the TAN generator's markers.
    pub width: u32,
    /// Images per second (each half-byte takes two).
    pub frames_per_second: u32,
}

impl FlickerSettings {
    pub const MIN_WIDTH: u32 = 160;
    pub const MAX_WIDTH: u32 = 520;
    pub const MIN_FRAMES_PER_SECOND: u32 = 4;
    pub const MAX_FRAMES_PER_SECOND: u32 = 40;

    /// The settings with every value moved into its range (a hand-edited
    /// settings file can hold anything).
    pub fn clamped(self) -> Self {
        Self {
            width: self.width.clamp(Self::MIN_WIDTH, Self::MAX_WIDTH),
            frames_per_second: self.frames_per_second.clamp(Self::MIN_FRAMES_PER_SECOND, Self::MAX_FRAMES_PER_SECOND),
        }
    }
}

impl Default for FlickerSettings {
    fn default() -> Self {
        Self { width: 260, frames_per_second: 12 }
    }
}

/// How often the automatic backup is made: at the first save after this
/// much time since the last one (see `BackupSettings`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupInterval {
    #[default]
    Daily,
    Weekly,
}

impl BackupInterval {
    /// Every choice, in the order of the dropdown.
    pub const ALL: [BackupInterval; 2] = [BackupInterval::Daily, BackupInterval::Weekly];

    /// The least time between two automatic backups: a little less than a
    /// day (or week), so that the backup at the start of each day's work
    /// isn't skipped because the last one was made later in the day.
    pub const fn min_gap(self) -> Duration {
        match self {
            BackupInterval::Daily => Duration::from_secs(20 * 3600),
            BackupInterval::Weekly => Duration::from_secs(6 * 86_400 + 20 * 3600),
        }
    }
}

/// The automatic backups of the database (in `backups/` next to it).
/// Added in 0.0.6: older settings files have no such element and read as
/// the defaults; an older build ignores it (and drops it on its next save).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", from = "LenientBackupSettings")]
pub struct BackupSettings {
    /// Whether backups are made automatically: the daily (or weekly) one
    /// and those before risky changes (imports, deletions, password
    /// changes).
    pub automatic: bool,
    pub interval: BackupInterval,
    /// How many automatic backups are kept ([`Self::MIN_KEEP`] …
    /// [`Self::MAX_KEEP`]).
    pub keep: u8,
}

impl BackupSettings {
    pub const MIN_KEEP: u8 = 2;
    pub const MAX_KEEP: u8 = 50;

    /// The settings with every value moved into its range (a hand-edited
    /// settings file can hold anything).
    pub fn clamped(self) -> Self {
        Self { keep: self.keep.clamp(Self::MIN_KEEP, Self::MAX_KEEP), ..self }
    }
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self { automatic: true, interval: BackupInterval::default(), keep: 10 }
    }
}

/// [`FlickerSettings`] as the file has them: a value that is no number
/// reads as its default (one bad element must not cost the user every other
/// preference, see [`Settings`]); out of range is clamped when loaded.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "kebab-case")]
struct LenientFlickerSettings {
    width: Option<String>,
    frames_per_second: Option<String>,
}

impl From<LenientFlickerSettings> for FlickerSettings {
    fn from(read: LenientFlickerSettings) -> Self {
        let default = FlickerSettings::default();
        FlickerSettings {
            width: saturating_number(read.width.as_deref()).unwrap_or(default.width),
            frames_per_second: saturating_number(read.frames_per_second.as_deref())
                .unwrap_or(default.frames_per_second),
        }
    }
}

/// [`BackupSettings`] as the file has them: a value this build can't read
/// reads as its default (as for [`LenientFlickerSettings`]).
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "kebab-case")]
struct LenientBackupSettings {
    automatic: Option<String>,
    interval: Option<String>,
    keep: Option<String>,
}

impl From<LenientBackupSettings> for BackupSettings {
    fn from(read: LenientBackupSettings) -> Self {
        let default = BackupSettings::default();
        BackupSettings {
            automatic: read.automatic.as_deref().and_then(boolean).unwrap_or(default.automatic),
            interval: read.interval.as_deref().and_then(named).unwrap_or(default.interval),
            keep: saturating_number(read.keep.as_deref()).unwrap_or(default.keep),
        }
    }
}

/// A whole number, `None` if `text` is none; beyond `T`'s range the
/// nearest value it has (the settings clamp it further).
fn saturating_number<T: TryFrom<u64> + Bounded>(text: Option<&str>) -> Option<T> {
    let text = text?.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if negative {
        return Some(T::MIN);
    }
    // Only digits: too large for u64 is the only failure left.
    Some(digits.parse::<u64>().ok().and_then(|number| T::try_from(number).ok()).unwrap_or(T::MAX))
}

/// The unsigned integers [`saturating_number`] reads.
trait Bounded {
    const MIN: Self;
    const MAX: Self;
}

impl Bounded for u8 {
    const MIN: Self = u8::MIN;
    const MAX: Self = u8::MAX;
}

impl Bounded for u32 {
    const MIN: Self = u32::MIN;
    const MAX: Self = u32::MAX;
}

/// `true`/`false` (as written) or `1`/`0`.
fn boolean(text: &str) -> Option<bool> {
    match text.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// The unit enum value named `name`; `None` for a name this build doesn't
/// know.
fn named<T: DeserializeOwned>(name: &str) -> Option<T> {
    let name: serde::de::value::StrDeserializer<'_, serde::de::value::Error> = name.trim().into_deserializer();
    T::deserialize(name).ok()
}

/// A missing element reads as its default, and an enum value this build
/// doesn't know (from a newer build, or a typo) as that field's default:
/// one bad element must not cost the user every other preference. Elements
/// this build doesn't know are ignored, such as those of settings that were
/// removed (`fints-product-id`: the FinTS product registration is built
/// into the banking backend now); the next save drops them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename = "settings", rename_all = "kebab-case")]
pub struct Settings {
    #[serde(deserialize_with = "or_default")]
    pub language: Language,
    pub thousands_separator_enabled: bool,
    #[serde(deserialize_with = "or_default")]
    pub decimal_separator: DecimalSeparator,
    /// `None`: as the system writes dates. Added in 0.0.9, and written only
    /// if chosen; an older build ignores it (and drops it on its next save).
    #[serde(deserialize_with = "known_or_none", skip_serializing_if = "Option::is_none")]
    pub date_style: Option<DateStyle>,
    pub flicker: FlickerSettings,
    #[serde(deserialize_with = "or_default")]
    pub auto_lock: AutoLock,
    #[serde(deserialize_with = "or_default")]
    pub color_palette: ColorPalette,
    pub backups: BackupSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: Language::default(),
            thousands_separator_enabled: true,
            decimal_separator: DecimalSeparator::default(),
            date_style: None,
            flicker: FlickerSettings::default(),
            auto_lock: AutoLock::default(),
            color_palette: ColorPalette::default(),
            backups: BackupSettings::default(),
        }
    }
}

/// Reads a unit enum from its name, or its default for a name this build
/// doesn't know.
fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(deserializer: D) -> Result<T, D::Error> {
    let name = String::deserialize(deserializer)?;
    let name: serde::de::value::StrDeserializer<'_, serde::de::value::Error> = name.as_str().into_deserializer();
    Ok(T::deserialize(name).unwrap_or_default())
}

/// Reads a unit enum from its name; `None` for a name this build doesn't
/// know.
fn known_or_none<'de, D: Deserializer<'de>, T: DeserializeOwned>(deserializer: D) -> Result<Option<T>, D::Error> {
    Ok(named(&String::deserialize(deserializer)?))
}

/// Why settings could not be read or written.
#[derive(Debug)]
pub enum SettingsError {
    /// Reading or writing the file failed (possibly only for now).
    Io(io::Error),
    /// The file is not settings this build can read.
    Parse(String),
    /// The file is larger than any settings file.
    TooLarge,
    /// The settings could not be encoded (not expected to happen).
    Encode(String),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsError::Io(e) => write!(f, "settings file error: {e}"),
            SettingsError::Parse(e) => write!(f, "settings file is not readable: {e}"),
            SettingsError::TooLarge => write!(f, "settings file is too large (over {MAX_SETTINGS_LEN} bytes)"),
            SettingsError::Encode(e) => write!(f, "failed to encode the settings: {e}"),
        }
    }
}

impl std::error::Error for SettingsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SettingsError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Settings {
    /// How amounts are shown and read in the user interface.
    pub fn number_format(&self) -> NumberFormat {
        NumberFormat::new(self.decimal_separator, self.thousands_separator_enabled)
    }

    /// `amount` written in [`Self::number_format`], see
    /// [`NumberFormat::format_amount`].
    pub fn format_money(&self, amount: Money) -> String {
        self.number_format().format_amount(amount)
    }
}

/// A settings temp file younger than this may belong to a write in flight
/// (another instance starting up while one runs: settings are not under
/// the database's lock), so it is not yet removed as a leftover.
const TEMP_FILE_GRACE: Duration = Duration::from_secs(3600);

/// Loads settings from `path`, creating the file with default settings
/// first if it doesn't exist yet. Removes leftover temp files of
/// interrupted writes first (best effort).
pub(crate) fn load_or_create(path: &Path) -> Result<Settings, SettingsError> {
    if let Some(cutoff) = SystemTime::now().checked_sub(TEMP_FILE_GRACE) {
        let _ = fs_atomic::remove_stale_temp_files(path, Some(cutoff));
    }
    match load(path) {
        Err(SettingsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            let settings = Settings::default();
            save(path, &settings)?;
            Ok(settings)
        }
        result => result,
    }
}

/// Largest settings file that is read. Real ones are a few hundred bytes;
/// anything near this is not a settings file and isn't read into memory.
pub(crate) const MAX_SETTINGS_LEN: usize = 64 << 10;

pub(crate) fn load(path: &Path) -> Result<Settings, SettingsError> {
    let file = fs::File::open(path).map_err(SettingsError::Io)?;
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_LEN as u64 + 1).read_to_end(&mut bytes).map_err(SettingsError::Io)?;
    if bytes.len() > MAX_SETTINGS_LEN {
        return Err(SettingsError::TooLarge);
    }
    let xml = String::from_utf8(bytes).map_err(|e| SettingsError::Parse(e.to_string()))?;
    let settings: Settings = quick_xml::de::from_str(&xml).map_err(|e| SettingsError::Parse(e.to_string()))?;
    Ok(Settings { flicker: settings.flicker.clamped(), backups: settings.backups.clamped(), ..settings })
}

pub(crate) fn save(path: &Path, settings: &Settings) -> Result<(), SettingsError> {
    let body = quick_xml::se::to_string(settings).map_err(|e| SettingsError::Encode(e.to_string()))?;
    let xml = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{body}\n");

    write_atomically(path, xml.as_bytes()).map_err(SettingsError::Io)
}

/// Renames `path` to `<path>.broken`, replacing an older one.
pub(crate) fn set_aside(path: &Path) -> Result<PathBuf, SettingsError> {
    let mut name = OsString::from(path.as_os_str());
    name.push(".broken");
    let broken = PathBuf::from(name);
    fs::rename(path, &broken).map_err(SettingsError::Io)?;
    Ok(broken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(thousands_separator_enabled: bool, decimal_separator: DecimalSeparator) -> Settings {
        Settings { thousands_separator_enabled, decimal_separator, ..Settings::default() }
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, crate::Currency::EUR)
    }

    #[test]
    fn format_money_uses_comma_decimal_and_period_thousands_by_default() {
        assert_eq!(Settings::default().format_money(eur(1_234_357)), "12.343,57");
    }

    #[test]
    fn format_money_uses_period_decimal_and_comma_thousands() {
        assert_eq!(settings(true, DecimalSeparator::Period).format_money(eur(1_234_357)), "12,343.57");
    }

    #[test]
    fn format_money_omits_grouping_when_thousands_separator_is_disabled() {
        assert_eq!(settings(false, DecimalSeparator::Comma).format_money(eur(1_234_357)), "12343,57");
        assert_eq!(settings(false, DecimalSeparator::Period).format_money(eur(1_234_357)), "12343.57");
    }

    #[test]
    fn format_money_keeps_the_sign_outside_the_digit_grouping() {
        let s = Settings::default();
        assert_eq!(s.format_money(eur(-43_210)), "-432,10");
        assert_eq!(s.format_money(eur(-1_234_357)), "-12.343,57");
        assert_eq!(s.format_money(eur(-5)), "-0,05");
    }

    #[test]
    fn format_money_does_not_group_three_digits_or_fewer() {
        let s = Settings::default();
        assert_eq!(s.format_money(eur(99_999)), "999,99");
        assert_eq!(s.format_money(eur(0)), "0,00");
    }

    #[test]
    fn format_money_groups_every_three_digits_for_larger_numbers() {
        let s = Settings::default();
        assert_eq!(s.format_money(eur(100_000)), "1.000,00");
        assert_eq!(s.format_money(eur(123_456_789)), "1.234.567,89");
        assert_eq!(s.format_money(eur(i64::MIN)), "-92.233.720.368.547.758,08");
    }

    #[test]
    fn format_money_uses_the_currency_exponent() {
        let s = Settings::default();
        let money = |minor, code| Money::from_minor(minor, crate::Currency::new(code).unwrap());
        assert_eq!(s.format_money(money(1_234_567, "JPY")), "1.234.567");
        assert_eq!(s.format_money(money(-12_346, "KWD")), "-12,346");
        assert_eq!(s.format_money(money(5, "KWD")), "0,005");
    }

    use crate::test_util::TempDir;

    #[test]
    fn defaults_are_the_system_language_thousands_separator_on_and_comma_decimal() {
        let settings = Settings::default();

        assert_eq!(settings.language, Language::System);
        assert!(settings.thousands_separator_enabled);
        assert_eq!(settings.decimal_separator, DecimalSeparator::Comma);
    }

    #[test]
    fn load_or_create_seeds_defaults_when_the_file_does_not_exist_yet() {
        let dir = TempDir::new("settings-seed");
        let path = dir.join("settings.xml");

        let settings = load_or_create(&path).unwrap();

        assert_eq!(settings, Settings::default());
        assert!(path.exists());
    }

    #[test]
    fn load_or_create_loads_the_existing_file_instead_of_overwriting_it() {
        let dir = TempDir::new("settings-existing");
        let path = dir.join("settings.xml");

        let custom = Settings {
            language: Language::German,
            thousands_separator_enabled: false,
            decimal_separator: DecimalSeparator::Period,
            date_style: Some(DateStyle::MonthDayYear),
            flicker: FlickerSettings::default(),
            auto_lock: AutoLock::Never,
            color_palette: ColorPalette::default(),
            backups: BackupSettings { automatic: false, interval: BackupInterval::Weekly, keep: 3 },
        };
        save(&path, &custom).unwrap();

        let loaded = load_or_create(&path).unwrap();

        assert_eq!(loaded, custom);
    }

    #[test]
    fn save_then_load_round_trips_every_field() {
        let dir = TempDir::new("settings-round-trip");
        let path = dir.join("settings.xml");

        let settings = Settings {
            language: Language::German,
            thousands_separator_enabled: false,
            decimal_separator: DecimalSeparator::Period,
            date_style: Some(DateStyle::DayMonthYearDots),
            flicker: FlickerSettings { width: 300, frames_per_second: 20 },
            auto_lock: AutoLock::After1Hour,
            color_palette: ColorPalette::RedGreenSafe,
            backups: BackupSettings { automatic: false, interval: BackupInterval::Weekly, keep: 50 },
        };
        save(&path, &settings).unwrap();

        assert_eq!(load(&path).unwrap(), settings);
        assert!(fs::read_to_string(&path).unwrap().contains("<auto-lock>1-hour</auto-lock>"));
        assert!(fs::read_to_string(&path).unwrap().contains("<color-palette>red-green-safe</color-palette>"));
    }

    #[test]
    fn the_colour_palette_defaults_to_standard_and_an_unknown_value_reads_as_the_default() {
        let dir = TempDir::new("settings-color-palette");
        let path = dir.join("settings.xml");
        let base = "<settings><language>english</language>";
        fs::write(&path, format!("{base}</settings>")).unwrap();
        assert_eq!(load(&path).unwrap().color_palette, ColorPalette::Standard);
        fs::write(&path, format!("{base}<color-palette>sepia</color-palette></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().color_palette, ColorPalette::Standard);
        fs::write(&path, format!("{base}<color-palette>red-green-safe</color-palette></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().color_palette, ColorPalette::RedGreenSafe);
    }

    /// Added in 0.0.9: older files have no `date-style`, and none is written
    /// while the system's applies; a value this build doesn't know is the
    /// system's too and costs nothing else.
    #[test]
    fn the_date_style_is_an_optional_element() {
        let dir = TempDir::new("settings-date-style");
        let path = dir.join("settings.xml");
        let base = "<settings><language>german</language><auto-lock>never</auto-lock>";
        fs::write(&path, format!("{base}</settings>")).unwrap();
        let old = load(&path).unwrap();
        assert_eq!((old.date_style, old.auto_lock), (None, AutoLock::Never));
        save(&path, &old).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("date-style"));

        for unknown in ["dd. month yyyy", "system", "", " "] {
            fs::write(&path, format!("{base}<date-style>{unknown}</date-style></settings>")).unwrap();
            assert_eq!(load(&path).unwrap(), old, "{unknown:?}");
        }

        let names = ["dd.mm.yyyy", "dd/mm/yyyy", "dd-mm-yyyy", "mm/dd/yyyy", "yyyy-mm-dd"];
        for (style, name) in DateStyle::ALL.into_iter().zip(names) {
            let chosen = Settings { date_style: Some(style), ..old };
            save(&path, &chosen).unwrap();
            assert!(fs::read_to_string(&path).unwrap().contains(&format!("<date-style>{name}</date-style>")));
            assert_eq!(load(&path).unwrap(), chosen);
        }
    }

    /// Settings files of earlier builds may hold the FinTS product
    /// registration the user entered, valid or not: they still load, the
    /// number is ignored, and the next save drops it.
    #[test]
    fn a_removed_product_registration_is_ignored_and_dropped_on_save() {
        let dir = TempDir::new("settings-product-id");
        let path = dir.join("settings.xml");
        for value in ["ABC123DEF456", "not valid!", ""] {
            fs::write(
                &path,
                format!(
                    "<settings><language>german</language><thousands-separator-enabled>false</thousands-separator-enabled>\
                     <decimal-separator>period</decimal-separator><fints-product-id>{value}</fints-product-id>\
                     <flicker><width>300</width><frames-per-second>20</frames-per-second></flicker>\
                     <auto-lock>1-hour</auto-lock><color-palette>red-green-safe</color-palette></settings>"
                ),
            )
            .unwrap();

            let loaded = load_or_create(&path).unwrap();

            assert_eq!(
                loaded,
                Settings {
                    language: Language::German,
                    thousands_separator_enabled: false,
                    decimal_separator: DecimalSeparator::Period,
                    date_style: None,
                    flicker: FlickerSettings { width: 300, frames_per_second: 20 },
                    auto_lock: AutoLock::After1Hour,
                    color_palette: ColorPalette::RedGreenSafe,
                    backups: BackupSettings::default(),
                },
                "{value}"
            );
            save(&path, &loaded).unwrap();
            assert!(!fs::read_to_string(&path).unwrap().contains("fints-product-id"));
        }
    }

    #[test]
    fn auto_lock_defaults_to_15_minutes_and_an_unknown_value_reads_as_the_default() {
        let dir = TempDir::new("settings-auto-lock");
        let path = dir.join("settings.xml");
        let base = "<settings><language>english</language>";
        fs::write(&path, format!("{base}</settings>")).unwrap();
        assert_eq!(load(&path).unwrap().auto_lock, AutoLock::After15Minutes);
        fs::write(&path, format!("{base}<auto-lock>2-days</auto-lock></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().auto_lock, AutoLock::After15Minutes);
        fs::write(&path, format!("{base}<auto-lock>never</auto-lock></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().auto_lock, AutoLock::Never);
        assert_eq!(AutoLock::Never.timeout(), None);
        assert_eq!(AutoLock::After5Minutes.timeout(), Some(Duration::from_secs(300)));
    }

    #[test]
    fn flicker_settings_default_when_missing_and_are_kept_in_range() {
        let dir = TempDir::new("settings-flicker");
        let path = dir.join("settings.xml");
        let base = "<settings><language>english</language><thousands-separator-enabled>true</thousands-separator-enabled><decimal-separator>comma</decimal-separator>";
        fs::write(&path, format!("{base}</settings>")).unwrap();
        assert_eq!(load(&path).unwrap().flicker, FlickerSettings::default());

        let flicker = "<flicker><width>5000</width><frames-per-second>0</frames-per-second></flicker>";
        fs::write(&path, format!("{base}{flicker}</settings>")).unwrap();
        let loaded = load(&path).unwrap().flicker;
        assert_eq!(loaded.width, FlickerSettings::MAX_WIDTH);
        assert_eq!(loaded.frames_per_second, FlickerSettings::MIN_FRAMES_PER_SECOND);

        // Values that are no numbers, or beyond any range, cost nothing else.
        let odd =
            "<flicker><width>wide</width><frames-per-second>99999999999999999999999</frames-per-second></flicker>";
        fs::write(&path, format!("{base}{odd}<auto-lock>never</auto-lock></settings>")).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.flicker.width, FlickerSettings::default().width);
        assert_eq!(loaded.flicker.frames_per_second, FlickerSettings::MAX_FRAMES_PER_SECOND);
        assert_eq!(loaded.auto_lock, AutoLock::Never, "the rest is read");
        fs::write(&path, format!("{base}<flicker><width>-5</width></flicker></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().flicker.width, FlickerSettings::MIN_WIDTH);
    }

    /// Settings files from before 0.0.6 have no `backups` element: the
    /// defaults (automatic, daily, 10 kept); a partial or out-of-range one
    /// keeps what it can.
    #[test]
    fn backup_settings_default_when_missing_and_are_kept_in_range() {
        let dir = TempDir::new("settings-backups");
        let path = dir.join("settings.xml");
        let base = "<settings><language>english</language><auto-lock>never</auto-lock>";
        fs::write(&path, format!("{base}</settings>")).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.backups, BackupSettings { automatic: true, interval: BackupInterval::Daily, keep: 10 });
        assert_eq!(loaded.auto_lock, AutoLock::Never, "the rest is read");

        fs::write(&path, format!("{base}<backups><automatic>false</automatic></backups></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().backups, BackupSettings { automatic: false, ..BackupSettings::default() });

        let odd = "<backups><interval>hourly</interval><keep>200</keep></backups>";
        fs::write(&path, format!("{base}{odd}</settings>")).unwrap();
        let backups = load(&path).unwrap().backups;
        assert_eq!((backups.interval, backups.keep), (BackupInterval::Daily, BackupSettings::MAX_KEEP));
        fs::write(&path, format!("{base}<backups><keep>0</keep></backups></settings>")).unwrap();
        assert_eq!(load(&path).unwrap().backups.keep, BackupSettings::MIN_KEEP);

        // One value this build can't read costs only that value.
        let odd = "<backups><automatic>yes</automatic><keep>300</keep></backups>";
        fs::write(&path, format!("{base}{odd}</settings>")).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.backups, BackupSettings { keep: BackupSettings::MAX_KEEP, ..BackupSettings::default() });
        assert_eq!(loaded.auto_lock, AutoLock::Never, "the rest is read");
        let odd = "<backups><automatic>0</automatic><keep>many</keep></backups>";
        fs::write(&path, format!("{base}{odd}</settings>")).unwrap();
        assert_eq!(load(&path).unwrap().backups, BackupSettings { automatic: false, ..BackupSettings::default() });
        assert_eq!(BackupSettings::default().clamped(), BackupSettings::default());
    }

    #[test]
    fn a_weekly_backup_waits_longer_than_a_daily_one_and_both_less_than_their_period() {
        assert!(BackupInterval::Daily.min_gap() < Duration::from_secs(86_400));
        assert!(BackupInterval::Weekly.min_gap() < Duration::from_secs(7 * 86_400));
        assert!(BackupInterval::Weekly.min_gap() > Duration::from_secs(6 * 86_400));
    }

    #[test]
    fn the_default_flicker_settings_are_in_range() {
        let default = FlickerSettings::default();
        assert_eq!(default.clamped(), default);
    }

    #[test]
    fn saved_file_is_readable_plain_xml() {
        let dir = TempDir::new("settings-plain-text");
        let path = dir.join("settings.xml");
        save(&path, &Settings::default()).unwrap();

        let xml = fs::read_to_string(&path).unwrap();

        assert!(xml.contains("<language>system</language>"));
        assert!(xml.contains("<thousands-separator-enabled>true</thousands-separator-enabled>"));
        assert!(xml.contains("<decimal-separator>comma</decimal-separator>"));
    }

    #[test]
    fn load_rejects_a_corrupted_file() {
        let dir = TempDir::new("settings-corrupt");
        let path = dir.join("settings.xml");
        fs::write(&path, b"not valid xml at all").unwrap();

        assert!(load(&path).is_err());
    }

    #[test]
    fn load_or_create_rejects_a_corrupted_file_rather_than_silently_replacing_it() {
        let dir = TempDir::new("settings-corrupt-load-or-create");
        let path = dir.join("settings.xml");
        fs::write(&path, b"not valid xml at all").unwrap();

        assert!(matches!(load_or_create(&path), Err(SettingsError::Parse(_))));
        assert_eq!(fs::read(&path).unwrap(), b"not valid xml at all");
    }

    #[test]
    fn missing_elements_take_their_defaults_individually() {
        let dir = TempDir::new("settings-partial");
        let path = dir.join("settings.xml");
        fs::write(&path, "<settings><auto-lock>never</auto-lock></settings>").unwrap();

        let loaded = load(&path).unwrap();

        assert_eq!(loaded.auto_lock, AutoLock::Never);
        assert_eq!(Settings { auto_lock: AutoLock::default(), ..loaded }, Settings::default());
    }

    #[test]
    fn an_unknown_enum_value_falls_back_to_its_default_and_keeps_the_rest() {
        let dir = TempDir::new("settings-unknown-value");
        let path = dir.join("settings.xml");
        fs::write(
            &path,
            "<settings><language>klingon</language><decimal-separator>period</decimal-separator>\
             <thousands-separator-enabled>false</thousands-separator-enabled></settings>",
        )
        .unwrap();

        let loaded = load(&path).unwrap();

        assert_eq!(loaded.language, Language::System);
        assert_eq!(loaded.decimal_separator, DecimalSeparator::Period);
        assert!(!loaded.thousands_separator_enabled);
        fs::write(&path, "<settings><decimal-separator>semicolon</decimal-separator></settings>").unwrap();
        assert_eq!(load(&path).unwrap().decimal_separator, DecimalSeparator::Comma);
    }

    #[test]
    fn read_errors_are_told_apart_from_unreadable_content() {
        let dir = TempDir::new("settings-read-error");
        // A directory where the file should be: reading fails with EISDIR.
        let path = dir.join("settings.xml");
        fs::create_dir(&path).unwrap();
        assert!(matches!(load_or_create(&path), Err(SettingsError::Io(_))));
        assert!(path.is_dir(), "not replaced");
    }

    #[test]
    fn a_broken_file_can_be_set_aside() {
        let dir = TempDir::new("settings-set-aside");
        let path = dir.join("settings.xml");
        fs::write(&path, b"not valid xml at all").unwrap();

        let broken = set_aside(&path).unwrap();

        assert_eq!(broken, dir.join("settings.xml.broken"));
        assert_eq!(fs::read(&broken).unwrap(), b"not valid xml at all");
        assert_eq!(load_or_create(&path).unwrap(), Settings::default());
    }

    #[test]
    fn load_or_create_removes_old_leftover_temp_files() {
        let dir = TempDir::new("settings-stale-temp");
        let path = dir.join("settings.xml");
        let old = dir.join(".settings.xml.tmp-1-abcd");
        let recent = dir.join(".settings.xml.tmp-2-ef01");
        fs::write(&old, b"x").unwrap();
        fs::write(&recent, b"x").unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(2 * 86_400);
        fs::File::options().write(true).open(&old).unwrap().set_modified(long_ago).unwrap();

        load_or_create(&path).unwrap();

        assert!(!old.exists());
        assert!(recent.exists(), "may be a write in flight");
    }
}
