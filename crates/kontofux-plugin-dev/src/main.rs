/* main.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! `kontofux-plugin-dev`: a plugin developer's runner (docs/plugins.md).
//!
//! It runs a plugin's component, signed or not, in Kontofux's plugin host
//! library, the plugin's thread sandboxed like the plugin host where the
//! kernel can: against the plugin's live hosts (`--live`, with the same
//! host and address checks as in Kontofux), a loopback test server of the
//! developer's (`--test-server`), or recorded exchanges (`--replay`, no
//! network at all). Prompts come on the terminal; the login's state stays
//! in a throwaway directory the developer names (never one of Kontofux's
//! data directories), and only with `--keep-state`. `--record` keeps the
//! exchanges of a run as fixtures, scrubbed and reviewed first.
//!
//! It also makes and checks bundles (`pack`, `check`), with Kontofux's own
//! reader and checks.
//!
//! It uses no database and no account data of Kontofux; Kontofux never
//! starts it.

mod args;
mod bundle;
mod kept;
mod paths;
mod run;
mod sign_in;
mod terminal;

use std::process::ExitCode;

use crate::args::{Command, USAGE};

/// Exit codes: the run or check failed; the command line or a file was
/// wrong.
const EXIT_FAILED: u8 = 1;
const EXIT_USAGE: u8 = 2;

fn write_new(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{}: {e} (it is never replaced)", path.display()))?;
    file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", path.display()))
}

fn execute(command: Command) -> Result<bool, String> {
    match command {
        Command::Help => {
            println!("{USAGE}");
            Ok(true)
        }
        Command::CodeHash { code } => {
            println!("{}", bundle::code_hash(&bundle::read_code(&code)?));
            Ok(true)
        }
        Command::Manifest { manifest, code } => {
            let code = bundle::read_code(&code)?;
            let text = bundle::with_code(&bundle::read_manifest(&manifest)?, &bundle::code_hash(&code))?;
            bundle::check_api(&bundle::parse_manifest(&text)?, &code)?;
            for warning in bundle::warnings(&text) {
                eprintln!("{warning}");
            }
            print!("{text}");
            Ok(true)
        }
        Command::Pack { manifest, code, output, signing } => {
            let manifest = bundle::read_manifest(&manifest)?;
            let (bytes, parsed) = bundle::pack(&manifest, &bundle::read_code(&code)?, &signing)?;
            for warning in bundle::warnings(&manifest) {
                eprintln!("{warning}");
            }
            let manifest = parsed;
            write_new(&output, &bytes)?;
            println!("packed {} {} into {}", manifest.id, manifest.version, output.display());
            Ok(true)
        }
        Command::Check { bundle: path } => {
            let bytes = bundle::read_bounded(&path, kontofux_app::plugins::bundle::MAX_CODE_LEN + (1 << 20))?;
            let checked = bundle::check_bytes(&bytes)?;
            for warning in &checked.warnings {
                eprintln!("{warning}");
            }
            println!("{}", bundle::describe(&checked));
            Ok(true)
        }
        Command::Run(run) => run::run(run),
    }
}

fn main() -> ExitCode {
    let command = match args::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("kontofux-plugin-dev: {e}\n\n{USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match execute(command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(EXIT_FAILED),
        Err(e) => {
            eprintln!("kontofux-plugin-dev: {e}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}
