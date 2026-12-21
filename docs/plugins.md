# Writing plugins for Kontofux

A plugin lets Kontofux read accounts, balances and transactions from a
website or an account-information service it has no built-in support for.
Plugins are optional add-ons: Kontofux builds and runs without any, the user
turns them on under Preferences → Plugins ("Allow Plugins" is off by default,
and each plugin has its own switch), and a plugin that is off is never
started and gets nothing.

This guide is for plugin authors. How Kontofux runs plugins is in
[architecture](architecture.md) ("Plugins"), what they can and can't reach
in the [threat model](threat-model.md).

The plugin interface is **1.0** (`api = "1.0"`), released with Kontofux
0.0.8: a plugin built for it keeps working with every later Kontofux of the
same major version, the one that serves the 1.x worlds
([Compatibility](#compatibility)).

## What a plugin is

A plugin is a WebAssembly component of the world `kontofux:plugin@1.0.0`
(`plugin-api/wit/1.0/plugin.wit`), built for the Rust target `wasm32-wasip2`,
packed with its manifest into a signed bundle (`.kfxplugin`). Kontofux runs
it in the plugin host, a separate, sandboxed process started for each
operation, which gives the plugin nothing but the plugin interface:

| It may | Through | Bounds per operation |
|---|---|---|
| send HTTPS requests to the hosts its manifest declares | `http.send` | `https://`, port 443, public addresses only; no redirects followed (the SDK's client follows them, each checked again); no framing headers (Host, Content-Length, Connection, Transfer-Encoding, TE, Upgrade, Keep-Alive, Trailer, Expect, Proxy-*); 500 requests, 128 MiB, 16 MiB per response, 30 s per request |
| ask the user, in fixed kinds Kontofux words | `prompts` | 3 secrets, 5 codes, 3 approvals, 3 links, 1 sign-in window, 12 in all; one open at a time; a message of its own of at most 512 bytes, one plain line |
| keep a state for its login | `host.load-state`, `store-state` | 32 MiB, its own format |
| tell progress, a consent's end, log | `host.progress`, `consent-expires`, `log` | the log is dropped unless the user names the plugin |
| know today, the user's language, whether to stop | `host.today`, `locale`, `cancelled` | |

Besides, it gets the parts of WASI the Rust standard library needs: random
numbers, clocks, standard output and error (as its log). **Not** files, not
sockets, not environment variables, not `wasi:http`: a plugin that uses
`std::fs` imports `wasi:filesystem` and is refused before it runs. Each call
gets a fresh instance with at most 256 MiB of memory and 60 s of its own
computing time; the operation as a whole at most 10 minutes (but for the
time the user takes to answer).

A plugin only **reads**: Kontofux refuses orders, statements and securities
for plugin connections before anything starts. It sees only its own
connection: its settings, its state, its accounts' references, the asked
range, its own secret (as the answer to its prompt), and what it fetches.

### Kinds

- **website**: reads a website. It signs in **only** through the sign-in
  window (`prompts.interactive-login(login-id)`): Kontofux shows the site's
  login page in a separate, locked-down browser window, fills in the user
  name (and the password, if the user chose to remember it), and the user
  signs in, answering any 2FA or CAPTCHA. The plugin gets the session
  cookies of its declared hosts, never the password (`prompts.secret` is
  refused for website plugins). One-time codes the site asks for outside
  the login are `prompts.code`. See "The sign-in window" below.
- **aggregator**: uses an account-information service (open banking) with
  the user's own access: a credential bundle (`prompts.secret(credential-
  bundle)`, at most 8 KiB) or a password. Consent is managed at the
  provider; the plugin reports when it ends (`host.consent-expires`, from
  about two weeks before; `consent-expired` once it has). Kontofux keeps
  the day on the connection and shows it from 14 days before, on the
  connection and after a sync, with "Renew Access" opening the manifest's
  `renew` page; a fetch of an aggregator's accounts that doesn't say it
  clears it (renewed meanwhile; refreshing the accounts doesn't count, as
  it lists unlinked ones too). An account that fails with
  `consent-expired` offers the same page after the sync.

A plugin's prompts are worded by Kontofux, with at most a one-line message
of the plugin's own. `prompts.open-link(link)` asks the user "Open Page?"
with the reason (renew the consent, revoke it, the plugin's help) and the
address of the manifest's `renew`, `revoke` or `help` link; only these
three can be opened, and only if the manifest declares them (an undeclared
one ends the operation). The page opens in the user's browser only on
**Open**; Cancel answers `cancelled`.

### The sign-in window

`prompts.interactive-login(login-id)` names one of the manifest's
`[[logins]]`; the plugin passes nothing else. Kontofux takes the rest from
the **approved, signed manifest**, never from the plugin, and runs the
window (`kontofux-login-window`, a WebKitGTK process of its own with no
Kontofux data, inside bubblewrap and a network namespace of its own
natively; it needs Linux 6.7 or later):

- it opens `start` and follows only `https://` addresses on port 443 of
  the declared `hosts` and `login_hosts`; every other navigation, scheme,
  port or host is stopped (also for images and scripts, by a content
  filter and its own proxy, which connects only to public addresses); no
  other windows, downloads, permissions, file choosers or context menus;
- on a page whose address starts with `fill.page` (top frame, after it
  loaded) it fills in `fill.username` with the connection's user name and
  `fill.password` with the remembered password, if the user chose to
  remember it, once. The selectors must name exactly one `input` each, the
  password one of `type="password"`; Kontofux sets the values the way
  typing would (`input` and `change` events) and never submits the form:
  the user presses the site's button;
- once the top frame's address starts with `success`, it hands the plugin
  the cookies sent to the declared `hosts` (domain cookies of a domain
  above one of them included; cookies only of `login_hosts` never): at most
  256 and 64 KiB;
- a certificate error ends it (`refused`), as does Cancel (`cancelled`) and
  15 minutes (`timed-out`). If the fill page lacks a declared field, the
  user can still sign in by hand: the plugin gets the cookies and the user
  is told afterwards that the plugin's website changed; a sign-in that
  ends unfinished then answers `page-changed`. `unavailable`: no window
  here (a build without one, no display).

At most one sign-in per operation. Keep the cookies in the state
(`host.store-state`) and sign in again only when the session ended. If the
site says the password was wrong, call `prompts.secret-checked(false)`:
Kontofux deletes the remembered one. Declare in `login_hosts` every host
the login page loads from (its scripts, a CAPTCHA's).

### Errors

Each failure is a `plugin-error` Kontofux words for the user: `outdated`
(the site changed: "Update the plugin, or import a file meanwhile"),
`human-check-required`, `consent-expired`, `rate-limited(seconds)`,
`service-unavailable`, `bad-credentials`, `access-blocked`, `network`,
`cancelled`, `not-found`. `other(text)` is for the plugin's log only
(dropped unless the user names the plugin, redacted, made one line and cut
to the log's length; never put a secret or account data in it): the user
sees "the plugin failed". A
plugin that can't read all of a range says so (`incomplete`); it never
passes partial data off as complete.

### Deliberately not in 1.0

- Documents (statements, PDFs), securities, orders: plugins only read
  accounts, balances and transactions.
- Free URLs to open: `open-link` opens only the manifest's `renew`,
  `revoke` and `help` pages. A provider whose consent flow needs a
  per-session address (Enable Banking's redirect) needs a relay page or a
  paste-the-code flow (`prompts.code`).
- A per-account consent: `consent-expires` is per login, as providers grant
  it.
- Structured details beyond the records' fields and the [extras](#extras)
  (purpose codes, structured remittance, a transaction's fees one by one).

### Extras

What the records have no field for, a plugin may send as `extras`: a list
of `extra { key, value }` on an `account`, on `account-data` (what comes
with the balances) and on a `transaction`. Kontofux keeps the keys below as
the same data its own banking backends report, shown in a transaction's or
an account's details. The SDK has them as `extras::keys` and writes values
with `extras::text`, `extras::amount` and `extras::day`.

- At most 16 per record; a key is lowercase letters, digits and `-` (a
  letter first), at most 64 bytes, each once; a value at most 512 bytes.
  Breaking one of these fails the answer, like an invalid field: these
  rules are 1.0's and stay.
- A value is one line of plain text in the form its key documents (below).
- Anything else Kontofux can't use is **ignored**, never an error: a key it
  doesn't know (here: a later Kontofux may read it, without a new version
  of the interface), a key the records have a field for (`card-holder`,
  `original-amount`, …: the field counts), a key only Kontofux sets (such
  as `possible-duplicate`), and a value of a known key not in its form. The
  plugin host logs what it leaves out, one line per answer with each key,
  why and how often (never a value). So a
  plugin keeps working when a later Kontofux reads a key it already sends,
  or makes a key its own; never rely on an extra being refused. The test
  kit and `kontofux-plugin-dev` report a left-out extra as an error, so you
  see it while testing. A blank text or an amount of zero says nothing.
- A value is plain text: no control characters and no invisible formatting
  (bidirectional controls such as U+202E, zero-width characters such as
  U+200B, the byte order mark).
- Amounts are `<decimal> <ISO 4217>` with `.` and exactly the currency's
  decimals at most (`-12.50 EUR`), within what 64-bit minor units hold
  (92233720368547758.07 EUR); days `YYYY-MM-DD`. The test kit also wants
  them plainly written: no `+`, digits on both sides of a `.`.
- A key, once listed here, never changes its meaning or form; keys are
  only added (with the Kontofux version that reads them first).

| Key | On | Value | Since |
|---|---|---|---|
| `ultimate-party` | transaction | the ultimate payer or payee on the counterparty's side | 0.0.8 |
| `own-ultimate-party` | transaction | the ultimate payer or payee on the account's side | 0.0.8 |
| `initiating-party` | transaction | who had the payment made, where that is neither side | 0.0.8 |
| `address` | transaction | the counterparty's postal address, one line | 0.0.8 |
| `creditor-reference` | transaction | the structured creditor reference (`RF…`) | 0.0.8 |
| `bank-name` | transaction | the name of the counterparty's bank | 0.0.8 |
| `card-number` | transaction | the card's number, masked: at most ten digits (the first six, the last four), the rest `*`, `x`, `X` or `•`, spaces and `-` | 0.0.8 |
| `card-brand` | transaction | the card's brand | 0.0.8 |
| `terminal-name` | transaction | the terminal the card was used at | 0.0.8 |
| `terminal-id` | transaction | its id | 0.0.8 |
| `uetr` | transaction | the unique end-to-end reference, a UUID (`8-4-4-4-12` hex digits) | 0.0.8 |
| `charges` | transaction | the fees deducted, an amount without a sign | 0.0.8 |
| `product-name` | account-data | the provider's name for the kind of account | 0.0.8 |
| `credit-line` | account-data | the credit line, an amount without a sign | 0.0.8 |
| `pending-balance` | account-data | the balance of the pending transactions, with its sign | 0.0.8 |
| `due-date` | account-data | the day a credit card account is charged | 0.0.8 |

No key of an `account` (as `refresh-accounts` lists it) is read yet; they
are checked as above.

## The plugin kit

`plugins/` is a cargo workspace of its own, MIT OR Apache-2.0 (so your
plugin can have the licence you choose):

| Crate | What |
|---|---|
| `plugins/sdk` (`kontofux-plugin-sdk`) | the plugin interface's bindings and types; `Plugin` and `export_plugin!`; `http` (requests, and a `Client` with a cookie jar, default headers and checked redirects; form and JSON bodies); `prompt`, `state` (with JSON), `host`, `log`; exact `Money::parse`, checked `Date`s; `url` |
| `plugins/testkit` (`kontofux-plugin-testkit`) | `FakeHost`: runs a plugin natively in `cargo test`, with the plugin host's rules and limits, scripted prompt answers, replayed HTTP fixtures, its state; `fixture` (the fixture format and replay); `scrub` (scrubbing and the review of recorded fixtures) |
| `plugins/template` | a plugin to start from, against a made-up bank API, with made-up fixtures and its tests |
| `plugins/demo-website`, `plugins/demo-aggregator` | dev mode's demo plugins ([Dev mode](#dev-mode)) |
| `plugins/open-banking-io` | the open-banking.io plugin, developed here until it moves to the plugins repository ([Official plugins](#official-plugins)) |

`crates/kontofux-plugin-dev` is the runner (`kontofux-plugin-dev`): part of
Kontofux's own workspace (GPL-3.0-or-later, it links the plugin host), for
plugin authors only, never installed with the app.

The kit is a git dependency on a tagged release of Kontofux (its SDK
builds for the world its `API` names, here 1.0):

```toml
[lib]
crate-type = ["cdylib", "rlib"]   # the component, and the native tests

[dependencies]
kontofux-plugin-sdk = { git = "https://github.com/kontofux/kontofux", tag = "v0.0.8" }

[dev-dependencies]
kontofux-plugin-testkit = { git = "https://github.com/kontofux/kontofux", tag = "v0.0.8" }
```

You need Rust 1.95 or newer and the target: `rustup target add wasm32-wasip2`.
The runner builds in a checkout of Kontofux, which needs the kontofux-fints
library next to it ([building](building.md#the-kontofux-fints-library)).

### Writing one

Copy `plugins/template`, rename the crate and the manifest's `id`, and
replace the made-up API. The template shows what every plugin does the same
way: the secret only through `prompt::secret` and `secret_checked` once the
provider has accepted or refused it; every request through `http`; amounts
with `Money::parse`, never floating point; an error of the right kind
(`Outdated` when an answer no longer has the expected form); `incomplete`
for a range read only in part; nothing about the user's accounts in the log.

```rust
use kontofux_plugin_sdk::prelude::*;

pub struct MyBank;

impl Plugin for MyBank {
    fn describe() -> Capabilities { /* kind, account types, … as the manifest says */ }
    fn setup(login: &Login) -> Result<(), PluginError> { /* sign in once, store the first state */ }
    fn refresh_accounts(login: &Login) -> Result<Vec<Account>, PluginError> { /* stable references */ }
    fn fetch(login: &Login, accounts: &[AccountRequest]) -> FetchResult { /* one result per account */ }
}

kontofux_plugin_sdk::export_plugin!(MyBank);
```

A website plugin signs in like this:

```rust
let cookies = prompt::interactive_login("main").map_err(|e| match e {
    prompt::LoginError::PageChanged => PluginError::Outdated,
    prompt::LoginError::Cancelled | prompt::LoginError::TimedOut => PluginError::Cancelled,
    _ => PluginError::AccessBlocked,
})?;
let mut client = kontofux_plugin_sdk::http::Client::with_cookies(cookies);
let overview = client.get("https://www.example-bank.com/overview")?.check_status()?;
```

An account's `reference` is the plugin's own: stable across syncs and
unique within the login (at most 256 bytes). A pending entry carries no
`bank-reference` (its id changes once it is booked). States: give each
format a number; a new version reads the formats its older versions wrote,
or fails with `other` (the user sets the connection up again); a format
newer than it knows it refuses.

Build the component:

```sh
cargo build --release --target wasm32-wasip2
# target/wasm32-wasip2/release/<crate>.wasm
```

### Testing with the test kit

```rust
use kontofux_plugin_testkit::{Answer, FakeHost, Grant, Replay};

let host = FakeHost::new(Grant::aggregator(&["api.example.com"]))
    .setting("customer", "C-000001")
    .answer(Answer::Text("made-up API key".into()))
    .replay(Replay::from_dir("tests/fixtures").unwrap());
assert_eq!(host.setup::<MyBank>(), Ok(()));
assert!(host.violations().is_empty(), "{:?}", host.violations());
assert!(host.unused_exchanges().is_empty());
```

`violations()` lists what the plugin host would refuse or cut (a request to
an undeclared host, a forbidden header, too many requests or prompts, a
secret of a kind the manifest doesn't declare, a logged secret, an overlong
prompt message) and what breaks the interface in the plugin's answers (two
accounts with one reference, transactions not asked for, invalid dates or
currencies). A request without a recorded exchange is refused and noted.

### Fixtures

One TOML file per exchange (`tests/fixtures/*.toml`, read in the order of
their names):

```toml
[request]
method = "GET"
url = "https://api.example.com/v1/accounts"
# headers = [["accept", "application/json"]]   # not matched
# body = "…" or body_base64 = "…"              # matched

[response]
status = 200
headers = [["content-type", "application/json"]]
body = '''
{"accounts": []}
'''
```

A request is answered by the first unused exchange of its method, address
and body; each exchange answers once. Before matching, a request is brought
into the form recorded fixtures have: the run's secrets become
`[redacted]`; the login's settings and the values of fields named like a
secret become `[scrubbed]` (in a form, a multipart form, a query or
fragment, a JSON body, an HTML input or meta tag; a JSON body is then
written compactly with its keys sorted). A name is like a secret when, in
lowercase and without `_`, `-` and `.`, it contains token, secret,
password, passwd, session, auth, apikey, privatekey, csrf, xsrf, cookie,
bearer, jwt, credential or signature (`accessToken`, `X-Session-Token`,
`private_key`), ends in key (`appKey`, `Ocp-Apim-Subscription-Key`), or is
pin, tan, otp, pass, pwd, key, sid or sig; in a query, a fragment, a form
and a redirect's address also `code` (OAuth's; in JSON it names a currency
or an error). In JSON a value keeps its type: a number becomes `0`, a
boolean or null stays, and under a name that is secret only by auth or
session (`sessionExpires`) a date or time stays too. The names given with
`--secret-field` are kept in the fixture directory's `scrub.toml`
(`secret_fields = [...]`, never an exchange), and a replay scrubs its
requests by them too.

Not scrubbed by these rules: tokens in an address's path
(`/session/abc123/`) and in inline scripts. The review flags them (a long,
varied run of letters and digits, a JSON Web Token's shape); scrub them with
`--scrub` or by hand.

**Prefer made-up fixtures.** Before committing a recorded one, remove or
replace:

- names, addresses, e-mail addresses and phone numbers;
- IBANs, card numbers (even partly masked), customer and contract numbers;
- merchant names and places (they show habits and where someone lives);
- real amounts and dates where you can;
- session tokens, device ids, IP addresses, and request ids bound to a
  person.

Made-up IBANs and card numbers are all zeros but their last digits (with
valid check digits), e.g. `DE09000000000000000001`; addresses and e-mail at
`example.com`/`.example`. A test of the kit (`fixtures_are_made_up`) reviews
every in-tree fixture and fails on anything that looks personal; plugins in
the official repository are checked the same way.

### The runner

`kontofux-plugin-dev` runs a component, signed or not, in the plugin
host's library, its thread restricted like the plugin host (Landlock and
seccomp where the kernel has them):

```sh
cargo build -p kontofux-plugin-dev          # in a Kontofux checkout
R=target/debug/kontofux-plugin-dev

# Against the live site: its declared hosts only, with the same checks.
$R run manifest.toml plugin.wasm --state-dir ~/scratch/mybank --live --setting user=… [--keep-state] [--log]

# Against a mock of the site on this machine.
$R run manifest.toml plugin.wasm --state-dir … --test-server 127.0.0.1:4443 --test-ca ca.der

# Offline, from fixtures (pin the day they were recorded on).
$R run manifest.toml plugin.wasm --state-dir … --replay tests/fixtures --today 2026-12-19
```

A run sets the login up (or takes the state kept in `--state-dir`), reads
its accounts and the last `--days` (30) of each. Prompts come on the
terminal (secrets without echo; a credential bundle as `@file`). The state
directory is a throwaway one: the runner refuses Kontofux's data
directories (native, Flatpak and old ones, of the home `HOME` names and of
the one the user database names), anything inside them and anything that
holds them. The plugin runs only where its thread can be sandboxed
(Landlock or seccomp); `--no-sandbox-i-understand` runs it unprotected
elsewhere. The state is written only with `--keep-state`,
owner-only and **not encrypted**, and removed by a run without it. A replay
fails when a request has no fixture or a fixture was not used.

**Sign-in**: `interactive-login` opens the real sign-in window
(`kontofux-login-window`, which must be built next to the runner: `cargo
build -p kontofux-login-window`; it needs a display and bubblewrap) with
the manifest's login, against the live site or the `--test-server` (which
it then trusts alone). Nothing is filled in (the runner keeps no
passwords): sign in by hand. Afterwards the runner says whether the
declared fields were found, so a changed site shows before a release. A
replay opens no window and signs in without cookies.

**Recording**: `--record <dir>` (with `--live` or `--test-server`) keeps
the run's exchanges, scrubs them (the secrets typed in the run, in every
form the plugin host's log redaction knows; the settings and each
`--scrub <text>`; credential headers, `Set-Cookie`; fields named like a
secret, and each `--secret-field <name>`; IBANs and card numbers, which
become made-up ones; tokens shaped like a JSON Web Token), then lists what
still looks personal (IBANs, masked card numbers, long numbers, keys and
tokens, e-mail addresses, phone numbers, the names seen in the run). It writes them only with `--confirm-scrubbed`, never replacing
a file. Scrubbing is a best effort: read every fixture before you commit
it.

The plugin's log (`--log`, or `KONTOFUX_LOG=plugin=debug` in Kontofux)
shows what the plugin logs, secrets it was handed replaced as far as the
host can tell. It can still put account data into a terminal or the system
journal: use it on test data, and turn it off again.

### The manifest

```toml
id = "my-bank"                  # [a-z][a-z0-9-]{0,23}
name = "My Bank"
version = "1.0.0"
kind = "website"                # or "aggregator"
api = "1.0"                     # the plugin interface it is built for (the SDK's API)
code = "<SHA-256 of the component>"   # kontofux-plugin-dev manifest sets it
credentials = "password"        # website: none or password (for the sign-in window); aggregator: also credential-bundle
account_types = ["checking", "credit-card"]
hosts = ["www.my-bank.example"]       # exact names, https on 443
login_hosts = ["login.my-bank.example"]   # what only the sign-in window may show

[links]                         # optional
help = "https://www.my-bank.example/help"

[[logins]]                      # website plugins: at least one
id = "main"
start = "https://login.my-bank.example/"
success = "https://www.my-bank.example/overview"
fill = { page = "https://login.my-bank.example/", username = "#user", password = "#password" }

[[settings]]                    # a website plugin has exactly one username
key = "user"
label = "User ID"
kind = "username"
required = true

[about]
license = "MIT"
source = "https://github.com/…"
maintainers = ["…"]
min_kontofux = "0.0.8"
tested = "2026-12-01"
```

Unknown fields are refused (a typo never goes unnoticed); a field added by
a later Kontofux is optional ([Compatibility](#compatibility)). The `fill`
part may change between versions
without asking the user (it follows the website); a new host, sign-in
host, login `start` or `success`, link, account type or secret is a new
permission, which the user approves (shown as what it adds).

## Compatibility

Kontofux promises that a plugin keeps working with every later Kontofux of
the same major version (which serves the 1.x worlds): you build and sign it
once, and a new Kontofux, with new features, doesn't break it. What is
promised:

- **The world your plugin is built for never changes.** `api = "1.0"`
  is the world `kontofux:plugin@1.0.0` (`plugin-api/wit/1.0/`), exactly as
  Kontofux 0.0.8 released it. New features come as a new **minor** world
  (`1.1`, `1.2`, …, each in a folder of its own) that only adds: new
  interfaces, new functions of the host's, new types. Nothing your plugin
  uses changes or goes away.
- **Every later Kontofux runs every released 1.x world.** A plugin of 1.0
  runs in a Kontofux whose newest world is 1.3; it simply doesn't use what
  1.1 to 1.3 added. Kontofux's own tests run a plugin built for each
  released world against every change, so a change that would break one
  fails before it is released.
- **What you implement stays what you implement.** A later world adds
  exports only as optional ones: Kontofux calls them only in plugins that
  have them, so your plugin never has to change to keep working.
- **The manifest and the bundle format stay readable.** A key added to the
  manifest later is optional; your manifest means what it meant. A later
  bundle format is new; the one you packed stays readable.
- **Limits and checks stay as documented**: the bounds of a released world
  and of the manifest (sizes, counts, prompts, time) are only ever relaxed
  within 1.x, never tightened, and a value that is valid stays valid.
- **A breaking change** needs a new major world (`2.0`), which only a new
  major version of Kontofux brings, announced ahead; where it can, that
  Kontofux still runs 1.x plugins for a transition.
- **The one exception is security.** Where a plugin can harm its users only
  through a behaviour the interface allowed (a hole in a check, a limit
  that lets it reach what it shouldn't), a Kontofux release closes it even
  if that breaks plugins relying on it, and a signer's key that is
  compromised or withdrawn is no longer trusted, so its bundles stop
  running until signed again. Either is announced in the CHANGELOG of the
  release that does it, with what plugin authors need to change.

What you do:

- Set `api` to the world your plugin is built for: the SDK's `API` (the
  SDK of a Kontofux release builds for that release's newest world). Kontofux
  runs the code only as exactly that world: a manifest that names an older
  world than the code is refused, so a plugin that runs for you runs for
  every user whose Kontofux knows its world.
- A plugin built for a world newer than a user's Kontofux knows is listed
  there as "needs a newer version of Kontofux" and never runs. Build for
  the oldest world that has what you need if you want to reach users of
  older versions: use the SDK of that Kontofux release.
- A manifest key added later is documented here with the Kontofux version
  that added it. Kontofux refuses keys it doesn't know, so if you use one,
  set `about.min_kontofux` to that version (or `api` to the world that
  added it): an older Kontofux then says it needs a newer one instead of
  calling your manifest invalid. `kontofux-plugin-dev manifest`, `pack` and
  `check` warn of such a key, and refuse a manifest whose `api` isn't the
  world the code is built for.
- `min_kontofux` also states anything else your plugin needs of a later
  Kontofux; it never makes an older one run it.

The promise is about the built plugin, the manifest and the bundle: the
SDK's and the test kit's Rust API follow their own version numbers, and a
plugin's source may need changes to build with a later SDK.

The test versions of the interface before 1.0 (`api = "0.1"`) were never
released; Kontofux refuses them: build such a plugin again for 1.0.

## Signing and publishing

Kontofux runs only bundles signed by a key the user trusts: the project's
key (built in) or a developer's the user added under "Trusted Developers"
(by its fingerprint, the SHA-256 of the key; minisign's key id is shown
only as "key id (unverified)", since anyone can pick it). Unsigned bundles
run only in dev mode. A plugin is identified by its id **and** its signer:
a bundle of the same id by another signer is a conflict, not an update,
until the user forgets the approved one (which removes its connections'
states and secrets; set up again).

With [minisign](https://jedisct1.github.io/minisign/):

```sh
minisign -G -p my.pub -s my.key                       # once; keep my.key offline
cargo build --release --target wasm32-wasip2
R=…/kontofux-plugin-dev
$R manifest manifest.toml target/wasm32-wasip2/release/my_bank.wasm > release/manifest.toml
minisign -S -s my.key -m release/manifest.toml -t "kontofux-plugin my-bank 1.0.0"
$R pack release/manifest.toml target/wasm32-wasip2/release/my_bank.wasm \
    --public-key my.pub --signature release/manifest.toml.minisig --output my-bank-1.0.0.kfxplugin
$R check my-bank-1.0.0.kfxplugin
```

The trusted comment must be exactly `kontofux-plugin <id> <version>`, so
nothing else the key signed passes for the plugin. `pack` checks the bundle
as Kontofux reads it; `pack --unsigned` makes a bundle for dev mode (it sets
the code's hash itself).

Publish the bundle (e.g. as a release asset) with its source, and your
key's fingerprint where users can check it (your website, the repository's
README): `sed -n 2p my.pub | base64 -d | sha256sum` prints it, the way
Kontofux shows it, in groups of four.

How users get it:

- **Install from File…** (Preferences → Plugins): Kontofux reads the file
  (a regular file, at most the bundle's bounds), checks it as it checks
  every bundle and copies it into the user's plugin folder
  (`plugins/` in Kontofux's data directory) as an owner-only file named
  `<id>-<version>-<first 12 hex digits of its SHA-256>.kfxplugin`; it never
  replaces a file there (a different file of that name is an error; the
  same bytes count as installed). A bundle of a developer the user doesn't
  trust yet is copied unread (named after the chosen file and its hash) and
  listed by its fingerprint until the user adds the key under Trusted
  Developers; there is deliberately no "trust this key" shortcut from a
  bundle. Unsigned bundles are refused outside dev mode.
- **A Flatpak extension** of `io.github.kontofux.Kontofux.Plugin`
  ([below](#flatpak-extensions)), which updates with the app (the
  extension point is there; no extension is published yet).
- Copying a bundle into the plugin folder by hand works too; it is checked
  the same way.

Then the user approves it: Kontofux shows its name, version, kind and
signer, what it may do (the hosts it sends data to, its sign-in pages, the
account types it reads, the secret it keeps, the links it may offer), its
licence and source. Updates: a strictly higher version of the same signer
that asks for no new permission is approved by itself; anything else asks
the user, showing only what it adds. Kontofux never downloads plugins or
checks for updates itself.

### Flatpak extensions

The Flatpak has the extension point `io.github.kontofux.Kontofux.Plugin`
at `/app/plugins` (one subdirectory per extension, never downloaded or
kept by Flatpak on its own). An extension is nothing but a signed bundle:
Kontofux reads the `*.kfxplugin` files directly in each extension's
directory and checks them like any other, so an extension can't do more
than the same file installed by hand. Its manifest installs the release
asset, checked by its SHA-256, and compiles nothing (the Flatpak SDK has no
`wasm32-wasip2`):

```json
{
    "id": "io.github.kontofux.Kontofux.Plugin.MyBank",
    "runtime": "io.github.kontofux.Kontofux",
    "runtime-version": "stable",
    "sdk": "org.gnome.Sdk//50",
    "build-extension": true,
    "separate-locales": false,
    "appstream-compose": false,
    "build-options": { "prefix": "/app/plugins/MyBank" },
    "modules": [{
        "name": "my-bank",
        "buildsystem": "simple",
        "build-commands": [
            "install -Dm644 my-bank-1.0.0.kfxplugin ${FLATPAK_DEST}/my-bank-1.0.0.kfxplugin"
        ],
        "sources": [{
            "type": "file",
            "url": "https://github.com/…/releases/download/v1.0.0/my-bank-1.0.0.kfxplugin",
            "sha256": "…"
        }]
    }]
}
```

Build it with `flatpak-builder --default-branch=stable` (the app's branch)
into the repository users get Kontofux from, or as a bundle
(`flatpak build-bundle --runtime …`). The Kontofux project publishes its
own plugins as release assets; extensions of them in Kontofux's Flatpak
repository may follow.

### Official plugins

The plugins the Kontofux project publishes, signed with its key, live in
their own repository,
[kontofux/kontofux-plugins](https://github.com/kontofux/kontofux-plugins):
each plugin with its tests, built in CI and signed there by a separate job
that only runs for a release tag after a maintainer's approval
([Releasing](releasing.md#once-setting-up), "The plugin signing key").
The project's key has the fingerprint `72ec 3bb7 2b80 e81d 4db4 ed4e 4693 ce38 6eb3 624e 2e47 0d1f 0cc2 c988 4016 39d0`: Kontofux shows it for a
plugin signed with it. Kontofux itself ships
no plugin; this repository keeps only the SDK, the test kit, the template
and the demo plugins (and, until 0.0.8 is released, the open-banking.io
plugin under development).

### Review checklist

Before a release, and for plugins submitted to the official repository:

- [ ] The manifest declares exactly the hosts the plugin needs; sign-in
      pages only in `login_hosts`; no host it doesn't use.
- [ ] The secret comes only from `prompt::secret` (aggregators) or the
      sign-in window (websites); nothing secret in a setting.
- [ ] Nothing about accounts, amounts, names or secrets in the log or in
      `other` errors.
- [ ] Every answer of the site is checked; a changed page is `outdated`, a
      partial read `incomplete`, never silently fewer transactions.
- [ ] Amounts are exact (`Money::parse`), dates checked, currencies ISO 4217.
- [ ] Account references are stable and unique; pending entries carry no
      booking reference.
- [ ] States have a format number; older formats are read or refused
      clearly.
- [ ] Tests run with the test kit; `violations()` and `unused_exchanges()`
      are empty; fixtures are made up or scrubbed and reviewed (the
      checklist above).
- [ ] `cargo clippy` and `cargo deny` pass (the kit's `plugins/deny.toml`
      allows permissive licences only and no TLS or crypto stack of the
      plugin's own: the plugin host does HTTPS).
- [ ] The licence (`about.license`) and source are stated; the bundle is
      signed with the trusted comment for its id and version.

## Dev mode

In dev mode (`kontofux --dev`) Kontofux reaches no real service: the plugin
host gets `--demo` and reaches only the loopback test server dev mode names
(`KONTOFUX_PLUGIN_TEST_SERVER`, trusting only `KONTOFUX_PLUGIN_TEST_CA`),
or nothing. The sign-in window shows only a demo plugin's demo page, or
sends every declared host to that test server (which must be at
`127.0.0.1`; natively only, the window then trusts nothing but its
authority), or doesn't open. Unsigned bundles are read, and the demo plugins run:

- `demo-website` ("Demo Card"): signs in through the sign-in window (any
  user name and password on the demo login page the window serves itself
  in dev mode, on loopback, with a certificate made for that one run; a
  build without the window goes on without), and has a made-up credit
  card in two holders' names, with card payments, some in dollars, some
  pending.
- `demo-aggregator` ("Demo Open Banking"): takes any credential bundle, has
  a made-up current and savings account, and a consent that ends after the
  days its setting `consent_days` says (90; `0`: already ended), which it
  reports from two weeks before.

Both reach nothing. Their ids start with `demo-` and they are never signed,
so outside dev mode Kontofux refuses them before anything starts, and the
plugin host refuses them without `--demo`. Build and install them with
Meson: `meson setup _build -Dplugins=demo-website,demo-aggregator` (any
directory of `plugins/` with a manifest works); they go to
`<libdir>/kontofux/plugins`. A database newly created in dev mode then has
"Allow Plugins" on, the installed demo plugins approved, and the
connection "Demo Card (plugin)" with its card account.

Never test a plugin against a live site with the app: use the runner.
