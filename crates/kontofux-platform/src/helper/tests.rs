/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The launcher's tests. Those that start a process start this test binary
//! again (never the bank helper, whose own tests start it): each such test
//! is also the child's code, run when the child's marker is in its
//! environment, and writes what it found to its standard output after
//! [`BEGIN`] (the test harness writes its own lines before).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use super::*;

/// In the child's environment: run as the child.
const CHILD: &str = "KONTOFUX_TEST_HELPER_CHILD";
/// What the child writes before its findings.
const BEGIN: &[u8] = b"<<child>>\n";

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// The child's end: its findings are written, nothing else of the test
/// harness runs.
fn exit_child(findings: &[u8], code: i32) -> ! {
    let mut stdout = io::stdout().lock();
    stdout.write_all(BEGIN).and_then(|()| stdout.write_all(findings)).and_then(|()| stdout.flush()).unwrap();
    std::process::exit(code);
}

fn pairs(environment: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    environment.iter().map(|(name, value)| (OsString::from(name), OsString::from(value))).collect()
}

/// Starts this test binary as a helper that runs only `test`, as the child.
fn start_child(test: &str, environment: &[(&str, &str)]) -> Helper {
    let args = ["--exact", &format!("helper::tests::{test}"), "--nocapture", "--test-threads=1"].map(OsString::from);
    let mut environment = pairs(environment);
    environment.push((CHILD.into(), "1".into()));
    start(&std::env::current_exe().unwrap(), &args, &environment).expect("the test binary starts")
}

/// Polls `future` on this thread, parking until it is woken.
fn block_on<T>(future: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        thread::park();
    }
}

/// Everything `output` gives until its end, read `piece` bytes at a time.
fn read_to_end(output: &Output, piece: usize) -> Vec<u8> {
    let mut all = Vec::new();
    let mut buffer = vec![0u8; piece];
    loop {
        match block_on(output.read(&mut buffer)).unwrap() {
            0 => return all,
            read => all.extend_from_slice(&buffer[..read]),
        }
    }
}

/// What the child wrote after [`BEGIN`].
fn findings(all: &[u8]) -> &[u8] {
    let start = all.windows(BEGIN.len()).position(|window| window == BEGIN).unwrap_or_else(|| {
        panic!("the child wrote no findings: {}", String::from_utf8_lossy(all));
    });
    &all[start + BEGIN.len()..]
}

/// Reads `output` until [`BEGIN`] arrived: the child runs its own code.
fn until_child_runs(output: &Output) {
    let mut all = Vec::new();
    let mut buffer = [0u8; 256];
    while !all.windows(BEGIN.len()).any(|window| window == BEGIN) {
        let read = block_on(output.read(&mut buffer)).unwrap();
        assert!(read > 0, "the child ended before running: {}", String::from_utf8_lossy(&all));
        all.extend_from_slice(&buffer[..read]);
    }
}

/// Waits until `done` holds, at most ten seconds.
fn eventually(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

// ---------------------------------------------------------------------------
// Starting a process
// ---------------------------------------------------------------------------

#[test]
fn the_helper_gets_exactly_the_given_environment_and_its_working_directory() {
    if is_child() {
        let mut findings = String::new();
        for (name, value) in std::env::vars_os() {
            findings += &format!("{}={}\n", name.to_string_lossy(), value.to_string_lossy());
        }
        findings += &format!("cwd={}\n", std::env::current_dir().unwrap().display());
        exit_child(findings.as_bytes(), 0);
    }
    let value = "with spaces = and ü";

    let helper = start_child(
        "the_helper_gets_exactly_the_given_environment_and_its_working_directory",
        &[("KONTOFUX_TEST_VALUE", value), ("LANG", "C.UTF-8")],
    );
    let all = read_to_end(&helper.stdout, 4096);
    let status = block_on(helper.process.wait());

    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    let findings = String::from_utf8(findings(&all).to_vec()).unwrap();
    let mut found: BTreeMap<&str, &str> = findings.lines().filter_map(|line| line.split_once('=')).collect();
    let cwd = PathBuf::from(found.remove("cwd").unwrap());
    if cfg!(windows) {
        let system_root = std::env::var("SystemRoot").unwrap();
        assert_eq!(found.remove("SystemRoot"), Some(system_root.as_str()));
        let expected = Path::new(&system_root).join("System32");
        assert!(cwd.to_string_lossy().eq_ignore_ascii_case(&expected.to_string_lossy()), "{}", cwd.display());
    } else {
        assert_eq!(cwd, Path::new("/"));
    }
    let expected = BTreeMap::from([(CHILD, "1"), ("KONTOFUX_TEST_VALUE", value), ("LANG", "C.UTF-8")]);
    assert_eq!(found, expected, "nothing of the app's environment, all of the given");
}

#[test]
fn the_exit_status_is_reported() {
    if is_child() {
        exit_child(b"", 3);
    }

    let helper = start_child("the_exit_status_is_reported", &[]);
    let status = block_on(helper.process.wait());

    assert_eq!(status.and_then(|status| status.code()), Some(3));
    assert!(helper.process.has_ended());
    assert_eq!(helper.process.exit_status(), status);
    assert!(helper.process.kill().is_ok(), "killing an ended process does nothing");
}

#[test]
fn a_helper_that_hangs_is_killed() {
    if is_child() {
        let mut stdout = io::stdout().lock();
        stdout.write_all(BEGIN).and_then(|()| stdout.flush()).unwrap();
        thread::sleep(Duration::from_secs(60));
        std::process::exit(0);
    }
    let helper = start_child("a_helper_that_hangs_is_killed", &[]);
    until_child_runs(&helper.stdout);
    assert!(!helper.process.has_ended());

    helper.process.kill().unwrap();
    let status = block_on(helper.process.wait()).expect("its status");

    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }
    assert!(helper.process.has_ended());
    assert_eq!(read_to_end(&helper.stdout, 256), b"", "its output ends with it");
}

