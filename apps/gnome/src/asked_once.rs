/* asked_once.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// A value that is asked for once per run and then known, like the banking
// backend's capabilities (asking means starting the bank helper). Callers
// arriving while it is being asked wait for that answer instead of asking
// again; a failure is not kept, so the next caller asks anew. Free of GTK
// so it can be tested.

use std::cell::RefCell;
use std::future::Future;

use futures_channel::oneshot;

/// See the module documentation.
pub(crate) struct AskedOnce<T, E> {
    state: RefCell<State<T, E>>,
}

enum State<T, E> {
    Unknown,
    /// Being asked; these callers wait for the answer.
    Asking(Vec<oneshot::Sender<Result<T, E>>>),
    Known(T),
}

impl<T, E> Default for AskedOnce<T, E> {
    fn default() -> Self {
        AskedOnce { state: RefCell::new(State::Unknown) }
    }
}

impl<T: Clone, E: Clone> AskedOnce<T, E> {
    /// The value, if it is known.
    pub(crate) fn known(&self) -> Option<T> {
        match &*self.state.borrow() {
            State::Known(value) => Some(value.clone()),
            _ => None,
        }
    }

    /// The value: known, or the answer of the asking running, or what
    /// `ask` answers (kept if it is a value).
    pub(crate) async fn get<Ask, Answer>(&self, ask: Ask) -> Result<T, E>
    where
        Ask: FnOnce() -> Answer,
        Answer: Future<Output = Result<T, E>>,
    {
        loop {
            let waiting = {
                let mut state = self.state.borrow_mut();
                match &mut *state {
                    State::Known(value) => return Ok(value.clone()),
                    State::Asking(waiters) => {
                        let (sender, receiver) = oneshot::channel();
                        waiters.push(sender);
                        receiver
                    }
                    State::Unknown => {
                        *state = State::Asking(Vec::new());
                        break;
                    }
                }
            };
            // An error means the asking caller was dropped before it had
            // an answer: ask again (perhaps this caller asks then).
            if let Ok(answer) = waiting.await {
                return answer;
            }
        }
        let asking = Asking { state: &self.state, answered: false };
        let answer = ask().await;
        asking.answer(&answer);
        answer
    }
}

/// The asking running; dropped unanswered (its caller was dropped), it
/// lets the waiting callers ask again.
struct Asking<'a, T, E> {
    state: &'a RefCell<State<T, E>>,
    answered: bool,
}

impl<T: Clone, E: Clone> Asking<'_, T, E> {
    fn answer(mut self, answer: &Result<T, E>) {
        self.answered = true;
        let next = match answer {
            Ok(value) => State::Known(value.clone()),
            Err(_) => State::Unknown,
        };
        let waiters = match self.state.replace(next) {
            State::Asking(waiters) => waiters,
            _ => Vec::new(),
        };
        for waiter in waiters {
            // A waiter that is gone doesn't need it.
            let _ = waiter.send(answer.clone());
        }
    }
}

impl<T, E> Drop for Asking<'_, T, E> {
    fn drop(&mut self) {
        if !self.answered {
            // Dropping the senders wakes the waiters, which ask again.
            self.state.replace(State::Unknown);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn poll<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Runs `future`, which must not wait for anything.
    fn ready<F: Future>(future: F) -> F::Output {
        match poll(pin!(future)) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("waits"),
        }
    }

    #[test]
    fn a_value_is_asked_once_and_then_known() {
        let once: AskedOnce<u32, String> = AskedOnce::default();
        let asked = Cell::new(0);
        let ask = || async {
            asked.set(asked.get() + 1);
            Ok(7)
        };
        assert_eq!(once.known(), None);

        assert_eq!(ready(once.get(ask)), Ok(7));
        assert_eq!(ready(once.get(ask)), Ok(7));

        assert_eq!(asked.get(), 1);
        assert_eq!(once.known(), Some(7));
    }

    #[test]
    fn a_failure_is_not_kept() {
        let once: AskedOnce<u32, String> = AskedOnce::default();

        assert_eq!(ready(once.get(|| async { Err("helper failed".to_owned()) })), Err("helper failed".to_owned()));
        assert_eq!(once.known(), None);

        assert_eq!(ready(once.get(|| async { Ok(3) })), Ok(3), "asked again");
    }

    #[test]
    fn callers_arriving_while_it_is_asked_share_the_answer() {
        let once: AskedOnce<u32, String> = AskedOnce::default();
        let (answer, answered) = oneshot::channel::<Result<u32, String>>();
        let mut first = pin!(once.get(|| async { answered.await.unwrap() }));
        let mut second = pin!(once.get(|| async { panic!("asked a second time") }));
        assert!(poll(first.as_mut()).is_pending());
        assert!(poll(second.as_mut()).is_pending());

        answer.send(Ok(5)).unwrap();

        assert_eq!(poll(first.as_mut()), Poll::Ready(Ok(5)));
        assert_eq!(poll(second.as_mut()), Poll::Ready(Ok(5)));
        assert_eq!(once.known(), Some(5));
    }

    #[test]
    fn callers_waiting_for_a_failed_asking_get_its_failure() {
        let once: AskedOnce<u32, String> = AskedOnce::default();
        let (answer, answered) = oneshot::channel::<Result<u32, String>>();
        let mut first = pin!(once.get(|| async { answered.await.unwrap() }));
        let mut second = pin!(once.get(|| async { Ok(1) }));
        assert!(poll(first.as_mut()).is_pending());
        assert!(poll(second.as_mut()).is_pending());

        answer.send(Err("no helper".to_owned())).unwrap();

        assert_eq!(poll(first.as_mut()), Poll::Ready(Err("no helper".to_owned())));
        assert_eq!(poll(second.as_mut()), Poll::Ready(Err("no helper".to_owned())));
        assert_eq!(once.known(), None);
    }

    #[test]
    fn a_waiting_caller_asks_itself_when_the_asking_one_is_dropped() {
        let once: AskedOnce<u32, String> = AskedOnce::default();
        let mut second = Box::pin(once.get(|| async { Ok(9) }));
        {
            let mut first = Box::pin(once.get(std::future::pending));
            assert!(poll(first.as_mut()).is_pending());
            assert!(poll(second.as_mut()).is_pending());
        }

        assert_eq!(poll(second.as_mut()), Poll::Ready(Ok(9)));
        assert_eq!(once.known(), Some(9));
    }
}
