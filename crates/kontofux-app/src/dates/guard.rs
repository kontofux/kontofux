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

/// The macros that make text of their arguments.
const MACROS: [&str; 3] = ["format!(", "write!(", "println!("];

/// Whether `text` ends with a name that dates usually have, of a variable, a
/// field or a method (`booking_date`, `tx.booking_date()`).
fn ends_with_date_name(text: &str) -> bool {
    let text = text.strip_suffix("()").unwrap_or(text);
    DATE_NAMES
        .iter()
        .any(|name| text.strip_suffix(name).is_some_and(|before| !before.ends_with(|c: char| c.is_alphanumeric())))
}

/// Whether `code` has `date.map(|date| date.to_string())`.
fn maps_a_date_to_text(code: &str) -> bool {
    code.match_indices(".map(|").any(|(at, start)| {
        let closure = &code[at + start.len()..];
        ends_with_date_name(&code[..at])
            && closure
                .split_once('|')
                .is_some_and(|(name, body)| body.trim_start().starts_with(&format!("{name}.to_string()")))
    })
}

/// The arguments of a macro or call, whose opening bracket is right before
/// `code`, and `None` if its closing one isn't there.
fn arguments(code: &str) -> Option<Vec<&str>> {
    let (mut arguments, mut start, mut depth) = (Vec::new(), 0, 0);
    let (mut in_text, mut escaped) = (false, false);
    for (at, c) in code.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_text => escaped = true,
            '"' => in_text = !in_text,
            _ if in_text => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                arguments.push(code[start..at].trim());
                start = at + 1;
            }
            ')' => {
                arguments.push(code[start..at].trim());
                return Some(arguments);
            }
            _ => {}
        }
    }
    None
}

/// The code behind the opening bracket of each macro in `code`.
fn macros(code: &str) -> impl Iterator<Item = &str> {
    MACROS.iter().flat_map(move |name| code.match_indices(name).map(move |(at, _)| &code[at + name.len()..]))
}

/// Whether a value after the text of a macro in `code` is a date
/// (`format!("{} · {name}", tx.booking_date)`).
fn has_date_argument(code: &str) -> bool {
    macros(code).filter_map(arguments).any(|arguments| {
        let values = arguments.iter().skip_while(|argument| !argument.starts_with('"')).skip(1);
        values.into_iter().any(|value| ends_with_date_name(value))
    })
}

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
    let itself = code.match_indices(".to_string()").any(|(at, _)| ends_with_date_name(&code[..at]))
        || maps_a_date_to_text(code)
        || (MACROS.iter().any(|name| has(name))
            && !has("log::")
            && (has_date_argument(code)
                || code.match_indices('}').any(|(at, _)| {
                    let inside = code[..at].rsplit('{').next().unwrap_or_default();
                    !inside.contains(' ') && ends_with_date_name(inside)
                }))
            // A translated text and `.replace("{date}", …)` are filled in
            // with what `dates` made.
            && !has(GETTEXT)
            && !has(".replace("));
    let read_or_picked = ["parse_iso(", "gtk::Calendar::new", "gtk::Calendar::builder"];
    parts || itself || written.iter().chain(&read_or_picked).any(|pattern| has(pattern))
}

/// The most lines one macro is followed over, should its end be missed.
const MAX_MACRO_LINES: usize = 12;

/// The lines of `source` before its tests, numbered from one. A macro written
/// over several lines is one line, at its first.
fn lines_before_tests(source: &str) -> Vec<(usize, String)> {
    let end = source.find("#[cfg(test)]\nmod tests {").unwrap_or(source.len());
    let mut lines = source[..end].lines().enumerate();
    let mut joined = Vec::new();
    while let Some((index, line)) = lines.next() {
        let mut line = line.to_owned();
        for _ in 1..MAX_MACRO_LINES {
            if macros(&line).all(|code| arguments(code).is_some()) {
                break;
            }
            let Some((_, next)) = lines.next() else { break };
            line.push(' ');
            line.push_str(next.trim());
        }
        joined.push((index + 1, line));
    }
    joined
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
        for (number, line) in lines_before_tests(&source).into_iter().filter(|(_, line)| by_hand(line)) {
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
        "let text = format!(\"{}\", date);",
        "format!(\"{} · {name}\", tx.booking_date())",
        "format!(\"{} · {}\", order.booking_date, name)",
        "let text = tx.booking_date().to_string();",
        "let text = order.last_day.map(|d| d.to_string());",
        "let text = tx.value_date().map(|date| date.to_string());",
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
        "let text = format!(\"{} · {name}\", format_date(tx.booking_date));",
        "let text = format!(\"{} · {}\", dates::format_date(date), name);",
        "let count = entries.map(|n| n.to_string());",
        "let text = format!(\"{}\", with_name(name, date));",
    ] {
        assert!(!by_hand(line), "{line}");
    }
    assert!(!by_hand(&format!("format!(\"{{}}\", {GETTEXT}\"until {{date}}\"))")));
}

#[test]
fn a_macro_over_several_lines_is_one_line() {
    let source = "let text = format!(\n    \"{} · {}\",\n    name,\n    tx.booking_date\n);\nlet next = 1;\n";
    let lines = lines_before_tests(source);
    assert_eq!(lines.iter().map(|(number, _)| *number).collect::<Vec<_>>(), [1, 6]);
    assert!(by_hand(&lines[0].1) && !by_hand(&lines[1].1), "{lines:?}");
    // A bracket in a text doesn't hide what comes later.
    let source = format!("let a = format!(\"(\");\n{}let b = date.to_string();\n", "x();\n".repeat(20));
    assert!(lines_before_tests(&source).iter().any(|(_, line)| by_hand(line) && line.contains("let b")));
}
