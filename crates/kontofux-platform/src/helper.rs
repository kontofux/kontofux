/* helper.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Starting the bank helper: one process per bank operation, started with
//! exactly the arguments and environment given, a working directory of
//! its own, its three standard channels as pipes and, on Unix, no other
//! descriptor of the app (Windows: see below; docs/architecture.md, "Bank
//! helper process"; docs/threat-model.md §6).
//!
//! Nothing here blocks the caller's (UI) thread. Four threads per helper do
//! the blocking calls and hand their results over through channels whose
//! futures the UI thread awaits, as `kontofux-app`'s worker threads do:
//!
//! - [`Input`]: what the UI thread queues is written to the helper's
//!   standard input by a writer thread, in order; [`Input::close`] closes
//!   the pipe once everything queued is written.
//! - [`Output`] (standard output and standard error): a reader thread per
//!   pipe reads chunks of up to [`CHUNK_LEN`] bytes and hands each, whole,
//!   to the UI thread; [`Output::read`] takes them from there. At most
//!   [`CHUNKS_AHEAD`] chunks wait unread, so a helper that writes faster
//!   than the app reads blocks on its pipe, as it would without threads.
//! - [`Process`]: a waiter thread notices the end of the process; the UI
//!   thread kills it, awaits it ([`Process::wait`]) or asks for its exit
//!   status. The process is reaped only by that thread and only while the
//!   kill is excluded, so a kill can never reach another process that got
//!   its id.
//!
//! Chunks are wiped when dropped: the helper's messages carry the bank's
//! data, the app's carry PINs and TANs.
//!
//! Per system:
//!
//! - Unix (Linux, macOS): working directory `/`. In the child, before the
//!   helper's program is run, every descriptor from 3 up is marked
//!   close-on-exec, so the helper starts with descriptors 0 to 2 only,
//!   whatever the app had open without that flag (GLib's spawn closed
//!   them); signals the app may have ignored start with their default
//!   action (see `unix.rs`). The helper closes inherited descriptors itself
//!   as its first action, which stays the primary guarantee.
//! - Windows: the environment also gets `SystemRoot`, which Windows' own
//!   libraries need, and the working directory is the system directory.
//!   No confinement yet (no Windows helper exists), and every inheritable
//!   handle of the app is inherited besides the three pipes (an explicit
//!   `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` comes with the Windows helper).

use std::cell::RefCell;
use std::ffi::OsString;
use std::future::{poll_fn, Future};
use std::io::{self, Read, Write};
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use futures_channel::mpsc as chunk_channel;
use zeroize::{Zeroize, Zeroizing};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;

#[cfg(test)]
mod tests;

/// Largest chunk a reader thread hands over at once.
pub const CHUNK_LEN: usize = 64 << 10;

/// How many chunks of one pipe may wait unread (the channel's own slot for
/// its reader thread comes on top).
pub const CHUNKS_AHEAD: usize = 2;

/// How often the waiter thread checks for the helper's end where the system
/// offers no way to wait for it without reaping it.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A started helper: its three standard channels and the process.
pub struct Helper {
    pub stdin: Input,
    pub stdout: Output,
    pub stderr: Output,
    pub process: Process,
}

/// Starts `program` (an absolute path) with `args` and exactly
/// `environment` (plus, on Windows, `SystemRoot`), see the module
/// documentation. An error if the program can't be started; nothing of it
/// is left running then.
pub fn start(program: &Path, args: &[OsString], environment: &[(OsString, OsString)]) -> io::Result<Helper> {
    if !program.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the helper's path is not absolute"));
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(environment.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    system::prepare(&mut command, environment)?;
    let mut child = command.spawn()?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let process = Process::watch(child)?;
    let channels = match pipes {
        (Some(stdin), Some(stdout), Some(stderr)) => Input::from_writer(stdin).and_then(|input| {
            Ok((input, Output::start("helper-stdout", stdout)?, Output::start("helper-stderr", stderr)?))
        }),
        _ => Err(io::Error::other("the helper's pipes are missing")),
    };
    match channels {
        Ok((stdin, stdout, stderr)) => Ok(Helper { stdin, stdout, stderr, process }),
        Err(e) => {
            // Its pipes are closed by now; the waiter thread reaps it.
            let _ = process.kill();
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Standard input
// ---------------------------------------------------------------------------

/// The helper's standard input, written by its writer thread.
pub struct Input {
    queue: RefCell<Option<mpsc::Sender<Zeroizing<Vec<u8>>>>>,
}

impl Input {
    /// An input that writes to `writer` (the helper's standard input, or
    /// in tests the writing end of an in-process pipe) on a writer thread
    /// of its own, as [`start`] does for a helper's.
    pub fn from_writer(writer: impl Write + Send + 'static) -> io::Result<Self> {
        let (queue, queued) = mpsc::channel();
        thread::Builder::new().name("helper-stdin".into()).spawn(move || write_queued(writer, queued))?;
        Ok(Self { queue: RefCell::new(Some(queue)) })
    }

    /// Queues `bytes` to be written after everything queued before; never
    /// blocks. Once the input is closed or a write failed, `bytes` are
    /// dropped (and wiped).
    pub fn send(&self, bytes: Zeroizing<Vec<u8>>) {
        if let Some(queue) = self.queue.borrow().as_ref() {
            // Gone if writing failed: dropped with the error.
            let _ = queue.send(bytes);
        }
    }

    /// Closes the helper's standard input once everything queued is
    /// written; later [`Self::send`]s are dropped.
    pub fn close(&self) {
        self.queue.borrow_mut().take();
    }
}

/// The writer thread: writes what is queued until the queue is closed and
/// empty, then closes `writer`. After a failed write (some bytes may have
/// gone: the helper got a truncated message) nothing more is written and
/// whatever is queued is dropped.
fn write_queued(mut writer: impl Write, queued: mpsc::Receiver<Zeroizing<Vec<u8>>>) {
    for bytes in queued {
        if let Err(e) = writer.write_all(&bytes).and_then(|()| writer.flush()) {
            log::warn!("Writing to the bank helper failed: {e}");
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Standard output and standard error
// ---------------------------------------------------------------------------

type Chunk = io::Result<Zeroizing<Vec<u8>>>;

/// One of the helper's output pipes, read by its reader thread.
pub struct Output {
    chunks: RefCell<chunk_channel::Receiver<Chunk>>,
    /// The rest of the chunk being read.
    pending: RefCell<Pending>,
}

#[derive(Default)]
struct Pending {
    bytes: Zeroizing<Vec<u8>>,
    start: usize,
}

impl Pending {
    /// Moves as many bytes as fit into `buffer`; how many.
    fn take_into(&mut self, buffer: &mut [u8]) -> usize {
        let rest = &self.bytes[self.start..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.start += count;
        count
    }
}

impl Output {
    /// An output read from `reader` (in tests the reading end of an
    /// in-process pipe) by a reader thread of its own, as [`start`] does
    /// for a helper's standard output and error. `reader` is dropped only
    /// once the reader thread is done: by then what it gave, and its end,
    /// can be read from the output.
    pub fn from_reader(reader: impl Read + Send + 'static) -> io::Result<Self> {
        Self::start("helper-output", reader)
    }

    fn start(name: &str, reader: impl Read + Send + 'static) -> io::Result<Self> {
        let (sender, chunks) = chunk_channel::channel(CHUNKS_AHEAD);
        thread::Builder::new().name(name.into()).spawn(move || forward_chunks(reader, sender))?;
        Ok(Self { chunks: RefCell::new(chunks), pending: RefCell::default() })
    }

    /// Reads up to `buffer.len()` bytes as they arrive: the number read, 0
    /// at the end of the stream (the helper closed it or ended, or a read
    /// failed before). Fewer bytes than asked for are no end.
    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let read = self.pending.borrow_mut().take_into(buffer);
            if read > 0 {
                return Ok(read);
            }
            let next = poll_fn(|context| {
                let mut chunks = self.chunks.borrow_mut();
                let mut next = chunks.recv();
                Pin::new(&mut next).poll(context)
            })
            .await;
            match next {
                // The previous chunk is wiped as it is replaced.
                Ok(Ok(bytes)) => *self.pending.borrow_mut() = Pending { bytes, start: 0 },
                Ok(Err(e)) => return Err(e),
                // The reader thread is done.
                Err(_) => return Ok(0),
            }
        }
    }
}

/// A reader thread: hands what `reader` gives to `chunks` until the end of
/// the stream, a read error (handed over too) or until nobody reads any
/// more. Waits while [`CHUNKS_AHEAD`] chunks are unread. `reader` is
/// dropped after `chunks` (parameters drop in reverse order), so after the
/// end was handed over (see [`Output::from_reader`]).
fn forward_chunks(mut reader: impl Read, mut chunks: chunk_channel::Sender<Chunk>) {
    let mut buffer = Zeroizing::new(vec![0u8; CHUNK_LEN]);
    loop {
        let chunk = match reader.read(&mut buffer[..]) {
            Ok(0) => return,
            Ok(read) => {
                let chunk = Zeroizing::new(buffer[..read].to_vec());
                buffer[..read].zeroize();
                Ok(chunk)
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => Err(e),
        };
        let failed = chunk.is_err();
        if !send_waiting(&mut chunks, chunk) || failed {
            return;
        }
    }
}

/// Sends `item`, parking this thread while the channel is full; `false`
/// once the receiving side is gone.
fn send_waiting<T>(sender: &mut chunk_channel::Sender<T>, item: T) -> bool {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match sender.poll_ready(&mut context) {
            Poll::Ready(Ok(())) => return sender.start_send(item).is_ok(),
            Poll::Ready(Err(_)) => return false,
            // Woken when a slot is free or the receiver is gone; a spurious
            // wake-up just asks again.
            Poll::Pending => thread::park(),
        }
    }
}

/// Wakes a thread parked in [`send_waiting`].
struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

// ---------------------------------------------------------------------------
// The process
// ---------------------------------------------------------------------------

/// The helper's process: kill it, wait for it, ask how it ended.
pub struct Process {
    id: u32,
    state: Arc<Mutex<ProcessState>>,
}

struct ProcessState {
    child: Child,
    /// `Some` once it ended and was reaped: its status, `None` if that
    /// couldn't be read.
    ended: Option<Option<ExitStatus>>,
    /// Who waits for the end.
    waiting: Vec<Waker>,
}

fn lock(state: &Mutex<ProcessState>) -> MutexGuard<'_, ProcessState> {
    // Nothing panics while holding it; its data is consistent anyway.
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Process {
    /// Starts the waiter thread for `child`; if it can't start, `child` is
    /// killed and reaped.
    fn watch(child: Child) -> io::Result<Self> {
        let id = child.id();
        let state = Arc::new(Mutex::new(ProcessState { child, ended: None, waiting: Vec::new() }));
        let watched = Arc::clone(&state);
        let started = thread::Builder::new().name("helper-wait".into()).spawn(move || wait_for_end(&watched, id));
        if let Err(e) = started {
            let mut state = lock(&state);
            let _ = state.child.kill();
            // Killed, it ends at once.
            let _ = state.child.wait();
            return Err(e);
        }
        Ok(Self { id, state })
    }

    /// The process id (for the log).
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Kills the process at once (Unix: `SIGKILL`); nothing if it has
    /// ended already.
    pub fn kill(&self) -> io::Result<()> {
        let mut state = lock(&self.state);
        if state.ended.is_some() {
            return Ok(());
        }
        // Not reaped yet, so the id is still this process's (or its
        // zombie's), never another's.
        state.child.kill()
    }

    /// Whether the process has ended (and was reaped).
    pub fn has_ended(&self) -> bool {
        lock(&self.state).ended.is_some()
    }

    /// How the process ended; `None` while it runs, or if its status could
    /// not be read.
    pub fn exit_status(&self) -> Option<ExitStatus> {
        lock(&self.state).ended.flatten()
    }

    /// Resolves once the process has ended, with its exit status (`None`
    /// if that could not be read).
    pub fn wait(&self) -> impl Future<Output = Option<ExitStatus>> + 'static {
        let state = Arc::clone(&self.state);
        poll_fn(move |context| {
            let mut state = lock(&state);
            if let Some(status) = state.ended {
                return Poll::Ready(status);
            }
            if !state.waiting.iter().any(|waker| waker.will_wake(context.waker())) {
                state.waiting.push(context.waker().clone());
            }
            Poll::Pending
        })
    }
}

/// The waiter thread: waits until the process has ended, then reaps it
/// while no kill can run, and wakes whoever waits. Nothing blocks while the
/// lock is held, so a kill or a question about the end never waits for
/// the process.
fn wait_for_end(state: &Mutex<ProcessState>, id: u32) {
    match system::wait_until_ended(id) {
        Ok(()) => {
            let mut locked = lock(state);
            // It has ended, so this reaps it (a system whose wait returned
            // early finds it still running: checked regularly then).
            match locked.child.try_wait() {
                Ok(Some(status)) => set_ended(locked, Some(status)),
                Ok(None) => {
                    drop(locked);
                    poll_until_ended(state);
                }
                Err(e) => {
                    log::warn!("Could not read the bank helper's exit status: {e}");
                    set_ended(locked, None);
                }
            }
        }
        Err(e) => {
            if e.kind() != io::ErrorKind::Unsupported {
                log::warn!("Can't wait for the bank helper ({e}); checking for its end regularly instead");
            }
            poll_until_ended(state);
        }
    }
}

/// Checks every [`POLL_INTERVAL`] whether the process has ended (reaping
/// it, while no kill can run).
fn poll_until_ended(state: &Mutex<ProcessState>) {
    loop {
        let mut locked = lock(state);
        match locked.child.try_wait() {
            Ok(Some(status)) => return set_ended(locked, Some(status)),
            Ok(None) => {}
            Err(e) => {
                log::warn!("Can't tell whether the bank helper has ended: {e}");
                return set_ended(locked, None);
            }
        }
        drop(locked);
        thread::sleep(POLL_INTERVAL);
    }
}

fn set_ended(mut state: MutexGuard<'_, ProcessState>, status: Option<ExitStatus>) {
    state.ended = Some(status);
    let waiting = std::mem::take(&mut state.waiting);
    drop(state);
    waiting.into_iter().for_each(Waker::wake);
}

/// A system without a helper launcher yet: nothing can be started.
#[cfg(not(any(unix, windows)))]
mod system {
    use std::ffi::OsString;
    use std::io;
    use std::process::Command;

    pub(super) fn prepare(_command: &mut Command, _environment: &[(OsString, OsString)]) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "the bank helper can't be started on this system"))
    }

    pub(super) fn wait_until_ended(_id: u32) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
