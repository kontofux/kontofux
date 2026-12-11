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
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    let catalog =
        CATALOG.get_or_init(|| parse_catalog(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../po/de.po"))));
    catalog.get(text).map(String::as_str)
}

/// The messages of the catalog `po` and their translations.
fn parse_catalog(po: &str) -> HashMap<String, String> {
    let parse_entry = |entry: &str| {
        let mut fields: HashMap<&str, String> = HashMap::new();
        let mut field = "";
        for line in entry.lines().filter(|line| !line.starts_with('#')) {
            // `msgid "text"`, continued by lines of only `"text"`.
            let (keyword, text) = line.split_once('"')?;
            field = if keyword.is_empty() { field } else { keyword.trim_end() };
            let text = text.strip_suffix('"')?.replace("\\n", "\n").replace("\\\"", "\"");
            fields.entry(field).or_default().push_str(&text);
        }
        // The header is the translation of the empty message.
        let message = fields.remove("msgid_plural").or_else(|| fields.remove("msgid")).filter(|m| !m.is_empty())?;
        Some((message, fields.remove("msgstr[1]").or_else(|| fields.remove("msgstr"))?))
    };
    po.split("\n\n").filter_map(parse_entry).collect()
}

/// Shows the labels in `widget` in German whose text is a message of the
/// source.
pub(crate) fn show_german(widget: &gtk::Widget) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        if let Some(text) = german(&label.label()) {
            label.set_label(text);
        }
    }
    std::iter::successors(widget.first_child(), gtk::Widget::next_sibling).for_each(|child| show_german(&child));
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
