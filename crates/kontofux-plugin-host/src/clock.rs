/* clock.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Today's date in the user's time zone, for the plugin (`host.today`),
//! and the user's language (`host.locale`). Both are read before the
//! sandbox applies, which hides `/etc/localtime`.

use kontofux_model::{Date, Timestamp};

/// Today in the local time zone (`TZ`, which the app passes on, else the
/// system's); in UTC if the C library can't tell.
pub fn local_today() -> Date {
    let now = Timestamp::now();
    local_date(now).unwrap_or_else(|| Date::from_day_number(now.0.div_euclid(86_400)))
}

fn local_date(time: Timestamp) -> Option<Date> {
    let time = libc::time_t::try_from(time.0).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `time` and `local` are valid for the call, which keeps
    // neither; nothing changes the environment (`TZ`) it may read.
    let filled = unsafe { !libc::localtime_r(&time, local.as_mut_ptr()).is_null() };
    if !filled {
        return None;
    }
    // SAFETY: filled in by localtime_r (and all zeros is valid for `tm`).
    let local = unsafe { local.assume_init() };
    let month = u32::try_from(local.tm_mon).ok()?.checked_add(1)?;
    Date::new(local.tm_year.checked_add(1900)?, month, u32::try_from(local.tm_mday).ok()?)
}

/// The user interface's language as a BCP 47 tag (`de-DE`), from the
/// first of `LC_ALL`, `LC_MESSAGES` and `LANG` that is set; `en` if none
/// names one. `value` looks a variable up.
pub fn locale(value: impl Fn(&str) -> Option<String>) -> String {
    let named = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|name| value(name).filter(|v| !v.is_empty()));
    let tag = named.as_deref().map(|value| value.split(['.', '@']).next().unwrap_or_default().replace('_', "-"));
    let valid = |tag: &String| {
        (2..=16).contains(&tag.len())
            && tag.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
    };
    tag.filter(valid).filter(|tag| tag != "C" && tag != "POSIX").unwrap_or_else(|| "en".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_locale_is_a_plain_tag() {
        let from = |pairs: &'static [(&'static str, &'static str)]| {
            locale(|name| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()))
        };
        assert_eq!(from(&[("LANG", "de_DE.UTF-8")]), "de-DE");
        assert_eq!(from(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "fr_FR@euro")]), "fr-FR");
        assert_eq!(from(&[("LC_MESSAGES", "en_GB"), ("LANG", "de_DE")]), "en-GB");
        assert_eq!(from(&[("LANG", "C.UTF-8")]), "en");
        assert_eq!(from(&[("LANG", "")]), "en");
        assert_eq!(from(&[("LANG", "x\ny")]), "en");
        assert_eq!(from(&[]), "en");
    }
}
