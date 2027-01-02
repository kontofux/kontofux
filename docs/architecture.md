# Kontofux architecture

Design reference for developers working on Kontofux. It describes how the
pieces fit together, the rules that keep user data safe, and the
architecture of online banking. Keep it current: when you change something
described here, update this file in the same change.

Read [CONTRIBUTING.md](../CONTRIBUTING.md) first — above all, never run or
test anything against a real user's data directory.

## 1. Crate layout

The shared crates live in `crates/` and use no UI toolkit; the GNOME app's
crate, `kontofux-gnome`, lives in `apps/gnome` with everything only that app
needs (UI files, its meson build, desktop and AppStream data). Translations
(`po/`) and the IBAN font (`assets/fonts/`) are in the repository root.

The application itself is being moved out of the GNOME crate into
`kontofux-app`, which uses no toolkit, so that a native app for another
system can be a shell over the same code: what the GNOME crate holds that
names no toolkit and no operating system (texts, view models, validation,
rules) moves there unchanged, while widgets, drawing and the desktop's
services stay in `apps/gnome`. A module that holds both is split, and keeps
its name in both crates (e.g. `dates`: the formatting in `kontofux-app`, the
conversions from and to GLib for `GtkCalendar` in the GNOME app).

```
kontofux (app)                              kontofux-bank-helper (separate process)
kontofux-gnome                              composition root: serve(adapter)
  │   │   │                                        │                │
  │   │   └──► kontofux-app ──► kontofux-platform  │                │
  │   │        (texts, view       (local time)     │                │
  │   │         models, rules)                     │                │
  │   │          │  └─────────────────────┐        │                │
  │   │          ▼                        ▼        │                │
  │   └──► kontofux-banking-app ──► kontofux-core  │                │
  │        (sync, payments, statements,  │         │                │
  │         import, remembered PINs)     │         │                │
  │                 │                    │         │                │
  └─────────────────┴──► kontofux-banking ◄────────┘                ▼
                         (backend-neutral: BankBackend,   kontofux-banking-fints
                          protocol, service, client,      (adapter: the only crate
                          order rules)         ◄───────── that knows the library)
                                 │                                  │
                                 ▼                                  ▼
                          kontofux-model ◄──────────────  kontofux-fints-banking, -http, -formats
                          (value types, SEPA/FinTS        (the kontofux-fints library,
                           rules; kontofux-core            ../kontofux-fints)
                           builds on it too)
```

| Crate | Responsibility |
|-------|----------------|
| `kontofux-model` | The value types both processes share: exact money and currencies, dates, a bank connection's identity and settings (`BackendId`, `ConnectionKind`, `BackendState`, …), a plugin's identity and a plugin login (`plugin`), saved ways to read import files (`import_profile`), standing order schedules, what banks say beyond the fields (`extras`, §2), the SEPA and FinTS input rules, shared limits, and what the demo database and the offline demo backend share (`offline_demo`). No cryptography, no file access, no database. |
| `kontofux-core` | Domain model, the encrypted database file (format, encryption, versioning), the merge of synced and imported statements, payment orders, settings; builds on `kontofux-model` and re-exports it. No UI, no C dependencies, no banking-backend names or types; everything is unit-testable. |
| `kontofux-app` | The application without a toolkit, shared by every app: the application itself (`application::App`, see "Application layer" below: settings, the session, the savers, undo, the report analysis, locking, the end of the desktop session, unlocking, creating and the password change; `host::Host`, what a shell provides; `paths::AppDirs`, the file names), the user-visible texts and their translation facade (`i18n`: gettext's functions, answered by the translator the app installs; the language list), date formatting, category names, purpose lines, texts that show an IBAN (`IbanText`), what a change touched (`change`), the transaction list's rows, columns and search texts and the list model (`row_list::RowList`, built for 150,000 transactions), the texts of a transaction's details and of what banks say beyond the fields (`transaction_details`, `bank_details`, `bank_facts`), the securities accounts' rows, details, entry forms and payments (`depot_rows`, `depot_bank_details`, `depot_edit`, `depot_payments`), reading typed amounts (`amount_entry`), the Reports tab's words (`report_text`), the colour palette, undo, the saver and its scheduling rules (`SaverState`), the analysis service, the close and lock decisions (`lifecycle`), dev mode, `VERSION`. The rules and texts of the dialogs and views, in modules named like the GNOME app's that show them: bank operations (`bank_service`: `BankService`, which runs them in the bank helper through the shell's `BankShell`, see §9; `BankFailure` and its texts, the sandbox verdict, the helper's environment allow list, mode and arguments; `bank_prompts`: what the PIN, TAN, approval and payee questions say, `OrderContext`, `PinContext`; `bank_progress`: `ProgressGate`; `bank_sync`: `SyncReport`; `bank_setup`, `bank_connections`), payments (`payment_form::validate_input`, `recipient_picker`, `iban_rows`, `address_book`, `payment_dialog`, `payment_orders_view`, `order_review`), the other forms (`account_dialog`, `import_dialog`, `rule_dialog`, `budget_dialog`, `salary_dialog`, `recurring_dialog`, `settings_dialog`, `unlock_page`), views (`accounts`, `statements_view`, `reports`, `category_picker`, `categorise_dialog`, `categories_dialog`, `window`), the charts' data and pan arithmetic (`chart`, `report_charts`, `forecast_chart`, `chart_pan`), the IBAN fields' rules (`iban_text`) and the TAN graphics' geometry (`flicker`, `tan_image`); plugins (`plugins`: bundles, signatures, manifests, approvals, the gate, §9 "Plugins"). Depends on `kontofux-core`, `kontofux-banking`, `kontofux-banking-app` (never a backend; the offline demo backend only for its tests), `kontofux-import`, `kontofux-platform`, `futures-channel`, `log`, `zeroize`, and for plugins `minisign-verify`, `sha2`, `base64ct`, `getrandom`, `serde` and `toml` (tests sign bundles with `ed25519-compact` and `blake2`, with keys made in memory per run). No `unsafe`, no GUI toolkit, no gettext library; tested without a display, on Linux, macOS and Windows. Feature `test-support` (only for other crates' tests): dev mode always on, sample data. |
| `kontofux-platform` | What the app needs from the operating system beyond `std`, one implementation per system chosen at compile time: the local date and time (`time`: `localtime_r` on Unix, `localtime_s` on Windows), the private copies of opened documents (`documents`: written on Linux only, removed on every Unix system; unavailable elsewhere) and starting the bank helper (`helper`: exact environment, working directory, three pipes, threads that keep its I/O off the UI thread, kill and wait; see §9 "Bank helper process") and opening only regular files (`files`: `O_NOFOLLOW | O_NONBLOCK` and `fstat` on Unix, for plugin bundles). Depends only on `kontofux-model`, `libc`, `futures-channel`, `getrandom`, `log` and `zeroize`; derives no paths, keeps no state. |
| `kontofux-gnome` | GTK4/libadwaita application (`kontofux` binary, in `apps/gnome`): a shell over `App` (`KontofuxApplication` implements its `Host` with GLib and forwards its announcements to the windows), windows, dialogs, gettext set-up, the base directories (GLib, the environment), and the dialogs of online banking (`GtkBankShell`: questions, progress, notices, for `kontofux-app`'s `BankService`); what it shows, checks and decides without widgets comes from `kontofux-app`. Depends on `kontofux-app`, `kontofux-banking` and `kontofux-banking-app` — never on an adapter. |
| `kontofux-banking` | Backend-neutral online banking (§9, §10): the `BankBackend` trait and neutral data types, Kontofux's prompt/event model (the `Operation` records what the user answered), the protocol and its framing, the service loop (helper side), the client session logic (app side), the capability model, log forwarding, image decoding for the helper (feature `decode`), and the rules every backend shares: what was reviewed is what is sent (`PreparedOrder::check_describes`), flicker codes (`hhd`). Depends on `kontofux-model`, not on `kontofux-core`. |
| `kontofux-banking-app` | The app's side of online banking, on the database: planning and applying sync, payments and their orders, the backend's tracked orders, electronic statements, imported statement files, login states, account services, remembered PINs. App only. |
| `kontofux-banking-fints` | Implements `BankBackend` with the kontofux-fints library: the library's state per login as `BackendState`, challenges as prompts, prepared and submitted orders, the order record, statement mapping (sync and file import), the HTTPS connector (dev mode: the demo bank only). |
| `kontofux-banking-demo` | Dev mode's offline demo backend: implements `BankBackend` without any bank (PIN, Verification of Payee from a built-in table, TAN or approval, accepted orders that go nowhere), for the demo database's connection only. No banking library, no network. |
| `kontofux-import` | The import of table files, pure and portable (§9 "File import"): detection of a table's header, column roles, formats and sign rule (`detect`), recognition by profiles (`matching`; the built-in ones in `profiles/`, `builtin`), the mapping of rows to neutral bookings with per-row errors (`mapping`), the profile file format (`profile`, TOML), which the helper parses for profile files the user imports, and the export of the user's profiles (`export`). The helper links it, so it never depends on `kontofux-core`. |
| `kontofux-import-readers` | The readers of imported files, linked only by the bank helper (§9 "File import"): `WithFileReaders`, which wraps the helper's backend and answers `ImportFile` itself (passing camt and MT94x on to it), the text encodings (`text`), tables (`table`: CSV dialects, rows as plain text cells), QIF, OFX and ZIP bundles of statement files (`bundle`). Bounded on every axis; no file access, no network. |
| `kontofux-bank-helper` | The bank helper executable (installed to libexecdir): parses its arguments, takes over its standard descriptors, sandboxes itself, runs the service loop with the kontofux-fints adapter (with `--demo-offline`: the offline demo backend). The only place that picks a backend. |
| `kontofux-plugin-host` | The plugin host executable (installed to libexecdir, Linux only, Rust ≥ 1.95): runs one plugin, a WebAssembly component of a released world of the plugin interface (`kontofux:plugin@1.0.0`, `plugin-api/wit/1.0`; every released 1.x world, `world.rs`), in wasmtime with its own small WASI subset, as a banking backend behind the service loop; does the plugin's HTTPS to the hosts its approval grants (public addresses only, rustls); bounds its memory, time, prompts and requests; drops its log unless named. Sandboxes itself like the helper (`PLUGIN_HOST`). Links no storage, database cryptography or banking library. |
| `kontofux-login-window` | The sign-in window of website plugins (installed to libexecdir, Linux only, meson option `login_window`): GTK 4, libadwaita and WebKitGTK 6 in a process of its own, started inside bubblewrap; its checking CONNECT proxy, the navigation and content policy, the fill function, the cookie filter and dev mode's demo login page (§9 "The sign-in window"). Links no storage, database cryptography, banking library or plugin runtime; nothing else links WebKit (tested). |
| `kontofux-sandbox` | Linux process hardening shared by both programs: no core dumps (app and helper); for the helper also non-dumpable, no new privileges, resource limits, closing inherited descriptors, Landlock and a seccomp deny list (raw system calls through `libc`). `policy`: what each kind of restricted process may do (resource limits, readable files, TCP ports, socket families, environment), one constant per kind (`BANK_HELPER`, `PLUGIN_HOST`), and applying it; `address`: which addresses a plugin may reach; `stdio`: the protocol and log channels off descriptors 0 to 2; `login_window`: how the sign-in window is started (bubblewrap's arguments, its environment allow list) and its network-only Landlock and its proxy's policies. |
| `kontofux-fuzz` | Test-only: deterministic mutation harness (seeded mutator, XML value generator, allocation-tracking global allocator) for the `robustness` tests of every untrusted-input parser. No dependencies. |

Dependency direction always points towards `kontofux-model`. GTK,
libadwaita, GLib and the gettext library are used only by `apps/gnome`.
Core never depends on GTK, gettext, a banking backend or the filesystem layout of the
app (paths are passed in). The crate graph follows the process boundary: the
app and the helper share only `kontofux-banking` and `kontofux-model`; the
helper links no code that derives keys or opens, decrypts or writes the
database (`kontofux-core`, `kontofux-banking-app`, argon2, chacha20poly1305),
and the kontofux-fints library, rustls and aws-lc are linked into the helper
alone. A test checks
both on the resolved dependency graph
(`crates/kontofux-bank-helper/tests/dependencies.rs`).

### Portability

Kontofux ships for Linux. The crates that a macOS or Windows app would share
are kept working there now, so that such an app can be built on them later:

- **The portable set** is the workspace's `default-members` in `Cargo.toml`:
  `kontofux-model`, `kontofux-core`, `kontofux-app`, `kontofux-platform`,
  `kontofux-banking`, `kontofux-banking-app`, `kontofux-banking-demo`,
  `kontofux-fuzz`. CI
  builds them with clippy and runs their tests on Windows (x64) and macOS
  (arm64) as well (job `portable`), and the kontofux-fints backend
  (`kontofux-banking-fints`) against the library's mock bank (job
  `portable-banking`); the macOS runs are informational, a clippy
  cross-check for macOS on Linux is required (docs/development.md,
  "Portability"). The app (`kontofux-gnome`), the bank helper and
  `kontofux-sandbox` are Linux only; CI also builds and tests the whole
  workspace on arm64 Linux (job `linux-arm64`).
- **No system-specific code in the portable set**: no `unsafe`, no `libc`,
  no `std::os`, no `cfg(unix)`, `cfg(windows)` or `cfg(target_os)`, no GUI
  toolkit. The exceptions are `kontofux-core/src/fs_atomic.rs` (durable,
  owner-only writes and the database's lock file belong to the storage
  format's guarantees; its renames that never replace, `renameat2` on
  Linux, `renamex_np` on macOS and `MoveFileExW` on Windows, are core's only
  `unsafe` code, under `#![deny(unsafe_code)]`), `kontofux-platform`, whose functions are
  the per-system implementations of what `std` lacks (`time.rs`: the C
  library's local time; `documents.rs`: the private directory's checks;
  `helper/`: starting the bank helper; all its `unsafe` code is in these
  system calls, under `#![deny(unsafe_code)]`), a few Unix-only tests (permissions, symlinks,
  time zones) and `kontofux-fuzz`'s allocation-tracking allocator (test
  only). `kontofux-model`, `kontofux-app`, `kontofux-banking`,
  `kontofux-banking-app` and `kontofux-banking-demo`
  `#![forbid(unsafe_code)]`.
  `crates/kontofux-core/tests/portability.rs` checks the sources for the
  rest (with an allow list of file and pattern) and that the portable
  crates link no GTK, GLib or gettext crate; `unsafe` is kept out by those
  lints, not by the test. The process-boundary test counts `kontofux-app`
  and `kontofux-platform` as the app's side.
- **What `std` provides is used as it is**: the database lock is
  `File::try_lock` (`flock` on Linux and macOS, `LockFileEx` on Windows);
  the bank service's tests talk over `std::io::pipe()`s
  (`kontofux_banking::testing::DuplexPipe`), not Unix sockets.
- **Line endings**: `.gitattributes` (`* -text`) checks every file out
  byte for byte, so fixtures stay byte-exact on Windows.

Known gaps, port work for a Windows or macOS app (not needed by Linux):

- Windows: files and directories get no owner-only permissions (the mode
  bits are Unix only); the protection there is the profile directory's ACL
  (user, SYSTEM, Administrators), to be checked when the app is ported.
- Windows: there is no directory fsync (`fs_atomic.rs`, `sync_dir`), and
  `fs::rename` doesn't write through. NTFS journals the rename, so a file
  is never torn, but a save just before a power loss may be undone (the
  previous complete version stays). `MoveFileExW` with
  `MOVEFILE_WRITE_THROUGH` would make it durable at once. A rename over a
  file another program holds open (a virus scanner, a backup tool) fails;
  the saver's retry covers that.
- New files (`write_new_atomically`, backups in `backups/`) are published
  without replacing by `renameat2(RENAME_NOREPLACE)` on Linux,
  `renamex_np(RENAME_EXCL)` on macOS (APFS, HFS+) and `MoveFileExW` without
  `MOVEFILE_REPLACE_EXISTING` (written through) on Windows. Where the file
  system lacks that (some Linux and macOS file systems), by a hard link, and
  where there are no hard links either (FAT, exFAT, some network and FUSE
  mounts), by a rename checked just before: not atomic, but every caller
  writes under the database's lock or an unguessable name. Before any of
  these, the target name is looked up and anything there refuses the move:
  Windows' rename without replacing still renames onto another hard link
  of the same file (deleting that link), and macOS' isn't documented for
  that case; a temp name linked to the database is such a link when a
  backup of it was just linked in the same second. `MoveFileExW` needs
  Windows' long path support for paths over `MAX_PATH`.
- macOS: `File::sync_all` is `fcntl(F_FULLFSYNC)`, also for the directory
  fsync; CI's macOS job runs the storage tests against it.
- Windows: the bank helper launcher (`kontofux_platform::helper`) only
  starts the process (with `SystemRoot`, in the system directory): no
  AppContainer, job object or process mitigations yet, and `std` lets the
  child inherit every inheritable handle of the app (an explicit handle
  list would be needed); the end of the process is polled every 100 ms.
  No Windows helper exists, so only the launcher's own tests run this.
- Every system but Linux: writing a copy of an opened document fails as
  unsupported (`kontofux_platform::documents`; removing copies works on
  every Unix system). macOS and Windows have no private, memory-backed
  runtime directory: a port chooses the directory and says what it
  protects in its section of the threat model. On macOS (and on Linux
  before 5.11, or where a filter refuses `close_range`) the launcher marks
  descriptors close-on-exec one by one, up to the higher of the soft and
  hard limit of open files (at most 2^20).

### Application layer

`kontofux_app::application::App` is the application without a toolkit:
what the GNOME app's `KontofuxApplication` held that isn't GTK. One `App`
exists per process. It owns the settings and their saver, the session (the
unlocked database, its key and file; `session::Session`), the database's
saver, undo, the report analysis, locking and the end of the desktop
session. A shell (today only the GNOME app) creates it, implements `Host`
for it and registers an observer; everything else is calls into `App`.
GTK, GLib and gettext types appear nowhere in its API.

**Threading.** `App` is a cheap handle (`Rc`) that lives on the UI thread
and is `!Send`, like everything it hands out; it is never locked, so a
re-entrant mistake panics with a backtrace instead of deadlocking. Heavy
work runs on worker threads that `App` starts itself (`std::thread`):
deriving keys (unlock, create, change password), saves, settings writes,
the analysis, removing unused attachments. Only `Send` data crosses; the
result comes back through a `futures-channel` oneshot to a future the host
runs on the UI thread. No public call blocks, except `shutdown`, which
saves on the UI thread as the last thing the process does, and
`StartSettings::load`, which reads the small settings file before there is
a window. A worker that panics or can't start counts as a failure of its
job (the same as before). Workers get an 8 MiB stack, as GLib's thread pool
threads had on Linux (Rust's default is 2 MiB): an overflow would end the
process.

**What the shell provides: `Host`** (`host.rs`), called on the UI thread:

| Method | GTK | Used for |
|---|---|---|
| `now() -> Instant` | `Instant::now()` | every time the saver and the inactivity check decide by; tests run a manual clock |
| `spawn(LocalFuture)` | `glib::spawn_future_local` | completing worker results, the flows below |
| `call_later(Duration, Box<dyn FnOnce()>) -> TimerId`, `cancel(TimerId)` | `glib::timeout_add_local_once`, `SourceId::remove` | a due save, a save's retry, the analysis debounce, the inactivity check; a bank operation's progress delay, deadlines and the helper's start and exit timeouts |
| `call_when_idle(Box<dyn FnOnce()>)` | `glib::idle_add_local_once` | a lock that waited: tried once the main loop is idle, never in the middle of what just finished (a bank operation's caller stores its results first); a zero-delay timer would run before other pending work. The bank helper's log lines, handled only when nothing more urgent waits (they ran at idle priority) |
| `keep_alive() -> KeepAlive` | `gio::Application::hold` | the process can't end while a save runs or is due, settings are written, or a bank helper runs |
| `inhibit_session_end(reason) -> Option<SessionEndInhibitor>`, `release_session_end(SessionEndInhibitor)` | `GtkApplication::inhibit(LOGOUT)`, `uninhibit` | an order on its way to the bank, a save at the end of the desktop session |

`TimerId` and `SessionEndInhibitor` are ids (`u64`) the host chooses;
`KeepAlive` is a guard that releases when dropped. `now()` is not in the
plan's list: it is the one clock of `App`, so tests can fake it (the state
machines already take the time as a parameter). The local date stays
`dates::today()`.

**Observers** (`AppObserver`, every method with an owned argument and an
empty default): `session_started(Unlocked)` (the first thing observers hear
of a session; `Unlocked` says what it found left from the last run, which
the shell tells once), `database_changed(Changed)`,
`analysis_published(Touched)`, `save_finished(SaveFinished)` (whether it
succeeded, why the newest save failed, whether no save runs or is due any
more), `settings_changed(Settings)`, `lock_refused()` (an automatic lock was
refused while changes are unsaved), `locked(LockTrigger)` and
`notice(Notice)` (a message for the user; `Notice::message()` gives its
`UserMessage`, and the kind tells the shell where to show it).
`add_observer(&Rc<dyn AppObserver>) -> ObserverToken` keeps only a weak
reference; `remove_observer(token)` removes it. Observers are called on the
UI thread with no borrow of `App` held, so they may call back into it and
read the database; one removed while a notification runs is not called any
more. Changing the database from `database_changed` or `locked` is not
supported: undo records its point after the observers heard of the change,
and a nested change would reach later observers before the one they are
hearing of. While observers hear `locked`, `mutate` and the others refuse
(`None`, as when locked): the change could not be saved any more. A foreign observer (FFI) is kept alive by the FFI crate,
not by `App`, and holds the app weakly: a strong back reference would be a
cycle no garbage collector sees.

The order of one change is fixed: the database changes → the saver is told
→ undo is told → the analysis is asked for (if reports show the change) →
observers are told. `locked` is told as the session ends but before its data
is dropped: undo, the inactivity check, the save timers and the analysis
end first, then the shell closes dialogs and clears its views, then key and
database go.

**Commands and the migration API.** The API a shell calls is named commands
with owned arguments: `unlock(Zeroizing<String>, still_wanted)`, `create(…)`,
`change_password(current, new)`, `update_settings(Settings)`,
`set_flicker_settings`, `request_lock(LockTrigger)`, `note_activity()`,
`session_ending()`, `hurry_save()`, `retry_save()`, `flush()`, `undo(token)`,
`forget_undo(token)`, `refresh_analysis_if_outdated(today)`, `shutdown()`,
and reads (`settings()`, `database() -> Option<Arc<Database>>`,
`analysis()`, `save_busy()`, `has_unsaved_changes()`, `save_failure()`).
For Rust callers there are also borrowed forms (`session() ->
Ref<Option<Session>>`, `with_database(read)`, and `dirs() -> &AppDirs`;
`AppDirs` is `Clone` and its paths are `Path`s to copy) and the
closures over `&mut Database` the GNOME app's modules still use:
`mutate(change, f) -> Option<R>`, `try_mutate(change, f) ->
Option<Result<T, E>>` and `mutate_with_undo(change, f) -> Option<Result<(T,
UndoToken), E>>` (`None`: locked). They are not part of what an FFI crate
exports; a test in the GNOME app (`change_ratchet.rs`) keeps the number of
their call sites from growing, and it goes down as modules move to named
commands.

A `try_mutate` or `mutate_with_undo` whose closure returns `Err` changes
nothing, also if it changed the database before failing: both go through
one private function (`change_database`), which keeps the version from
before (an `Arc` clone, so the change copies the database's shared parts
first) and puts it back. The refused change is not announced, saved or
recorded for undo.

**Undo**: an undoable change returns an `UndoToken`; the shell shows its own
toast and calls `undo(token) -> UndoOutcome` or `forget_undo(token)`
(`undo::UndoState`, unchanged).

**Holds.** `hold_unlocked() -> UnlockHold` keeps the database from locking
during bank activity: the GNOME app's bank service holds one while an
operation runs, a synchronization, payment or statement fetch for its
whole series. A lock asked for meanwhile happens once the last hold is
dropped. `hold_session_for_order() -> OrderHold` makes the end of the
desktop session wait for an order (see §7). Both are guards with a weak
reference to the app.

**Asynchronous flows** are methods that return a `'static` future (it holds
its own handle to the app, so an FFI crate can run it on the UI thread and
deliver the result to a completion callback): `unlock` and `create` (key
derivation on a worker, then the session starts: the saver, analysis and
inactivity check begin, payments interrupted last time are marked unknown
and unused logins removed, observers hear `session_started`, old
attachment files are collected) return `Some(Unlocked {
interrupted_payments })`. Their `still_wanted` is asked once the key is
derived: what asked may be gone (the GNOME app: the window was closed
meanwhile). If it says no, the database is closed again untouched and the
result is `None`: nothing unlocks, and the next unlock finds what the last
run left, as before. The GNOME app shows the session in every window and
the interrupted payments' alert once, in the active window; before, the
window that unlocked showed it, which is the active one unless the user
switched windows during the second the key derivation takes.
`change_password` waits for the new key, then saves with it and says
whether that reached the disk. Passwords enter only as `Zeroizing<String>`
and are moved into the worker, never copied.

**Bank operations** run in `bank_service::BankService`, which the shell
makes once (`BankService::new(&app, shell)`) next to the `App`; it holds the
`App` and the shell's `BankShell`, and the shell keeps it in an `Rc` (it
isn't owned by `App`, which needs nothing of it: bank activity keeps the
database unlocked through the `UnlockHold` each operation holds while it
runs). Its flows (`run`, `run_recording`, `fetch`, `setup`,
`setup_with_pin`, `capabilities`, `lookup_bank`) are `async` methods on
`Rc<BankService>` with owned requests; a wrapper clones the `Rc` to get a
`'static` future. Where they need the user they ask the shell through
`BankShell` and await the reply (§9 "Components"): PINs and TANs come back
only as `kontofux_banking::Secret`. `run_recording` and `fetch` take the
caller's `OutcomeRecorder` and `DocumentStore` (and `fetch` the names of its
steps, `StepNames`) borrowed for the call
(Rust callers; an FFI crate would hand in its own). Only `run_recording`
sends an order: the others refuse one before any helper starts
(`BankFailure::UnrecordedOrder`). A shell runs these futures to their end
(GTK's `spawn_future_local` does). One dropped before (a cancelled task of
another language's runtime) stops its operation at once: the helper is
killed, its questions and progress close, the service is free again and the
database may lock. Nothing more of it is stored then: an order stays as it
was stored before it was sent (`Sending`, its outcome unknown, which the
next unlock records as such), as its recorder belongs to the dropped caller
and the database isn't changed from a destructor. Helpers are started only
by `kontofux-platform` (`PlatformLauncher`); the launcher trait that lets the
driver's tests run them in-process is there only with the crate's
`test-support` feature.

**Errors and messages.** `UserMessage { heading, body }` is what a person
reads, translated through `i18n`. Errors are typed enums with a
`message()`: `unlock_page::UnlockError` (wrong or empty password, newer
version, damaged — with the file's path, where the shell offers the backup
—, unreadable, already open, failed), `unlock_page::CreateError`,
`password_dialog::ChangePasswordError` (its `Locked` has no message: locking
closed the dialog), `saver::SaveFailure`, and `Notice`. Log records stay
English and are written where the error is decided, inside `App`.

**Directories.** `paths::AppDirs` is built by the shell from what its
system says: the user's data directory (GTK: `glib::user_data_dir()`, which
follows `$XDG_DATA_HOME` and the Flatpak), the private runtime directory
(`$XDG_RUNTIME_DIR`, only if absolute) and the bank helper's path (from the
build). `kontofux-app` appends the names: `kontofux` or, in dev mode,
`kontofux_dev` (decided when the `AppDirs` is built, so `dev_mode::init`
runs first), then `database.kfxdb`, `settings.xml`, `attachments/` beside
the database, `documents/` in the runtime directory. Tests of every crate
that uses `kontofux-app` are in dev mode (feature `test-support`), so no
test can reach a real data directory; `kontofux-app` and the GNOME app
check this. `application::StartSettings::load` reads the settings before
the app exists (the language must be known before translations are set up).

**What stays in the GNOME app**: `KontofuxApplication` is a GObject that
holds the `App`, implements `Host` (`GtkHost`) and one observer that
forwards to its windows (and the palette, and the documents' removal at
lock), and keeps the GTK actions, About, Preferences, windows, the input
event controller that counts activity, the screen-lock notification and
the logind watch for suspend (each calls `request_lock`). The copies of
opened documents are written and removed by `kontofux_platform::documents`.
Bank operations run in `kontofux_app::bank_service::BankService`, which
the GNOME app makes once next to the `App` with its `BankShell`
(`GtkBankShell`: the question, progress and notice dialogs; see §9
"Components").

## 2. Data model (schema 6)

The whole database is one in-memory value, `kontofux_core::Database`, loaded
at unlock and saved as a whole. Types live in `crates/kontofux-core/src/model.rs`
(plus `Database` in `database.rs`, categories, rules and report settings in
`reports/model.rs`, securities accounts in `depot/model.rs`, the address
book in `contacts.rs` and the orders the banks hold in `held_orders.rs`).

| Collection | Type | Notes |
|------------|------|-------|
| `account_groups` | `AccountGroup { id, name, accounts: Vec<Account>, show_total }` | User-defined grouping: every account is in exactly one group, and the order of both lists is the order the user sees (`Database::place_account`, `place_group`). A group stays when its last account leaves it, until the user deletes it (`remove_empty_group`). `show_total`: the account list shows the total of its accounts. |
| — | `Account` | `account_type` (`Checking`, `Savings`, `CreditCard`, `Cash`, `Loan`, `Investment`: an account with only a balance, `Depot`: a securities account, see "Securities accounts" below), `balance: Money` (its currency *is* the account currency), `available_balance: Option<Money>` (same currency), IBAN/BIC/local account number and bank code, `balance_date`, `reference: ReferenceChoice` (`Unset`, `Cleared` by the user, or `Account(id)`: the account its money moves to and from by default: a depot's clearing account, a savings account's account to transfer to; any other account that isn't a depot, set only through `Database::set_reference_account`, `Unset` again when that account is deleted; only an `Unset` one is ever preset), `extras`: what the bank says with the balance (below). `same_as`: the account this one is a separate copy of (the same account at the bank, kept twice because the user chose so when a second source found it): set only through `Database::set_same_as`, read through `Database::original_of`, which ignores one that isn't valid; copies never chain (an original is no copy, a copy has no copies), opening a file clears links that chain or circle, and deleting either account clears it. `card_payment`: how a credit card's bill is paid (`CardPayment { statement_day, debit_day, repayment: InFull \| Fixed \| Share }`, none unless the user says so; days 1 to 31, a shorter month's last day): set only through `Database::set_card_payment`, read through `Account::card_payment`, and gone when the account is no credit card any more; a day no month has counts as not set (`CardPayment::days`). |
| `transactions` | `Transaction` | `amount: Money` (signed), dates, `status: BookingStatus` (`Booked`, or provisional: `Pending`, `Future`), SEPA/bank fields, user fields (category, transfer mark `TransferMark::{Transfer \| NotTransfer}`, comment, checkmark), `extras` (below), `provenance`. In memory a `Transactions` (`transactions.rs`): each transaction behind its own `Arc`, so copies of the database share them (see §7); stored exactly like a `Vec<Transaction>`. |
| `categories` | `Category { id, parent_id, builtin, name, role, color }` | At most two levels. Default categories carry a `BuiltinCategory` key and `name: None` (the UI shows the translated label until the user renames them). `role` (Spending, Income, Saving, Excluded) is set on top-level categories; children copy it. Types in `reports/model.rs`. |
| `category_rules` | `CategoryRule { id, category_id, conditions, enabled }` | The user's categorisation rules: 1–8 `RuleCondition`s (IBAN, creditor id, mandate, transaction code, counterparty is/contains, purpose/text contains, direction, amount range, account), at least one identifying. |
| `budgets` | `Budget { id, category_id, limits, rollover }` | One per spending category: the amount per report period over time (`BudgetLimit { from, amount }`, sorted, a period's limit is the last starting by its end) and whether what is left carries over. |
| `report_settings` | `ReportSettings` | Period mode of all accounts (salary, calendar month, fixed day) and those of groups and accounts with their own (`ScopePeriod { owner: PeriodOwner::{Group \| Account}, mode }`), salary choice, switched-off built-in rules, decisions about recurring payments (`RecurringOverride { key: SeriesKey { payee, direction, amount }, decision: NotRecurring \| Ended { last } }`), payments marked as recurring (`ManualRecurring { key, cadence, next, transaction, earlier }`; `earlier`: up to 20 keys it had before its payee, mandate or amount changed, each with the last day a payment by it belongs to it), payments the user said don't continue one (`RejectedContinuation { key, transaction }`, at most 1,000, the oldest go; forgotten with the transaction), the user's accounts outside Kontofux (`OtherAccount { id, name, iban, kind: Savings \| Everyday }`, at most 100, unique IBANs no account in Kontofux has) and payees rejected as own accounts (`rejected_transfers: Vec<PayeeKey>`, IBAN or name keys, at most 1,000). |
| `bank_connections` | `BankConnection` | One online-banking login: `kind: ConnectionKind` (`FinTsPinTan`, or `Plugin(PluginLogin { plugin, signer, settings })`: a login through the plugin `plugin` signed by `signer`, with at most 16 non-secret settings, no control characters or invisible formatting; never served by the bank helper: its requests go through the plugin gate and fail before anything starts unless every check passes (§9 "Plugins"; a build without a plugin host: `BankFailure::NoPluginHost`), "sync all" leaves it out, and an answer's login must be of the request's protocol, for a plugin exactly the request's login), `backend: BackendId`, `backend_ref`, `last_sync`, `pin: PinStorage` (`Off` by default, `Pending`, or `Stored(LoginSecret)` — the login PIN, only if the user turned on "Remember PIN"; see §9 "Remembered PINs"). `services: Option<MoreServices>`: what the bank offers the login rather than an account (`None` until it said so: not offered). Never holds a TAN. |
| `account_links` | `AccountLink` | Kontofux account ↔ account behind a connection: `backend_ref` plus IBAN / account number / sub-account as fallback; sync progress (`last_sync`, `synced_through`, for a depot's movements `depot_synced_through`); what the bank offers the account (`AccountServices`, including statements of holdings and depot movements; `more: MoreServices` holds further services as bits numbered by `BankService`, for accounts and logins alike: a service the bank didn't report is not offered, and bits this version doesn't know are kept); `extras`: the limits of these services as the bank gives them; `backfill_due`: its transactions were stored by a version that kept less of what the bank says (set by the migration to version 3), so the next sync reads the first sync's range again, until one is complete (§9); `statement_fetch`: when its statements are fetched automatically and the last attempt (`statement_schedule.rs`: `StatementFetch::is_due`, `next_due`, pure and by calendar day), kept when the connection's accounts are linked again. `source_start`: the day the connection took over the account from another source, if it did (`None` for an account's first link), kept when the accounts are linked again. |
| `payment_orders` | `PaymentOrder` | Outgoing transfers, standing orders (new or changed) and other orders (below) with an explicit state machine (`Draft ⇄ Validated → Sending → Accepted/Rejected/NotSent/Unknown/Cancelled`, `Unknown → Accepted/Cancelled`, a booking proving `Rejected/NotSent/Cancelled → Accepted`) and its history (whose last entry is the state; fields private, made only by validation), the unique end-to-end reference, the backend's reserved job reference (`backend_ref`), the Verification-of-Payee result, whether the user sent despite the payee warning, and the booking it was matched with. See §9 "Payments" and "Kinds of orders" below. |
| `held_orders` | `HeldOrders` | The standing orders and scheduled transfers an account's bank holds, as it last listed them, and the last attempt to read them: see "Orders the bank holds" below. |
| `attachments` | `Attachment` | Metadata of encrypted documents (e-statements: `StatementInfo` with year/number/period, `acknowledged`, `viewed`); size + BLAKE2s-256 `content_hash`; content in a separate encrypted blob (`BlobId`, see §5 "Attachment blobs"). |
| `backend_states` | `Vec<BackendState>` | Persistent data of the banking backend, one per login (`(backend, login)`, `Database::set_backend_state`), kept only inside the encrypted database. `Debug` never prints the content. |
| `dismissed_bookings` | `DismissedBooking` | Bank or file bookings the user deleted (origin account, date, amount, status, `bank_ref`, fingerprint), so an overlapping sync or re-import doesn't bring them back; at most 1000 per account (newest booking dates), removed with the account. See §9 "Sync and duplicate detection". |
| `securities` | `Security { id, isin, wkn, name, currency, quantity_kind, kind, kind_source, bank_type_code, extras }` | Shared by every depot; unique by ISIN, by WKN and (without either) by normalised name; at most 10,000. `kind: SecurityKind` (`Unknown`, `Stock`, `Etf`, `Fund`, `Bond`, `Certificate`, `Warrant`, `Etc`, `Other`; only ever appended) groups it in reports; `kind_source` (`Guessed`, `Bank`, `User`) says who decided it: a choice of the user's is never replaced, a guess (`depot::guess_kind`: only the words "ETF", "ETC" and "ETN" in the name count) follows the name. `bank_type_code` keeps the bank's own code for the type ("Wertpapierart", capped at 35 characters), not mapped to a kind; `extras` its terms as the bank gives them (maturity, interest rate, issuer's country, the terms of a contract). |
| `depot_settings` | `DepotSettings { account_id, dividends, rejected_payments }` | At most one per depot (none: the defaults): dividend payments attributed to a security by automatic matching, each payment to at most one (at most 10,000), and transactions the user said pay for nothing in it (at most 10,000). The clearing account is the depot's reference account (`Account::reference_account_id`). |
| `depot_snapshots` | `DepotSnapshot { account_id, as_of, source: Bank \| Manual, total, incomplete, positions, extras }` | A depot's holdings on one day (`SnapshotPosition`: quantity, price, value, the bank's average purchase price and purchase date, `extras`); one per day, thinned (below). |
| `security_entries` | `SecurityEntry` | A depot's movements: `Buy`/`Sell` (`Trade`: quantity, price, settlement, fees, taxes), `TransferIn`/`TransferOut`, `Split`; from the user or the bank (`EntrySource::Bank { key, occurrence }`), `Counted`, `Excluded` or `Reversed`; the paying cash transaction (`PaymentLink`: `Open`, `Matched`, `Chosen` or `Removed`, see "Cash payments" below). |
| `statement_records` | `StatementRecord { account_id, day, extras }` | What the banks' statements say beyond their transactions (below): balances, number, notes, credit lines, totals, period, interest conditions, entries that are no transactions. One per account, day and statement number, at most 20,000 per account (the oldest go); removed with the account. §9 "Sync and duplicate detection". |
| `contacts` | `Contact { id, name, iban, bic, purpose, note }` | The address book: people and companies the user pays, one SEPA payee each (the exact holder name as sent, 1–70 characters of the German SEPA set; a SEPA IBAN; optional BIC; an optional default purpose for new transfers, a valid SEPA purpose; an optional private note, never sent, at most 100 characters without control characters). At most 1,000; no two with the same IBAN; a new or changed IBAN is none of the user's own accounts' that the picker offers (`recipients::own_recipient_ibans`; one that becomes theirs later is kept). Changed only through `contacts.rs` (`add_contact`, `update_contact`, `remove_contact`; refusals as `ContactError`, per field); ids never reused. Third parties' personal data: `Debug` of `Contact` and `ContactInput` shows none of it, errors no more than a refused character. |
| `import_batches` | `ImportBatch { id, imported_at, file_name, format, profile, accounts, counts }` | One record per import of a file (`import/records.rs`): the file's name for display only (at most 255 bytes, control characters and invisible formatting replaced), its `ImportFormat`, the import profile it used (`ProfileUsed::{BuiltIn { id, version } \| Saved(id)}`, `None` for structured files), the accounts it went into and `ImportCounts { added, known, skipped, unreadable }`. Its new transactions name it (`TransactionProvenance::import_batch`). At most 1,000 (`record_import_batch` drops the oldest; their transactions stay); an account's deletion removes it from the records, and a record left without accounts. |
| `import_profiles` | `SavedImportProfile { id, profile: ImportProfile, last_account }` | The user's saved ways to read table files (`kontofux_model::import_profile`): header names and preamble labels that recognise the format, encoding, delimiter, date and number format, sign rule, one `ColumnRole` per column, status texts and preamble fields. Structure only, never a value of a file. `last_account` is preselected for the next file and cleared when that account is deleted. |
| `plugins` | `PluginRegistry { allowed, approvals, trusted_keys }` | The plugins the user allowed (`plugins.rs`): "Allow Plugins" (off in a new or converted database), at most one `PluginApproval { plugin, signer, enabled, bundle_hash, permissions, highest_version }` per plugin id (`bundle_hash`: the SHA-256 of the approved manifest, which names its code's; `permissions`: kind, hosts, sign-in hosts, logins' start and success, links, account types and the secret its connections keep, `credentials`; §9 "Plugins") (`record_plugin_approval` refuses another signer, `ApprovalError::OtherSigner`, and never lowers `highest_version`; `approval` counts none where a damaged file holds two), and the developers' keys the user trusts (`TrustedKey { signer, name }`). `forget_plugin` removes an approval with its connections' backend states and remembered secrets; connections, accounts and transactions stay. Turning plugins off removes nothing. |

### What banks say beyond the fields

A bank says far more about a booking, an account or a security than most of
them have: an original amount, fees, the payments of a batch, the credit
line, accrued interest. Such data are no fields but a `BankExtras`
(`kontofux-model`'s `extras`): a sorted list of (key, value) pairs, empty for
most objects. `Transaction`, `Account`, `BankConnection`, `StatementRecord`,
`StatementInfo`, `PaymentOrder`, `Security`, `DepotSnapshot`,
`SnapshotPosition`, `SecurityEntry`, `AccountLink`, the orders a bank holds
and the parts of the newer kinds of payment orders have one.

- The **keys** are constants (`extras::keys`) that carry the type of their
  value, so a wrong one doesn't compile. Each has a number, a shape and a
  meaning; the table, with where a key may occur, is in `keys.rs`.
- The **shapes** are a flag, a whole number (or code), a text, a day, a day
  with an optional time and UTC offset (`Moment`), an exact decimal, a
  currency, an exact amount (`ExactAmount`: also what `Money` can't hold, like
  a tenth of a cent), and a list of records of such values. A record holds no
  list: decoding never recurses, and data with more levels are two lists, the
  inner one naming the outer record it belongs to (an invoice its block of
  remittance information, by number). The lists of the payments of a batch, of
  a statement's entries and of the positions and movements a depot doesn't
  count are all in one list, `NESTED`, each record naming
  the list it would be in and the record it belongs to (`BankExtras::nested`).
- Values are the bank's, unchanged: only text too long for its key is cut.
  They are shown, as plain text; nothing recognises, categorises or computes
  with them. The `LEARNED_…` and `ORDER_PAYEE_…` keys are the app's own
  additions and never come from a bank, nor does its note
  `ALSO_REPORTED_AS`, which isn't shown (§9, "One source per account").
- `BankExtras` sits behind an `Arc`: copying an object copies none of it.
  `Debug` prints keys and shapes, never a value.
- Costs, measured with 149,400 generated transactions (release build): one
  byte each in the file and 16 bytes in memory where there is nothing; with an
  ISO transaction code each, as camt bookings have, the file grows by 2.7 MB
  (51.8 instead of 49.1 MB) and memory by 10.5 MB (143.7 instead of
  133.3 MB), encoding takes 39 instead of 37 ms, decoding 72 instead of 61 ms,
  copying the database 0.4 ms either way. 300 statements of a depot with 50
  positions each, as many as ten years of daily syncs leave, take 1.7 instead
  of 0.6 MB in the file and 9.6 instead of 2.3 MB of memory with what a bank
  usually says about a position (where the price is from, how the units are
  kept, the interest of bonds); copied in 0.2 ms, encoded and decoded in 5 ms
  each.

Every `Date` (`date.rs`) is a real day between 1900-01-01 and 9999-12-31:
its fields are private, `Date::new` checks them, and decoding (database,
IPC) checks again (`#[serde(try_from)]`, same encoding as a plain
`{year, month, day}`). Statement files, bank data (in the helper) and
typed dates (kontofux-app's `dates::parse`) all go through it. Its `Display`
and `parse_iso` are `YYYY-MM-DD`, for machines only; how people see and type
dates is "Dates" in §8.

`payment_orders` stays empty until milestone 7.

### Orders the bank holds

`held_orders` (`held_orders.rs`) keeps at most one list per account and kind
(standing orders, scheduled transfers), sorted by both, of at most 1,000
orders; what is cut or was unreadable is counted. That the bank holds no
orders and that Kontofux doesn't know are different things, so the fields are
private and a list is read only as a `HeldList`: `NeverRead`, or `Read` with
the orders, when, whether they are all, and whether an order sent since (or a
restore) made the list outdated. `HeldList::is_known_empty` is true only for a
complete, current list without orders. A failed attempt is recorded beside the
last list and doesn't change it. A kept order has no backend reference: an
order is found again in a fresh list before anything is done with it.

A list that was read replaces the last one (`store_held_orders`), also where
orders that came were left out (unreadable, or beyond the limit): they are
counted, and the list isn't complete. A list the bank cut short is different:
orders are missing that nobody can name, so it never takes the place of a
complete one with orders (nor does one of which no order could be read): that
stays, marked outdated, and the attempt counts as failed. Whoever stores a list or an attempt names the connection it was read
through; if the account has gone to another one meanwhile, nothing is kept. An
order that may change a list (a new, changed, suspended or deleted standing
order; a transfer on a later date, its change or deletion) marks it outdated in
the same change that stores the order as being sent, and again once it is
accepted or in doubt (a sync may have stored a list read before); the list
itself is never changed by guess, and a refusal doesn't take the mark back.

Banks drop a transfer on a later date from the list on its day or the evening
before, before its booking arrives. One whose day is at most the day after the
new list was read is therefore kept although that list lacks it
(`reports::awaited_transfers`), until an entry is it, it was changed or deleted
with Kontofux, or 15 days have passed. Nothing marks it: its execution date
tells it. One of a later day is gone.

When an account's lists are fetched is the user's choice, one for both
(`HeldFetching`): with each sync what the bank gives without a TAN
(`WithoutTan`, also if nobody chose), with each sync, also if the bank wants a
TAN (`Always`; one per list, for some banks one per page), or only by hand
(`ByHand`). It is kept in `AccountLink.extras`
(`HELD_ORDERS_FETCHING`), a key only the app writes: no helper message may hold
it, a login's report changes only the link's services, and the key goes with the
link. An unknown number counts as no choice, which asks nobody for a TAN.

Not every bank announces that it wants a TAN for a list. What one wanted is kept
with the link, too (`HELD_ORDERS_WANT_TAN`, `held_orders_need_tan`): set when a
list wasn't read for want of a TAN, or its own TAN was skipped or refused, and
cleared when a sync read the list where nobody could be asked for one. A list
read where a TAN may have been asked for changes nothing. Plugin connections have
neither lists nor a choice.

A sync asks for a list (`asks_for_held_orders`), but not again on a day reading
it failed (so a helper that dies over it can't cost the next sync its data),
for a week not after it failed on three days, and not again on the day the user
skipped its TAN (`Declined`, no failure). After a skipped TAN a plain refusal of
the next list counts as skipped, too: the bank may refuse it only because the
skipped challenge is still open. A list that ended what the sync still asks for
(`SyncHeldOrders::Ended`: the dialog is gone, or a TAN or an approval was refused)
always counts as failed, and with it those not tried after it, so that they pause
together and the statements have their turn. One that needs a TAN nobody is to be
asked for is asked for each time: that never causes one.

A list belongs to the link between an account and its bank and goes with it,
whichever way it ends (`Database::end_links`: the account or the connection is
removed, the bank account is skipped or linked to another account, the account
switches to another source); linking the same accounts again keeps it. A
restore marks every list outdated (`settle_after_restore`). The payees are
third parties: `Debug` of these types prints counts, dates and states only.

### Kinds of orders

`PaymentOrderKind` decides what is sent, whether an order pays someone
(`pays`) and which bookings it matches. Whatever depends on it names every
kind, without a catch-all arm: a new kind must not be taken for a transfer.
`CollectiveTransfer` and the exemption orders among `Other` can be stored but are
not entered or sent yet (`BeginError::Unsupported`); Payment Orders shows them with
a title:

- `InternalTransfer`: a transfer to an account the bank lists as the user's.
- `CollectiveTransfer`: one order with several payments, each with its own
  payee check and booking; the order's amount is the total and its payee is
  empty.
- `DirectDebitReturn`: gives a direct debit back. Its payee and end-to-end
  reference are the debit's, so it pays nobody and its reference is never
  taken for the order's own. See "Payments", "Returning a direct debit".
- `Other`: an order that moves no money, by number (`OtherOrderKind`), so that
  a later version adds one without a new format. **An order that pays never
  becomes one of these**: a version that doesn't know its number would take it
  for one that doesn't pay. Such an order is given to a login: it has a
  connection, and account 0 (none) unless the bank asks for one. It stays, as
  the record of what was ordered, when its account or connection is removed.
  The orders on trusted payees and on exemption orders are sent; see
  "Payments", "Trusted payees" and "Exemption orders".

### Securities accounts

A securities account ("Depot", `AccountType::Depot`) holds securities, not
money. It has no transactions: its movements live in `security_entries` and
its value in `depot_snapshots`, so reports, budgets, salary periods,
recurring payments and the forecast (which work only on transactions) never
see its price changes. Money paid into it from a cash account counts as
saved (`Analysis::is_savings`), like a savings account. `crate::depot` has
the only mutators; they validate everything and keep these invariants:

- **Exact values.** Quantities and prices are `Decimal`s (an `i64` mantissa
  with 0–18 decimal places, checked arithmetic, numeric equality;
  `kontofux-model`'s `securities.rs`), in a `Quantity` of units or a nominal
  amount and a `SecurityPrice` per unit or in percent of the nominal amount.
  A value is rounded half away from zero to the minor unit; nothing is ever
  converted between currencies. ISINs (check digit verified) and WKNs are
  validated newtypes.
- **Valuation and balance.** A depot's valuation is its newest snapshot with
  a total; whenever that total is in the account's currency, the account's
  balance and balance date are the valuation's. `total_balances` counts a
  depot with its valuation (else its balance); `balance_history` adds each
  depot's snapshot totals per period (the newest on or before the period's
  end, carried forward) and leaves it out before its first one (see "Past
  balances").
- **Manual depots.** A manual snapshot holds the prices the user entered;
  its quantities are what the depot's counted entries (by trade date) add up
  to on its day, re-derived whenever the entries change; a held security
  without a new price keeps the newest earlier one, with its date. The total
  is known if every held position's value is.
- **Entries.** Amounts are in the depot's currency (settlement, fees and
  cost not negative; taxes may be refunds), quantities above zero and of the
  security's kind, splits of units with two different ratios; a change after
  which the holdings can't be computed (out of range, a split that isn't
  exact) is refused. A sale beyond the holdings is kept (a negative
  quantity, shown as a mismatch). Of a bank entry only what the bank left
  open changes (price, fees, taxes, payment, note, an unreported settlement
  or cost); it can't be deleted, only excluded.
- **Retention.** One snapshot per day (a newer one replaces it); counted
  back from the newest: every day of 92 days, then the newest per ISO week
  for two years, then per calendar month; at most 1,000 per depot (ten years
  of daily syncs keep about 280). A bank's first statement always stays: it
  tells which purchases are missing (below). Prices entered for a day retention would
  drop right away are refused (`DepotError::SnapshotNotKept`). A manual
  snapshot keeps a price it carried even when the snapshot the price came
  from is thinned away.
- **Deletion.** Deleting a depot removes its entries, snapshots, settings
  and the securities only it used; deleting a transaction or account drops
  the links to it. A depot without entries may become another type; its
  snapshots and settings go with the change (the account dialog asks first,
  naming how many snapshots). One with entries keeps its type.
- **Figures** (`depot/calc.rs`, pure). Per security: FIFO lots in the order
  the entries took effect (trade date, settlement date, id); the part of a
  lot used costs `cost × used / quantity`, rounded half away from zero, and
  the lot keeps the rest, so no cent is lost (`i128`, checked). Buy fees are
  part of the settlement and so of the cost; a sale's proceeds before taxes
  are its settlement plus the taxes withheld; splits multiply the open lots.
  Units taken beyond the holdings are owed and covered by the next
  purchases. Realised gains (in total and per calendar year), remaining cost,
  average price (4 places), unrealised gain and its percentage; anything
  that depends on an unknown cost is unknown, never partial. The cost basis
  comes from the entries where they explain the bank's quantity (or there is
  no bank) and every open lot's cost is known, else from the bank's average
  purchase price, else it is unknown. Entries count in a bank statement from
  their settlement date (else T+2 business days); a statement matches if
  either the settled or the traded quantity equals the bank's. Fewer units
  than the bank's suggest a split if the ratio is simple (old at most 4, new
  at most 1,000), dated the first statement in which the bank's quantity
  changed without an entry. `Database::depot_position` combines this with
  the snapshot that tells about the security (`position_statement`): the
  newest that lists it or is complete, since an incomplete statement that
  leaves a position out says nothing about it. The cost compared with a
  statement's value is that of the entries the statement counts (settled or
  traded by its day, as the quantity matched), so a purchase or sale after
  its day doesn't show as a gain or loss.
- **What is known of the gains realised** (`depot/confirmed.rs`). A bank
  sends the movements of about three months, so the lots of an older position
  lack its first purchases and would give a sale the cost of later ones. A
  sale keeps its cost and gain (`Disposal`) only if all of this holds:
  - The first bank statement that counts it agrees with the entries (they add
    up to its quantity), or a later one does and those before it only lack
    trades of their last seven days (a statement may show a trade late). While
    none counts it yet, the newest one agrees. Without a statement of the
    bank the entries count unless all of them are the bank's.
  - The last statement before the sale shows no more units than the entries.
  - No purchase, transfer in or split of the user's stands for units from
    before its day: the last statement before that day shows no more units
    than the entries (or nothing else came in since one that didn't), or
    without one, the user's entries begin the history, or a split replaces a
    corporate action of the bank's that the user left out, at most seven days
    away. An old stock entered as of today would be sold last instead of
    first. Nor does a sale of the user's stand for units that were gone before
    its day. Here a late trade is no excuse: units missing for long may equal
    it by chance.
  - No corporate action sent as a movement (`MOVEMENT_KIND` 2) moved units
    while others were held: a split sent as a delivery changes what each unit
    cost. Leaving the entry out and adding the split gives the gain. Units
    delivered that way leave the cost of the rest unknown too.

  `Database::missing_entry_date` proposes the day accordingly: before the
  oldest entry if the entries never agreed with the bank, else after the last
  statement they agreed with; the purchase day the bank reports counts only
  within that. `Database::position_realised` gives the total and a year's:
  `NoSales` for a year only if the entries explain the change since the last
  statement before the year (in the year of the first statement: if they
  agree with the newest and are not all the bank's) and the quantity never
  fell without one; `Unknown` also where a sale is missing (the entries hold
  more than the bank, or the quantity fell without an entry after they last
  agreed). `Database::securities_gone` counts what the year's statements
  listed and no entry or newer statement tells about;
  `Database::depot_known_since` is the day of the first statement in the year
  an account was set up: sales from before it may be missing, so the header
  says so and never "0,00". The bank's average price gives the cost of what
  is held; that of a sale only as an entry the user makes from it ("Use
  Bank's Average Price", an estimate). The sums in the header add what is
  known and say how many positions they lack.
  `PositionFigures::needs_attention` decides about the warning sign: entries
  that are all the bank's and explain less than it holds are how it should
  be, unless they agreed before and a simple split would explain the rest.
- **Bank data** (`depot/merge.rs`; see §9 "Sync and duplicate detection").
  `apply_sync_batch` turns a statement of holdings into a bank snapshot (the
  bank's total, else the sum of the position values if all are known and
  the statement complete; a position's value is the bank's in the depot's
  currency, else quantity × price; positions listed twice are added up) and
  movements into entries. Securities are found by ISIN, WKN or a unique
  name, else added (through an index built once per merge: merging runs on
  the main thread and never scans every stored security or entry per item
  of the bank's). So that the next sync finds them again,
  `Database::update_security` keeps the ISIN and WKN a security that a bank
  snapshot or bank entry refers to has, and without either its normalised
  name (`IdentityLocks`); an identifier it lacks may be added. A cash
  balance or transactions never change a depot; an
  account without transactions for which the bank reports at least one
  position or movement becomes a depot (an empty statement converts
  nothing), one with transactions doesn't.
- **Cash payments** (`depot/cash.rs`). `SecurityEntry::payment` links the
  transaction that paid for an entry or received its proceeds
  (`PaymentLink`: `Open`, `Matched` by automatic matching, `Chosen` or
  `Removed` by the user); a transaction pays for at most one entry. A
  transaction linked to a purchase, sale or transfer of a depot is a
  transfer to or from that depot (`TransferFound::DepotEntry`, see
  "Transfers between own accounts"), so it is saved money, never spending
  or income. `Database::match_depot_payments` recomputes every `Matched`
  link and the dividend attributions (`DepotSettings::dividends`) from
  scratch, so the result depends only on the data; the mutators of entries,
  transactions, transfer marks and reference accounts, `apply_sync_batch`
  and statement imports run it. Candidates are booked transactions on the
  depot's reference account (without one: on the other accounts of its
  bank connections), never one marked "Not a Transfer", linked by the user
  or rejected for the depot (`DepotSettings::rejected_payments`). A counted
  purchase or sale with a settlement links to a candidate of exactly ±the
  settlement at most `PAYMENT_WINDOW_DAYS` (5) days from its settlement
  date (else trade date) if the purpose names the depot number, the ISIN
  or the WKN and the two are each other's only such match; else, on the
  reference account, if the transaction looks like a securities trade (the
  depot's bank is its counterparty, by BIC or by the bank code of a German
  IBAN, or its purpose speaks of a securities trade) and they are each
  other's only such candidate. Amount and date alone are only a
  suggestion: linking would take a payment out of spending.
  Candidates are bucketed by currency and amount and searched by date, as
  pair matching does. A positive booking there (whatever its transfer
  mark) whose purpose has a dividend word and names the ISIN or WKN of a
  security of exactly one depot is attributed to it (display only). What isn't linked is suggested
  (`Database::depot_payment_suggestions`, in `Analysis`): fitting
  transactions that are ambiguous or show no sign of a trade, and those of the last 90 days whose text speaks
  of a securities trade; "No" rejects one for the depot. The payment picker
  offers `Database::payment_candidates` (±10 days, the right sign, linked
  to no other entry, the reference account first). A pending entry's
  booked successor takes over its links and rejections; deleting a
  transaction drops them.

### Past balances

Only today's balance is stored. A past one is today's less what was booked
since, which is right only if every booking since is there, once. So Kontofux
shows a past balance only where it can know it, says in a few words why it
doesn't elsewhere, and estimates nothing: a wrong number is worse than none.
One rule decides it (`known_balance.rs`, `Database::balance_traces`: one
`BalanceTrace` per account with `since`, `reason` and the balance at the end
of any day), for everything that shows one: the balance history of the Overview
and the balances per day of the transactions list (`balance_history.rs`), the
change of a period (`reports/change.rs`) and the line so far of the forecast.

**Kept by hand** (no booking and no dated balance came from a bank or a
file): every change is an entry, so the balance is known from the first entry
on, and before it, too, if it started at zero. An account with nothing but a
balance is known today.

**In a sum of several accounts** (All Accounts, a group) an account kept by
hand counts with its opening balance before its first entry, too
(`BalanceTrace::in_sum`): the user's own word, and named with the amount
(`BalanceHistory::assumed`). Else some cash with a typed balance would leave
every sum without a past. Selected alone, it starts at its first entry. The
history, the balances per day and the forecast's line so far count it alike,
and the change of a period is that of its entries either way. What a bank or
files keep is never assumed.

**Kept by a bank or by files:**

1. The balance is the one the bank or a file named, of its day
   (`balance_date`). Without a day nothing is known.
2. Traced back from it are the booked bookings the bank or files brought in up
   to that day, in the account's currency, on the account they came from (also
   if the user moved them). Pending entries and bookings dated after the day
   aren't in it. Entries made by hand aren't traced: the next balance from the
   bank replaces what they changed.
3. The trace is compared with the balances the bank stated in its statements
   (`BALANCES` of the `StatementRecord`s: only opening and closing booked ones,
   kinds 1 and 2, of their own `DAY`, in the account's currency), the newest
   first. One that agrees proves everything since. The first one that
   contradicts ends the walk: the balance is known since the last one that
   agreed, else since the balance's own day. What agrees further back proves
   nothing about the days between.
4. A coincidence must not pass for a proof: with a rent of the same amount every
   month, the balance before one rent equals the one after it once another rent
   is there twice. So a balance agrees only if it can mean nothing else
   (`Verdict`): a closing balance made after its day is the one at the end of
   its day; an opening one, which banks date by the start or the end of a day,
   one made during its day, and one nobody knows when it was made (at noon, it
   can equal the end of the day by chance) count only if the trace has no
   booking on that day. MT940 doesn't say when: a closing balance read from the
   bank notes the day of the read (`AS_OF`, `sync/statements.rs`), and read
   after its day it counts. One from a file doesn't, as the file may be of any
   time, nor do those stored before that was noted. An opening balance that is the one at the
   start or the end of a day with bookings, or such a closing one that is the
   one at its end, `Fits`: it proves nothing alone, but helps to tell two
   readings apart (below).
5. Some balances that don't fit are no contradiction. One of a moment within a
   day (at its start or after some of its bookings), if another closing balance
   of that day agrees with its end. Without that last word a closing one is
   `Unclear`, as MT940 doesn't say when it was made: it counts as a
   contradiction unless an older balance agrees, as then all bookings since that
   day add up to today's balance.
   And one that a later statement overrules: banks book some payments days later with an earlier date, and the balances
   made meanwhile lack them for good. It doesn't count if a balance of the same
   or an older day, in a statement made on a later day, agrees with the trace
   and the trace has no booking on its day: then all bookings since that day add
   up to what the bank says now. A booking that is there twice or missing
   changes the later statement's balance as well, so it doesn't pass; only two
   mistakes that cancel each other out do, or a booking with another day than
   the bank's, and then only the days between the two are off.
6. Before the oldest one that agreed (or without any) nobody confirms the
   trace. It counts as known back to the first booking, or to the first day the
   first sync read (`FIRST_SYNC_DAYS` before the last one, less if the bank
   says it keeps less; not for a credit card with bookings, as many banks send
   only its last bill). That day proves nothing while booked entries since then
   are remembered as deleted, or the bank is to send these days again
   (`AccountLink::backfill_due`, also set by "Allow Deleted Transactions
   Again"). Nor does a trace that starts at exactly zero say what was before: the
   account may have been emptied then. And nothing is known beyond
   - the days two sources both have bookings of, if two bookings there may be
     one (the same amount, at most `POSSIBLE_DUPLICATE_DAYS` apart or one on
     the other's value date). A pair the user reviewed doesn't count
     (`Change::of_review` refreshes the balances with such a mark), unless one
     source is there twice as a whole, as many mark all they see as reviewed:
     of the days both have, at least 5 bookings of the source with fewer, and
     more than half of them, are in the other, too, counted one to one. (In
     three months of usual bookings a source that is there twice shares 98 to
     100 % with the other, for any part of a week or more; two that share the
     bookings between them none, or 43 % with daily habits of equal amounts.)
   - an open mark of a possible duplicate,
   - a booking in another currency, as nobody knows what it changed.

Two kinds of entries may be in the balance or not, and nothing stored tells:
bookings the bank dates after the day it was last read (on a Saturday it books
on Monday's date and names Monday's balance), and entries made by hand on or
after the balance's day (made after the last sync they changed the balance,
made before it they were replaced). Each reading is traced back and compared
with the stated balances (`choose`). Right is

- the one a balance agrees with. That the balance is the bank's of Saturday
  doesn't tell whether it has Monday's booking, only one of an earlier day does;
- else the only one that the balances of earlier days support (the newest of
  them that says anything agrees or `Fits`) while they refute all others;
- else, without such entries made by hand, the one with the bookings dated
  ahead if the bank dates its own balance (`BALANCE_AT`, not cut to the day of
  the sync) on or after the last of them. An earlier date doesn't say that they
  aren't in it: some banks date the balance today and include them. A balance
  from a file or typed in **Edit Account** takes a later such date away
  (`Account::replace_balance`): it says nothing about the new one.

If nothing tells, the past isn't known until the next balance comes. Without a bank link only a new file replaces the balance, so entries
made after its newest booking are in it.

A securities account is known from its first statement with a total on
(in today's currency), each until the next.

Known limits: without stated balances nothing shows that a booking is missing
(deleted, or a gap between two files) or was edited; the past before it is off
by the difference. The same goes for an entry made by hand on a linked account
with a day before the last sync's, until the next sync, and for a changed day
between two stated balances that agree. Correcting the balance of an account
kept by hand in Edit Account shifts its whole past by the difference, as
nothing says when it arose: an entry for the difference keeps the past.

Worked examples (each a test in `known_balance/tests.rs`; today is 27 December
2026):

| | Account | Known since | Why not before |
|---|---|---|---|
| 1 | Bookings since January 2024, the bank's balances agree | 5 January 2024, the first booking | no earlier transactions |
| 2 | The same from a file and from the bank, every booking twice (traced back it would run far below zero) | the last booking there twice, 5 December; with a stated balance of the 17th that agrees and one of 28 September that doesn't: 17 December | possible duplicates |
| | Imported again, each booking once | 5 January 2024 | no earlier transactions |
| 3 | A file up to October, the bank from September on: twice only in between | the last day both have, 5 October | possible duplicates |
| 4 | Linked, first booking on 10 October | 29 September, the first day read; with a stated opening balance of 1 August: that day | no earlier transactions |
| 5 | A loan of −150,000.00 with 90 days; a credit card with bookings since 2 December | 29 September; 2 December | no earlier transactions |
| 6 | From a file without a balance | never | no date of the balance |
| | Its balance of 31 May, newer bookings from a later file | its first booking; the days with newer bookings have no balance per day | no earlier transactions |
| 7 | By hand, 100.00 when created, first entry on 3 November | 3 November | no earlier transactions |
| | By hand from 0.00 | always | |
| | By hand, in a sum with others | counted from the start with its opening balance, and named | |
| 8 | A card payment of 10 December that came on the 14th; closing balances of 12 December (without it) and 23 December | 23 December (on the safe side) | the bank's balance |
| | The same with the opening balance of 11 December, a day without bookings, from a statement made on the 20th | the first booking | no earlier transactions |
| 9 | A real booking of 5 April deleted or edited; closing balance of 30 April, opening one of 31 March | 30 April; without those balances: the first booking (a known limit) | the bank's balance |
| 10 | A file's booking in USD on a EUR account on 5 April | 5 April | another currency |
| 11 | An entry of −70.00 made by hand today on a linked account | today; with a stated balance of 17 December: as without it | the next sync tells |
| 12 | Read on Saturday, a booking dated Monday | as without it, if a stated balance of an earlier day tells or the bank dates its balance Monday; else today | the next sync tells |
| | Rent on the 1st of each month, December's twice; a stated opening balance of 25 November disagrees, one of 1 October equals the trace after that day's rent | today | the bank's balance |
| 13 | A closing balance read at noon, more booked in the afternoon | not affected, if the bank says when it was made, the day's last word is there or an older balance agrees; else the balance's own day | the bank's balance |

A history of several accounts (`BalanceHistory`) sums those known at a point,
counts the others in `BalancePoint::missing` and names them with the reason
in `left_out` (with those that count with their opening balance in
`assumed`). An account is missing only before some day, so neighbouring
points with the same count are of the same accounts; where the count changes,
an account joins and the sum jumps by its balance, which is no gain: the chart
doesn't connect these points. The balances per day need all accounts of the
selection but the securities accounts, in one currency.

### Categorisation

`Transaction::category_id` holds only the user's own choice. Which category
a transaction counts under is computed, never stored
(`kontofux_core::reports::Categoriser`, `reports/rules.rs`), so past and
future transactions always agree with the current rules. The first that
applies: the user's choice (if that category exists); a transfer between the
user's own accounts (see "Transfers between own accounts" below) → "Own
Accounts"; the user's enabled rules, most specific first (IBAN,
creditor id, mandate 100 each; counterparty is 50; texts and codes 20;
direction, amount, account 10; the newer rule on a tie); the built-in rules
(`reports/builtin.rs`: about 270 merchant, booking-code and keyword rules shipped in
code, each switchable off, targeting `BuiltinCategory` keys, so they stop
applying when the user deletes that category; card statements only while a
credit card account exists); else none. Texts are compared normalised
(`reports/text.rs`: lower case, umlauts as ae/oe/ue/ss, punctuation as one
space, transaction texts capped at 512 bytes) and "contains" matches whole
words only. `Categoriser::new` compiles all rules once — identifiers into hash
maps, all texts into one Aho-Corasick automaton (`aho-corasick`), each rule
indexed under one identifying condition — so a transaction costs O(text
length) whatever the number of rules (100,000 transactions with 500 rules: well
under 100 ms in a release build). `suggest_rule` proposes a rule from a
transaction (creditor id + mandate, else IBAN, else the counterparty name) and
`Database::matching_count` previews one.

Categories, rules, budgets and report settings change only through validating
`Database` methods (`reports/edit.rs`: `add_category`, `update_category`,
`set_category_role`, `delete_category`, `set_transaction_category`,
`add_rule`, `update_rule`, `remove_rule`, `set_budget`, `remove_budget`,
`set_period_mode`, `set_salary_choice`, `set_builtin_rule_enabled`), which
check everything first and change nothing on error (`ReportDataError`):
names 1–60 characters, unique among siblings; at most 1,000 categories, 5,000
rules and 1,000 budgets; valid IBANs, creditor ids and mandates; texts of
2–100 letters or digits; payer keys as `PayerKey::new` makes them, at most 100
rejected payers; budgets above zero, for spending categories. Deleting a
category moves the user's choices to a chosen category, else its parent, else
back to automatic, and removes its rules and budgets. A manual choice's
assignment also records what the rules would give
(`AssignmentSource::Manual { automatic }`), which "Automatic" goes back to. The engine still copes with whatever a file holds
(dangling ids, rules out of bounds never apply).

### Transfers between own accounts

`reports/transfers.rs` decides whether a transaction only moved money
between the user's accounts (`Assignment::transfer: Option<Transfer {
counterpart: Account(id) | OtherAccount(id) | Unknown, found: Iban | Pair |
Marked | DepotEntry }>`), independent of its category. The first that
applies: the user's "Not a Transfer" mark; a link to a depot's purchase,
sale or transfer (counterpart the depot, see "Securities accounts"); the
user's "Transfer Between My Accounts" mark (`Transaction::transfer`, per
transaction or for a selection; both marks are carried to a pending entry's
booked successor like the category); the counterparty IBAN is that of
another account in Kontofux (or a bank link; sub-accounts may share one) or
of an `OtherAccount`; pair matching (in `Analysis::build`, it needs all
transactions): an opposite booking of the same amount and currency on another
account in Kontofux at most `PAIR_WINDOW_DAYS` (5) days apart, if each is the
other's only fitting booking (an IBAN pointing elsewhere rules out an account
whose IBAN is known; one pointing to an own account must pair on it; money
in from an IBAN that isn't the user's pairs only with money out already
known to be a transfer by its IBAN or mark; amount and date alone never
pair: one side needs a counterparty IBAN, a mark, a transfer text or holder
name, another own account's IBAN, number or name in its texts, or to be a
card statement paid to a credit card account; interchangeable bookings
anchored by IBAN pair in date order; a booking marked "Not a Transfer"
never pairs). Bookings are bucketed by
currency and amount and searched by date, so this is about linear (100,000
bookings with 30,000 transfers in well under a second unoptimised). Found
transfers get "Own Accounts" unless the user chose a category. Weaker signs
(the counterparty named like an account holder, `Account::owner`, as sorted
words; "Umbuchung", "Übertrag" … in the purpose or booking text; no direct
debits) are only suggestions (`Analysis::transfer_suggestions`, grouped by
payee key, without rejected payees), which the user confirms (marks, or adds
the IBAN as an `OtherAccount`) or rejects (`Database::set_transfer_rejected`);
possible payments of depot entries are listed with them
(`Analysis::depot_payment_suggestions`).
Mutators: `set_transfer_marks`, `add_other_account`, `update_other_account`,
`remove_other_account`, `set_transfer_rejected`, `is_own_iban`.

### Reports engine

`kontofux_core::reports::Analysis::build(&Database, today)` (`reports/analysis.rs`)
is the snapshot all report figures come from: pure, deterministic, no I/O or
clock (the day is passed in), holding no reference to the database, so the
GUI can build it on a worker thread and share it. One pass categorises every
transaction into a compact row (day, amount, account, effective category,
own-transfer counterpart, pending) sorted by day (entries dated after today
count on today), then:

- **Salary** (`reports/salary.rs`): incoming payments of the last 18 months
  (report currency, checking accounts, no own transfers, nothing filed under a
  non-income category) grouped by payer (IBAN and name without legal form,
  merged transitively, so an employer changing banks stays one payer); per
  cycle of payments ≤ 10 days apart one main payment (closest to the typical
  amount; small and off-cycle payments and a 13th salary between two others
  are extras, so bonuses never start a period); regular (gaps 20–45 days,
  breaks over 75 days ignored, median
  27–35, at about the same day of the month), stable (0.7–1.5 of the
  typical amount) and scored by signals (GVC 153/053, SALA/PENS, salary words,
  the user's own Salary choice) and share of regular income. The anchor is the
  confirmed payer (`SalaryChoice::Confirmed`), else the best eligible one not
  rejected, still paying (≤ 70 days) first, searching older 18-month windows
  if needed so a long leave keeps past periods; benefits like Kindergeld, refunds, rent,
  maintenance and interest never anchor automatically. A fitted `PayDay` rule
  (day of month moved to a banking day, n-th banking day from the start or
  end, else approximate) predicts the next salary.
- **Periods** (`reports/periods.rs`): from salary to salary (booking dates,
  pending counts; an estimated start at the pay day of a salary still
  missing 20 days later, kept once it arrives, and pay-day dates before the
  first one; a salary less than 20 days after the one before starts no period
  while the regular one is due, unless in December; an earlier employer's
  salaries before the current one's first), else calendar months or a fixed
  start day; at most 600, the newest. Each report cycle in use has its own
  plan (`ScopePlan`): a query's `ReportScope` (`All`, `Group(id)`,
  `Account(id)`, the sidebar's selection) decides its accounts and its cycle
  (`reports/scope.rs`: an account's own, else its group's, else all
  accounts'; `Database::scope_period_mode`). Salary periods follow the one
  global salary on whichever account it arrives.
- **Aggregation** (`reports/aggregate.rs`): queries per scope (`ReportScope`)
  in the scope's most common currency (others listed, never converted):
  `period_report`, `trend`, `category_trend`, `drill_down`, `usual`. Income
  is what was earned (net of income taken back: money out to a salary's
  payer of its amount, or "Storno Gehalt", is filed under Salary), spending
  what was spent (net of refunds per top-level category, never below zero:
  what came back beyond what was spent in a category, a tax refund, is
  income). Money moved is neither and has its own figures
  (`moved_in`, `moved_out`): transfers to or from an account outside the
  scope, saving categories, and excluded categories. `left_over` = income -
  spending + moved in - moved out is always the balance change of the scope's
  accounts plus what was put into its securities accounts (price changes are
  in no figure); a test checks this over a realistic year for every scope,
  and that cards, category lines, trends and drill-downs agree. A transfer
  between two accounts in the scope is ignored, so is a securities purchase
  or sale between a cash account and a securities account in it: by its
  linked entry, else by its text (`AssignmentSource::SecuritiesTrade`,
  `depot/trade_text.rs`: only evidence of one depot, its number in the text,
  or an ISIN (of a country ISINs use) or a WKN with an explicit word for a
  purchase or sale (whole words); a bank code or a trade word alone never; a text about a
  fee, interest or a tax first is none, costs after the trade word don't
  matter; no dividend unless sold; built-in categories but savings win; a
  test table of German and English bank texts. A false trade would hide
  money, a missed one stays visible and is suggested for linking, however
  old). Which securities account a text means may be
  open: it stays in the scope only if all it may be with are in it (those
  paid from the booking's account, else those of which no such account is
  known), else it is moved to or from savings. Dividends and interest are
  income. A transfer to an account in the scope from before Kontofux knows
  its transactions is moved (spending for a credit card), one to an account
  in another currency too; a credit card without any transactions is like
  one before its history. A card bill whose booking on the card is missing
  (it would pair them) is ignored where it may only be for cards that never
  book a payment of their own (their bank gives only purchases) and these
  are in the scope; else it may be for another card and is never ignored:
  moved, to the card only where its scheme names exactly that one, and
  spending where no card's purchases are known then. A salary is taken back
  (filed under Salary) by money to its payer of its amount, or with "Storno"
  and the word "Gehalt" and a salary's amount, never by a word part.
  A property test checks that every booked transaction of every scope is in
  exactly one figure or internal with its other side present. An entry dated
  after the current period's end isn't counted yet (the forecast lists it).
  `PeriodReport::overspent` (the "more spent than received" warning) needs
  the balance to have dropped too, and never applies to credit cards alone.
  Sums are `i128` and overflow is a `MoneyError`. Reports binary-search the
  rows of a period: 100,000 transactions build in about 50 ms and query in
  about 1 ms in a release build.
- **What is usual** (`reports/usual.rs`): one method for income, spending,
  left over, the savings rate below the chart, the pace, budget suggestions
  and everyday spending in the forecast, meant to tell what the next periods
  bring: the median of up to 12 complete periods, or of those since a lasting
  change (the latest three or more, all beyond the periods before but one in
  four, which must lie beyond their far side, at least 5 % away and about
  alike, and not a season: the same step a year before, from up to 21
  periods), so a one-off never moves it, a
  pay rise or new rent counts from the third period on and a fall with an
  extra payment in it from the fourth. Left over is usual income less usual
  spending plus the money usually moved. Payments that come every two months or less often are taken out
  of the periods and count with their share of a month (not in the pace and
  the forecast, where they are due on their day). With fewer than three
  complete periods nothing is usual. The tests compare the method with
  others on typical histories. Single categories have their mean over the
  same periods instead: most have periods without any spending, where a
  median is 0. A period is complete if it is over, began after the scope's
  first transaction and no account of the scope has a gap in its history
  there (`ScopePlan::gaps`): a checking account in regular use without any
  transaction (and the periods at the gap's edges), or an account that
  received transfers before its history starts. A running period is compared only by
  the same day (the pace), never with whole ones.
- **Budgets** (`reports/budgets.rs`): `budgets(scope, index)` per report
  period, whatever the period mode (a period's limit is the last one starting
  by its end, so changing modes keeps the current period's budget); spent is
  the money out of the category and its children less refunds in the same
  period, never below zero; with rollover a refund beyond the spending adds
  to what is available (`credited`) and what is left (or overspent) carries
  from the first period with a limit on; the
  current period is "above pace" when the share used exceeds the share of
  days passed by more than 10 points, both without recurring payments (rent
  paid in full is no warning). `budget_suggestion` is what is usual, rounded
  up to 10. A budget whose category no longer
  counts as spending (its role changed) is paused: left out of `budgets` and
  `category_trend`, listed by `paused_budgets` for removal, and resumed
  unchanged if the role changes back.
- **Recurring payments** (`reports/recurring.rs`): the last 24 months of all
  accounts, for half-yearly and yearly series still paid in them the last 4
  years (a second pass over payees with older payments, replacing the shorter
  view of the same payments if it has the same cadence; plus entries dated up to 45 days ahead, with
  their own dates),
  both directions, own transfers included (for the forecast; never listed),
  excluded categories (card statements) left out, and a payment both copies of
  an account kept twice have (same day, amount and payee; what is left then
  by the name alone, as one copy may know the payee by IBAN and the other only
  by name, and at last without it) taken once; what else that copy has of the
  payee gets the name the
  other one gives it, if they agree on one (`without_copies`). What the user
  marked or decided stays stored under the payee's name of then and applies to
  the payments under the other one, too (`Copies::other_names`). Grouped by payee (creditor
  id + mandate, IBAN, else name key), currency and direction; a group is one
  series or, failing that, split into amount clusters (within 15 % or two
  units of the cluster median: a subscription among one-off purchases), and
  a cluster that isn't one into clusters of one amount (within 2 %, at most
  one other payment to the payee per gap). The
  cadence is the template (weekly … yearly) covering ≥ 70 % of the gaps (a
  double gap is a missed payment); amounts are fixed (within 2 %, or so
  after a price change, also one shown by a single on-time payment: within the
  cluster's 15 % or two units, or a higher one up to double where a mandate has no
  other payments and they come monthly or less often) or, for
  mandates and IBANs at monthly or longer
  cadences (half-yearly and yearly: mandates only, standing out among the
  payee's other payments) and three or more
  payments, variable (coefficient of variation ≤ 40 %). Next date by the
  cadence (on the typical day of about a year's payments, clamped; yearly on
  the latest payment's day), status by lateness
  (possibly ended after half a cadence, at least 5 days; ended after 2.5),
  confidence 0–100 from payments, regularity, amount kind and key strength
  (two payments: at most 40, a fixed yearly direct debit just enough for
  the forecast).
  `RecurringOverride`s apply to the payee's series nearest in amount.
  `ManualRecurring` series (marked by the user, `recurring/marked.rs`) take the
  payee's payments within 15 % or two units of their amount and merge with the
  detected series of the same key (the user's cadence, amount and next date
  win; confidence 100), but not with one that doesn't hold the marked payment
  and looks like the payee's other contract: if the user's amount is about that
  payment's, one that was paid before it or has another cadence (the first day
  known may be later, as detection looks back two years); if it isn't (an odd
  payment), one of another cadence, of another amount than the user's (by more
  than 2 % of what it was when marked; varying ones by more than 15 % or two
  units) or not paid when the user expects the next payment, also if detection
  put the odd one into that series, whose amounts seem to vary by it, unless a
  mandate makes all of them one contract's. In doubt both count. They learn: the
  user's amount counts until a payment
  comes after the one marked (`transaction`), then the latest one within 15 % or
  two units of that or of the amount learned so far; one further away is learned
  only once detection expects it, too (varying: the median of the up to three
  latest of those, the user's amount standing in for missing ones). A payment
  about the learned amount belongs to them, too, unless it comes within half a
  cadence. One so early that is about the user's amount belongs to them, but
  changes neither amount nor next date, unless it is the one the user expects
  or detection has it in the series. The user's next date holds until another
  payment than the marked one comes near it.
  `Analysis::recurring_proposal` prefills the dialog.
  A payment can continue another recurring payment ("Belongs To",
  `recurring/belongs.rs`): `Analysis::recurring_candidates` lists which, the
  likeliest first, `Analysis::joined` turns the proposal into one that goes on
  with it, and `Database::save_recurring` stores the mark with what the old
  payments were known by as its `earlier` keys, each made from a payment as its
  bank or file names the payee (of every copy) and valid up to the day before
  the change, or up to the old payee's last payment if that was paid once more
  after it: a payment to another payee goes on also where the old one was paid
  once after it and just one cycle after its payment before; any other earlier payment
  is an older one. Nothing is written to transactions. A payment by an old key after
  that day isn't taken: the detected series, or the mark that was continued and
  stays stored beneath, goes on with it, so in doubt the forecast counts a
  payment too many rather than one too few. The next date counts from the last
  payment to the payee of now, not from such an extra one. Each payment is in
  one series only:
  a mark that continues another is made before it, and where several marks could
  take the payments of one payee, they are shared out one to one per cycle, by
  the smallest total difference from the learned amounts
  (`recurring/sharing.rs`), so that a mark leaves a payment only to one that
  takes it. Removing the mark brings back what was there before, except a "Has
  Ended" decision and a mark the new payment had itself.
  For a series that comes monthly or less often and wasn't paid though it was
  due, `RecurringSeries::suggested` (`recurring/suggested.rs`) names the one
  booked payment in no series that came on that day (within `gap_range`), the
  same way, in the same currency, between half and double the amount (income:
  not above it, as that may be a single payment) and with
  its latest payment's IBAN, creditor id or name; none if two would fit, or if
  it fits two series; never a transfer or a card bill. "Yes"
  (`Database::accept_suggested`) is "Belongs To" as proposed, but with a next
  payment up to `MAX_LATE_DAYS` late still waited for (nobody sees the date), "No"
  (`reject_suggested`) a `RejectedContinuation` for the key the series was marked
  with and one for the amount it has now, which apply also to a mark whose
  amount was changed since (by its earlier keys) and once a mark is removed.
  `recurring(scope)` lists them with monthly totals (savings plans apart from
  fixed costs); `series_transactions`
  resolves a series key for drill-downs.
- **Forecast** (`reports/outlook.rs`, `Analysis::outlook(scope)`, an `Outlook`;
  the parts it is made from in `reports/forecast.rs`): the balance expected on
  every day of the current and the next period (`ScopePlan::next`: from the
  next salary to the day before the one after, else the next month), over the
  scope's checking, credit card and cash accounts. It starts from the booked
  balances plus the pending entries dated up to the current period's end. Every
  payment to come is one `ExpectedPayment` with its source, how sure it is and
  the balance after it: pending entries dated after the current period, what
  the user ordered (below), the payments of reliable series (active, confidence
  ≥ 60) that aren't one of these, credit card bills (below), and in salary
  periods the next salary (its
  series' amount, else the latest six's median), if it is paid to one of the
  accounts. Transfers among these accounts are left out. A late payment counts
  today, one of a series for at most `MAX_LATE_DAYS` (15) after its day, while
  its series' status keeps going by the cadence; a booked one moved its series'
  next date, so nothing counts twice. A salary that is due today or late is
  assumed for the next banking day, and `LateSalary::without` is the lowest
  balance if it doesn't come. Everyday money out (net, without reliable series,
  past payments of standing orders, salaries and money moved to or from
  savings) of the periods `reports/usual.rs` picks goes on per day: median
  expected, quartiles as the range; with fewer than three complete periods the
  figures are those of the payments alone. Each period has its lowest balance
  with the day and the first day below zero. `per_day` (checking accounts only)
  is the most that can be spent per day until the current period ends, today
  included, without the balance plus the payments due by then dropping below
  zero on any day (money coming in later isn't spendable before it arrives),
  never negative. Booked entries dated after the current period, and pending
  ones after the next, are only listed (`ahead`). Daily balances so far are
  those of "Past balances" plus the pending entries up to the day, from the
  first day all of these accounts are known on. Of an account kept twice the
  copy its bank was asked for last counts, in the balance and the everyday
  spending; what was ordered from any copy, and a series found on any, counts
  once. `Analysis::account_outlooks` gives the periods of each checking account
  of a selection with several, over the selection's periods.
- **What the user ordered** (`reports/planned.rs`, made with the `Analysis`):
  a payment to come has one source, the first of these that knows it: an
  entry, the bank's list of transfers on a later date, that of standing
  orders, an order sent since the list was read, a recurring series.
  - *Entries.* One entry is one payment: the order it is known to have booked,
    else the same end-to-end reference and amount (a reference made by
    Kontofux is enough), else the same payee (IBAN, by name only where one
    has none) and exactly the amount, from 1 day before to 5 days after its day,
    from the banking day before for a standing order at a month's end; for a
    standing order also about the amount or what it paid before a change, so
    that the last payment before a change isn't late. The surest pairs come
    first, then the nearest in time. A payment without an entry is waited for
    until the bank was asked for the account more than 15 days
    (`MAX_LATE_DAYS`) after its day: a balance read before says nothing about
    it (standing orders at most 62 days).
  - *Orders since the list.* Those last sent after the list was read are laid
    over it, in the order they were sent; the list is never changed. An
    accepted change pays the old form before its day and the new one from then
    on, a deletion the old form before its day; a suspension leaves out its
    executions only. Where the outcome isn't known (`Certainty`), the careful
    side counts: a new order does, a deleted or suspended one still does, and
    of a change the dearer form until the end of the next period. A complete
    list read later decides (about an accepted new standing order one of a
    later day: a bank may not list it at once), but an accepted transfer stays
    until it is booked, and one whose day had come when the list was read isn't
    decided by it. Neither is a change or deletion of a standing order that
    applies on a day after that: it is laid over what the list shows. A deleted
    order the list lacks stays as one that ends on the day it was deleted for,
    and one changed to another payee keeps what it paid before
    (`keep_what_is_gone`), else their recurring payments would come back. What
    Kontofux set up or changed to another payee pays that one from its first
    execution or the change on (`as_named`), so what was paid before is no
    payment of it. An incomplete list decides only about what it shows.
  - *Carried out at once.* A transfer counts until an entry is it or the
    account was read after it was sent (one the bank books on the next banking
    day: when both the last sync and the balance's date are later than that
    day), for 15 days at most as above. A failed
    instant transfer doesn't count, nor do orders that pay nobody.
  - *Series.* One that is a standing order gives way to it: same account, payee
    and rhythm, about the same amount (15 % or two units), one each, the
    nearest amount first, from the order's first execution on, also where the
    order is suspended; to one that ended only if that made its last payment.
    Where the amount was changed at the bank, nobody says what the order paid
    before: on a complete list, if it is the payee's only order, its only reliable series with that rhythm and
    about that day is it whatever the amount, unless Kontofux set the order up
    like that or it paid its own amount beside the series
    (`find_changes_at_the_bank`). A single transfer takes the place of one
    payment of a series with that payee and amount, the nearest within 15 days
    or less than half the rhythm. A series no list shows stays. The user's
    other account expects only what a standing order to it surely still pays
    (`stop_receiving`).
  - *Lists* that are incomplete or outdated, or whose newest reading failed, are
    marked in `Outlook::lists`; `list_missing`: one was asked for and never
    came. The forecast's note says both.
  - *Suspensions* the bank gives without a readable length leave out nothing
    and are marked (`Certainty::SuspensionUnclear`).
- **Credit card bills** (`reports/card_bills.rs`, made for each outlook): a
  card with both days in `Account.card_payment` (of a card kept twice: on any
  copy, and what is owed is that of the copy read last, `cards_once`) that is
  paid in full from a
  checking account in its currency has its bills foreseen
  (`ExpectedSource::CardBill`), if that account is in the selection. A bill is
  what is owed at the end of its statement day: until then what is owed on the
  day the card is known up to (`Analysis::known_to`: its last sync, for one
  kept from files its balance's day or newest entry) and its usual spending
  from there, afterwards the balance traced back. A card that never shows its
  payments (fewer than half of the bills on the paying account have an entry of
  their amount) owes its purchases between two
  statement days. Every bill debited up to the forecast's end counts, on the
  banking day of its debit.
  - *Paid.* A payment lowers the bill if the card shows it after the statement
    day (if it doesn't yet, by its day on the paying account), one that is only
    ordered if its day isn't after the debit. It is the bill itself, whatever
    its amount, if it is at least half of what is left and either booked from
    the banking day before the debit on or of a standing order up to the next
    statement day. What isn't paid by then stays owed and is on the next bill, as
    is a bill the paying account doesn't show 10 days after its day. A payment
    only the card shows ends the expectation on the paying account once that is
    known up to five days (`PAIR_WINDOW_DAYS`) later: until then it may only not
    have been read there yet.
  - *Returned.* A bill whose money the bank gave back (`Analysis::returned_bills`:
    a booked return or reversal of its amount on the paying account that names
    nothing else, `payments::may_give_back`) is owed again from that day on. It
    counts on the first bill debited after that day, also if that was made up
    before; if that bill is then debited without it, on the next one. A payment
    of the same amount since, booked or ordered, pays it again
    (`Payments::again`, each payment for one), unless it is about the bill
    itself. A card that shows the return has it in its balance, also with a
    fee (up to 15 % or two units) where its bank marks the entry as a return. For
    one that doesn't show it yet it is added for 10 days; after that its balance
    counts as it is. Never is more added than such a card owes now: the money may
    have been paid again in a way that isn't recognised. The credit doesn't lower
    everyday spending. An order to return a debit changes nothing before that
    credit.
  - *Once.* Past bills on the paying account (`Analysis::pays_card`: transfers to
    the card, a text that can only mean it, and one that could mean several
    cards where `share_bills` finds this one: about the amount of its purchases
    first, also one paid again, then the nearest in time and in amount; only
    about the amount if one of the cards isn't foreseen; the bill of a day is
    paid once, and again if
    that came back) are neither a recurring payment nor everyday
    spending of the forecast then. A card with a bill foreseen or paid lately leaves the money at
    hand, with its purchases; any other counts with its balance, so that no debt
    is in neither. `Outlook::later_bills` says from which day on purchases are
    debited after the forecast.
  - *In the dialog.* `Analysis::card_bill_preview` tells the next debit for
    days not stored yet, with the bills shared out as if they were, and whether
    the account shows none of the bills it should or only ones that may be
    another card's: these would count beside the foreseen ones.
- **What changed in a period** (`reports/change.rs`,
  `Analysis::period_change(scope, index)`): the change of the selection's
  total from the day before the period to its last day (today for the
  current one), split exactly into money moved in and out, income,
  spending, what the securities gained (`depot/change.rs`,
  `securities_change`: per securities account the newest total on or
  before the day before the period, at most 14 days earlier, and the newest
  up to its last day, less what the trades between the two statements cost,
  by the cut the statements show; splits applied) and the rest
  (`still_booking`: pending entries, trades paid but not in the holdings
  yet). The change of an account is that of its balance history beside it
  (`BalanceTrace::change`, booked transactions only); where that isn't known
  before the period, neither is the change (`GapReason::Balance`), but for an
  account kept by hand, whose entries are all its changes. The report counts
  pending entries, too: what is pending is a part of the rest, with the
  opposite sign, as are entries made by hand on an account of a bank. Income, spending and the money moved are the period's report,
  unchanged; the money moved includes what the selection's securities
  accounts got from outside it (`Analysis::depot_flows`, also counted by
  the report). Nothing is estimated and no partial sum is shown: a part that
  can't be known is a `Gap { account, reason }` and then the rest isn't
  known either; a rest an unlinked trade may explain (All Accounts) is
  `unexplained`. Tests: a worked example to the cent, every gap, trades
  around both statement days, random histories in which the parts add up
  and the money moved equals the report's and the money the test moved.
- **Uncategorised groups** (`reports/uncategorised.rs`): transactions without
  a category, collected while building and grouped by the key `suggest_rule`
  uses (creditor id + mandate, IBAN, normalised name), so one rule per group
  categorises it; `uncategorised_groups(scope, limit)` orders them by count.

### Reports in the GNOME app

- **Analysis service** (`kontofux-app/src/analysis.rs`, owned by `App`):
  unlocking and every change whose `Change::views()` include
  `reports` (`Ledger`, `Categorisation`, `ReportSettings`) ask for a rebuild.
  The first request starts a 150 ms timer, later ones join it; at most one
  `Analysis::build` runs, on a worker thread on an `Arc` clone of the
  database (one extra copy at most if the database changes meanwhile, as with
  saves), and requests during it start one follow-up. Builds are keyed by the
  saver's generation and a session epoch: a result is published only for the
  open session and if nothing newer was published (`AnalysisState`, a GTK-free
  state machine with unit tests). Locking drops the analysis and ignores a
  build still running. The build also compares the new analysis with the
  published one (`transaction_rows::analysis_changes`, on the worker): the
  transactions whose category, transfer or recurring payment differs. A
  published `Arc<Analysis>` refreshes every window
  (`KontofuxWindow::analysis_changed`), whose transaction list updates only
  those rows; the analysis is rebuilt when the Reports tab shows after
  midnight.
- **Transactions tab**: rows show the effective category: the user's choice
  from the database (so it shows at once), else the analysis's assignment
  (dimmed, with why in a tooltip and in the details). A transfer between the
  user's accounts shows a transfer icon (`transfer-symbolic`, drawn for
  Kontofux) and its other account instead (`TransferLabel`, names from
  `RowNames`); its menu ("Transfer Between My Accounts", a stateful
  action), details and the selection's batch edits set the mark
  (`KontofuxWindow::set_transfer_marks`, with undo, or **Always…** to add a
  shared IBAN as an account outside Kontofux). "Change Category…"
  opens a searchable picker (`category_picker.rs`, a `GtkListView`); a choice
  that differs from the rules' offers **Always…**, a rule prefilled from
  `suggest_rule` (`rule_dialog.rs`, preview from `matching_count` on a
  worker). A Reports figure's transactions show here alone
  (`RowFilter::selection`, ids from `Analysis::drill_down`, resolved again for
  every new analysis and sidebar scope) under a banner with **Show All**.
- **Reports tab** (`reports_view.rs`, template `reports-view.ui`, an
  `AdwBreakpointBin`; window glue in `reports.rs`): the selected period's
  report, budgets and (current period) forecast are queried on a worker (a
  counter drops superseded answers) and rendered only while the tab shows;
  the income trend, the category trends and the recurring payments don't
  depend on the period and are kept per analysis and scope (`QueryCache`, at
  most 8 category trends). Rows offer their actions in menus
  (`win.edit-budget`, `win.remove-budget`, `win.categorise`,
  `reports.show-trend`, and per recurring payment "Change…", "Not Recurring"
  or "Remove Mark", "Has Ended", "Still Active", which the window records
  with undo); the menu's period section ("Periods of …") is built for the
  sidebar's scope (`reports::period_menu`); "Mark as Recurring…"
  (`recurring_dialog.rs`) comes from a transaction's menu, its details or the
  selection bar; budgets are
  edited in `budget_dialog.rs`, uncategorised groups get rules in
  `categorise_dialog.rs` (refreshed from every new analysis). A drill-down
  targets a period's selection or a recurring payment's transactions
  (`DrillTarget`). Words and numbers are pure functions in `report_text.rs`
  and `forecast_text.rs`, the charts' geometry in `report_charts.rs` and
  `forecast_chart.rs`, colours in `chart_style.rs`; spending is drawn in the colour of negative
  amounts. Warnings: core decides them where it computes the figures
  (`BudgetPace::{Near, AbovePace, Over}` with `BUDGET_NEAR_PERMILLE`,
  `Outlook::shortfall`: red before the current period ends, amber if only in the
  next one; `AlertLevel`) and `reports::needs_attention` picks at
  most three for "Needs Attention"; the view shows them as badges
  (`style::badge`, texts in `report_text`) and budget bars
  (`chart_style::budget_bar`), and rows lead to their targets. Colours that
  carry meaning come from one place, `palette.rs` (GTK-free, contrast and
  colour-blindness tests): the standard palette is libadwaita's; the
  red-green-safe one (`Settings::color_palette`) is loaded by `style.rs` as a
  CSS provider replacing libadwaita's error, destructive, warning and success
  colours (rebuilt on dark and high-contrast changes), `ChartStyle` draws
  with the same colours, and drawn widgets registered with
  `style::redraw_on_palette_change` redraw when it changes. Categories and rules are managed in `categories_dialog.rs` (the
  categories page changes only the rows that changed; menu popovers are
  created on first use, see `context_menu.rs`), the salary choice in
  `salary_dialog.rs`, accounts outside Kontofux and the transfer
  suggestions in `transfers_dialog.rs` (Reports menu "Transfers Between Your
  Accounts…", and a hint on the tab while there are suggestions; refreshed
  from every new analysis). Nothing of this is stored outside the
  encrypted database.

- **Overview tab** (`overview.rs`, words and blocks in `kontofux-app`'s
  `overview.rs`): the balance and its history come from the database at
  once; the current period's change and its parts (`period_change`), the
  attention row (`reports::needs_attention`, only with an everyday
  account) and Coming Up (`Outlook::payments_in(0)`) are queried on a worker and
  cached per analysis and selection. `overview::AnswerGate` keeps only the
  answer to the newest request, for the selection and analysis it was asked
  for (every update asks, also on a cache hit), and is cleared on lock;
  while the selection stays, the old figures stay until the new ones
  replace them. Which blocks a selection gets (`overview::blocks`) depends
  on its accounts: securities accounts add the Securities line and the
  split of the total, an everyday account (checking, credit card, cash)
  Coming Up and the attention row, else (with securities) Largest
  Positions; a group of only
  securities accounts has a row per depot, one securities account its own
  cards (`depot_overview.rs`). The page is clamped to 960 px; below the
  cards breakpoint (`window.ui`) cards and lists stand in one column. A
  transaction row opens the Transactions tab at it
  (`TransactionsView::reveal`).
- **Selections without an everyday account** (`reports::everyday_figures`):
  Reports leave out the savings rate, the overspent warning, the pace,
  Needs Attention, budgets and salary hints; Moved Money follows the
  summary and "Moved In per Period" (`TrendPoint::moved`, `Usual::moved`)
  replaces the income and spending chart. A selection with a securities
  account gets the Securities block (`overview::securities_lines`, the
  Overview's figures and gaps).

### Backend neutrality

The model knows *protocols*, not *implementations*:

- `ConnectionKind` names the protocol and carries its settings. Today there
  is one variant, `FinTsPinTan(FinTsPinTan { bank_code, bic, server_url,
  user_id, customer_id, tan_method: Option<FinTsTanMethod { function, name }>,
  tan_medium })` — FinTS concepts that every
  FinTS implementation shares. Other kinds (EBICS, OFX, a PSD2 API, …) are
  new variants appended at the end.
- `BackendId` names the implementation that set up and serves a connection
  (validated: 1–32 ASCII lowercase letters, digits, `-`, `_`, starting with a
  letter; persisted, so a backend's id never changes).
- `backend_ref: Option<String>` (connection, account link, payment order) is
  an opaque reference owned by that backend — e.g. its user, account or job
  id. Nothing outside the backend's adapter parses or constructs it.
- `BackendState { backend, login, format, data, captured_at }` is the
  backend's opaque persistent state of one login (`login` = the login's
  `backend_ref`; for FinTS e.g. bank parameter data, system id, account
  lists, the order record), versioned by the backend itself through
  `format`.

### Transaction provenance and duplicate detection

`TransactionProvenance { source, bank_ref, external_id, fingerprint,
origin_account_id, import_batch }`:

- `source`: `Manual`, `FileImport(Camt | Mt940)`, `BankSync { connection_id }`.
- `bank_ref`: the source's own stable reference, the **primary** dedup key.
  CAMT: `AcctSvcrRef`, falling back to `NtryRef` unless that is a short
  number (an entry number within the statement); entries split out of a batch
  get `#<index>` appended. These strings are stored, so their format must stay
  stable.
- `external_id`: another source-assigned id that is not the booking reference
  (e.g. a FinTS institute-assigned id), for bank sync.
- `fingerprint`: `TransactionFingerprint { key, occurrence }`, the dedup key
  when `bank_ref` is missing. Set for every imported/synced transaction.
- `origin_account_id`: the account whose statement or sync brought the
  transaction in. It stays when the user moves the transaction to another
  account, so that account's next data still recognises it (and the moved
  transaction doesn't count as the new account's own booking). Cleared
  when the origin account is deleted (account ids are reused).
- `import_batch`: `ImportedIn { batch, edited, reported_by_bank, also_in }`, the
  import of a file that brought the transaction in (§9 "Possible duplicates
  and Remove Import"); `edited` once the user changed
  it through `Database::update_transaction`, `reported_by_bank` once a bank
  sync recognised it as one of its bookings, `also_in` the later imports
  whose files hold it too (at most four, oldest first; removing `batch`
  hands it over to the first whose record is still there). Set only by the import itself, never taken from a file
  or a sync.

Fingerprint scheme **fp1** (`fingerprint.rs`, frozen): BLAKE2s-256 over a
domain-separated, length-prefixed encoding of booking date, amount (minor
units), currency, counterparty and purpose (whitespace-normalised, case kept),
truncated to 128 bits. A cryptographic hash prevents crafted remittance text
from colliding with another booking. `occurrence` numbers identical bookings
within one statement/sync batch (two 4.20 € coffees on the same day are 0 and
1), so overlapping re-imports match occurrence by occurrence: identical
bookings are neither merged nor duplicated. Never change fp1; add a new
`FingerprintScheme` variant instead.

Bank sync and file import share one merge path (`kontofux-core/src/sync.rs`);
see §9 "Sync and duplicate detection" for the rules. User edits keep
provenance (the GTK edit flow applies the dialog draft on top of the stored
transaction), so a re-sync still recognises an edited transaction.

## 3. Money

`Money { minor: i64, currency: Currency }` (`money.rs`) — an integer count of
the currency's minor unit. No floating point anywhere in stored data or
arithmetic.

- `Currency`: exactly three ASCII uppercase letters. Non-ISO codes are accepted
  and use exponent 2.
- **ISO 4217 exponent table** (`EXPONENT_EXCEPTIONS`): codes whose exponent is
  not 2 (JPY 0, KWD 3, CLF 4, …). It is part of the on-disk format: changing an
  entry or adding a non-2 code rescales stored amounts (after the first release
  this needs a migration, §6).
- Arithmetic is checked: `checked_add/sub/neg/abs` fail on currency mismatch or
  `i64` overflow. Aggregates (`total_balances`, `balance_history`,
  the reports) accumulate in `i128` per currency and range-check once;
  they return `Result<_, MoneyError>`. Currencies are never mixed.
- Balance maintenance: only amounts in the account's currency move its balance
  (a foreign-currency transaction can't be converted without a rate and is
  recorded without touching the balance). Mutations stage all balance changes
  first and apply nothing if any would overflow.
- Parsing: `Money::parse_decimal` (machine format, `.` only, e.g. CAMT; no
  exponent notation, no digit grouping, surplus zeros accepted) and
  `NumberFormat::parse_amount` (user input, in the configured number format).
  Extra precision is **rejected**, never rounded (`1.005` EUR is an error).
  User input takes the configured decimal separator, the other of `,`/`.` (or
  a space/apostrophe) as correctly placed thousands grouping even when the
  display grouping is off, and the other convention only where the configured
  one can't read the text (`1,234.56` or `12.5` with a decimal comma). A lone
  separator before exactly three digits follows the configured convention
  (`1.000` is one thousand with a decimal comma); surplus zeros are accepted
  only if no other reading gives a different amount, so `1.000` with a
  decimal period is refused for EUR instead of guessed, and never after the
  other convention's lone decimal separator (`1.0000` with a decimal comma
  may be a mistyped `10.000`). Quantities and prices of securities, which
  have any number of decimals up to 18, are read by
  `NumberFormat::parse_decimal` with the same rules; only zeros after the
  decimals such a number usually has (none for a quantity, the minor unit
  for a price) count as surplus there, so `1.000` units with a decimal
  period are refused while `152.341` are read as they stand.
- Display: `NumberFormat::format_amount` (exact, exponent-many decimals; via
  `Settings::number_format`/`format_money`), also used to re-render amount
  fields once the user is done with them (`kontofux-gnome`'s `amount_entry`).
  The format never touches stored data. `Money::to_major_f64` exists only for
  inherently approximate presentation (chart geometry).
- External amounts (amounts reported by a banking backend) must be converted
  exactly to minor units, never via `f64`; non-representable values are
  rejected/flagged.

## 4. Database file format

One file, `database.kfxdb`, in the app-data directory (`paths::AppDirs`:
`$XDG_DATA_HOME/kontofux`, `kontofux_dev` with `--dev`). Written atomically
(§7). Layout of envelope version 1 (`crypto.rs`, all integers little-endian):

```
offset len
0      4   magic "KFX1"
4      1   envelope version = 1
5      1   KDF algorithm (1 = Argon2id v0x13)
6      12  Argon2 m_cost KiB, t_cost, p_cost (u32 each)
18     16  salt
34     24  key-wrap nonce
58     48  wrapped data key = XChaCha20-Poly1305(KEK, data key, AAD = bytes 0..34)
106    16  header check = first 16 bytes of BLAKE2s-256(bytes 0..106)
122    4   schema version of the payload
126    24  payload nonce
150    ..  XChaCha20-Poly1305(data key, postcard(Database), AAD = bytes 0..150)
```

The header check is unkeyed: it protects against nothing deliberate (the AEAD
tags do), but damage to the key block is reported as
`Corrupted(Header)` instead of a wrong password, and damaged KDF parameters
are never used.

Files next to `database.kfxdb` (`storage.rs`):

- `database.kfxdb.lock`: locked (exclusive, non-blocking:
  `File::try_lock`, which is `flock` on Linux and macOS and `LockFileEx` on
  Windows) while a session has the database open (`DatabaseFile`); a second
  Kontofux process gets `DatabaseError::Locked` before any key derivation.
  Never deleted.
- `database.kfxdb.bak`: the previous generation. The first save of a session
  moves the version the session started from there (a hard link renamed over
  the older one; a copy where the file system has no links). To use it,
  rename it to `database.kfxdb` while Kontofux is closed.
- `database.kfxdb.v<N>.bak`: the original file of a database an older Kontofux
  wrote with schema version N (`.v1.bak`: 0.0.1, `.v2.bak`: 0.0.2), linked
  there as soon as the migrated database opened (where links are impossible,
  written before its first save; §6); a database converted twice keeps both.
  Never overwritten: where `.v<N>.bak` holds another file (of an earlier
  conversion), the original is kept as `.v<N>-2.bak`, `.v<N>-3.bak`, … and
  the conversion's message names that file.
- `backups/`: backups named `<UTC time>-<reason>.kfxdb` (`backups.rs`; a
  `-2` … `-9` after the reason for more in one second), each a complete
  database file that opens with the password it was made with. See
  "Backups" below.
- No backup is rewritten or deleted because of a password or PIN change:
  each keeps the password and PINs it was made with until the user deletes
  it (threat model, "Disk").
- Kontofux never edits the database file in place, it replaces it by
  rename; a hard link therefore keeps one version for good and costs
  nothing until the next save. Before the file on disk is linked or rotated
  its bytes are compared with what the session last read or wrote (a
  BLAKE2s hash kept with the session, the file hashed in 64 KiB chunks): a
  file that rotted on disk, was edited in place or can't be read whole (an
  I/O error) keeps the older `.bak` and makes no backup; the save itself
  goes on and replaces it.
- The database file should be a regular file. If it is a symlink (into a
  sync folder), backups and `.v<N>.bak` get a copy of what it points to,
  never a link of the symlink.
- Leftover `.database.kfxdb.tmp-*`, `.database.kfxdb.bak.tmp-*`,
  `.database.kfxdb.v<N>.bak.tmp-*` and `backups/.*.kfxdb.tmp-*` files of
  interrupted saves (complete old copies) are deleted after the next
  successful unlock, under the lock.
- A save refuses (`ChangedOnDisk`) to overwrite a file whose payload nonce
  differs from the one this session read or last wrote (restored or synced
  from outside while the app runs). The check and the rename that follows
  are two steps: a file replaced from outside in between is overwritten.
  Only another program can do that (other Kontofux processes are kept out
  by the lock), and it would have to write in the milliseconds of a save.
- The lock is advisory and local: on network file systems (NFS, SMB) the
  server may not pass `flock`/`LockFileEx` on to other machines, so two
  computers opening the same database file there are not kept apart.
  Kontofux keeps its data in the local app-data directory; a database on a
  network share is not supported.
- When the main file is missing but backups or documents of an earlier
  database are next to it (`leftovers.rs`), the app never offers a new
  database: it offers to restore the backup or to move the leftovers into
  `orphaned-<UTC time>/` first (by rename); `create` refuses while any
  leftover exists. Leftovers are `.bak`, `.v<N>.bak`, `.damaged*`, the
  temp files of the database and its backups (a crash's, often complete,
  copies), a non-empty `backups/` and an `attachments/` with documents. A
  symlink with such a name is one too: it is moved as a link, never
  followed (left in place, a new database would use, and collect, what it
  points to).

### Backups

- Kinds (the reason in the name): `daily` (automatic: the first save after
  the interval, a day or a week as set, links the file it replaces; checked
  at every save, the newest time read once per session), `before-import`,
  `before-account-deletion`, `before-category-deletion`,
  `before-statement-deletion` (since 0.0.9; earlier versions list such a
  file as unknown and never delete it; one for the statements deleted within an
  hour, as long as it holds them and nothing may have pushed it out:
  `App::with_statement_backup`) (the version before
  the change, on a worker: `App::with_backup`; a link of the file if
  everything was saved and no save has replaced it since
  (`DatabaseFile::version`), else sealed from memory), `before-password-change`
  (a link, in the save that changes the key block), `before-restore` (the
  database a restore replaced, saved by the session the restore ended),
  `set-aside` (a database file a restore replaced that no session opened:
  damaged, or from a newer version), `manual` ("Back Up Now": saves, then
  links), `replaced` (a file another program put in place, kept when the
  user chose "Keep My Version", see below). The UI names a backup only by
  the `BackupId` the list made.
- Every backup's modification time is the time of its content: links share
  the file's, a version sealed from memory gets the time it was taken
  (before the change), even when a save of the change ran first. The
  collection of unused documents relies on it.
- Retention (`backups::prune`, after a backup of that class): the newest
  automatic ones as set (2–50, default 10), the newest 5 "before …" ones;
  `manual`, `set-aside`, `replaced`, `.bak`, `.v<N>.bak`, `.damaged*` and
  unknown files are never deleted automatically. The backup just made is
  never pruned and counts as the newest (also when the clock is behind),
  nor is the newest of the others, nor one dated more than a day ahead
  (clock changes). One switch ("Back Up Automatically") turns off the
  automatic and every "before …" backup, the one before a password change
  too (a restore always keeps the database it replaces).
- A backup is skipped (logged, told once per session) unless twice the
  database's size is free on its disk (`kontofux_platform::disk`; unknown:
  made). A backup never fails or delays a save.
- The list reads only each file's header: a key block other than the
  session's (or, locked, the database file's) means another password. Not
  necessarily an earlier one: a restored backup brings back the password
  it was made with. "Delete Backups With Another Password…" deletes those
  backups, but no copy of what a restore replaced (`before-restore`,
  `set-aside`, `.damaged*`: after the restore of a backup with an earlier
  password, that is the newer data), no version another program put in
  place (`replaced`: Keep My Version promised to keep it) and no file
  Kontofux didn't make; the question names how many stay.
- Restore (`App::check_backup`, `App::restore_backup`): the backup is
  decrypted first (with the session's key if it has its key block, else
  with its own password) and summarised; then the app saves, ends the
  session (`LockTrigger::Restore`), and core `restore_backup` keeps the
  database file (`before-restore`, or `set-aside` from the pages before
  unlocking, which offer a restore only for a damaged or missing file),
  retires the documents the restored version doesn't refer to, gives every
  unfinished payment order of the backup an unknown outcome
  (`Database::settle_after_restore`: it may have been sent after the backup
  was made), and puts the backup (sealed again with its own key, in the
  current schema) in place by rename. The session starts from it without a
  second key derivation, if a window still wants it; its first save leaves
  `.bak` alone. Restoring `before-restore` undoes it (no undo for a
  set-aside file). Refused while bank activity holds the database; a
  restore waits for the backups being made.
- "Keep My Version" (`App::keep_my_version`, core
  `DatabaseFile::adopt_outside_version`): after a save was refused with
  `ChangedOnDisk`, the banner and the close alert offer it instead of
  "Try Again" (`SaveFailure::remedy`). The file on disk is kept as
  `replaced` (a link, else a copy; if that fails nothing is adopted and
  nothing is saved over it), then the session adopts the payload nonce and
  hash *of the kept copy*, so a file replaced once more meanwhile is
  refused again; so is a file that is no longer what was kept (still being
  written in place while it was copied: the copy stays). The documents the
  session's version doesn't refer to are dated now (the other version may
  refer to any of them); `.bak` keeps what it had. Then the saves go on.
  Cost: while a `replaced` backup exists, the collection keeps every
  document retired after its modification time (which is the other
  program's, possibly old), until the user deletes it.
- "Save a Copy…" (`App::save_copy`, core `DatabaseFile::copy_to`): saves,
  then copies the database file to a file the user chose with the
  toolkit's file chooser (in the Flatpak through the file portal, which
  grants that one file: no temp file beside it, written in place, synced;
  made owner-only). Under the file's lock: only a file exactly as last
  written is copied (hashed before the destination is touched, and again
  as it is copied; the copy is not read back); a destination in the data
  folder is refused, on Unix also another name (hard link) of a file in it
  or in its subfolders; a destination that already has exactly these
  bytes (the database under another name) is left alone, so it is never
  truncated; a failed copy is deleted, and if the destination held a file
  before (an earlier copy), the message says that it is gone. The copy
  carries the current key block and PINs (threat model, "Disk"). No
  automatic external location.

Opening a database or a backup logs what `Database::consistency_report`
(`consistency.rs`) finds: duplicate ids, id counters not above the ids in
use, and references the deletions keep up to date that point at nothing
(kinds and counts only, never fatal); then the id counters behind the ids
in use are moved past them (`Database::raise_counters_behind`, saved with
the next change: Kontofux's own code never lets one fall behind, but a
file made elsewhere could, and a re-issued id would inherit what is still
recorded under it). The mutation tests assert a clean report after every
merge; `deletions_leave_the_database_consistent` checks the deletions
against it. A lock that can't be taken because the folder is
read-only or not writable (or the lock file belongs to another user) is
told as such (`UnlockError::ReadOnly`); there is no read-only session.

The schema version sits in the authenticated header, *outside* the postcard
encoding, so a reader knows which types to decode before decoding. Envelope
versions above 1 and schema versions above the current one are refused with
`DatabaseError::UnsupportedVersion` before any key derivation.

## 5. Encryption and keys

- **Data key**: 32 random bytes generated when a database is created and on
  every password change. Encrypts only the payload.
- **KEK**: Argon2id(password, salt) with the header's parameters; only wraps the
  data key. Recommended parameters for new files: m = 64 MiB, t = 3, p = 4.
  A file with weaker parameters is re-wrapped (same data key, same password,
  one more Argon2 run) right after a successful unlock and saved; a password
  change never lowers them either. Argon2's working memory is ours and wiped.
- **Bounds**: parameters read from a file must satisfy m ≤ 1 GiB, t ≤ 10,
  p ≤ 16 (and Argon2's minimums); otherwise the file is reported as damaged
  *before* any derivation, so a crafted file can't exhaust memory/CPU.
- **Unlock** runs Argon2 once (worker thread) and yields `DatabaseKey` — data
  key in wiped-on-drop heap memory (boxed, so moving the key moves a pointer;
  the AEAD crate's `zeroize` feature wipes the cipher's own key copy) plus the
  unchanged wrapped-key header block. The
  session keeps only `Arc<DatabaseKey>`; the password is dropped (zeroized) in
  the worker right after unlocking, and the GTK entries are cleared as soon as
  their text is read.
- **Save** never runs Argon2: it re-encrypts the payload with the cached data
  key and a **fresh random 24-byte nonce** (safe with XChaCha20 for any
  realistic number of saves), reusing the key block unchanged.
- **Errors are typed** (`DatabaseError`): a failed key unwrap is
  `WrongPassword`; a payload failing authentication after a successful unwrap
  is `Corrupted(Payload)`; bad encodings are `Corrupted(Encoding)`; newer
  envelope/schema versions are `UnsupportedVersion` (checked before the KDF);
  a damaged key block is `Corrupted(Header)`; another process holding the
  lock is `Locked`; failures of our own key derivation or encryption are
  `KeyDerivation` / `Encryption`; I/O errors carry the action. The login page
  shows a specific message per case.
- **Password change** (main menu → Change Password…,
  `kontofux_core::change_password`) proves the current password by unwrapping
  the key block, then generates a **new data key** and wraps it under the new
  password (fresh salt and nonce, KDF parameters at least the recommended
  ones). Someone with the old password and an old copy of the file therefore
  opens nothing written afterwards. Nothing is written by that call: the app
  puts the new key into the session and saves; the save replaces the file
  atomically (before it the file opens only with the old password, after it
  only with the new one) and replaces the backup. If saving fails the dialog
  says the old password still applies. Attachment blobs need no
  re-encryption: each has its own key, kept in the database.

### Attachment blobs

Documents (e-statements) are not inside the database file: every save
rewrites the whole database, and years of PDFs would make each save slow
and large. Each document is a file `<app data dir>/attachments/<blob id
hex>.kfxblob` (`attachments.rs`, `BlobStore`):

```
"KFXB" | version 1 | 24-byte random nonce | XChaCha20-Poly1305(blob key, plaintext)
AAD = "KFXB" | version | nonce | 16-byte blob id
```

- Each blob has its own random 32-byte key (`BlobKey`), stored only in its
  `Attachment` record inside the encrypted database: a blob opens exactly as
  long as the database refers to it, whatever the database's password. The
  separate magic means a database ciphertext can never be passed off as a
  blob or vice versa; the id in the AAD means a blob renamed to another id
  doesn't open.
- Random 128-bit ids, written atomically with no-clobber publish
  (`fs_atomic::write_new_atomically`), 0600 in a 0700 directory; at most
  64 MiB (`MAX_ATTACHMENT_LEN`).
- Integrity: AEAD tag, then plaintext size and BLAKE2s-256 hash compared
  with the `Attachment` (`BlobStore::read`).
- Ordering: the blob is written (worker thread) *before* its `Attachment` is
  added and the database saved; a crash in between leaves an unreferenced
  blob. `BlobStore::collect_garbage(referenced, now, oldest_backup)` runs on
  a worker thread after unlocking (not after creating a database) and
  deletes unreferenced blobs older than 7 days and leftover temp files older
  than a day (regular files named like blobs only, never through a symlink);
  younger ones may belong to a statement being stored right now, or to a
  database file older than its blobs (restored on its own, or synced late).
  Missing blobs are logged.
- Retirement: a blob's modification time is the time it was written, or the
  time of the save that dropped it from the database: `DatabaseFile::save`
  sets it (`BlobStore::retire`) for every blob the version on disk refers to
  and the new one doesn't, *before* publishing (a crash then leaves only a
  later time). Every backup's modification time is the time of its content
  (links share it, copies get it), so a blob retired after the oldest
  backup's content (`kontofux_core::oldest_backup_time`: `.bak`,
  `.v<N>.bak`, legacy `.damaged*`, everything in `backups/`) may belong to
  that backup and is kept until the backup is gone; if the backups can't be
  checked, nothing is collected. Removing an account, a transaction or a
  single statement removes its attachments; their blobs go a week later, or once the backups
  from before are gone. The cost: blobs retired after the oldest kept
  backup stay as long as that backup.
- The retire time is the save's time, but at least a second after the
  modification time of the file the save replaces (a clock set back must
  not date a blob before backups that share that file's time), and it is
  synced to disk before the new version is published. A blob that can't be
  dated fails no save (every later save would fail too); it keeps its time
  and is logged.
- Kontofux before 0.0.6 did not retire blobs. The first collection in an
  `attachments/` without the marker file `.dated` (while there are
  backups) retires every blob it would have deleted instead, then writes
  the marker: the documents a backup from before the upgrade refers to
  stay as long as that backup. Older versions ignore the marker.
- An `attachments/` that is a symlink (documents moved to another disk) is
  never collected: its documents may belong to another database.
- Viewing: the blob is decrypted on a worker thread into a 0600 file with a
  random name in `$XDG_RUNTIME_DIR/kontofux[_dev]/documents` (0700,
  memory-backed, outside the bank helper's directory) and opened with
  `gtk::FileLauncher` (OpenURI portal); those copies are removed when the app
  quits and at the next start (not right after launching: the viewer opens
  the file asynchronously and may reload it), and only from a real private
  directory, never through a symlink. "Save As…" writes a plain copy where the user chooses.
- Export (`kontofux_app::statement_export`): decrypts one statement after the
  other on worker threads into the folder the user chose, with
  `kontofux_platform::documents::write_new_copy`: created exclusively, so
  nothing there is ever replaced. A file of that name with the same content
  counts as already there, another one makes the next name be tried
  (`…-2.pdf`). The account may be deleted right afterwards, so a copy counts,
  also one that was there already, only once the closed file reads as it
  should and the file and the folder are synced. A statement that fails is named and the others go on; what
  concerns the folder or the disk stops the export and says how many are left.
- File names (`kontofux_banking_app::statement_names`): `exported_name` writes
  number, year, period and dates into the name (ISO dates, ASCII), and
  `recognise` reads exactly such names, with a copy's number or an account's
  name in front: whatever it reads must give the same name again, so nothing
  is guessed from other names. An export so needs no index file.
- Import (`kontofux_app::statement_import`): `review_statement_files` reads
  each file once for its size, header and hash; the user looks through the
  list; `import_statement_files` reads each again, refuses one whose hash
  changed, writes the blobs and adds all of them with one change (one backup,
  one undo). On a cancel, a lock or a storage failure nothing is imported and
  the blobs written are removed. An imported statement is an ordinary one:
  its date and original file name are the extras a bank's statements also
  have (`CREATED_ON`, `FILE_NAME`), so the stored format is the same, and a
  document the bank sends later with the same content is known.

## 6. Schema versioning and migration policy

`schema/mod.rs` owns `CURRENT_VERSION` (6) and the encoding; `crypto.rs` owns
the envelope version (1).

postcard is positional: **adding, removing, reordering or retyping any field of
any type in `model.rs`/`Database`, or reordering enum variants, changes the
format.** The format guard `current_format_fixture_decodes_to_the_sample`
(`storage.rs`) opens the committed `tests/fixtures/db-v<CURRENT>-sample.kfxdb`
and compares it with `schema::tests::sample_database()`, which covers every
persisted type and variant; `decode` also rejects trailing bytes and unknown
versions. So a format change can't slip through unnoticed.

**Keys and shapes.** What a bank sends and Kontofux doesn't store yet
needs no format change: it gets a key of `BankExtras` (§2, "What banks say
beyond the fields"). The rules:

- A key's number, shape and meaning never change, and a number is never used
  again. `the_number_and_shape_of_every_key_are_fixed` (`kontofux-model`)
  compares the table with `extras/keys.txt`, to which lines are only added.
- A new **key** needs no new schema version. A build that doesn't know it
  keeps it: decoding accepts unknown keys, and an edit of the object leaves
  them alone.
- A new **shape**, a change of one, or a `BankExtras` on another type changes
  the format and needs a new version, as any field does.
- Decoding checks the structure (keys ascending, real dates, times,
  currencies, decimals), not what a key may hold: a limit on the length of a
  text or a list is the helper protocol's (§9) and may change.
- What identifies, categorises or sums up objects stays a field: it must
  not be missing unnoticed because a build doesn't know a key. (The notes
  `READ_EARLIER_THROUGH` on an account and `ALSO_REPORTED_AS` on a
  transaction are no exceptions: without them, bookings stored by 0.0.1 and
  0.0.2, or left out after a switch of the account's source, could come in
  twice, none could get lost. Nor is `FROM_PENDING_LIST`: without it, a
  pending entry goes a sync earlier.)

**Status.** Version 0.0.1, the first release, writes schema version 1, 0.0.2
(securities accounts) version 2, 0.0.4 (the address book, `BankExtras`)
version 3, 0.0.7 (totals of groups, automatic statements) version 4 and
0.0.8 (imports of more formats, plugins) version 5; 0.0.3 was never
released. The fixtures of released versions (`db-v1-sample.kfxdb` to
`db-v5-sample.kfxdb`) are never changed. Version 6 is the current one and not
released yet.

**While the current version is unreleased**, it may still change (with its
fixture, never with a migration), so no user's database may be written in it.
`LAST_RELEASED_VERSION` in `schema/mod.rs` says so: while `CURRENT_VERSION` is
above it (so from the commit on that raises the version), a build that doesn't
run with `--dev` refuses to unlock, create, check, restore or start over a
database or to delete a backup before it touches a file (`kontofux-app`'s
`data_guard.rs`; no setting or environment variable changes that). The release
commit makes them equal; `release.py check --release` refuses anything else. After
such a change of the format, developers delete their `kontofux_dev`.

| Version | Written by | Frozen in | Migration |
|---------|------------|-----------|-----------|
| 1 | 0.0.1 | `schema/v1.rs` | `v1::migrate` → 2: `AccountType::Depot`, the depot fields of `AccountServices` (`holdings`, `depot_movements`: `BankDecides` until the bank's next report; `holdings_tan_required: false`) and `AccountLink.depot_synced_through` (`None`), `Account.reference` (`ReferenceChoice::Unset`), the counters `security` and `security_entry` (0) and the four depot collections (empty) are new; nothing else changes meaning. |
| 2 | 0.0.2 | `schema/v2.rs` | `v2::migrate` → 3: the counter `contact` (0), `contacts`, the address book (empty), `statement_records` (empty), the `extras` of ten types (none, but `READ_EARLIER_THROUGH` on accounts with bookings from a bank or a file, §9) and `AccountLink.backfill_due` (true) are new; nothing else changes. `v1::migrate` produces these types. |
| 3 | 0.0.4 | `schema/v3.rs` | `v3::migrate` → 4: `AccountGroup.show_total` (false), `AccountLink.statement_fetch` (no schedule, no attempt) and `AccountServices.statements_tan_required` (false until the bank's next report) are new; nothing else changes. `v2::migrate` produces these types (versions 1 and 2 reach 4 through it). |
| 4 | 0.0.7 | `schema/v4.rs` | `v4::migrate` → 5: `ConnectionKind::Plugin` and the `ImportFormat`s `Csv`, `Qif`, `Ofx` and `Spreadsheet` (appended, no stored value changes), `Account.same_as` (none), `AccountLink.source_start` (none), `TransactionProvenance.import_batch` (none), the counters `import_batch` and `import_profile` (0), `import_batches` and `import_profiles` (empty) and `plugins` (not allowed, nothing approved or trusted) are new; nothing else changes meaning, and no plugin runs after an update. `v3::migrate` produces these types (versions 1 to 3 reach 5 through it); the values are checked (dates, currencies, decimals, ISINs, …) by `v5`'s migration. `BankExtras` and `BackendState`'s opaque data are decoded as they are, `BankExtras` with the current type: its shapes may only change with a new version, which then freezes today's. |
| 5 | 0.0.8, 0.0.9 | `schema/v5.rs` | `v5::migrate` → 6: `Account.card_payment` (none), `AccountLink.extras` (none), `AccountServices.more` and `BankConnection.services` (nothing offered until the bank's next report), `ManualRecurring.earlier` and `ReportSettings.rejected_continuations` (empty), `held_orders` (empty: never read, not "none") and the kinds of `PaymentOrderKind` from `InternalTransfer` on (appended, no stored value changes) are new; nothing else changes meaning. `v4::migrate` produces these types (versions 1 to 4 reach 6 through it); the value checks are `v5`'s, and `BankExtras` is decoded with the current type, as in `v4`. |
| 6 | not released | — (current) | — |

Every format change follows this procedure:

1. Never edit or regenerate a released version's fixture.
2. Copy the current types into a frozen module `schema/vN.rs` (self-contained,
   `Deserialize` only, never edited again but for the type its migration
   produces). Value types with their own encoding are frozen as their wire
   form and checked by the migration; secrets are decoded straight into
   their wiping types.
3. Change `model.rs`, bump `CURRENT_VERSION` (or the envelope version for a
   layout change), write `vN::migrate` (pure, explicit field by field) and
   dispatch on the header's version in `schema::decode`. An older version
   migrates through every newer one.
4. Test the migration against the committed fixtures of every older version
   (`schema::tests::sample_database_v<N>_migrated` is what the version N
   fixture becomes), plus unit tests for edge cases; add the new version's sample
   fixture. The frozen module of the version before is retargeted to
   produce the newly frozen types, so every older version passes through
   each newer migration.
5. At runtime, keep a byte-identical backup of the original file before the
   migrated database is first saved, and never drop data silently: values
   that can't be represented are reported to the user. `storage` links the
   original to `<name>.v<N>.bak` (e.g. `database.kfxdb.v1.bak`) as soon as a
   migrated database opened (written before its first save where links are
   impossible). It is never overwritten (a later migration of the same file
   keeps the first copy; one of other contents gets the next free
   `<name>.v<N>-<k>.bak`) and, like every backup, not deleted when the
   password or the remembered PINs change (§4). The user sees it happen:
   unlocking reads the schema version from the header first and the
   password page says "Converting Database…" (`UnlockStage`); the session
   then saves the new format at once and tells once where the old file is
   (`Unlocked::converted`; if that save fails, the next unlock converts and
   tells again).
6. Update this document and `tests/fixtures/README.md`.

## 7. Saving model

- All persistence goes through the application-owned `Saver`
  (`kontofux-app/src/saver.rs`). Every change goes through
  `App::mutate` (`try_mutate` for changes that may be
  refused, `mutate_with_undo` for ones an "Undo" toast can revert): it applies
  the change, tells the saver and refreshes in every window only the views the
  change touched (`change.rs`: `Change` → sidebar, overview, transaction list,
  holdings, reports). A change that knows which transactions it added,
  edited or removed names them (`Change::on(ids)`, `Touched::Only`: a mark, a
  category, a transfer mark, an edit, a deletion), and the transaction list
  updates only their rows; any other change (`Touched::Any`: an import, a
  sync, an undo) reloads the list.
  Nothing else writes the session database, so no change can miss its save or
  its refresh.
- Tabs update only while shown: the Overview, Transactions, Holdings and
  Reports tabs keep what they must catch up with (a dirty flag;
  `row_list::Pending` for the transaction list: reload, relabel, or the
  rows of some ids) and catch up when they become visible. The Overview's
  totals and balance history come from one pass over the transactions
  (`Database::overview_figures`); its income, spending and the change of
  the balance come from the published report analysis
  (`Analysis::period_change`, queried on a worker).
- The session holds the database in an `Arc`; a change only counts a
  generation up, and a save reads the current version (an `Arc` clone) when it
  starts. A mutation copies the database (`Arc::make_mut`) while a save, a
  report analysis or an undo point still holds the previous version. That
  copy is cheap: the transaction history, by far the largest part, is a
  `Transactions` of one `Arc` per transaction, so a copy costs one pointer
  per transaction and a change copies only the transactions it changes
  (`Transactions::{make_mut, by_id_mut, filter_mut}`; there is deliberately
  no `iter_mut`). Measured with a generated history of 150,000 transactions
  (release build): copying the database took 30–80 ms and dropping a copy
  12 ms before, copying and changing one transaction now takes about 2 ms,
  dropping the copy under 1 ms. The other collections are bounded and small
  or hold few heap values per entry, so they are copied as they are. The
  stored format is unchanged (`Transactions` encodes like a
  `Vec<Transaction>`; the format guard's fixture decodes and encodes again to
  the same bytes).
- Undo (`mutate_with_undo`, `crate::undo::UndoState`, GTK-free and
  unit-tested): the newest undoable change keeps the version from before it
  while its toast shows. The next change drops that version (undoing would
  lose the later change), keeping only what is needed to answer "Can't undo:
  other changes were made since"; a change that offers no Undo toast
  (`try_mutate`, or `forget_undo` where none is shown) keeps none.
- A save starts once no further change came for 0.75 s (`SAVE_DELAY`), at
  the latest 3 s after the first unsaved change (`MAX_SAVE_DELAY`): a burst of
  edits (reviewing or categorising one transaction after another) is one
  save, not one per edit. At most one save runs at a time
  (on a worker thread); changes arriving meanwhile are coalesced — one
  follow-up save writes the newest version. What must not wait doesn't:
  `App::flush` saves at once and waits until the change is on disk (before
  a payment is sent, at a bank operation's checkpoint, after a password
  change); `App::hurry_save` saves at once without waiting (a window closing,
  which includes quitting, the database locking for any reason, including a
  suspend, and a bank operation's results). Either way follow-up saves then
  start at once too, until everything is on disk. The scheduling rules
  (`SaverState`: generations, the delay with the time passed in, waiters for
  `flush`, failures) are GTK-free and unit-tested.
- Nothing is lost when Kontofux quits, closes or locks normally: those wait
  for the save. The end of the desktop session (logging out, shutting down)
  closes no window: GTK announces it (`GtkApplication::query-end`) and then
  stops the main loop at once, whatever holds the application. So the
  announcement starts a due save, saves changes that failed to save once
  more, and inhibits the logout until that ended
  (`lifecycle::session_end_decision`, `App::session_ending`).
  If the session ends anyway, `shutdown` writes the newest version on the
  main thread (`App::shutdown`), after a running save and instead of
  any that hasn't started (`SaveGate`), so no older version can land last.
  An order on its way to the bank (a transfer, standing order or scheduled
  transfer sent, changed or deleted) inhibits the logout all along, whether
  its end was announced or not: from just before it is stored as `Sending`
  (`payment_dialog::send_order`), through the PIN, the payee check and the
  wait for a TAN or an approval, until its outcome is on disk, however it
  ended. One state machine (`lifecycle::SessionInhibition`) decides this
  together with the saves and keeps the single inhibitor, so nothing lies
  between the two, and it is given back when neither needs it; what sends an
  order takes the guard (`OrderHold`) as an argument. The helper gives up on
  a question nobody answers after 15 minutes, so a forgotten dialog doesn't
  hold up a logout for good, and a failed save doesn't at all. Reading from
  the bank inhibits nothing: it can be repeated. The user can log out anyway,
  and not every desktop offers inhibitors. The order is then cut off: it
  becomes `Unknown` at the next start and is never sent again by itself, but
  the user has to check with the bank. Suspending isn't inhibited: it may
  break the connection to the bank, with the same result.
  Only a crash, a kill or a power loss loses changes: at most those of the
  last 3 seconds (plus the time the save they were waiting for takes); what
  must survive one is flushed (payments, bank checkpoints) or saved at once
  (bank results).
- While a save is running or due the application is held
  (`Host::keep_alive`; GTK: `gio::Application::hold`), so the process
  can't exit with data in flight.
- Failures reveal an `AdwBanner` naming the cause (disk full, no permission,
  read-only, file replaced outside Kontofux) with "Try Again" until a later
  save succeeds; failed saves are retried with growing delays (5 s doubling to
  5 min), except when the file was replaced outside Kontofux.
- Closing a window (or `app.quit`, which closes all windows instead of stopping
  the main loop) starts a due save and waits for it like for a running one; if
  the newest changes failed to save, an alert offers Try Again / Close Without
  Saving / Cancel. The decisions are pure functions in `lifecycle.rs` with
  table tests.
- Locking (`App::request_lock`; the Lock action, inactivity
  (`kontofux-app/src/auto_lock.rs`), screen lock, suspend — the GNOME app's
  `auto_lock.rs`) waits for bank activity (an `UnlockHold`: of a running
  operation, or of a sync, payment or statement fetch) and the
  running save (a due one is started at once); changes that could not be
  saved are saved once more first, and if that fails too the lock is refused
  (an automatic one with a toast that stays until dismissed). It closes
  dialogs, clears every view, drops the session (key and decrypted data) and
  removes opened document copies.
- The plain settings file is written the same way off the main thread
  (`SettingsSaver`: one write at a time, newest settings next, app held
  meanwhile; a failure is logged and shown as a toast, and the settings apply
  for this run). `App::update_settings` changes the cached
  settings and submits them; Preferences and the flicker code size/speed use
  it.
- Files are written atomically (`fs_atomic.rs`): uniquely named temp file
  (pid + 64 random bits) in the same directory, fsync, rename (no-clobber
  creation: a rename that never replaces, else a hard link, else a rename
  checked just before; see "Portability"), directory fsync
  (a failure is reported); 0600 files. A directory the write creates is 0700
  from the start; an existing one is left as it is. Paths without a directory
  part are refused.
- An unreadable settings file is moved to `settings.xml.broken` before
  defaults are used; if it can't be read at all (I/O error), changed settings
  are not written in that run. Missing or unknown values fall back to their
  defaults one by one.

## 8. UI conventions (summary)

GTK4 + libadwaita widgets and HIG; long work (KDF, file parsing, saves) off the
main thread; all text (user, bank and helper data, file names,
translations) shown as plain text, never as Pango markup: libadwaita's rows,
toasts and banners are created only through `plain_text.rs`, which builds
them with `use-markup` off and sets a row's texts only afterwards (given to
the builder, a subtitle would still be parsed as markup while the row is
constructed), and the texts libadwaita always parses as markup (preferences
group titles and descriptions, preferences and status page descriptions) go
through its escaping setters. Tests in that module scan the crate's sources
and `.ui` files (rows and banners there have `use-markup` False) so new code
can't bypass it, and check the static `.ui` texts and their translations:
always-markup ones must parse, row texts must read the same as markup;
all user-facing strings via gettext, listed in `po/POTFILES.in` (a test checks
that every file with translatable strings is listed and that no translatable
literal uses a `\`-continued line, which xgettext would mangle), German in
`po/de.po`; amounts formatted via `Settings::format_money`. Negative amounts
and spending figures are red everywhere (`style::mark_negative`, the theme's
error colour; in charts `ChartStyle::negative`), never colour alone: the minus
sign or the figure's name says it too. A development (how something changed
compared to an earlier time or to what was paid for it: a gain or loss, total
income or spending of a complete period against the usual, a fixed cost's new
price, the Overview's change of the balance) is coloured by whether it is
better or worse, not by its sign: better in the theme's success colour
(`style::mark_development`, the only place setting `kontofux-better`), worse
red, no change, about as usual or nothing to compare with in the default
colour (`kontofux_app::development::Development`, whose constructors name the
kind of thing: `gain`, `income_change`, `spending_change`, `cost_change`).
Levels and flows (balances, bookings, income, sums, single categories, a
running period) are never coloured green. A development always shows its sign
or the words "more"/"less", and screen readers hear "gain" or "loss". The
app's few own style classes are in `style.rs` (theme colour variables only).

The transaction list (`transactions.rs`) is a `GtkListView` over
`row_model::RowModel`, a `GListModel` that holds no items: it makes one
when the view asks for a position, which it does only for the rows on
screen, so a long history costs no object per row. The rows and which of
them are shown live in `row_list::RowList` (GTK-free and tested): every row
of the selected accounts in display order (month and day headings, then
transactions; `transaction_rows.rs`), the transaction rows by id, what the
filter matches (ids, and counts per month and day for the headings), the
collapsed months, and the indices of the rows shown. A transaction row
shares the stored transaction (its `Arc`, see §7) and adds only the labels
the analysis gives it; since the database replaces the `Arc` of a
transaction it changes, `Arc::ptr_eq` tells whether a row still shows its
transaction. Every operation returns the splices that turn the rows the
list view has into the new ones (either all of the same size, or one), so
the scroll position, collapsed months and expanded rows survive:

- the rows of named transactions (see §7) are found by date (a binary
  search, then the day) and replaced in place; a deletion regroups the
  headings; a change that moves a row (its date, a new transaction) reloads;
- a reload (another account selection, any other change) rebuilds the rows
  of the selected accounts, keeping those that still show their transaction;
- a stricter search (a longer text, a filter switched on) looks only at the
  transactions that matched before (`transaction_rows::strictness`), and
  collapsing a month or switching filters is one pass over the rows in Rust.

The search looks in a folded text per transaction (`search_text.rs`:
fields one per line, whitespace runs one space, lower case) and in the
folded names of its category and transfer account, folded once per name
(`SharedName`). Building the texts of a long history takes a while, so it
never happens on the GTK thread when it can be avoided
(`search_warmup.rs`, GTK-free and tested): opening the search bar builds
the texts the rows lack on a worker thread, which hands them to the rows;
a search typed before they are there is held back (typing on replaces it)
and applied once they are; closing the search cancels a build and frees
the texts. A row relabelled by a new analysis keeps its transaction's
text. A reload while a search is applied (another account selection)
whose new rows lack more than a couple of thousand texts
(`search_warmup::defers_reload`) builds them on a worker first and then
reloads with them (`RowList::reload_with_search_texts`), the list showing
its rows until then; a change arriving meanwhile starts that reload anew
from the session.

Binding a row to a recycled widget while scrolling only sets texts made
once per row: the purpose summary, the amount in the number format, the
category's text and the accessible texts are cached on the row (`TransactionRow::{summary, texts}`,
made the first time it is shown) and the headings' dates per view;
widgets are built once per list item, details only on expansion, and
`unbind` lets go of the row. Nothing outside the list follows the scroll
position.

`GtkListView` asks for the widgets of about 200 rows as soon as it gets new
ones, whatever fits on the screen, and gives none of the old ones a new row
when all are replaced (the tab's first opening, another account, a search).
Building, styling and measuring those took nearly all of the time the tab
needed to open. So a row certainly below the screen waits
(`first_screen.rs`, GTK-free and tested): its list item holds an empty
widget of about its height, and the next frames build the rest from the top
down, 5 ms per frame (`State::build_waiting`), about a third of a second in
all; what is scrolled to meanwhile is built before the frame that shows it.
Only these rows wait, never one GTK asks for at another time, nor the list's
last: the Home, End and Page keys create the row they go to and give it the
keyboard focus at once, which an empty widget can't take (`RowModel` knows when
it announces a change, `State::may_wait`). Another account and another order
start at the list's top: the list view gets its model anew
(`State::replace_rows`). Scrolling it there instead, before the new rows are
laid out and have a height, could end at the list's end, and the rows on the
way couldn't wait. The widgets of a row are in a `row_stack::RowStack`, a
`GtkStack` that passes the focus GTK gives the list item on to the row it
shows, and lets go of it when the focus moves on in either direction; the list
item of a day's heading, which has nothing to focus, takes it itself, as the
arrow keys and Tab don't get past a row that can't. Another number format fills
in the rows on screen again instead of replacing them. Tooltips of widgets made
per row are set while the widget is invisible (`widgets::set_tooltip_of_new`):
for a visible one GTK asks the X server for the pointer each time. Measured on
X11 in a release build, from opening the tab for the first time to its first
frame being laid out: 25 ms instead of 485 ms with 1,000 transactions, 55 ms
instead of 540 ms with 150,000.

The rows read as a table (`row_columns.rs`, GTK-free and tested). Each is an
`AdwExpanderRow` with a single suffix, a box of columns that have the same
width in every row and keep it when they are empty: the category (with a
slot for the transfer icon), the amount with "Pending" under it, and the menu
button, followed by the row's own arrow; payee and purpose take the rest.
(A second suffix would go *before* the first, and one of its natural width
would move everything on its left.) The headings' texts start where the
payees do, and a month's chevron is in the arrows' column. A day's heading
ends with the balance at the end of that day, where the amounts end, in the
date's style and never red. The balances are kept beside the rows
(`State::balances`, from `Database::balances_per_day`): one new booking changes
those of many days, but only the headings on screen are filled in again. They
are computed once per change of the ledger or the selection
(`day_balances_dirty`), not for a search, a filter, a mark or a category. Widths are given
to the labels in characters, so they follow the font and text scaling; no
row is measured for them and no `GtkSizeGroup` ties recycled rows together.
The amount column fits the widest amount of the loaded accounts, which is
the least or greatest of its currency (`AmountRange`, kept by `RowList`), so
a reload formats two amounts per currency; it doesn't change with a search
or while scrolling. An `AdwBreakpointBin` around the list picks the
category's width, or in a narrow list puts it under the amount. Either
change sets the columns of the recycled rows once (`State::set_columns`).
With text larger than normal in the narrowest windows the menu button is
under the amount, too (`WidthClass::Tight`).

A `GtkListView` is as wide as the least width of its widest row, and neither
an `AdwBreakpointBin` nor a window with breakpoints is kept from getting
narrower than its content: what is too wide is cut off at its end, for every
row and without a sign. So nothing in a row may
need more than the narrowest window has. An expanded row's details are
`detail_row::detail_row`s: name, value and a note below each other, each as
wide as the row, and a button beside them or, where they don't fit in whole
lines, below them (`side_by_side.rs`). They wrap between words, inside one only
if it is wider than the row, and then without adding a hyphen, which in an IBAN
or a reference reads like a part of it. A wrapping label must not simply be put
at the end of an `AdwActionRow`: a `GtkBox` asks it for the width it needs *for
the row's height*, which for a row as high as two lines is half a line, however
much room there is. Figures at the end of a row (the Overview's lists and
the lines of its cards, the Holdings tab's positions and depot headings) are
in `side_by_side::in_whole_lines`, which asks for whole lines whatever the
height and claims their natural width, up to half the least window's row, as
the least it needs: the box asks a long title, too, for its width for the
row's height, and it would take nearly all of the row. So the title breaks
first. Tests check the least width of long values at every width class and
at larger text, and with `display_test::needless_breaks` that nothing
is broken that has room, in the details, the Holdings tab, Payment Orders and
the rows of the order review and the bank's questions. What can't fit (amounts in
millions at twice the text size in the least window) makes the list scroll
sideways.
The category's tooltip is made when asked for: set on every bind it cost
several times the rest of the bind.

A test runs a generated history through random edits, deletions, moves,
filters, collapsed months and orders and checks after each step that the
list equals one loaded from scratch and that the splices kept a copy of the
shown rows equal to them. Measured with 150,000 transactions (release
build, `row_list::tests::the_list_of_a_huge_history_changes_quickly`; the
earlier figures are only the Rust part of the old full refresh, without
the per-row objects and filter calls of GTK's models): marking one
transaction 1.5 ms (62 ms), deleting one 6 ms (54 ms), loading the list
47 ms (104 ms), one account and back to all 62 ms (116 ms), collapsing a
month 1 ms, a search letter that narrows to a few rows 0.3 ms (11 ms);
opening the search costs the GTK thread 7 ms and a worker 134 ms, after
which the first letter takes 10 ms (it took 272 ms with the texts built on
the GTK thread).

The Transactions tab keeps a selection for batch edits by transaction id
(`transaction_rows::RowSelection`, GTK-free and tested), not by list position,
so it survives every incremental refresh; rows bind by an O(1) lookup, and
filtering, collapsing or deleting prunes it in one pass (a batch edit never
reaches a hidden row). Each batch edit is one `mutate_with_undo` with a
one-pass `Database` method (`set_transactions_reviewed`,
`set_transactions_category`, `remove_transactions`). Its entry points are the
selection bar's actions, the menu of a transaction that is one of several
selected (`RowSelection::menu_acts_on_selection`: its menu button swaps in
`selection_menu`, the bar's `transactions.*` actions under a "3 Selected
Transactions" heading, each time it opens) and the keys
(`transactions::key_command`): a focused row handles them first, the tab's
root the rest, so they work with the focus anywhere on the tab except in a
text field or a popover (`focus_keeps_keys`); a selecting click moves the
focus to its row, as clicks on list items do.

A transaction's purpose is shown as the bank's lines, at display time only
(`purpose_text.rs`, GTK-free and tested): the stored text stays as sent,
because search, rules and the fingerprints read it. The pieces the adapter
joined with `\n` are lines, and inside a piece a run of two or more
whitespace characters is the padding of a fixed-width entry form, so a line
break; nothing is cut by position. The collapsed row shows the lines as one
paragraph of at most two lines (`purpose_summary`: a piece of exactly 27 or
35 characters ending inside a word continues in the next without a space),
the expanded row the lines themselves. The search compares texts with their
whitespace runs collapsed, the needle too, and also looks in the summary
where it differs from the purpose.

What an expanded transaction shows is decided in `transaction_details.rs`
(GTK-free and tested), in the order people look for it: the other side, what
the amount is made of, what the payment is for, its booking, the user's account
(only in a list of several accounts) and what in Kontofux it belongs to; the
payments of a batch; then the rows that offer a change (category, transfer,
recurring); then references, and technical codes last. Each
part is a function returning its rows, so a further value has its place. It
is read when a row is expanded, never on a bind. The payments of a batch and the
references and codes are `Section`s: an expander row each, whose rows are made
when it is opened (of a long batch the first 20, then 100 more each time
"Show More" is pressed, which gives the focus to the first one added). The list
view scrolls to its items only, so every row of the details and the sections
scrolls the list to itself when the keyboard focus goes into it
(`keep_in_view`). The details of a row on screen are read again after a change
that touched its transaction (and after a reload), and shown anew where they
differ: removing an order or editing an account may change them without
changing the row. A value longer than 4 KiB shows its first 4 KiB, cut at a
line or a space, and "Show More" adds 16 KiB at a time (`detail_row.rs`): a
label lays out its whole text on the main thread at each width. A row's
accessible description is its value, amount and note; a row without a title
is labelled by its value. The other side is "Recipient"
for money out and "Payer" for money in, but "Counterparty" for a returned or
reversed payment, whose statement names the parties of the original one
(`Transaction::is_return_or_reversal`: the reversal mark, a return reason, text
or originator, a German return code or an ISO return sub-family, the banking
library's rule), and for money in by a direct debit. Name, IBAN and BIC are the bank's (the IBAN also if another
source told it later, `LEARNED_IBAN`); what it left out comes
from the payment order the transaction booked (`payment_order_booked_by`, the
match made by `reconcile_payment_orders`, or what the transaction kept of it),
else, for a transfer between the user's accounts, from the other account, with
a note saying so. Neither counts if the bank names another IBAN. The same
(without the own accounts) fills in "Add Payee to Address Book…".

What the bank says beyond the fields (`extras`, §2) is in `bank_details.rs`
(GTK-free and tested). Amounts there have no sign and no colour, as they are no
movements of the account, except a payment of a batch that goes the other way
than the booking: it has its sign, and is red if that is "-". Where a list of
fees or interest has amounts that went to the account, each says "credited" or
"charged"; a rate of an account's interest conditions says whether it is for
a credit or a debit balance. A batch's total is "One of 12 payments" only where
the transaction is known to be one of them (`BOOKING_REFERENCE`, or a bank
reference Kontofux numbered with `#`): a booking as a whole may differ from it by a
fee. A payment of a batch without its amount shows the one the bank gives in
the account's currency (`SETTLEMENT_AMOUNT`, `COUNTER_VALUE`), else the
other; so does the transaction, whose settled amount in another currency is
the "Amount in Foreign Currency". Documents of kind `CREN` are credit notes,
and what the payer wrote with them (`NOTES` of `REMITTANCES`) is the "Note From
the Payer". The search and the collapsed row use the purpose the details show
(`Transaction::whole_purpose`), and the search also the IBANs they show
(`LEARNED_IBAN`, `ORDER_PAYEE_IBAN`). A time with an offset from UTC is shown in local time;
an account number or bank code is shown only where no IBAN is known, as plain
text, and fills in nothing. Stored, but not shown, as it repeats something or
only means something to the bank: the entry's own references and codes where the
payment has others (`BOOKING_REFERENCE`, `ENTRY_REFERENCE`,
`BOOKING_ISO_CODE`, `BOOKING_PROPRIETARY_CODE`, `DETAILS_MESSAGE_ID`), the
payment's bank reference, payment information id and raw proprietary code, the
code of a returned payment, clearing reference, originator id, card sequence
number, the times of the booking, the settlement between banks and a trade, who
bears and takes a fee and the tax on it, contract and time of an exchange rate,
issuer and recipient of an invoice, the address of the other side's bank, of
a payment of a batch its own references, return reason, BIC and the rest of
what it has beyond name, IBAN, amounts and purpose, and the lists that belong
to the payments of a batch (`NESTED`).

`depot_bank_details.rs` (GTK-free and tested) does the same for securities
accounts: in a position's detail, the group "From the Bank" has the accrued
interest, the value as the bank gives it (in the depot's currency where it
isn't a whole number of cents) and in other currencies, where the price is from, the parts of
the position that are blocked or otherwise apart with how and where they are
kept, and the security's terms; in an entry's dialog what the entry has no
field for (cash in another currency, why securities moved, the time of the
trade, the bank's note and price where the user has others). Only snapshots
from the bank have them. Stored, but not shown: the bank's codes for the
industry, the kind it holds the security in and the place in its depot, what a
statement says as a whole, and the positions and movements that don't count.
Payment Orders show the bank's identification and reference of an order and
its words about the payee check (not the exact state of an instant payment);
the Statements tab the bank's notes on the closing of the account and on its
terms, behind a button (not its advertisement, document id and file name).

The account sidebar is a `GtkListBox` of `AdwActionRow`s (a few dozen rows,
no virtualization needed): "All Accounts" and the groups at depth 0, the
accounts one fixed step deeper (`sidebar_layout.rs`, GTK-free and tested),
so every row's menu button sits in the same column. `accounts::SidebarRows`
keeps a key per row (place, name, menu entries, the currencies of a group's
total); a refresh with the same keys only updates balances, totals, tooltips
and badges in place, anything else rebuilds the list and gives the keyboard
focus back to the row that had it. A group's total
(`accounts::group_total_lines`, if its `show_total` is on) is
`Database::total_balances` of its accounts, as the Overview's total.

Accounts and groups are moved with their menus, Alt+Up and Alt+Down, and by
dragging. What a move does is decided by plain functions in
`kontofux-app`'s `sidebar_moves.rs`: `step_move` (one step), `drop_at` (the
drop at a height of the list, given the rows' places, and how it is marked:
a line in the gap above the row the item lands before, chosen by the result,
so that it stays put while the pointer crosses the gap, or the group row it
goes into; `None` where it changes nothing), `line_height` (the middle of
that gap), `scroll_speed` (near the list's edges).
`App::move_in_sidebar` does it as an undoable change (`Change::Sidebar` for
an order, `Change::Ledger` into another group) and gives the toast's text
and the announcement for screen readers. `sidebar_drag.rs` connects `drop_at`
with GTK: one drag source and one drop target on the list, none on its rows,
so that a refresh during a drag (a sync) neither ends it nor leaves a mark;
the line is a widget of its own in an overlay over the list (a row's border
or shadow would follow its rounded corners), and the list gets the scrolled
window's adjustment by hand, since the overlay is its parent;
the content is an id in a type of the program's own, which other programs
can't read or offer, and the database checks the move again.

Pages follow what the sidebar's selection holds (`depot_rows::ScopeContent`:
its depots in the sidebar's order, whether it has a cash account;
`depot_rows::Pages`, GTK-free and tested): securities accounts have Holdings,
a cash account Transactions and Reports (an empty group too), so a mixed group
or All Accounts with a depot has all five pages, Overview, Transactions,
Holdings, Reports and Statements, in this order; a page that disappears falls
back to the Overview. The
view switcher is in the header where that has room for the names of all pages
of the selection, else at the bottom: its breakpoint's width depends on their
number (`switcher_condition`), apart from the one that collapses the sidebar.
The Holdings tab
(`holdings_view.rs`) and the depot cards of the Overview
(`depot_overview.rs`) only show what `depot_rows.rs` computes from the
database (`Database::depot_position`, `depot_position_history`,
`depot_dividends`): rows, texts, accessible labels, price age, header
figures, the distribution by security type. Positions and movements are
virtualized `GtkListView`s like the transaction list, updated only while
the tab is visible. Their rows are `AdwActionRow`s, which can't take the
keyboard focus outside a `GtkListBox` (but stop Tab and the arrow keys when
asked to), so the list item around a row or a month's heading has the focus
and the accessible label, and Enter, Space and a click activate it; only the
headings of the closed positions and of a depot have buttons with a focus of
their own. Like the
transaction list, the tab fits the narrowest window with large text: figures,
the controls above the lists and the buttons in a position's detail go below
each other, long button labels wrap, the security type chosen is shortened, a
gain breaks between its amount and its percentage, as the last resort an
amount before its currency, and a list or a detail whose amounts still don't
fit scrolls sideways. When the dialog of an entry opened from the Movements
list closes, the entry gets the keyboard focus back, or its neighbour if it was
deleted: the change replaced the list item libadwaita would give it to. A
position's detail is an `AdwNavigationView` page inside the tab, built once
and refilled, that lists the newest 100 entries itself and the rest on the
Movements list (filtered to the security).
The tab shows every depot of the selection (`depot_rows::DepotPage`, one per
depot): one exactly as its own page; several with their sums in the header
(`combined_summary`) and each depot's positions under a heading with its
value, gain, old prices and its own "+" menu (`holdings_items_by_depot`), not
merged by security: a security held in two depots is two rows, each opening
the detail and entries of its depot (rows, details and entries are named by
depot and security, the menus' actions carry the depot). Sorting works inside
each depot; with a security type chosen, a depot without one is left out and
a heading sums what is under it. The closed positions of all depots follow
under one heading, the movements of all of them are one list, both naming the
depot. A heading's "+" button has its keyboard focus and describes it for
screen readers (`RowStack::set_focus_target`: a row off the screen isn't
mapped and passes no focus on by itself).
Unknown figures are "—", never partial sums presented as the whole: the
header's gains leave out the positions whose gain isn't known and say so;
sums of several depots are "—" where one of theirs is unknown or their
currencies differ.
What the user changes there (an entry opened or added, a mismatch
action, Add Security, Update Prices, older movements, a security's type)
goes to the window as a `holdings_view::HoldingsAction` and from there to
the dialogs of `depot_dialogs.rs`, whose decisions are GTK-free in
`depot_edit.rs`: the entry dialog's rows, what of a bank entry is locked
(its security, kind, dates, quantity and a settlement the bank reported;
`Database::update_security_entry` refuses the rest anyway), the settlement
computed from quantity, price, fees and taxes (`calc::trade_settlement`,
half away from zero to the cent, overridable), validation with the row to
fix, the "+" menu per depot, the mismatch actions with their prefill
(`Database::missing_entry_date`, `suggested_split`,
`bank_average_estimate`) and the duplicate hint. A split that doesn't
divide every lot exactly is refused when it is entered (`DepotError::
InexactSplit`), so a position's FIFO stays computable. An account's type
changes through `Database::set_account_type` (`depot::account_type_change`:
to a securities account only without transactions, away from one only
without depot data), which the account dialog applies to the choices it
offers.

The charts over time (the balance chart of the Overview and the Holdings
tab, the Reports tab's income and spending and category trend charts) pan
horizontally without a `GtkScrolledWindow`, whose scroll controller would
swallow the vertical scrolling the page needs (`chart_pan.rs`): the plot is
as wide as its space, a `ChartPan` keeps an own adjustment (upper = content
width, page = allocated width) that the draw functions translate by, clicks
and tooltips add the offset, and a `GtkScrollbar` below the plot shows it
while there is something to pan. Its scroll controller pans on horizontal
scrolling and Shift+wheel and lets everything else through to the page
(`route_scroll`, pure and tested; a touchpad gesture keeps the axis it
started with), over the plot and over the scrollbar, whose own scroll
handling, which would take vertical scrolling too, is turned off. The balance charts follow the newest data until the user
pans away (`ChartPan::follow_end`), the period charts bring the selected
period into view (`ChartPan::reveal`), also before the first layout.

The UI language is applied once, at startup (`i18n::init` in `main`, before
any thread exists): gettext selects the catalog through the `LANGUAGE`
environment variable, and changing the environment of a running,
multi-threaded process is undefined behaviour. A language chosen in
Preferences is saved and takes effect after a restart; the Preferences
window says so.

### Dates

One module shows and reads every date: `kontofux_app::dates`. A test
(`dates/guard.rs`) scans the sources of kontofux-app and the GNOME app for dates
written, read or picked by hand.

- **In numbers** (`format_date`, `format_timestamp`, `format_moment`): one of
  five `DateStyle`s (`dates/numeric.rs`, pure functions of the style). Which
  one: the user's (`Settings::date_style`, `date-style` in `settings.xml`,
  absent for the system's; added in 0.0.9, older versions ignore it), else the
  system's, else the language's (the msgid `{year}-{month}-{day}`).
- **The system's** (`dates::system_style`, `dates/system.rs`): `i18n::init` has
  GLib write a sample day with `%x` in `LC_TIME`'s locale; its order and
  separator give the style. Without the locale's data the locale's name
  decides, by a table that a test compares with the installed locales. A Flatpak
  runtime only has the locales of the installed languages (`flatpak config`,
  by default those the system's `LANG` and `LC_*` name): for others the C
  library would write 12/28/26 as in its "C" locale, which is therefore never
  asked, and set none of the categories, which is why `i18n::init` then sets
  each by itself. German dates have dots in every country (the C library has
  2026-12-28 for Austria, Belgium and Luxembourg).
- **With the month's name** (`format_long_date`, `format_month`, …) in the
  language of the texts, whatever the style. Accessible texts use it:
  `dates::in_words` replaces the dates in a text, `IbanText::spoken` and
  `plain_text::action_row` do it for labels.
- **Typed** (`dates::parse`): the year first, or `31.12.2026`, in every style;
  with `/` or `-` and the year last only in the style's order, else refused.
- **Fields** are `date_row::DateRow` in the GNOME app (an `AdwEntryRow` with a
  calendar and a note below), whose rules are `kontofux_app::date_row`. It keeps
  the day it read while the text was typed (`Entered`), so another style shows
  the same day (`restyle_all`) and never reads a date anew; only a text that was
  none is read again. `read()` gives a date, none for an empty row, or the
  problem: an unreadable date is never taken for none, which for a transfer
  would mean "at once". Where the row adjusts what is entered (`set_adjust`, a
  standing order's execution days), `read()` first says so once: the form never
  goes on with another day than the user typed without a word. When the rule
  changes (`readjust`), the day typed is adjusted anew, not the one it was
  changed to, and another result is said again.

The style is one value of the process, like the translator, set by `App::new`
and `App::update_settings` before observers refresh their views: texts are made
in some hundred places, also on worker threads. Nothing for machines uses it:
the database, `settings.xml`, the helper's protocol, FinTS, import profiles,
plugins, file names, fingerprints, logs. The crates that make those don't depend
on kontofux-app, and `tests/date_style.rs` compares what they write with each
style.

### Leaving a text field

GTK leaves the keyboard focus, with its frame and cursor, in a text field when
an empty area is clicked. `unfocus::install`, one gesture on the window, takes
it away then, for every page and every dialog in the window; no field does
anything for it, and each learns of it as of any other loss of the focus. The
gesture comes after everything else that takes a click and claims none, so no
click does less than before. The focus goes to the navigation page or dialog the
field is in (else to nothing), so that Escape and Tab work on from there.

## 9. Online banking

Online banking runs on Kontofux's own FinTS library, kontofux-fints
(`../kontofux-fints`), behind a backend-neutral layer so that the library
could be replaced again (§10). Only the adapter `kontofux-banking-fints`
knows the library; it uses the library's stable application API alone
(tier 1 of its `docs/API.md`: `kontofux-fints-banking`, `-http`,
`-formats`; `kontofux-fints-testkit` as dev-dependency), and a text test
(`tests/tier.rs`) refuses any path into the library's core crate.

### Components

```
kontofux-gnome (dialogs: BankShell)
   │
kontofux-app ──protocol──► kontofux-bank-helper (one process per operation, sandboxed)
   │      │                       │ composition root: FintsBackend + HttpsConnector
   │      │                       │ (dev mode, --demo-offline: kontofux-banking-demo)
   │      ▼                       ▼
   │  kontofux-banking-app    kontofux-banking-fints ──► kontofux-fints-banking (facade, blocking)
   │   (plan/apply on DB)     (the only crate naming      kontofux-fints-http   (rustls, platform verifier)
   │      │                    the library)               kontofux-fints-formats (camt/MT94x readers)
   ▼      ▼                       │
kontofux-banking ◄──implements────┘   (BankBackend, Operation, protocol, service, client)
   │
   ▼
kontofux-model (BackendId, ConnectionKind, BackendState, AccountServices, TrackedOrder, …)
```

- **kontofux-banking** (neutral): the `BankBackend` trait (capabilities,
  setup, account data, statements, file import, `prepare_order`,
  `submit_order`, listings of standing orders, scheduled transfers and direct
  debits to return; anything
  not implemented reports `Unsupported`); neutral DTOs (`types.rs`,
  `orders/`, `held.rs`: exact `Money`, `Date`s, opaque `backend_ref`s);
  Kontofux's prompt model (`prompt.rs`); the `Operation` a backend works
  through (prompts, events, state, checkpoints, cancellation); the protocol
  (`protocol.rs`, `framing.rs`, `validate.rs`), the service loop
  (`service.rs`) and the client session (`client.rs`); flicker codes
  (`hhd`), TAN image decoding for the helper (`image`, feature `decode`),
  log forwarding.
- **kontofux-banking-app** (app side, on the database): sync planning and
  results (`sync`), the lists of held orders that come along
  (`held_orders`), payments and orders on held orders (`payments`), the
  backend's tracked orders (`orders`), statements (`statements`), imported
  files (`import`), login states (`login_states`), account services
  (`services`), remembered PINs (`remembered_pin`), what a finished
  request changes (`finished`). Pure where possible, tested without a
  helper.
- **kontofux-banking-fints** (adapter): the login's record as its
  `BackendState` (`store.rs`), access and transport (`access.rs`),
  references (`identity.rs`, `held_ref.rs`), the PIN (`credentials.rs`),
  challenges ↔ prompts (`challenge/`), one operation on a login
  (`login.rs`), setup and bank directory (`setup.rs`, `directory.rs`),
  reading (`read.rs`), the mapping of statements for sync and files
  (`mapping/`), e-statements (`documents.rs`), file import (`import.rs`),
  held orders (`listed.rs`), orders (`orders/`), the order record
  (`tracked.rs`), what the bank offers per account (`services.rs`), errors
  (`errors.rs`), dev mode's demo bank (`demo.rs`).
- **kontofux-bank-helper**: the helper executable, the composition root.
- **kontofux-app**: runs bank operations, for every app alike:
  `bank_service::BankService` (`bank_service/driver.rs`) starts the helper
  of each request (through a `HelperLauncher`, `kontofux-platform`'s in the
  app), drives the protocol, keeps the PIN keeper, the capabilities and
  bank lookups of the run, the sandbox verdict, checkpoints and the end of
  a request (backend state, report and the caller's outcome in one change),
  and decides what the user is asked, shown and told; the progress and
  when it shows (`bank_service/progress.rs`, `ProgressScope` for a series).
  Besides, what that decides and says without running anything: the
  failures and their texts, the sandbox verdict and the helper's
  environment, mode and arguments (`bank_service.rs`), what the questions
  say (`bank_prompts.rs`), the progress texts and `ProgressGate`
  (`bank_progress.rs`), the synchronization's report (`bank_sync.rs`).
- **The shell's part, `BankShell`** (`bank_service/shell.rs`, implemented
  once per app; called on the UI thread with owned values, answers as
  futures): `ask(id, question)` asks a `Question` (the backend's `Prompt`
  with the app's own `OrderContext`, `PinContext` and the "Remember PIN"
  offer) and returns a `Reply` (a PIN or TAN only as the wiped `Secret`;
  declined if nobody can be asked); `withdraw(id)` closes a question that
  became moot; `progress_view` makes the progress dialog of an operation
  or series (`ProgressView`: present, close, a new run, subtitle,
  cancelling, log lines; its Cancel calls `ProgressCancel`); `tell` shows a
  `BankNotice` (reduced protection, the bank's messages, a deleted stored
  PIN, reconciled payment orders) and resolves once it is closed;
  `operation_finished` lets what waited for the operation go on.
- **kontofux-platform**: starting the helper (`helper`): the process, its
  pipes and the threads that read and write them.
- **kontofux-gnome**: the `BankShell` (`GtkBankShell` in
  `bank_service.rs`) with the existing dialogs: questions
  (`bank_prompts.rs`: PIN with `AdwAlertDialog` + `GtkPasswordEntry`,
  worded by Kontofux and naming the connection from the app's data, the
  backend's text below; TAN dialogs per challenge kind with the flicker
  renderer (`flicker.rs`) and the TAN image view (`tan_image.rs`); the
  approval dialog; the payee check), the progress dialog with Cancel
  (`bank_progress.rs`; `kontofux-app`'s words the backend's typed reports),
  the bank's messages after an operation, the toasts, and the
  troubleshooting information in About → Troubleshooting (the banking
  library's version from the cached `Capabilities` and the helper's last
  sandbox report, `BankService::debug_info`).

### Bank helper process

The banking backend runs in a separate executable, `kontofux-bank-helper`,
installed to `<prefix>/libexec` (Flatpak: `/app/libexec`); the app gets its
path at compile time from Meson (`KONTOFUX_BANK_HELPER`,
`config::BANK_HELPER`). Rationale: the GUI process holds the decrypted
database, the data key and remembered PINs, while the helper parses
untrusted bank data and files (FinTS, camt/MT94x, images) and runs TLS,
whose crypto (aws-lc) is C — a bug there must not reach the database; a
panic, hang or memory blow-up costs one operation, not the app; the
library's transport is blocking, so a stuck operation can still be killed;
and the app never links rustls, aws-lc or the library. The price is the
protocol and that a challenge can't outlive its operation (see
"Challenges").

- **One helper per operation.** `BankService::run` starts the helper with
  `kontofux_platform::helper::start` (stdin/stdout/stderr pipes) for each
  request and ends it afterwards, so no library state survives between operations and a hung
  helper only affects its own operation. Arguments (strict):
  `--protocol <version>`, then `--offline` for a request that never talks
  to the bank (`Request::contacts_bank`: capabilities, setup steps without
  bank contact, prepare, import, lookup) or `--connect-port <port>` (the
  bank server's port), and in dev mode `--demo-bank <CA file>`; for the
  demo database's offline demo connection `--demo-offline` alone (see "Dev
  mode: the offline demo bank"). The helper derives no paths and writes no
  files: the backend's state travels in the protocol and lives in the
  database.
- **Descriptors.** The app's launcher gives the helper exactly three
  descriptors: its pipes become 0, 1 and 2, and in the child, before the
  exec, every descriptor from 3 up is marked close-on-exec
  (`close_range(CLOSE_RANGE_CLOEXEC)`, else `fcntl` one by one up to the
  higher of the soft and hard limit of open files, at most 2^20: a higher
  descriptor is open only if a limit was lowered after it was opened,
  which the app never does), so nothing the app opened reaches the helper
  even without that flag (GLib's spawn closed them). The helper itself closes every inherited descriptor from
  3 up as its first action, which stays the guarantee. Then the helper
  moves its stdin, stdout and stderr to new close-on-exec descriptors (protocol in, protocol out,
  log) and points 0, 1 and 2 at `/dev/null`, so nothing the library prints
  can corrupt the protocol stream. The helper refuses to run on a terminal.
- **Helper threads.** The main thread owns the backend and runs one
  operation at a time. A reader thread decodes and validates frames; on
  `Cancel` (or a lost client) it marks the operation cancelled and calls the
  hook the backend registered (`Operation::on_cancel`: the adapter cancels
  the library's cancel token, which interrupts a blocking call), answers a
  request arriving during an operation with `Busy`, and forwards answers to
  the waiting prompt.
- **App side.** `kontofux-app`'s `BankService` runs everything on the UI
  thread, through the shell's `Host` (GTK: the main loop; its timers for
  the deadlines, keeping the process alive while a helper runs); no
  blocking calls. The helper's log is handled when the UI thread is idle.
  The launcher's threads do
  the blocking work: a writer thread writes the queued frames in order (and
  closes the pipe after them), a reader thread per output pipe hands chunks
  of up to 64 KiB to the main loop through a bounded channel (a helper that
  writes faster than the app reads waits on its pipe), and a waiter thread
  notices the helper's end and reaps it only while no kill can run, so a
  kill never reaches a process that got its id. Frames and chunks are wiped
  when dropped.
  Questions are asked through the shell's `BankShell` (GTK:
  `AdwAlertDialog`s); a question that expires or outlives its operation is
  withdrawn. Progress appears in a dialog after a short delay (not
  for quick queries), but never on top of what the user has to deal with:
  while a question, a notice between the operations of a series or the
  window's "Cancel the Bank Operation?" question is open, it waits until
  that is closed (`BankService::hold_progress`); a question asked while it
  shows opens on top of it. One owner (`ProgressDisplay` in
  `kontofux-app`'s `bank_service/progress.rs`) presents and closes it.
  Cancel sends `Cancel`; if the helper hasn't finished
  10 s later it is killed. Closing a window during an operation asks first
  ("Cancel the Bank Operation?"), except for quick queries (capabilities),
  which are just stopped.
- **Sandbox.** The app starts the helper with an allow-listed environment
  (no `HOME`, `XDG_RUNTIME_DIR` or `P11_KIT_SERVER_ADDRESS`), `/` as
  working directory and the signals the app may have ignored (`SIGHUP`,
  `SIGINT`, `SIGTERM`, `SIGCHLD`) at their default action; the signal mask
  is empty. Before reading its first request the helper closes
  inherited descriptors, starts its own session, becomes non-dumpable with
  no new privileges, no core dumps and resource limits, exits when a
  trust-store override (`SSL_CERT_FILE`, `SSL_CERT_DIR`) is set, restricts
  the file system with Landlock (readable only an allow list: system
  libraries, resolver configuration, trust stores, `/dev/urandom`; writable
  nothing but `/dev/null`; TCP only to the bank server's port and 53, in
  dev mode only the demo bank's port, offline to none; signals and abstract
  sockets scoped) and installs a seccomp filter refusing e.g. `execve`,
  `fork`, `ptrace`, `io_uring`, every `socket()` offline, Unix sockets
  (where name resolution doesn't need them) and path-based
  `chmod`/`truncate`. It reports what applied in `Ready`
  (`kontofux_banking::sandbox::SandboxReport`); the app refuses to run an
  operation in a helper with neither Landlock nor seccomp, tells the user
  once per run when protection is reduced, and shows the details in About →
  Troubleshooting. `KONTOFUX_BANK_HELPER_SANDBOX=off` turns Landlock and
  seccomp off for troubleshooting. Details and reasoning:
  `docs/threat-model.md` §6.
- **TLS.** The adapter's `HttpsConnector` over the library's
  `HttpsTransport` (`kontofux-fints-http`, rustls) with the platform
  verifier and the system's trusted certificates (dev mode: only the demo
  bank's), user agent `Kontofux/<version>`, the library's timeouts, no
  proxy, no redirects; never "accept anyway".
- **Logging.** The helper logs one line per record to its log channel
  (`log_forward::encode_record`, filtered with the same `LogFilter` and
  `KONTOFUX_LOG` as the app); the app parses the lines and logs them under
  their original targets, so its own filter applies again. Other output on
  that channel (e.g. a dynamic loader error) is logged as a sanitised
  warning. The bank dialogue appears only as the library's redacted trace
  (§11).

### Protocol

`kontofux-banking::protocol`, version `PROTOCOL_VERSION` (54). App and helper
come from the same build; any change to a message type bumps the version.
The protocol has no compatibility paths (both are installed together);
stored data has (§6).

- **Framing**: `u32` little-endian length + payload; length 0 or above
  64 MiB is refused before allocating. Only messages whose size is a byte
  string (`Request`, `State`, `Statement`) may exceed 8 MiB; a larger frame
  of anything else is refused before decoding (it would decode into many
  times its size). Payloads are postcard (which takes strings and byte
  strings from the payload itself and never preallocates for a claimed
  length the payload can't back, so decoding allocates in proportion to the
  bytes received), must be consumed exactly, and are validated (`Validate`:
  string lengths, list sizes, dates, currencies, image sizes, prompt
  limits, shown text plain (`display`), …) on receipt *and* before sending.
  Both sides treat the peer as untrusted. Buffers holding frames are
  zeroizing (answers carry PINs/TANs).
- **Handshake**: the client's first frame is `KFXBANK\0` + version; the
  service replies with its version and accepted/refused (fixed layout,
  independent of postcard, so mismatched builds still understand the
  refusal), then sends `Ready { backend }`. No handshake within 30 s → the
  service exits.
- **Session**: `ClientMessage::{Request, Answer, Cancel, Shutdown,
  CheckpointDone}`, `ServiceMessage::{Ready, Event, Prompt, PromptClosed,
  Statement, Response, State, Transactions, DepotMovements, Checkpoint,
  LoginReport, HeldOrders}`.
  Request and prompt ids strictly increase; one request at a time. A
  request carries the state of its own login only (`Request::state_login`:
  none, an existing login, or a new one for `CreateLogin`) and, for an
  existing login, the tracked orders the app has settled (`settled`, ≤ 256).
  The transactions of an account data or import response travel ahead of
  it as `Transactions { account, transactions }` batches (≤ 10 000 and about
  4 MiB each), which `ClientSession` appends in order (≤ 200 000 per
  response, ≤ 100 000 per account), so a first sync of a busy account never
  has to fit one 8 MiB frame. A table read from an imported file travels
  the same way (`TableRows`, ≤ 10 000 rows per frame, counted against the
  table's bounds as they arrive, accepted only during an `ImportFile`).
  A depot's movements travel the same way
  (`DepotMovements`, ≤ 5 000 per frame, ≤ 20 000 per response); its
  holdings stay in the response (≤ 5 000 positions per depot, ≤ 10 000 per
  response: with names ≤ 256 and type codes ≤ 35 bytes and at most four
  market values they fit its frame). The orders a bank holds travel the same
  way too (`HeldOrders`), both those of a list the user asked for, whose
  references (≤ 16 KiB each) alone can be larger than a frame, and those of a
  sync (≤ 1 000 per list, ≤ 10 000 per response, without references: one there
  refuses the response). Depot data is validated like the
  rest: decimals with at most 18 places and never an `i64::MIN` mantissa,
  ISIN (check digit) and WKN checked when decoded, currencies, a movement's
  text ≤ 1 KiB, at least one date per movement, ranges that lie within the
  one asked for; a violation refuses the whole response.
  What a bank says beyond the fields travels as `BankExtras` (§2) of a
  transaction, security, position, holdings, movement, document or order
  result, as an account's `balance_details`, and as `RemoteStatement { day,
  extras }` of the statements read (≤ 5 000 per account, ≤ 10 000 per
  response). `BankExtras::check` (`kontofux-model`) admits only keys the table
  has, with their shape and where they belong: no blank text, no NUL, ≤ 1 KiB
  (notes and purposes 16 KiB, what a bank must tell with an account statement
  128 KiB), ≤ 1 000 records per list, ≤ 256 values per set and record,
  ≤ 512 KiB per set. Those of transactions and movements travel with them
  (≤ 64 MiB per response, counted by `ClientSession` as they arrive), the
  others in the response (≤ 3 MiB, so it fits its frame with the most
  positions). The limits are the protocol's, not the database's, and no
  bank's data fails a sync: the adapter stays below them, leaves out what
  is too much and says how much that was. Of a statement's set the lists of
  entries that are no bookings take a quarter each (information, unusable),
  their unreadable texts an eighth, the other lists and what is nested in
  entries an eighth each, leaving room for the plain values; where those
  need more, the entries are left out and counted (`RECORDS_LEFT_OUT`), and
  a set still beyond 512 KiB is left out (`Budget`). A prompt waits up to 15 minutes, then
  `PromptClosed` and the operation fails with `TimedOut`; the backend also
  closes a prompt it no longer needs (an approval the bank has). An answer
  that doesn't fit its prompt, an answer to a prompt never sent, decreasing
  ids or undecodable frames end the session. `client::ClientSession` checks
  the service's side the same way (messages for the running request only,
  prompt ids increasing, every `State` held to the request's login by
  `protocol::StateGuard`) and holds prompts to what an honest service does:
  one open at a time, none during requests that never ask the user
  (`Request::may_prompt`), a payee check only while an order is sent
  (`Request::sends_order`), a PIN prompt or `PinChecked` naming only the
  request's own login, a credential prompt (`Prompt::Credential`, answered
  with `Answer::Credential` of at most `MAX_CREDENTIAL_LEN`, 8 KiB; every
  other secret stays at 1 KiB) only during a plugin's request and for its
  own login, a plugin's answer naming a login only if it is exactly the
  request's (its plugin, signer, settings and the reference the app chose,
  `Request::expected_plugin_login`; the service's dispatch refuses another
  too), checkpoints only for requests that may checkpoint
  (`Request::may_checkpoint`: submitting an order, fetching statements, also
  along with a sync),
  and a `LoginReport` at most once, just before the response, only for an
  existing login.
- **Backend state and checkpoints**: see "Backend state per login".
- **Client info**: every `Request` carries `ClientInfo` (the app version
  cut to FinTS's 5 characters, `fints::product_version`). The FinTS product
  registration is not part of it: it is built into the bank helper
  (`kontofux-banking-fints`' `build.rs` and `registration.rs`, from the
  git-ignored file `fints-product-id`, docs/building.md), so the app never
  holds it. `Connector::registration` gives it: the built-in one for real
  banks, the demo bank's `DEMO_PRODUCT_ID` in dev mode. A build without one
  fails before any contact with `BankErrorKind::ProductNotRegistered`, which
  the UI explains ("This build of Kontofux has no FinTS registration").
  The number is never logged or shown: the library redacts it in its
  `Debug` and traces, and the adapter scrubs it from bank texts it passes
  on or logs (error messages, challenge texts, bank messages, payee check
  notices, the bank trace).
- **Errors**: `BankError { kind, problem, detail, bank_message }`; the UI
  shows a translated message per kind (`Cancelled`, `TimedOut`, `Network`,
  `Security`, `BadCredentials`, `AccessBlocked`, `ProductNotRegistered`,
  `TanMethodRequired`, `LoginDataChanged`, `Rejected`, `OrdersUnsettled`,
  `Stale`, `NotSaved`, …) plus, if present, what the bank said
  (`bank_message`: untrusted plain text, not logged). `problem`
  (`RequestProblem`) says what to change in a request the backend refused
  (a character not accepted at a position, a date outside the bank's
  window, a part of a standing order the bank won't change, an unknown file
  format). `detail` (English, no secrets, no bank data: the failure and the
  bank's return codes, never its text, which can name accounts, payees or
  amounts) goes to the log.

### Backend state per login

The library keeps one *record* per login: its state (bank and user
parameters, system id, accounts), a pending challenge and the write-ahead
intents of orders, replaced as a whole with compare-and-swap on a
generation. Kontofux implements the library's `Store` over the protocol
(`store.rs`): the record is the login's `BackendState` in the encrypted
database (`format` 1, `data` = postcard `(generation, record)`, ≤ 32 MiB),
loaded from the request and handed to the app with every write. The
database is the only place for bank data at rest; the helper keeps nothing.

- **State frames.** The service sends `State` whenever it changed — several
  times per request, also when the operation fails or its response is
  replaced by an error; each replaces the previous one. The app stores the
  latest with the response (`Database::set_backend_state` + saver).
- **Checkpoints.** The library says per write whether it must be durable
  before it goes on (`Durability::Required`: the intent of an order before
  it leaves, settling orders, discarding a challenge). During a request that
  may checkpoint, such a write goes out as `State` + `Checkpoint { id }`;
  the app stores everything received so far (state, statements), waits for
  `App::flush` and answers `CheckpointDone { id, stored }`
  (`Operation::checkpoint`; ids increasing, ≤ 256 per request, 60 s timeout
  → not stored). If it wasn't stored, the write fails with `NotSaved` and
  the library sends nothing; the operation hands the *old* record back, so
  a response never carries a record whose write was refused. Reading
  requests that bring no documents can't checkpoint: their required writes (settlements, discarded
  challenges) go with the response, because the library reports them again
  after a crash and reading requests never carry an order's intent — a
  deliberate narrowing of the library's store contract. The status
  requests of a decoupled approval need no checkpoint: the library writes
  their intent best effort, because until it is stored the record holds
  the approval (or the order's intent), and an approval given up becomes
  an order in doubt (library ARCHITECTURE §11.1, row 9a). So an approval
  may take as many status requests as the bank allows, and no checkpoint
  ever comes while a prompt is open (the client and the operation refuse
  one).
- **Logins.** A login's `backend_ref` (`identity.rs`: prefix `f1.`,
  base64url of the library's access id) must decode to the access the
  connection's settings describe; an account's reference resolves to
  exactly one account the bank lists (IBAN where both sides have one, else
  the national number), else `NotFound` (fail closed). Removing a login is
  deleting its state in the app (no bank contact): removing a connection
  removes it (`Database::remove_bank_connection`), an assistant closed early
  removes the state of the login it created, and states no connection
  refers to are removed on unlock (`login_states::remove_unused`). The app
  refuses to store a new login's state over a login a connection uses
  (`InvalidState`).
- **Leftovers.** A challenge left in the record (the helper ended during
  it) is discarded before anything else when an operation opens the login
  (`login.rs`): an order whose approval was pending becomes an order in
  doubt (see "Tracked orders").
- **Login report.** Every request on an existing login ends with
  `LoginReport { accounts: [AccountServicesReport], tracked_orders }`: what
  the bank offers each account and the record's open orders. The app keeps
  the services with the account links (`AccountLink::services`,
  `Database::set_link_services`, matched like linking) and reconciles the
  orders.

### Challenges

The library returns challenges as values; the adapter's `challenge::Session`
drives the library's step loop within the operation (a resumed challenge
needs the PIN and the open dialog, so challenges never cross helper runs)
and maps each challenge to one of Kontofux's prompts. A challenge kind the
adapter doesn't know is cancelled. `Capabilities::tan_kinds` reports which
kinds the backend presents.

- **PIN** (`credentials.rs`): asked once per operation, lazily before the
  first bank call, its prompt always naming the login. `PinChecked {
  accepted: true }` follows the first answer to a signed message, `false` a
  wrong PIN or a locked login (also one reported later in the operation, or
  inside an order in doubt, or with the bank's list of pending transactions,
  whose failure is no error of its call; not for new login data, 3072). A refused PIN is
  erased and never sent again; the operation fails (`BadCredentials`) and
  the user starts it again.
- **`Prompt::Tan` with a `TanChallenge`** — the UI shows its own heading and
  instructions per kind, the bank's text below (plain, selectable), the TAN
  medium, a payee check result that needs no confirmation, and a TAN entry.
  How a challenge is shown is decided from its data, never from the
  method's name: a photoTAN container → `Image`; other HHD_UC (or HHD 1.3
  `CHLGUC` data in the text) → `Flicker` with the parts for manual entry as
  the alternative (HHD allows both and the parameters don't say which
  generator the user has); no data → `ChipTanManual` for a chipTAN class
  (`HHD`, `HHDOPT1`, `HHDUC` of the method's presentation), else `Text`.
  - `Text` (smsTAN, pushTAN with TAN entry, anything unknown): the text is
    the challenge.
  - `ChipTanManual { code }`: start code and details are typed into the TAN
    generator. With a code the UI lists them; without, the bank's text is
    shown prominently.
  - `Flicker { code }`: chipTAN optical. `code` is the encoded flicker
    payload in hex (`LC LS [control bytes] start code (LDE DE)… Luhn XOR`),
    built from the bank's raw HHD_UC. `kontofux_banking::hhd` parses it
    strictly (HHD 1.3/1.4, BCD/ASCII data elements, both checksums) and
    produces the flicker frames: sync `0FFF`, each byte low half-byte first,
    each half-byte twice with the clock bar on then off. The UI
    (`flicker.rs`) draws five bars and two alignment triangles in a
    `GtkDrawingArea` driven by the frame clock; size and speed are
    adjustable and stored in `settings.xml` (`FlickerSettings`); pause is
    always available; with reduced animations the user has to start it.
    The start code and details are always offered for manual entry next to
    it.
  - `Image(TanImage)`: photoTAN / QR, as raw RGBA pixels. The helper
    decodes the bank's image in its sandbox (`kontofux_banking::image::
    decode`, feature `decode`, pure Rust: `png`, `zune-jpeg`): the format is
    sniffed from the data (PNG or JPEG only), the size read from the header
    and limited (≤ 2048 px per side, ≤ 1 Mpx, ≤ 8 MiB) before the decoder
    runs, which is held to that size; a decoder panic counts as
    undecodable. The app runs no image decoder on bank data: it checks that
    the pixels match the size, converts them for cairo and draws them on
    white with nearest-neighbour scaling and zoom buttons.
  - `Unsupported` (e.g. chipTAN USB, a malformed code, an undecodable
    image): the bank's text and the TAN entry only.
  Codes and images are validated in the protocol (`TanPrompt::validate`): a
  malformed one never reaches the UI.
- **`Prompt::Decoupled`** (pushTAN 2.0 and other app approvals): an *open*
  prompt while the adapter checks with the bank by itself
  (`Operation::await_approval` → `Approval::wait`). Checks never come
  sooner than the bank's `wait` since the last one, only where the bank
  allows automatic polling, and `polls_left == 0` cancels the challenge.
  The dialog "Approve in Your Banking App" offers "Check Now" (ends the
  prompt; if the check finds no approval yet, a new prompt opens with
  `retry`) and "Cancel", no default response; for an order it says that
  cancelling leaves the order in doubt. Checks are at least 1 s apart
  (`challenge::MIN_WAIT`), whatever the bank's `wait` (none included), and
  at most 2 min. A check the library couldn't send for want of its record
  (`Error::Store`) cancels the approval (the order is then in doubt)
  instead of asking again.
- **`Prompt::PayeeVerification`** (Verification of Payee before an order):
  the bank's result (match, close match with the account holder's name, no
  match, not possible, no deviation reported, or none that could be read) and
  its notice verbatim (a structured notice turned into plain text in the
  adapter). A pending check is polled, never shown. See "Payments".
- **Bank messages.** `Event::BankMessage { subject, text }` for every
  message the bank sends its user (HIKIM, untrusted plain text); the app
  keeps them (deduplicated, at most 8) and shows them in one dialog after
  the operation.
- **Prompts** in general (`prompt.rs`): `Secret` (a login's PIN, nothing
  else), `Tan`, `Decoupled`, `PayeeVerification`; no prompt carries a
  heading of the backend's: Kontofux words every dialog, the backend's text
  follows below. There is no free-text, question or choice prompt and no
  other secret, so a helper taken over can't ask for the database password
  in a dialog of Kontofux's (`docs/threat-model.md` §5). `Answer::Cancel` is
  valid for every prompt and cancels the operation; `Answer::CheckNow` is
  for approvals, `Answer::Approved` for the payee prompt only; `Answer::Skip`
  only for a TAN or approval marked `skippable` (statements fetched along
  with a sync), and the operation goes on without what it was for.
- **Events**: `Log` carries the bank's own text only; what the backend
  itself reports is typed and worded by the app (`kontofux_app::bank_progress`):
  `LeftOut(LeftOut::{Accounts, OrdersBeyondLimit, UnreadableOrders,
  OrdersCutShort})`, `AnswerNotDelivered`, and `Progress` (a fetch's step by
  the index of an account in the request, named by the app's `StepNames`:
  the progress dialog's status, and what a TAN is for).
- **Secrets**: `Secret` (zeroizing, redacted `Debug`, no `Clone`/`Display`).
  The service keeps no secret; the helper persists nothing.

### Remembered PINs

Users may let Kontofux remember a connection's login PIN: opt-in per
connection, off by default. The PIN lives only inside the encrypted
database, so it is exactly as safe as the database password; TANs are never
stored. Threats and accepted risk: `docs/threat-model.md`.

- **Model (core, backend-neutral).** `BankConnection.pin: PinStorage`:
  `Off` (ask every time), `Pending` (the user wants it remembered; the next
  PIN the bank accepts is stored) or `Stored(LoginSecret)`.
  `LoginSecret` is a `Zeroizing<String>` (≤ 8 KiB, room for a plugin
  login's credentials; a PIN is limited to the protocol's 1 KiB; no NUL), redacted in
  `Debug`, never logged and never shown in the UI again. The only changes
  are `PinChange::{Remember, Forget, Accepted(pin), StoredRejected}`
  through `PinStorage::apply` / `Database::change_pin_storage`, which
  enforce the rules: `Accepted` is ignored while remembering is off,
  `StoredRejected` deletes the PIN and keeps remembering on, `Forget`
  deletes it and turns remembering off. Removing a connection removes its
  PIN; changing the database password keeps it (re-encrypted under the new
  data key). A save that removes a PIN also replaces the backup file.
- **Protocol.** `SecretPrompt::login` names the login a PIN prompt belongs
  to (the connection's `backend_ref`); never for choosing a new PIN.
  `Event::PinChecked { login, accepted }` reports the bank's verdict on the
  PIN given last for a login.
- **App logic (`kontofux_banking_app::remembered_pin::PinKeeper`, I/O-free).**
  `BankService::run` finds the keeper of the request's connection
  (`PinKeeper::for_request`: same backend, `backend_ref` and login — bank
  code, login name, customer id). For each prompt: a PIN prompt naming
  exactly that login, not a repeated request, and the stored PIN not yet
  given in this operation → answered with the stored PIN without a dialog
  (the PIN crosses to the helper only inside that answer); other PIN
  prompts of the login → asked with "Remember PIN" (checked when
  remembering is on); everything else → asked as usual. A typed PIN with
  "Remember PIN" is stored on `PinChecked { accepted: true }` or when the
  operation succeeds; unchecking forgets the stored PIN. The stored PIN
  counts as rejected on `PinChecked { accepted: false }`, on being asked
  for again in the same operation, or when the operation fails with
  `AccessBlocked` or (unless the bank had accepted it) `BadCredentials`: it
  is deleted at once, never sent again, and the user is told (in the next
  PIN dialog, else in an alert after the operation). An order answers with
  a result even when the login was refused: `remembered_pin::login_outcome`
  turns `NotSent(BadCredentials | AccessBlocked)` into the failed login
  `PinKeeper::finish` needs. A stored PIN that doesn't fit the prompt's
  limits is dropped instead of being sent. Changes go to the connection in
  the database right away and are saved.
- **Plugin logins** follow their own rules (`PinKeeper::for_plugin`, and
  `for_request` for a plugin connection): the stored secret answers only
  the prompt of the kind its approved plugin declared (`credentials`: a
  password prompt, or the credential prompt; a website plugin's stored
  password answers nothing, only the sign-in window fills it in; nothing
  without an approval of the connection's signer), at most once per
  operation; a second ask goes to the user and keeps it, also when it
  doesn't fit the prompt; it is deleted only on `PinChecked { accepted:
  false }`, never for a failed operation. FinTS's rules are unchanged.
- **Setup assistant.** The new login's PIN dialogs offer "Remember PIN"
  too; the assistant keeps the resulting `PinStorage` in memory and gives it
  to the connection when it is stored. `BankService::setup_with_pin` takes
  only the storage and makes the keeper from the request itself
  (`PinKeeper::for_setup`: a plugin login's rules for a plugin setup). A PIN is stored only after a
  successful activation; a PIN accepted for a login the assistant replaced
  is dropped.
- **Bank Connections.** Each connection's details have a "Remember PIN"
  switch: on → `Remember`, off → `Forget` (deletes a stored PIN).

### Plugins

The app's side of plugins is `kontofux-app::plugins` (no toolkit, no
plugin code: no plugin runs in the app's process). A plugin is identified
by its id **and** its signer; nothing bound to one signer is ever handed to
a bundle of another.

- **Bundle** (`bundle`): a `.kfxplugin` file: `KFXPLUG1`, format 1, then
  four length-prefixed parts: the signer's minisign public key (42 bytes,
  or none), the manifest (≤ 64 KiB), minisign's signature file of it (≤ 12
  KiB, or none) and the WebAssembly code (≤ 32 MiB), nothing after it. Each
  length is checked before anything is allocated.
- **Signature and signer** (`signature`): the signature is checked with the
  carried key over the manifest's raw bytes before the manifest is parsed
  (pre-hashed Ed25519 or SLH-DSA; legacy Ed25519 refused), and its trusted
  comment must be `kontofux-plugin <id> <version>` of that manifest
  (`Verified::signed_for`), so nothing else the key signed passes for a
  plugin. The signer
  (`SignerId`) is the SHA-256 of the carried key's 42 bytes; minisign's key
  id is shown only as "key id (unverified)" beside the fingerprint. Trusted
  are the project's key (`PROJECT_PUBLIC_KEY`, built in, with its published
  fingerprint `PROJECT_KEY_FINGERPRINT`; docs/releasing.md) and the developers' keys the user added. Another
  signer's bundle is listed by its file name and fingerprint only.
  Unsigned bundles are read only in dev mode (signer `UNSIGNED_SIGNER`).
- **Manifest** (`manifest`): TOML with unknown fields refused: id, name,
  version (`major.minor.patch`), kind (website, aggregator), the plugin
  interface (`api = "1.0"`: a released world of this build's major version
  up to its minor, `PluginApi::support`), the code's SHA-256, its secret
  (`credentials`), account types, `hosts` and `login_hosts` (exact host
  names, no IP literals or wildcards), `links`, `logins` (website plugins:
  `start`, `success` and the `fill` page on declared hosts, field
  selectors ≤ 256 bytes), `settings` (keys as `PluginSettings` takes them,
  plain one-line labels; a website plugin has exactly one `username`) and
  `about` (licence, source, maintainers, `min_kontofux`, `tested`). `api`
  and `about.min_kontofux` are read first, ignoring every other key: a
  manifest of a later interface, or one this version can't read that names
  a later Kontofux, is listed as needing a newer Kontofux
  (`Problem::NeedsNewerKontofux`, `NeedsKontofux`), as is a bundle of a
  later format; 0.x interfaces (never released) are refused as invalid.
  The manifest's `api` goes to the plugin host with the code
  (`PluginCode::api`), which runs the code only as exactly that world.
- **Catalog** (`catalog`, file I/O on worker threads): regular
  `*.kfxplugin` files of the plugin directories, never through a symlink
  and never waiting on a FIFO (`kontofux_platform::files`),
  at most 256 per directory. Before the code is handed out it is read again
  and must be the approved manifest's and the code that manifest names
  (`load_code`).
- **Directories** (`paths::PluginDirs`): the build's own
  (`<libdir>/kontofux/plugins`, meson), each plugin extension's (the
  subdirectories of the extensions directory, meson option
  `plugin_extensions_dir`: the Flatpak's `/app/plugins`, extension point
  `io.github.kontofux.Kontofux.Plugin`; real directories only, by name, at
  most 64, listed on the worker that reads the bundles), then the user's
  (`plugins/` in the data directory). Where a bundle lies gives it no
  trust: every one is checked the same way.
- **Install** (`plugins::install`): the chosen file is opened as a regular
  file, read bounded and classified like the catalog does (the code's hash
  checked for a parsed manifest); unsigned bundles are refused outside dev
  mode, another signer's are copied unread. The copy is a new owner-only
  file in the user's directory (`write_new_private_file`: temporary file,
  fsync, a rename that never replaces, directory fsync; never through a
  symlinked directory), named `<id>-<version>-<hash>.kfxplugin` (an unread
  one after the chosen file and its hash); the same bytes count as
  installed, another file of that name is an error. Only files right in
  the user's directory can be removed. Copies and the cleanup of an
  interrupted install's temporary files hold one process-wide lock.
- **Approval** (`approval`, stored in the encrypted database, §2
  "plugins"): one signer and one kind per id; a bundle of another signer
  is a conflict, one of another kind (website, aggregator) a new plugin,
  until the approved one is forgotten (`ApprovalError::OtherSigner`,
  `OtherKind` in the database too). An approval that changes the secret
  the connections keep (`credentials`) deletes their remembered secrets. A
  strictly newer version of the same signer asking for no new permission
  (hosts, sign-in hosts, a login's start or success, links, account types,
  secret) is approved by
  itself (`apply_auto_updates`); a newer one asking for more needs the user,
  shown as what it adds; an older one, or the highest approved version with
  other content, needs the user and never lowers the highest approved
  version.
- **Gate** (`gate`): in front of every start of a plugin host; takes the
  plugin from the request's own connection kind (so a setup is gated too),
  a plugin's capabilities name theirs. It refuses, before anything starts:
  what plugins don't serve (orders, statements, securities, the FinTS
  setup steps: `NotForPlugins`), another plugin's request, a demo plugin
  (`demo-…`) or an unsigned one outside dev mode (`DemoOnly`), a build
  without a plugin host (`NoPluginHost`), "Allow Plugins" off
  (`PluginsOff`), no approval (`PluginNeedsApproval`), an approval of
  another signer than the connection's (`PluginSignerChanged`: set it up
  again), the plugin switched off (`PluginOff`), no bundle of its id and
  signer (`PluginMissing`), none that is exactly the approved one or a
  signer no longer trusted (`PluginNeedsApproval`), and a request carrying
  more than its own connection's data (`StateMismatch`: not exactly one
  stored connection, an account of another connection, a new login's
  reference not the app's `p1.…` or in use). While a plugin runs, the
  driver ends the session on a prompt its approval doesn't allow
  (`prompt_permitted`: codes and approvals always, its secret only in the
  declared kind and never a website plugin, no payee warning). The plugin
  host gets only an allow-listed environment;
  the loopback test server only in dev mode (`plugin_host_environment`).
- **Logins** are referenced by the app's choice, `p1.` and 16 random bytes
  in URL-safe base64 (`new_login_ref`, `CreateLogin { login }`): the
  answer and every state of the new login must name exactly it, so a plugin
  can't pick another connection's login and reach its state.
- **Forget** (`plugins::forget`): removes the approval and its connections'
  states and secrets (connections, accounts and transactions stay); refused
  while any bank operation runs, and not undoable (it ends every earlier
  undo point), so nothing of the forgotten signer comes back.
- **Dev mode** (`plugins::dev_seed`): a database created in dev mode gets
  "Allow Plugins" on, the installed unsigned demo plugins (`demo-…`)
  approved and the connection "Demo Card (plugin)"; nothing outside dev
  mode.

### The sign-in window

A website plugin signs in only through the sign-in window, every time
(like a browser the user signs in with, prefilled). The plugin's prompt
(`Prompt::SignIn`, protocol 39) names one of its approved logins; the
driver (`bank_service/driver/sign_in.rs`) builds the window's request
(`kontofux_banking::sign_in::WindowRequest`) with
`kontofux-app::sign_in_window` from the **approved bundle's manifest**
(start page, success address, the form's field selectors, `hosts` and
`login_hosts`, checked to be the approval's), the connection (its user name
setting) and the PIN keeper (`SignInPassword`: the remembered password,
once per operation; with "Remember Password" on and nothing stored, asked
in Kontofux's own password dialog first and stored once the window reached
the success address; nothing without remembering). The shell says how the
window starts (`BankShell::sign_in_window`: natively bubblewrap around
`kontofux-login-window`, `kontofux_sandbox::login_window`; in the Flatpak
the window itself, with a private directory) and how it reaches screen
readers: as each window starts, `BankShell::screen_reading` says "in the
Flatpak", or whether GNOME's screen reader is on (`screen-reader-enabled`
of `org.gnome.desktop.a11y.applications`) and only then the accessibility
bus's address (`AT_SPI_BUS_ADDRESS` or `org.a11y.Bus` on the app's own
session-bus connection) and the session bus's;
`sign_in_window::accessibility_channel` turns that into the Flatpak's
filtered channel (`/run/flatpak/at-spi-bus`, always), a proxy toward the
bus's socket (a Unix socket by path, not the session bus's:
`session_bus_sockets`, and the shell compares them as files,
`usable_accessibility_bus`), or none.
`BankShell::sign_in_window` (async) then uses a socket only if it is one
and, for the proxy, starts `xdg-dbus-proxy` with Flatpak's publish-only
rules in a bubblewrap sandbox of its own
(`kontofux_sandbox::login_window::accessibility_proxy`;
`AccessibilityProxy::spawn` on the main thread, which its
`--die-with-parent` is tied to, `wait_ready` off it), whose socket alone the window
gets; the proxy is the command's `Companion`, which lives as long as the
window's process (or goes if the window doesn't start); without
xdg-dbus-proxy there is no channel. The driver opens no window if the
prompt or operation ended or the user cancelled meanwhile; it starts it like a
helper (`kontofux_platform::helper`: exactly that environment, three
pipes), sends the request, reads the one answer (≤ 80 KiB), kills the
window when the prompt or operation ends, and answers the plugin with
the cookies of its declared `hosts` (filtered again) or why it ended
(`SignInAnswer`). A sign-in page that lacked a declared field is told after
the operation (`BankNotice::SignInPageChanged`). Dev mode reaches only a
demo plugin's demo page (`WindowNetwork::Demo`) or the loopback test server
(`TestServer`, trusted alone), never a real site.

The window (`crates/kontofux-login-window`) is two processes of one
program. The **launcher**, which the app starts, reads the request,
refuses to run without Landlock network rules (`isolation::require_landlock`,
Linux 6.7), serves the checking proxy on a Unix socket in the private
directory (and in dev mode the demo page), in threads that restrict
themselves (`policy::login_proxy_restrictions`, `login_demo_restrictions`),
starts the **window** (`--window`), hands it the request
(`WindowJob`), and restricts itself (`login_launcher_restrictions`). The
window, natively, first moves into a user and network namespace of its
own (`isolation::enter_own_network`: only its loopback, capabilities
dropped), starts its forwarder (`forward`, loopback TCP to the proxy's Unix
socket, `login_forwarder_restrictions`) and restricts itself
(`isolation::restrict_window`: `login_window_landlock`, scoped, TCP only
to the forwarder; in the Flatpak `login_window_flatpak_landlock`, which
restricts its files too); it doesn't run if that isn't enforced. WebKit
runs an ephemeral network session with the forwarder as its proxy for
everything, a content filter and a navigation policy for the declared
hosts (`policy`), fills the form once with the fixed function in an
isolated world (`fill`), notes whether the form page loads again and whether the user edited
the filled-in password (a yes/no from the fill function), and at
the success address reads the cookies (`Cookies::for_hosts`) and answers
the app itself. The plugin host checks the cookies once more and adds them
to the log's redaction. What the window can reach in each mode: [the
threat model](threat-model.md) §6.

The plugin side is the plugin interface (`plugin-api/wit/<version>/`, one
folder per released world, frozen once released; MIT OR Apache-2.0) and
the plugin kit, `plugins/`, a cargo workspace of its own
that no crate of the app depends on: the SDK (`kontofux-plugin-sdk`, the
interface's bindings, an HTTP client with cookies, exact amounts), the test
kit (`kontofux-plugin-testkit`, a native fake host with the plugin host's
rules, replayed fixtures, scrubbing), the template and the demo plugins.
The plugin developer's runner, `crates/kontofux-plugin-dev`, runs a plugin
in the plugin host's library (through `egress::Tap`, which only it sets,
for replaying and recording) and packs bundles with this module's reader
and checks. See [plugins](plugins.md).

**Plugin interface versions.** The plugin host serves every released world
of its major version (`kontofux_plugin_host::world::WORLDS`). Loading a
component finds the one world all its `kontofux:plugin/…` imports and
exports name (one version for all of them), refuses a later one than the
host knows ("needs a newer Kontofux"), one before 1.0 and one other than
its manifest's `api`, and checks its imports are that world's; then it
links against the newest world's bindings, which serve every earlier
world of the major version, since a later world only adds (wasmtime
matches `@1.m.0` imports to the host's `@1.n.0` by name and checks each
function's type; it would also match a later world's imports to an
earlier host's, which is why the version is checked first). An export a
later world adds is optional: the host calls it only where the component
has it (`Fit::offers`). Each released world's files are pinned and its
compatibility plugin (`tests/worlds/<version>/plugin.wasm`, built once
and kept) runs against the current host in `tests/worlds.rs`. How to
change the interface: [development](development.md#changing-the-plugin-interface).

**Extras.** A plugin's `account`, `account-data` and `transaction` carry
`extras` (key, value), at most 16, keys `[a-z][a-z0-9-]{0,63}`, values one
line ≤ 512 bytes. The host (`extras.rs`) keeps the documented keys as the
Kontofux extras keys they name (a transaction's `card-number` as
`CARD_NUMBER`, account data's `credit-line` as `CREDIT_LINE` in
`balance_details`), each value checked in its form. Only 1.0's structure
fails an answer (more than 16, a malformed key, a key twice, a value over
512 bytes); it ignores unknown keys and those of the records' fields, and
leaves out (and logs by key) a key only the app sets (one the helper may
never send) and a value not in its key's form, so a 1.0 plugin keeps
working when a later Kontofux adopts a key; the developer's runner fails
on those instead (`LeftOut::Fails`). The app checks the result like any
helper's extras (`BankExtras::check`).

### Login setup (FinTS PIN/TAN)

The app drives the setup as separate `SetupRequest`s, one helper run each,
so every step's state is stored as soon as it exists:

1. `LookupBank { country, bank_code }` (offline): name, BIC and server from
   the backend's bank directory (`directory.rs`): outside dev mode the
   library's official directory (the FinTS institute list,
   `Directory::embedded()`), never its synthetic sample
   (`Directory::sample()`, for tests); in dev mode only the demo bank's
   directory. A server is offered only as an `https` address FinTS settings
   accept; the assistant shows the bank's name and prefills the address,
   which the user may correct (or enter, where the directory names none).
2. `CreateLogin { name, kind, login: None }` (offline; `login` is the
   reference the app chooses for a plugin login, §9 "Plugins"): the settings must match
   `kontofux_model::fints` (bank code 8 digits, `https://` server, trimmed
   login ids) — checked by the UI while typing, by protocol validation and
   again in the adapter; refused in a build without a product registration
   (`ProductNotRegistered`, before any contact). Returns the login with
   its `backend_ref` and its first state.
3. `ActivateLogin` (bank): synchronises the login (bank parameters, system
   id, allowed TAN methods with the bank's names); prompts for PIN/TAN as
   needed. `LoginInfo.status` (`Synchronize`, `ChooseTanMethod`,
   `ChooseTanMedium`, `Ready`) is read from the record alone: a
   synchronisation the bank refuses until a method or medium is chosen
   (9075/3920) is a status, not an error.
4. `SelectTanMethod { method, medium }` (offline): one of the allowed
   security functions; `ListTanMedia` (bank) lists the media where the
   method needs one (`TanMethodInfo.medium_required`), else the user types
   the name.
5. `RefreshAccounts` (bank): the account list as `RemoteAccount`s (SEPA
   accounts with IBAN and BIC merged with the user parameter data's other
   accounts).
6. The app (not the backend) stores `BankConnection` and applies the user's
   link decisions (`Database::propose_account_links`, `link_bank_accounts`;
   see "Data mapping").

`ReadLogin` (offline) reads a login's status and TAN methods from its state;
the Bank Connections dialog uses it instead of keeping a copy with the
connection. Every operation that logs in synchronises once more by itself
where the bank asks for it (`login::LoginOperation::log_in`: a new system
id, fresh parameters) and logs in again — one PIN for both.
`TanMethodRequired` and `LoginDataChanged` (3072: edit the connection) tell
the user what to fix.

### Sync and duplicate detection

Flow (`kontofux_banking_app::sync`, `apps/gnome/src/bank_sync.rs`): the
app plans (`sync::plan`: per connection, its linked accounts in scope,
balances and/or transactions as the backend's capabilities and the
account's services allow), runs one `Request::FetchAccountData` per
connection in its own helper run (progress, PIN/TAN, Cancel as usual),
pairs the per-account results with the plan (`sync::batches`: one
`AccountFetchResult` per requested account, in order, with the range read
within the one asked for, else a protocol error) and applies each account
on its own (`sync::apply` → `Database::apply_sync_batch`), then saves. One
failing account (the bank refusing it, a service it doesn't offer, an
unreadable document, a wrong TAN) doesn't stop the others; a failure of the
whole dialog gives every account not read yet that failure (the ones read
keep their data); after a refused TAN or approval (`BankErrorKind::TanRefused`)
nobody is asked for another one in the same operation (`Asking::Never` in the
FinTS adapter), so that a TAN generator out of step can't lock the TAN method:
the accounts after it are read if the bank wants none for them, else they fail
with it, and the lists, the questions about instant transfers and the statements
are left untried, which is no attempt. A fetch of statements by hand ends there;
a cancel stops the run but keeps what was already fetched. Summary toast, or a dialog listing failures with the bank's own
words, plus notes (`sync::SyncNotes`): entries left out, an incomplete
answer, a range the bank's retention shortened; the depots left out, or
synced without their movements, for a TAN are a sentence of the summary, and
so are, once, the accounts whose bank wants a TAN for its list of pending
transactions.
`App::synchronize_connection` (kontofux-app, tested headlessly) does one
connection's part; the GNOME app runs the series and shows the report. The
electronic statements due by the accounts' schedules come along in the same
request (see "Electronic statements").

The adapter (`read.rs`) lists the accounts with every login (one request
more per sync: some banks need the BIC to address an account), reads the
balance (`booked_balance`; `available_balance` = HISAL "Verfügbarer
Betrag"; HISAL "pending" is not used, banks differ in what it means) and
the transactions of the range in the format the bank offers (camt where
both are), mapped by `mapping/` (see "File import"). `AccountData {
read_range, incomplete }`: the range the bank's retention allowed, and
whether pages are missing; an incomplete answer applies booked entries
only, replaces no provisional entry and doesn't advance `synced_through`.

**The bank's own list of pending transactions** (`HKVMK`). Some banks name
pending transactions with the booked ones, some only in a list of their own.
The adapter reads both with the library's `transactions_with_pending`: the
list is one request more per account, sent only where the answer with the
booked ones names none and the bank offers the list for the account without a
TAN. `AccountData::pending` (`PendingReport`) says what is known then:

| `PendingReport` | When | Stored pending entries from the list that aren't named now |
|---|---|---|
| `WithBooked` | the statement names them, or says "none" and the bank gives no list; the bank has no list; plugins, files, the demo bank | stay unless the statement names some |
| `Listed` | the list came, whole | gone |
| `Unknown` | the list failed, was refused, has gaps, isn't permitted for the account, or isn't asked for: in this operation any more, or for now (below) | stay |
| `NeedsTan` | the bank wants a TAN for it, so it wasn't asked | stay; said once |

The list never costs anything else: whatever becomes of it, the account's
balance and booked transactions count, and its range is synced. Where it ended the dialog
(`LoginOperation::list_failed`), the next account is read in a new one
(`resume_dialog`: one login more, only if something is left to read, and with
a TAN if the bank wants one for every login), and no list is asked for again
in this operation. A PIN refused with it is erased: the accounts not read yet
fail with that. Where a statement says "none" and the list would need a TAN,
the statement's word counts (`WithBooked`), and nothing is said.

A list that failed isn't asked for again right away, or a bank that ends the
dialog over it would cost a second login (perhaps a TAN, or the remembered PIN)
with every sync. The adapter only reports what happened
(`AccountData::pending_list_failure`: `Refused`, `ConnectionLost`,
`DialogEnded`, `LoginRefused`), the app decides (`Database::asks_for_pending_list`) and says so
in the next requests (`AccountFetch::pending_list`):

| What happened | Not asked again | For |
|---|---|---|
| refused or unreadable, the dialog went on | until the next day: it costs one request, and may be over tomorrow | the account |
| no answer, the connection was lost | until the next day: likely the network's fault | all accounts of the connection |
| the answer ended the dialog | until the next day: it may have been a trouble of that day; 7 days if the try before failed too, for the account (its list never came since) or the connection (none did): a bank changes that with an update, not from day to day | all accounts of the connection: the next account's list would end the dialog again, one after the other on each day |
| the bank refused the PIN with it, or the login after it | 7 days | all accounts of the connection |

The day it is asked again from is a note in the `extras` of the account, the
connection or both (`PENDING_LIST_PAUSED_UNTIL`); a list that comes removes the
connection's and its own account's. A
day further away than any pause was written with a wrong clock and doesn't
count. A sync the user cancelled notes nothing. The user isn't told, as nothing
they could do would help; the log line says it.

Date range per account (`sync::transaction_range`): first sync = the last
`FIRST_SYNC_DAYS` (90, incl. today — beyond that many banks want a TAN);
later syncs start `OVERLAP_DAYS` (10) before the link's `synced_through`,
and reach back to the oldest stored provisional entry (within the
first-sync range) so it gets replaced; "Fetch Older Transactions…" lowers
the start to a chosen day. The end is left open for a bank, and the days count
as synced until today (local date): west of Germany, today is the bank's
yesterday in the evening, and an answer for a range that ends in its past lacks
its latest entries and says nothing about pending ones. What a bank dates
after today is stored like any entry and read again with the next sync. Plugins
get today as the end. Where
`AccountLink::backfill_due` is set (an update keeps more of what banks say),
the range starts no later than a first sync's, so the stored transactions of
those 90 days are completed without the user doing anything, and without a TAN
where a first sync needs none. The flag goes with the first complete read of
the transactions (of a depot: of its movements); a sync that fails, is
cancelled or incomplete leaves it.

Securities accounts (depots) are planned differently (`sync::plan`): no
balances or transactions, but the statement of holdings and the movements
where the backend supports them (`SupportedOperations::holdings`,
`depot_movements`) and the bank offers them (`AccountServices::holdings`,
`depot_movements`; tried while unknown). The movements' range
(`sync::depot_movement_range`) follows the transactions' rule on the
link's `depot_synced_through`: the first sync covers 90 days, older ones
come only with a chosen start (`SyncOptions::history_from`, for the depot it
was chosen for: older transactions of a connection don't fetch its depots'
older movements), where the bank may ask for a TAN. Without one the range
never starts before the first sync's, even after a long pause or reads that
never completed, so a sync doesn't grow into one the bank asks a TAN for
every time. A depot whose holdings need a TAN every time
(`holdings_tan_required`: the bank's parameters require one and the user's
permit the holdings for the account) is left out of "sync all" and synced
only on its own or with its connection. Where the user's parameters leave
the holdings to the bank, they are read as in 0.0.2: what the bank will do is
not known beforehand, it may waive the TAN. Where only the movements need
one (the bank's parameters, whatever the bank then does), "sync all" reads
the holdings and leaves the movements out: it asks for them with `FetchRequest::movements_without_tan`, and the
adapter, which has the bank's current parameters, decides and answers
`AccountData::movements_need_tan`. So no TAN is asked for them even in the
first sync after an update, when the app doesn't know yet. The summary says
how many depots that were, and the Holdings page says it too: the answer is
kept with the depot (`MOVEMENTS_NEED_TAN` in its `extras`, the app's own).
`depot_synced_through` and `backfill_due` stay, so the depot's own sync, which
asks with a TAN, catches up. A linked account
that isn't a depot, has no transactions, and for which the bank explicitly
offers holdings (`Availability::Offered`, not `BankDecides`, which a bank
that leaves its permissions open reports for every account) is synced as a
depot and becomes one once the bank reports a position or movement for it
(`SyncSummary::converted_to_depot`, said in the summary). After every
synchronized account, a depot or savings account that never had a
reference account gets the connection's only checking account
(`reference::preset`, as after linking at setup, `reference::preset_all`;
one the user cleared is never preset again, `Account::reference_unset`).
`sync::batches` turns the neutral holdings and movements into the core's
`SyncHoldings` and `SyncedMovements`: holdings complete only if the backend
left nothing out, movements unless the bank's answer was incomplete
(movements the backend couldn't use are counted, but would be left out
again on every sync).

The adapter reads a depot's holdings (HKWPD, MT 535) and movements (HKWDU,
MT 536) in the dialog of the sync, after its balances and transactions:
offered where the bank's parameters offer them and the user parameter data
permit them for the account (left to the bank where they don't say). Whether
they need a TAN holds for the whole bank, also where it leaves the permission
open (`Capabilities::segment_tan_need`). Lists of depots come
from the library (`Bank::depots`: accounts that permit HKWPD), which the
setup reports as `AccountType::Depot`. A request the bank doesn't offer
gives no data, an incomplete one the part read, marked incomplete; any
other failure fails that account. `mapping/securities.rs` maps exactly
(see "Data mapping"); only counts and dates are logged.

`Database::apply_sync_batch(SyncBatch) -> Result<SyncSummary, SyncError>`
(refuses — changing nothing — if the account or its link to the connection
vanished meanwhile):

- **Booking status.** `BookingStatus::Booked`, or provisional: `Pending`
  (shown by the bank, "vorgemerkt") or `Future` (on the bank's books for a
  later date, camt `FUTR`). Only `Booked` counts as booked anywhere (balances,
  reports, reconciliation); a future entry behaves like a pending one and
  is labelled as such in the transaction list.
- **Duplicates**: placeholder references (`NONREF`, `NOTPROVIDED`, `NONE`)
  and references used twice in one batch are dropped. An entry is a duplicate
  if the account has a transaction with its `bank_ref` that is the same
  booking (same booking date and amount, or the same original fp1 key, which
  survives user edits; banks reuse references, so a reference alone never
  discards an entry), or — if it has none, or one that doesn't match — one
  with the same fp1 fingerprint and occurrence (among all stored ones if the
  entry has no reference, among those without a reference if it has one).
  Booked entries are numbered before provisional ones. Duplicates are
  skipped: the stored transaction, with all user edits, stays as it is, but
  for what it learns (next point).
  Manually entered transactions have no fingerprint and are never matched.
- **Completing** (`sync/complete.rs`): a stored transaction that exactly one
  entry of the batch is learns what it lacks from it, e.g. from a camt file
  after a sync in MT940: the `extras` it has no value for (what belongs
  together only together, `keys::TOGETHER`) and the fields that are only shown
  (BIC, customer reference, booking key, text key extension, prima nota, batch
  reference, return reason). What it has stays. Never filled: what the user
  can edit; the purpose code, transaction code and booking text, as rules and
  the salary detection read them and old transactions would change their
  category by themselves; the end-to-end reference, mandate, creditor id and
  IBAN, as they recognise it across sources. A missing IBAN is kept as
  `LEARNED_IBAN` and shown like the bank's. `SyncSummary::completed` and
  `ImportSummary::completed` count them; nothing is copied where nothing is
  added.
- **What earlier versions read** (`sync/earlier.rs`): the library's readers of
  0.0.1 and 0.0.2 read some texts differently, so a booking without a usable
  reference would come in twice. MT940: text behind `IBAN+` and `BIC+` was
  lost with the IBAN or BIC, text behind `PURP+` was a part of the purpose code;
  a purpose code written right behind an `IBAN+` or `BIC+` value
  (`BIC+BYLADEM1001PURP+SALA`) was lost with it; camt: the own side as the
  counterparty, or none where there is one now. For an entry nothing else
  recognises, the fingerprint of what those versions would have read is looked
  up: the entry as it is read now (whatever its number among equal ones), the
  purpose without up to three of its pieces, as many as there is something to
  lose them behind, or the counterparty empty or the account's own. The
  fingerprint keeps the content as it was read, also of edited and deleted
  bookings. Status, end-to-end reference, mandate, IBAN (unless it was missing),
  purpose code (unless it was lost behind an IBAN or BIC) and bank reference
  must agree. The same holds where an entry has such a booking's fingerprint
  exactly: the text of one of two bookings of a day, amount and party may now
  be what the other one's was then. Each booking is taken for one entry at
  most, by the strongest evidence first (the values both have and that are
  equal, then the reading that assumes least), among equals for the entry with
  the fewest choices. Where an entry may be a booking that another entry has
  by its exact fingerprint, neither learns from it. The own side's IBAN of an
  account without one (a file's) is whatever a camt named as the only side and
  no longer does. With many entries (a file or "Fetch Older" of years) only
  those of a day and amount such a booking has are tried, if that is known of
  each (none was edited or deleted), and the readings are searched on all
  cores (on the calling thread where the system refuses one). Only
  transactions up to the id noted on the account by the migration
  (`READ_EARLIER_THROUGH`) count, and the deleted ones of such an account. The stored texts stay; a purpose of which a part
  was lost is kept beside them (`LEARNED_PURPOSE`) where it is clear whose it
  is. Known limits: two bookings of a day, amount, party and references that
  only the lost text told apart (if only one was stored, one of them is taken
  for it), and a side turned by an IBAN in `Othr/Id` where the account has no
  holder's name: that comes in twice.
- **Deleted bookings**: `Database::remove_transaction` remembers a deleted
  bank or file booking (`dismissed_bookings`); it is recognised like a
  stored one (reference + same booking, or fingerprint and occurrence), but
  only for entries of the same kind (booked or provisional), so deleting a
  pending entry doesn't hide its booking, deleting one of two identical
  bookings keeps the other, and a third identical one is new. Counted as
  duplicates.
- **Provisional entries** from a bank sync or file are replaced: those
  dated within the batch's range, and any a booked entry of the batch
  supersedes (same fingerprint, or same reference within 14 days), are
  replaced by what the bank reports now; one the batch still lists as
  provisional (same fingerprint) is neither superseded nor succeeded. The
  user's category, transfer mark, comment, checkmark and attachments move
  to the successor, found by (in this order) bank reference within 14 days,
  end-to-end reference + amount, identical content (also as an earlier
  version read it), amount + counterparty
  within 14 days, or a unique same-counterparty entry within 14 days (tips).
  The successor also inherits what only the provisional entry said about the
  payment (its original amount, say), if the amount is the same: else it may be
  another payment. Not what the provisional entry learned of what an earlier
  version lost (`LEARNED_PURPOSE`, and `LEARNED_IBAN` where the booking names
  an IBAN): the booking's own text and IBAN are the bank's.
  An edited provisional entry without a successor is kept, never deleted
  silently. Other provisional entries of the account (outside the range,
  e.g. from a camt.052 or MT942 file) are replaced only by a *booking* of
  the batch that succeeds them by one of the first four criteria.
- **Pending entries from the bank's own list** (`sync/pending.rs`) carry the
  app's note `FROM_PENDING_LIST` in their `extras` (never shown, not handed
  to the booking). They go with the next complete list, whatever their day (a
  list knows no range), or with a statement that names pending entries
  itself; not with one that names none, which banks with a list of their own
  always send, and not where the list didn't come (`Unknown`, `NeedsTan`).
  Every other pending entry goes with a complete statement that no longer
  names it, whatever became of the list, as for a bank without one: a payment
  booked with another amount would stay beside its booking otherwise. So that
  none from the list stays for ever, one whose day is more than 30 days past
  goes all the same while no list comes (`MAX_PENDING_DAYS`: transfers are
  booked within days, what a card payment reserved within about a month),
  unless the user added something to it. A list is read after the statement,
  and FinTS has it name "sämtliche Vormerkposten des Tages": what the batch
  has as booked too is left out of it (`leave_out_booked`: one to one, the same
  amount and end-to-end reference up to 14 days later, or on the same day the
  same content or counterparty). Known limits: of two equal payments of a day,
  the pending one is missing until it is booked too; one listed on another day
  than it is booked, without a reference, is there twice as long as the bank
  lists it; and a bank that lists only today's items makes yesterday's
  disappear until they are booked, except those the user edited. Whether a
  bank wants a TAN for its list is noted on the account
  (`PENDING_LIST_NEEDS_TAN`), so that it is said once
  (`SyncSummary::pending_list_needs_tan`).
- **Across sources** (camt file vs. FinTS sync, MT940 file vs. camt, …)
  references differ and texts may be wrapped differently (MT940's 27-char
  lines), so fp1 can miss. A booked entry not recognised otherwise is also a
  duplicate of a booked transaction from *another* source
  (`TransactionSource`) with the same booking date and amount and either
  the same end-to-end reference or the same purpose without whitespace,
  case-folded (at least 12 characters) — only if exactly one stored
  transaction and exactly one entry of the batch have that key, and the
  stored one isn't matched exactly by another entry (`CrossSource`). The
  counterparty's IBAN, or a direct debit's creditor id + mandate, only name
  the counterparty, so they count only where the booking is also the only
  one of its date and amount among the stored bookings and among the
  batch's. Where in doubt the entry is kept: a visible duplicate the user
  can delete is better than silently merging two real bookings. Known
  limit: the same booking from two sources with different references and
  texts, no common end-to-end reference and no unique counterparty
  identifier still comes in twice, but for the next point.
- **A file first, the bank second** (`sync/overlap.rs`, `Others::Files`): in
  every sync of an account that has booked transactions from statement files,
  also "Fetch Older Transactions", the booked entries not recognised so far
  are compared with those. Near is a booking of the same amount with a
  booking date at most 3 days away, or one that is the other's value date (as
  for an import). An entry is left out only if exactly one such booking is
  near it, no other entry of the batch is near that one, the batch reported
  the days around it completely and without entries that couldn't be read
  (`SyncedTransactions::unreadable`), the booking is still in this account,
  and the two agree: booked on the same day unless both name a counterparty
  and not the same one, or at most 3 days apart with the same one.
  `duplicates::same_party` is stricter there than what an import proposes, as
  nobody is asked: all of the shorter name must be in the longer one, one
  shared word ("REWE Berlin", "ALDI Berlin") isn't enough, a name under four
  letters ("dm") must be equal in full, and the purpose doesn't count.
  Payments of one amount to one payee every day or two (the bakery, the bus)
  are near each other, so none of them is the only one. They are paired one to
  one (`pair_equal`), those of a day first, then by day: which is which
  doesn't matter among equal ones, only that no booking stands for two
  entries. So never more are left out than the account has, and never fewer
  payments are there than the bank has; what the bank has more of is stored
  and marked. A booking is paired only if every entry near it is new, booked,
  near it by its booking date and names the same payee in full (numbers
  included: another branch is another shop), and its own days and name agree
  as above. A booking that may be there twice itself stands for no entry
  (`may_be_there_twice`): one marked as a possible duplicate, or near one of its
  amount that another source or another import brought (also one known to be an
  entry already). Else a payment of the bank would be left out for the duplicate
  of another one, and lost once the user deletes that. An entry isn't paired if
  a booking near it is left over though
  the days around it were read (the bank has fewer than the account, and which
  one it lacks isn't clear; also one of another payee), or if more than 64 are
  near it. Any other entry with such a booking near it is stored and
  marked `POSSIBLE_DUPLICATE`: so are the copies of the first and last 3 days
  a first sync reads, and equal amounts within 3 days of each other that
  aren't paired. One with none
  near it is new and unmarked: a booking the file lacks is never marked. What
  an entry was taken for is noted on the booking (`sync/also_reported.rs`,
  "One source per account" below), which makes every later sync recognise it,
  and it counts as reported by the bank, so "Remove Import" keeps it.
  `SyncSummary::matched_elsewhere` (with three of them, first the ones where a side
  names no counterparty) and
  `possible_duplicates` say it once in the sync's report; a booking's details
  show the bank's version of it for good ("Also Reported by Your Bank",
  `kontofux_core::also_reported`). Where the source was just switched, the
  rule of that wins. An account without bookings from files is synced as if
  this didn't exist. An account linked anew instead of switched (its bank set up
  again, perhaps through another service) is also compared with the bookings
  of its earlier connections (`Others::FilesAndConnections`), but an entry near
  one of those is only marked: linking doesn't check the IBAN, and a link
  that ended leaves nothing behind that says which account at the bank it was.
  So is, in every account, an entry near a booking the user moved into it from
  another account (`Database::bookings_to_compare`; a file imported into the
  wrong one, say): it may be that one, or the other account had one of its own.
  The moved booking stays as it is.
  In a generated quarter of an account
  (`most_of_a_usual_table_is_left_out`) 93 to 100 % are left out, also with
  purchases of one amount every day or two; only 40 % with such purchases in a
  file that names nobody, as nothing says that they are equal. Known
  limits: of a row of equal payments the file dates a day earlier, those at
  both ends are marked (the first and the last have no partner once those of a
  day are paired); where two files follow each other, equal payments every day
  or two are marked within six days of the turn, as nothing says that the last
  ones of one file aren't the first ones of the other; two old files imported
  before Kontofux recorded imports count as one; a payment only the file has and
  another one only the bank has, of
  one amount and day, at least one without a name, are taken for one; an
  account set up again through another service has the bookings of the days
  both reported twice and marked where the texts differ.
- **One total, or each payment** (`sync/batches.rs`): a booking of several
  payments (a collective transfer, say) may come as one from a sync and payment
  by payment from a file, or the other way round. All other rules compare equal
  amounts, so none sees that the money is there twice. Syncs compared with
  other bookings (the two points above, and after a switch) and imports
  therefore add up the payments of one booking, and mark the new entries
  `POSSIBLE_DUPLICATE` where that is exactly the amount of a transaction from
  another source at most 3 days away: each new payment if the total was there,
  the total if the payments were. Nothing is ever left out for it, and what was
  there before gets no mark. Payments are of one booking if they are of one
  source and day and name the same booking reference (`BOOKING_REFERENCE`, or
  the number Kontofux gave them, `reference#2`), else the same batch reference,
  and they count only if as many are there as the bank says (`BATCH_COUNT`): if
  one was deleted or couldn't be read, nothing is marked. Nor is anything for a
  deleted total (the money is there once), or for one an entry of the same data
  is known to be. Of two equal totals it can't be told which it is, so the
  payments are marked, or both totals. A total is one whatever it says of its
  payments (`PARTS`). The details of a marked transaction work out by the same
  rule what the account has now (`Database::possible_duplicate_of`): at a
  payment they name the total, at the total the number of payments, and say to
  keep the one or all of the others. Once some of the payments are gone, only
  the total has all of the money: then they say to keep that, by the total the
  bank names for the payments (`BATCH_TOTAL`), else with an "if". Deleting one
  of two is only advised while a
  booking that looks the same is there: otherwise it would lose the money. One
  that stands for another booking of the same connection (`ALSO_REPORTED_AS`)
  doesn't count: the bank has reported both, and they say to keep both. Known
  limits: in an import such an entry is marked but has
  no switch among the possible duplicates; a bank that names another number of
  payments than it lists, one that repeats the booking's reference for every
  payment and names no batch (the repeated reference isn't kept), or two runs of
  one batch reference and number on a day, are missed.
- **Balances**: the bank's booked balance (in the account's currency, not
  older than the stored `balance_date`) becomes the balance with its date
  (fetch day if undated or dated after the fetch day; a stored date after
  the fetch day is not believed either, so it can't freeze the balance);
  `available_balance` is replaced along with it. Editing or deleting a
  bank or file booking, or any provisional entry, never moves the stored
  balance (it is the bank's booked balance); only booked, manually entered
  transactions in the account's currency do (`Database::add_transaction`).
  What else the bank says with a balance that is taken (`balance_details`:
  product, credit line, pending balance, limits, …) replaces what it said
  before in the account's `extras`; the app's own notes there stay
  (`BankExtras::updated`).
- **What the banks say about depots** (`depot/merge.rs`): a position's and a
  statement's `extras` are kept with the snapshot, and go with it when the
  history is thinned. A position listed twice keeps the parts of both, its
  interest and values in other currencies added up. A security's terms are the
  last ones a bank said; one it doesn't mention stays, as another bank's depot
  may hold the same security. An entry keeps what it has no field for: the
  reason (`MOVEMENT_KIND`), cash in another currency or of no purchase or sale
  (`SETTLEMENT`), the price of a transfer. Cost, gains and the matching of
  payments don't read any of it. An entry read again learns what it lacks and
  keeps what it has; the bank's note stands beside the user's where they
  differ (`NOTES`), also where the bank's entry takes the place of the user's.
  The bank's price (`PRICE`) is kept beside the entry's when the user changes
  it, as long as they differ; not when an entry is read again, as a statement
  gives the security's price of its own day. Positions and movements that don't count (not above zero,
  another kind of quantity, beyond a limit, what the adapter couldn't
  represent, a reversal of a stored entry, a merge that was undone) are records
  of the snapshot (`UNCOUNTED_POSITIONS`) or of the statement
  (`UNCOUNTED_MOVEMENTS`), in one form wherever they were sorted out
  (`depot/uncounted.rs`, `mapping/extras/depot.rs`).
- **Statements** (`sync/statements.rs`): what a statement says beyond its
  transactions becomes the account's `StatementRecord` of that day (of the
  closing balance, else the last booking, else the day it was read) and
  statement number. The bank's identification can't tell statements apart: for
  overlapping ranges it makes a new one each time. Read again, its values
  replace the stored ones, and what it doesn't repeat stays: also the entries
  that are no bookings which a read of fewer days doesn't list (joined with
  what is nested in them, as far as the set's limits allow), and the count of
  unreadable entries of the read that counted more, and the balances of
  other kinds and days (at most 100 per statement, the oldest first; their
  credit lines are numbered on, and one of the day its statement was made
  notes so in `AS_OF`): the first sync's opening balance proves far more of the
  history than the second one's of the same day (`known_balance.rs`); two statements of
  one read that can't be told apart are one record, the first one's values
  first. What the account itself says (holder, IBAN, BIC, currency, …) isn't
  kept again. Imported files do the same, and so do a depot's statements of
  movements (number, period, how much of each security there was before and
  after). Only the account dialog shows something of them:
  the newest interest conditions, and the credit line where the balance came
  without one (`bank_facts.rs`, GTK-free and tested, in the group "From the
  Bank" with the account's `extras` but for the amount that can be seized).
- **Progress**: `AccountLink::last_sync` and `synced_through` (only on
  success), `BankConnection::last_sync` = latest successful account sync.
- **Depots** (`depot/merge.rs`; the batch's `holdings` and
  `security_movements`). A securities account ignores cash balances and
  transactions: its balance is its valuation. The statement of holdings
  becomes its bank snapshot of the statement's day (fetch day if undated
  or later); `BalanceUpdate` reports whether its total is now the balance
  (`Updated`), was in another currency or missing, or is older than the
  valuation (`Outdated`). Movements become entries keyed by a frozen
  BLAKE2s content key ("kontofux depot movement v1": the security's ISIN,
  else WKN, else name; direction, indicator, quantity, settlement amount,
  trade and settlement date; not the reversal flag) and an occurrence index
  per statement, so a statement read again duplicates nothing and an entry
  the user excluded stays excluded. A reversal marks the entry with its key
  and occurrence `Reversed`; one without a stored original is stored as
  that movement, already reversed (never counted), which keeps the
  original away when it arrives. A receipt or delivery with an amount
  (settlement or other) is a purchase or sale (cost unknown if the amount is
  in another currency), anything else (no amount, corporate actions,
  collateral, lending) a transfer in or out with the bank's narrative as
  note. A new bank entry that matches exactly one counted manual entry
  (same security, kind and quantity, trade dates at most 3 days apart, the
  same settlement where both know one), which matches no other new bank
  entry, takes its place and id, keeping the user's fees, taxes, note,
  payment and a price or settlement the bank didn't give; ambiguous ones
  keep both (`Database::possible_duplicate_entries`). Unusable movements
  and positions (no positive quantity, no date, no usable name, another
  quantity kind than the security's, beyond the limits) are skipped and
  counted; `depot_synced_through` advances for a complete read even with
  unusable movements skipped (they would be skipped again on every sync and
  hold the range back forever). Movements with an amount of zero are
  transfers. A merge after which the holdings can't be computed is undone
  completely: entries taken over or reversed are restored, and everything
  the bank sent counts as skipped.

### One source per account

Each Kontofux account is linked to one connection at a time, and bookings
are never merged by their content across sources (two sources share no
identifier, and their texts differ or are missing). When a connection
reports an account another connection keeps up to date,
`Database::propose_account_links` says so: `LinkedElsewhere` for an equal
IBAN (the link's or the account's) under another connection of any
backend, also two FinTS logins of a joint account, of the same currency
(where both are known) and kind (securities account or not: a pocket of
another currency under one IBAN is another account); `MaybeLinkedElsewhere`,
a hint, for a bank account without an IBAN with the type, currency and
last four digits of its number of one kept elsewhere. The accounts page
(`kontofux_app::source_switch`, `bank_setup::row_choices`) asks which should
keep it up to date: keep the current source (the default; the bank account
stays unlinked), switch the account (`LinkDecision::Switch`), or keep it as a
separate account (`LinkDecision::Separate`, recorded as `Account.same_as`);
for a hint also "This Is Another Card". A switch is refused for securities
accounts and while a payment order of the account is `Sending` or `Unknown`
or an order at its connection is in doubt (unless it is known to be another
account's), `Database::switch_refusal`; its question lists what the
account loses (from FinTS to a plugin: transfers, standing orders,
statements, the bank's services; else its statement schedule).

`Database::switch_account_source` (also through `link_bank_accounts`)
replaces the link in one change, which the app makes with a backup before
it (`BackupReason::BeforeSourceSwitch`) and an undo: the old connection
keeps its other accounts and the finished orders' history; the new link
starts fresh, with `source_start` the day after the later of the old
link's `synced_through` and its latest booking on the account (banks book
on the next business day; at most 10 days later is believed),
`SwitchStart::Continue`, or a day the user chooses if it never fetched a
whole range (`SwitchStart::From`; preselected and the latest allowed: the
day it took the account over itself or the day after its latest booking,
whichever is earlier, else today, so no days are left to no source).
Its syncs (`Database::apply_sync_batch`,
`sync/overlap.rs`):

- leave out (and count, `SyncSummary::left_out_before_source`; the first
  sync after a switch says once how many the account has from its earlier
  source and how many it never had, `SyncSummary::switch_left_out`)
  entries dated before `Database::keeps_bookings_from`:
  `SOURCE_OVERLAP_DAYS` (10) before `source_start` while
  `Database::in_source_overlap` (until the link synced through
  `source_start + 10`, and as long as pending entries it brought in dated
  before `source_start` wait for their bookings, at most until
  `source_start + 30`), `source_start` itself
  after that, so an older range asked for later never brings the earlier
  source's days in twice. `sync::transaction_range` asks for no more than
  `Database::reads_bookings_from`: during the overlap six days more (twice the
  3 days bookings are compared over), which only serve to compare and are
  left out without a word. Every sync during the overlap reads all of these
  days again (within the first sync's 90), so no booking in it is ever
  at the lower edge of what was read;
- in the overlap (`source_start − 10` to 3 days past `source_start` or the
  account's latest booking of other sources, whichever is later), take a booked
  entry the usual rules (with the cross-source keys) don't recognise as the
  account's booking from another source (not one entered by hand) of the
  same amount near it only if that is the only one, day and counterparty
  agree (as for files, §9 "A file first, the bank second"), no other
  entry of the whole batch (also those left out, those after the overlap
  and pending ones) is that near to it, and the batch reported the days
  around it completely, or if it is one of equal payments paired one to one
  (there, too); such an entry is left out (counted as a duplicate)
  unless it succeeds a pending entry of an earlier source, then it is that
  one's booking; one that succeeds the new source's own pending entry goes
  with that entry, whose user data moves to the booking. A pending entry
  with such a booking near it is marked until it is booked. Every other one
  is stored and marked `POSSIBLE_DUPLICATE`
  (`SyncSummary::possible_duplicates`), unless no booking of another
  source is left over near the overlap (then none can be one), it is dated
  from `source_start` on with no such booking near it, or it succeeds a
  pending entry of the earlier source (that one hadn't booked it). At the
  upper edge, a copy of a booking of the last 3 days before a sync is stored
  and marked for good: another payment of that amount may still come, and
  what is stored is never taken away later;
- note on the booking a left out entry was taken for how this connection
  reports it (`sync/also_reported.rs`: connection, day, fingerprint, bank
  reference, and the counterparty for showing it; `ALSO_REPORTED_AS` in its `extras`, one per booking), also where
  a cross-source key recognised it. Every later sync recognises the entry by
  that as it recognises its own bookings, before the cross-source keys and
  the comparison above: whether an entry is the only one of its amount, or
  its key is unique, changes with what else a sync reads, and once decided it
  must not come back, nor may another entry be taken for that booking. The
  booking learns nothing from it. A booking an import brought in counts as
  reported by the bank from then on, so "Remove Import" keeps it: the new
  source wouldn't bring it again. (It also keeps one of the amount of a
  bank's booking the user deleted, at most 14 days from it:
  `ImportRemoval::bank_copy_deleted`.) The connection's id in the note isn't
  compared: one removed and set up again has another. A deleted booking keeps the note with its
  cross-source keys, so the other source's copy stays away too. An account
  0.0.8 left entries out of has no notes; during the overlap the next sync
  judges those days anew and adds them, and marks set before stay;
- from `source_start` on, take entries as for any link; pending entries of
  the earlier source in the range are replaced by the existing rules, and
  the user's edits move to their successor.

The sync's report notes the counts per account. Switching back is the
same procedure. An account kept twice is one account at the bank
(`Database::bank_account_of`, `twins_of`): importing a statement for it is
ambiguous, it is one recipient (its original) and none from itself, its
IBAN names the original in transfers, and bookings of the two are never
each other's other side; both count in totals, which the question warns of.

### File import (CAMT, MT940, MT942, OFX, QIF, ZIP, tables)

One reader and one mapping for synced statements and files: the library's
formats crate reads camt.052/053/054 (versions 08 and 02), MT940 and MT942
in the helper, and the adapter's `mapping/` turns them into the neutral
types for both, so a file and a sync of the same bookings give the same
transactions and fingerprints.

Every other format is read in the helper too, by `kontofux-import-readers`
(`WithFileReaders` around the backend, composed in the helper's `main.rs`;
the library isn't changed). `ImportFileRequest { format, kind, hints, data }`
names the kind (`Statement` or `Profile`) and `ReadHints` (encoding,
delimiter, QIF date order and currency) for a second reading after the user
corrected a guess. The answer is a `FileContent`:

- `Statements(ImportedFile)`: camt and MT94x by the backend; a ZIP archive
  of them (≤ 1 000 entries, counted in its end record and as directory
  entries anywhere in it before it is opened, no ZIP64, ≤ 64 MiB unpacked,
  ≤ 100:1 per entry of the bytes it really took, no archive inside, entries recognised by
  content only, names never used as paths, non-statements left out, at most
  1 024 statements per file); OFX 1.x and 2.x (one tolerant tag reader,
  nesting ≤ 32, a `FITID` reused within a statement or a placeholder is no
  reference, foreign-currency bookings and corrections left out and
  counted); QIF (bank, cash and card lists; the date order from a day above
  12, dots, or else `RequestProblem::AmbiguousDateOrder`; no currency, so
  `ImportedAccount::currency` is `None` and the amounts are in
  `ReadHints::currency`, euros unless the app says otherwise; the dialog
  refuses an account in another currency (`currency_hint`), and
  `Database::import_transactions` leaves out and counts any booking in
  another currency than the account's).
- `Table(TableRead)`: any other text (not binary): the encoding (byte order
  mark, strict UTF-8, else Windows-1252 or ISO 8859-15 told apart by the
  bytes they read differently), the dialect (every delimiter with and
  without quoting scored on the first 200 rows, by the widest run of rows
  with the same cell count, which also marks where a header may be), and
  every non-blank row as one string with its cells' end offsets. Cells are
  plain single lines (≤ 4 KiB, cut with "…"); a table has ≤ 200 000 rows,
  ≤ 64 cells per row (padding beyond is dropped), ≤ 4 M cells and ≤ 32 MiB
  of text. The app detects the header and maps the columns (`kontofux-import`,
  below) on the dialog's "Columns" page (`kontofux_app::import_table`), which
  also lets the user name a statement format instead, as for a file of no
  known format (`kontofux_app::import_dialog::read_outcome`). The rows travel only ahead
  of the response; the app checks the whole table and that the run of the
  dialect it was read with lies within its rows (another candidate's run
  counts the rows of its own split).
- `Profile(ImportProfile)`: a profile file (≤ 64 KiB, `kontofux_import::profile`'s
  strict TOML schema, `ImportProfile::check`).

A table's cells are mapped in the app by `kontofux-import`, total and
bounded functions on checked text:

- `detect` (once per reading, on the first 64 rows and a sample of 500
  after the header, so its cost doesn't grow with the file): a profile
  whose header is exactly a row's, with its preamble labels before it,
  decides everything (the user's profiles first, then the built-in ones);
  one that holds 75 % of the columns by name, among them its dates and
  amounts, gives the roles by name ("similar") if it reads the file (90 %
  of the sampled rows map with it, and its sign rule is the one the cells
  show), else the cells decide. `Detection::must_confirm` tells the dialog
  to have the user confirm the columns: always, unless a profile matched
  exactly and left nothing to ask. Otherwise the header is the
  row whose cells name the most roles (German and English words, umlauts
  written out compare equal) without a value among them, else the start of
  the dialect's run; trailing rows that aren't bookings (a total, a closing
  line) are a footer. Each column's role is scored from its header's words
  (strong), the share of its cells of the role's kind (strong: dates in one
  format, amounts, IBANs with valid check digits, BICs, currency codes, a
  few known status or direction texts, unique references) and its position
  (weak), and chosen best first, each single role once (a repeated currency
  column: the one after the amount). Date and amount columns below a
  confidence of 50 aren't chosen, nor is a reference (duplicate detection
  trusts it: only a profile or the user names one). Dates whose day and
  month could be either way round leave the format to the user, unless a
  dot separates them: those are read day first, as German banks write them
  (nobody writes 12.31.2026). Numbers follow the cells that only one format
  reads; where none decides and some read as different amounts (`1,500`)
  the user is asked, else (whole numbers) the delimiter decides. Status
  texts Kontofux doesn't know, an empty status cell among them, are asked
  too. The sign rule follows
  debit and credit columns, a Soll/Haben letter, a direction column (unless
  the amounts are signed), or the running balance (a fee deducted).
  Preamble rows give the account's IBAN, period and balance by their
  labels, for this import only.
- `mapping`: each row becomes a `RemoteTransaction` (as a sync's, so a file
  and a sync of the same bookings are duplicates), is left out by its
  status, or fails with its row, column and reason; nothing is guessed (an
  amount whose sign contradicts its Soll/Haben letter or direction,
  `-12,50 H`, fails).
  `Mapping::preview` maps the first 50 rows for the dialog,
  `Mapping::map_table` every row (on a worker) into an `ImportedAccount`
  (the preamble's IBAN, the bookings, the running balance after the newest
  booking, in the order of time the balances themselves show, or the
  preamble's), which `kontofux_banking_app::import::table_statement` turns
  into a `ParsedStatement` of format `ImportFormat::Csv`. A reference
  several rows share is dropped from all of them.
- Profiles: `Mapping::to_profile` keeps the header's names, the roles,
  formats and rules, status and direction texts, and only the preamble
  labels Kontofux knows (a preamble row may start with a name); `export`
  writes one as a profile file and refuses any text that looks like data
  (an IBAN, an amount, a date, an e-mail address, four digits in a row).
  The built-in profiles (`crates/kontofux-import/profiles/`, see
  `docs/import-profiles.md`) are trusted data compiled into the app, each
  tested against a made-up sample file.

Spreadsheets (XLSX, ODS, XLS) and PDF files are recognised and refused as
`Unsupported`. Whatever the readers return passes the protocol's validation
in the helper before it is sent, and again in the app. A test
(`kontofux-bank-helper/tests/dependencies.rs`) checks that the app links
none of these parsers (`csv`, `zip`, inflate, `encoding_rs`, `calamine`).

One dialog (`apps/gnome/src/import_dialog.rs`):

1. The file (≤ 16 MiB, `MAX_IMPORT_FILE_LEN`) is read on a worker thread
   and sent to the bank helper unread as `Request::ImportFile` (`--offline`,
   no state, no prompts, stoppable without asking), so a parser bug meets
   neither the GTK process nor bank login data. The adapter (`import.rs`)
   recognises the format from the content (an ISO 20022 document that
   holds no statement is `Unsupported`); the user chooses the format only
   when the helper reports `UnknownFormat`. Result: `ImportedFile { format,
   accounts }` → `kontofux_banking_app::import::to_parsed_statements` →
   `ParsedStatement`.
2. Account per statement (`Database::match_import_account`): equal IBAN, or
   — where one side has none — bank code + account number (zero padding
   ignored; a German IBAN counts as both). Different IBANs never match.
   Exactly one match is preselected; where the file names an account no
   account matches, "Create New Account" (second in the list) is; several
   (`Ambiguous`) or an unidentified statement are left to the user ("Do Not
   Import" preselected with a hint), never guessed. A new account
   (`kontofux_app::import_dialog::NewAccountDraft`) is prefilled from the
   file (`FileAccount`: IBAN, BIC, bank code and number, holder, currency)
   and named after its bank, which an offline lookup by bank code names
   later (filling in only what the user hasn't typed), else the holder or
   the IBAN; its group is that of an account at the same bank, else one
   named after the bank. A file without a balance offers to enter today's.
   Nothing is created before Import: `App::import_statements` creates the
   accounts, their groups and the entries as one change, with one backup
   and one undo (also for a file without entries). A preview per statement (new / possible
   duplicates / already imported / completed with more details / provisional replaced) runs
   `Database::import_parts` on `Database::account_snapshot` (that account only) on a worker
   thread (`kontofux_app::import_dialog::preview_import`).
3. Import (`Database::import_file`, through `apply_import`) applies the same merge as a
   sync (no range, so only superseded or clearly succeeded provisional
   entries are replaced), records the import, saves, and shows a summary. A statement's closing
   balance is taken unless the account has a newer one (dates after the
   import day count as missing; without a closing date the balance is taken
   only if the account's has no date either).

The mapping (`mapping/transactions.rs`, `mapping/accounts.rs`, rules in
their module documentation):

- Status: `BOOK` (or no status in a camt.053) → booked, `PDNG` (and every
  MT942 entry) → pending, `FUTR` → future; `INFO`, and no status in a
  camt.052/054, is information only: no transaction, but a record of its
  statement (below). In a bank's answer the part a document came in counts
  too: an entry of the pending part without a status, or with an unknown
  one, is pending.
- Date: the entry's booking date, else its statement's, else the value
  date; without any the entry is left out and counted.
- Amounts exactly (`Money`), never via f64; an amount the app can't hold
  exactly, an invalid currency or indicator skips its entry (counted in
  `skipped_entries`, shown to the user) instead of refusing the file.
- A batch the bank itemises becomes one transaction per part where every
  part has its own amount and the parts add up to the entry (in camt v02
  from `AmtDtls`); otherwise the entry stays one transaction.
- Counterparty: the library's (the other side; of a return the other side
  of the original payment; never the account itself).
- Bank reference: `AcctSvcrRef` (MT940 `//`), else `NtryRef` unless it is
  a number of up to six digits (an entry number within the statement); a
  part of a batch gets the batch's reference with its index (`ref#index`)
  unless it has its own. These strings are stored, so their format must
  stay stable.
- A German bank's proprietary code (`NTRF+166+9310+997`, DFÜ agreement
  appendix 3) gives SWIFT booking key, GVC (`transaction_code`, three
  digits), prima nota and text key extension — the values MT940 carries in
  `:61:` and `:86:` — from a part's own code, else from its entry's.
  `AddtlNtryInf` is the booking text, never the purpose; the purpose is the
  unstructured remittance (pieces joined by line breaks), else the creditor
  reference; `Purp/Cd` is the SEPA purpose code; the creditor id is read
  where the DFÜ agreement puts it (`Cdtr/…/PrvtId/Othr` of scheme `SEPA`).
- What a transaction has no field for goes into its `extras`
  (`mapping/extras.rs`, §2):
  - amounts: the original, settled, announced amount and the countervalue,
    exchange rates, amounts the bank names itself; fees and interest, in
    total and one by one (with the tax);
  - when: the time of the payment, of its acceptance (instant transfers) and
    of the booking, the settlement between the banks, the trade or period it
    pays;
  - where: the card (its number masked by the library) and the terminal;
  - who: the ultimate parties of both sides, who had the payment made, the
    counterparty's address, bank, account number and bank code;
  - what for: the structured creditor reference, invoices with their amounts,
    the purpose in words; the bank's words about the payment or a return;
  - references of every kind, also those of the booking where the
    transaction's is another;
  - codes: the ISO code (`PMNT/RCDT/ESCT`), and the proprietary code where the
    fields don't give it back; the reversal mark, the rules of the payment
    (`INST`, `CORE`);
  - the batch it is or is part of (message id, number of payments, total, its
    fees) and, where the batch stays one transaction, its payments (as many as
    fit, the others counted);
  - parts of an MT940 `:86:` that have no place or contradict what was used.

  What the bank says for a booking as a whole (amounts, fees, card) is taken
  for its only payment where that doesn't say it itself. What repeats a field
  or says nothing is left out: an amount equal to another one, a fee of zero,
  an entry number, a time of midnight on the booking's day, a settlement on
  the booking or value date, a reference equal to another, words that repeat
  the purpose or booking text, the holder's own name beside a counterparty, a
  bank code and account number that a German IBAN consists of. So an ordinary
  camt booking has only its ISO code, an MT940 one nothing. Recognising
  duplicates doesn't read them.
- An account number or bank code of the extras is only a text: it may be that
  of an invalid IBAN or BIC, and nothing is ever prefilled with it.
- Entries for information only, bookings without a date or with an amount
  the app can't hold, and the number and text of unreadable ones go into a
  `RemoteStatement`, dated by the closing balance or the last booking, with
  what the statement says as a whole (`mapping/extras/statement.rs`): id and
  number, period and time it was made, balances with their credit lines, totals,
  interest conditions, notes, and the account, holder, address and bank it
  names.
- With the balance (`mapping/balance.rs`): product (else that of the user
  parameter data), credit line, amount used,
  overdraft, pending balance (unless it is the booked one), due date, seizable
  amount, when it was booked, and the account's limits from the user parameter
  data, in general and for (instant) transfers. Zeros are left out.
- Account: by IBAN, else bank code and number (a camt `Othr/Id` written
  `BLZ/number` is split, and is never an IBAN); closing and available
  balance.

### Possible duplicates and Remove Import

Beyond the merge's own layers (bank reference, fingerprint and occurrence,
cross-source keys, deleted bookings), an import looks for possible
duplicates (`kontofux-core/src/import/duplicates.rs`): a new entry of the
file and a booked transaction of the account from another source (a bank
sync, another file format, an entry made by hand) that no entry is
recognised as (by any statement of the file: all are recognised before
any is paired), with the same amount and booking dates at most three days
apart (or one's booking date the other's value date). They are paired one
to one (also across the statements of one file), a similar counterparty
first, then the nearest date; a pair is strong if neither side has another
candidate (among all new entries of the file into the account) and the
counterparties are similar (words naming the kind of booking or a legal
form don't count) or the booking dates equal. The
preview lists them (`ImportOutcome::possible_duplicates`, each naming the
statement, the entry and the stored transaction); the user's
`DuplicateDecisions` (strong ones preselected "Skip") go with the import,
and a decision counts only for the very pair it was made for. An entry the
user skips is left out (`ImportCounts::skipped`), and the stored booking
stays as it is: the bank-synced row stays the reference. One nobody decided
about is imported, noted with `keys::POSSIBLE_DUPLICATE`: nothing is left
out unseen. So are the payments of a booking the account has as their total,
and such a total (§9 "One total, or each payment"); the user isn't asked about
those. The dialog (`kontofux_app::import_dialog::DuplicateChoices`)
previews every statement going into one account together, as the import
pairs them, again until it finds the pairs its decisions name
(`preview_with_choices`), and shows the pairs on a page of their own, each with a switch:
off (strong pairs start so) leaves the entry out, on imports it; only a
pair the user switched on counts as decided, so a weak one left as it was
is imported and noted. The Transactions list shows the note at the start of the
row's subtitle and first in the details; marking the transaction reviewed or
changing it takes the note off.

Every import is recorded (`Database::import_file` → `ImportBatch`, also
when it brought nothing new), and its new transactions name it
(`ImportedIn`). "Remove Import" (`Database::import_removal` says what it
would do, `remove_import` does it; `App::remove_import` as one change with
an undo, after a backup of the reason "Before an import") removes the
import's transactions that are still as it stored them, and hands those a
later import in the history holds too (recognised, or skipped as a possible
duplicate of it: `ImportedIn::also_in`) over to the first such import, with
the others still holding it. It keeps those the user worked on (`ImportRemoval::changed`: edited,
moved, a category, transfer mark, comment, reviewed mark, attachment, a
recurring-payment mark or a chosen depot link, or other content than the
fingerprint's) and those a
bank sync reported since (`reported_by_bank`: the next sync would not bring
them back). Nor does it remove what may be the last copy of a booking of the
bank's that the user deleted (`bank_copy_deleted`): one of its amount within two
weeks, the payments of a booking whose total was deleted, and the total of one
whose payments were, all or some of them. The last only if Kontofux numbered
those by the booking's reference (`reference#2`); a deleted payment with a
reference of its own, or of a booking without one, names no booking any more
(known limit: then the total goes with its import). The removed ones are not
remembered as deleted, so the file can
be imported again; their links (a payment order's match, a depot entry's
automatic link) go as with a deletion. The record goes when nothing of the
import is left; its counts stay what the import did. What the import
changed beyond its own transactions stays: details it completed, a balance
it took over, pending entries its bookings replaced, a payment order's
recorded state.

### Electronic statements

`Request::FetchStatements { connection, StatementsRequest { accounts } }` →
one `AccountStatementsResult` per account, in order; capability
`SupportedOperations::statements`, per account `AccountServices::statements`.
Documents travel only with checkpoints, so the bank never counts a document
as delivered that the app hasn't stored:

- Adapter (`documents.rs`): for each account the library fetches new
  documents up to the first answer that needs an acknowledgement; the
  adapter hands them to the app (`Operation::store_statements`: `Statement`
  frames, then a `Checkpoint`), in parts that fit one checkpoint (≤ 4096
  documents, ≤ 256 MiB); only when every part is stored does it acknowledge
  them, as the very next message to the bank, and fetch again while the
  bank has more (≤ 32 fetches per account). A document it can't hand over
  (not a PDF by its header, > 16 MiB) is left out of the acknowledgement
  (one receipt per document, the library's `Documents::leave_at_bank`): the
  bank offers it again, the others are delivered, so one such document
  can't hold back an account's later statements. A refused checkpoint
  fails the account with `NotSaved` and ends the operation without
  acknowledgement. The response says per account only how many documents
  were left at the bank (`AccountStatements { left_at_bank }`, the most of
  one fetch).
- With a sync (`FetchRequest::statements`, answered by `FetchedData {
  accounts, held_orders, instant_orders, statements }`): the same, in the
  sync's dialog, after the data of all accounts, the lists of held orders and
  the questions about instant transfers (`documents::fetch_with_sync`). The
  backend reports each
  account's turn (`Event::Progress`: `AccountData { account }`, then
  `Statements { account }`, by the index in the request; `LoggingIn` before
  the login), which the app names
  from its own data (`StepNames`, "Fetching statements for Giro") in the
  progress dialog and in the question a TAN brings (`Question::step`). The
  statements' session runs with `Asking::Skippable`: a TAN or approval
  prompt is marked `skippable`, and the user may answer `Answer::Skip`
  (`Operation::ask_tan` then fails with `Interrupted::Skipped`, which doesn't
  stop the operation). A skip cancels the challenge; for an account's
  statements that sends nothing, the library hands the dialog back
  (`Error::Cancelled`, the dialog kept), the call fails with
  `Failure::Skipped`, and the next account has its turn in the same dialog.
  Whatever else ends such a challenge but the user's Cancel (an approval the
  bank allows no further check of, a prompt unanswered in time) skips it the
  same way (`Session::give_up`); an unanswered prompt still ends the
  operation, so the accounts after it are `NotTried`. A bank may refuse the
  next account while the skipped challenge is open: a failure after a skip (also
  of a list of held orders) in the same request counts as skipped too (`statements::attempts_with_sync`),
  so skipping one account can't pause another. Documents stored and acknowledged before stay so; stored ones
  not acknowledged come again and are known by their content. Only a sync that
  fetches statements along, or lists of held orders that may ask, may mark a prompt skippable
  (`Request::may_skip`, checked by the client). Each account's result is
  `Fetched`, `Skipped`, `Failed` or `NotTried` (the operation ended before
  its turn); none of them changes the account data's results. Cancel ends
  the operation as anywhere: the account data are kept, the statements count
  as no attempt. Where the bank's parameters require a TAN for statements
  (`AccountServices::statements_tan_required`, from `HKEKP`'s or else
  `HKEKA`'s entry in `HIPINS`), the schedule dialog says so; an absent
  requirement is no promise. A request with statements alone (e.g. of a
  depot "Synchronize All" leaves out) is named by its bank while it logs in
  ("Fetching statements from Sparkasse", `StepNames::logging_in`), and a TAN
  for the login may be skipped too, which skips the statements of all its
  accounts and ends the dialog being opened (its end message is sent). The one way statements can cost a sync its account data is a
  helper that dies over them: the app then takes the statements as failed for
  that day, so the next sync runs without them.
- Schedule (`kontofux_core::statement_schedule`): `AccountLink::statement_fetch`
  has the user's schedule (none by default), the last attempt, its day and
  `Done`, `Failed`, `NeedsTan` or `Declined`, and `failed_days` (days on
  which fetching failed since it last succeeded). `is_due` compares calendar
  days only;
  `sync::plan` adds the accounts in scope that are due on the day the sync
  starts (none to a sync for older transactions). A fetch by hand counts as
  an attempt, too. What never reached the bank, a failed login and an account
  whose turn never came don't count (`statements::outcome_with_sync`,
  `outcome_by_hand`); neither does a cancel: the next sync tries again.
  `Failed` is tried again on the next day; failures on three days
  (`StatementFetch::FAILED_DAYS_TO_PAUSE`) pause the schedule until a fetch
  by hand succeeds (`StatementFetch::pause`, shown in the tab and the
  schedule dialog). A skipped TAN is `NeedsTan`: asked again on the next
  day, no failure (attempts stored as `NeedsTan` by development builds,
  whose syncs declined such a TAN and paused, count the same). A PIN the
  user declines for a connection contacted only for statements is
  `Declined`: that connection is skipped (not the series), and asked again
  on the next day. The app knows the PIN was declined from its own dialog
  (`Fetched::pin_declined`); a Cancel of anything else, such as the login's
  TAN, stops the synchronization. What went wrong with statements in a sync, and what was
  skipped, is a sentence of its summary, not a dialog.
- App (`kontofux_banking_app::statements::{pair, receive}`,
  `kontofux_app::statement_fetch`, `BankService::fetch` with a
  `DocumentStore`): at each checkpoint
  the new documents are written as encrypted blobs, added with
  `Database::add_statement` and flushed; `stored: true` only if every new
  document is kept (one whose account was removed meanwhile is not). A
  document is known only by its content (hash): banks may number two
  documents alike (a corrected statement), so one with a stored
  statement's year and number but other content is stored too, under a
  file name of its own (`statement-2026-004-2.pdf`). `Statement {
  media_type, data, year?, number?, period? }`.
- UI (`statements_view.rs`): the Statements tab, which every selection of the
  sidebar has. It lists the statements of the account, the group's or all
  accounts (`kontofux_app::statements_view`: `Scope`, `statement_items`)
  newest first with a heading per year; a row names its account where there
  are several. One `GtkListView`, filled only while the tab is shown: there
  can be thousands. New ones are marked; a row opens its document, buttons
  save a copy (see §5 "Attachment blobs"), delete it (after a question, with
  a backup before and an undo: `App::delete_statement`; the ones deleted within
  an hour share the backup before the first, see "Backups") and show what the bank
  has to tell with it. "Export All…" and, for a single account, "Import…" are
  in §5, too; "Delete Account?" offers the export and asks again afterwards. An account's context menu (for linked accounts and accounts with
  stored statements) and the badge of new statements on its row select the
  account and open the tab. "Fetch New" fetches the selection
  (`StatementScope::{All, Group, Account}`), but asks no bank that said it
  has no statements for an account. "Automatic Fetching…"
  (`statement_schedule_dialog.rs`, texts in
  `kontofux_app::statement_schedule`) sets the schedules; a line below the
  buttons says what is set. Documents left at the bank are reported
  ("waiting in your online banking"). "Import Transactions from File…"
  (camt/MT94x into transactions) is a different thing; its menu entry and
  dialog title don't speak of statements.

### Payments

Money leaves the account here; every rule below errs towards "nothing was
sent" being certain and "unknown" being said out loud.

**Availability.** Offered only when `Capabilities::verification_of_payee`
and the matching operations are set (`SupportedOperations::{transfers,
instant_transfers, dated_transfers, standing_orders,
standing_order_changes}`; `Capabilities` validation refuses payment
operations without VoP), and per account where the bank's `AccountServices`
don't say `NotOffered` (`BankDecides` and not yet reported are offered). Returning a direct debit
(`SupportedOperations::debit_returns`), changing the trusted payees
(`SupportedOperations::trusted_payees`) and the exemption orders
(`SupportedOperations::exemption_orders`) pay nobody: they need no VoP, but the
bank must have reported them.
Without VoP the UI explains why (`payment_dialog::unavailable_reason`).

**Rules (pure, `kontofux-model/src/sepa.rs`).** IBAN of a SEPA country
(length table, mod-97), BIC (ISO 9362 shape), payee name 1–70 and purpose
1–140 characters of the German SEPA character set (EPC basic Latin +
`ÄÖÜäöüß&*$%`), end-to-end reference 1–35 basic-Latin characters without
spaces, not starting with `/`, without `//`, not `NOTPROVIDED`; amount in
euro, > 0, ≤ 999 999 999.99; dated transfer and first execution tomorrow …
+365 days; standing order cycle 1–12 months / 1–52 weeks, day 1–30 or
97/98/99 (third-to-last, second-to-last, last day) monthly, 1–7 weekly; a
new order's first execution falls on that day, its last execution lies
after today, not before the first and at most 50 years ahead, on a day the
schedule runs (`sepa::scheduled_date_near` proposes the nearest).
`PaymentOrder::validate_draft` reports every problem by field. The neutral
`Validate` of every `OrderRequest` applies the same rules in the helper
(fail closed); the library checks the bank's own rules (lead days, the
rhythms and days of `HICDES`/`HICDNS`, which parts of a standing order may
change, dated changes) when it prepares.

**Held orders with a sync.** `FetchRequest::held_orders` names accounts and
which of their two lists to read (only along with account data; the answer is
`FetchedData::held_orders`). The adapter reads them (`listed::Along`)
in the sync's dialog, after the data of all accounts and before the statements,
and reports each (`Progress::{StandingOrders, ScheduledTransfers}`). Unless the
user wants an account's lists with a TAN (`HeldOrdersFetch::ask_for_tan`), it
asks with the library's calls that never cause a challenge
(`standing_orders_without_tan`, `scheduled_transfers_without_tan`): where
`HIPINS` demands a TAN for `HKCDB` or `HKCSB` the bank isn't asked at all, and
one that wants one all the same refuses (9075), which the library remembers, so
that it isn't asked again; both are `NeedsTan`. The lists that may ask for a TAN
come after those and after the questions about instant transfers, so that they
cost nothing that never asks. Their TAN is asked for as the statements' is: the
prompt may be skipped (`Request::may_skip`), the list is then `Skipped`, and the
dialog goes on. What the bank refuses after a skip, a list or statements, counts
as skipped, too, and pauses nothing. An answer without orders is a
list of none only if the bank says so (3010) or that it did what was asked
(0xxx): the library refuses any other, which is then `Failed`. A list for which
the response has no more room is `cut_short`. After a dialog lost over the pending transactions they don't log in again
(`NotTried`). What goes wrong is that list's own result (`Read`,
`NotOffered`, `NeedsTan`, `Failed`, `NotTried`); a failure that ends
the dialog leaves later lists and the statements `NotTried`, never the account
data. Of a sync's orders the references are removed: they are for looking at.
The log says how many orders a list has and how long it took, nothing else. The
app plans the lists for the accounts whose balances or transactions it reads
(no plugin's, no depot's, not for older transactions;
`kontofux_banking_app::held_orders`), each where bank and backend offer it and
a sync asks for it (`asks_for_held_orders`), and keeps what comes. If the
helper breaks down, the planned lists count as failed, and so do lists
`NotTried` after one that failed. Only the sync's summary says that a list
failed or that an older complete one stayed; no dialog opens for it.

**Instant transfers with a sync.** `FetchRequest::instant_orders` names up to
10 instant transfers sent before whose status was not final, by the bank's id
(only along with account data; the answers are `FetchedData::instant_orders`,
one each). The adapter (`orders::instant::fetch_with_sync`) asks once about
each, after the lists of held orders and before the statements, without a login
of its own. An answer about another id than the one asked for counts as none.
Nobody is asked for a TAN (`Session::run_without_tan`): where `HIPINS` demands
one for `HKIPS` the library doesn't ask the bank, and one that wants a TAN
unannounced (9075) isn't asked again in the form that would start an approval;
both are `WantsTan`, also for the transfers after it. A question that ends the dialog, and so costs the sync its statements, is
`EndedDialog`. Whatever else goes wrong is `NotAnswered`. The app
(`kontofux_banking_app::instant_orders`) asks about the open transfers of the
accounts whose balances or transactions it reads, the one asked about longest
ago first (no plugin's, not for older transactions). It records the answers and
tells a transfer that failed after all as a notice of the sync; the other
answers only show in the order's row. Where a question ended the dialog or the
helper was lost, all transfers asked about are paused until the next day, and
given up if that happens again before the bank answered
(`Database::instant_status_cost_something`). An error of the whole request
(mostly a login that failed before anything was asked) only pauses them.

**Kinds.** `OrderRequest::{Transfer(PaymentRequest { kind:
PaymentKind::{Standard, Instant, Scheduled(date), Internal} }), StandingOrder,
ChangeStandingOrder { held, order, effective }, SuspendStandingOrder,
DeleteStandingOrder { held, effective }, ChangeScheduled { held, order },
DeleteScheduled}`. Standing orders and scheduled transfers are listed on
request, too (`ListStandingOrders`, `ListScheduledTransfers`: a `HeldListing`,
≤ 1000 orders, each with `change/suspend/delete: Availability`, with how many
were left out and whether the bank cut the list, which the adapter tells by the
library's `Gap`s: only `EntriesLeftOut` leaves a list whole). An order on a
held order names it by `backend_ref`, an opaque reference the adapter
writes (`held_ref.rs`: `h1.` + base64url postcard of the bank's id, the
exact listed schedule and the listed document, ≤ 16 KiB; read fail closed),
because preparing is offline in another helper run than the listing and the
library needs the listed order. An order of a kept list has none: the views
(`kontofux-app/src/held_orders.rs`: `ListState`, the page, the time and what
is in doubt) open with the kept list, and an action on it fetches the list
again and goes on only with the one order there that has the same payment and
schedule or day (`ListState::find`; the first execution of a standing order
doesn't count, as some banks name the next one there); otherwise the user
chooses in the new list. Once an order was sent, a fetched list counts as a kept one.
Suspensions and deletions are made from the listing
(`PaymentOrder::for_held_order`: the listed values shown, only the bank's id
sent), never entered.

An internal transfer (`PaymentKind::Internal`, `HKCUM`) goes to an account the
bank keeps as recipient. The app offers one only where the bank reported the
service for the account and the payee is another account linked to the same
login (`recipients::offers_internal_transfer`), and checks that again before it
prepares and before it stores and sends the order
(`payments::check_internal`). The bank's own list (`HKCUB`) decides: the
library reads it right before sending, in the same dialog. If the payee isn't
among the entries that could be read, or the list needs a TAN (which nobody is
asked for; where the bank announces it the service isn't reported), nothing is
sent and the outcome is `NotSent` with
`RequestProblem::NotAnInternalRecipient`. The order has no BIC: the bank refuses
another one than its own, which the bank directory may not have. Nothing ever
turns an internal transfer into a normal one by itself: where the bank doesn't
take or refuses it (`payment_dialog::proposes_normal_transfer`; a refused TAN,
`PaymentOutcome::Rejected::over_tan`, is no such refusal), the form is offered
again with the switch off, and the normal transfer is an order of its own.

**Returning a direct debit** (`OrderRequest::ReturnDebit { order_ref, account,
payment, details, reason }`, `HKDSW`). `ListReturnableDebits` (`HKDSB`) answers
with a `HeldListing<ReturnableDebit>`: the creditor as payee, the amount
(positive), what identifies the debit to the bank (`DebitDetails`: day and time,
the bank's id, transaction code, mandate, creditor id, value date) and whether
it was returned. The list is never fetched with a sync and never kept. A return
carries the listed debit as it is, not a reference: the library builds the
bank's order from it, by the id or by the data as the bank wants it, and refuses
one the bank couldn't find before the review (`InvalidRequest`). The reasons are
`ReturnReason::{Disputed (MD06), NoMandate (MD01)}`. `OrderSummary::price` is
what the bank says it charges; shown in the review, not stored. A business
debit (transaction code 104) is refused by `ReturnableDebit::check_returnable`
and by `Validate`.

The app offers it only where the bank reported both services
(`AccountServices::offers_debit_returns`; nothing reported means no), and
`payments::check_return` checks that and that the debit wasn't returned before
(`Database::is_returned_again`) when it prepares and when it stores and sends;
`add_payment_order` has the last word (`PaymentOrderError::AlreadyReturned`).
The rule: no second return while the first may have reached the bank; wrongly
refusing one is the smaller harm. So a debit counts as returned if day and amount
are those of an earlier return and no creditor IBAN or id, reference or mandate
contradicts, blanks and case aside (`core::payments::returned`). The bank's ids don't count: some banks
number each list anew, so that another id proves no other debit and the same id no
same one. Two debits with the same data can't be told apart, by the list
neither; once one was returned, the other can only be returned at the bank, and
the texts say "or of one with the same details". A debit only announced when it
was returned, also for that very day, may be booked up to 5 days later. Returns count for every copy of an
account kept twice (`bank_account_of`).

A transaction's debit is found by the same comparison (`listed_debit_of`,
`booking_of_debit`): exactly one listed debit fits, it fits no other booking, and
both name the same creditor, reference or mandate, as a list may lack the right
one. An unknown outcome is settled in two ways, never as "not carried out", and
stays unknown in doubt:

- by the bank's list, if whole (`confirm_listed_returns`): it lists the debit as
  returned, no other debit and no other return fits, the id isn't another one, and
  the day it names isn't before the order's (without a day the ids must be the same);
- by the money coming back to the order's account (`match_returned_debits`): a
  booking the bank marks as return or reversal, with the amount and the debit's
  reference or mandate and nothing that contradicts it. Not if another booked debit
  of that creditor could be the one that came back, e.g. another month's of the same
  amount where the booking names only the mandate, or the creditor uses one
  reference for all. One that names only the mandate needs the account's bookings
  of the 13 months before, as an earlier debit may be missing otherwise.

What may fit is counted without regard to blanks and case; the one left must fit
exactly (`Compared`).

The view is
`returnable_debits_view.rs` in the frame of the held orders' views (its
`ListedItem` is no `HeldOrder`, as nothing is kept), its texts and rows
`kontofux_app::debit_returns`.

**Trusted payees** (`OrderRequest::TrustedPayee { order_ref, order }`, `HKPWE`,
`HKPWA`, `HKPWL`; the list is `HKPWB`): "Trusted Recipients", for which the bank may ask no
TAN. They belong to a login, so these requests name no account
(`OrderRequest::account` is `None`) and the stored order is a
`PaymentOrderKind::Other` with the connection and account 0.
`ListTrustedPayees` answers with a `HeldListing<TrustedPayee>` (the bank's id, the
entry's name, the payee's name, IBAN and BIC, each as far as the bank says it)
and what of an entry the bank lets a change touch (`TrustedPayeeParts`; `None` if
nothing). The list is never fetched with a sync and never kept.
`TrustedPayeeOrder::{Add, Change, Remove}` is the same type in the request, the
prepared order's summary and the review.

A change or removal carries the entry by its values as listed, no reference:
preparing stays offline in its own helper run. Sending logs in and reads the list
in the same dialog (`OrderRequest::compared_list`). Unless
exactly one entry has the id, and it is equal in every field, nothing is sent
(`NotSent`, `RequestProblem::ListedEntryChanged`); nor if the list can't be read, the
entry isn't in the part that could be read, or its TAN isn't given. In a list the
bank cut short, a second entry with the same id beyond the cut can't be seen: the
entry is then compared with the part that was read. An addition is compared with
nothing at the bank. The bank may so ask twice, and the TAN dialog says each time
what it is for (`Question::before_order`, see "Sending" below).

Where it is offered: `Database::lists_trusted_payees` and
`takes_login_order`, by the login's last report (nothing reported means
no); `payments::check_login_order` checks it again when it prepares and when it
stores and sends. `PaymentOrder::for_trusted_payee` makes the order from the list
just fetched only, also an addition (`LoginOrderRefusal::NoList`): the entry to
change or remove must be in it exactly once, and no other entry may say already
what is wanted. `add_payment_order` refuses one that comes to the same as another
of the same login that may have reached the bank and whose outcome isn't known
(`PaymentOrderError::SameOrderOpen`). The same login is the same bank code and
user id, not the same connection: one that was removed and set up again counts,
and an order whose connection is gone blocks every login, as nobody can tell
whose it was. Two orders come to the same even if only one of them names a BIC
(`TrustedPayeeOrder::has_result_of`).

An unknown outcome is settled only by a list fetched later
(`Database::confirm_trusted_payees`), never as "not carried out": an addition or
change by an entry that says what it wanted, if the list read before was complete
and had none (`keys::TRUSTED_WAS_NOT_LISTED`, kept with the order), a change only
if the new list is complete, too, and the former entry is gone; a removal by a
complete list without any entry for that account; and none of them if another order
came to the same. A list that looks as before
proves nothing. The view is `trusted_payees_view.rs`, opened from the connection's
page, in the frame of the held orders' views; its texts, rows and form
`kontofux_app::trusted_payees`.

**Exemption orders** (`OrderRequest::Exemption { order_ref, order,
listed_times }`, `HKFRA`, `HKFRN`, `HKFRL`; the list is `HKFRD`): "Exemption
Orders" ("Freistellungsaufträge"). They belong to a login as the trusted payees
do, and what both have in common is one code: `payments/login_orders.rs` of
`kontofux-core` (`LoginOrder`, `open_login_order`, `settle_login_orders`) and
`payments::check_login_order`. `ListExemptionOrders` answers with a
`HeldListing<ListedExemptionOrder>`: id, institution, period, amount, marital
status, what was used and is left, the day it was submitted, each as far as the
bank says it. `ExemptionChange::{Create, Change, Delete}` is the same type in the
request, the prepared order's summary and the review. All of it is tax data: no
type of it prints any in `Debug`, nor does `PaymentOrder` or `OrderSummary`.

- What can be ordered: `ListedExemptionOrder::held` is `None` for a certificate
  of the tax office, an entry without id or amount, one where the bank doesn't
  say at which institution it is (`ExemptionPlace::Unclear`), as an order on it
  could go to the wrong one, and every entry of an order of which the adapter left
  another entry out (`has_unread_entry`): the bank would change that one, too. A new order goes to the login's bank, a change or
  deletion to the institution the entry names. If that is another one than the
  login's bank, the order keeps it (`PaymentOrder::exemption_elsewhere`), and the
  review, the dialogs that authorise it and Payment Orders say so.
- A bank lists an order once for each year it holds and changes or deletes all of
  these entries by its id. The view has buttons only for the latest
  (`is_latest_in`), the order says how many the user saw (`listed_times`), and
  the review says that all go together.
- Right before a change or deletion the adapter reads the list again in the same
  dialog: one entry must say the same in every field but what was used and is
  left (`ListedExemptionOrder::is_still`), and as many entries as the user saw
  must have its id at its institution; else nothing is sent (`NotSent`,
  `RequestProblem::ListedEntryChanged`).
- The partner's consent is what the user stated with a switch that is off at
  first and off again whenever the marital status is changed. Nothing derives
  it: `ExemptionDetails::check`, `Validate` and the library refuse a joint order
  without it.
- No legal limit is known to the code or named in a text, as it changes with the
  law. An amount below what was used is the bank's to refuse.
- An unknown outcome is settled only by a list fetched later
  (`Database::confirm_exemption_orders`), and only if no other order came to the
  same: a new or changed order by an entry that says what it declared, if the
  complete list before had none (`keys::EXEMPTION_WAS_NOT_LISTED`), a change only
  if the former entry is gone from a complete list, too; a deletion by a complete
  list in which nothing may be the order.
- The stored order has everything in `OtherOrder::details` (keys 264–276), also
  what a changed or deleted one said before, and is listed in Payment Orders and
  kept in backups like every order.

The view is `exemption_orders_view.rs`; its texts, rows and forms are in
`kontofux_app::exemption_orders`.

The GUI: transfer dialog with an optional execution date, instant and internal
transfers where offered (`payment_dialog::InternalOffer` proposes the last for
each sender and payee until it is switched off for them); "Standing Orders"
(create, change from an execution on, suspend for n executions or until a
date, delete from a date) and "Scheduled Transfers" (change, delete) per
account (`held_orders.rs`, `standing_orders_view.rs`,
`scheduled_transfers_view.rs`); parts the bank won't change are greyed out.
The backend's capabilities are asked from the helper when first needed in a
run (not at unlock, which would start a helper in every run), callers
arriving meanwhile sharing that answer (`asked_once.rs`). "New Transfer" opens
through `payment_dialog::open_payment_dialog`, with a "checking" page while
they are asked; the lists of held orders open at once with what is kept and
ask before they fetch or change something (`payment_dialog::is_available`), so
a helper that fails hides nothing. "Payment
Orders" (`payment_orders_view.rs`) lists the newest 50 orders, every older one that needs the user's
attention (outcome unknown, executed after all, a failed instant transfer)
and the others a page at a time (`Listed`, GTK-free and tested), building an
order's detail rows on its first expansion.
The three forms share their payee rows (`payment_form.rs::PayeeFields`; the
IBAN, Bank and BIC rows with the bank directory lookup are `iban_rows.rs`,
which the address book's editor uses too). Its "Choose…" picker
(`recipient_picker.rs`, a sectioned, filtered `GtkListView` filled right
before it opens, with a height computed from the number of choices that a
search doesn't change, and dropped when it closes) offers the user's own accounts and the
address book (`kontofux-core/src/recipients.rs`: accounts in Kontofux in
euro with a SEPA IBAN, not depots, then the accounts outside Kontofux
("Your Accounts"), then the contacts by name ("Address Book"); never the
sending account, by id or IBAN; each IBAN once, so a contact whose IBAN
became an own account's shows as own). A choice only fills the rows
(`fill_plan`: name, IBAN and BIC replaced, a contact's default purpose
into a purpose row the user didn't type in and may change, focus on the
amount); a typed IBAN of one of them is named below the heading and fills
in the name unless the user typed one. What the app filled in (name, BIC
and purpose, `RowText`) is remembered while the row holds it: the next
choice replaces it and another IBAN removes it, like a BIC filled in from
the bank directory; spaces and case are no change of the IBAN. `IbanRows`
tells `PayeeFields` of another IBAN and of the focus leaving the IBAN row,
after checking it (`IbanHooks`), so recognition never depends on the order of
GTK's handlers; Enter in the picker's search picks the first match of the
text typed then (`first_match`), not of the list as last filtered. A payee
IBAN of the sending account is refused (`validate_input`). Names, IBANs and
notes are never logged; `RecipientChoice`'s `Debug` leaves them out.

IBANs are shown and held plain, letters and digits only (`iban_text.rs`,
GTK-free core and tested), so selecting, copying, dragging or the primary
selection give what a bank takes. The gaps between the blocks of four are in
a font: "Kontofux IBAN" (`iban_font.rs`) has the capital letters and digits
of Adwaita Mono and a wide form of each, the same glyph with 0.34 of the font
size more room on its right, swapped in by the OpenType feature `ss01`. The
IBAN's byte range gets the font as a Pango attribute, every fourth character
but the last the feature (`attributes`): in labels, row subtitles and titles
(rows have no API for their labels' attributes, so the label is found by its
stock style class and text; failing that the IBAN shows without gaps), in
combo items (a factory) and in fields. A feature rather than a second font
family: it doesn't split the text run, and one file can't be half missing.
Pango alone can't do it: letter spacing puts half its space before and half
after a character. Since the gap is part of the character's width, cursor,
selection, ellipsis and right-to-left text need nothing more. Characters the
font lacks (odd input in a field) come from the system's fonts. Its line
metrics are those of Adwaita Sans, GNOME's interface font, so a line is as
tall with an IBAN as without; there is one weight, bold is synthesised.

The font is installed with the app's data and added to GTK's font map at
startup, before the first widget (`pango_font_map_add_font_file`, Pango 1.56;
about a millisecond): only Kontofux has it. Pango from 1.57 on forgets added
fonts when GTK has it read the system's fonts anew (a font was installed
while the app runs); the app then adds it again. Pango 1.56 keeps the added
font, but stays with the system's fonts as they were then: fonts installed
while Kontofux runs are seen only after it is restarted. That concerns native
builds on a GNOME 48 system only; the Flatpak's runtime has a later Pango. If
the font can't be loaded or the file is damaged (Pango takes it, but finds no
font in it, so the app looks for the family), that is logged and IBANs show
like other text, without gaps. How it is made and licensed:
[development.md](development.md#the-iban-font).

IBAN fields (`connect_entry`) clean what is inserted on their text widget's
`insert-text` (the delegate: a row doesn't pass that signal on), dropping
spaces, dashes, dots and invisible joiners and upper-casing letters, also for
text the app sets, so GTK keeps the cursor and undo right; they no longer
reformat on leaving. Rows that show any value (`bank_setup::plain_row`, the
transaction details, the bank prompts) group a value that is exactly a valid
IBAN (`IbanText::detect`); texts that embed one build it with its range
(`IbanText::fill`/`join`). Screen readers get the IBAN in printed form
(`IbanText::spoken`, with spaces): accessible texts are never copied.

The address book (`address_book.rs`, main menu and "Edit Address Book…" in
the picker) lists the contacts sorted by name in a filtered `GtkListView`
(search by name, note or IBAN; a `rich-list` with separators, since
`boxed-list` styles only `GtkListBox`), listed anew while open after a
database change that may have touched contacts
(`Changed::may_touch_contacts`: `Change::Hidden`, or the whole ledger, as
after an undo; `KontofuxWindow::database_changed`). Its editor adds, changes and removes contacts through
`Database::{add,update,remove}_contact` with `mutate_with_undo`
(`Change::Hidden`: nothing in the main window shows contacts) and an undo
toast; a refusal marks the row of `ContactError::field()`. The same editor,
filled in, is "Save to Address Book…" on a transfer's result page
(`payment_dialog::offers_save`: accepted, and `recipients::is_new_payee`)
and "Add Payee to Address Book…" in a transaction's menu (filled from the
counterparty, completed by the transfer sent, `OtherSide::of`; offered when the menu opens); bank-supplied names are checked
like typed ones when saved. "Transfer To" (`transfer_shortcut.rs`: a submenu of
a linked account's context menu and of the transactions' "+" button's; what
that button does and has in its menu for the accounts shown decides
`kontofux_app::add_button::AddOptions`) opens New Transfer
with sender and recipient filled in (`present_transfer(window, from,
Some(recipient))` → `PayeeFields::choose`). Its items come from
`recipients::transfer_targets` (`sends_transfers`: linked to a FinTS
login whose bank doesn't rule transfers out, euro, not a depot; only own accounts, never contacts; a savings account with a valid
reference account offers only that one, built from the account itself
rather than picked from the picker's list, which lists an IBAN once under
the first account that has it; any other account every own account the
picker lists) and are rebuilt each
time the menu opens, so they follow accounts, links, references and other
accounts without a refresh; they activate `win.transfer-to` with target
`(tst)` (sender, recipient kind `account`, `other` or `contact`, id). Only
the shortcut is restricted.

**Lifecycle (`kontofux-core/src/payments.rs`).**
`Draft ⇄ Validated → Sending → Accepted | Rejected | NotSent | Unknown | Cancelled`,
`Unknown → Accepted | Cancelled`, and `Rejected | NotSent | Cancelled →
Accepted` only when a booking proves it (`PaymentOrder::executed_despite`);
nothing ever re-enters `Sending`. Every transition is recorded (`history`,
whose last entry is the state). A `PaymentOrder` is made only by
`validate_draft` or `for_held_order` (or decoded); its fields are private,
so what was validated and reviewed is what `begin_sending` stores and
sends. `NotSent { reason, bank_message }` says why an order never reached
the bank (not started, network, security, PIN, blocked, refused by the
bank's rules, unsettled orders, stale, cancelled, other).

**Prepare, review, submit** (`kontofux-banking-app/src/payments.rs`, app:
`payment_dialog.rs`, `order_review.rs`):

1. The draft is validated and the order's id reserved
   (`Database::reserve_payment_order_id`): it is the library's `OrderRef`,
   kept in the prepared order.
2. `Request::PrepareOrder` (offline): the library writes the order as the
   bank will get it and returns `PreparedOrder { summary, conversions,
   recipe }` — the summary of everything it sends (kind, date, debtor,
   payee name, IBAN and BIC, amount, purpose, end-to-end reference), every
   field it had to convert ("ü is sent as ue") and its serialized prepared
   order (`recipe`, ≤ 1 MiB, opaque to the app). A refusal carries a
   `RequestProblem` (character not accepted at a position, execution date
   outside `earliest`…`latest`, a part the bank won't change).
3. Before the review, `Database::similar_orders` finds orders of the same
   account, IBAN and amount that are open (sending, unknown) or were
   accepted in the last 24 hours; if there are any, the user is reminded
   ("Cancel" / "Review Anyway", no default). The review page shows the
   summary as sent (the account holder, BIC, end-to-end reference) and a
   "Sent Differently" group with every conversion; only an explicit "Send"
   button sends (no default widget, so Enter never sends; deletions have a
   destructive button).
4. **What was reviewed is what is sent**: one neutral rule,
   `PreparedOrder::check_describes(order)` (kind and dates, debtor IBAN,
   payee, amount, purpose as written or as its conversion says, BIC,
   end-to-end reference), applied by the app before the review page and
   before storing, and by the adapter before sending; the adapter also
   reads the recipe back and requires its summary and conversions to equal
   what was reviewed, its order reference to be the order's and, for an
   order on a held order, the held order's id to be the one the request
   names (the summary shows neither: two identical standing orders look the
   same). The library refuses a recipe prepared under other bank
   parameters (`Stale` → "review again").
5. `begin_sending` stores the order as `Sending` and the app **waits until
   the database is on disk** (`App::flush`); if saving fails, nothing is
   sent and the order is recorded as not sent.
6. `Request::SubmitOrder` (the order and its prepared order): the adapter
   logs in, settles tracked orders, and submits exactly the recipe; the
   library writes its intent durably (checkpoint) before the order leaves.
   `OrderResult { order_ref, outcome, payee_verification,
   payee_warning_accepted, instant_status }`. The outcome is the library's
   verdict (`order_fate` first, then the error): done → `Accepted`; in
   doubt → `Unknown` (also with a PIN refusal inside); cancelled before any
   authorisation → `Cancelled`; refused, wrong TAN → `Rejected`; any other
   failure before sending → `NotSent`. After a submission the record has the
   last word: a challenge left pending is discarded and the record's status
   (accepted / in doubt) taken over the error's, so no path reports an order
   in doubt as failed. Instant transfers: up to 10 status queries 3 s apart
   (`InstantStatus::{Executed, InProcess, Failed}`, kept on the order: an
   accepted instant transfer that failed moved no money, so "Payment
   Orders" shows it as such and the similar-order reminder doesn't count it
   as paid). `kontofux_app::instant_status` words it for the result page, the
   details of the matched transaction and "Payment Orders"; a booking never
   counts as received. For one in process `PaymentOrder::open_instant_status`
   gives the bank's id by which to ask again with a sync, for 14 days; the
   status only goes forward (`Database::record_instant_status`), and asking ends
   for good when the bank wants a TAN for it, when it cost a sync something
   twice, or when the account's link ends (`INSTANT_STATUS_GIVEN_UP`). When
   the order is removed, its matched transaction keeps the status and its time
   (`Transaction::kept_instant_report`).
   An error response, a lost helper or a killed operation →
   `Unknown`; only a request that never reached a helper counts as not sent
   (`BankFailure::sent_nothing`: busy, locked, unavailable, demo bank only,
   no sandbox, cancelled before it was sent, a connection of another
   backend, a login state that doesn't fit). `ClientSession` holds the response
   to the request's kind; `finish_sending` takes only a result naming the
   order, otherwise `Unknown`. The TAN, approval and payee dialogs restate
   the order from the request the app sent (`kontofux_app::bank_prompts::OrderContext`),
   not from the helper. A bank may want a TAN before it, for the login or for
   the list an order on a trusted payee or an exemption order is compared with:
   the backend says where it is (`Progress::{LoggingIn, TrustedPayees,
   ExemptionOrders, Order}`), and until the order's turn
   the dialog restates no order but says what the TAN is for
   (`Question::before_order`, `BeforeOrder`). The app believes the steps only in
   that order, and only the list it knows the request to be compared with
   (`bank_progress::order_step`): everything else counts as the order's turn,
   which is never taken back. The payee check always restates the order. While it runs, the progress dialog's "Cancel" (and
   closing the window) warns that the bank may already have the order.
7. `finish_sending` records the outcome, in the same change of the
   database as the backend's state and login report of the request
   (`BankService::run_recording`, `kontofux_banking_app::finished`), so
   one save holds all of them and a crash can't keep the record's definite
   answer while the order stays `Sending`. An unknown outcome is shown as such
   ("check with your bank before sending again") and never retried. Orders
   still `Sending` after a restart become `Unknown`
   (`recover_interrupted_payments`, right after unlocking, with a notice).
8. Every sync and statement import reconciles (`reconcile_payment_orders`):
   a booked entry of the account with the order's end-to-end reference and
   the negated amount, booked no earlier than the day before the order,
   claimed by no other order, and the only such entry → matched; `Unknown`
   becomes `Accepted`. Accepted orders are matched first; an `Unknown`
   order with a user-chosen reference is left to the user while another
   possibly executed order shares reference and amount (a retry). Orders
   recorded as `Rejected`/`NotSent`/`Cancelled` with a generated (`KFX…`)
   reference are matched too: they become `Accepted`, and the app warns that
   they were executed after all (a possible double payment). The user can
   resolve an unknown order in "Payment Orders" after checking. Where the
   bank doesn't name the payee completely, the matched transaction keeps the
   order's (`ORDER_PAYEE_NAME`, `…_IBAN`, `…_BIC` in its `extras`), at the
   latest when the order is removed from the history or goes with its account:
   it belongs to the transaction's details. Nothing is recognised by it.

**Tracked orders.** The library's order record is the backend's safety
net (written before an order leaves, so a crash at any point leaves the
order in it), the `PaymentOrder` the user's. The record keeps every order
the bank accepted until the app acknowledges it and every order in doubt
until the user has checked it; it reaches the app as `TrackedOrder { entry,
order_ref, status: Accepted | InDoubt { reason }, recorded_at }` in the
login report (`entry` is the backend's opaque reference of the record
entry, like every other `backend_ref`). `kontofux_banking_app::orders`
(pure, table-tested) decides
per entry: accepted + order `Sending`/`Unknown` → `Accepted` ("the bank
accepted it"); accepted + order final → settle; in doubt + `Sending` →
`Unknown`; in doubt + `Unknown` → keep until the user resolves it or a
booking reconciles it, then settle; an entry the app has no order for →
"Payment Orders" lists it as a bank order Kontofux doesn't know, with
"Dismiss". Settled entries go to the backend with the next request on the
login (`settled`, by entry so that entries without a readable reference can
be settled too; `BankConnection::{tracked_orders, settled_orders}`), which
removes them before anything else. The order a request is sending is left
to its own result. A full record (32 entries) refuses new orders
(`OrdersUnsettled`: a dialog lists the open orders and leads to "Payment
Orders"). Rejected, not sent and cancelled orders are never in the record.
Removing a connection forgets its record; the confirmation says how many
of its orders are not settled yet.

**Verification of Payee.** The adapter asks `Prompt::PayeeVerification`
with the bank's result and its notice verbatim; a pending check is polled,
never shown; a result that needs no confirmation is shown in the TAN or
approval dialog.

Some banks give the result of a single transfer only in a payment status
report (pain.002). `challenge/payee_report.rs` reads it, in the helper's
sandbox and within the library's `Limits`. It is a match only if every status
the report has (document, block, payment) is `RCVC`, it lists at most one
payment, the end-to-end reference and payee IBAN it names are the order's, and
it was read without any deviation. The library's reader keeps one of a repeated
element without saying so; therefore the raw document is searched before a match
counts, and one that repeats a status, its group or what names the payment, or
has a status with any other text, is no result. What stays invisible: a result
the bank sends inline *beside* a report is dropped by the library, so the report
alone decides. The library's `PayeeReport` isn't used: it
leaves out statuses that aren't results of a payee check ("pending",
"rejected"), so a contradiction could become a match. No match, a close match
and "not possible" count as soon as one status says so. Everything else
(unreadable, several payments, another payment, `RVCM` without saying which
mismatch) is no result: `PayeeCheck::result` is `None` and the helper logs why,
naming nothing of the payment.

No result is never left out: the payee, TAN and approval dialogs and the result
page say that Kontofux couldn't read it, in warning style. As the stored
`PayeeVerification` has no value for it, the order keeps none and the key
`PAYEE_CHECK_UNREADABLE` in its `extras` (an order of 0.0.8 or older that was
confirmed without a result had an unreadable one, too).

The dialog (`bank_prompts::payee_dialog`): heading by result, the bank's
message, the account holder's name for a close match, a warning that the money
may go to someone else, "Cancel Payment" and a destructive "Send Anyway". Only
a verified match the bank wants confirmed all the same
(`PayeeVerificationPrompt::is_warning` is false) has no warning and a plain
"Continue"; "no deviation reported" is no verified match. No default response
in either, Escape cancels. Beside a TAN or an approval, everything but a match
and "no deviation reported" is in warning style. The result is stored on the
order, and that the user sent it anyway only if there was a warning
(`ClientSession` records it from the user's own answer).

**Correct and Try Again** on the result page of New Transfer
(`payment_dialog::offers_correction`) goes back to the form as it was left
(after an internal transfer the bank doesn't take with that switch off):
only where the order is recorded as cancelled, rejected or not sent, never
where the bank may have executed it, nor while unsettled orders block new
ones. The review with its prepared order is dropped, so the next attempt is
an order of its own, with a new id, reference, review, payee check and TAN; the
earlier one stays in "Payment Orders".

### Data mapping

- Backend amounts → `Money` exactly, never via f64 (see "File import").
- Accounts are resolved by `backend_ref`, fail closed (see "Backend state
  per login").
- The bank's booked balance is authoritative and sets `balance_date`; the
  available amount → `available_balance`.
- Account linking (`kontofux-core/src/bank_link.rs`): an account already
  linked through the connection is recognised by the backend's reference
  (`AccountLink::backend_ref`), else IBAN, else account number +
  sub-account. Otherwise an *unlinked* Kontofux account is proposed by
  normalised IBAN, else bank code + account number (zero padding ignored;
  differing IBANs never match); several candidates, or one candidate for
  several bank accounts, are left to the user. Each Kontofux account has at
  most one link; decisions are applied all or nothing (currency must match;
  new accounts start at zero in the bank's currency and get the bank's
  identifiers; linking only fills empty identifiers). Removing an account
  removes its link.
- What the bank offers per account (`services.rs` → `AccountServices`:
  balance, transactions, statements, transfers, instant and scheduled
  transfers, standing orders and their changes as `Availability::{Offered,
  NotOffered, BankDecides}`, payee verification, lead days, standing order
  change rules and dated changes/deletions, retention days of the format
  read, statements of holdings with their TAN need and depot movements,
  whether electronic statements always need a TAN; the services added since
  as `MoreServices`, an account's and in `LoginReport::services` the login's,
  kept with the connection)
  replaces any knowledge of library or bank versions.
- A depot's holdings and movements (`mapping/securities.rs`): the
  library's decimals are the model's `Decimal` one to one (scale kept),
  amounts go through the same exact `money()`; a price per unit keeps its
  currency, a percent price has none; a nominal amount is in the currency
  the position's details name ("Depotwährung", not `STK`/`KON`), else that
  of its last market value (banks list the security's own currency last),
  and a movement's in the currency of its security in the holdings read
  in the same dialog, else that of its settlement amount. ISIN and WKN are
  kept where valid, the name is the bank's description (≤ 256 bytes), the
  bank's type code ("Wertpapierart") is kept unmapped (≤ 35 bytes); the
  price of a movement is the price its security has in the statement;
  the price date is the price's quote date; the bank's purchase price and
  date come from the position's details. What can't be represented (a
  value beyond the range, a nominal amount without a currency, a movement
  without a date, a security neither identified nor named) is left out and
  counted, as is what the library couldn't read; a market value that
  can't be represented is left out of its position and makes the holdings
  incomplete, as does anything the reader noticed about a value or an item
  (`Severity` above `Notice`). Over a response, positions and movements
  beyond the protocol's limits are left out, counted and mark the data
  incomplete. All of these are kept as records, with everything the bank said
  about them.
- What it says about a depot beyond that goes into the `extras`
  (`mapping/extras/depot.rs`): of a position the accrued interest and its days,
  the exchange rate, values `Money` can't hold, what kind of price it is, its
  source, market and time, and its parts (blocked, on loan, pending, …) with
  custody, place, country, depot key, end of a block and notes; of a security
  the issuer's country and industry, maturity, interest rate and the terms of a
  contract; of a movement the accrued interest, the price's source and the
  times; of the statements their number, when they were made, their period, the
  totals of parts that don't add up, how much of each security there was before
  and after, and how many items couldn't be read (the library doesn't give
  their text). Nothing is kept for an ordinary position: one part, all of it
  available, at a market price without a source. The messages of one statement
  (pages with the same number) are one.
- An accepted order's identification, the bank's processing reference and the
  exact state of an instant payment, the bank's words about the payee check, and
  whether its result couldn't be read (`orders/mod.rs`); of a document (`documents.rs`) its id, the day it was made,
  the names, IBAN and BIC on it, its file name (only a text, never a path), the
  notes on the closing of the account, on terms, and the advertisement. The
  receipt code isn't kept: it is valid for one answer of the bank.
- Every key the helper may send is sent in `tests/inventory.rs`, for documents
  that say all of it.
- Not kept, on purpose: page numbers and whether more pages follow, the
  account a depot's statement names (the one it was asked for), what the reader
  noticed about the form; the own side's address and bank in a booking (the
  account's); the bank's legal notice about a payee check (shown before
  sending; the result is kept).

### Dev mode: the demo bank

`--dev` never talks to a real bank. The app starts the helper with
`--demo-bank <ca.der>` taken from `KONTOFUX_DEMOBANK_CA` (an absolute path
to `kontofux-demobank/var/tls/ca.der`), and refuses
(`BankFailure::DemoBankOnly`) every request naming a bank server unless the
variable is set and every server is loopback
(`kontofux_model::fints::is_loopback_server`, also checked in the setup
form and the adapter), and a bank lookup without it (only the demo bank's
directory answers in dev mode); other requests naming no server run
without it (capabilities then say plain `kontofux-fints`). The
helper reads the CA before sandboxing and pins it (no system roots), accepts
only loopback hosts and opens only their ports. The demo directory
(`demo.rs`) knows `99912345` → `https://127.0.0.1:3443/fints/demo` and
`99987654` → `…/legacy`; logins send the demo bank's `DEMO_PRODUCT_ID`,
never the built-in registration. Capabilities say `kontofux-fints (demo bank)`. Without
the demo bank running, dev mode works as before (demo data); bank
operations fail with a network error. Release runs never pass
`--demo-bank`; a developer who wants a real bank uses a non-dev run with a
throwaway `XDG_DATA_HOME`, by hand.

### Dev mode: the offline demo bank

To try transfers in dev mode without the demo bank, the helper has a
second backend, `kontofux-banking-demo`, run with `--demo-offline` (no
other option allowed, no network at all: the sandbox of `--offline`). It
answers like a bank and sends nothing, and keeps nothing (no backend
state, no record of orders):

- every request that would talk to the bank asks for the PIN (any PIN is
  accepted, and reported accepted, so "Remember PIN" works);
- a sync finds nothing new (no balances, no transactions in the range;
  booked entries are never removed by a sync, so the demo history stays);
  electronic statements: none; the login lists the demo accounts and one
  TAN method ("Demo TAN"). A sync reports what the demo bank offers;
- orders are prepared like a bank checks them (an account of the demo
  login, execution dates and schedules within the SEPA limits from the
  local date on, as in the app's forms (read before the sandbox applies,
  which hides the time zone), a held order the bank lists); the recipe is the order itself, encoded, and the
  order is "sent" only if preparing it again today gives exactly what was
  reviewed;
- sending asks the PIN, then Verification of Payee from a built-in table
  of the demo data's holders (`kontofux_model::offline_demo::HOLDERS`:
  the same name is a match, nearly the same a close match naming the
  holder, another name no match, an unknown IBAN not possible; anything
  but a match is the real payee warning), then a TAN (any six digits,
  `000000` refused: the order is rejected) or, from 1,000.00 € on, an
  approval "on another device" that arrives by itself after three
  seconds; declining anything cancels the order (nothing was sent). An internal
  transfer goes only to an account of the demo login, without a payee check or
  a TAN;
- the main account lists one standing order (the demo data's rent) to
  try changing, suspending and deleting; there are no transfers on a later
  date. A sync brings both lists along.

What the demo database and the backend share (backend id
`kontofux-demo`, the server `https://demo.invalid/`, the login, the
accounts and the holders) is `kontofux_model::offline_demo`. The backend
serves only connections naming that server and login and refuses any
other before asking anything.

A newly created dev database (`Database::seeded`) has the connection
"Demo Bank (offline)" of backend `kontofux-demo` (no backend state: the
backend keeps none), linked to the demo's checking and savings accounts,
whose IBANs are the demo login's; so New Transfer, "Transfer To" and the
recipient picker work in dev mode. Dev databases created before keep
what they have (no migration adds it). The app chooses the helper's mode
in one pure function, `kontofux_app::bank_service::helper_mode`, from the backend the
database names for the request's connection (`stored_backend`; a login the
demo connection shares with another connection counts as the demo's) and
dev mode: a connection of `kontofux-demo` runs with `--demo-offline` in
dev mode and fails with `BankFailure::DemoOnly` outside it, before any
helper starts; every other request goes the way described above, in both
modes. After the handshake the app checks that the helper runs the
backend its mode is for (`runs_expected_backend`: the demo backend exactly
for `--demo-offline`), and `admit` sends a request only to the backend
its connection belongs to. Capabilities (and with them the payment
dialogs' choices and About → Troubleshooting) always come from a helper
without `--demo-offline`.

### Security

The threat model (assets, attackers, trust boundaries, mitigations and
residual risks) is `docs/threat-model.md`. In short:

- The helper is sandboxed (`docs/threat-model.md` §6): it reads only an
  allow list, writes nothing, connects only to the bank's server port and
  DNS (requests that never talk to the bank get no socket at all), starts no
  programs and can't trace the app.
- Both processes treat each other as untrusted: frames are length-checked,
  payload buffers grow with the data received (never by the announced
  length), messages are validated in both directions. Every parser of
  untrusted input has mutation tests (`robustness`, `kontofux-fuzz`) for
  panics, hangs and oversized allocations; the library fuzzes its readers
  too.
- Secrets: PINs, TANs and the password are read from GTK entries without
  intermediate copies into zeroize-on-drop memory; frames and the encoded
  database are built in exactly sized, wiped buffers. No core dumps of
  either process. The adapter asks the PIN once per operation and erases a
  refused one; it is persisted only if the user turns on "Remember PIN".
- The library's state lives only in the encrypted database (one record per
  login) and in the helper's memory during an operation.
- Supply chain: `deny.toml` (cargo-deny in CI): RustSec advisories, licenses
  compatible with GPL-3.0-or-later, no OpenSSL/native-tls and no second
  crypto provider (`ring`).
- Bank-supplied text is untrusted: plain text, escaped, never markup.
- Logs: the bank dialogue only as the library's redacted trace, and only
  when `bank_trace` is named (§11); no account data in the journal.
- FinTS product registration: built into the bank helper only, obfuscated
  (not secret: it goes to every bank), never shown or logged, scrubbed from
  bank texts; a build without it contacts no bank (docs/building.md).
- Payments require Verification of Payee support (see "Payments").

### Design decisions

The reasoning behind the online banking design, for whoever changes it:

| Decision | Reason |
|---|---|
| One adapter crate names the library, using its stable API only | dependency inversion (§10); the library's internal tiers must never be reached (`tests/tier.rs`) |
| Keep the helper process, one per operation | network, TLS (aws-lc is C) and parsing of bank data stay out of the process holding the decrypted database; crash, hang and memory isolation; kill-on-cancel for a blocking transport |
| The library's state is one `BackendState` per login, its bytes the library's record | the record (state, pending challenge, order intents) must be replaced atomically; the encrypted database is the only place for bank data at rest; a helper sees only its own login's data |
| Durable write-ahead through the `Checkpoint` round trip | the library needs a durable intent before an order leaves; e-statements may be acknowledged only after the app stored them |
| Challenges stay inside one helper run | a resumed challenge needs the PIN and the open dialog; reading calls can't resume across processes |
| The adapter polls decoupled approvals itself | the library never sleeps; the bank's `wait` and `polls_left` must be respected |
| Every order is two-step: prepare (offline, conversions visible) → review → submit the prepared order | what was reviewed is what is sent, including how the library converted it |
| The order record surfaces as tracked orders, settled at the next operation | crash-safe in both directions without extra helper runs |
| An approval's status requests are recorded best effort, no checkpoint | the record holds the approval until then, and an approval given up is an order in doubt: a long approval costs no durable write per check |
| An order's outcome is recorded in one change with the backend's state and report | one save holds them all: a crash can't keep a definite answer in the record while the order stays `Sending` |
| Capabilities split into static backend capabilities and per-account services | what the bank offers replaces version knowledge |
| File import runs in the helper with the library's readers | one parser and one mapping for sync and files: identical fingerprints, no parser in the app |
| Dev mode talks only to the local demo bank over pinned TLS | the full stack (TLS, sandbox) without a real bank; no test-only code in shipped binaries |
| Held orders carry the listed order in their `backend_ref` | suspensions, some deletions and every change of a standing order need the listed document, and preparing runs in another helper run than the listing |
| Order ids are reserved before preparing | the prepared order carries the library's `OrderRef` |
| Tracked orders are settled by record entry, not by order id | entries without a readable reference must be settleable too |
| Removing a login is deleting its state in the app | no bank contact needed; nothing else holds login data |
| Provisional entries keep what the bank announced (`Pending`, `Future`) | a future-dated entry (camt `FUTR`) is neither booked nor pending; it is shown as such and replaced like a pending one |
| From 0.0.1 on, stored data stays readable | users' settings files, databases and attachments of every released version keep loading: a schema change comes with a migration and a test that loads data the previous version wrote, a removed setting is ignored when read; data paths and the app id never change. The app-helper protocol is internal (both are installed together) and changes with `PROTOCOL_VERSION` |
| From 0.0.8 on, plugins keep working | the plugin world (`kontofux:plugin@1.0.0`), the manifest and the bundle format change only by additions: a new world gets a new minor version and a folder of its own, every released world stays as it is and the host serves all of them; a new manifest key is optional, and an older Kontofux, which refuses keys it doesn't know, reads `api` and `min_kontofux` first and says it needs a newer Kontofux; limits are only relaxed; data without a field goes into documented extras keys; breaking changes need a new world major version, which only a new major version of Kontofux brings, and security fixes are the one exception, announced in the CHANGELOG (docs/development.md, "Changing the plugin interface") |

Open: updating the bank directory between releases (today it is the
library's embedded list).

## 10. How to replace the banking backend

kontofux-fints is today's backend, but Kontofux's data, sync logic and UI
must not depend on it. The boundary:

```
kontofux-app ──protocol──► helper process
(BankService; the apps:          │  composition root: picks the adapter
 its BankShell)                  │
      │                          │
      ▼                          ▼
kontofux-banking ◄──implements── kontofux-banking-<backend>
(BankBackend, Operation,         (the only crate that knows the backend
 protocol, service, client,       library; maps it to the neutral types)
 capabilities, order rules)
      │
      ▼
kontofux-model (BackendId, ConnectionKind, backend_ref, BackendState, AccountServices, TrackedOrder)
```

Rules that keep the backend replaceable:

- `kontofux-model`, `kontofux-core`, `kontofux-banking`,
  `kontofux-banking-app`, `kontofux-app` and `kontofux-gnome` contain no
  backend names,
  types or concepts. Protocol concepts (FinTS bank code, user id, TAN
  method, HHD_UC) are fine: every implementation of the protocol has them.
  `crates/kontofux-bank-helper/tests/dependencies.rs` checks that the app's
  graph contains no crate of the library's family (`kontofux-fints*`) nor
  its TLS stack, and `kontofux-banking-fints/tests/tier.rs` that the
  adapter depends directly on the library's application API alone.
- Backend identifiers cross the boundary only as opaque `backend_ref`
  strings (logins, accounts, held orders, the entries of a backend's record
  of orders) and backend data only as
  `BackendState` bytes per login, both tagged with the backend's
  `BackendId`. Only the adapter that owns them interprets them, and it
  reads them fail closed: they come back from the database. The app sends
  a request on a connection only to a helper running the connection's
  backend (`login_states::owner_check`; else `BankFailure::OtherBackend`,
  "set the connection up again").
- Interaction with the user goes through Kontofux's own prompt types (PIN,
  TAN variants, approval, payee verification, choices, progress), never
  through the backend library's dialog model.
- What a backend can do is reported through the neutral capability model
  (`Capabilities`) and what the bank offers per account through
  `AccountServices`; the UI gates features on them, never on library
  versions.
- Orders are prepared and submitted as neutral `OrderRequest`s with a
  `PreparedOrder` whose `recipe` only the backend reads; the neutral
  `check_describes` holds it to what was reviewed. A backend's own record
  of orders reaches the app as `TrackedOrder`s.
- Tests of the neutral layer use a fake `BankBackend`; each adapter tests its own mapping (the
  kontofux-fints adapter against the library's mock bank, no network).
  The app's driver (`BankService`) is tested headlessly against the bank
  service in-process (`crates/kontofux-app/tests/bank_service.rs`: a test
  backend with the offline demo backend's answers, over pipes).

To add or switch to another backend:

1. Create `kontofux-banking-<name>` implementing `BankBackend`, with a new,
   never-changing `BackendId`. Implement `capabilities` (claim only what is
   implemented; payments only with Verification of Payee) and whatever
   operations the backend supports; the rest keeps the `Unsupported`
   defaults.
2. Map the backend's objects to the neutral types through the `Operation`:
   persistent state per login with `backend_state`/`store_state` (also when
   an operation fails) and `checkpoint` where something must be durable
   before going on; statements with `store_statements`; what the bank
   offers and the backend's open orders with `report_login`, the orders the
   app settled from `settled_orders`; references as `backend_ref` strings;
   amounts exactly as `Money`; user interaction with the prompt methods
   (`ask_secret` for the PIN, `ask_tan`, `await_approval`, `confirm_payee`)
   and events (the bank's text as `Log`, the backend's own reports typed,
   for the app to word); cancellation with `is_cancelled` or
   `on_cancel`. Test it with `kontofux_banking::testing::ScriptedInteraction`
   (feature `testing`).
3. Construct the adapter in `kontofux-bank-helper/src/main.rs` instead of
   `FintsBackend` — with its transport: today the adapter's
   `HttpsConnector` (and, in dev mode, its `DemoBank` with the certificate
   read up to `demo::MAX_CA_LEN` before the sandbox applies) — and give the
   helper's sandbox what the new backend needs (`docs/threat-model.md` §6)
   — no more: its policy is `kontofux_sandbox::policy::BANK_HELPER`.
   The sandbox's defaults are FinTS's (its `service_ports`: 443 and 53),
   and the helper's tests connect through the adapter's `HttpsConnector`.
4. Nothing in `kontofux-core`, `kontofux-banking-app`, `kontofux-app` or
   `kontofux-gnome` changes, and neither does the file format. Existing connections keep
   naming the backend that created them (`BankConnection::backend`); moving
   a connection to the new backend means setting it up again there —
   accounts, transactions and history stay, and account links re-match
   through their IBAN/account-number fallback. The old backend's states are
   removed with the old connections.

## 11. Logging

`apps/gnome/src/logging.rs` installs the `log` backend: records pass a
per-target filter and go to GLib's structured logging (`GlibLogger`, domain =
log target), i.e. to the journal or stderr. Defaults: Kontofux's own targets
(`kontofux`, `kontofux_*` but the banking library's `kontofux_fints*`) at
`info`, every other target at `warn`.
`KONTOFUX_LOG` applies directives on top (`level` or `target=level`,
comma-separated). A bare level only changes Kontofux's own targets; other
libraries, whose info/debug messages can contain account data, only get
more verbose through an explicit `target=level`. GLib additionally hides
info/debug messages unless their domain is in `G_MESSAGES_DEBUG`. Never log
`Debug` output of bank data.

Other libraries' `Error` records are handed to GLib as warnings
(`logging::glib_level`): `log`'s `Error` becomes GLib CRITICAL, which means a
programming error in the app. Kontofux's own targets keep their level.

The filter itself (`LogFilter`) lives in `kontofux_banking::log_forward`,
because the bank helper applies the same rules (it inherits `KONTOFUX_LOG`)
before sending its records to the app, one line each on its standard error;
the app logs them again under their original targets (§9, "Bank helper
process"). The bank dialogue appears only as the library's redacted trace,
which the adapter forwards under the target `bank_trace` when
`KONTOFUX_LOG=bank_trace=debug` names it (not one of Kontofux's own targets,
so a bare level never turns it on); the library's `unredacted-trace` feature
is never enabled. Failures reach the journal through their error's
`detail`: the failure and the bank's result codes, never the bank's text
(`kontofux-banking-fints/src/errors.rs`). The library's crates
(`kontofux_fints*`) are another library, not Kontofux's own targets.

## 12. Build, tooling and packaging

- **Build configuration**: `apps/gnome/src/config.rs` is a normal source
  file. The version is the workspace's (`Cargo.toml`, inherited by every
  crate; meson.build repeats it, checked at `meson setup` and by a test
  with the metainfo and the changelog). Meson passes install paths to
  `cargo build` as environment variables (`KONTOFUX_LOCALEDIR`,
  `KONTOFUX_PKGDATADIR`, `KONTOFUX_BANK_HELPER`, read with `option_env!`); a
  plain `cargo build` falls back to the `/usr/local` prefix. Nothing in the
  source tree is generated by a build (the bank helper's build script
  writes only into cargo's `OUT_DIR`).
- **Meson**: the root `meson.build` holds the project (its version, the C
  compiler check) and enters `apps/gnome` (the cargo build and test, the
  GResource bundle, the IBAN font from `assets/fonts`, and `data/`) and
  `po`. It builds the workspace with `cargo --locked` and installs
  `kontofux` to bindir and `kontofux-bank-helper` to libexecdir; it checks
  for a C compiler at configure time (aws-lc compiles C), and keeps an
  existing `CARGO_HOME` (Flatpak) or uses one inside the build directory.
  The kontofux-fints library comes from the sibling checkout
  `../kontofux-fints` (`docs/building.md`).
- **Formatting**: `rustfmt.toml` (`max_width = 120`,
  `use_small_heuristics = "Max"`); `cargo fmt --check` must pass (without
  `--all`, which would also format the library's sibling checkout, a path
  dependency).
- **CI** (`.github/workflows/`): `ci.yml` on pull requests, the merge
  queue and `main` — Debian 13 (fmt, clippy `-D warnings`, tests with the
  sandbox required, in the debug and the release profile — the shipped
  one, with overflow checks and without debug assertions; LTO off there, it
  changes no behaviour —, rustdoc, meson build, helper installed),
  cargo-deny (licences, bans, sources), REUSE, the release files (the
  version's statements agree, the Flatpak repository's public key), the
  Flatpak in the GNOME
  runtime container, and one aggregate status `CI OK` (every job
  succeeded); `macos.yml` on pull requests, informational — the portable
  crates and the backend on macOS; `scheduled.yml` weekly — RustSec
  advisories, the mutation tests with a new seed and `macos.yml`;
  `codeql.yml` on pull requests, `main` and weekly, not part of `CI OK` —
  CodeQL code scanning of the Rust production code (tests left out,
  `.github/codeql/codeql-config.yml`), the Python scripts and the workflows;
  `release.yml` on `v*` tags — the tag against the version, the checks
  with advisories, `meson dist`, the release bundle with the FinTS product
  registration (environment `release`), checksums, build-provenance
  attestations and a draft GitHub release (docs/releasing.md). The library is checked out
  next to the repository first (`build-aux/fetch-kontofux-fints.sh`). The helper's integration test
  (`kontofux-bank-helper/tests/helper.rs`) runs the built binary over pipes.
- **Application id** `io.github.kontofux.Kontofux` (`.Devel` in dev mode):
  one `application_id` in the top-level `meson.build` names the files in
  `apps/gnome/data/`; `config.rs` (`APP_ID`, `DEVEL_APP_ID`, `RESOURCE_BASE_PATH`) and
  the GResource prefix `/io/github/kontofux/Kontofux` must match it (unit
  test `config::tests`).
- **Flatpak** (`io.github.kontofux.Kontofux.json`): GNOME 50 runtime with the
  freedesktop 25.08 `rust-stable` SDK extension; Kontofux from the
  repository directory and the kontofux-fints library from its git
  repository at a pinned commit (placed so `../kontofux-fints` resolves),
  built offline from crates vendored via `cargo-sources.json` (generated
  from `Cargo.lock`, not committed).
  `build-aux/flatpak/build.sh` generates it and runs flatpak-builder; see
  `docs/building.md`, "Flatpak". Permissions: network, Wayland with X11
  fallback (+ ipc), dri; no filesystem access (file chooser / document
  portal for imports and saved statements, OpenURI portal for viewing). The
  bank helper lands in `/app/libexec` (Meson's default libexecdir) and needs
  no extra permission: it writes no files and uses the network permission
  the app already has. So do the plugin host and the sign-in window
  (`-Dplugin_host=enabled -Dlogin_window=enabled`; WebKitGTK comes with the
  GNOME runtime, and its web process uses Flatpak's own sub-sandbox through
  the portal). No in-tree plugin is built (`-Dplugins=[]`: the SDK
  extension has no `wasm32-wasip2`); plugins come as signed bundles, from a
  file or as extensions of the extension point
  `io.github.kontofux.Kontofux.Plugin` at `/app/plugins`
  (`-Dplugin_extensions_dir=/app/plugins`; subdirectories, not downloaded
  or kept on their own), which only install a bundle.
