/* helper.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The built helper binary, driven like the app drives it: over pipes,
//! without network.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use kontofux_banking::framing::{self, read_frame, read_message, write_message};
use kontofux_banking::log_forward::parse_record;
use kontofux_banking::protocol::{
    ClientMessage, Handshake, HandshakeReply, RequestId, ServiceMessage, PROTOCOL_VERSION,
};
use kontofux_banking::sandbox::{Protection, SandboxReport};
use kontofux_banking::{
    AccountFetch, AccountRef, Answer, BankErrorKind, ClientInfo, ConnectionRef, DateRange, FetchRequest, FileContent,
    FileFormat, ImportFileRequest, OrderRequest, PaymentKind, PaymentOutcome, PaymentRequest, Prompt, Request,
    RequestProblem, Response, Secret, SetupRequest, SetupResponse,
};
use kontofux_model::import_profile::Delimiter;
use kontofux_model::{offline_demo, BackendId, ConnectionKind, Currency, Date, FinTsPinTan, Money, Timestamp};

const HELPER: &str = env!("CARGO_BIN_EXE_kontofux-bank-helper");

/// A fresh, owner-only temporary directory with a random name, removed on
/// drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = std::env::temp_dir().join(format!("kontofux-bank-helper-test-{name}"));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spawn(args: &[&str]) -> Child {
    spawn_with(args, &[])
}

/// The helper with `args` and, like the app starts it, an environment of
/// just the variables named (and its log filter).
fn spawn_with(args: &[&str], env: &[(&str, &str)]) -> Child {
    Command::new(HELPER)
        .args(args)
        .env_clear()
        .env("KONTOFUX_LOG", "debug")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the helper binary starts")
}

/// The helper as the app starts it outside dev mode for a request that
/// talks to the bank.
fn spawn_helper() -> Child {
    let version = PROTOCOL_VERSION.to_string();
    spawn(&["--protocol", &version])
}

/// The helper as the app starts it for a request that never talks to the
/// bank (capabilities, file import, ...).
fn spawn_offline() -> Child {
    let version = PROTOCOL_VERSION.to_string();
    spawn(&["--protocol", &version, "--offline"])
}

/// Sends `request` as request `id` without state and returns the response.
fn request(stdin: &mut ChildStdin, stdout: &mut ChildStdout, id: u64, request: Request) -> ServiceMessage {
    let message = ClientMessage::Request {
        id: RequestId(id),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request,
    };
    write_message(stdin, &message).unwrap();
    read_message(stdout).unwrap()
}

/// Completes the handshake and returns the sandbox the helper reports.
fn ready(stdin: &mut ChildStdin, stdout: &mut ChildStdout) -> SandboxReport {
    handshake(stdin, stdout, PROTOCOL_VERSION);
    match read_message(stdout).unwrap() {
        ServiceMessage::Ready { sandbox, .. } => sandbox,
        other => panic!("{other:?}"),
    }
}

fn handshake(stdin: &mut ChildStdin, stdout: &mut ChildStdout, version: u32) -> HandshakeReply {
    let frame = framing::frame_bytes(&Handshake { version }.encode()).unwrap();
    stdin.write_all(&frame).unwrap();
    HandshakeReply::decode(&read_frame(stdout).unwrap()).expect("a handshake reply")
}

/// Waits for the helper; returns its exit code and log lines.
fn finish(mut child: Child) -> (i32, Vec<String>) {
    drop(child.stdin.take());
    let mut log = String::new();
    child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    let status = child.wait().unwrap();
    (status.code().expect("exited normally"), log.lines().map(str::to_owned).collect())
}

fn assert_all_lines_are_records(log: &[String]) {
    for line in log {
        assert!(parse_record(line).is_some(), "not a log record: {line:?}");
    }
}

#[test]
fn handshake_and_capabilities_over_pipes() {
    let mut child = spawn_offline();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());

    assert_eq!(
        handshake(&mut stdin, &mut stdout, PROTOCOL_VERSION),
        HandshakeReply { version: PROTOCOL_VERSION, accepted: true }
    );
    let ready: ServiceMessage = read_message(&mut stdout).unwrap();
    let ServiceMessage::Ready { backend, .. } = ready else { panic!("{ready:?}") };
    assert_eq!(backend, BackendId::new("kontofux-fints").unwrap());

    let response = request(&mut stdin, &mut stdout, 1, Request::Capabilities);
    // A state would have arrived first, as its own message.
    let ServiceMessage::Response { request, outcome: Ok(Response::Capabilities(caps)) } = response else {
        panic!("unexpected {response:?}")
    };
    assert_eq!(request, RequestId(1));
    assert_eq!(caps.backend_name, "kontofux-fints");
    assert!(caps.components.iter().any(|c| c.name == "kontofux-fints"));

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    // Nothing but frames ever appears on the protocol channel.
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "stray bytes on the protocol channel: {rest:?}");

    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:#?}");
    assert_all_lines_are_records(&log);
}

#[test]
fn a_protocol_mismatch_is_refused_in_the_handshake() {
    let mut child = spawn_helper();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let reply = handshake(&mut stdin, &mut stdout, PROTOCOL_VERSION + 1);
    assert_eq!(reply, HandshakeReply { version: PROTOCOL_VERSION, accepted: false });
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 4);
    assert!(log.iter().any(|line| line.contains("protocol version")), "{log:#?}");
}

#[test]
fn closing_the_pipe_without_a_handshake_ends_the_helper() {
    let child = spawn_helper();
    let (code, log) = finish(child);
    assert_eq!(code, 4);
    assert_all_lines_are_records(&log);
}

#[test]
fn garbage_after_the_handshake_ends_the_session() {
    let mut child = spawn_helper();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout, PROTOCOL_VERSION);
    let _ready: ServiceMessage = read_message(&mut stdout).unwrap();
    stdin.write_all(b"\x04\0\0\0\xff\xff\xff\xff").unwrap();
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 4);
    assert!(log.iter().any(|line| line.contains("protocol violation")), "{log:#?}");
}

/// A statement file is read in the helper, offline: the transactions
/// arrive ahead of the response, and a file of no known format is left to
/// the user.
#[test]
fn statement_files_are_read_in_the_helper() {
    let mut child = spawn_offline();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let report = ready(&mut stdin, &mut stdout);
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(report.protection(), Protection::Full, "{report}");
    }

    let mt940 = b":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
:61:2601020102D12,50NDDTNONREF//BANKREF-9\r\n:86:105?20Rechnung 9?32Stadtwerke\r\n:62F:C260102EUR87,50\r\n-";
    let file = |data: &[u8]| Request::ImportFile(ImportFileRequest::statement(None, data.to_vec()));
    let first = request(&mut stdin, &mut stdout, 1, file(mt940));
    let ServiceMessage::Transactions { transactions, .. } = first else { panic!("{first:?}") };
    assert_eq!(transactions.len(), 1);
    let response: ServiceMessage = read_message(&mut stdout).unwrap();
    let ServiceMessage::Response { outcome: Ok(Response::Imported(FileContent::Statements(imported))), .. } = response
    else {
        panic!("{response:?}")
    };
    assert_eq!(imported.format, FileFormat::Mt940);
    assert_eq!(imported.accounts[0].account.bank_code.as_deref(), Some("37040044"));

    let response = request(&mut stdin, &mut stdout, 2, file(b"Datum;Betrag\n"));
    let ServiceMessage::Response { outcome: Err(error), .. } = response else { panic!("{response:?}") };
    assert_eq!(error.problem, Some(RequestProblem::UnknownFormat));

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
}

/// Reads messages until the response, counting the table rows that come
/// ahead of it.
fn response_after_rows(stdout: &mut ChildStdout) -> (usize, usize, ServiceMessage) {
    let (mut frames, mut rows) = (0, 0);
    loop {
        match read_message(stdout).unwrap() {
            ServiceMessage::TableRows { rows: batch, .. } => {
                frames += 1;
                rows += batch.len();
            }
            response @ ServiceMessage::Response { .. } => return (frames, rows, response),
            other => panic!("{other:?}"),
        }
    }
}

fn send_file(stdin: &mut ChildStdin, id: u64, file: ImportFileRequest) {
    let request = Request::ImportFile(file);
    let message = ClientMessage::Request {
        id: RequestId(id),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request,
    };
    write_message(stdin, &message).unwrap();
}

/// The other kinds of imported files are read in the helper too, inside
/// its sandbox: a table's rows arrive in batches ahead of the response, a
/// profile file comes back as a profile, a QIF file whose dates leave the
/// order open is left to the user, and a ZIP archive's statements are read
/// by the backend's own readers.
#[test]
fn tables_profiles_qif_and_bundles_are_read_in_the_helper() {
    let mut child = spawn_offline();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let report = ready(&mut stdin, &mut stdout);
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(report.protection(), Protection::Full, "{report}");
    }

    let mut csv = String::from("Buchungstag;Empfänger;Betrag\n");
    for n in 0..12_000 {
        csv.push_str(&format!("01.12.2026;Muster {n};-{n},00\n"));
    }
    send_file(&mut stdin, 1, ImportFileRequest::statement(None, csv.into_bytes()));
    let (frames, rows, response) = response_after_rows(&mut stdout);
    assert!(frames >= 2, "{frames} frames");
    assert_eq!(rows, 12_001);
    let ServiceMessage::Response { outcome: Ok(Response::Imported(FileContent::Table(table))), .. } = response else {
        panic!("{response:?}")
    };
    assert!(table.rows.is_empty(), "the rows came ahead");
    assert_eq!(table.dialect.delimiter, Delimiter::Semicolon);

    let profile = "format = \"kontofux-import-profile\"\nformat_version = 1\nname = \"Musterbank\"\n\
date_format = \"dd.mm.yyyy\"\nnumber_format = \"decimal-comma\"\nsign = \"signed\"\ncolumns = [\"amount\"]\n\
[match]\nheader = [\"Betrag\"]\n";
    let file = ImportFileRequest::profile(profile.into());
    let response = request(&mut stdin, &mut stdout, 2, Request::ImportFile(file));
    let ServiceMessage::Response { outcome: Ok(Response::Imported(FileContent::Profile(profile))), .. } = response
    else {
        panic!("{response:?}")
    };
    assert_eq!(profile.name, "Musterbank");

    let qif = b"!Type:Bank\nD03/04/2026\nT-1.00\n^\n".to_vec();
    let response = request(&mut stdin, &mut stdout, 3, Request::ImportFile(ImportFileRequest::statement(None, qif)));
    let ServiceMessage::Response { outcome: Err(error), .. } = response else { panic!("{response:?}") };
    assert_eq!(error.problem, Some(RequestProblem::AmbiguousDateOrder));

    let mt940 = b":20:STARTUMSE\r\n:25:37040044/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
:61:2601020102D12,50NDDTNONREF//BANKREF-9\r\n:86:105?20Rechnung 9?32Stadtwerke\r\n:62F:C260102EUR87,50\r\n-";
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    // Unpacked inside the sandbox: deflated and stored entries.
    let method = |method| zip::write::SimpleFileOptions::default().compression_method(method);
    for (name, content, compression) in [
        ("2026-01-02.sta", &mt940[..], zip::CompressionMethod::Deflated),
        ("statement.pdf", b"%PDF-1.7", zip::CompressionMethod::Stored),
    ] {
        archive.start_file(name, method(compression)).unwrap();
        archive.write_all(content).unwrap();
    }
    send_file(&mut stdin, 4, ImportFileRequest::statement(None, archive.finish().unwrap().into_inner()));
    let first = read_message(&mut stdout).unwrap();
    let ServiceMessage::Transactions { account: 0, transactions, .. } = first else { panic!("{first:?}") };
    assert_eq!(transactions.len(), 1);
    let response: ServiceMessage = read_message(&mut stdout).unwrap();
    let ServiceMessage::Response { outcome: Ok(Response::Imported(FileContent::Statements(file))), .. } = response
    else {
        panic!("{response:?}")
    };
    assert_eq!((file.format, file.accounts.len()), (FileFormat::Mt940, 1));

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
}

/// The bank directory answers offline, inside the sandbox, from the
/// official institute list: a real bank with its `https` server, never a
/// sample or demo bank.
#[test]
fn banks_are_looked_up_offline_in_the_official_directory() {
    let mut child = spawn_offline();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let report = ready(&mut stdin, &mut stdout);
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(report.protection(), Protection::Full, "{report}");
    }
    let lookup = |bank_code: &str| {
        Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: bank_code.into() })
    };

    let found = request(&mut stdin, &mut stdout, 1, lookup("12030000"));
    let ServiceMessage::Response { outcome: Ok(Response::Setup(SetupResponse::Bank(Some(bank)))), .. } = found else {
        panic!("{found:?}")
    };
    assert!(bank.name.is_some());
    assert!(bank.server_url.is_some_and(|url| url.starts_with("https://")));
    for (id, unknown) in [(2, "00000001"), (3, "99912345")] {
        let response = request(&mut stdin, &mut stdout, id, lookup(unknown));
        assert!(
            matches!(
                response,
                ServiceMessage::Response { outcome: Ok(Response::Setup(SetupResponse::Bank(None))), .. }
            ),
            "{unknown}: {response:?}"
        );
    }

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
}

fn connection() -> ConnectionRef {
    ConnectionRef {
        kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12345678".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }),
        backend_ref: Some("1".into()),
    }
}

/// A sync request over the pipes (a depot's holdings and movements
/// included, which need nothing else of the helper) for a login the backend
/// never handed out fails closed, before any contact; a malformed fetch
/// request can't even be sent.
#[test]
fn a_fetch_for_an_unknown_login_fails_closed_and_a_malformed_fetch_is_never_sent() {
    let mut child = spawn_helper();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout, PROTOCOL_VERSION);
    let _ready: ServiceMessage = read_message(&mut stdout).unwrap();
    let fetch = |accounts| Request::FetchAccountData {
        connection: connection(),
        fetch: FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts,
            movements_without_tan: false,
            statements: vec![],
        },
    };
    let account = AccountFetch {
        account: AccountRef { backend_ref: Some("3".into()), ..AccountRef::default() },
        balances: true,
        transactions: Some(DateRange { from: Date::new(2026, 2, 20).unwrap(), to: None }),
        holdings: false,
        pending_list: false,
        depot_movements: None,
    };
    let depot = AccountFetch {
        account: AccountRef { backend_ref: Some("4".into()), ..AccountRef::default() },
        balances: false,
        transactions: None,
        holdings: true,
        pending_list: false,
        depot_movements: Some(DateRange { from: Date::new(2026, 2, 20).unwrap(), to: None }),
    };
    let request = fetch(vec![account.clone(), depot]);
    write_message(
        &mut stdin,
        &ClientMessage::Request {
            id: RequestId(1),
            state: None,
            settled: vec![],
            client: ClientInfo::default(),
            request,
        },
    )
    .unwrap();
    let response: ServiceMessage = read_message(&mut stdout).unwrap();
    let ServiceMessage::Response { outcome: Err(error), .. } = response else { panic!("{response:?}") };
    assert_eq!(error.kind, BankErrorKind::NotFound);

    // An inverted date range is a protocol violation.
    let backwards = AccountFetch {
        transactions: Some(DateRange {
            from: Date::new(2026, 2, 20).unwrap(),
            to: Some(Date::new(2026, 2, 1).unwrap()),
        }),
        ..account
    };
    let frame = framing::encode_message(&ClientMessage::Request {
        id: RequestId(2),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request: fetch(vec![backwards]),
    });
    assert!(frame.is_err(), "the client side refuses to send it");
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
}

#[test]
fn strict_arguments() {
    let version = PROTOCOL_VERSION.to_string();
    for args in [
        &[][..],
        &["--protocol", "999"][..],
        &["--protocol", &version, "--runtime-dir", "/run/user/1000/kontofux"][..],
        &["--protocol", &version, "--demo-bank", "relative/ca.der"][..],
        &["--protocol", &version, "--offline", "--connect-port", "443"][..],
        &["--protocol", &version, "--demo-offline", "--offline"][..],
        &["--protocol", &version, "--demo-offline", "--connect-port", "443"][..],
        &["--protocol", &version, "--demo-bank", "/ca.der", "--demo-offline"][..],
        &["--demo-offline"][..],
        &["--protocol", &version, "--hide", "/data/kontofux"][..],
        &["--protocol", &version, "--extra"][..],
    ] {
        let (code, log) = finish(spawn(args));
        assert_eq!(code, 2, "{args:?}: {log:#?}");
        assert_all_lines_are_records(&log);
        assert!(!log.is_empty(), "{args:?} must explain the refusal");
    }
}

/// A demo bank certificate that can't be used stops the helper before it
/// serves anything.
#[test]
fn an_unusable_demo_bank_certificate_is_refused() {
    let temp = TempDir::new();
    let garbage = temp.0.join("garbage.der");
    fs::write(&garbage, b"not a certificate").unwrap();
    let version = PROTOCOL_VERSION.to_string();
    for ca in [temp.0.join("missing.der"), garbage] {
        let (code, log) = finish(spawn(&["--protocol", &version, "--demo-bank", ca.to_str().unwrap()]));
        assert_eq!(code, 3, "{ca:?}: {log:#?}");
        assert!(log.iter().any(|line| line.contains("demo bank")), "{log:#?}");
    }
}

/// Dev mode: the demo bank's certificate is read before the sandbox hides
/// where it is (here: the temporary directory), and the helper says that it
/// only reaches the demo bank.
#[test]
fn the_demo_bank_certificate_is_read_before_the_sandbox() {
    let temp = TempDir::new();
    let ca = temp.0.join("ca.der");
    fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../kontofux-banking-fints/tests/fixtures/test-ca.der"), &ca)
        .unwrap();
    let version = PROTOCOL_VERSION.to_string();
    let mut child = spawn(&["--protocol", &version, "--demo-bank", ca.to_str().unwrap(), "--connect-port", "3443"]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    ready(&mut stdin, &mut stdout);

    let response = request(&mut stdin, &mut stdout, 1, Request::Capabilities);
    let ServiceMessage::Response { outcome: Ok(Response::Capabilities(caps)), .. } = response else {
        panic!("{response:?}")
    };
    assert_eq!(caps.backend_name, "kontofux-fints (demo bank)");

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:#?}");
}

/// One field of `/proc/<pid>/status`, e.g. `"NoNewPrivs"`.
fn status_field(pid: u32, field: &str) -> Option<String> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|line| Some(line.strip_prefix(field)?.strip_prefix(':')?.trim().to_owned()))
}

/// The helper's session id (`/proc/<pid>/stat`, field 6).
fn session_of(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name in parentheses may contain spaces.
    stat.rsplit_once(')')?.1.split_whitespace().nth(3)?.parse().ok()
}

/// The helper is hardened before it reads its first request: its own
/// session, no new privileges, a seccomp filter (where the kernel has
/// seccomp), no core dumps; and it reports what it enforced.
#[test]
fn the_helper_runs_sandboxed() {
    let mut child = spawn_helper();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let report = ready(&mut stdin, &mut stdout);

    let pid = child.id();
    assert_eq!(session_of(pid), Some(pid), "the helper leads its own session");
    assert_eq!(status_field(pid, "NoNewPrivs").as_deref(), Some("1"));
    let SandboxReport::Applied { landlock, seccomp } = &report else { panic!("{report:?}") };
    if seccomp.is_some() {
        assert_eq!(status_field(pid, "Seccomp").as_deref(), Some("2"), "a seccomp filter is installed");
    }
    let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let core = limits.lines().find(|line| line.starts_with("Max core file size")).unwrap();
    assert_eq!(core.split_whitespace().skip(4).take(2).collect::<Vec<_>>(), ["0", "0"], "{core}");

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:#?}");
    assert!(log.iter().any(|line| line.contains("sandbox:")), "{log:#?}");
    if kontofux_sandbox::tests_require_sandbox() {
        assert!(landlock.is_some() && seccomp.is_some(), "the sandbox is required, but: {report}");
        assert_eq!(report.protection(), Protection::Full);
    } else if report.protection() != Protection::Full {
        eprintln!("the helper's sandbox is incomplete here: {report}");
    }
}

/// Turning the sandbox off is reported to the app, which tells the user.
#[test]
fn a_sandbox_turned_off_is_reported() {
    let version = PROTOCOL_VERSION.to_string();
    let mut child = spawn_with(&["--protocol", &version], &[("KONTOFUX_BANK_HELPER_SANDBOX", "off")]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    assert_eq!(ready(&mut stdin, &mut stdout), SandboxReport::TurnedOff);
    // The process hardening still applies.
    assert_eq!(status_field(child.id(), "NoNewPrivs").as_deref(), Some("1"));
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
}

/// The ports the app names are accepted.
#[test]
fn bank_server_ports_are_accepted() {
    let version = PROTOCOL_VERSION.to_string();
    let mut child = spawn(&["--protocol", &version, "--connect-port", "8443"]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    ready(&mut stdin, &mut stdout);
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:#?}");
}

/// Only the system's trusted certificates count: a helper whose
/// environment would replace them refuses to run.
#[test]
fn a_trust_store_override_is_refused() {
    let version = PROTOCOL_VERSION.to_string();
    for name in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
        let (code, log) = finish(spawn_with(&["--protocol", &version], &[(name, "/tmp/attacker-ca.pem")]));
        assert_eq!(code, 3, "{name}: {log:#?}");
        assert!(log.iter().any(|line| line.contains(name)), "{log:#?}");
    }
}

/// The helper as the app starts it in dev mode for the demo connection.
fn spawn_offline_demo() -> Child {
    let version = PROTOCOL_VERSION.to_string();
    spawn(&["--protocol", &version, "--demo-offline"])
}

fn demo_connection() -> ConnectionRef {
    ConnectionRef { kind: offline_demo::connection_kind(), backend_ref: Some(offline_demo::LOGIN.into()) }
}

/// A transfer from the demo login's main account.
fn demo_transfer() -> PaymentRequest {
    PaymentRequest {
        order_ref: 1,
        account: AccountRef { iban: Some(offline_demo::ACCOUNTS[0].iban.into()), ..AccountRef::default() },
        kind: PaymentKind::Standard,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE53123456780000004300".into(),
        payee_bic: None,
        amount: Money::from_minor(2_000, Currency::EUR),
        purpose: "Demo".into(),
        end_to_end_reference: "KFX-1".into(),
    }
}

/// Sends `request` as request `id` and answers its prompts (any PIN, a
/// TAN) until its response.
fn request_answering(stdin: &mut ChildStdin, stdout: &mut ChildStdout, id: u64, request: Request) -> Response {
    let message = ClientMessage::Request {
        id: RequestId(id),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request,
    };
    write_message(stdin, &message).unwrap();
    loop {
        match read_message(stdout).unwrap() {
            ServiceMessage::Prompt { prompt, body, .. } => {
                let answer = match body {
                    Prompt::Secret(_) => "1234",
                    Prompt::Tan(_) => "123456",
                    other => panic!("unexpected {other:?}"),
                };
                let answer = Answer::Secret(Secret::new(answer.into()));
                write_message(stdin, &ClientMessage::Answer { prompt, answer }).unwrap();
            }
            ServiceMessage::Event { .. } => {}
            ServiceMessage::Response { outcome, .. } => return outcome.expect("a response"),
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// Dev mode's offline demo backend runs in the sandbox without any
/// network, prepares and "sends" a transfer through the real prompts, and
/// serves no other connection.
#[test]
fn the_offline_demo_answers_like_a_bank_without_network() {
    let mut child = spawn_offline_demo();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    handshake(&mut stdin, &mut stdout, PROTOCOL_VERSION);
    let ServiceMessage::Ready { backend, sandbox, .. } = read_message(&mut stdout).unwrap() else {
        panic!("not ready")
    };
    assert_eq!(backend.as_str(), offline_demo::BACKEND_ID);
    if let SandboxReport::Applied { seccomp: Some(seccomp), .. } = &sandbox {
        assert!(seccomp.unix_sockets_for.is_empty(), "offline: no sockets at all");
    }
    if kontofux_sandbox::tests_require_sandbox() {
        assert_eq!(sandbox.protection(), Protection::Full, "{sandbox}");
    }

    let order = OrderRequest::Transfer(demo_transfer());
    let prepare = Request::PrepareOrder { connection: demo_connection(), order: order.clone() };
    let Response::Prepared(prepared) = request_answering(&mut stdin, &mut stdout, 1, prepare) else {
        panic!("not prepared")
    };
    let submit = Request::SubmitOrder { connection: demo_connection(), order, prepared };
    let Response::Order(result) = request_answering(&mut stdin, &mut stdout, 2, submit) else { panic!("no result") };
    assert_eq!(result.outcome, PaymentOutcome::Accepted);

    let account = AccountRef { iban: Some(offline_demo::ACCOUNTS[0].iban.into()), ..AccountRef::default() };
    let list = Request::ListStandingOrders { connection: connection(), account };
    let response = request(&mut stdin, &mut stdout, 3, list);
    let ServiceMessage::Response { outcome: Err(error), .. } = response else { panic!("{response:?}") };
    assert_eq!(error.kind, BankErrorKind::NotFound, "a real connection is never served");

    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    let (code, log) = finish(child);
    assert_eq!(code, 0, "{log:#?}");
    assert_all_lines_are_records(&log);
}

/// The demo bank's "tomorrow" (the earliest execution date it takes) in
/// the time zone `tz`.
fn demo_tomorrow(tz: &str) -> Date {
    let version = PROTOCOL_VERSION.to_string();
    let mut child = spawn_with(&["--protocol", &version, "--demo-offline"], &[("TZ", tz)]);
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    ready(&mut stdin, &mut stdout);
    let order = OrderRequest::Transfer(PaymentRequest {
        kind: PaymentKind::Scheduled(Date::new(2020, 1, 2).unwrap()),
        ..demo_transfer()
    });
    let prepare = Request::PrepareOrder { connection: demo_connection(), order };
    let response = request(&mut stdin, &mut stdout, 1, prepare);
    let ServiceMessage::Response { outcome: Err(error), .. } = response else { panic!("{response:?}") };
    let Some(RequestProblem::ExecutionDateNotAllowed { earliest: Some(earliest), .. }) = error.problem else {
        panic!("{error:?}")
    };
    write_message(&mut stdin, &ClientMessage::Shutdown).unwrap();
    child.stdin = Some(stdin);
    assert_eq!(finish(child).0, 0);
    earliest
}

/// The app's forms go by the local date, so the demo bank must too. The
/// zones are 26 hours apart: their dates always differ, and at least one
/// isn't UTC's.
#[test]
fn the_offline_demo_goes_by_the_local_date() {
    // POSIX zones: the sign is that of UTC minus local time.
    for (tz, hours) in [("EAST-14", 14), ("WEST+12", -12)] {
        let tomorrow = |at: Timestamp| Date::from_day_number((at.0 + hours * 3600).div_euclid(86_400)).add_days(1);
        let before = tomorrow(Timestamp::now());

        let earliest = demo_tomorrow(tz);

        // Midnight may have passed meanwhile.
        assert!([before, tomorrow(Timestamp::now())].contains(&earliest), "{tz}: {earliest:?}, not {before:?}");
    }
}
