/* statement_names.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The file names Kontofux gives electronic statements, and reading them
//! again.
//!
//! A stored statement has a short name ([`file_name`]). An exported one has
//! a name that says everything Kontofux knows to tell it apart
//! ([`exported_name`]): number and year, period, and the day it was made.
//! The document itself is never read, so an import knows of a statement
//! only what its name says ([`recognise`]).
//!
//! ```text
//! statement-2026-005_from-2026-05-01_to-2026-05-31.pdf   number 5 of 2026, with its period
//! statement-2026-05-31_from-2026-05-01.pdf               no number: the end of the period
//! statement_dated-2026-06-01.pdf                         only the day it was made
//! statement-2026-005-2.pdf                               the second file of that name
//! Giro_Sparkasse__statement-2026-005.pdf                 one of several accounts
//! ```
//!
//! Only names exactly as Kontofux writes them are read: anything else could
//! mean several things ("2026_05" is a month, a number or half a date).

use kontofux_core::extras::keys;
use kontofux_core::{BankExtras, Date, StatementInfo};

/// Between an account's name and the statement's own, in a file name.
pub const ACCOUNT_SEPARATOR: &str = "__";

const EXTENSION: &str = ".pdf";

/// The years a file name can say: four digits.
const YEARS: std::ops::RangeInclusive<i32> = 1..=9999;

/// A file name for a statement: by number and year if known, else by the
/// end of its period, else by the day it arrived. ASCII only.
pub fn file_name(info: &StatementInfo, received_on: Date) -> String {
    match (info.year, info.number, info.period_end) {
        (Some(year), Some(number), _) => format!("statement-{year:04}-{number:03}{EXTENSION}"),
        (_, _, Some(end)) => format!("statement-{end}{EXTENSION}"),
        _ => received_name(received_on),
    }
}

fn received_name(received_on: Date) -> String {
    format!("statement-received-{received_on}{EXTENSION}")
}

/// The file name of an exported statement, with everything [`recognise`]
/// reads back; `None` if nothing is known that a name could say. ASCII only,
/// at most 80 characters, without [`ACCOUNT_SEPARATOR`].
pub fn exported_name(info: &StatementInfo) -> Option<String> {
    let year = info.year.filter(|year| YEARS.contains(year));
    let mut name = "statement".to_owned();
    let mut rest = Vec::new();
    match (year, info.number, info.period_end) {
        (Some(year), Some(number), end) => {
            name += &format!("-{year:04}-{number:03}");
            rest.push(info.period_start.map(|start| format!("_from-{start}")));
            rest.push(end.map(|end| format!("_to-{end}")));
        }
        (_, _, end) => {
            name.extend(end.map(|end| format!("-{end}")));
            rest.push(info.period_start.map(|start| format!("_from-{start}")));
            rest.push(year.map(|year| format!("_year-{year:04}")));
            rest.push(info.number.map(|number| format!("_number-{number}")));
        }
    }
    rest.push(info.extras.get(keys::CREATED_ON).map(|day| format!("_dated-{day}")));
    name.extend(rest.into_iter().flatten());
    (name != "statement").then(|| name + EXTENSION)
}

/// What Kontofux's own file name `name` says of the statement: one of
/// [`exported_name`] or [`file_name`], also with the number of a further
/// file of that name and with an account's name in front. The day it
/// arrived, where a name says only that, counts as the day it was made.
/// `None` for any other name.
pub fn recognise(name: &str) -> Option<StatementInfo> {
    // The account's name may contain the separator, Kontofux's part never.
    let own = name.rsplit_once(ACCOUNT_SEPARATOR).map_or(name, |(_, own)| own);
    let (stem, extension) = own.split_at_checked(own.len().checked_sub(EXTENSION.len())?)?;
    if !extension.eq_ignore_ascii_case(EXTENSION) {
        return None;
    }
    read_stem(stem).or_else(|| {
        let (first, copy) = stem.rsplit_once('-')?;
        let counted = copy.parse::<u64>().is_ok_and(|n| n >= 2 && n.to_string() == copy);
        counted.then(|| read_stem(first)).flatten()
    })
}

/// Reads a name without its extension. Whatever it is taken for must be
/// written the same again, so nothing is accepted that Kontofux doesn't
/// write.
fn read_stem(stem: &str) -> Option<StatementInfo> {
    let mut parts = stem.split('_');
    let main = parts.next()?.strip_prefix("statement")?;
    let mut info = StatementInfo::default();
    let mut created = None;
    let received = main.strip_prefix("-received-");
    if let Some(day) = received {
        created = Some(Date::parse_iso(day)?);
    } else if let Some(main) = main.strip_prefix('-') {
        if let Some(end) = Date::parse_iso(main) {
            info.period_end = Some(end);
        } else {
            let (year, number) = main.split_once('-')?;
            (info.year, info.number) = (Some(year.parse().ok()?), Some(number.parse().ok()?));
        }
    }
    for part in parts {
        let (what, value) = part.split_once('-')?;
        match what {
            "from" => info.period_start = Some(Date::parse_iso(value)?),
            "to" => info.period_end = Some(Date::parse_iso(value)?),
            "dated" => created = Some(Date::parse_iso(value)?),
            "year" => info.year = Some(value.parse().ok()?),
            "number" => info.number = Some(value.parse().ok()?),
            _ => return None,
        }
    }
    let mut extras = BankExtras::builder();
    extras.put(keys::CREATED_ON, created);
    info.extras = extras.build();
    let written = match (received, created) {
        (Some(_), Some(day)) => Some(received_name(day)),
        _ => exported_name(&info),
    };
    (written?.strip_suffix(EXTENSION)? == stem).then_some(info)
}

/// `name`, or with "-2", "-3", … before its extension, whichever is not
/// `taken` first.
pub fn unique_file_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut n = 1;
    loop {
        let candidate = numbered_file_name(name, n);
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The name of the `n`th file called `name`: itself for the first, then with
/// "-2", "-3", … before its extension.
pub fn numbered_file_name(name: &str, n: u64) -> String {
    if n <= 1 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{n}.{extension}"),
        None => format!("{name}-{n}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: Date = d(2026, 6, 2);

    const fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn info(year: Option<i32>, number: Option<u32>, start: Option<Date>, end: Option<Date>) -> StatementInfo {
        StatementInfo { year, number, period_start: start, period_end: end, ..StatementInfo::default() }
    }

    fn created_on(info: StatementInfo, day: Date) -> StatementInfo {
        let mut extras = BankExtras::builder();
        extras.put(keys::CREATED_ON, Some(day));
        StatementInfo { extras: extras.build(), ..info }
    }

    #[test]
    fn file_names_use_what_is_known() {
        let may = Some(d(2026, 5, 31));
        assert_eq!(file_name(&info(Some(2026), Some(5), None, may), TODAY), "statement-2026-005.pdf");
        assert_eq!(file_name(&info(Some(2026), None, None, may), TODAY), "statement-2026-05-31.pdf");
        assert_eq!(file_name(&info(None, None, None, None), TODAY), "statement-received-2026-06-02.pdf");
    }

    #[test]
    fn an_exported_name_says_all_that_is_known() {
        let (start, end) = (Some(d(2026, 5, 1)), Some(d(2026, 5, 31)));
        for (known, name) in [
            (info(Some(2026), Some(5), None, None), "statement-2026-005.pdf"),
            (info(Some(2026), Some(5), start, end), "statement-2026-005_from-2026-05-01_to-2026-05-31.pdf"),
            (info(None, None, start, end), "statement-2026-05-31_from-2026-05-01.pdf"),
            (info(None, None, None, end), "statement-2026-05-31.pdf"),
            (info(Some(2026), None, None, None), "statement_year-2026.pdf"),
            (info(None, Some(5), None, end), "statement-2026-05-31_number-5.pdf"),
            (created_on(StatementInfo::default(), d(2026, 6, 1)), "statement_dated-2026-06-01.pdf"),
        ] {
            assert_eq!(exported_name(&known).as_deref(), Some(name));
        }
        assert_eq!(exported_name(&StatementInfo::default()), None);
        assert_eq!(exported_name(&info(Some(-5), Some(1), None, None)).as_deref(), Some("statement_number-1.pdf"));
    }

    /// Everything that can be known, in every combination, is read back from
    /// the name, also from the name of a further file and one with an account
    /// in front.
    #[test]
    fn every_exported_name_is_read_back() {
        let years = [None, Some(1), Some(2026), Some(9999)];
        let numbers = [None, Some(0), Some(5), Some(12), Some(2026), Some(u32::MAX)];
        let days = [None, Some(Date::MIN), Some(d(2026, 5, 31)), Some(Date::MAX)];
        let mut names = std::collections::HashSet::new();
        for (year, number) in years.iter().flat_map(|year| numbers.iter().map(move |number| (*year, *number))) {
            for (start, end) in days.iter().flat_map(|start| days.iter().map(move |end| (*start, *end))) {
                for created in days {
                    let known = info(year, number, start, end);
                    let known = created.map_or(known.clone(), |day| created_on(known, day));
                    let Some(name) = exported_name(&known) else {
                        assert_eq!(known, StatementInfo::default());
                        continue;
                    };
                    assert!(name.is_ascii() && name.len() <= 80, "{name}");
                    assert!(!name.contains(ACCOUNT_SEPARATOR), "{name}");
                    assert!(names.insert(name.clone()), "{name} says two things");
                    assert_eq!(recognise(&name).as_ref(), Some(&known), "{name}");
                    for n in [2, 31, 2026] {
                        let further = numbered_file_name(&name, n);
                        assert_eq!(recognise(&further).as_ref(), Some(&known), "{further}");
                    }
                    let of_account = format!("Girö__statement-1999-001{ACCOUNT_SEPARATOR}{name}");
                    assert_eq!(recognise(&of_account).as_ref(), Some(&known), "{of_account}");
                }
            }
        }
    }

    #[test]
    fn the_short_names_are_read_too() {
        let may = d(2026, 5, 31);
        for (known, stored) in [
            (info(Some(2026), Some(5), None, None), info(Some(2026), Some(5), None, Some(may))),
            (info(None, None, None, Some(may)), info(None, None, None, Some(may))),
            (created_on(StatementInfo::default(), TODAY), StatementInfo::default()),
        ] {
            assert_eq!(recognise(&file_name(&stored, TODAY)), Some(known));
        }
        let second = recognise("statement-received-2026-06-02-2.pdf").unwrap();
        assert_eq!(second.extras.get(keys::CREATED_ON), Some(TODAY));
    }

    #[test]
    fn other_names_are_never_interpreted() {
        for name in [
            "",
            ".pdf",
            "pdf",
            "statement.pdf",
            "statement-.pdf",
            "statement-2026.pdf",
            "statement-2026-05.pdf",
            "statement-2026-5.pdf",
            "statement-26-005.pdf",
            "statement-2026-0005.pdf",
            "statement-2026-05-32.pdf",
            "statement-2026-02-30.pdf",
            "statement-2026-005",
            "statement-2026-005.txt",
            "statement-2026-005.pdf.exe",
            "statement-2026-005 (1).pdf",
            "statement-2026-005-1.pdf",
            "statement-2026-005-02.pdf",
            "statement-2026-005-2-3.pdf",
            "statement-2026--05.pdf",
            "statement-+2026-005.pdf",
            "statement-2026-99999999999.pdf",
            "statement-2026-005_to-2026-05-31_from-2026-05-01.pdf",
            "statement-2026-005_from-2026-05-01_from-2026-05-01.pdf",
            "statement-2026-005_from-2026-05.pdf",
            "statement-2026-005_other-1.pdf",
            "statement-2026-005_.pdf",
            "statement-received-2026-06-02_dated-2026-06-02.pdf",
            "statement-received-.pdf",
            "my-statement-2026-005.pdf",
            "Statement-2026-005.pdf",
            "2026_005.pdf",
            "Kontoauszug_5_2026.pdf",
            "Rechnung ä.pdf",
            "ä",
            "€df",
            "../statement-2026-005.pdf",
            "statement-٢٠٢٦-005.pdf",
        ] {
            assert_eq!(recognise(name), None, "{name:?}");
        }
    }

    #[test]
    fn a_taken_name_gets_the_next_number() {
        let taken = ["a.pdf", "a-2.pdf", "b"];
        let unique = |name| unique_file_name(name, |name| taken.contains(&name));
        assert_eq!([unique("a.pdf"), unique("b"), unique("c.pdf")], ["a-3.pdf", "b-2", "c.pdf"]);
    }
}
