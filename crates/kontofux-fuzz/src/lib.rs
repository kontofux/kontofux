/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Deterministic mutation testing for Kontofux's untrusted-input parsers.
//!
//! A coverage-guided fuzzer (`cargo fuzz`/libFuzzer) can't be built offline
//! here, so the parsers are exercised by this small, dependency-free
//! harness instead: a [`Campaign`] takes valid example inputs (the corpus),
//! derives thousands of mutated inputs from them with a seeded pseudo-random
//! generator, and feeds each one to the code under test. A campaign fails
//! when the code
//!
//! - panics (instead of returning an error),
//! - takes longer than [`Campaign::slow_input`] for one input (a hang or
//!   an accidentally quadratic path), or
//! - makes a single allocation larger than [`Campaign::max_allocation`]
//!   (an unbounded allocation driven by a length field), when the test
//!   binary uses [`TrackingAllocator`] as its global allocator.
//!
//! Runs are deterministic: the seed is derived from the campaign's name, so
//! a failure reproduces with a plain `cargo test`. The failure message
//! names the seed, the input number and the input itself (hex). Two
//! environment variables make longer or different runs possible without
//! code changes:
//!
//! - `KONTOFUX_FUZZ_ITERATIONS=<n>`: mutated inputs per campaign (instead
//!   of the campaign's default, which keeps `cargo test` fast);
//! - `KONTOFUX_FUZZ_SEED=<n>`: a different seed (e.g. the weekly scheduled
//!   job, which uses the date).

mod alloc;
mod mutate;
mod rng;
pub mod xml;

use std::borrow::Cow;
use std::fmt::Write as _;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

pub use alloc::TrackingAllocator;
pub use mutate::{leb128, Mutator};
pub use rng::Rng;

/// Environment variable overriding the number of mutated inputs.
pub const ITERATIONS_ENV: &str = "KONTOFUX_FUZZ_ITERATIONS";
/// Environment variable overriding the seed.
pub const SEED_ENV: &str = "KONTOFUX_FUZZ_SEED";

/// Mutated inputs per campaign unless configured otherwise.
const DEFAULT_ITERATIONS: usize = 2_000;
/// Longest mutated input unless configured otherwise.
const DEFAULT_MAX_LEN: usize = 64 << 10;
/// Most input bytes shown in a failure message.
const SHOWN_INPUT_BYTES: usize = 4096;

/// Derives a structured input (e.g. a valid document with changed values)
/// from the corpus; see [`Campaign::generator`].
pub type Generator = Box<dyn FnMut(&mut Rng, &[Vec<u8>]) -> Vec<u8>>;

/// One mutation-testing run against one target.
pub struct Campaign {
    name: String,
    corpus: Vec<Vec<u8>>,
    dictionary: Vec<Vec<u8>>,
    generator: Option<Generator>,
    iterations: usize,
    max_len: usize,
    max_allocation: Option<usize>,
    slow_input: Duration,
}

impl Campaign {
    /// A campaign called `name` (part of the seed and of failure messages)
    /// mutating the given valid example inputs. The corpus must not be
    /// empty; an empty input is a valid entry.
    pub fn new<I, B>(name: &str, corpus: I) -> Self
    where
        I: IntoIterator<Item = B>,
        B: AsRef<[u8]>,
    {
        let corpus: Vec<Vec<u8>> = corpus.into_iter().map(|entry| entry.as_ref().to_vec()).collect();
        assert!(!corpus.is_empty(), "campaign {name}: the corpus is empty");
        Self {
            name: name.to_owned(),
            corpus,
            dictionary: Vec::new(),
            generator: None,
            iterations: DEFAULT_ITERATIONS,
            max_len: DEFAULT_MAX_LEN,
            max_allocation: None,
            slow_input: Duration::from_secs(2),
        }
    }

    /// Tokens the mutator inserts or overwrites with (XML tags, keywords,
    /// magic numbers): they get mutations past the first syntax checks.
    pub fn dictionary<I, B>(mut self, tokens: I) -> Self
    where
        I: IntoIterator<Item = B>,
        B: AsRef<[u8]>,
    {
        self.dictionary = tokens.into_iter().map(|token| token.as_ref().to_vec()).collect();
        self
    }

    /// A format-aware generator used for three out of four inputs (the
    /// byte mutator makes the rest). Byte mutations rarely keep a text
    /// format like XML valid, so most of them only reach its syntax checks;
    /// a generator that changes values inside a valid document reaches the
    /// code behind them.
    pub fn generator(mut self, generator: impl FnMut(&mut Rng, &[Vec<u8>]) -> Vec<u8> + 'static) -> Self {
        self.generator = Some(Box::new(generator));
        self
    }

