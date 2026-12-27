/* guard.rs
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

// Looks for dates that are written, read or picked by hand in the shared
// code and in the GNOME app, instead of through `dates` (and, for fields,
// the GNOME app's `date_row`): they would not follow the user's date format,
// or read a typed date in another order.
//
// It reads the sources, so it knows names and patterns, not types: it finds
// the usual ways, not every possible one. A place that is right as it is
// (a file name, a plugin's manifest) goes into `ALLOWED`.

use std::fs;
use std::path::{Path, PathBuf};

/// The sources whose texts people see, relative to the repository, and the
/// files in them that may do it by hand.
const SOURCES: [&str; 2] = ["crates/kontofux-app/src", "apps/gnome/src"];

/// Files that make up the one way.
const ONE_WAY: [&str; 4] = [
    "crates/kontofux-app/src/dates.rs",
    "crates/kontofux-app/src/dates/",
    "crates/kontofux-app/src/i18n.rs",
    "apps/gnome/src/date_row.rs",
];

/// Lines that look like it and are right: file, and a part of the line.
const ALLOWED: [(&str, &str); 9] = [
    // A file name: always YYYY-MM-DD.
    ("crates/kontofux-app/src/save_copy.rs", "format!(\"Kontofux {today}.kfxdb\")"),
    // A plugin's manifest has a format of its own.
    ("crates/kontofux-app/src/plugins/manifest.rs", "Date::parse_iso(date)"),
    // Days of the month, no dates.
    ("crates/kontofux-app/src/payment_form.rs", "&day.to_string()"),
    ("crates/kontofux-app/src/payment_form.rs", "(day, day.to_string())"),
    ("crates/kontofux-app/src/payment_form.rs", "day <= 31 => day.to_string()"),
    ("crates/kontofux-app/src/report_text.rs", "\"on day {day} of the month or the "),
    ("crates/kontofux-app/src/report_text.rs", "\"around day {day} of the month\""),
    ("crates/kontofux-app/src/statement_schedule.rs", "&fields.month_day.to_string()"),
    // Asks the system for its format.
    ("apps/gnome/src/i18n.rs", "format(\"%x\")"),
];

/// Names that dates usually have.
const DATE_NAMES: [&str; 8] = ["date", "day", "today", "since", "until", "first_day", "last_day", "as_of"];

/// Written in two parts: the check of `po/POTFILES.in` takes a file with the
/// whole word for one with texts.
const GETTEXT: &str = concat!("gettext", "(");

/// Whether `line` writes, reads or picks a date by hand.
fn by_hand(line: &str) -> bool {
    let code = line.trim_start();
    if code.starts_with("//") {
        return false;
    }
    let has = |pattern: &str| code.contains(pattern);
    // Parts of a date made into text.
    let parts = [".day()", ".month()"].iter().any(|part| {
        has(&format!("{part}.to_string()")) || (has(part) && (has("format!(") || has("write!(") || has("push_str(")))
    });
    // Numbers padded as in dates and times, names of months, and patterns
    // of a C library or GLib.
    let written = [":02}", ":04}", ":02$}", "month_name(", "month_abbr(", "strftime", "format(\"%"];
    // A date itself, whose text is for machines.
    let itself = DATE_NAMES.iter().any(|name| {
        let ends_with_name = |before: &str| {
            before.ends_with(name) && !before[..before.len() - name.len()].ends_with(|c: char| c.is_alphanumeric())
        };
        code.match_indices(".to_string()").any(|(at, _)| ends_with_name(&code[..at]))
            || (["format!(", "write!(", "println!("].iter().any(|macro_name| has(macro_name))
                && !has("log::")
                && code.match_indices('}').any(|(at, _)| {
                    let inside = code[..at].rsplit('{').next().unwrap_or_default();
                    !inside.contains(' ') && ends_with_name(inside)
                })
                // A translated text and `.replace("{date}", …)` are filled
                // in with what `dates` made.
                && !has(GETTEXT)
                && !has(".replace("))
    });
    let read_or_picked = ["parse_iso(", "gtk::Calendar::new", "gtk::Calendar::builder"];
    parts || itself || written.iter().chain(&read_or_picked).any(|pattern| has(pattern))
}

/// The lines of `source` before its tests, numbered from one.
fn lines_before_tests(source: &str) -> impl Iterator<Item = (usize, &str)> {
    let end = source.find("#[cfg(test)]\nmod tests {").unwrap_or(source.len());
    source[..end].lines().enumerate().map(|(index, line)| (index + 1, line))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every Rust file in [`SOURCES`] that isn't one of tests, by its path in
/// the repository.
fn files() -> Vec<String> {
    let root = repo_root();
    let mut files = Vec::new();
    let mut dirs = SOURCES.map(str::to_owned).to_vec();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(root.join(&dir)).expect("the sources") {
            let entry = entry.expect("a directory entry");
            let name = format!("{dir}/{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                dirs.push(name);
            } else if name.ends_with(".rs") && !name.ends_with("/tests.rs") && !name.ends_with("/display_test.rs") {
                files.push(name);
            }
        }
    }
    files
}

#[test]
fn no_date_is_written_read_or_picked_by_hand() {
    let mut found = Vec::new();
    let mut allowed_used = [false; ALLOWED.len()];
    let files = files();
    assert!(files.iter().any(|file| file == "apps/gnome/src/window.rs"), "the sources are found");
    for file in files.iter().filter(|file| !ONE_WAY.iter().any(|one_way| file.starts_with(one_way))) {
        let source = fs::read_to_string(repo_root().join(file)).expect("a readable source");
        for (number, line) in lines_before_tests(&source).filter(|(_, line)| by_hand(line)) {
            match ALLOWED.iter().position(|(name, part)| name == file && line.contains(part)) {
                Some(index) => allowed_used[index] = true,
                None => found.push(format!("{file}:{number}: {}", line.trim())),
            }
        }
    }
    assert!(
        found.is_empty(),
        "show and read dates with kontofux_app::dates, and pick them with the GNOME app's date_row:\n{}",
        found.join("\n")
    );
    let unused: Vec<_> = ALLOWED.iter().zip(allowed_used).filter(|(_, used)| !used).map(|(line, _)| line).collect();
    assert!(unused.is_empty(), "no longer there, remove from ALLOWED: {unused:?}");
}

#[test]
fn dates_by_hand_are_recognised() {
    for line in [
        "let text = date.to_string();",
        "label.set_label(&tx.booking_date.to_string());",
        "row.set_subtitle(&format!(\"{amount} · {date}\"));",
        "let title = format!(\"{booking_date} {name}\");",
        "format!(\"{:02}.{:02}.{}\", d.day(), d.month(), d.year())",
        "format!(\"{day:02}\")",
        ".replace(\"{day}\", &date.day().to_string())",
        "format!(\"{}. {}\", date.day(), name)",
        "let name = i18n::month_name(date.month());",
        "let text = time.format(\"%d.%m.%Y\");",
        "let date = Date::parse_iso(&row.text());",
        "let calendar = gtk::Calendar::new();",
    ] {
        assert!(by_hand(line), "{line}");
    }
    for line in [
        "// Shows date.to_string() nowhere.",
        "let text = dates::format_date(date);",
        ".replace(\"{date}\", &format_date(tx.booking_date))",
        "if date.day() == 1 && date.month() == 12 {",
        "let count = holiday_count.to_string();",
        "log::info!(\"synced until {until}\");",
        "let text = format!(\"{amount} · {name}\");",
    ] {
        assert!(!by_hand(line), "{line}");
    }
    assert!(!by_hand(&format!("format!(\"{{}}\", {GETTEXT}\"until {{date}}\"))")));
}