/// Frames pass whole, whatever sizes the pipes and the reads cut them into,
/// in both directions; the log arrives on its own channel.
#[test]
fn large_and_partial_frames_pass_through_the_pipes() {
    if is_child() {
        io::stderr().write_all(b"a log line\n").unwrap();
        let mut stdin = io::stdin().lock();
        let mut stdout = io::stdout().lock();
        stdout.write_all(BEGIN).unwrap();
        io::copy(&mut stdin, &mut stdout).unwrap();
        stdout.flush().unwrap();
        std::process::exit(0);
    }
    let frames: Vec<Vec<u8>> = [1, 7, CHUNK_LEN - 1, CHUNK_LEN, CHUNK_LEN + 1, 3 << 20, 0, 5]
        .iter()
        .enumerate()
        .map(|(index, &len)| (0..len).map(|byte| (byte * 31 + index) as u8).collect())
        .collect();
    let helper = start_child("large_and_partial_frames_pass_through_the_pipes", &[]);

    for frame in &frames {
        helper.stdin.send(Zeroizing::new(frame.clone()));
    }
    helper.stdin.close();
    helper.stdin.send(Zeroizing::new(b"after closing".to_vec()));
    let echoed = read_to_end(&helper.stdout, 1000);
    let log = read_to_end(&helper.stderr, 7);

    assert_eq!(findings(&echoed), frames.concat(), "everything, in order, nothing after closing");
    assert!(String::from_utf8_lossy(&log).contains("a log line\n"));
    assert!(block_on(helper.process.wait()).is_some_and(|status| status.success()));
}