    /// Mutated inputs to run (the corpus itself always runs as well).
    /// [`ITERATIONS_ENV`] overrides it.
    pub fn iterations(mut self, iterations: usize) -> Self {
        self.iterations = iterations;
        self
    }

    /// Longest mutated input.
    pub fn max_len(mut self, max_len: usize) -> Self {
        self.max_len = max_len;
        self
    }

    /// Largest single allocation the target may make for one input. Only
    /// checked when the test binary's global allocator is a
    /// [`TrackingAllocator`] (the run fails otherwise, so the limit can't
    /// silently stop being checked).
    pub fn max_allocation(mut self, bytes: usize) -> Self {
        self.max_allocation = Some(bytes);
        self
    }

    /// Longest time one input may take before it counts as a hang.
    pub fn slow_input(mut self, limit: Duration) -> Self {
        self.slow_input = limit;
        self
    }

    /// Runs the corpus and the mutated inputs through `target`, panicking
    /// with a reproducible description at the first failure. [`SEED_ENV`]
    /// and [`ITERATIONS_ENV`] override the seed and the number of inputs.
    pub fn run(self, target: impl FnMut(&[u8])) {
        self.run_with(Overrides::from_env(|name| std::env::var(name).ok()), target);
    }

    fn run_with(mut self, overrides: Overrides, mut target: impl FnMut(&[u8])) {
        let seed = overrides.seed.unwrap_or_else(|| name_seed(&self.name));
        let iterations = overrides.iterations.unwrap_or(self.iterations);
        if self.max_allocation.is_some() {
            // Any allocation activates the tracker; make one so the check
            // below doesn't depend on what ran before.
            drop(std::hint::black_box(Vec::<u8>::with_capacity(1)));
            assert!(
                TrackingAllocator::is_active(),
                "campaign {}: max_allocation needs TrackingAllocator as the global allocator",
                self.name
            );
        }

        for (index, input) in self.corpus.iter().enumerate() {
            self.check(&mut target, input, seed, &format!("corpus entry {index}"));
        }
        let mut generator = self.generator.take();
        let mut rng = Rng::new(seed ^ 0x5555_5555_5555_5555);
        let mut mutator = Mutator::new(Rng::new(seed), &self.corpus, &self.dictionary, self.max_len);
        for iteration in 0..iterations {
            let input = match generator.as_mut() {
                Some(generate) if !rng.one_in(4) => {
                    let mut input = generate(&mut rng, &self.corpus);
                    input.truncate(self.max_len);
                    input
                }
                _ => mutator.next_input(),
            };
            self.check(&mut target, &input, seed, &format!("mutated input {iteration}"));
        }
    }

    fn check(&self, target: &mut impl FnMut(&[u8]), input: &[u8], seed: u64, which: &str) {
        TrackingAllocator::reset_peak();
        let started = Instant::now();
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| target(input)));
        let elapsed = started.elapsed();
        let peak = TrackingAllocator::peak();

        let problem = if outcome.is_err() {
            Some("panicked".to_owned())
        } else if elapsed > self.slow_input {
            Some(format!("took {elapsed:?} (limit {:?})", self.slow_input))
        } else {
            self.max_allocation
                .filter(|&limit| peak > limit)
                .map(|limit| format!("allocated {peak} bytes at once (limit {limit})"))
        };
        if let Some(problem) = problem {
            panic!(
                "campaign {}: the target {problem} on {which} (seed {seed}, {SEED_ENV}={seed} reproduces it); \
                 input of {} bytes: {}",
                self.name,
                input.len(),
                hex(input)
            );
        }
    }
}

/// The input as text, the way text parsers receive bytes from outside
/// (invalid UTF-8 replaced).
pub fn text(input: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(input)
}

/// What the environment changes about a campaign ([`SEED_ENV`],
/// [`ITERATIONS_ENV`]). Read once per run, through `lookup`, so the
/// harness's own tests don't depend on the environment they run in (the
/// weekly scheduled job sets both variables for every test binary).
#[derive(Debug, Default, PartialEq, Eq)]
struct Overrides {
    seed: Option<u64>,
    iterations: Option<usize>,
}

impl Overrides {
    fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self { seed: env_number(&lookup, SEED_ENV), iterations: env_number(&lookup, ITERATIONS_ENV) }
    }
}

/// The variable's value as a number, if set; a value that isn't one is a
/// mistake in the test setup, not something to ignore.
fn env_number<T: std::str::FromStr>(lookup: impl Fn(&str) -> Option<String>, name: &str) -> Option<T> {
    let value = lookup(name)?;
    match value.trim().parse() {
        Ok(number) => Some(number),
        Err(_) => panic!("{name} must be a number, not {value:?}"),
    }
}

