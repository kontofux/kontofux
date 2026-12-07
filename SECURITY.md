# Security policy

Kontofux keeps people's financial data and talks to their banks, so security
reports are taken seriously.

## Reporting a vulnerability

**Please don't report security problems in public issues.** Use GitHub's
private vulnerability reporting instead:
[Report a vulnerability](https://github.com/kontofux/kontofux/security/advisories/new)
(repository → Security → Advisories → "Report a vulnerability").

Include what you found, how to reproduce it, and what an attacker could do
with it. Never include real credentials (PINs, TANs, passwords, bank
logins), account data such as IBANs or account numbers, unredacted logs or
bank traces, or other people's data, in the report or anywhere public; a
test account or made-up data is enough.

You'll get an answer as soon as possible. Once a fix is available, the
advisory is published, crediting you unless you prefer otherwise.

## Scope

In scope is Kontofux itself: the app, the bank helper, the encrypted
database and statement storage, the parsers of files and bank data, the
Flatpak manifest and the build. The [threat model](docs/threat-model.md)
describes what Kontofux protects against and which risks it accepts.

Vulnerabilities in the kontofux-fints library (Kontofux's FinTS
implementation) go to [its repository](https://github.com/kontofux/kontofux-fints/security/advisories/new);
if unsure, report here. Vulnerabilities in third-party crates or C
code it builds on (e.g. rustls, aws-lc) should go to their upstream
developers; if they affect Kontofux, please let us know as well, privately
as above.

## Supported versions

Kontofux is in development and has no stable release yet: fixes go into the
latest version on the `main` branch.