#[test]
fn only_an_absolute_path_is_started() {
    let error = start(Path::new("kontofux-bank-helper"), &[], &[]).err().expect("refused");

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

/// A program that can't be run is an error of the start, not a process that
/// ends at once: the child still reports a failed exec to the app.
#[test]
fn a_missing_program_is_an_error() {
    let missing = std::env::temp_dir().join("kontofux-no-such-helper").join("kontofux-bank-helper");

    let error = start(&missing, &[], &[]).err().expect("not started");

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

// ---------------------------------------------------------------------------
// Descriptors (Unix: Windows has handles, inherited only when marked)
// ---------------------------------------------------------------------------

/// The descriptor numbers (from 3 up) and the three standard ones' kinds,
/// as the child finds them: `leaked` if one of them is the file
/// `KONTOFUX_TEST_LEAK` names (`device:inode`).
#[cfg(unix)]
#[allow(unsafe_code)]
fn descriptor_findings() -> String {
    let leak = std::env::var("KONTOFUX_TEST_LEAK").unwrap();
    let mut findings = String::new();
    for descriptor in 0..1024 {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `stat` is writable memory for one stat structure; a
        // descriptor that isn't open fails with EBADF.
        if unsafe { libc::fstat(descriptor, stat.as_mut_ptr()) } != 0 {
            continue;
        }
        // SAFETY: fstat succeeded, so it filled `stat` in.
        let stat = unsafe { stat.assume_init() };
        if descriptor < 3 {
            let pipe = stat.st_mode & libc::S_IFMT == libc::S_IFIFO;
            findings += &format!("{descriptor} {}\n", if pipe { "pipe" } else { "other" });
        } else if format!("{}:{}", stat.st_dev, stat.st_ino) == leak {
            findings += "leaked\n";
        }
    }
    findings
}

/// A file opened for the test whose descriptor lacks close-on-exec, as one
/// a library opened carelessly would.
#[cfg(unix)]
struct Leaky {
    path: PathBuf,
    descriptor: libc::c_int,
    identity: String,
}

#[cfg(unix)]
impl Leaky {
    /// Opens the file with a descriptor numbered `lowest` or higher.
    #[allow(unsafe_code)]
    fn open(name: &str, lowest: libc::c_int) -> Self {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::AsRawFd;

        let path = std::env::temp_dir().join(format!("kontofux-helper-{name}-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let metadata = file.metadata().unwrap();
        // SAFETY: duplicates the open descriptor of `file` to the lowest
        // free number from `lowest` up; the duplicate (without
        // close-on-exec, as F_DUPFD makes it) is closed in Drop.
        let descriptor = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, lowest) };
        assert!(descriptor >= lowest.max(3), "{}", io::Error::last_os_error());
        Self { path, descriptor, identity: format!("{}:{}", metadata.dev(), metadata.ino()) }
    }
}

#[cfg(unix)]
impl Drop for Leaky {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: the descriptor dup made in `open`, owned by this value.
        unsafe { libc::close(self.descriptor) };
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
#[test]
fn the_helper_gets_its_three_pipes_and_no_other_descriptor() {
    if is_child() {
        exit_child(descriptor_findings().as_bytes(), 0);
    }
    let leaky = Leaky::open("launcher", 3);

    let helper = start_child(
        "the_helper_gets_its_three_pipes_and_no_other_descriptor",
        &[("KONTOFUX_TEST_LEAK", &leaky.identity)],
    );
    let all = read_to_end(&helper.stdout, 4096);

    assert_eq!(String::from_utf8_lossy(findings(&all)), "0 pipe\n1 pipe\n2 pipe\n");
}

/// The check above can see a leak: a plain `std::process::Command` lets the
/// descriptor through.
#[cfg(unix)]
#[test]
fn without_the_launcher_the_descriptor_would_leak() {
    if is_child() {
        exit_child(descriptor_findings().as_bytes(), 0);
    }
    let leaky = Leaky::open("plain", 3);

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper::tests::without_the_launcher_the_descriptor_would_leak", "--nocapture"])
        .env(CHILD, "1")
        .env("KONTOFUX_TEST_LEAK", &leaky.identity)
        .output()
        .unwrap();

    assert!(String::from_utf8_lossy(findings(&output.stdout)).contains("leaked\n"));
}

/// The fallback without `close_range` (Linux before 5.11, a filter
/// refusing that call, always on macOS), run alone in the child: it also
/// marks a descriptor above a soft limit that was lowered after the
/// descriptor was opened.
#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn the_fallback_marks_descriptors_above_a_lowered_limit() {
    use std::os::unix::process::CommandExt;

    /// The soft limit the child lowers its own to, below the descriptor.
    const LOWERED: libc::rlim_t = 64;
    if is_child() {
        exit_child(descriptor_findings().as_bytes(), 0);
    }
    let leaky = Leaky::open("fallback", 200);
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "helper::tests::the_fallback_marks_descriptors_above_a_lowered_limit", "--nocapture"])
        .arg("--test-threads=1")
        .env(CHILD, "1")
        .env("KONTOFUX_TEST_LEAK", &leaky.identity);
    // SAFETY: the closure runs in the child between fork and exec and
    // calls only getrlimit, setrlimit and (in the fallback) fcntl,
    // async-signal-safe system calls; it allocates nothing and takes no
    // lock.
    unsafe {
        command.pre_exec(|| {
            let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit.rlim_cur = LOWERED;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            system::mark_each_up_to(system::last_descriptor());
            Ok(())
        });
    }

    let output = command.output().unwrap();

    let findings = String::from_utf8_lossy(findings(&output.stdout)).into_owned();
    assert!(!findings.contains("leaked"), "{findings}");
}

// ---------------------------------------------------------------------------
// The channels' threads, without a process
// ---------------------------------------------------------------------------

