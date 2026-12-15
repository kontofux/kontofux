/* worker.rs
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

// Heavy work off the UI thread: one worker thread per job, whose result
// comes back to a future the UI thread awaits (see docs/architecture.md,
// "Application layer").

use std::future::Future;

use futures_channel::oneshot;

/// The worker thread could not start, or panicked: its job has no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerFailed;

/// The stack of a worker thread. Rust's default is 2 MiB; the jobs ran on
/// GLib's thread pool before, whose threads get the system's default (8 MiB
/// on Linux, from `RLIMIT_STACK`). An overflow aborts the whole process,
/// with unsaved changes, so the workers keep that room on every system.
const STACK_SIZE: usize = 8 << 20;

/// Runs `job` on a new thread named `name`; the result arrives through
/// the returned future, which the UI thread awaits. A thread that can't
/// start is logged here with its cause, and a panic reports itself; the
/// caller only says which job failed.
pub(crate) fn run<T: Send + 'static>(
    name: &str,
    job: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, WorkerFailed>> {
    let (sender, receiver) = oneshot::channel();
    let started = std::thread::Builder::new().name(name.to_owned()).stack_size(STACK_SIZE).spawn(move || {
        // Nobody waits any more: the result goes unused.
        let _ = sender.send(job());
    });
    if let Err(e) = &started {
        log::error!("Could not start a worker thread ({name}): {e}");
    }
    async move {
        // A panic drops the sender: the job is over without a result.
        receiver.await.map_err(|_| WorkerFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Polls `future` on this thread, parking until it is woken.
    fn wait<T>(future: impl Future<Output = T>) -> T {
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
            std::thread::park();
        }
    }

    #[test]
    fn the_result_comes_back_from_the_worker() {
        let caller = std::thread::current().id();

        let result = wait(run("test-worker", move || std::thread::current().id() != caller));

        assert_eq!(result, Ok(true), "it ran on another thread");
    }

    #[test]
    fn a_job_has_more_stack_than_rust_gives_a_thread() {
        // Over Rust's default of 2 MiB: there, this would abort the tests.
        let sum = wait(run("test-worker", || {
            let mut buffer = [0u8; 3 << 20];
            std::hint::black_box(&mut buffer);
            buffer.iter().map(|&byte| usize::from(byte)).sum::<usize>()
        }));
        assert_eq!(sum, Ok(0));
    }

    #[test]
    fn a_panicking_job_fails() {
        let result: Result<(), WorkerFailed> = wait(run("test-worker", || panic!("the job broke")));

        assert_eq!(result, Err(WorkerFailed));
    }
}
