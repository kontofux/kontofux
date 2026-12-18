/* display_test.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Runs the few tests that need real widgets or fonts. GTK works only on the
// thread that initialised it, while every test has a thread of its own, so
// they share one GTK thread. They never show a window and never simulate
// input.
//
// Tests that lay out text without widgets run there too, also without a
// display: up to Pango 1.56 a font added for one thread changes the list of
// fonts every thread reads, without a lock.

use std::collections::HashMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Mutex, OnceLock};

use gtk::glib;
use gtk::prelude::*;

use crate::detail_row::detail_row;
use kontofux_app::detail_row::DetailTexts;

type Job = Box<dyn FnOnce() + Send>;

/// The shared thread: where its jobs go, and whether it has GTK (there is a
/// display).
struct GtkThread {
    jobs: Mutex<mpsc::Sender<Job>>,
    has_gtk: bool,
}

fn gtk_thread() -> &'static GtkThread {
    static THREAD: OnceLock<GtkThread> = OnceLock::new();
    THREAD.get_or_init(|| {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (ready, initialised) = mpsc::channel();
        std::thread::spawn(move || {
            let has_gtk = adw::init().is_ok();
            // As in the app: before the first text is laid out.
            let font = crate::iban_font::load(&crate::iban_font::tests::source_file());
            let _ = ready.send((has_gtk, font.map_err(|e| e.to_string())));
            queue.into_iter().for_each(|job| job());
        });
        let (has_gtk, font) = initialised.recv().expect("the GTK thread starts");
        font.expect("the IBAN font of the source tree loads");
        GtkThread { jobs: Mutex::new(jobs), has_gtk }
    })
}

/// Runs `test` with GTK and libadwaita initialised; skips it (and says so)
/// without a display, as on the CI machines: what it guards must have a
/// test that needs none, too.
pub(crate) fn with_gtk(test: impl FnOnce() + Send + 'static) {
    if !gtk_thread().has_gtk {
        eprintln!("skipped: no display");
        return;
    }
    with_fonts(test);
}

/// Runs `test`, which lays out text but needs no widgets, with the IBAN
/// font loaded.
pub(crate) fn with_fonts(test: impl FnOnce() + Send + 'static) {
    let (done, result) = mpsc::channel();
    let job = move || {
        let _ = done.send(catch_unwind(AssertUnwindSafe(test)));
    };
    let jobs = gtk_thread().jobs.lock().expect("no test panics while sending").clone();
    jobs.send(Box::new(job)).expect("the GTK thread runs");
    if let Err(panic) = result.recv().expect("the GTK thread answers") {
        resume_unwind(panic);
    }
}

/// Text `scale` times its normal size (the desktop's text scaling) for the
/// widgets made until the result is dropped; on the GTK thread. Its font and
/// widths are the same whatever the desktop is set to: DejaVu Sans is the
/// widest of the usual fonts, what fits in it fits in GNOME's own. (Where it
/// isn't installed, its replacement is the system's choice.)
pub(crate) fn text_scale(scale: f64) -> impl Drop {
    struct Restore {
        settings: gtk::Settings,
        dpi: i32,
        font: Option<glib::GString>,
        hint_metrics: bool,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            self.settings.set_gtk_xft_dpi(self.dpi);
            self.settings.set_gtk_font_name(self.font.as_deref());
            self.settings.set_gtk_hint_font_metrics(self.hint_metrics);
        }
    }
    let settings = gtk::Settings::default().expect("tests of text sizes have a display");
    let restore = Restore {
        settings: settings.clone(),
        dpi: settings.gtk_xft_dpi(),
        font: settings.gtk_font_name(),
        hint_metrics: settings.is_gtk_hint_font_metrics(),
    };
    settings.set_gtk_font_name(Some("DejaVu Sans 11"));
    settings.set_gtk_hint_font_metrics(false);
    // 96 dots per inch, in 1024ths.
    settings.set_gtk_xft_dpi((scale * 96.0 * 1024.0).round() as i32);
    restore
}

/// The German translation of `text`, a message of the source (of a plural:
/// its plural form); `None` if it isn't one. Translations can't be turned on
/// in a test: they are chosen once for the whole process.
pub(crate) fn german(text: &str) -> Option<&'static str> {
    let catalog =
        CATALOG.get_or_init(|| parse_catalog(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../po/de.po"))));
    catalog.get(text).map(String::as_str)
}

/// The German translation of `text` in the message context `context`
/// (`msgctxt`, as `pgettext` and `context=` in `.ui` files give it).
pub(crate) fn german_in(context: &str, text: &str) -> Option<&'static str> {
    german(&with_context(context, text))
}

/// The key of a message with a context, as gettext joins them.
fn with_context(context: &str, text: &str) -> String {
    format!("{context}\u{4}{text}")
}

/// The messages of the catalog `po` and their translations; of a plural
/// both forms.
fn parse_catalog(po: &str) -> HashMap<String, String> {
    let parse_entry = |entry: &str| {
        let mut fields: HashMap<&str, String> = HashMap::new();
        let mut field = "";
        for line in entry.lines().filter(|line| !line.starts_with('#')) {
            // `msgid "text"`, continued by lines of only `"text"`.
            let Some((keyword, text)) = line.split_once('"') else { return Vec::new() };
            field = if keyword.is_empty() { field } else { keyword.trim_end() };
            let Some(text) = text.strip_suffix('"') else { return Vec::new() };
            fields.entry(field).or_default().push_str(&text.replace("\\n", "\n").replace("\\\"", "\""));
        }
        let mut messages = Vec::new();
        // The header is the translation of the empty message. A message
        // with a context is another message than the same text without.
        let context = fields.remove("msgctxt");
        let keyed = |message: String| match &context {
            Some(context) => with_context(context, &message),
            None => message,
        };
        if let Some(message) = fields.remove("msgid").filter(|message| !message.is_empty()).map(&keyed) {
            match fields.remove("msgid_plural") {
                Some(plural) => {
                    messages.extend(fields.remove("msgstr[0]").map(|singular| (message, singular)));
                    messages.extend(fields.remove("msgstr[1]").map(|translation| (keyed(plural), translation)));
                }
                None => messages.extend(fields.remove("msgstr").map(|translation| (message, translation))),
            }
        }
        messages
    };
    po.split("\n\n").flat_map(parse_entry).collect()
}

/// A message of the source with placeholders ("{amount} credited"): its
/// pieces of text between them, and its translation.
struct Template {
    /// The text before the first placeholder, then each placeholder's name
    /// and the text after it.
    pieces: Vec<(Option<String>, String)>,
    translation: &'static str,
}

impl Template {
    /// `message` with placeholders, unless it has none or so little text of
    /// its own ("{a} · {b}") that it would fit any text.
    fn of(message: &str, translation: &'static str) -> Option<Self> {
        let mut pieces = Vec::new();
        let (first, mut rest) = message.split_once('{')?;
        pieces.push((None, first.to_owned()));
        while !rest.is_empty() {
            let (name, after) = rest.split_once('}')?;
            let (text, next) = after.split_once('{').unwrap_or((after, ""));
            pieces.push((Some(name.to_owned()), text.to_owned()));
            rest = next;
        }
        let letters = pieces.iter().flat_map(|(_, text)| text.chars()).filter(|c| c.is_alphabetic()).count();
        (letters >= 3).then_some(Template { pieces, translation })
    }

    /// The translation of `text`, if it is the message with its
    /// placeholders filled in.
    fn translate(&self, text: &str) -> Option<String> {
        let (_, first) = &self.pieces[0];
        let mut rest = text.strip_prefix(first.as_str())?;
        let mut filled = Vec::new();
        for (index, (name, after)) in self.pieces.iter().enumerate().skip(1) {
            let last = index == self.pieces.len() - 1;
            let end = match (after.is_empty(), last) {
                (_, true) => rest.strip_suffix(after.as_str())?.len(),
                (true, false) => return None,
                (false, false) => rest.find(after.as_str())?,
            };
            filled.push((name.as_deref()?, &rest[..end]));
            rest = &rest[end + after.len()..];
        }
        let mut translated = self.translation.to_owned();
        for (name, value) in filled {
            translated = translated.replace(&format!("{{{name}}}"), value);
        }
        Some(translated)
    }
}

/// The German translation of `text` as the app would show it: a message of
/// the source, one with its placeholders filled in, or, line by line and
/// between " · ", made of such messages. Else `text` as it is.
pub(crate) fn german_text(text: &str) -> String {
    static TEMPLATES: OnceLock<Vec<Template>> = OnceLock::new();
    let templates = TEMPLATES.get_or_init(|| {
        let catalog =
            CATALOG.get_or_init(|| parse_catalog(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../po/de.po"))));
        let mut templates: Vec<Template> =
            catalog.iter().filter_map(|(message, translation)| Template::of(message, translation)).collect();
        // The one with the most text of its own fits best; always the same.
        let own = |template: &Template| template.pieces.iter().map(|(_, text)| text.len()).sum::<usize>();
        templates.sort_by(|a, b| own(b).cmp(&own(a)).then_with(|| a.translation.cmp(b.translation)));
        templates
    });
    let piece = |piece: &str| {
        german(piece)
            .map(str::to_owned)
            .or_else(|| templates.iter().find_map(|template| template.translate(piece)))
            .unwrap_or_else(|| piece.to_owned())
    };
    if let Some(whole) = german(text) {
        return whole.to_owned();
    }
    let line = |line: &str| line.split(" · ").map(piece).collect::<Vec<_>>().join(" · ");
    text.split('\n').map(line).collect::<Vec<_>>().join("\n")
}

static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Shows the labels in `widget` in German whose text is a message of the
/// source, or made of such (see [`german_text`]).
pub(crate) fn show_german(widget: &gtk::Widget) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        let text = german_text(&label.label());
        if text != label.label() {
            label.set_label(&text);
        }
    }
    std::iter::successors(widget.first_child(), gtk::Widget::next_sibling).for_each(|child| show_german(&child));
}

/// Fails if a row of a dialog for one of `rows`, in English or in German
/// (its title must have a translation; note and value are translated where
/// they are made of messages, see [`german_text`]), doesn't fit the least
/// window or is broken without need, at any text size. Skipped without a
/// display.
pub(crate) fn assert_rows_fit(rows: Vec<DetailTexts>) {
    let translated = |title: &str| german(title).unwrap_or_else(|| panic!("no translation: {title}")).into();
    rows_fit(rows, translated);
}

/// [`assert_rows_fit`] for rows named by what the bank says (the names of
/// the payments of a batch, the bank's names for its values): their titles
/// are the same in German, or made of messages.
pub(crate) fn assert_named_rows_fit(rows: Vec<DetailTexts>) {
    rows_fit(rows, german_text);
}

fn rows_fit(rows: Vec<DetailTexts>, translated: fn(&str) -> String) {
    with_gtk(move || {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let _scaled = text_scale(scale);
            for texts in &rows {
                let in_german = DetailTexts {
                    title: if texts.title.is_empty() { String::new() } else { translated(&texts.title) },
                    note: texts.note.as_deref().map(german_text),
                    value: match texts.value.iban {
                        None => kontofux_app::iban_text::IbanText::plain(german_text(&texts.value.text)),
                        Some(_) => texts.value.clone(),
                    },
                    ..texts.clone()
                };
                for texts in [texts.clone(), in_german] {
                    let title = texts.title.clone();
                    let row = detail_row(&texts, &[]);
                    // The least window's, less the margins of a dialog.
                    for room in [360 - 2 * 12, 560, 1200] {
                        let least = row.measure(gtk::Orientation::Horizontal, -1).0;
                        assert!(least <= room, "{title}, {scale}, {room}: {least}");
                        let needless = needless_breaks(&row, room);
                        assert!(needless.is_empty(), "{title}, {scale}, {room}: {needless:?}");
                    }
                }
            }
        }
    });
}

/// Lays `widget` out `room` wide, as a list does its rows, and lists every
/// text in it that is broken without need: into several lines although all of
/// the widget fits beside each other in whole lines; inside a word that would
/// fit the width its label can have; in a button that could have room for its
/// line; or, in a text to copy, with a hyphen
/// that isn't in it (in an IBAN or a reference it reads like a part of it).
pub(crate) fn needless_breaks(widget: &impl IsA<gtk::Widget>, room: i32) -> Vec<String> {
    let widget = widget.as_ref();
    let (least, natural, ..) = widget.measure(gtk::Orientation::Horizontal, -1);
    let width = room.max(least);
    let height = widget.measure(gtk::Orientation::Vertical, width).0;
    widget.allocate(width, height, -1, None);
    let mut breaks = Vec::new();
    for label in labels(widget) {
        let (text, layout) = (label.text(), label.layout());
        let lines: Vec<_> = (0..layout.line_count()).filter_map(|line| layout.line_readonly(line)).collect();
        if natural <= width && lines.len() > text.split('\n').count() {
            breaks.push(format!("“{text}” is in {} lines although there is room", lines.len()));
        }
        // What the label could have if everything else were as narrow as it
        // can be.
        let (label_least, label_natural, ..) = label.measure(gtk::Orientation::Horizontal, -1);
        let most = label_least + width - least;
        if label.ancestor(gtk::Button::static_type()).is_some() && label_natural <= most && lines.len() > 1 {
            breaks.push(format!("the button “{text}” is in {} lines, {label_natural} of {most} wide", lines.len()));
        }
        for line in &lines {
            let start = line.start_index() as usize;
            if let Some(word) = word_broken_at(&layout, &text, start).filter(|(_, width)| *width <= most) {
                breaks.push(format!("“{}” is broken, {} of {most} wide", word.0, word.1));
            }
        }
        if label.is_selectable() && shows_added_hyphens(&layout, &text) {
            breaks.push(format!("“{text}” is shown with hyphens it doesn't have"));
        }
    }
    breaks
}

/// The word of `text`, shown by `layout`, in the middle of which the byte
/// `at` is, and its width; `None` between words (or after a hyphen).
fn word_broken_at(layout: &gtk::pango::Layout, text: &str, at: usize) -> Option<(String, i32)> {
    // Lines may break after a hyphen, but not before a digit (UAX #14): the
    // whole of "2026-11-10" is one word.
    let ends_word = |end: usize| {
        let next = text[end..].chars().next();
        match text[..end].chars().next_back() {
            Some('-' | '–') => next.is_none_or(|c| !c.is_ascii_digit()),
            Some(c) => {
                c == '/'
                    || (c.is_whitespace() && c != '\u{a0}')
                    || next.is_some_and(|c| c.is_whitespace() && c != '\u{a0}')
            }
            None => true,
        }
    };
    if at >= text.len() || ends_word(at) {
        return None;
    }
    let ends = || text.char_indices().map(|(index, _)| index).chain([text.len()]);
    let start = ends().rfind(|end| *end < at && ends_word(*end)).unwrap_or(0);
    let end = ends().find(|end| *end > at && ends_word(*end)).unwrap_or(text.len());
    let whole = layout.copy();
    whole.set_width(-1);
    let x = |byte: usize| i32::try_from(byte).map_or(0, |byte| whole.index_to_pos(byte).x());
    let width = (x(end) - x(start)) / gtk::pango::SCALE + 1;
    Some((text[start..end].to_owned(), width))
}

/// Whether `layout` shows hyphens in places where it breaks `text` that the
/// text doesn't have: more glyphs than characters.
fn shows_added_hyphens(layout: &gtk::pango::Layout, text: &str) -> bool {
    let mut iter = layout.iter();
    loop {
        if let Some(run) = iter.run_readonly() {
            let (start, length) = (run.item().offset() as usize, run.item().length() as usize);
            let characters = text[start..start + length].chars().count();
            if run.glyph_string().num_glyphs() as usize > characters {
                return true;
            }
        }
        if !iter.next_run() {
            return false;
        }
    }
}

/// The lines the label showing `text` in `widget` takes once `widget` is
/// laid out `room` wide (or as narrow as it can be, if that is wider).
pub(crate) fn lines_of(widget: &impl IsA<gtk::Widget>, text: &str, room: i32) -> i32 {
    let widget = widget.as_ref();
    let least = widget.measure(gtk::Orientation::Horizontal, -1).0;
    let width = room.max(least);
    widget.allocate(width, widget.measure(gtk::Orientation::Vertical, width).0, -1, None);
    let labels = labels(widget);
    let label = labels.iter().find(|label| label.text() == text).unwrap_or_else(|| panic!("“{text}” is shown"));
    label.layout().line_count()
}

/// The labels in `widget` that are shown and have a text.
pub(crate) fn labels(widget: &gtk::Widget) -> Vec<gtk::Label> {
    if !widget.is_visible() {
        return Vec::new();
    }
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        return if label.text().is_empty() { Vec::new() } else { vec![label.clone()] };
    }
    let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
    children.flat_map(|child| labels(&child)).collect()
}

/// The shortcuts `widget` handles itself.
pub(crate) fn shortcuts(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Shortcut> {
    let controllers = widget.observe_controllers();
    let controllers = controllers.iter::<glib::Object>().flatten();
    controllers
        .filter_map(|controller| controller.downcast::<gtk::ShortcutController>().ok())
        .flat_map(|controller| controller.iter::<glib::Object>().flatten().collect::<Vec<_>>())
        .filter_map(|shortcut| shortcut.downcast().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_made_of_messages_are_shown_in_german() {
        assert_eq!(german_text("Booked"), german("Booked").unwrap());
        let credited = german("{amount} credited").unwrap().replace("{amount}", "0,50 €");
        let charged = german("{amount} charged").unwrap().replace("{amount}", "1,50 €");
        assert_eq!(german_text("1,50 € charged\n0,50 € credited"), format!("{charged}\n{credited}"));
        assert_eq!(german_text("Not a message"), "Not a message");
        assert_eq!(german_text("DE02120300000000202051 · Main Account"), "DE02120300000000202051 · Main Account");
    }

    #[test]
    fn a_message_with_a_context_has_its_own_translation() {
        assert_eq!(german_in("view switcher", "Statements"), Some("Auszüge"));
        assert_eq!(german("Statements"), Some("Kontoauszüge"));
        assert_eq!(german_in("no such context", "Statements"), None);
    }
}
