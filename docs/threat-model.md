# Kontofux threat model

What Kontofux protects, against whom, where the trust boundaries are, how
each threat is met, and what remains. Design details are in
`docs/architecture.md`; this document explains *why* they are as they are.
Keep it current when a boundary or a mitigation changes.

## 1. Scope

Kontofux is a single-user desktop app (GTK4/libadwaita) that keeps a
person's finances in an encrypted database and talks to their banks over
FinTS (PIN/TAN) through the kontofux-fints library (Rust; TLS by rustls with
aws-lc). It runs as a native package or as a Flatpak. Online banking runs in
a separate process, the bank helper.

Out of scope: an attacker who already runs code as the user *outside* any
sandbox (they can read the screen, log keystrokes and attach to the app),
the operating system and kernel themselves, the bank's servers, and the
user's TAN device.

## 2. Assets

| Asset | Where it lives | Why it matters |
|---|---|---|
| Online banking PIN | typed into the app, sent to the helper, to the library, to the bank | access to the accounts |
| Remembered PIN (only if the user turns on "Remember PIN" for a connection; off by default) | inside the encrypted database on the connection; in the app's memory while unlocked; sent to the helper only as the answer to that connection's PIN prompt | access to the accounts without the user typing anything |
| TANs, decoupled approvals | typed / confirmed in the app, sent to the helper | authorise payments |
| Database password and data key | typed into the app; key in memory while unlocked (locking drops it with the decrypted data: on demand, after the configured inactivity, when the screen locks and before a suspend, but never during bank activity or with unsaved changes) | decrypt everything below |
| Financial data (accounts, transactions with all the bank says about them, e.g. the names and payments of a batch, for whom a payment is, where and when a card was used (its number only masked), addresses, invoices, and the text of entries that couldn't be read; with all it says about an account: credit line, overdraft, limits, the amount that can be seized (stored, never shown), the holder's address, interest conditions; with all it says about securities, e.g. what is blocked or pledged and why, and where it is kept; payment orders with the bank's references, also those that give a direct debit back, name a trusted payee or exempt income from tax (amount, marital status: tax data), the standing orders and scheduled transfers the bank holds (names, IBANs and purposes of the payees: third parties' personal data), e-statements with the names on them and the bank's notes) and the address book (names, IBANs and notes of the user's payees: third parties' personal data) | encrypted database and attachment blobs on disk; decrypted in the app's memory | privacy |
| Library state per login (access state: FinTS system id, bank and user parameters, TAN method, account list; a pending challenge; the order record: orders about to be sent and accepted ones) | one record per login inside the encrypted database; sent to the helper with a request on that login and held there in memory only, returned as bytes (durably at checkpoints before an order leaves) | needed to talk to the bank; reveals bank relationships; the order record keeps a payment from being sent twice |
| Payment integrity | payment orders in the database; requests to the helper | a wrong payee, amount or a payment sent twice costs money |
| The user's other files | home directory | a compromised helper must not reach them |
| Plugin access: a website's remembered password (only if the user turns on "Remember Password"), an account service's access credentials, the sessions and other state a plugin keeps | inside the encrypted database on the connection; handed only to that connection's plugin host (the credentials, as the answer to its prompt) or, for the password, only to the sign-in window | access to the user's accounts at that website or service |
| Kontofux's FinTS product registration number | built into the bank helper, obfuscated (docs/building.md); sent to the bank in every dialog | not to be published: banks admit software by it; it is sent in the clear, so obfuscation, no secrecy, and never shown or logged (scrubbed from bank texts) |

## 3. Attackers

1. **A malicious or compromised bank server, or a network attacker** able
   to get past TLS (e.g. a mis-issued certificate): sends crafted FinTS
   responses, e-statements, TAN challenges (flicker codes, images) and
   texts.
2. **A crafted file** the user imports (a statement in CAMT, MT940/MT942,
   OFX or QIF, a ZIP archive of statements, a CSV table, an import
   profile, a PDF file as an electronic statement), e.g. from a phishing
   mail.
3. **A local attacker with file access but not running as the user**
   (stolen laptop, backup, cloud sync of the home directory): sees the
   database file, attachment blobs and `settings.xml`.
4. **Another process of the same user** that is *sandboxed* (another
   Flatpak app) or otherwise limited.
5. **The supply chain**: a malicious or vulnerable Rust crate or C library
   (aws-lc, glibc).
6. **The user's own mistakes**: a wrong IBAN, a payee whose name doesn't
   match, a payment retried after an unclear outcome.
7. **A plugin, or the website or service it talks to**: a plugin is code
   nobody reviewed for this machine, even when its developer is trusted; a
   forged, tampered or swapped plugin file tries to pass for an approved
   one; a website or service sends crafted answers, like a bank server
   (attacker 1).

## 4. Components and trust boundaries

```
 ┌──────────────── user session (Flatpak sandbox when installed as Flatpak) ───────────────┐
 │                                                                                          │
 │  kontofux (GTK app)            frames over pipes             kontofux-bank-helper        │
 │  ─ decrypted database   ◄══════ (B2: validated both ═══════► ─ kontofux-fints (Rust),   │
 │  ─ data key                      ways, length-limited)          rustls + aws-lc (C/asm)  │
 │  ─ dialogs (PIN, TAN,                                         ─ no files, state in RAM   │
 │    VoP warning)          statement files (B1) ──────────────► ─ Landlock + seccomp       │
 │      │  ▲                                                       sandbox                  │
 │  B4  │  │                                                            │ B3: FinTS over    │
 │      ▼  │                                                            │     TLS           │
 │  database.kfxdb, blobs, settings.xml                                 ▼                   │
 └──────────────────────────────────────────────────────────────────── bank server ─────────┘
```

