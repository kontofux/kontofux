/* mod.rs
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

// What the tests of the application drive it with: a host with a manual
// clock, recorded timers and its own executor, an observer that writes
// down what it hears, and temporary directories.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};

use kontofux_app::application::{App, AppObserver, Notice, ObserverToken, SaveFinished, StartSettings, Unlocked};
use kontofux_app::change::{Changed, Touched};
use kontofux_app::host::{Host, KeepAlive, LocalFuture, SessionEndInhibitor, TimerId};
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::paths::AppDirs;
use kontofux_core::{Date, Settings};

/// The password of the test databases.
pub const PASSWORD: &str = "correct horse battery staple";

/// How long a test waits for a worker thread before it fails.
const PATIENCE: Duration = Duration::from_secs(60);

/// A fresh, self-removing directory below the system's temporary one.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        loop {
            // Random per process and call (the standard library seeds it
            // from the system); `create_dir` never reuses what exists.
            let suffix = RandomState::new().hash_one(label);
            let dir = std::env::temp_dir().join(format!("kontofux-app-test-{label}-{suffix:016x}"));
            match std::fs::create_dir(&dir) {
                Ok(()) => return TempDir(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("can't create a test directory: {e}"),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Timer {
    due: Instant,
    callback: Box<dyn FnOnce()>,
}

struct TaskWaker {
    task: usize,
    ready: mpsc::Sender<usize>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        // The receiver is gone with the host: nothing left to run.
        let _ = self.ready.send(self.task);
    }
}

/// Keeps count of the keep-alive guards that live.
struct Counted(Rc<Cell<usize>>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// A host whose time moves only when a test says so; its timers, idle
/// callbacks and futures run on the test's thread, only while the test
/// runs them.
pub struct FakeHost {
    now: Cell<Instant>,
    last_id: Cell<u64>,
    timers: RefCell<BTreeMap<u64, Timer>>,
    idle: RefCell<VecDeque<Box<dyn FnOnce()>>>,
    tasks: RefCell<BTreeMap<usize, LocalFuture>>,
    ready_sender: mpsc::Sender<usize>,
    ready: mpsc::Receiver<usize>,
    kept_alive: Rc<Cell<usize>>,
    inhibitors: RefCell<Vec<(SessionEndInhibitor, String)>>,
}

impl FakeHost {
    pub fn new() -> Rc<Self> {
        let (ready_sender, ready) = mpsc::channel();
        Rc::new(FakeHost {
            now: Cell::new(Instant::now()),
            last_id: Cell::new(0),
            timers: RefCell::default(),
            idle: RefCell::default(),
            tasks: RefCell::default(),
            ready_sender,
            ready,
            kept_alive: Rc::new(Cell::new(0)),
            inhibitors: RefCell::default(),
        })
    }

    fn next_id(&self) -> u64 {
        self.last_id.set(self.last_id.get() + 1);
        self.last_id.get()
    }

    /// How long until each timer fires, soonest first.
    pub fn timers(&self) -> Vec<Duration> {
        let now = self.now.get();
        let mut left: Vec<Duration> =
            self.timers.borrow().values().map(|timer| timer.due.saturating_duration_since(now)).collect();
        left.sort();
        left
    }

    /// The futures spawned that haven't ended.
    pub fn tasks(&self) -> usize {
        self.tasks.borrow().len()
    }

    /// The keep-alive guards that live.
    pub fn kept_alive(&self) -> usize {
        self.kept_alive.get()
    }

    /// The reasons of the session-end inhibitors held now.
    pub fn inhibitors(&self) -> Vec<String> {
        self.inhibitors.borrow().iter().map(|(_, reason)| reason.clone()).collect()
    }

    /// Moves the clock on by `by`, firing the timers that come due on the
    /// way (in order, each at its time), and runs what is ready.
    pub fn advance(&self, by: Duration) {
        let end = self.now.get() + by;
        loop {
            self.run_ready();
            let due = {
                let timers = self.timers.borrow();
                timers
                    .iter()
                    .filter(|(_, timer)| timer.due <= end)
                    .min_by_key(|(id, timer)| (timer.due, **id))
                    .map(|(id, _)| *id)
            };
            let Some(id) = due else { break };
            let timer = self.timers.borrow_mut().remove(&id).expect("a timer just found");
            self.now.set(self.now.get().max(timer.due));
            (timer.callback)();
        }
        self.now.set(end);
        self.run_ready();
    }

    /// Runs the futures that can go on and the idle callbacks, until none
    /// can; doesn't wait for worker threads.
    pub fn run_ready(&self) {
        loop {
            let mut ran = false;
            while let Ok(task) = self.ready.try_recv() {
                self.poll(task);
                ran = true;
            }
            let idle = self.idle.borrow_mut().pop_front();
            if let Some(callback) = idle {
                callback();
                ran = true;
            }
            if !ran {
                break;
            }
        }
    }

    /// Runs what is ready and waits for worker threads until `done`.
    pub fn run_until(&self, mut done: impl FnMut() -> bool) {
        loop {
            self.run_ready();
            if done() {
                return;
            }
            let task = self.ready.recv_timeout(PATIENCE).expect("nothing happened that the test waits for");
            self.poll(task);
        }
    }

    /// Runs `future` to its end, with whatever else runs meanwhile.
    pub fn wait<T: 'static>(&self, future: impl Future<Output = T> + 'static) -> T {
        let result = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&result);
        self.spawn(Box::pin(async move {
            let value = future.await;
            slot.replace(Some(value));
        }));
        self.run_until(|| result.borrow().is_some());
        result.take().expect("the future ended")
    }

    fn poll(&self, task: usize) {
        // Taken out while it runs: it may spawn another one.
        let Some(mut future) = self.tasks.borrow_mut().remove(&task) else { return };
        let waker = Waker::from(Arc::new(TaskWaker { task, ready: self.ready_sender.clone() }));
        if future.as_mut().poll(&mut Context::from_waker(&waker)).is_pending() {
            self.tasks.borrow_mut().insert(task, future);
        }
    }

    /// Drops every timer, callback and future: they hold the application,
    /// which holds the host.
    pub fn clear(&self) {
        self.timers.take();
        self.idle.take();
        self.tasks.take();
    }
}

impl Host for FakeHost {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn spawn(&self, future: LocalFuture) {
        let task = usize::try_from(self.next_id()).expect("few tasks");
        self.tasks.borrow_mut().insert(task, future);
        self.ready_sender.send(task).expect("the host has the receiver");
    }

    fn call_later(&self, delay: Duration, callback: Box<dyn FnOnce()>) -> TimerId {
        let id = self.next_id();
        self.timers.borrow_mut().insert(id, Timer { due: self.now.get() + delay, callback });
        TimerId::new(id)
    }

    fn cancel(&self, timer: TimerId) {
        self.timers.borrow_mut().remove(&timer.get());
    }

    fn call_when_idle(&self, callback: Box<dyn FnOnce()>) {
        self.idle.borrow_mut().push_back(callback);
    }

    fn keep_alive(&self) -> KeepAlive {
        self.kept_alive.set(self.kept_alive.get() + 1);
        KeepAlive::new(Counted(Rc::clone(&self.kept_alive)))
    }

    fn inhibit_session_end(&self, reason: String) -> Option<SessionEndInhibitor> {
        let inhibitor = SessionEndInhibitor::new(self.next_id());
        self.inhibitors.borrow_mut().push((inhibitor, reason));
        Some(inhibitor)
    }

    fn release_session_end(&self, inhibitor: SessionEndInhibitor) {
        let mut inhibitors = self.inhibitors.borrow_mut();
        let before = inhibitors.len();
        inhibitors.retain(|(held, _)| *held != inhibitor);
        assert_eq!(inhibitors.len() + 1, before, "released an inhibitor that is held");
    }
}

/// Writes down what it hears, one line per call.
#[derive(Default)]
pub struct Recorder {
    heard: RefCell<Vec<String>>,
}

impl Recorder {
    pub fn new() -> Rc<Self> {
        Rc::new(Recorder::default())
    }

    pub fn heard(&self) -> Vec<String> {
        self.heard.borrow().clone()
    }

    pub fn has_heard(&self, line: &str) -> bool {
        self.heard.borrow().iter().any(|heard| heard == line)
    }

    pub fn forget(&self) {
        self.heard.borrow_mut().clear();
    }

    pub fn note(&self, line: String) {
        self.heard.borrow_mut().push(line);
    }
}

impl AppObserver for Recorder {
    fn session_started(&self, unlocked: Unlocked) {
        let restored = match &unlocked.restored {
            Some(restored) => format!(
                ", restored with {} unfinished{}",
                restored.unfinished_orders,
                if restored.before_restore.is_some() { ", undo" } else { "" }
            ),
            None => String::new(),
        };
        self.note(format!("session started: {} interrupted{restored}", unlocked.interrupted_payments));
    }

    fn database_changed(&self, change: Changed) {
        self.note(format!("changed {:?}", change.kind));
    }

    fn analysis_published(&self, touched: Touched) {
        self.note(format!("analysis published ({})", if touched == Touched::Any { "any" } else { "some" }));
    }

    fn save_finished(&self, save: SaveFinished) {
        self.note(format!("saved: {}", save.succeeded));
    }

    fn settings_changed(&self, _: Settings) {
        self.note("settings changed".into());
    }

    fn lock_refused(&self) {
        self.note("lock refused".into());
    }

    fn locked(&self, trigger: LockTrigger) {
        self.note(format!("locked: {trigger:?}"));
    }

    fn notice(&self, notice: Notice) {
        self.note(format!("notice: {notice:?}"));
    }
}

/// An application on a test database, with a recorder registered.
pub struct Fixture {
    pub host: Rc<FakeHost>,
    pub app: App,
    pub recorder: Rc<Recorder>,
    pub token: ObserverToken,
    /// Removed last, after the application let go of its files.
    _dir: TempDir,
}

impl Fixture {
    /// The application, with a database (protected by [`PASSWORD`]) that
    /// is still locked.
    pub fn new(label: &str) -> Self {
        let fixture = Fixture::without_database(label, Settings::default());
        drop(kontofux_core::create_database(&fixture.app.dirs().database_path(), PASSWORD, None).expect("a database"));
        fixture
    }

    /// The application with `settings`, before its database is created.
    pub fn without_database(label: &str, settings: Settings) -> Self {
        let dir = TempDir::new(label);
        let dirs = AppDirs::new(dir.path().join("data"), None, dir.path().join("helper"));
        let host = FakeHost::new();
        let app = App::new(host.clone(), dirs, StartSettings { settings, writable: true });
        let recorder = Recorder::new();
        let observer: Rc<dyn AppObserver> = recorder.clone();
        let token = app.add_observer(&observer);
        Fixture { host, app, recorder, token, _dir: dir }
    }

    /// Unlocks the database; nothing heard so far is kept.
    pub fn unlocked(label: &str) -> Self {
        Fixture::unlocked_with(label, None)
    }

    /// [`Fixture::unlocked`] on a database with the demo data up to
    /// `demo_data_until`, if given.
    pub fn unlocked_with(label: &str, demo_data_until: Option<Date>) -> Self {
        let fixture = Fixture::without_database(label, Settings::default());
        let path = fixture.app.dirs().database_path();
        drop(kontofux_core::create_database(&path, PASSWORD, demo_data_until).expect("a database"));
        let unlocked = fixture.host.wait(fixture.app.unlock(PASSWORD.to_owned().into(), || true, |_| {}));
        assert!(matches!(unlocked, Ok(Some(_))), "unlocked: {unlocked:?}");
        fixture.recorder.forget();
        fixture
    }

    /// Waits until the recorder heard `line`.
    pub fn wait_to_hear(&self, line: &str) {
        self.host.run_until(|| self.recorder.has_heard(line));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.host.clear();
    }
}
