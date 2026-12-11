/* display_test.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Runs the few tests that need real widgets. GTK works only on the thread
// that initialised it, while every test has a thread of its own, so they
// share one GTK thread. They never show a window and never simulate input.

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send>;

/// The GTK thread's jobs; `None` without a display.
fn gtk_thread() -> Option<mpsc::Sender<Job>> {
    static THREAD: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
    let jobs = THREAD.get_or_init(|| {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (ready, initialised) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = ready.send(adw::init().is_ok());
            queue.into_iter().for_each(|job| job());
        });
        initialised.recv().unwrap_or(false).then(|| Mutex::new(jobs))
    });
    jobs.as_ref().map(|jobs| jobs.lock().expect("no test panics while sending").clone())
}

/// Runs `test` with GTK and libadwaita initialised; skips it (and says so)
/// without a display, as on the CI machines: what it guards must have a
/// test that needs none, too.
pub(crate) fn with_gtk(test: impl FnOnce() + Send + 'static) {
    let Some(jobs) = gtk_thread() else {
        eprintln!("skipped: no display");
        return;
    };
    let (done, result) = mpsc::channel();
    let job = move || {
        let _ = done.send(catch_unwind(AssertUnwindSafe(test)));
    };
    jobs.send(Box::new(job)).expect("the GTK thread runs");
    if let Err(panic) = result.recv().expect("the GTK thread answers") {
        resume_unwind(panic);
    }
}
