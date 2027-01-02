/* testing.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Test support: a scripted [`Interaction`] for testing backends without a
//! user or a client, and an in-process [`DuplexPipe`] for running the bank
//! service against a client. Only built for this crate's tests and with the
//! `testing` feature (enable it in `[dev-dependencies]`).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::rc::Rc;
use std::time::Duration;

use kontofux_model::BackendState;

use crate::operation::{Interaction, Interrupted};
use crate::prompt::{Answer, Event, Progress, Prompt};
use crate::types::Statement;

/// What the scripted user does when asked: answer, let the time pass
/// (an open prompt stays open), or fail.
#[derive(Debug)]
enum Reply {
    Answer(Answer),
    Elapse,
    Fail(Interrupted),
}

#[derive(Default)]
struct Script {
    replies: VecDeque<Reply>,
    prompts: Vec<Prompt>,
    /// The step reported last when each prompt was shown.
    prompted_during: Vec<Option<Progress>>,
    /// Prompts closed by the backend before they were answered.
    closed: usize,
    open: bool,
    pauses: Vec<Duration>,
    events: Vec<Event>,
    cancelled: Cell<bool>,
    cancel_hooks: Vec<Box<dyn Fn() + Send>>,
    checkpoint_replies: VecDeque<Result<bool, Interrupted>>,
    checkpoints: Vec<Option<BackendState>>,
    stored_statements: Vec<(u32, Statement)>,
}

/// An [`Interaction`] that answers prompts from a script and records what
/// the backend asked, reported and paused. Clones share the script, so a
/// test keeps one to inspect after giving the other to the operation.
///
/// Prompts are answered in order with the replies queued by
/// [`ScriptedInteraction::answer`], [`ScriptedInteraction::elapse`] and
/// [`ScriptedInteraction::fail`]; when they run out, the user cancels.
/// Checkpoints succeed unless a reply is queued for them. Pauses end at
/// once.
#[derive(Clone, Default)]
pub struct ScriptedInteraction {
    script: Rc<RefCell<Script>>,
}

impl ScriptedInteraction {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues the answer to the next prompt (or wait on an open one).
    pub fn answer(&self, answer: Answer) {
        self.script.borrow_mut().replies.push_back(Reply::Answer(answer));
    }

    /// Queues a wait on an open prompt that ends without an answer.
    pub fn elapse(&self) {
        self.script.borrow_mut().replies.push_back(Reply::Elapse);
    }

    /// Queues a failure of the next prompt.
    pub fn fail(&self, reason: Interrupted) {
        self.script.borrow_mut().replies.push_back(Reply::Fail(reason));
    }

    /// The user cancels the whole operation now.
    pub fn cancel(&self) {
        let hooks = {
            let script = self.script.borrow();
            script.cancelled.set(true);
            script.cancel_hooks.len()
        };
        for index in 0..hooks {
            (self.script.borrow().cancel_hooks[index])();
        }
    }

    /// Queues "not stored" as the answer to the next checkpoint.
    pub fn refuse_checkpoint(&self) {
        self.script.borrow_mut().checkpoint_replies.push_back(Ok(false));
    }

    /// Queues a failure of the next checkpoint.
    pub fn fail_checkpoint(&self, reason: Interrupted) {
        self.script.borrow_mut().checkpoint_replies.push_back(Err(reason));
    }

    /// The statements stored at checkpoints the script let succeed, in
    /// order, with the index of their account.
    pub fn stored_statements(&self) -> Vec<(u32, Statement)> {
        self.script.borrow().stored_statements.clone()
    }

    /// The state handed over with each checkpoint, in order.
    pub fn checkpoints(&self) -> Vec<Option<BackendState>> {
        self.script.borrow().checkpoints.clone()
    }

    /// Every prompt shown, in order.
    pub fn prompts(&self) -> Vec<Prompt> {
        self.script.borrow().prompts.clone()
    }

    /// The step the backend had reported last when it showed each prompt.
    pub fn prompted_during(&self) -> Vec<Option<Progress>> {
        self.script.borrow().prompted_during.clone()
    }

    /// How many prompts the backend closed before they were answered.
    pub fn closed_prompts(&self) -> usize {
        self.script.borrow().closed
    }

    /// Every pause, in order.
    pub fn pauses(&self) -> Vec<Duration> {
        self.script.borrow().pauses.clone()
    }

    /// Every event reported, in order.
    pub fn events(&self) -> Vec<Event> {
        self.script.borrow().events.clone()
    }
}

impl Interaction for ScriptedInteraction {
    fn open_prompt(&mut self, prompt: &Prompt) -> Result<(), Interrupted> {
        let mut script = self.script.borrow_mut();
        assert!(!script.open, "a prompt while another one is open");
        script.prompts.push(prompt.clone());
        let step = script.events.iter().rev().find_map(|event| match event {
            Event::Progress(step) => Some(*step),
            _ => None,
        });
        script.prompted_during.push(step);
        script.open = true;
        Ok(())
    }

    fn wait_answer(&mut self, _timeout: Duration) -> Result<Option<Answer>, Interrupted> {
        let mut script = self.script.borrow_mut();
        assert!(script.open, "waiting for the answer to no prompt");
        let reply = script.replies.pop_front().unwrap_or(Reply::Fail(Interrupted::Cancelled));
        if !matches!(reply, Reply::Elapse) {
            script.open = false;
        }
        match reply {
            Reply::Answer(answer) => Ok(Some(answer)),
            Reply::Elapse => Ok(None),
            Reply::Fail(reason) => Err(reason),
        }
    }

    fn close_prompt(&mut self) {
        let mut script = self.script.borrow_mut();
        if std::mem::take(&mut script.open) {
            script.closed += 1;
        }
    }

    fn pause(&mut self, duration: Duration) -> Result<(), Interrupted> {
        let mut script = self.script.borrow_mut();
        script.pauses.push(duration);
        if script.cancelled.get() {
            Err(Interrupted::Cancelled)
        } else {
            Ok(())
        }
    }

    fn event(&mut self, event: Event) {
        self.script.borrow_mut().events.push(event);
    }

    fn is_cancelled(&self) -> bool {
        self.script.borrow().cancelled.get()
    }

    fn on_cancel(&mut self, notify: Box<dyn Fn() + Send>) {
        self.script.borrow_mut().cancel_hooks.push(notify);
    }

    fn checkpoint(
        &mut self,
        state: Option<&BackendState>,
        statements: Vec<(u32, Statement)>,
    ) -> Result<bool, Interrupted> {
        let mut script = self.script.borrow_mut();
        script.checkpoints.push(state.cloned());
        let reply = script.checkpoint_replies.pop_front().unwrap_or(Ok(true));
        if reply == Ok(true) {
            script.stored_statements.extend(statements);
        }
        reply
    }
}

/// One end of an in-process, two-way byte channel, like one end of a socket
/// pair, but made of two pipes ([`std::io::pipe`]) so it works on every
/// system: what one end writes, the other end reads. Once an end, or its
/// writing half, is dropped, the other end reads end of file.
///
/// ```
/// # use std::io::{Read, Write};
/// let (mut client, service) = kontofux_banking::testing::duplex_pipe().unwrap();
/// let (mut input, output) = service.into_split();
/// client.write_all(b"ping").unwrap();
/// drop((client, output));
/// let mut received = Vec::new();
/// input.read_to_end(&mut received).unwrap();
/// assert_eq!(received, b"ping");
/// ```
#[derive(Debug)]
pub struct DuplexPipe {
    reader: PipeReader,
    writer: PipeWriter,
}

/// The two connected ends of a new [`DuplexPipe`].
pub fn duplex_pipe() -> io::Result<(DuplexPipe, DuplexPipe)> {
    let (first_reader, second_writer) = io::pipe()?;
    let (second_reader, first_writer) = io::pipe()?;
    Ok((
        DuplexPipe { reader: first_reader, writer: first_writer },
        DuplexPipe { reader: second_reader, writer: second_writer },
    ))
}

impl DuplexPipe {
    /// The reading and the writing half, e.g. as the bank service's input
    /// and output. Dropping the writing half alone is the pipe's
    /// counterpart of shutting down a socket for writing.
    pub fn into_split(self) -> (PipeReader, PipeWriter) {
        (self.reader, self.writer)
    }
}

impl Read for DuplexPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

impl Write for DuplexPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_end_reads_what_the_other_writes() {
        let (mut first, mut second) = duplex_pipe().unwrap();

        first.write_all(b"to second").unwrap();
        second.write_all(b"to first").unwrap();

        let mut buf = [0; 9];
        second.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"to second");
        let mut buf = [0; 8];
        first.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"to first");
    }

    #[test]
    fn dropping_the_writing_half_ends_the_other_ends_reading() {
        let (first, mut second) = duplex_pipe().unwrap();
        let (_reader, mut writer) = first.into_split();
        writer.write_all(b"last").unwrap();

        drop(writer);

        let mut received = Vec::new();
        second.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"last");
    }
}
