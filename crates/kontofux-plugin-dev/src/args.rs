/* args.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage:
  kontofux-plugin-dev code-hash <component.wasm>
  kontofux-plugin-dev manifest <manifest.toml> <component.wasm>
  kontofux-plugin-dev pack <manifest.toml> <component.wasm> --output <bundle.kfxplugin>
                           (--unsigned | --public-key <minisign.pub> --signature <manifest.toml.minisig>)
  kontofux-plugin-dev check <bundle.kfxplugin>
  kontofux-plugin-dev run <manifest.toml> <component.wasm> --state-dir <dir>
                          (--live | --replay <fixtures> | --test-server <127.0.0.1:port> --test-ca <ca.der>)
                          [--setting <key>=<value>]... [--days <n>] [--today <YYYY-MM-DD>] [--keep-state] [--log]
                          [--no-sandbox-i-understand]
                          [--secret-field <name>]... [--record <dir> [--scrub <text>]... [--confirm-scrubbed]]

`manifest` prints the manifest with the component's SHA-256 as its `code`,
ready to sign (minisign -S -m manifest.toml -t \"kontofux-plugin <id> <version>\").
`run` sets the login up (or takes the state kept in --state-dir), reads its
accounts and their last --days days (30). --live reaches the plugin's hosts
on the internet; --replay answers from fixtures and reaches nothing (give it
the --today the fixtures were recorded on). The plugin runs only where its
thread can be sandboxed, unless --no-sandbox-i-understand.
See docs/plugins.md.";

/// Where a run's requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The plugin's hosts on the internet.
    Live,
    /// A loopback server of the developer's (a mock of the site), whose
    /// certificate comes from the authority in `ca` (DER).
    TestServer { address: String, ca: PathBuf },
    /// Nowhere: answered from the fixtures in this directory.
    Replay(PathBuf),
}

/// Recording a run's exchanges as fixtures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub dir: PathBuf,
    /// Texts to scrub besides the settings (names, places).
    pub scrub: Vec<String>,
    /// Write them (after the review); else nothing is written.
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub manifest: PathBuf,
    pub code: PathBuf,
    pub state_dir: PathBuf,
    pub keep_state: bool,
    pub settings: Vec<(String, String)>,
    pub days: u32,
    /// The day the plugin is told is today (for replaying fixtures).
    pub today: Option<kontofux_model::Date>,
    pub source: Source,
    pub record: Option<Recording>,
    /// Field names whose values are secrets, besides the usual ones: for a
    /// recording (kept in its `scrub.toml`), and for a replay besides those
    /// its fixtures' `scrub.toml` names.
    pub secret_fields: Vec<String>,
    /// Show the plugin's own log.
    pub log: bool,
    /// Run the plugin even where no sandbox applies.
    pub without_sandbox: bool,
}

/// How a bundle is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signing {
    /// Not at all: only dev mode runs it.
    Unsigned,
    Signed {
        public_key: PathBuf,
        signature: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    CodeHash { code: PathBuf },
    Manifest { manifest: PathBuf, code: PathBuf },
    Pack { manifest: PathBuf, code: PathBuf, output: PathBuf, signing: Signing },
    Check { bundle: PathBuf },
    Run(RunArgs),
    Help,
}

/// The longest run asked for, in days.
const MAX_DAYS: u32 = 3650;

fn text(arg: OsString) -> Result<String, String> {
    arg.into_string().map_err(|_| "an argument is not UTF-8".to_owned())
}

struct Args {
    rest: std::vec::IntoIter<OsString>,
}

impl Args {
    fn next(&mut self) -> Option<OsString> {
        self.rest.next()
    }

    fn value(&mut self, option: &str) -> Result<OsString, String> {
        self.next().ok_or_else(|| format!("{option} needs a value"))
    }

    fn path(&mut self, what: &str) -> Result<PathBuf, String> {
        self.next().map(PathBuf::from).ok_or_else(|| format!("missing {what}"))
    }
}

/// The command `args` (without the program's name) name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = Args { rest: args.into_iter().collect::<Vec<_>>().into_iter() };
    let Some(command) = args.next() else { return Ok(Command::Help) };
    let command = text(command)?;
    let parsed = match command.as_str() {
        "help" | "--help" | "-h" => Command::Help,
        "code-hash" => Command::CodeHash { code: args.path("the component")? },
        "manifest" => Command::Manifest { manifest: args.path("the manifest")?, code: args.path("the component")? },
        "pack" => pack(&mut args)?,
        "check" => Command::Check { bundle: args.path("the bundle")? },
        "run" => Command::Run(run(&mut args)?),
        other => return Err(format!("unknown command {other:?}")),
    };
    match args.next() {
        Some(extra) => Err(format!("unexpected argument {:?}", extra.to_string_lossy())),
        None => Ok(parsed),
    }
}

fn pack(args: &mut Args) -> Result<Command, String> {
    let manifest = args.path("the manifest")?;
    let code = args.path("the component")?;
    let (mut output, mut unsigned, mut public_key, mut signature) = (None, false, None, None);
    while let Some(option) = args.next() {
        match text(option)?.as_str() {
            "--output" | "-o" => output = Some(PathBuf::from(args.value("--output")?)),
            "--unsigned" => unsigned = true,
            "--public-key" => public_key = Some(PathBuf::from(args.value("--public-key")?)),
            "--signature" => signature = Some(PathBuf::from(args.value("--signature")?)),
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    let signing = match (unsigned, public_key, signature) {
        (true, None, None) => Signing::Unsigned,
        (false, Some(public_key), Some(signature)) => Signing::Signed { public_key, signature },
        _ => return Err("pack needs either --unsigned or both --public-key and --signature".into()),
    };
    let output = output.ok_or("pack needs --output")?;
    Ok(Command::Pack { manifest, code, output, signing })
}

fn run(args: &mut Args) -> Result<RunArgs, String> {
    let manifest = args.path("the manifest")?;
    let code = args.path("the component")?;
    let (mut state_dir, mut keep_state, mut settings, mut days, mut log) = (None, false, Vec::new(), 30, false);
    let mut today = None;
    let mut without_sandbox = false;
    let (mut live, mut replay, mut test_server, mut test_ca) = (false, None, None, None);
    let (mut record, mut scrub, mut secret_fields, mut confirmed) = (None, Vec::new(), Vec::new(), false);
    while let Some(option) = args.next() {
        match text(option)?.as_str() {
            "--state-dir" => state_dir = Some(PathBuf::from(args.value("--state-dir")?)),
            "--keep-state" => keep_state = true,
            "--setting" => {
                let setting = text(args.value("--setting")?)?;
                let (key, value) = setting.split_once('=').ok_or("--setting takes <key>=<value>")?;
                if key.is_empty() {
                    return Err("--setting takes <key>=<value>".into());
                }
                settings.push((key.to_owned(), value.to_owned()));
            }
            "--days" => {
                days = text(args.value("--days")?)?
                    .parse()
                    .ok()
                    .filter(|days| (1..=MAX_DAYS).contains(days))
                    .ok_or(format!("--days takes 1 to {MAX_DAYS}"))?;
            }
            "--today" => {
                let text = text(args.value("--today")?)?;
                today = Some(kontofux_model::Date::parse_iso(&text).ok_or("--today takes a day, YYYY-MM-DD")?);
            }
            "--log" => log = true,
            "--no-sandbox-i-understand" => without_sandbox = true,
            "--live" => live = true,
            "--replay" => replay = Some(PathBuf::from(args.value("--replay")?)),
            "--test-server" => test_server = Some(text(args.value("--test-server")?)?),
            "--test-ca" => test_ca = Some(PathBuf::from(args.value("--test-ca")?)),
            "--record" => record = Some(PathBuf::from(args.value("--record")?)),
            "--scrub" => scrub.push(text(args.value("--scrub")?)?),
            "--secret-field" => secret_fields.push(text(args.value("--secret-field")?)?),
            "--confirm-scrubbed" => confirmed = true,
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    let source = match (live, replay, test_server, test_ca) {
        (true, None, None, None) => Source::Live,
        (false, Some(dir), None, None) => Source::Replay(dir),
        (false, None, Some(address), Some(ca)) => Source::TestServer { address, ca },
        (false, None, None, None) => {
            return Err("run needs --live, --replay <fixtures> or --test-server with --test-ca".into())
        }
        _ => return Err("run takes one of --live, --replay and --test-server (with --test-ca)".into()),
    };
    let record = match record {
        Some(_) if matches!(source, Source::Replay(_)) => {
            return Err("--record records a run that isn't replayed".into())
        }
        Some(dir) => Some(Recording { dir, scrub, confirmed }),
        None if !scrub.is_empty() || confirmed => return Err("--scrub and --confirm-scrubbed go with --record".into()),
        None => None,
    };
    let state_dir = state_dir.ok_or("run needs --state-dir <dir>, a throwaway directory for the login's state")?;
    Ok(RunArgs {
        manifest,
        code,
        state_dir,
        keep_state,
        settings,
        days,
        today,
        source,
        record,
        secret_fields,
        log,
        without_sandbox,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    fn run(args: &[&str]) -> Result<RunArgs, String> {
        let mut all = vec!["run", "m.toml", "p.wasm", "--state-dir", "s"];
        all.extend_from_slice(args);
        match parse_all(&all)? {
            Command::Run(run) => Ok(run),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_run_names_where_its_requests_go() {
        assert!(run(&[]).is_err(), "neither live nor replayed");
        assert_eq!(run(&["--live"]).unwrap().source, Source::Live);
        assert_eq!(run(&["--replay", "f"]).unwrap().source, Source::Replay("f".into()));
        assert_eq!(
            run(&["--test-server", "127.0.0.1:4443", "--test-ca", "ca.der"]).unwrap().source,
            Source::TestServer { address: "127.0.0.1:4443".into(), ca: "ca.der".into() }
        );
        for both in [
            &["--live", "--replay", "f"][..],
            &["--live", "--test-server", "x", "--test-ca", "c"],
            &["--test-server", "x"],
        ] {
            assert!(run(both).is_err(), "{both:?}");
        }
    }

    #[test]
    fn only_a_run_that_reaches_a_server_records() {
        let recorded =
            run(&["--live", "--record", "r", "--scrub", "Erika", "--secret-field", "sid", "--confirm-scrubbed"])
                .unwrap();
        assert_eq!(recorded.record, Some(Recording { dir: "r".into(), scrub: vec!["Erika".into()], confirmed: true }));
        assert_eq!(recorded.secret_fields, ["sid"]);
        let replayed = run(&["--replay", "f", "--secret-field", "tenant"]).unwrap();
        assert_eq!(replayed.secret_fields, ["tenant"], "a replay takes them too");
        assert!(run(&["--replay", "f", "--record", "r"]).is_err());
        assert!(run(&["--live", "--scrub", "x"]).is_err());
        assert!(run(&["--live", "--confirm-scrubbed"]).is_err());
    }

    #[test]
    fn settings_days_and_the_state_dir_are_checked() {
        let parsed =
            run(&["--live", "--setting", "user=demo", "--setting", "empty=", "--days", "90", "--keep-state"]).unwrap();
        assert_eq!(parsed.settings, [("user".into(), "demo".into()), ("empty".into(), String::new())]);
        assert_eq!((parsed.days, parsed.keep_state, parsed.log, parsed.today), (90, true, false, None));
        assert!(!parsed.without_sandbox, "never by default");
        assert!(run(&["--live", "--no-sandbox-i-understand"]).unwrap().without_sandbox);
        let pinned = run(&["--replay", "f", "--today", "2026-12-19"]).unwrap();
        assert_eq!(pinned.today, kontofux_model::Date::new(2026, 12, 19));
        assert!(run(&["--replay", "f", "--today", "19.12.2026"]).is_err());
        assert!(run(&["--live", "--setting", "novalue"]).is_err());
        assert!(run(&["--live", "--setting", "=x"]).is_err());
        for days in ["0", "3651", "x"] {
            assert!(run(&["--live", "--days", days]).is_err(), "{days}");
        }
        assert!(parse_all(&["run", "m.toml", "p.wasm", "--live"]).is_err(), "no state dir");
    }

    #[test]
    fn a_bundle_is_packed_signed_or_unsigned() {
        assert_eq!(
            parse_all(&["pack", "m.toml", "p.wasm", "-o", "b.kfxplugin", "--unsigned"]),
            Ok(Command::Pack {
                manifest: "m.toml".into(),
                code: "p.wasm".into(),
                output: "b.kfxplugin".into(),
                signing: Signing::Unsigned
            })
        );
        let signed =
            parse_all(&["pack", "m.toml", "p.wasm", "-o", "b", "--public-key", "k.pub", "--signature", "m.minisig"]);
        assert!(matches!(signed, Ok(Command::Pack { signing: Signing::Signed { .. }, .. })));
        assert!(parse_all(&["pack", "m.toml", "p.wasm", "-o", "b"]).is_err());
        assert!(parse_all(&["pack", "m.toml", "p.wasm", "-o", "b", "--unsigned", "--public-key", "k"]).is_err());
        assert!(parse_all(&["pack", "m.toml", "p.wasm", "--unsigned"]).is_err());
    }

    #[test]
    fn other_commands_take_their_paths() {
        assert_eq!(parse_all(&[]), Ok(Command::Help));
        assert_eq!(parse_all(&["code-hash", "p.wasm"]), Ok(Command::CodeHash { code: "p.wasm".into() }));
        assert!(parse_all(&["code-hash"]).is_err());
        assert!(parse_all(&["code-hash", "a", "b"]).is_err());
        assert!(parse_all(&["unknown"]).is_err());
    }
}