/// FNV-1a of the name: a stable, distinct seed per campaign.
fn name_seed(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

fn hex(input: &[u8]) -> String {
    let shown = &input[..input.len().min(SHOWN_INPUT_BYTES)];
    let mut out = String::with_capacity(shown.len() * 2 + 16);
    for byte in shown {
        let _ = write!(out, "{byte:02x}");
    }
    if shown.len() < input.len() {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOCATOR: TrackingAllocator = TrackingAllocator;

    #[test]
    fn a_well_behaved_target_passes() {
        let mut runs = 0;
        Campaign::new("well-behaved", [&b"abc"[..], b""]).iterations(100).max_allocation(1 << 20).run_with(
            Overrides::default(),
            |input| {
                runs += 1;
                let _ = std::str::from_utf8(input);
            },
        );
        assert_eq!(runs, 102);
    }

    #[test]
    fn a_panic_is_reported_with_the_input() {
        let result = panic::catch_unwind(|| {
            Campaign::new("panics", [b"ok"])
                .iterations(500)
                .run_with(Overrides::default(), |input| assert!(input != b"ok", "boom"));
        });
        let message = *result.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("panicked on corpus entry 0"), "{message}");
        assert!(message.contains("6f6b"), "{message}");
    }

    #[test]
    fn a_large_allocation_is_reported() {
        let result = panic::catch_unwind(|| {
            Campaign::new("allocates", [b"x"]).iterations(1).max_allocation(1024).run_with(
                Overrides::default(),
                |input| {
                    std::hint::black_box(vec![0u8; 4096 + input.len()]);
                },
            );
        });
        let message = *result.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("allocated"), "{message}");
    }

    #[test]
    fn a_slow_input_is_reported() {
        let result = panic::catch_unwind(|| {
            Campaign::new("slow", [b"x"])
                .iterations(0)
                .slow_input(Duration::from_millis(1))
                .run_with(Overrides::default(), |_| std::thread::sleep(Duration::from_millis(20)));
        });
        let message = *result.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("took"), "{message}");
    }

    #[test]
    fn runs_are_deterministic() {
        let collect = || {
            let mut seen = Vec::new();
            Campaign::new("deterministic", [b"hello world"])
                .iterations(50)
                .run_with(Overrides::default(), |input| seen.push(input.to_vec()));
            seen
        };
        assert_eq!(collect(), collect());
    }

    #[test]
    fn a_generator_makes_most_inputs() {
        let mut generated = 0;
        Campaign::new("generated", [b"a"]).iterations(400).generator(|_, _| b"generated".to_vec()).run_with(
            Overrides::default(),
            |input| {
                generated += usize::from(input == b"generated");
            },
        );
        assert!((250..=350).contains(&generated), "{generated}");
    }

    #[test]
    fn overrides_replace_the_seed_and_the_iteration_count() {
        let mut runs = 0;
        let mut first_input = Vec::new();
        Campaign::new("overridden", [b"abc"]).iterations(100).run_with(
            Overrides { seed: Some(7), iterations: Some(3) },
            |input| {
                runs += 1;
                if runs == 2 {
                    first_input = input.to_vec();
                }
            },
        );
        assert_eq!(runs, 4);

        let mut same_seed_input = Vec::new();
        Campaign::new("renamed", [b"abc"]).iterations(1).run_with(
            Overrides { seed: Some(7), iterations: None },
            |input| {
                same_seed_input = input.to_vec();
            },
        );
        assert_eq!(first_input, same_seed_input, "the seed, not the name, decides the inputs");
    }

    #[test]
    fn overrides_are_read_from_the_variables() {
        let environment = |name: &str| match name {
            SEED_ENV => Some(" 20261207 ".to_owned()),
            ITERATIONS_ENV => Some("30000".to_owned()),
            _ => None,
        };
        assert_eq!(Overrides::from_env(environment), Overrides { seed: Some(20_261_207), iterations: Some(30_000) });
        assert_eq!(Overrides::from_env(|_| None), Overrides::default());
    }

    #[test]
    #[should_panic(expected = "KONTOFUX_FUZZ_ITERATIONS must be a number")]
    fn a_malformed_override_is_an_error() {
        Overrides::from_env(|name| (name == ITERATIONS_ENV).then(|| "many".to_owned()));
    }

    #[test]
    fn hex_is_truncated() {
        assert_eq!(hex(b"\x00\xff"), "00ff");
        assert!(hex(&[0u8; SHOWN_INPUT_BYTES + 1]).ends_with("..."));
    }
}