/// Gives its bytes in the sizes listed, then ends (or fails, if asked).
struct Script {
    data: Vec<u8>,
    sizes: Vec<usize>,
    fail_at_end: bool,
}

impl Read for Script {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() {
            return if std::mem::take(&mut self.fail_at_end) { Err(io::Error::other("broken")) } else { Ok(0) };
        }
        let size = self.sizes.pop().unwrap_or(usize::MAX).min(buffer.len()).min(self.data.len());
        buffer[..size].copy_from_slice(&self.data[..size]);
        self.data.drain(..size);
        Ok(size)
    }
}

#[test]
fn chunks_of_any_size_are_read_whole_and_in_order() {
    let data: Vec<u8> = (0..300_000u32).map(|byte| (byte % 251) as u8).collect();
    let sizes = vec![1, CHUNK_LEN, 3, 70_000, 2];
    let output = Output::start("test-reader", Script { data: data.clone(), sizes, fail_at_end: false }).unwrap();

    assert_eq!(read_to_end(&output, 999), data);
}

#[test]
fn a_read_error_arrives_after_the_data_and_ends_the_stream() {
    let script = Script { data: b"partial".to_vec(), sizes: vec![], fail_at_end: true };
    let output = Output::start("test-reader", script).unwrap();
    let mut buffer = [0u8; 64];

    assert_eq!(block_on(output.read(&mut buffer)).unwrap(), 7);
    assert_eq!(block_on(output.read(&mut buffer)).unwrap_err().to_string(), "broken");
    assert_eq!(block_on(output.read(&mut buffer)).unwrap(), 0);
}

/// Never ends; counts its reads and tells when it is dropped.
struct Endless {
    reads: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

impl Read for Endless {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        buffer.fill(1);
        Ok(buffer.len())
    }
}

impl Drop for Endless {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// A helper writing more than the app reads waits for it (its pipe fills
/// up) instead of filling the app's memory; when the app stops reading for
/// good, the reader thread ends.
#[test]
fn the_reader_waits_for_the_app_and_ends_without_it() {
    let (reads, dropped) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
    let output =
        Output::start("test-reader", Endless { reads: Arc::clone(&reads), dropped: Arc::clone(&dropped) }).unwrap();

    thread::sleep(Duration::from_millis(200));
    // The channel's slots, the reader thread's own one, the one it waits with.
    assert!(reads.load(Ordering::SeqCst) <= CHUNKS_AHEAD + 2, "{} reads", reads.load(Ordering::SeqCst));
    let mut buffer = vec![0u8; CHUNK_LEN];
    assert_eq!(block_on(output.read(&mut buffer)).unwrap(), CHUNK_LEN);
    drop(output);

    assert!(eventually(|| dropped.load(Ordering::SeqCst)), "the reader thread ended");
}

/// Records what is written; can fail from a given write on.
#[derive(Default)]
struct Recorder {
    written: Arc<Mutex<Vec<u8>>>,
    writes: Arc<AtomicUsize>,
    fail_from: Option<usize>,
    closed: Arc<AtomicBool>,
}

impl Write for Recorder {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let write = self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail_from.is_some_and(|fail_from| write >= fail_from) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        self.written.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

#[test]
fn input_is_written_in_order_and_closed_after_the_queue() {
    let recorder = Recorder::default();
    let (written, closed) = (Arc::clone(&recorder.written), Arc::clone(&recorder.closed));
    let input = Input::start(recorder).unwrap();

    for frame in [&b"first "[..], b"second ", b"third"] {
        input.send(Zeroizing::new(frame.to_vec()));
    }
    input.close();

    assert!(eventually(|| closed.load(Ordering::SeqCst)), "the pipe is closed");
    assert_eq!(&*written.lock().unwrap(), b"first second third");
}

/// After a failed write nothing more is written: the helper would get the
/// rest of a message whose start is missing.
#[test]
fn nothing_is_written_after_a_failed_write() {
    let mut recorder = Recorder::default();
    recorder.fail_from = Some(1);
    let (written, closed) = (Arc::clone(&recorder.written), Arc::clone(&recorder.closed));
    let input = Input::start(recorder).unwrap();

    input.send(Zeroizing::new(b"first".to_vec()));
    input.send(Zeroizing::new(b"second".to_vec()));
    assert!(eventually(|| closed.load(Ordering::SeqCst)), "the pipe is closed after the failure");
    input.send(Zeroizing::new(b"third".to_vec()));
    input.close();

    assert_eq!(&*written.lock().unwrap(), b"first");
}
