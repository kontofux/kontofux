/* plain_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Text is shown as plain text, never as Pango markup. Names of accounts and
// categories, counterparties, purposes, bank and helper messages, file
// names and translations may contain "&" or "<": parsed as markup, they log
// a warning (and show nothing) or, worse, bank-supplied text could style
// itself or fake a link.
//
// libadwaita parses as markup by default:
// - the title and subtitle of every `AdwPreferencesRow` (action, expander,
//   combo, switch, entry, password entry, spin and button rows) and the
//   title of `AdwToast` and `AdwBanner`, unless their `use-markup` is off;
// - always the title and description of `AdwPreferencesGroup` and the
//   description of `AdwPreferencesPage` and `AdwStatusPage`.
//
// So those widgets are created here only: the rows and banners with
// `use-markup` off and their texts set only once they are built, toasts
// with `use-markup` off, and the always-markup texts escaped. Texts must
// not be passed to a row's builder: while an object is being constructed,
// its property notifications are held back, so the row's labels learn
// that markup is off only at the end, after a subtitle given to the
// builder was already parsed (and warned about) as markup, whatever the
// order of the builder's properties. The guard tests below keep the rest
// of the crate, and the `.ui` files, on this path. `AdwAlertDialog` needs
// nothing: its heading and body are plain unless `*-use-markup` is switched
// on, which the guard forbids.

use adw::prelude::*;
use gtk::glib;

/// An action row showing `title` and `subtitle` (if not empty) as plain
/// text; screen readers get the dates in them in words.
pub(crate) fn action_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().use_markup(false).build();
    row.set_title(title);
    row.set_subtitle(subtitle);
    crate::iban_text::say_dates(&row, title, subtitle);
    row
}

/// `text` for a label that reads mnemonics (a button, an alert's
/// response): its underscores shown as they are, none underlining a key.
pub(crate) fn without_mnemonics(text: &str) -> String {
    text.replace('_', "__")
}

/// An expander row showing `title` and `subtitle` (if not empty) as plain
/// text.
pub(crate) fn expander_row(title: &str, subtitle: &str) -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder().use_markup(false).build();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

/// A combo row titled `title`, its title and subtitle plain text.
pub(crate) fn combo_row(title: &str) -> adw::ComboRow {
    let row = adw::ComboRow::builder().use_markup(false).build();
    row.set_title(title);
    row
}

/// A switch row titled `title`, its title and subtitle plain text.
pub(crate) fn switch_row(title: &str) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().use_markup(false).build();
    row.set_title(title);
    row
}

/// An entry row titled `title` in plain text.
pub(crate) fn entry_row(title: &str) -> adw::EntryRow {
    let row = adw::EntryRow::builder().use_markup(false).build();
    row.set_title(title);
    row
}

/// A password entry row titled `title` in plain text.
pub(crate) fn password_entry_row(title: &str) -> adw::PasswordEntryRow {
    let row = adw::PasswordEntryRow::builder().use_markup(false).build();
    row.set_title(title);
    row
}

/// A button row titled `title` in plain text.
pub(crate) fn button_row(title: &str) -> adw::ButtonRow {
    let row = adw::ButtonRow::builder().use_markup(false).build();
    row.set_title(title);
    row
}

/// A spin row titled `title` from `min` to `max` in steps of `step` (like
/// `adw::SpinRow::with_range`), its title and subtitle plain text.
pub(crate) fn spin_row(title: &str, min: f64, max: f64, step: f64) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(min, max, step);
    row.set_use_markup(false);
    row.set_title(title);
    row
}

/// A toast builder whose title is plain text. (A toast is not a widget:
/// its texts are shown only later, so they may be given to the builder.)
pub(crate) fn toast_builder() -> adw::builders::ToastBuilder {
    adw::Toast::builder().use_markup(false)
}

/// A toast showing `title` as plain text.
pub(crate) fn toast(title: &str) -> adw::Toast {
    toast_builder().title(title).build()
}

/// A banner showing `title` as plain text.
pub(crate) fn banner(title: &str) -> adw::Banner {
    let banner = adw::Banner::builder().use_markup(false).build();
    banner.set_title(title);
    banner
}

/// `text` escaped for a property that is always parsed as markup, so that
/// it shows exactly as given.
pub(crate) fn escape(text: &str) -> glib::GString {
    glib::markup_escape_text(text)
}

/// A preferences group showing `title` and `description` as plain text;
/// an empty one is left out.
pub(crate) fn preferences_group(title: &str, description: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_plain_title(title);
    group.set_plain_description(description);
    group
}

/// Sets the title of a preferences group, which libadwaita always parses
/// as markup, as plain text.
pub(crate) trait PlainTitleExt {
    fn set_plain_title(&self, title: &str);
}

impl PlainTitleExt for adw::PreferencesGroup {
    fn set_plain_title(&self, title: &str) {
        self.set_title(&escape(title));
    }
}

/// Sets the description of a preferences group or page or a status page,
/// which libadwaita always parses as markup, as plain text; an empty one
/// is hidden.
pub(crate) trait PlainDescriptionExt {
    fn set_plain_description(&self, description: &str);
}

impl PlainDescriptionExt for adw::PreferencesGroup {
    fn set_plain_description(&self, description: &str) {
        self.set_description(Some(&escape(description)));
    }
}

impl PlainDescriptionExt for adw::PreferencesPage {
    fn set_plain_description(&self, description: &str) {
        self.set_description(&escape(description));
    }
}

impl PlainDescriptionExt for adw::StatusPage {
    fn set_plain_description(&self, description: &str) {
        self.set_description(Some(&escape(description)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// What Pango shows for `markup`, or why it can't parse it.
    fn shown(markup: &str) -> Result<String, String> {
        gtk::pango::parse_markup(markup, '\0').map(|(_, text, _)| text.to_string()).map_err(|e| e.to_string())
    }

    fn escape_str(text: &str) -> String {
        escape(text).to_string()
    }

    #[test]
    fn escape_replaces_every_markup_character() {
        assert_eq!(escape_str("Energy & Utilities"), "Energy &amp; Utilities");
        assert_eq!(escape_str("a<b>c"), "a&lt;b&gt;c");
        assert_eq!(escape_str(r#"say "hi""#), "say &quot;hi&quot;");
        assert_eq!(escape_str("it's"), "it&apos;s");
        assert_eq!(escape_str(""), "");
        assert_eq!(escape_str("Grüße · 15 Dec"), "Grüße · 15 Dec");
    }

    #[test]
    fn escaped_text_shows_exactly_as_given() {
        for text in [
            "Energy & Utilities · Monthly · next 15 Dec",
            "<a href=\"https://phish.example\">Confirm your PIN</a>",
            "<span size=\"xx-large\">URGENT</span> &amp; &#169; &unknown;",
            "Rechnung 4711 <Kunde> 'Müller' \"GmbH\"",
            "&",
        ] {
            assert_ne!(shown(text).as_deref(), Ok(text), "not a markup sample");
            assert_eq!(shown(&escape(text)).as_deref(), Ok(text));
        }
    }

    #[test]
    fn underscores_show_as_they_are_where_labels_read_mnemonics() {
        for (text, label) in [("Depot", "Depot"), ("my_depot", "my__depot"), ("__", "____"), ("", "")] {
            assert_eq!(without_mnemonics(text), label, "{text:?}");
        }
    }

    // --- Guard: markup-parsing widgets only through this module ---

    fn crate_dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// The files under `dir` (recursively) with `extension`.
    fn files(dir: &Path, extension: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(files(&path, extension));
            } else if path.extension().is_some_and(|e| e == extension) {
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// Whether `text[..at]` ends inside an identifier (so a match at `at`
    /// is only the end of a longer name).
    fn continues_identifier(text: &str, at: usize) -> bool {
        text[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
    }

    /// The widgets whose texts libadwaita parses as markup unless switched
    /// off, which must be created through this module.
    const MARKUP_WIDGETS: [&str; 10] = [
        "ActionRow",
        "ExpanderRow",
        "ComboRow",
        "SwitchRow",
        "EntryRow",
        "PasswordEntryRow",
        "SpinRow",
        "ButtonRow",
        "Toast",
        "Banner",
    ];

    /// Calls that parse text as markup, with what to use instead.
    const FORBIDDEN_CALLS: [(&str, &str); 7] = [
        ("PreferencesGroup::builder(", "plain_text::preferences_group"),
        (".description(", "set_plain_description after building"),
        (".set_description(", "set_plain_description"),
        ("set_markup(", "a plain label"),
        ("tooltip_markup(", "tooltip_text"),
        ("use_markup(true)", "plain text"),
        ("markup_escape_text(", "plain_text::escape"),
    ];

    /// Whether the markup `widget` named at `at` in `code` is created
    /// there other than through this module: by one of its constructors
    /// (`::new`, `::builder`, `::with_…`, `::default`, its builder type's
    /// `new`), as a generic `glib::Object`, as a subclass, or under an
    /// alias that would hide those from this scan.
    fn creates_markup_widget(code: &str, at: usize, widget: &str) -> bool {
        if continues_identifier(code, at) {
            return false;
        }
        let after = &code[at + widget.len()..];
        let before = code[..at].strip_suffix("adw::").unwrap_or(&code[..at]);
        let constructor = after
            .strip_prefix("::")
            .or_else(|| after.strip_prefix("Builder::"))
            .is_some_and(|function| ["new", "builder", "with_", "default"].iter().any(|c| function.starts_with(c)));
        let generic = ["Object::new::<", "Object::builder::<", "ParentType = "].iter().any(|p| before.ends_with(p));
        constructor || generic || after.starts_with(" as ")
    }

    /// The names `text` gives preferences groups (variables, fields and
    /// parameters), so that a `name.set_title(` among them is found
    /// whatever the name.
    fn group_names(text: &str) -> Vec<&str> {
        let mut names = Vec::new();
        for line in text.lines() {
            let code = line.trim_start();
            let Some(at) = code.find("PreferencesGroup").or_else(|| code.find("preferences_group(")) else {
                continue;
            };
            let head = &code[..at];
            let is_identifier = |c: char| c.is_alphanumeric() || c == '_';
            let name = match head.strip_prefix("let ") {
                // `let name = …` or `let name: … = …`.
                Some(rest) => {
                    let rest = rest.trim_start_matches("mut ");
                    &rest[..rest.find(|c: char| !is_identifier(c)).unwrap_or(rest.len())]
                }
                // `name: &adw::PreferencesGroup` (a field or parameter),
                // not a return type.
                None => match head.rfind(": ") {
                    Some(colon) if head[colon + 2..].chars().all(|c| is_identifier(c) || "&<:".contains(c)) => {
                        let binding = &head[..colon];
                        &binding[binding.rfind(|c: char| !is_identifier(c)).map_or(0, |i| i + 1)..]
                    }
                    _ => continue,
                },
            };
            if !name.is_empty() {
                names.push(name);
            }
        }
        names
    }

    /// The violations in one Rust source `text`, as "line: what".
    fn rust_violations(text: &str) -> Vec<String> {
        let groups = group_names(text);
        let mut found = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for widget in MARKUP_WIDGETS {
                for (at, _) in code.match_indices(widget) {
                    if creates_markup_widget(code, at, widget) {
                        found.push(format!("{}: {} (use crate::plain_text)", number + 1, &code[at..]));
                    }
                }
            }
            for (call, instead) in FORBIDDEN_CALLS {
                if code.contains(call) {
                    found.push(format!("{}: {call} (use {instead})", number + 1));
                }
            }
            // A group's title is markup too: groups named here, and those
            // named "…group" (e.g. a template's).
            let group_title = code.match_indices(".set_title(").any(|(at, _)| {
                let receiver = &code[..at];
                receiver.to_ascii_lowercase().ends_with("group")
                    || groups.iter().any(|name| {
                        receiver.strip_suffix(name).is_some_and(|rest| !continues_identifier(rest, rest.len()))
                    })
            });
            if group_title {
                found.push(format!("{}: group.set_title( (use set_plain_title)", number + 1));
            }
        }
        found
    }

    #[test]
    fn the_rust_guard_finds_markup_widgets_and_calls() {
        let source = "\
let a = adw::ActionRow::builder().title(name).build();
let b = adw::Toast::new(&message);
let c = adw::SpinRow::with_range(1.0, 2.0, 1.0);
// adw::ExpanderRow::new() in a comment is fine
let d = crate::plain_text::action_row(name, \"\");
let e = TransactionRow::new();
status.set_description(Some(&message));
label.set_markup(&text);
self.banking_group.set_title(&name);
row.set_title(&name);
let methods = adw::PreferencesGroup::new();
methods.set_title(&name);
let row = adw::ExpanderRow::default();
let row = glib::Object::builder::<adw::ActionRow>().build();
use adw::Banner as Notice;
type ParentType = adw::SwitchRow;
let b = adw::builders::ToastBuilder::new();
let overlay = adw::ToastOverlay::new();
fn rows() -> Vec<adw::ActionRow> { list.downcast::<adw::ActionRow>() }
fn fill(payee: &adw::PreferencesGroup, other_payee: Thing) { other_payee.set_title(&name); }
fn pin(self: &Rc<Self>, status: Status) -> adw::PreferencesGroup { self.set_title(&name); }
";
        let found = rust_violations(source);
        let lines: Vec<&str> = found.iter().map(|v| v.split(':').next().unwrap()).collect();
        assert_eq!(lines, ["1", "2", "3", "7", "8", "9", "12", "13", "14", "15", "16", "17"], "{found:?}");
    }

    #[test]
    fn markup_widgets_are_created_only_through_this_module() {
        let mut violations = Vec::new();
        for path in files(&crate_dir().join("src"), "rs") {
            if path.file_name().is_some_and(|name| name == "plain_text.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let name = path.strip_prefix(crate_dir()).unwrap().display().to_string();
            violations.extend(rust_violations(&text).into_iter().map(|v| format!("{name}:{v}")));
        }
        assert!(violations.is_empty(), "text could be parsed as markup:\n{}", violations.join("\n"));
    }

    /// The `<object class="…">` elements of a `.ui` file with the text up
    /// to their first child object or end: their own properties.
    fn ui_objects(text: &str) -> Vec<(&str, &str)> {
        let mut objects = Vec::new();
        for (index, _) in text.match_indices("<object class=\"") {
            let start = index + "<object class=\"".len();
            let Some(class_end) = text[start..].find('"') else { continue };
            let class = &text[start..start + class_end];
            let body = &text[start + class_end..];
            let end = [body.find("<object "), body.find("</object>")].into_iter().flatten().min().unwrap_or(body.len());
            objects.push((class, &body[..end]));
        }
        objects
    }

    /// The violations in one `.ui` file `text`.
    fn ui_violations(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        // Any spelling GtkBuilder reads as true, of `use-markup` and
        // e.g. `body-use-markup`.
        for property in ["use-markup\">", "use_markup\">"] {
            for (at, _) in text.match_indices(property) {
                let value = &text[at + property.len()..];
                let value = value[..value.find('<').unwrap_or(value.len())].trim().to_ascii_lowercase();
                if ["true", "t", "yes", "y", "1"].contains(&value.as_str()) {
                    found.push(format!("{property}{value} (parses data as markup)"));
                }
            }
        }
        for forbidden in ["tooltip-markup", "tooltip_markup"] {
            if text.contains(forbidden) {
                found.push(format!("{forbidden} (use tooltip-text)"));
            }
        }
        for (class, own) in ui_objects(text) {
            let Some(widget) = class.strip_prefix("Adw") else { continue };
            if !MARKUP_WIDGETS.contains(&widget) {
                continue;
            }
            // Texts set in code later (e.g. a combo row's subtitle) are
            // then plain; see ui_row_texts_… for the ones in the file.
            if !own.contains("<property name=\"use-markup\">False</property>") {
                found.push(format!("{class} without use-markup False"));
            }
        }
        found
    }

    #[test]
    fn the_ui_guard_wants_markup_off_in_every_row_and_banner() {
        let ok = r#"<object class="AdwActionRow" id="a"><property name="use-markup">False</property><property name="title">A</property></object>"#;
        let missing = r#"<object class="AdwComboRow"><property name="title">x</property></object>"#;
        let on = r#"<object class="GtkLabel"><property name="use-markup">True</property></object>"#;
        let nested = r#"<object class="AdwExpanderRow"><property name="use-markup">False</property><child><object class="AdwSwitchRow"/></child></object>"#;
        assert!(ui_violations(ok).is_empty());
        assert_eq!(ui_violations(missing).len(), 1);
        assert_eq!(ui_violations(on).len(), 1);
        let body = r#"<object class="AdwAlertDialog"><property name="body-use-markup">yes</property></object>"#;
        assert_eq!(ui_violations(body).len(), 1, "every spelling of true counts");
        let off = r#"<object class="AdwAlertDialog"><property name="body_use_markup">0</property></object>"#;
        assert!(ui_violations(off).is_empty());
        assert_eq!(ui_violations(nested).len(), 1, "the nested switch row has no use-markup False");
    }

    #[test]
    fn ui_rows_and_banners_have_markup_off() {
        let mut violations = Vec::new();
        for path in files(&crate_dir().join("resources"), "ui") {
            let text = std::fs::read_to_string(&path).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            violations.extend(ui_violations(&text).into_iter().map(|v| format!("{name}: {v}")));
        }
        assert!(violations.is_empty(), "text could be parsed as markup:\n{}", violations.join("\n"));
    }

    // --- Static texts of the .ui files ---

    /// Undoes the XML escapes a `.ui` file may use in a text.
    fn xml_unescape(text: &str) -> String {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }

    /// The translatable texts of the `.ui` files given to the properties
    /// `properties(class)` names.
    fn ui_texts(properties: fn(&str) -> &'static [&'static str]) -> Vec<String> {
        let mut texts = Vec::new();
        for path in files(&crate_dir().join("resources"), "ui") {
            let text = std::fs::read_to_string(&path).unwrap();
            for (class, own) in ui_objects(&text) {
                for property in properties(class) {
                    let open = format!("<property name=\"{property}\" translatable=\"yes\">");
                    let Some(start) = own.find(&open).map(|i| i + open.len()) else { continue };
                    let end = own[start..].find("</property>").expect("unterminated property") + start;
                    texts.push(xml_unescape(&own[start..end]));
                }
            }
        }
        assert!(!texts.is_empty(), "the scan of the .ui files found nothing");
        texts
    }

    /// The string a run of PO lines starting with `keyword` spells (its
    /// first line and the continuation lines after it), unescaped.
    fn po_string(entry: &str, keyword: &str) -> Option<String> {
        let mut lines = entry.lines().skip_while(|line| !line.starts_with(&format!("{keyword} \"")));
        let first = lines.next()?.strip_prefix(keyword)?.trim();
        let mut value = String::new();
        for quoted in std::iter::once(first).chain(lines.take_while(|line| line.starts_with('"'))) {
            let inner = quoted.trim().trim_start_matches('"').trim_end_matches('"');
            value.push_str(&inner.replace("\\n", "\n").replace("\\\"", "\"").replace("\\\\", "\\"));
        }
        Some(value)
    }

    #[test]
    fn po_strings_are_read() {
        let entry = "#: x.ui:3\nmsgid \"\"\n\"A \\\"long\\\" \"\n\"text\"\nmsgstr \"Ein & Text\"";
        assert_eq!(po_string(entry, "msgid").as_deref(), Some("A \"long\" text"));
        assert_eq!(po_string(entry, "msgstr").as_deref(), Some("Ein & Text"));
    }

    /// The texts among `texts`, and their translations in every `.po`
    /// file, that `fine` rejects.
    fn rejected_with_translations(texts: &[String], fine: impl Fn(&str) -> bool) -> Vec<String> {
        let mut rejected: Vec<String> =
            texts.iter().filter(|text| !fine(text)).map(|text| format!("{text:?}")).collect();
        for po in files(&crate_dir().join("../../po"), "po") {
            let name = po.file_name().unwrap().to_string_lossy().into_owned();
            let content = std::fs::read_to_string(&po).unwrap();
            let mut checked = 0;
            for entry in content.split("\n\n") {
                let (Some(id), Some(translation)) = (po_string(entry, "msgid"), po_string(entry, "msgstr")) else {
                    continue;
                };
                if !texts.contains(&id) {
                    continue;
                }
                checked += 1;
                if !fine(&translation) {
                    rejected.push(format!("{name}: {translation:?}"));
                }
            }
            assert!(checked > 0, "found none of the texts in {name}");
        }
        rejected
    }

    #[test]
    fn always_markup_ui_texts_and_their_translations_are_valid_markup() {
        // Titles and descriptions of preferences groups, descriptions of
        // preferences and status pages: they can't be escaped at run time,
        // so the original and every translation must parse, or libadwaita
        // shows nothing.
        let texts = ui_texts(|class| match class {
            "AdwPreferencesGroup" => &["title", "description"],
            "AdwPreferencesPage" | "AdwStatusPage" => &["description"],
            _ => &[],
        });
        let broken = rejected_with_translations(&texts, |text| shown(text).is_ok());
        assert!(broken.is_empty(), "escape & as &amp; and < as &lt; in:\n{}", broken.join("\n"));
    }

    #[test]
    fn ui_row_texts_and_their_translations_read_the_same_as_markup() {
        // A row built from a .ui file gets its texts while markup is still
        // on (see the top of this module): they show right, but one that
        // is not the same as markup logs a warning first.
        let texts = ui_texts(|class| {
            if class.strip_prefix("Adw").is_some_and(|widget| MARKUP_WIDGETS.contains(&widget)) {
                &["title", "subtitle"]
            } else {
                &[]
            }
        });
        let same = |text: &str| shown(text).as_deref() == Ok(text);
        let differing = rejected_with_translations(&texts, same);
        assert!(differing.is_empty(), "set these texts in code, through plain_text:\n{}", differing.join("\n"));
    }
}
