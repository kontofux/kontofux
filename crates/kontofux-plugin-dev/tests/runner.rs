/* runner.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The runner with the template plugin: replayed from its fixtures,
//! recorded from a loopback server (scrubbed, reviewed, written only when
//! confirmed) and replayed again, its state kept or not, its directories
//! never Kontofux's. Nothing reaches the network.

mod common;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;

use common::{
    runner, template, template_fixtures, template_manifest, text, ApiServer, Scratch, API_KEY, OWNER_IBAN, PAYEE,
};

const KEYS: &str = "made-up API key\nmade-up API key\nmade-up API key\n";

fn replay_args(scratch: &Scratch, fixtures: &std::path::Path, today: &str) -> Vec<std::ffi::OsString> {
    let state = scratch.dir("state");
    vec![
        "run".into(),
        template_manifest().into(),
        template().into(),
        "--state-dir".into(),
        state.into(),
        "--replay".into(),
        fixtures.into(),
        "--today".into(),
        today.into(),
        "--setting".into(),
        "customer=C-000001".into(),
    ]
}

fn os(args: &[std::ffi::OsString]) -> Vec<&OsStr> {
    args.iter().map(|arg| arg.as_os_str()).collect()
}

#[test]
fn the_template_replays_its_fixtures() {
    let scratch = Scratch::new("replay");
    let output = runner(&scratch, &os(&replay_args(&scratch, &template_fixtures(), "2026-12-19")), KEYS);
    let shown = text(&output);
    assert!(output.status.success(), "{shown}");
    assert!(
        shown.contains("accounts: 2") && shown.contains("account 1: balance 1234.56 EUR, 4 transactions"),
        "{shown}"
    );
    assert!(!shown.contains("unused recorded exchange"), "{shown}");
    if kontofux_sandbox::tests_require_sandbox() {
        assert!(shown.contains("sandbox of the plugin's thread: Landlock and seccomp"), "{shown}");
    }
    assert!(!shown.contains("made-up API key"), "the typed key isn't shown: {shown}");
}

#[test]
fn a_replay_with_a_request_not_recorded_fails() {
    let scratch = Scratch::new("missing");
    // Another day: the transactions are asked for another range.
    let output = runner(&scratch, &os(&replay_args(&scratch, &template_fixtures(), "2026-12-20")), KEYS);
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(1), "{shown}");
    assert!(
        shown.contains(
            "no recorded exchange for GET https://api.example.com/v1/accounts/acc-1/transactions?from=2026-11-20"
        ),
        "{shown}"
    );
    assert!(shown.contains("unused recorded exchange: GET"), "{shown}");
}

#[test]
fn the_state_is_kept_only_when_asked_owner_only() {
    let scratch = Scratch::new("state");
    let mut args = replay_args(&scratch, &template_fixtures(), "2026-12-19");
    args.push("--keep-state".into());
    let output = runner(&scratch, &os(&args), KEYS);
    assert!(output.status.success(), "{}", text(&output));
    let file = scratch.dir("state").join("kontofux-plugin-dev-state.toml");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(scratch.dir("state")).unwrap().permissions().mode() & 0o777, 0o700);
    assert!(text(&output).contains("not encrypted"));
    // The next run takes the kept login (no setup: one session fewer, so
    // the setup's exchange is left).
    let output = runner(&scratch, &os(&replay_args(&scratch, &template_fixtures(), "2026-12-19")), KEYS);
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(1), "an exchange left unused fails a replay: {shown}");
    assert!(shown.contains("set up: skipped"), "{shown}");
    assert!(shown.contains("unused recorded exchange: POST https://api.example.com/v1/session"), "{shown}");
    assert!(!file.exists(), "without --keep-state the kept state is removed");
}

#[test]
fn kontofux_s_data_directories_are_refused_and_left_alone() {
    let scratch = Scratch::new("refused");
    let data = scratch.home().join(".local/share/kontofux");
    for state in
        [data.join("plugin-state"), scratch.home().join(".var/app/io.github.kontofux.Kontofux/x"), scratch.home()]
    {
        let mut args = replay_args(&scratch, &template_fixtures(), "2026-12-19");
        args[4] = state.clone().into();
        let output = runner(&scratch, &os(&args), KEYS);
        let shown = text(&output);
        assert_eq!(output.status.code(), Some(2), "{shown}");
        assert!(shown.contains("Kontofux's data directory"), "{shown}");
        assert!(!state.exists() || state == scratch.home(), "nothing was created: {}", state.display());
    }
    assert!(!data.exists());
    let mut args = replay_args(&scratch, &template_fixtures(), "2026-12-19");
    args.extend(["--record".into(), data.join("fixtures").into()]);
    assert_eq!(runner(&scratch, &os(&args), KEYS).status.code(), Some(2), "a replay doesn't record");
}

fn record_args(scratch: &Scratch, server: &ApiServer, confirm: bool) -> Vec<std::ffi::OsString> {
    let ca = scratch.dir("ca.der");
    std::fs::write(&ca, &server.ca).unwrap();
    let mut args: Vec<std::ffi::OsString> = vec![
        "run".into(),
        template_manifest().into(),
        template().into(),
        "--state-dir".into(),
        scratch.dir("state").into(),
        "--test-server".into(),
        server.address.to_string().into(),
        "--test-ca".into(),
        ca.into(),
        "--today".into(),
        "2026-12-19".into(),
        "--setting".into(),
        "customer=CUST-424242".into(),
        "--record".into(),
        scratch.dir("recorded").into(),
        // Not a setting: only scrub.toml makes a replay scrub it alike.
        "--secret-field".into(),
        "page".into(),
    ];
    if confirm {
        args.push("--confirm-scrubbed".into());
    }
    args
}

/// Recording keeps nothing secret or personal that the rules know, writes
/// only when confirmed, and its fixtures replay.
#[test]
fn a_recording_is_scrubbed_written_when_confirmed_and_replays() {
    let scratch = Scratch::new("record");
    let server = ApiServer::start();
    let keys = format!("{API_KEY}\n{API_KEY}\n{API_KEY}\n");
    let output = runner(&scratch, &os(&record_args(&scratch, &server, false)), &keys);
    let shown = text(&output);
    assert!(output.status.success(), "{shown}");
    assert!(shown.contains("recorded: 6 exchanges"), "{shown}");
    assert!(shown.contains("nothing written"), "{shown}");
    assert!(shown.contains("seen in the run"), "the payee's name is reviewed: {shown}");
    assert_eq!(std::fs::read_dir(scratch.dir("recorded")).unwrap().count(), 0);

    let output = runner(&scratch, &os(&record_args(&scratch, &server, true)), &keys);
    assert!(output.status.success(), "{}", text(&output));
    let mut written = String::new();
    let mut files = 0;
    for entry in std::fs::read_dir(scratch.dir("recorded")).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        written.push_str(&std::fs::read_to_string(&path).unwrap());
        files += 1;
    }
    assert_eq!(files, 7, "three sessions, the accounts, a balance, a page, scrub.toml:\n{written}");
    assert!(written.contains("secret_fields = [\"page\"]"), "{written}");
    assert!(written.contains(&format!("&page={}", "[scrubbed]")), "{written}");
    for secret in [API_KEY, "tok-live-77", "live-session", "CUST-424242", OWNER_IBAN] {
        assert!(!written.contains(secret), "{secret} is in the fixtures:\n{written}");
    }
    assert!(written.contains("[scrubbed]"), "{written}");
    // The payee's name is no rule's: the review named it; the developer
    // would add --scrub for it.
    assert!(written.contains(PAYEE));

    // Recording again into the same directory is refused before the run:
    // nothing is added to or mixed with the fixtures there.
    let again = runner(&scratch, &os(&record_args(&scratch, &server, true)), &keys);
    assert!(!again.status.success());
    assert!(text(&again).contains("is not empty"), "{}", text(&again));
    assert!(!text(&again).contains("recorded:"), "refused before the run: {}", text(&again));
    assert_eq!(std::fs::read_dir(scratch.dir("recorded")).unwrap().count(), 7);

    // The fixtures replay, with another key.
    let replayed = runner(&scratch, &os(&replay_args(&scratch, &scratch.dir("recorded"), "2026-12-19")), KEYS);
    // The replay's customer number differs from the recording's: both are
    // scrubbed alike.
    assert!(replayed.status.success(), "{}", text(&replayed));
    assert!(text(&replayed).contains("account 1: balance 42.00 EUR, 1 transactions"), "{}", text(&replayed));
}

#[test]
fn a_bundle_is_packed_and_checked() {
    let scratch = Scratch::new("pack");
    let bundle = scratch.dir("example-api.kfxplugin");
    let manifest = template_manifest();
    let wasm = template();
    let pack = [
        OsStr::new("pack"),
        manifest.as_os_str(),
        wasm.as_os_str(),
        OsStr::new("--output"),
        bundle.as_os_str(),
        OsStr::new("--unsigned"),
    ];
    let output = runner(&scratch, &pack, "");
    assert!(output.status.success(), "{}", text(&output));
    let output = runner(&scratch, &[OsStr::new("check"), bundle.as_os_str()], "");
    let shown = text(&output);
    assert!(output.status.success() && shown.contains("example-api 0.1.0") && shown.contains("unsigned"), "{shown}");
    assert_eq!(runner(&scratch, &pack, "").status.code(), Some(2), "an existing bundle is never replaced");
    let hash = runner(&scratch, &[OsStr::new("code-hash"), wasm.as_os_str()], "");
    let hash = String::from_utf8(hash.stdout).unwrap();
    let manifest = runner(&scratch, &[OsStr::new("manifest"), manifest.as_os_str(), wasm.as_os_str()], "");
    assert!(String::from_utf8(manifest.stdout).unwrap().contains(&format!("code = \"{}\"", hash.trim())));
}
