/* terminal.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin's prompts on the developer's terminal (or from standard
//! input, for a scripted replay): secrets are read without echo, nothing
//! the user types is printed or kept beyond the run.

use std::io::{self, BufRead, Write};
use std::os::fd::AsRawFd;

use kontofux_banking::validate::MAX_CREDENTIAL_LEN;
use kontofux_banking::{Answer, Prompt, Secret};
use zeroize::Zeroizing;

use crate::bundle::read_bounded;

/// What kind of secret an answer was, for scrubbing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typed {
    Password,
    Bundle,
    Code,
    /// A cookie of the sign-in window's session.
    Cookie,
}

/// Turns the terminal's echo off until dropped.
struct NoEcho {
    saved: Option<libc::termios>,
}

impl NoEcho {
    fn new() -> Self {
        let fd = io::stdin().as_raw_fd();
        // SAFETY: a zeroed termios is valid for tcgetattr to fill in.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: a valid descriptor and termios.
        if unsafe { libc::isatty(fd) } != 1 || unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Self { saved: None };
        }
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: as above; the original is put back on drop.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
            return Self { saved: None };
        }
        Self { saved: Some(saved) }
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            // SAFETY: the termios read in `new`.
            unsafe { libc::tcsetattr(io::stdin().as_raw_fd(), libc::TCSANOW, saved) };
            eprintln!();
        }
    }
}

/// One line of standard input, without its line break; `None` at its end.
fn read_line(secret: bool) -> io::Result<Option<Zeroizing<String>>> {
    let _quiet = secret.then(NoEcho::new);
    let mut line = Zeroizing::new(String::new());
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Ok(None);
    }
    while line.ends_with(['\n', '\r']) {
        line.pop();
    }
    Ok(Some(line))
}

fn ask(question: &str, secret: bool) -> io::Result<Option<Zeroizing<String>>> {
    eprint!("{question} ");
    io::stderr().flush()?;
    read_line(secret)
}

/// A credential bundle: typed, or `@<file>` (a `credentials.json`, at most
/// 8 KiB).
fn bundle(line: Zeroizing<String>) -> Result<Zeroizing<String>, String> {
    match line.strip_prefix('@') {
        Some(path) => {
            let bytes = Zeroizing::new(read_bounded(std::path::Path::new(path.trim()), MAX_CREDENTIAL_LEN)?);
            let text = std::str::from_utf8(&bytes).map_err(|_| "the bundle's file is not text".to_owned())?;
            Ok(Zeroizing::new(text.trim().to_owned()))
        }
        None => Ok(line),
    }
}

/// A secret the user typed, and what kind it was.
pub type TypedSecret = (Typed, Zeroizing<String>);

/// Asks `prompt` until the answer fits it: an empty line (or the input's
/// end) cancels. Returns the answer and, for a secret, what it was.
pub fn answer(prompt: &Prompt) -> io::Result<(Answer, Option<TypedSecret>)> {
    let message = |text: &str| {
        if !text.is_empty() {
            eprintln!("  Message from the plugin: {text}");
        }
    };
    loop {
        let (answer, typed) = match prompt {
            Prompt::Secret(secret) => {
                eprintln!("The plugin asks for its login's password.");
                message(&secret.text);
                let Some(line) = ask("Password (empty to cancel):", true)? else { return Ok((Answer::Cancel, None)) };
                if line.is_empty() {
                    return Ok((Answer::Cancel, None));
                }
                (Answer::Secret(Secret::new(line.to_string())), Some((Typed::Password, line)))
            }
            Prompt::Credential(credential) => {
                eprintln!("The plugin asks for its login's credential bundle.");
                message(&credential.message);
                let Some(line) = ask("Bundle, or @<file> (empty to cancel):", true)? else {
                    return Ok((Answer::Cancel, None));
                };
                if line.is_empty() {
                    return Ok((Answer::Cancel, None));
                }
                match bundle(line) {
                    Ok(bundle) => (Answer::Credential(Secret::new(bundle.to_string())), Some((Typed::Bundle, bundle))),
                    Err(e) => {
                        eprintln!("{e}");
                        continue;
                    }
                }
            }
            Prompt::Tan(tan) => {
                eprintln!("The plugin asks for a one-time code.");
                message(&tan.text);
                let Some(line) = ask("Code (empty to cancel):", false)? else { return Ok((Answer::Cancel, None)) };
                if line.is_empty() {
                    return Ok((Answer::Cancel, None));
                }
                (Answer::Secret(Secret::new(line.to_string())), Some((Typed::Code, line)))
            }
            Prompt::Decoupled(approval) => {
                eprintln!("The plugin asks you to approve in the provider's app.");
                message(&approval.text);
                let Some(line) = ask("Press Enter once you did (or type cancel):", false)? else {
                    return Ok((Answer::Cancel, None));
                };
                (if line.trim() == "cancel" { Answer::Cancel } else { Answer::CheckNow }, None)
            }
            Prompt::OpenLink(link) => {
                // The runner opens nothing: the address is the manifest's.
                eprintln!("The plugin asks to open its {:?} page (the manifest's [links]).", link.link);
                let Some(line) = ask("Press Enter once you opened it (or type cancel):", false)? else {
                    return Ok((Answer::Cancel, None));
                };
                (if line.trim() == "cancel" { Answer::Cancel } else { Answer::Approved }, None)
            }
            // Plugins send no orders.
            Prompt::PayeeVerification(_) => return Ok((Answer::Cancel, None)),
            // The sign-in window (`crate::sign_in`), never a question here.
            Prompt::SignIn(_) => return Ok((Answer::Cancel, None)),
        };
        if prompt.accepts(&answer) {
            return Ok((answer, typed));
        }
        eprintln!("That doesn't fit what the plugin asked; try again.");
    }
}
