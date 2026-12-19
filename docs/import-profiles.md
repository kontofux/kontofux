# Import profiles

An import profile says how to read a bank's table file (CSV): which row is
the header, what each column holds, how dates, numbers and signs are
written, and which rows before the header name the account, its period and
its balance. Kontofux recognises a file by its header and applies the
profile; without one it detects the columns itself and the user checks
them. How detection and mapping work: `docs/architecture.md`, §9 "File
import".

## Built-in profiles

They live in `crates/kontofux-import/profiles/<id>.toml`, one file per
format of a bank, in the profile file format (`kontofux_import::profile`):

```toml
format = "kontofux-import-profile"
format_version = 1
id = "musterbank-giro"            # the file's name
name = "Musterbank"               # shown in the import dialog
version = 1                       # raised when the profile changes
sources = ["where the facts come from"]
encoding = "windows-1252"         # utf-8, utf-16le, utf-16be, windows-1252, iso-8859-15
delimiter = ";"                   # ";", ",", "\t", "|"
date_format = "dd.mm.yyyy"        # dd.mm.yy, mm/dd/yyyy, yyyy-mm-dd, iso-timestamp, …
number_format = "decimal-comma"   # or decimal-point
sign = "signed"                   # reversed, debit-credit, direction, soll-haben-suffix, amount-plus-fee
columns = ["booking-date", "purpose", "amount"]

[match]
header = ["Buchungstag", "Verwendungszweck", "Betrag"]
preamble_labels = ["IBAN"]        # labels of rows before the header every file has

[[status]]                        # texts of a status column
text = "Vorgemerkt"
meaning = "pending"               # booked, pending, skip

[[metadata]]                      # what a preamble row holds, by its label
label = "IBAN"
field = "iban"                    # iban, period, balance
```

The column roles: `ignore`, `booking-date`, `value-date`, `amount`,
`debit`, `credit`, `direction`, `currency`, `counterparty`, `payer`,
`payee`, `counterparty-iban`, `counterparty-bic`, `purpose` (several are
joined), `booking-text`, `end-to-end-reference`, `mandate-reference`,
`creditor-id`, `reference` (only a booking's own id, never one shared by
several rows), `status`, `balance`, `fee`, `original-amount`,
`original-currency`, `card-holder`.

`verified = "2026-12"` may be set once someone has checked the profile
against a real export of that month; leave it out otherwise.

## Adding a profile

1. Write the profile from facts: the column names and formats of the
   bank's export. Never copy another project's profile or configuration
   files (Firefly III's are CC BY-SA 4.0); a project under a permissive
   licence may be named as a reference in `crates/kontofux-import/NOTICE`.
2. Add a made-up sample file, `crates/kontofux-import/tests/fixtures/<id>.csv`,
   in UTF-8 (the test writes it in the bank's encoding): the bank's header
   and preamble, and a few invented bookings. Never use a real export, not
   even an edited one, unless every value is replaced:
   - names: Erika and Max Mustermann, Musterfirma GmbH, Stadtwerke
     Musterstadt;
   - IBANs: published example IBANs with valid check digits (e.g.
     `DE89 3704 0044 0532 0130 00`, `DE02 1203 0000 0000 2020 51`);
   - amounts, references, dates, card numbers: invented;
   - include what the format has: pending rows, a footer, a second
     currency, a running balance that adds up.
3. Add the file to `FILES` in `crates/kontofux-import/src/builtin.rs` and
   the fixture with its expected bookings to `tests/profiles.rs`. The tests
   check that the file is recognised as its own profile and no other, maps
   to its bookings without errors, is read by the heuristics too, and that
   a profile saved from it holds none of its values.

## When a bank changes its format

Old exports stay in people's archives. Add a second profile for the new
format (e.g. `dkb-giro` beside `dkb-giro-legacy`) rather than changing the
old one; raise `version` when a profile itself is corrected.

## The user's own profiles

Saved from the import dialog ("Save as Profile" on its Columns page, saved
with the import, together with the account the file went into, which is
preselected for the next one), they are kept in the encrypted database. The
dialog's "Import Profiles" page exports, deletes and adds them. An
export (`kontofux_import::export`) writes only structure: the header's
names, the roles and formats, status and direction texts, and the labels of
preamble rows Kontofux knows. It refuses a profile with a text that looks
like data (an IBAN, an amount, a date, an e-mail address, four digits in a
row). A profile file someone else exported is read only by the bank helper,
against the strict schema above.
