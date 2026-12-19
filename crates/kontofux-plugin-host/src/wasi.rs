/* wasi.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The host's own small WASI: the interfaces the Rust standard library for
//! `wasm32-wasip2` imports, and nothing that reaches files, sockets, the
//! environment or a terminal (`wit/wasi.wit`).
//!
//! - random numbers from the system's CSPRNG (also for the "insecure"
//!   interfaces);
//! - the clocks; waiting on a pollable sleeps, counted as the plugin's own
//!   time (so its deadline still applies);
//! - no environment variables, no arguments, no working directory;
//!   `exit` ends the call as an error;
//! - standard input is empty; standard output and error are the plugin's
//!   log (dropped unless named, [`crate::state::PluginLog`]);
//! - never a terminal.
//!
//! The plugin holds at most [`MAX_RESOURCES`] of these resources at a time.

use std::time::{Duration, Instant, SystemTime};

use log::Level;
use wasmtime::component::Resource;

use crate::bindings::wasi::wasi::cli::{
    environment, exit, stderr, stdin, stdout, terminal_input, terminal_output, terminal_stderr, terminal_stdin,
    terminal_stdout,
};
use crate::bindings::wasi::wasi::clocks::{monotonic_clock, wall_clock};
use crate::bindings::wasi::wasi::io::streams::StreamError;
use crate::bindings::wasi::wasi::io::{error, poll, streams};
use crate::bindings::wasi::wasi::random::{insecure, insecure_seed, random};
use crate::state::{HostState, Stop};

/// The most WASI resources a plugin may hold at once.
pub const MAX_RESOURCES: usize = 1024;

/// The most random bytes one call returns.
const MAX_RANDOM_LEN: u64 = 1 << 20;

/// How long one wait sleeps before it looks at cancellation again.
const WAIT_STEP: Duration = Duration::from_millis(100);

/// A `wasi:io/error`; the host never makes one.
pub struct IoError;

/// A `wasi:io/poll` pollable: ready from `until` on (always if `None`).
pub struct Pollable {
    until: Option<Instant>,
}

/// Standard input: always at its end.
pub struct InputStream;

/// Standard output or error.
pub struct OutputStream {
    level: Level,
}

/// Never handed out (no terminal).
pub struct TerminalInput;
pub struct TerminalOutput;

impl HostState {
    fn push<T: Send + 'static>(&mut self, value: T) -> wasmtime::Result<Resource<T>> {
        if self.resources >= MAX_RESOURCES {
            return Err(self.stop(Stop::TooManyResources, "the plugin holds too many WASI resources"));
        }
        let resource = self.table.push(value)?;
        self.resources += 1;
        Ok(resource)
    }

    fn delete<T: 'static>(&mut self, resource: Resource<T>) -> wasmtime::Result<()> {
        self.table.delete(resource)?;
        self.resources = self.resources.saturating_sub(1);
        Ok(())
    }

    fn pollable(&mut self, until: Option<Instant>) -> wasmtime::Result<Resource<poll::Pollable>> {
        self.push(Pollable { until })
    }

    /// Sleeps until `until` or the plugin's time runs out, waking up for
    /// cancellation.
    fn sleep_until(&mut self, until: Instant) {
        loop {
            let now = Instant::now();
            if now >= until || self.op.is_cancelled() || self.clock.is_out() {
                return;
            }
            std::thread::sleep((until - now).min(WAIT_STEP).min(self.clock.left()));
        }
    }

    fn write_output(&mut self, stream: &Resource<OutputStream>, bytes: &[u8]) -> wasmtime::Result<()> {
        let level = self.table.get(stream)?.level;
        let buffer = if level == Level::Info { &mut self.stdout } else { &mut self.stderr };
        let lines = buffer.push(bytes);
        for line in lines {
            self.log.write(level, &line, &self.redactor);
        }
        Ok(())
    }
}

impl random::Host for HostState {
    fn get_random_bytes(&mut self, len: u64) -> wasmtime::Result<Vec<u8>> {
        if len > MAX_RANDOM_LEN {
            return Err(self.stop(Stop::Violation, "the plugin asked for too many random bytes at once"));
        }
        let mut bytes = vec![0u8; len as usize];
        getrandom::fill(&mut bytes).map_err(|e| wasmtime::Error::msg(format!("no random numbers: {e}")))?;
        Ok(bytes)
    }

    fn get_random_u64(&mut self) -> wasmtime::Result<u64> {
        getrandom::u64().map_err(|e| wasmtime::Error::msg(format!("no random numbers: {e}")))
    }
}

impl insecure::Host for HostState {
    fn get_insecure_random_bytes(&mut self, len: u64) -> wasmtime::Result<Vec<u8>> {
        random::Host::get_random_bytes(self, len)
    }

    fn get_insecure_random_u64(&mut self) -> wasmtime::Result<u64> {
        random::Host::get_random_u64(self)
    }
}

impl insecure_seed::Host for HostState {
    fn insecure_seed(&mut self) -> wasmtime::Result<(u64, u64)> {
        Ok((random::Host::get_random_u64(self)?, random::Host::get_random_u64(self)?))
    }
}

impl monotonic_clock::Host for HostState {
    fn now(&mut self) -> wasmtime::Result<u64> {
        Ok(u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX))
    }

    fn resolution(&mut self) -> wasmtime::Result<u64> {
        Ok(1)
    }

    fn subscribe_instant(&mut self, when: u64) -> wasmtime::Result<Resource<poll::Pollable>> {
        let until = self.epoch.checked_add(Duration::from_nanos(when));
        // Beyond what an Instant holds: never in this call.
        let until = until.unwrap_or_else(|| Instant::now() + Duration::from_secs(365 * 86_400));
        self.pollable(Some(until))
    }

    fn subscribe_duration(&mut self, when: u64) -> wasmtime::Result<Resource<poll::Pollable>> {
        let until = Instant::now().checked_add(Duration::from_nanos(when));
        let until = until.unwrap_or_else(|| Instant::now() + Duration::from_secs(365 * 86_400));
        self.pollable(Some(until))
    }
}

impl wall_clock::Host for HostState {
    fn now(&mut self) -> wasmtime::Result<wall_clock::Datetime> {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        Ok(wall_clock::Datetime { seconds: since.as_secs(), nanoseconds: since.subsec_nanos() })
    }

    fn resolution(&mut self) -> wasmtime::Result<wall_clock::Datetime> {
        Ok(wall_clock::Datetime { seconds: 0, nanoseconds: 1 })
    }
}

impl error::HostError for HostState {
    fn to_debug_string(&mut self, _error: Resource<IoError>) -> wasmtime::Result<String> {
        Ok("error".into())
    }

    fn drop(&mut self, error: Resource<IoError>) -> wasmtime::Result<()> {
        self.delete(error)
    }
}

impl error::Host for HostState {}

impl poll::HostPollable for HostState {
    fn ready(&mut self, pollable: Resource<Pollable>) -> wasmtime::Result<bool> {
        let until = self.table.get(&pollable)?.until;
        Ok(until.is_none_or(|until| Instant::now() >= until))
    }

    fn block(&mut self, pollable: Resource<Pollable>) -> wasmtime::Result<()> {
        if let Some(until) = self.table.get(&pollable)?.until {
            self.sleep_until(until);
        }
        Ok(())
    }

    fn drop(&mut self, pollable: Resource<Pollable>) -> wasmtime::Result<()> {
        self.delete(pollable)
    }
}

impl poll::Host for HostState {
    fn poll(&mut self, pollables: Vec<Resource<Pollable>>) -> wasmtime::Result<Vec<u32>> {
        if pollables.is_empty() {
            return Err(self.stop(Stop::Violation, "the plugin polled nothing"));
        }
        let mut times = Vec::with_capacity(pollables.len());
        for pollable in &pollables {
            times.push(self.table.get(pollable)?.until);
        }
        let ready = |now: Instant| -> Vec<u32> {
            (0..times.len()).filter(|&i| times[i].is_none_or(|until| now >= until)).map(|i| i as u32).collect()
        };
        let found = ready(Instant::now());
        if !found.is_empty() {
            return Ok(found);
        }
        let earliest = times.iter().flatten().min().copied().unwrap_or_else(Instant::now);
        self.sleep_until(earliest);
        // Woken early (cancelled, out of time): the earliest counts as
        // ready; the deadline stops the plugin once it runs again.
        let found = ready(Instant::now());
        Ok(if found.is_empty() {
            times.iter().position(|until| *until == Some(earliest)).map(|i| vec![i as u32]).unwrap_or_default()
        } else {
            found
        })
    }
}

impl streams::HostInputStream for HostState {
    fn read(&mut self, _stream: Resource<InputStream>, _len: u64) -> wasmtime::Result<Result<Vec<u8>, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn blocking_read(
        &mut self,
        _stream: Resource<InputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<Vec<u8>, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn skip(&mut self, _stream: Resource<InputStream>, _len: u64) -> wasmtime::Result<Result<u64, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn blocking_skip(
        &mut self,
        _stream: Resource<InputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<u64, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn subscribe(&mut self, _stream: Resource<InputStream>) -> wasmtime::Result<Resource<Pollable>> {
        self.pollable(None)
    }

    fn drop(&mut self, stream: Resource<InputStream>) -> wasmtime::Result<()> {
        self.delete(stream)
    }
}

impl streams::HostOutputStream for HostState {
    fn check_write(&mut self, _stream: Resource<OutputStream>) -> wasmtime::Result<Result<u64, StreamError>> {
        Ok(Ok(4096))
    }

    fn write(
        &mut self,
        stream: Resource<OutputStream>,
        contents: Vec<u8>,
    ) -> wasmtime::Result<Result<(), StreamError>> {
        self.write_output(&stream, &contents)?;
        Ok(Ok(()))
    }

    fn blocking_write_and_flush(
        &mut self,
        stream: Resource<OutputStream>,
        contents: Vec<u8>,
    ) -> wasmtime::Result<Result<(), StreamError>> {
        self.write_output(&stream, &contents)?;
        Ok(Ok(()))
    }

    fn flush(&mut self, _stream: Resource<OutputStream>) -> wasmtime::Result<Result<(), StreamError>> {
        Ok(Ok(()))
    }

    fn blocking_flush(&mut self, _stream: Resource<OutputStream>) -> wasmtime::Result<Result<(), StreamError>> {
        Ok(Ok(()))
    }

    fn subscribe(&mut self, _stream: Resource<OutputStream>) -> wasmtime::Result<Resource<Pollable>> {
        self.pollable(None)
    }

    fn write_zeroes(
        &mut self,
        _stream: Resource<OutputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<(), StreamError>> {
        Ok(Ok(()))
    }

    fn blocking_write_zeroes_and_flush(
        &mut self,
        _stream: Resource<OutputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<(), StreamError>> {
        Ok(Ok(()))
    }

    fn splice(
        &mut self,
        _stream: Resource<OutputStream>,
        _source: Resource<InputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<u64, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn blocking_splice(
        &mut self,
        _stream: Resource<OutputStream>,
        _source: Resource<InputStream>,
        _len: u64,
    ) -> wasmtime::Result<Result<u64, StreamError>> {
        Ok(Err(StreamError::Closed))
    }

    fn drop(&mut self, stream: Resource<OutputStream>) -> wasmtime::Result<()> {
        self.delete(stream)
    }
}

impl streams::Host for HostState {}

impl environment::Host for HostState {
    fn get_environment(&mut self) -> wasmtime::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    fn get_arguments(&mut self) -> wasmtime::Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn initial_cwd(&mut self) -> wasmtime::Result<Option<String>> {
        Ok(None)
    }
}

impl exit::Host for HostState {
    fn exit(&mut self, _status: Result<(), ()>) -> wasmtime::Result<()> {
        Err(self.stop(Stop::Exited, "the plugin exited"))
    }
}

impl stdin::Host for HostState {
    fn get_stdin(&mut self) -> wasmtime::Result<Resource<InputStream>> {
        self.push(InputStream)
    }
}

impl stdout::Host for HostState {
    fn get_stdout(&mut self) -> wasmtime::Result<Resource<OutputStream>> {
        self.push(OutputStream { level: Level::Info })
    }
}

impl stderr::Host for HostState {
    fn get_stderr(&mut self) -> wasmtime::Result<Resource<OutputStream>> {
        self.push(OutputStream { level: Level::Warn })
    }
}

impl terminal_input::HostTerminalInput for HostState {
    fn drop(&mut self, terminal: Resource<TerminalInput>) -> wasmtime::Result<()> {
        self.delete(terminal)
    }
}

impl terminal_input::Host for HostState {}

impl terminal_output::HostTerminalOutput for HostState {
    fn drop(&mut self, terminal: Resource<TerminalOutput>) -> wasmtime::Result<()> {
        self.delete(terminal)
    }
}

impl terminal_output::Host for HostState {}

impl terminal_stdin::Host for HostState {
    fn get_terminal_stdin(&mut self) -> wasmtime::Result<Option<Resource<TerminalInput>>> {
        Ok(None)
    }
}

impl terminal_stdout::Host for HostState {
    fn get_terminal_stdout(&mut self) -> wasmtime::Result<Option<Resource<TerminalOutput>>> {
        Ok(None)
    }
}

impl terminal_stderr::Host for HostState {
    fn get_terminal_stderr(&mut self) -> wasmtime::Result<Option<Resource<TerminalOutput>>> {
        Ok(None)
    }
}

/// The interfaces a plugin may import besides the plugin world's: WASI
/// `0.2.x` up to the version the host provides (`0.2.12`), by name.
pub const PROVIDED: &[&str] = &[
    "wasi:io/error",
    "wasi:io/poll",
    "wasi:io/streams",
    "wasi:clocks/monotonic-clock",
    "wasi:clocks/wall-clock",
    "wasi:random/random",
    "wasi:random/insecure",
    "wasi:random/insecure-seed",
    "wasi:cli/environment",
    "wasi:cli/exit",
    "wasi:cli/stdin",
    "wasi:cli/stdout",
    "wasi:cli/stderr",
    "wasi:cli/terminal-input",
    "wasi:cli/terminal-output",
    "wasi:cli/terminal-stdin",
    "wasi:cli/terminal-stdout",
    "wasi:cli/terminal-stderr",
];

/// Whether `import` (`package/interface@version`) is a WASI interface the
/// host provides: one of [`PROVIDED`] at `0.2.0` to `0.2.12`.
pub fn is_provided(import: &str) -> bool {
    let Some((interface, version)) = import.split_once('@') else { return false };
    let canonical = |patch: &&str| {
        *patch == "0" || (patch.len() <= 2 && !patch.starts_with('0') && patch.bytes().all(|b| b.is_ascii_digit()))
    };
    let patch = version.strip_prefix("0.2.").filter(canonical).and_then(|patch| patch.parse::<u32>().ok());
    PROVIDED.contains(&interface) && patch.is_some_and(|patch| patch <= 12)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_provided_wasi_interfaces_and_versions_pass() {
        for ok in ["wasi:cli/environment@0.2.6", "wasi:io/streams@0.2.0", "wasi:random/random@0.2.12"] {
            assert!(is_provided(ok), "{ok}");
        }
        for refused in [
            "wasi:filesystem/types@0.2.6",
            "wasi:filesystem/preopens@0.2.6",
            "wasi:sockets/tcp@0.2.6",
            "wasi:sockets/ip-name-lookup@0.2.6",
            "wasi:http/outgoing-handler@0.2.6",
            "wasi:clocks/timezone@0.2.6",
            "wasi:cli/environment@0.3.0",
            "wasi:cli/environment@0.2.13",
            "wasi:cli/environment@0.2.06",
            "wasi:cli/environment@0.2.",
            "wasi:cli/environment@0.2.6-rc",
            "wasi:cli/environment",
            "wasi:cli/environment@1.0.0",
            "wasi:cli/run@0.2.6",
        ] {
            assert!(!is_provided(refused), "{refused}");
        }
    }
}
