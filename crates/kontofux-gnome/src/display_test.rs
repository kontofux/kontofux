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
/// widgets made until the result is dropped; on the GTK thread.
pub(crate) fn text_scale(scale: f64) -> impl Drop {
    struct Restore(gtk::Settings, i32);
    impl Drop for Restore {
        fn drop(&mut self) {
            self.0.set_gtk_xft_dpi(self.1);
        }
    }
    let settings = gtk::Settings::default().expect("tests of text sizes have a display");
    let restore = Restore(settings.clone(), settings.gtk_xft_dpi());
    // 96 dots per inch, in 1024ths.
    settings.set_gtk_xft_dpi((scale * 96.0 * 1024.0).round() as i32);
    restore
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