The app process is the GTK shell (`kontofux-gnome`) over the application
layer (`kontofux-app`): `kontofux-app`'s `BankService` drives the helper
(the protocol checks of `kontofux_banking::client`, the sandbox verdict,
the helper's mode and arguments, the PIN keeper, checkpoints, storing a
request's results) and `kontofux-platform` starts it. The shell only asks
the questions the driver hands it, with the order and connection as the
app knows them, and shows the progress and notices (`BankShell`): what
reaches the helper and what is decided about its messages doesn't depend
on the toolkit.

- **B1 – files the user opens**: statement files (CAMT 052/053/054,
  MT940/MT942, OFX, QIF, ZIP archives of statements), table files (CSV)
  and import profiles. The app reads the file and sends its bytes to a
  helper started offline (no network at all, no backend state, no
  prompts), which parses it (camt and MT94x with the library's formats
  crate, the rest with `kontofux-import-readers`, bounded in size, nesting,
  unpacked bytes and table cells) and returns checked values: statements,
  plain text cells or a profile. The app never parses an imported file's
  bytes itself; it maps a table's validated cells.
- **B2 – app ↔ helper**: each side treats the other as untrusted. The
  helper is the more exposed one (it parses bank data and files and runs
  TLS), so the app must survive a compromised helper with at most a failed
  operation.
- **B3 – helper ↔ bank**: TLS 1.2/1.3 by rustls (aws-lc) with the
  platform's certificate verifier and the system's trusted certificates; no
  proxy, no redirects; everything the bank sends is untrusted. rustls offers
  the hybrid post-quantum key exchange X25519MLKEM768 first; whether it is
  used depends on the bank's server.
- **B4 – disk**: the database and blobs are encrypted and authenticated;
  `settings.xml` is plain and holds nothing secret.
- **B5 – app ↔ plugin host ↔ provider**: plugins are optional and off by
  default. A plugin file is used only if its signature is valid with a key
  the user trusts and the user approved exactly its permissions (the hosts
  it reaches, its sign-in pages, the kinds of accounts, the secret it
  keeps); its code runs in the plugin host, a sandboxed process of its own
  per operation (§6), which gives it its own connection's data only and
  treats everything it returns like the helper treats a bank's answer:
  validated, bounded, plain text. The app checks the host's answers again
  (B2's rules). A website plugin signs in only in the sign-in window, a
  process of its own with no Kontofux data (§6).

## 5. Threats and mitigations

### Bank and network (attacker 1)

| Threat | Mitigation |
|---|---|
| A bug in the FinTS parsing (Rust) or memory corruption in aws-lc (C/assembly) triggered by a crafted response | Parsed only in the helper process, one per operation, sandboxed (§6): it can read only system libraries, resolver configuration and trust stores, write nothing, connect only to the bank's server and DNS, start no programs, trace or signal no other process, and use no risky kernel interfaces. It only sees the state of the login in use. |
| Crafted data crossing to the app (huge or malformed messages) | Frames: `u32` length ≤ 64 MiB, refused before reading; the payload buffer grows with the data actually received; only messages whose size is a byte string (backend state, a statement document) may exceed 8 MiB, and only by that string (what a bank says about a document must fit into 8 MiB beside it, read from the fields in front of the document); anything else larger is refused before decoding, so a frame of tiny transactions, or of tiny parts beside a document, can't decode into gigabytes (≤ about 250 MiB, tested); postcard decoding allocates only for lengths the payload can back, trailing bytes refused; every message validated (lengths, counts, ranges, shown text plain). What a bank says beyond the fields (`BankExtras`) has only known keys with their type, limited in number, length and total, and no nested lists, so decoding never recurses. An account number or bank code among them may be the text of an invalid IBAN or BIC: it is only shown, never used for a payment. Mutation-tested (§7). |
| A taken-over helper asking the user for secrets | The protocol has no prompt for any secret but a login's PIN (and, during a plugin's request only, its own login's credential bundle, answered only from what the user stored with that connection), and no free-text, question or choice prompt a helper could word itself: it can't ask for "your Kontofux password" in a dialog of Kontofux's. Every dialog (PIN, TAN, approval, payee check) has Kontofux's own heading and instructions; the backend's text only appears below them as its message. The app accepts prompts only during requests that may ask the user (never during a file import, a capabilities query, a bank lookup or other offline steps), one at a time, a payee warning only while an order is sent, and a PIN prompt (and the bank's verdict on a PIN) only for the login of the request's own connection; anything else ends the session. The PIN dialog names the connection from the app's own data. What the backend reports during an operation (lists it left part of, an answer that didn't reach the bank) are typed events the app words itself; only the bank's own text is shown as given. |
| A taken-over helper persisting a backend state of its choosing | The app accepts a returned state only from a request it sent the state with (`Request::uses_backend_state`); one from a file import or a capabilities query ends the session as a protocol violation. |
| A taken-over helper reaching the app's files | It can't read or write anything outside its read allow list (§6): not the database, the decrypted documents, the user's files or temporary directories. |
| A taken-over helper sending data elsewhere | TCP only to the request's bank server port, 443 and DNS (Landlock ABI 4); requests that never talk to the bank (file import, capabilities, bank lookup, preparing an order, reading a login, choosing a TAN method) run in a helper without any socket. |
| Crafted TAN challenge (flicker code, image) | Flicker codes parsed and re-encoded by Kontofux's own parser (checksums, lengths). Images are decoded in the helper, in its sandbox, by pure-Rust decoders (`png`, `zune-jpeg`; PNG and JPEG only, sniffed from the data; at most 2048 px per side and 1 Mpx, checked from the header before decoding, the decoders held to that size, a decoder panic counts as a rejection); the app gets raw RGBA pixels of the declared size and runs no image decoder on bank data. Mutation-tested. |
| Bank text used for spoofing (markup, fake dialogs) | Bank text is always shown as plain text (`use_markup` off), never as markup or a link, and never as a dialog's heading or button: those are Kontofux's own. Names (a TAN medium, the account holder of a payee check, a message's subject) are single lines of ≤ 256 bytes, messages ≤ 8 KiB and 64 lines; neither may contain control characters or invisible formatting (bidirectional overrides, zero-width characters, line separators): the helper's operation makes text so, the app refuses anything else. |
| Bank text in the journal | The bank's words (which can name accounts, payees or amounts) reach the user only: an error's log detail names the failure and the bank's return codes, never its text (`kontofux-banking-fints/src/errors.rs`); the bank dialogue is logged only as the library's redacted trace, and only when named (`bank_trace`). |
| Forged or flooding log lines from the helper | Error details are single lines; forwarded records can't use the app's own targets (`kontofux::…`), have control and invisible formatting characters replaced, and are limited to 200 lines a second. |
| Crafted depot statements (MT 535 holdings, MT 536 movements) | Read like every other bank answer: over the TLS connection of the sync, by the library's formats crate, in the sandboxed helper, so no new arguments, files or network and no change to the sandbox; the app only ever gets validated neutral values (exact decimals of at most 18 places, ISIN with its check digit and WKN checked when decoded, names ≤ 256 bytes, texts ≤ 1 KiB, ≤ 5 000 positions per depot and 10 000 per response, ≤ 20 000 movements per response, in frames of their own), and the database checks them once more (positive quantities, known securities' quantity kinds, its own caps on securities, entries and snapshot positions). What else the bank says travels as bounded `BankExtras` like a booking's, and is only shown, as plain text: no figure is computed from it. What can't be represented is counted and kept as a record, never rounded; an incomplete answer never advances the sync (movements left out as unusable don't hold it back: they would be left out again every time), and an automatic sync never asks for movements from further back than a first sync, nor for movements the bank wants a TAN for. ISINs, quantities and amounts are not logged. Mutation-tested (§7): the statements a mock bank sends in a sync, mutated, read by the library and mapped by the adapter (`kontofux-banking-fints/tests/robustness.rs`). |
| Huge or numerous e-statements | ≤ 16 MiB each (one frame each), ≤ 256 MiB and ≤ 4096 per checkpoint, ≤ 1 GiB per request (sizes with what the bank says about each, which goes into the database), ≤ 256 checkpoints per request, checked by the helper and again by the app while collecting them, whether they were asked for by hand or come along with a sync; blobs encrypted on arrival; what is left out is reported to the user. |
| Statements fetched with a sync (automatic fetching) causing a TAN or an approval the user doesn't expect, or costing the sync its data | Every sync is started by the user with its window open, which names each step ("Fetching statements for Giro"); a TAN or approval for statements is asked there like any other, for the step it names, and nothing is approved without the user. The user may skip it: the challenge is cancelled, which for an account's statements sends nothing (skipping the login's TAN of a sync that came only for statements ends that dialog), and the statements are asked again on another day; an approval that runs out of checks or a prompt nobody answers in time counts the same, never as a cancel. Only a sync that fetches statements along, or lists of held orders the user wants with a TAN, may offer to skip (`Request::may_skip`, checked by the client), so a helper can't offer it for an order's TAN. The account data of all accounts is read first, so a skip, failure, cancellation or refusal over statements leaves it intact; if the helper dies over statements, they count as failed for that day so the next sync gets the data without them. Documents go through the same limits and checkpoints as those fetched by hand (row below). |
| The bank's own list of pending transactions (`HKVMK`), read with every sync, causing a TAN or an approval the user doesn't expect, costing the sync its data, or locking the login | One request more per account, in the same dialog, over the same connection, to the same server; the sandbox is unchanged. It is never sent in a way the bank could answer with a TAN or an approval: where the bank's parameters or an earlier answer say it wants one, it is left out. Its failure is never the account's: the transactions read before it count, and stored pending ones an earlier list named stay. After one that ended the dialog, no list is asked for in the rest of the operation, so one bad answer costs one more login at most, never one per account; the app then leaves the list out of the requests for all accounts of the connection for a day, and for 7 days if the bank ends the dialog again at the next try or refused the login (for the account alone, for a day, after a refusal of the list), so neither does it with every sync. A PIN refused with it is erased, reported to the app (which forgets a remembered one) and not sent again. The answer (MT942) goes through the reader of statement files, mutation-tested (§7), and the limits of every transaction; the app checks that a state of the list only comes with transactions. |
| TLS downgrade or certificate problems | rustls (TLS 1.2 and 1.3 only) with the platform verifier and the system's trusted certificates, read from the system's PEM files; the hybrid post-quantum key exchange X25519MLKEM768 is offered first and used where the bank's server supports it (against recording traffic now to decrypt it once quantum computers can); a trust-store override (`SSL_CERT_FILE`, `SSL_CERT_DIR`) makes the helper refuse to run, and the app never passes one. Kontofux never offers "accept anyway". Dev mode trusts only the local demo bank's certificate authority and only loopback servers. The one exception to rustls: a website plugin's sign-in window uses WebKit's own TLS (GnuTLS, the system's trust store), with the same "no accept anyway" (§6, "The sign-in window"). |

### Statement files (attacker 2)

| Threat | Mitigation |
|---|---|
| Parser crash, hang or memory exhaustion | Files ≤ 16 MiB. Parsed in a helper started offline (no network, no backend state, no prompts) with the library's formats crate (CAMT with `quick-xml`: no DTDs, no entity expansion; MT94x), mapped by the same code as synchronised statements; results validated like any other message. Mutation-tested (§7); the library fuzzes its readers too. |
| Misleading imports (wrong account, duplicates) | Account matching by IBAN / bank code + account number; preview before import; duplicate detection. |
| PDF files imported as electronic statements | Never parsed: Kontofux checks the size (≤ 16 MiB each, ≤ 4096 files and ≤ 1 GiB per import, read no further than the limit), that it is a regular file (a FIFO or device is refused without waiting on it) and the `%PDF-` header, and stores the bytes encrypted. What a PDF does in the viewer is as with one the bank sent: it is opened by the user, outside Kontofux. Number, year and period come only from a file name that is exactly one Kontofux writes; any other name is just text, cleaned before it is shown or stored. They are what the name says, not proof: a file with a forged name is listed under that number, and a list to look through comes before the import. Only the bytes reviewed are imported (their hash is checked when they are read again). |

### Disk (attacker 3)

| Threat | Mitigation |
|---|---|
| Reading the database | Argon2id (64 MiB, t=3, p=4) wraps a random data key; XChaCha20-Poly1305 with the header as associated data. Stored data uses 256-bit symmetric keys only (the data key, the key that wraps it, each blob's key), which a quantum computer (Grover's algorithm) only halves to 128 bits of work; the password, not the cipher, is the limit. |
| Getting a remembered PIN from the database file | Stored only inside the encrypted database (never in `settings.xml`, a keyring or a separate file), so it is exactly as safe as the database password: a weak password guessed offline reveals the PIN too. That is the risk the user accepts by turning "Remember PIN" on (off by default, per connection); the switch says so, and the user is responsible for a strong password. Changing the password creates a new data key, so remembered PINs stay protected by the new password, and the old password together with an old copy of the file opens nothing written afterwards. Copies Kontofux keeps are not rewritten or deleted on a password change or when a PIN is forgotten: the backup next to the database (`database.kfxdb.bak`), the originals kept when a database was converted to a newer format (`database.kfxdb.v1.bak`, `database.kfxdb.v2.bak`) and the backups in `backups/` (among them the file from before a password change) each keep the password and the remembered PINs they were made with, until the user deletes them. Someone who learnt an old password can open those old copies. After a password change the app says how many backups still open with an earlier password, and "Delete Backups With Another Password…" deletes them (not the copies of what a restore or another program replaced, which may hold the newest data; the question says how many stay). Automatic and "before …" backups are also deleted by retention in time; those the user made or that a restore or another program replaced stay until deleted by hand. |
| Backups next to the database | The same encryption as the database (each is a complete database file with its own key block), in the private data folder (`backups/` 0700, files 0600; inside the Flatpak's sandbox, no new permission). A backup protects against mistakes, damage and a lost password change (the file from before it is kept), not against losing the disk. Decision: backups are never deleted or rewritten because of a password or PIN change (re-encrypting them would need every old password, deleting them would lose data the user may need); the user is told and can delete them. |
| Copies outside the data folder ("Save a Copy…") | Made only when the user asks, to a file the user chooses (in the Flatpak through the file portal: the app gets that one file, no wider permission); never automatically. The copy is the database file as last written (the file is checked before and while it is copied; the copy is not read back), so it opens with the current password, also after a later change, and holds the remembered PINs: the app says so before the location is chosen. Outside the data folder it is only as protected as the place it is kept and the password; the app can't delete or track it. |
| Statements exported as PDF files ("Export All…", "Export Statements…", "Save As…") | Made only when the user asks, in a folder the user chooses, after the question said that the files aren't encrypted; the app can't delete or track them. Files exported to a folder are created exclusively (`O_EXCL`, which follows no symlink) with mode 0600, so nothing in the folder is replaced or written through, and their names pass the safe-file-name function; Kontofux's own data folder is refused. "Save As…" writes the one file the user names in the file chooser, which asks before replacing one. |
| The lists of held orders read with a sync causing a TAN or an approval, costing the sync its data, or making orders seem gone | Unless the user chose for the account that its lists come with each synchronization, a list whose bank announces a TAN for it isn't asked for, and the others are asked for without one, so a bank that wants one all the same can only refuse: no challenge comes about, and nothing reaches the user's phone. Where the user did choose that, a TAN is asked for in the sync's window, for the list it names, and may be skipped like one for statements (the list is asked for again on another day); those lists are read after the ones that never ask. After a wrong TAN or a refused approval nobody is asked for another one in the same operation, be it for account data, lists or statements, also in a fetch by hand, so that it can't use up the tries a bank allows before it locks the TAN method. (Where the bank decides for each request whether it wants an approval, the account data of the next account may still bring a message to the user's phone; Kontofux gives it up at once.) The choice is a key no helper message may hold, so a bank or a taken-over helper can't choose it. All lists are read after the account data of all accounts, never log in on their own, and their failures are their own results; if the helper dies over one, all lists asked for count as failed for that day, so the next sync gets the data without them; where one ends the dialog or its TAN was refused, it counts as failed, also after a skipped one, and those after it do too, so they pause together after three days and the statements come through again. A list is kept only while its account is still linked to the connection it was read through. A list the bank cut short, or of which no order could be read, never takes the place of a complete one with orders; an answer without orders counts as failed unless the bank says that there are none or that it did what was asked; one with unreadable orders, also in a version Kontofux doesn't know, says so, and a failed or refused one or one that needs a TAN leaves the last list as it was. The orders of a sync carry no reference that could name them to the bank. Every list is bounded (1,000 orders, 10,000 per response) as it arrives. |
| Asking with a sync whether an instant transfer arrived causing a TAN, costing the sync its data, or giving a wrong answer | A bank that announces a TAN for the question isn't asked. One that wants a TAN it didn't announce refuses the question, and the library never repeats it in the form that would start a TAN or an approval, so nothing reaches the user's phone: Kontofux then gives up the questions of that sync for good. The questions come after the account data, never log in on their own, are at most ten per sync and end after two weeks; where one ends the dialog or the helper is lost, so that the sync gets no statements or nothing at all, none of those asked is asked again on that day, and if it happens a second time before the bank answered, never again: all of them together cost two syncs their statements at most, unless the bank answers some in between. An answer counts only for the order id asked about, and only while the last status wasn't final. A booking never counts as received. |
| The orders a bank holds outside the database (journal, crash reports, other files) | Like payment orders, the lists of standing orders and scheduled transfers are kept only inside the encrypted database, and so in its backups, which each keep the list of their time. `Debug` of the lists, of the newer kinds of payment orders and of recurring payments' earlier keys prints counts, dates and states, never a name, IBAN, purpose, reference or tax data; nothing logs them. A list goes when its account or connection is removed or linked otherwise. |
| The address book outside the database (journal, crash reports, other files) | Contacts are kept only inside the encrypted database, never in `settings.xml` or a file of their own. `Contact`'s and `RecipientSearch`'s (what is typed into a search) `Debug` and the errors of the address book carry no name, IBAN, purpose or note, so no log line or panic message can show them; nothing logs them. The bank helper never receives the address book, only the payee of an order the user sends. |
| Tampering with the database or blobs | Authenticated encryption; blobs bound to their id; content hash checked on read. |
| A crafted database header causing huge allocations | KDF parameters bounded (≤ 1 GiB, t ≤ 10, p ≤ 16) before use. |
| Crafted `settings.xml` | Read only up to 64 KiB, parsed with `quick-xml`, values clamped; nothing secret in it. Mutation-tested. |
| Crafted library state (inside the database) | Only ever sent to the helper of a request on its own login, which hands it to the library as bytes (the library validates and bounds it); ≤ 32 MiB per frame. |
| Interrupted writes | Atomic replace (temp file, fsync, rename). |
| Another program replacing the database file while it is open (a sync tool, a copy put back) | A save refuses to overwrite a file it did not read or write (payload nonce), so the other version is not lost silently. "Keep My Version" saves over it only after keeping that file in `backups/` (restorable with its own password, never deleted automatically, not even by "Delete Backups With Another Password…"); a file replaced once more, or still being written while it is kept, is refused again. The check and the rename are two steps (architecture.md, §4). |
| Decrypted documents opened in a viewer | Copies in a private directory under `$XDG_RUNTIME_DIR` (tmpfs), which the bank helper can't read, each removed two minutes after it was written (time for the viewer to load it), and any left at quit and start; removal only from a verified private directory opened without following symlinks, unlinking relative to it. |

### Other local processes (attacker 4)

| Threat | Mitigation |
|---|---|
| Reading the helper's memory or files | Helper non-dumpable (no `ptrace`, no `/proc/<pid>/mem` by other processes of the user); it writes no files, so nothing of an operation is left on disk. |
| Core dumps with secrets | `RLIMIT_CORE` = 0 in both processes (systemd-coredump honours it); the helper is also non-dumpable. |
| A compromised helper attacking the app | The app validates everything (B2); Landlock forbids the helper from tracing the app (also with `kernel.yama.ptrace_scope` = 0) and, from Linux 6.12, from signalling it; seccomp refuses `ptrace` and `process_vm_*`. |
| Inherited file descriptors | The helper closes every descriptor but its three channels first thing. |

### Supply chain (attacker 5)

| Threat | Mitigation |
|---|---|
| Vulnerable or malicious crates | Few, widely used dependencies; versions pinned in `Cargo.lock`, built with `--locked`; `cargo deny check` in CI (`deny.toml`; RustSec advisories weekly and before every release, the rest on every change): advisories (incl. unmaintained, yanked), licenses compatible with GPL-3.0-or-later, crates.io only (the kontofux-fints library is a path dependency, pinned to a commit in the Flatpak), no second TLS stack or crypto provider (OpenSSL, native-tls, ring banned), duplicates reported. Third-party GitHub Actions are pinned to commit ids. The library, rustls and aws-lc are linked into the helper only (`crates/kontofux-bank-helper/tests/dependencies.rs`). The Flatpak builds offline from the locked, checksummed crates. |
| Vulnerable C code | aws-lc (compiled from the locked `aws-lc-sys` sources) runs in the sandboxed helper only; glibc's resolver and name service modules come with distribution / Flatpak runtime updates (GTK in the app is outside this model). |
| A forged, tampered or swapped plugin file (also from a Flatpak extension) | A bundle's signature is checked with the key it carries over the manifest's raw bytes before the manifest is parsed, and its trusted comment must name that manifest's id and version; only the project's built-in key and keys the user added by fingerprint are trusted (minisign's key id is never an identity), and another signer's bundle is listed by file name and fingerprint only, unparsed. A plugin is its id *and* signer: a bundle of the same id by another signer is a conflict, never an update, until the user forgets the approved one (which removes its connections' states and secrets). The manifest names the code's SHA-256; before each start the bundle is read again and must be the approved manifest with exactly that code. A newer version asking for more, an older one, or the same version with other content needs the user's approval again. Only regular `*.kfxplugin` files are read, never through a symlink; **Install from File** reads the chosen file bounded, checks it like the catalog, and copies it as a new owner-only file under a name of its own (`<id>-<version>-<hash>.kfxplugin`), never replacing a file. A Flatpak extension is only another directory of bundles, checked the same way. Unsigned bundles are read only in dev mode. |
| The project's plugin signing key misused: taken from where it is kept, or a maintainer's account taken over | The key is a secret only of the environment `plugin-signing` of the plugins repository (and in the maintainer's offline backup): only its signing job gets it, only for a plugin's release tag, after a maintainer approved the run as required reviewer; a tag ruleset lets only maintainers create release tags, and the organisation requires two-factor authentication. The signing job builds and runs nothing of the plugin: it signs the manifest the job without secrets built and checks the signature with the committed public key; the release is a draft until a maintainer publishes it, with checksums and a build-provenance attestation (docs/releasing.md). **Remaining risk**: whoever controls a maintainer's account (or GitHub itself) can tag, approve and publish a malicious plugin that every Kontofux trusts without asking; an update of an approved plugin that asks for no new permission is approved by itself, also as a Flatpak extension. It still reaches only the hosts and data its approval allowed, inside the plugin host's sandbox; an update asking for more asks the user. If the key is suspected known, a release replaces `PROJECT_PUBLIC_KEY`, which makes every bundle signed with the old key untrusted. |
| A tampered or forged release, updates from a forged repository | Releases are built only by the release workflow on a GitHub-hosted runner, from a tag the maintainer signs, after the checks and the maintainer's approval (environment `release`); every release file has a `SHA256SUMS` line and a build-provenance attestation of that workflow and tag, which the publishing repository verifies before it signs the bundle into the Flatpak repository. Each bundle carries the repository's public key, so the update source it adds checks signatures. The FinTS product registration exists only as that environment's secret and in the release bundle (docs/releasing.md). |

### User mistakes (attacker 6)

| Threat | Mitigation |
|---|---|
| Wrong payee or IBAN | IBAN checksum, SEPA rules, bank check before sending, Verification of Payee: a mismatch is shown as a warning with the bank's message, sending anyway is an explicit, destructive choice without a default. Only a verified match is shown without a warning. A result the bank gives only in its status report (pain.002, untrusted, read in the helper's sandbox within limits) counts as a match only if every status in the report says so, none is repeated, and nothing it names is another payment's (a result sent inline beside a report isn't seen: the library drops it, and the report decides); anything unclear is shown as a result that couldn't be read, never as a match and never left out. A taken-over helper can still claim a match, as it could leave the check out: the TAN device or banking app shows what is really authorised. Choosing one of the user's own accounts or a contact as recipient only fills the form, which is reviewed like typed input; a stale contact is caught by Verification of Payee or the bank; a name is filled in only for an exact IBAN match, never an IBAN for a name; what the app filled in for one recipient (name, BIC, a contact's default purpose) is replaced by the next choice and removed when the IBAN changes, so it never stays with another payee, while what the user typed stays; a transfer to the sending account is refused. A payee is added to the address book only by the user's explicit choice, never automatically. |
| A payment sent twice | Stored as "sending" and saved *before* it is sent; an outcome that isn't certain is "unknown" and never retried automatically; reconciled with booked transactions. Restoring a backup gives every order in it that was not finished an unknown outcome before any session sees it: it may have been sent after the backup was made. |
| An internal transfer going to someone else, or as another kind of transfer without the user's decision | It usually has no Verification of Payee, so it is offered only to another of the user's accounts linked to the same login, checked again before it is prepared and before it is stored and sent. The bank's own list of recipients, read in the same dialog right before sending, has the last word: for a payee that isn't among its readable entries, or if the list needs a TAN, nothing is sent. It is never sent as a normal transfer instead: that is a new order with a review, payee check and TAN of its own. An outcome that isn't certain is "unknown", as for every order. |
| A direct debit returned by mistake, twice, or another one than chosen | A return can't be undone and the debt stays owed, which the form, the review and the result say. It is offered only where the bank's parameters name both the list and the return, checked again before it is prepared and before it is stored and sent. It can only be made from a debit of the list just fetched, never typed; from a transaction only if exactly one listed debit fits. The review shows every detail the bank listed, the reason and, if the bank names one, the price, all taken from the prepared order, which must be the order entered; only an explicit, destructive button without a default sends it. A debit whose return was accepted, is being sent or has an unknown outcome isn't returned again, nor one with the same day, amount, creditor and references, also from another copy of the account: the bank's ids aren't relied on, as some banks number each list anew. The check runs in the change that stores the order. The bank's list or the money coming back settles an unknown outcome only if it can be no other debit's. No answer means "unknown", never sent again by itself. Debits between companies are refused in the app, in the request's validation and in the helper. A plugin can't ask for the list or send a return. |
| A TAN for an order given in the belief that it is for the login, or the other way round | Before an order the bank may want a TAN for the login, and for the list a trusted payee or an exemption order is compared with. The dialog names what each TAN is for; until the order's turn it shows no order and says to cancel if the bank shows one, and from then on every question restates the order as the app sent it. The app accepts the steps only in that order, and only the list it knows the order to be compared with, so a helper can't take the order back out of a later question. **Remaining risk**: a taken-over helper can call the order's TAN the login's; the TAN device or banking app shows what is really authorised. |
| A trusted payee the user doesn't want (transfers to it may need no TAN), or the wrong entry changed or removed | Offered only where the bank reported the list and the order, checked again before it is prepared and before it is stored and sent, and only from the connection's page: nothing suggests or adds a trusted payee, e.g. after a transfer. The name, IBAN and BIC follow the rules for a transfer. The review shows every detail as prepared, for a change also what it replaces, and warns about the IBAN; the prepared order must be the order entered. Only an explicit button sends it, and the bank authorises it. There is no Verification of Payee for it: the name may not be the account holder's. Right before a change or removal the helper reads the list again in the same dialog and sends nothing unless exactly one entry has the id and equals in every field what the user saw (in a list the bank cut short, a second entry with that id beyond the cut can't be seen). The TAN for that list is asked for as such (see the row above). No answer means "unknown", never sent again by itself, and the same order can't be sent with this login, whichever connection has it, until that is settled, by the user or a later list; an addition, too, needs the list just fetched. The list is never stored; names and IBANs are in no log. A plugin can't ask for the list or send such an order. |
| A wrong declaration to the tax office: an exemption order the user didn't mean, a partner's consent nobody gave, or the wrong order changed or deleted | Offered only where the bank reported the list and the order, checked again before it is prepared and before it is stored and sent. The marital status isn't chosen for the user, and the partner's consent is stated only with a switch that is off at first and off again whenever the status is changed; an order without it isn't made, and the library refuses it, too. The review shows every detail as prepared, for a change also what it replaces, and reminds that all orders together may not exceed the legal limit (which Kontofux doesn't know or check). No order can be given for an entry whose institution the bank doesn't say. Right before a change or deletion the helper reads the list again in the same dialog and sends nothing unless an entry says the same in every field and the order has as many entries as the user saw. No answer means "unknown", never sent again by itself, as for a trusted payee. A plugin can't ask for the list or send such an order. |
| Tax data of an exemption order (amount, marital status, that the partner agrees) seen by others | The bank's list is never stored. An order the user sends is, with what it replaces: in Payment Orders, in the encrypted database, until the user removes it there, and so also in every backup and copy made meanwhile, with the same encryption. None of it is in a log, in a crash report or in the `Debug` output of any type. |
| Restoring the wrong backup, losing data to a restore | The backup is checked and summarised before the user confirms; the database it replaces is kept as a backup first, and "Undo" restores it. |
| A login blocked by a remembered PIN that is no longer right (changed at the bank) | A typed PIN is stored only after the bank accepted it (the backend reports the bank's verdict after the first answer that used it, or the operation succeeds). The backend asks for the PIN once per operation and never retries one the bank refused; the stored PIN is sent at most once per operation and only to a prompt that names exactly its connection's login (a repeated prompt is never answered automatically). If the bank rejects it (wrong PIN, access blocked, or the prompt coming again) it is deleted at once, the user is told and asked; it is never sent again. TANs are never stored. |
| A remembered PIN going to the wrong connection | Matched by backend, backend reference and login (bank code, login name, customer id); a prompt for any other login, or one the backend can't attribute, is asked interactively. Removing a connection removes its PIN. |

## 6. The helper's sandbox

Applied in `kontofux-bank-helper` (`src/sandbox.rs`, whose module
documentation lists what the helper legitimately needs once restricted) with
`kontofux-sandbox`, whose `policy` module holds the helper's policy
(`BANK_HELPER`: limits, read allow list, TCP ports, socket families,
environment), before the first request is read and before any thread
starts. The helper derives nothing itself: the app starts it
(`kontofux_platform::helper`, one process per operation) with
`--protocol`, either `--offline` (the request never talks to the bank) or
the bank server's explicit port (`--connect-port`), in dev mode the demo
bank's certificate (`--demo-bank`, read before the sandbox applies) or,
for the demo database's offline demo connection, `--demo-offline` alone
(see "Dev mode's offline demo backend" below), an
allow-listed environment (locale, time zone, `KONTOFUX_LOG`,
`KONTOFUX_BANK_HELPER_SANDBOX`), `/` as working directory and its three
pipes as descriptors 0 to 2, so no tokens, bus, agent or p11-kit addresses,
paths, `SSLKEYLOGFILE` or `LD_*` switches reach it. In the child, before the
exec, the launcher marks every other descriptor (from 3 up) close-on-exec
(where `close_range` is missing or refused: one by one up to the higher of
the two limits of open files, so a descriptor above both, possible only if
a limit was lowered after it was opened, isn't marked),
so the exec closes whatever the app had open, also a descriptor a library
opened without that flag; the helper closes inherited descriptors again
itself as its first action (below), which doesn't depend on the app. Whether a request talks to the bank is decided in one place
(`Request::contacts_bank` in `kontofux-banking`).

| Measure | Effect | Without kernel support |
|---|---|---|
| Close inherited descriptors | only the three protocol/log channels (the app's launcher already lets no other through the exec) | — (always) |
| `setsid` | own session and process group: no controlling terminal | — (always) |
| `PR_SET_NO_NEW_PRIVS` | exec can't gain privileges; required for the rest | — (always) |
| `PR_SET_DUMPABLE` = 0 | no core dumps, no `ptrace`/`/proc/<pid>/mem` by other processes of the user | — (always) |
| `RLIMIT_CORE` 0, `RLIMIT_NOFILE` 1024, `RLIMIT_FSIZE` 256 MiB, `RLIMIT_DATA` 4 GiB | no core files; a runaway helper can't exhaust the system | — (always) |
| Refusing a trust-store override | the helper doesn't run with `SSL_CERT_FILE` or `SSL_CERT_DIR` set: only the system's certificates are trusted | — (always) |
| Landlock (ABI ≥ 2, Linux 5.19) | reads: only an allow list, where it exists: `/usr`, `/lib`, `/lib32`, `/lib64`, `/libx32`, `/app` (the Flatpak), `/etc/ld.so.cache`, the resolver files (`/etc/resolv.conf`, `hosts`, `nsswitch.conf`, `gai.conf`, `host.conf`, `services`, `/run/systemd/resolve`) and the trust stores (`/etc/ssl/certs`, `/etc/ssl/cert.pem`, `/etc/ssl/ca-bundle.pem`, `/etc/pki/tls/certs`, `/etc/pki/tls/cacert.pem`, `/etc/pki/ca-trust/extracted`, `/etc/ca-certificates`: what the platform verifier probes, never the private keys beside them; `/usr/share/ca-certificates` and `/usr/share/pki` are inside `/usr`), plus `/dev/urandom`; writes: nothing but `/dev/null`; nothing executable; no tracing of processes outside; ABI 4: TCP connects only to 443, 53 and the bank server URL's explicit port (in dev mode only the demo bank's port; offline none), no TCP bind; ABI 6: no signals to, no abstract sockets of outside processes | reported; see below |
| seccomp filter (x86_64, aarch64) | `EPERM` for `execve`/`execveat`, `fork`/`vfork`, `clone` without `CLONE_THREAD` (`clone3`: `ENOSYS`), `ptrace`, `process_vm_*`, `process_madvise`, `kcmp`, `pidfd_getfd`, `pidfd_send_signal`, `tkill`, signals and `prlimit64` to other processes, `bpf`, `perf_event_open`, `userfaultfd`, `io_uring_*`, keyrings, `memfd_secret`, SysV IPC and POSIX message queues, `personality` changes, module and kexec calls, namespaces and mounts, `fanotify_init`, handle-based opens, path-based `truncate`/`chmod`/`chown`/xattr/timestamps, `listen`/`accept`, `ioctl` `TIOCSTI`/`TIOCLINUX`, descriptor owners that receive signals (`fcntl` `F_SETOWN`/`F_SETOWN_EX`, `ioctl` `FIOSETOWN`/`SIOCSPGRP`), clock and system administration; `socket()`: offline no socket at all, otherwise only `AF_INET`/`AF_INET6`/route netlink (`EAFNOSUPPORT` otherwise), `AF_UNIX` only where name resolution needs it (below); `socketpair()` only for stream and seqpacket sockets (a datagram one could send to any datagram socket); foreign-ABI (32-bit, x32) calls refused | reported; see below |

Why reading is an allow list: the helper runs Rust code, aws-lc and glibc's
resolver, whose file accesses are few and known (libraries for the name
service modules glibc loads on demand, the resolver configuration, the PEM
trust store the platform verifier reads); everything else, including the
user's files, `/proc`, `/sys`, `/home`, temporary directories and devices,
stays out of reach. The helper's tests apply the real policy and check that
`localhost` resolves, the trust store loads wherever the unrestricted
process could load it, nothing outside the list can be read and nothing
written, and offline no socket can be created. Why seccomp is mostly a deny
list: the exact system calls of glibc and aws-lc vary between versions.

**Dev mode's offline demo backend.** `--demo-offline` makes the helper
run the offline demo backend (`kontofux-banking-demo`) instead of
kontofux-fints: it answers like a bank (PIN, Verification of Payee from a
built-in table, TAN or approval) and sends nothing. It excludes every other
option and gets the sandbox of `--offline`: no TCP port, no socket at all.
The danger it could pose is not a connection (it has none and links no
banking library or TLS stack, `crates/kontofux-bank-helper/tests/dependencies.rs`)
but a real order reported "accepted" that never left. Three independent
checks keep it to the demo: the app passes the flag only in dev mode and
only for a connection of the demo backend (`kontofux-demo`), and refuses
such a connection outside dev mode before starting any helper
(`BankFailure::DemoOnly`); the app sends a request only to a helper
running the backend its mode is for and its connection belongs to
(`runs_expected_backend`, `admit`), so a real connection never reaches the
demo backend and the demo connection never reaches kontofux-fints; and
the demo backend serves only the demo
connection (server `https://demo.invalid/`, a reserved name that never
resolves, and its own login) and refuses anything else before asking
anything. The helper itself can't tell dev mode (it never gets `--dev`);
the app's checks are the gate, the helper's the backstop.

**Unix sockets.** Neither Landlock (up to ABI 6) nor seccomp can tell one
socket path from another, and a pathname Unix socket reaches the session
bus (and through it the systemd user manager or the Flatpak portal's
`Spawn`), key agents and display servers. So the helper refuses `AF_UNIX`
unless host names on this system resolve only through a socket (an
`nsswitch.conf` `hosts:` line without a reachable `dns` entry), which it
checks before restricting itself; offline it never allows sockets. Name
service modules treat the refused socket as a daemon that isn't running:
nscd and nss-resolve (`resolve [!UNAVAIL=return] dns`) fall back to
glibc's DNS client. The helper never needs a socket for the user account
(it looks none up) or for certificates (it reads PEM files, not a p11-kit
server).

**What the app is told.** The helper reports what applied in its `Ready`
message (`SandboxReport`: Landlock ABI with network and scoping, seccomp
with the reasons for Unix sockets, or "turned off"). The app logs it,
shows it in About Kontofux → Troubleshooting, and acts on it:

- Landlock and seccomp enforced: nothing to tell.
- One of them missing (e.g. Landlock on Ubuntu 22.04's 5.15 kernel, or a
  container that blocks it), or the sandbox turned off: the operation runs
  and a toast says once per run that online banking runs with reduced
  protection.
- Neither (no Landlock and no seccomp, not turned off on purpose): the
  operation fails before any request is sent, with a message saying that
  this system can't isolate the bank helper. This is a deliberate fail-closed
  choice: a helper that parses bank data and files in C without any
  isolation would have the user's files and the network; such systems are
  rare (seccomp has been in every distribution kernel for a decade), and
  `KONTOFUX_BANK_HELPER_SANDBOX=off` remains as an explicit, visible opt-out.

**Flatpak.** Inside the Flatpak sandbox the helper's sandbox applies in
addition (Landlock and seccomp filters stack). If Flatpak's own filter
refuses the Landlock or seccomp calls, the helper reports it and runs with
the Flatpak sandbox only. In the Flatpak the trust store is the runtime's
PEM bundle, not the host's p11-kit server, so the helper needs no Unix
socket there (certificates an administrator added only to the host's store
aren't trusted inside the Flatpak). The Flatpak gets no filesystem permission (only
network, display and GPU access): files to import and statements to save
come through the file chooser / document portal: the files the user chose,
or, for "Export All…", the one folder the user chose, which the portal then
lets the app read and write. Statements are handed to the PDF viewer through the OpenURI portal.

**Troubleshooting.** `KONTOFUX_BANK_HELPER_SANDBOX=off` in the app's
environment skips Landlock and seccomp (logged as a warning, reported to
the app, which says so once per run) for systems where the helper needs
something the sandbox denies (e.g. libraries or trusted certificates outside
the allow list). The process hardening above it always applies.

**The plugin host.** `kontofux-plugin-host` runs code nobody reviewed for
this machine: a plugin, a WebAssembly component. Its first layer is the
runtime: the plugin gets no system calls, files, sockets or environment,
only the interfaces the host provides (its WASI subset and a released
plugin world, exactly the one its approved manifest names; any other
import, and a later world than the host knows, is refused before the
plugin runs, so no plugin runs half linked), memory and
computing time bounded per call, a fresh instance each time, and the
operation as a whole bounded in wall time (but for the time the user takes
to answer its prompts), so slow requests can't keep it going either. Its HTTPS
goes through the host, only to the hosts the user's approval grants, on
443, to addresses that are globally routable (resolved once, every address
checked, the connection made to exactly a checked one, so DNS rebinding
can't reach this machine or the local network), with rustls and the
platform verifier. Prompts come in fixed kinds, bounded per operation, and
a plugin's secret only of the kind its approval declares (a website
plugin's password never reaches it); the app checks the same rules on its
side. A plugin's own text about a failure goes only to its log, never into
the error the app shows or logs. That log is dropped unless `KONTOFUX_LOG`
names the plugin, and every secret handed out is replaced first, also
after invisible characters are stripped, and before a line is cut (a best
effort: a plugin can transform a secret; secrets shorter than four bytes
aren't replaced, as replacing every such string would mangle the text). The second layer is the host's own sandbox, `PLUGIN_HOST`, applied
before it reads anything, like the helper's: the system's libraries, the
resolver configuration and trust stores readable, nothing writable, TCP only
to 443 and 53 (none for an offline operation; in dev mode only the test
server's port), seccomp with no Unix sockets at all, unlike the bank helper
(Landlock doesn't restrict connecting to a socket file; names are then
resolved through DNS, so on a system whose name service works only through
a local socket plugins can't resolve their hosts). It has no switch to turn
the sandbox off, and it loads no plugin where neither Landlock nor seccomp
applies. In dev mode it runs demo and unsigned plugins, and its HTTP sends
every request to the loopback test server's address (or nowhere); Landlock
limits it to that server's port, not its address. Outside dev mode it
refuses demo and unsigned plugins and the test server's variables.

**The plugin developer's runner** (`kontofux-plugin-dev`) is a developer's
tool, not part of Kontofux: the app never starts it, and it uses no
database or account data of Kontofux. It runs a plugin in the plugin host's
library, on a thread that restricts itself with `PLUGIN_HOST` where the
kernel can, in the same process as the thread that reads the terminal and
writes the developer's files (a second layer behind wasmtime's, weaker than
the plugin host's process boundary). It refuses Kontofux's data directories
for its state and fixtures, keeps the state only when asked (owner-only, not
encrypted, said so), and writes recorded fixtures only after scrubbing, a
review and the developer's confirmation. Its hook between a request's
checks and the network (`egress::Tap`, replay and recording) exists only in
the library; the plugin host binary never sets one.

**The sign-in window.** A website plugin signs in only in
`kontofux-login-window`, a program of its own with WebKitGTK (the app's
process links no WebKit; a test checks the crate graph). It gets nothing of
the app but one request on its standard input, built by the app from the
**approved, signed manifest** and the connection, never from the plugin:
the login's addresses, its form's field selectors, the hosts, the user
name and, only if the user chose to remember it, the password. It answers
once, with the cookies of the declared hosts, which the app checks again
before the plugin gets them; the plugin never gets the password.

It is two processes: the **launcher**, which the app starts, and the
**window** (GTK and WebKit), which the launcher starts. Both fail closed:
without Landlock with network rules (Linux 6.7 or later) nothing runs, and
the sign-in is "unavailable" ("needs Linux 6.7 or later" in the log),
natively and in the Flatpak alike; likewise natively where unprivileged
user namespaces are refused (bubblewrap and the window's own network
namespace need them). On Ubuntu 24.04 and later AppArmor refuses them to
programs without a profile allowing it
(`kernel.apparmor_restrict_unprivileged_userns`), so the native sign-in
window is unavailable there: a distribution package would ship an
AppArmor profile for `kontofux-login-window` with `userns,` (as
bubblewrap-using browsers do); Kontofux doesn't ship one now. The Flatpak
isn't affected.

- The **launcher** runs the checking proxy and, in dev mode, the demo
  page, each in threads with their own Landlock domain and seccomp filter
  (the proxy: system files readable, nothing writable, TCP only to 443
  and 53 or dev mode's port; seccomp lets it accept on its socket, never
  bind or listen). The proxy listens on a Unix socket in the window's
  private directory, allows only `CONNECT` to a declared host on port
  443, resolves the name itself and connects only if every address it got
  is public (`is_public_address`). Once it started the window, the
  launcher restricts its own main thread (no file, no network, no
  socket); it ends with the window, and the window with it.
- The **window**'s Landlock domain (scoped from ABI 6: no signals to, and
  no abstract Unix sockets of, processes outside it) lets it connect by
  TCP only to its forwarder's port and bind nowhere, and keeps it from
  tracing or reading the memory (`/proc/<pid>/mem`, `ptrace`) of any
  process outside it, the app's included (tested in each mode). WebKit's
  network and web processes inherit it. The forwarder (a thread with its
  own stricter domain and seccomp filter) hands WebKit's proxy connections,
  unread, to the proxy's socket.
- **The page**: navigations only to https on port 443 of a declared host,
  and a content filter that blocks every other load; no other windows,
  downloads, permissions, file choosers, context menus, full screen,
  WebRTC or media capture; its address is always shown. Certificate errors
  end the sign-in; there is no "proceed anyway".
- The **fill function** is the one script Kontofux runs in a page: a fixed
  function in an isolated script world, with the selectors and values as
  its arguments, never as code, so nothing in them can become script. It
  runs only on the declared fill page of the top frame, sets the fields
  only if each selector names exactly one `input` (the password one of
  type `password`), fires `input` and `change`, and returns only "filled",
  "missing" or "moved". Kontofux never submits the form and reads nothing
  of the page; at the success address it reads the cookies. The window
  says whether the form page loaded again after the fill (the site refused
  what was filled in) and whether the user edited the filled-in password
  (the fill function listens for real input on that field and reports
  only that yes or no, through a message handler only its world can
  reach): a password the user typed is stored only if neither. A site that
  shows its error without loading the form page again, then accepts a
  password the user typed into a field of its own, can still make a
  mistyped password be stored (it is then rejected and replaced the next
  time the plugin reports it wrong). A page can also keep the edit signal
  from arriving (stopping the input event in its capture phase, or
  replacing the field with one of its own), with the same outcome: a
  mistyped password may be stored.
- **TLS** is WebKit's own (GnuTLS through glib-networking, the system's
  trust store): a documented exception to "rustls only" (§5). Dev mode
  reaches only the window's own demo page (on loopback, its certificate
  made per run and pinned) or the loopback test server, whose certificate
  authority the window then trusts alone (natively only).

What the window can reach, per mode:

| | Natively (inside bubblewrap) | In the Flatpak |
|---|---|---|
| Files | what bubblewrap shows: `/usr`, the allow-listed parts of `/etc` and `/sys`, the GPU, the display's socket, its private `/tmp`; no home directory, no Kontofux data, no `/run` | Landlock's allow list: `/usr` and `/app` (with their programs), `/etc`, `/sys`, `/proc`, `/run/host` (the host's fonts and icons), `/run/udev`, `/tmp`, `/dev/shm`, its private directory, the GPU; nothing of the home directory, where Kontofux's data is, nor of the rest of `/run`: not the runtime directory with Kontofux's decrypted copies of opened documents, not the document portal's files (tested in the Flatpak-like mode; not yet in a Flatpak build). Connecting to the display's and the bus's sockets needs no read right |
| Network | a network namespace of its own: only its own loopback, so no address, no UDP, none of the host's abstract Unix sockets; the proxy only over its Unix socket | the app's network: TCP only to its forwarder's port, but to **any address** on that port number, and **UDP unrestricted** (Landlock has no UDP rules) |
| Unix sockets | pathname sockets it can see: the display's, the proxy's | pathname sockets it can see, **the session bus among them** (WebKit needs it for the Flatpak portal that sandboxes its web processes): it can talk to the portals and to the app's own bus name as the app; actions activated over the bus do nothing in Kontofux |
| Other processes | none outside its PID namespace; Landlock: no ptrace, no memory reading, no signals (ABI 6) | the app and its other processes are visible; Landlock: no ptrace, no memory reading, no signals (ABI 6) |
| Display | the display's socket: on **X11** any client can read other windows' contents and every keystroke and inject input (an X11 property, not Kontofux's), on **Wayland** only its own window | the same |
| Accessibility | only while GNOME's screen reader is on: its own accessibility proxy's socket, filtered so that it can only publish its own contents (see below); never the desktop's accessibility bus itself | always the Flatpak's filtered accessibility channel (`/run/flatpak/at-spi-bus`), the same filter |

**Screen readers.** Screen readers read a window through the desktop's
accessibility bus (AT-SPI), a D-Bus bus of its own beside the session bus,
on which, unfiltered, every program may call and watch every other. The
window never gets that bus itself: only a **filtered channel** on which it
can publish its own accessible contents and nothing else, with the rules
Flatpak gives its applications (`ACCESSIBILITY_PROXY_RULES`): register its
contents with the registry (`Embed`, `Unembed`), ask which events and keys
are listened for, tell the registry about its own key events, and hear the
registry's listener changes. It can't call, watch or hear any other
program, the screen reader included; the screen reader still calls the
window (a filtering proxy lets calls to its client through). In the
**Flatpak** that channel is the Flatpak's own (`/run/flatpak/at-spi-bus`,
which the window could connect to anyway); the window always gets it (the
screen reader setting can't be read there). **Natively** the window gets
it only while GNOME's screen reader is on (`screen-reader-enabled` of
`org.gnome.desktop.a11y.applications`, read as each sign-in window
starts; `kontofux_app::sign_in_window::accessibility_channel` decides).
The app looks the bus's address up itself (`AT_SPI_BUS_ADDRESS`, else
`org.a11y.Bus` on its own session-bus connection; only a Unix socket by
path, never the session bus's: not by any path its address names nor the
runtime directory's `bus`, compared as files, so not through a link or
another name either) and starts `xdg-dbus-proxy` toward it for
this window only, with those rules, in a bubblewrap sandbox of its own
(it reads what the window sends: new namespaces, `/usr` read-only, the
bus's socket and its own directory only, no environment); the window gets
only the proxy's socket, bound into its private runtime directory and
named in `AT_SPI_BUS_ADDRESS`. The proxy ends with the window and with
the app (bubblewrap's `--die-with-parent`, tested; it is started from the
app's main thread, since the kernel's parent-death signal belongs to the
thread that starts a process). Without xdg-dbus-proxy, or if it doesn't start, the window has
no accessibility channel ("install xdg-dbus-proxy for screen readers" in
the log). Everything else stays as without it (tested: bubblewrap's
arguments and environment, the proxy's rules, and the isolation probe,
which reaches the proxy's socket, through it the bus, and still nothing
else).

What a **compromised window** can still do through the filtered channel:
learn which programs listen for which events and keys (not the keys
themselves), send the screen reader key events as if typed in its own
window (so it could trigger the screen reader's own commands), and make
the screen reader say whatever it likes about its own window (as any page
can show whatever it likes). Without the filter it could have read what
screen readers read in every accessible program (Kontofux's main window
with its accounts and transactions among them), probably the keys typed
in some, and operated them as the user, and so left its sandbox: that is
why the desktop's bus itself is never passed. Whether screen readers can
read the web page itself through the filter natively isn't known yet:
WebKit joins the page's accessible contents to the window's by a call from
the window to its web process, which the filter allows only to names the
Flatpak gives sub-sandboxes (`<app id>.Sandboxed.*`); natively WebKit's web
process may own no such name.

**The app.** The GTK app only disables core dumps. It stays dumpable: a
non-dumpable process's `/proc/<pid>` entries belong to root, and the desktop
portals identify Flatpak apps through `/proc/<pid>/root` (file chooser,
opening documents). It is not Landlocked: it needs the user's files for
imports and exports through the file chooser.

## 7. Testing the parsers

`cargo fuzz` (libFuzzer) can't be built in the offline development setup,
so every parser of untrusted input has mutation tests in the normal test
suite (`robustness` modules/tests; harness `crates/kontofux-fuzz`): a seeded
byte mutator (bit flips, boundary values, varints claiming huge lengths,
insertions, deletions, repeated chunks, dictionary tokens, splicing) and,
for XML, a generator that changes values inside valid documents. A target
fails on a panic, on one input taking more than 2 s, or on a single
allocation above its limit (measured by a tracking global allocator).

| Target | Test |
|---|---|
| Synchronised batches merged into a database | `kontofux-core` `robustness::sync_batches_*` |
| `settings.xml` | `kontofux-core` `robustness::settings_*`, `oversized_settings_*` |
| Sealed databases, attachment blobs | `kontofux-core` `robustness::sealed_databases_*`, `attachment_blobs_*` |
| Frames and messages, both directions; client session | `kontofux-banking` `tests/robustness.rs` |
| Imported statements and a depot's synced holdings and movements applied to a database | `kontofux-banking-app` `tests/robustness.rs` |
| Handshake, forwarded log lines, flicker codes, TAN image headers and decoding, whole service sessions | `kontofux-banking` `tests/robustness.rs` |
| Statement files (CAMT, MT94x) through the library's readers and the adapter's mapping; listed order documents | `kontofux-banking-fints` `tests/robustness.rs` |
| A depot's statements (MT 535, MT 536) a bank sends, through a sync against the mock bank, the library's readers and the adapter's mapping | `kontofux-banking-fints` `tests/robustness.rs` (`depot_statements_*`) |

They run in about a second each. `KONTOFUX_FUZZ_ITERATIONS` and
`KONTOFUX_FUZZ_SEED` allow longer and different runs (docs/development.md, "Checks").
Findings fixed in milestone 8: frame readers allocated the announced
length before any data arrived (now they grow with the data);
`settings.xml` was read whole whatever its size (now ≤ 64 KiB).

The library fuzzes its own parsers (FinTS messages, the formats crate) in
its repository; aws-lc is contained by the sandbox.

## 8. Secrets in memory

Wiped when no longer needed (`zeroize`):

- PIN, password, TAN: read from the GTK entry's own buffer straight into
  wiped memory (`secure_text.rs`, no `GString` copy, also not while
  validating as the user types); the entry is emptied (GTK wipes its old
  buffer; `GtkPasswordEntry` keeps its text in non-pageable memory). The
  same for the current and new password of a password change, which the
  key derivation worker drops right after wrapping the new data key.
- Frames: encoded into one exactly sized buffer (no reallocation copies),
  received into growing buffers whose old parts are wiped, wiped after
  writing or decoding. Decoded secrets live in `Secret`.
- The data key, the key-encryption key (boxed, so moves leave no copies;
  the AEAD crate's `zeroize` feature wipes the cipher's key copy), the
  attachment keys and Argon2's working memory.
- The encoded database before encryption (exactly sized) and the decrypted
  plaintext before decoding; decrypted attachments.
- PINs held for one operation in the helper (`Secret`, and the library's own
  wiped credentials).
- A website's remembered password on its way to the sign-in window: in
  the request's wiped frame, and in the window's memory (wiped) until the
  form was filled once, the window ended or was killed. The cookies the
  window hands over are wiped in the app and the plugin host once passed
  on (the plugin's copies are its own).
- A remembered PIN (`LoginSecret`): every copy (the connection in the
  database model, the setup assistant's, the answer sent to the helper)
  lives in wiped memory; `Debug` prints `<redacted>`; it is never logged
  and never shown again in the UI (the switch only says whether one is
  stored). Decoded into an exactly sized buffer.

Not wiped, by design or out of reach (residual):

- The decoded database model (accounts, transactions) in the app while it
  is unlocked: ordinary data structures, as in any app showing this data.
  A remembered PIN is part of it while the database is unlocked (wiped
  when dropped, but present in memory for as long as the app runs
  unlocked).
- Copies inside GTK and accessibility (input methods, AT-SPI), and TLS
  buffers with the PIN inside rustls: the helper exits after each
  operation, which returns its memory to the kernel.
- In the sign-in window, the password's copies inside GLib (the fill
  function's arguments), WebKit and the page (that is where it goes, as if
  typed), and the cookies' copies in WebKit's session and in the plugin's
  memory: the window exits after each sign-in, and the plugin's state keeps
  the cookies (encrypted in the database).
- In an account service's plugin (the open-banking.io plugin), copies of
  its credentials outside the buffers it wipes: the plugin's own code, in
  its own repository (kontofux/kontofux-plugins), decodes the private key,
  the plugin kit's HTTP client holds the API key (a default header), and so
  do each request the plugin host sends and JSON parsing's own buffers.
  Kontofux can't wipe a plugin's memory; the plugin runs in its own process
  for one operation, which returns all of it to the kernel.
- Swap: memory isn't locked (`mlock`); use encrypted swap.
- A secret that fails to decode half-way (a malformed frame) is dropped by
  the decoder without wiping.
- The library state (`BackendState`, the login's record: bank parameters,
  system id, account lists, order intents; no PIN, TAN or key) in the app,
  in the decrypted database model like the rest of it, and in the helper
  while it encodes it for the protocol: the record is not a credential.

## 9. Residual risks

- The helper's parsers of bank data and aws-lc are the largest attack
  surface; the sandbox limits but doesn't remove it (a compromised helper
  can still reach the bank's server port and DNS, read the files of its
  allow list, lie about the operation it runs — e.g. report a payment as
  rejected that was sent — and see the PIN and TANs of that operation).
- Without Landlock (Linux < 5.19, or disabled) or seccomp the helper runs
  with reduced protection (the user is told); on such systems with
  `kernel.yama.ptrace_scope` = 0 and without Landlock a compromised helper
  could trace the app (the app is dumpable, see §6). With neither, online
  banking refuses to run.
- Where the system resolves host names only through a socket (see §6), a
  compromised helper of a request that talks to the bank can still connect
  to any pathname Unix socket it can name: the session bus
  (natively the systemd user manager, in the Flatpak the filtering proxy
  with the `Spawn` portal), key agents, the display server. Closing that
  needs a mount namespace (bubblewrap natively, `flatpak-spawn --sandbox`
  in the Flatpak) or a future Landlock right for Unix socket paths.
- Landlock below ABI 4 (Linux < 6.7) leaves TCP unrestricted; below ABI 6
  (Linux < 6.12) signals and abstract sockets are only restricted by the
  seccomp filter (signals) or not at all (abstract sockets, where Unix
  sockets are allowed). UDP is never restricted by Landlock.
- The read allow list contains all of `/usr` (and `/app` in the Flatpak):
  world-readable system files there stay readable. The resolver files may
  be replaced on the host while a helper runs (Landlock rules hold the
  files as they were when the helper started); such a lookup then fails for
  that one operation.
- A peer can make the other side buffer one frame of up to 64 MiB (the
  frame limit), but only by actually sending that much, and decode a
  message of up to 8 MiB into about 30 times that in the worst case
  (minimal transactions): claimed lengths
  inside a message never allocate more than the payload can back
  (tested with huge varint lengths at every position of every message).
- Bank-dependent paths (real FinTS dialogs, VoP, decoupled TAN) are tested
  against fakes only.
- Payment outcomes reported by the backend are trusted; "unknown" (the
  library's "in doubt", kept in its order record until settled) covers every
  uncertain case, but a compromised helper could misreport.
- While an order is being sent, Kontofux asks the desktop to hold up logging
  out and shutting down until its outcome is saved. That can still be cut
  off: the user logs out anyway, the desktop doesn't support waiting, or the
  computer suspends and the connection breaks. Nothing is sent twice even
  then: the order was saved as "sending" first and has an unknown outcome,
  at the latest from the next start, which the user has to check with the
  bank.
- A remembered PIN (user's choice): anyone who learns the database
  password, or reads the unlocked app's memory, gets the PIN too and can
  sign in to online banking with it (payments still need a TAN). Whether
  the helper reports a PIN as accepted or rejected is trusted (it judges by
  the bank's result codes); a compromised helper could make the app delete
  a stored PIN (harmless) or keep one the bank rejected (it is still sent
  at most once per operation).

- The sign-in window runs WebKit, a large engine, with the website's
  scripts. Web content is sandboxed by WebKit; a compromised UI or network
  process can read the password being filled in and the session's cookies,
  and reaches what the table in §6 lists. On X11 that includes reading
  other windows, logging keystrokes and injecting input (any X client
  can); on Wayland only its own window. In the Flatpak it can also send
  data to any address on its forwarder's port number and by UDP, and use
  the session bus as the app (the portals; Kontofux's own actions ignore
  remote activation, all but Quit, which GNOME Shell's menu sends and which
  only ends Kontofux as closing its window would). The file-system allow
  list there is untested in a Flatpak build.
- In the Flatpak the window is not yet started in a sandbox of its own
  (`flatpak-spawn --sandbox --no-network`): whether WebKit's own portal
  sandbox still works inside one is untested.
- An approved plugin can send its connection's data, and what it reads, to
  the hosts the user approved for it: that is what it is for. A plugin of a
  trusted developer that turns malicious reaches nothing else (no other
  connection, no file, no other host), but its own connection's accounts
  and transactions it can misreport or leak there.
- An account service's plugin (the open-banking.io plugin) relies on the
  service: the service receives the user's bank data from the bank under
  the consent the user gave it there, and keeps amounts, names and texts
  encrypted to the user's key, which only the user's credentials file
  holds. Kontofux keeps that file in the encrypted database and hands it
  only to that plugin, in the plugin host; the plugin sends the service
  only the API key and its requests, and decrypts the answers in the host.
  The service, its terms and what it keeps are outside Kontofux's control.
- A website plugin gets the session's cookies, with which it can do on the
  site whatever the user could while the session lasts; it never gets the
  password. The site receives the remembered password through the fill
  function exactly as if the user typed it; a sign-in page its owner
  changed to send it elsewhere can't be told apart (as with any browser's
  password manager).
- The sign-in window reaches screen readers only through a filtered
  accessibility channel (natively its own proxy, only while the screen
  reader is on; in the Flatpak the Flatpak's): a compromised window can
  then learn which programs listen for keys, send the screen reader key
  events of its own window and make it say things about its own window,
  nothing more (§6). Natively it needs xdg-dbus-proxy, and whether the web
  page is read there is still to be checked.
- Copies of the password in GLib (the fill function's arguments, a
  `GVariant`), in JavaScriptCore and in the page are not wiped (§8).

## 10. What users should know

- Choose a strong database password: the database file is only as safe as
  the password if someone copies it.
- Kontofux asks for the online banking PIN once per operation, unless
  you turn on "Remember PIN" for a connection (in the PIN dialog or the
  connection's details). A remembered PIN is kept in the encrypted
  database and is only as safe as your database password: use a strong
  one. Turning the switch off deletes the PIN. If your bank rejects a
  remembered PIN, Kontofux deletes it and asks you again; it never retries
  it on its own. TANs are never stored.
- Check the payee and amount on the TAN device or in the banking app
  before confirming; that confirmation is what the bank executes.
- A payee-verification warning means the bank thinks the name doesn't
  match the account; "Send Anyway" moves the risk to you.
- A payment with an unknown outcome is never sent again automatically:
  check the account (or the next synchronisation) before sending it anew.
- Backups and copies of the database open with the password they were made
  with (a copy saved with "Save a Copy…": the password you had then) and
  hold the PINs remembered then, also after you change your password. If
  you think an old password became known, delete the backups that still
  open with it ("Delete Backups With Another Password…") and your copies.
  Keep copies outside the computer somewhere safe.
- Plugins are off until you allow them. Install plugins only from
  developers you trust, and take a developer's fingerprint from the
  developer (their website), never from the plugin file or a message. Read
  what a plugin asks for before approving it: it can send its
  connection's data to the hosts it lists. Plugins by the Kontofux project
  are trusted without asking.
- A plugin's sign-in window shows the website's own page and its address:
  check the address before you type anything. Kontofux fills in only what
  you chose to remember there. For screen readers the window can only
  publish its own contents, never read or operate other programs.
- Keep the system (or the Flatpak runtime) and Kontofux updated: the
  trusted certificates, glibc and the kernel (Landlock, seccomp) are part
  of the protection.
