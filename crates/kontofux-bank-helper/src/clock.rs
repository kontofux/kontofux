/* clock.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The local date, for dev mode's offline demo backend: the app checks
//! execution dates against it, so the demo bank must too.

use kontofux_model::{Date, Timestamp};

/// Today's date in the local time zone (`TZ`, which the app passes on, else
/// the system's); in UTC if the C library can't tell. Call it before the
/// sandbox applies, which hides `/etc/localtime`.
pub fn local_today() -> Date {
    let now = Timestamp::now();
    local_date(now).unwrap_or_else(|| Date::from_day_number(now.0.div_euclid(86_400)))
}

/// The local date of `time`.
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
