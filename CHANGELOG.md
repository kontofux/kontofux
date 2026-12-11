# Changelog

All notable changes to Kontofux are documented in this file. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
Kontofux adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
A release's section is also its release notes on GitHub.

## [Unreleased]

### Added

- Choosing the recipient of a transfer, standing order or scheduled
  transfer from your own accounts: **Choose…** next to "Recipient" lists
  your accounts in Kontofux and your accounts outside it, searchable by
  name or IBAN, and fills in holder, IBAN and BIC. A typed IBAN of one of
  your accounts is named below "Recipient" and fills in an empty name; a
  transfer to the account it is sent from is refused.
- "Transfer To" in a linked account's menu, and in the menu of the
  transactions' "+" button while one linked account is shown (the button
  still adds a transaction): opens a new transfer from that account to the
  own account picked, filled in. A savings account with a reference
  account offers only that one; New Transfer itself is never restricted.
- A savings account gets its login's only checking account as reference
  account, like a securities account: when its bank connection is set up,
  or at its next synchronization (never over one chosen or set to none).
- An address book (main menu → "Address Book"): people and companies you
  pay regularly, each with the account holder's name, IBAN, optional BIC,
  an optional default purpose for new transfers and a private note,
  searchable and sorted by name; adding, changing and removing a contact
  can be undone. **Choose…** in a transfer, standing order or scheduled
  transfer lists the contacts after your own accounts (and fills in a
  contact's default purpose unless you typed one), and a typed IBAN of a
  contact is named too. After a transfer your bank accepted, "Save to
  Address Book…" adds its payee; a transaction's menu offers "Add Payee to
  Address Book…". The demo database (`--dev`) has a few made-up contacts.
- Main menu → "Statements" lists the stored electronic statements of what
  is selected in the sidebar: one account, a group or all accounts, one
  list per account, with its group's name among all accounts; "Fetch New"
  there fetches for all of them. The sidebar's badge of new statements is a
  button that opens the account's statements, and the message after "Fetch
  Electronic Statements" has a "Show" button when new ones arrived.
- Demo mode (`--dev`): a newly created demo database has a bank
  connection "Demo Bank (offline)" for its checking and savings accounts,
  so transfers, standing orders, the payee check and the PIN, TAN and
  approval dialogs can be tried without any bank. Nothing is sent; the
  demo bank runs inside Kontofux's sandboxed bank helper without network
  access and works only in demo mode.

### Changed

- The database format is now version 3, which adds the address book. A
  database of Kontofux 0.0.1 or 0.0.2 is converted when it is opened,
  without losing anything; before it is first saved in the new format, the
  original file is kept next to it as `database.kfxdb.v2.bak` (for a
  database of 0.0.1 `database.kfxdb.v1.bak`) until the password or the
  remembered PINs change. No such copy is kept if that first save already
  changes them, or strengthens the password's key derivation: the copy
  would keep the old secrets. Kontofux 0.0.2 and older can't open a
  database once a newer version has saved it.
- A transaction's purpose reads as text: the row shows it as one paragraph
  of at most two lines, without the runs of spaces banks pad lines with, and
  the expanded row has a "Purpose" row with the bank's lines. The search
  finds a purpose whatever spaces separate its words. The stored text is
  unchanged.
- The transaction list's rows line up like a table: category, amount, menu
  button and arrow are in the same place in every row, however long a
  category or an amount is, and the month and day headings line up with
  them. "Pending" is now under the amount; in a narrow window the category
  is there too. A payee too long for one line is shown in full in the
  expanded row. Scrolling takes less work per row than before.
- Scrolling the page up or down over a chart with a long history scrolls
  the page again instead of stopping at the chart. The Overview's and the
  Holdings tab's balance charts and the Reports tab's charts move sideways
  with horizontal scrolling, Shift and the mouse wheel, or their scrollbar.
- The sidebar indents the accounts below their group, and the menu
  buttons of groups and accounts line up in one column. A change of
  balances, synchronization times or new statements updates the rows in
  place, so keyboard focus stays where it was.
- "Import Bank Statements…" is now called "Import Transactions from File…"
  (still Ctrl+I): it reads CAMT and MT940 files into transactions, while
  "Statements" now always means the documents your bank sends.
- Kontofux stays responsive with a long history: changing, undoing or
  saving no longer copies every transaction, which kept the window from
  reacting for a moment after an edit and used a copy's worth of memory
  for each undo, save and report in progress.
- The transaction list stays quick with a long history: marking,
  categorising, editing or deleting a transaction updates only its row,
  searching, filtering, collapsing a month and switching between accounts
  no longer slow down with the number of transactions, and the list takes
  less memory. The Overview is recalculated only while it is shown.
- The Transactions tab opens without a noticeable delay, and selecting
  another account or searching shows its rows sooner: only the rows on the
  screen are built at once, those below it right after.
- IBANs are shown in blocks of four characters everywhere, with gaps between
  them that are not in the text: copying or selecting an IBAN gives it as
  banks take it, letters and digits only. They have a font of their own, made
  from GNOME's Adwaita Mono, so that all characters are equally wide and 0 and
  O look different. IBAN fields take a pasted or typed IBAN without its
  spaces, dashes or dots and in upper case, and no longer insert spaces when
  you leave them.
- The first letter typed into the transaction search no longer makes the
  window stall for a moment with a long history: what the search looks in
  is prepared in the background as soon as the search opens, and the
  memory it takes is freed again when the search closes. Selecting other
  accounts while a search is shown prepares their transactions in the
  background too.
- An edit that can no longer be undone (because something else changed
  since, or no Undo was offered) frees the memory kept for undoing it at
  once.
- Changes are saved together a moment after the last of a series of edits
  (at most 3 seconds after the first) instead of after every single one,
  which spares the disk and the battery. Quitting, closing the window,
  locking, logging out and shutting down save everything first; sending a
  payment and what the bank reports are saved at once.
- "Mark as Recurring…" for many selected transactions, a position's
  dividends, the payment picker of a securities entry and the securities
  payments in "Transfers Between Your Accounts" no longer search the whole
  history once per transaction, which made them slow with a long history.
- "Payment Orders" opens at once with a long history: it lists the newest
  50 orders and all that need your attention, **Show Older Orders** adds
  more, and an order's details are filled in when it is expanded.
- "New Transfer", "Standing Orders" and "Scheduled Transfers" open at
  once the first time after Kontofux started, showing that online banking
  is being checked, instead of reacting only after that check. An account
  without a bank connection is told without starting the bank helper.
- The category picker reuses its rows while scrolling instead of building
  new ones, and the Holdings tab changes only the rows of its lists that
  differ after an edit or a synchronization, keeping the keyboard focus
  and the scroll position.
- Preferences no longer has an "Online Banking" page. The banking
  library's version is now part of the troubleshooting information (About
  Kontofux → Troubleshooting), and the About dialog's legal section names
  the banking library and the source of the bank directory.

### Fixed

- German: every entry of the main menu has its own access key; "Import
  Transactions from File", "Find Transactions" and "Change Password" no
  longer share theirs with "About Kontofux", "Lock" and "New Transfer".
- Expanding a transaction with a long comment, reference or category no
  longer pushes the amounts, menus and arrows of all rows out of the window:
  long values take several lines. In narrow windows with large text the
  list's rows, a securities account's movements and the buttons in "Payment
  Orders" are no longer cut off either.
- The transaction list can be used from the keyboard alone: the arrow keys
  and Tab no longer stop at a month's heading, and Home, End, Page Up and
  Page Down move through the list from there.

## [0.0.2] - 2026-12-10

### Added

- Securities accounts: a new account type, "Securities Account", for a
  depot. Its value is that of the securities it holds, not a sum of
  transactions, so price changes never count as income or spending. Its
  purchases, sales, transfers and splits give the cost of what is held
  (first in, first out, fees included) and the gains before taxes,
  realised per year and unrealised; quantities and prices are kept
  exactly, never rounded. Every security has a type (share, ETF, fund,
  bond and others).
- Views of a securities account: its Overview shows its value with the day
  of its prices (and a warning when they are stale), its gains, how its
  value is spread over security types and its value over time; its
  Holdings page lists its positions (sorted by value, name or gain,
  filtered by type, closed ones apart) and its purchases and sales. A
  position's detail shows where its cost comes from, its value over time,
  what it realised, its dividends and a quantity that differs from the
  bank's. The sidebar names the day of old prices; a group of only
  securities accounts has no Reports.
- Editing securities accounts: add and edit purchases, sales, transfers
  and splits, with the amount paid or received computed from quantity,
  price, fees and taxes unless entered; entries from the bank keep what
  the bank reported and can be left uncounted, the user's own can be
  deleted; a split that isn't exact is refused. A position's detail
  offers what may explain a quantity that differs from the bank's (a
  purchase, a sale, a split with its ratio and day, or an estimate at the
  bank's average price), points out an entry that may duplicate one from
  the bank, and sets the security's type. "Add Security…" (a security
  added without saving its first entry isn't kept), "Edit Security" in a
  position's detail or next to an entry's security (name, ISIN, WKN and
  type; its currency and whether it is held as a nominal amount only while
  nothing uses it; the ISIN and WKN a bank-reported security has, or
  without either its name, stay; "Remove Security" once nothing uses it),
  "Update Prices…" for securities accounts whose prices don't come from
  the bank, and "Get Older Movements From Bank…" for linked ones.
- Payments of securities accounts: the transaction that paid for a
  purchase, or received a sale's proceeds, is linked to it, so it counts
  as money moved to or from the securities account (saved, or taken back)
  rather than spending or income, and the transaction list shows it as
  "To “…”" with the transfer icon. Kontofux links a payment by itself
  when it is sure: on the securities account's reference account (or its
  bank connection) within five days, for the exact amount, and naming the
  depot number, ISIN or WKN, or the only one that fits and shows it is a
  trade (the securities account's bank pays or is paid, or its text speaks
  of a securities trade). Payments it isn't sure about, such as one that
  fits only by amount and day, are suggested under "Transfers Between
  Your Accounts…".
  "Record as Securities Purchase…" (or "Sale…") in a transaction's menu
  adds an entry for it, the main way for a securities account kept by
  hand, and an entry's "Payment" can be chosen or its link removed. The
  user's links and "Not a Transfer" always win. Dividends stay income; one
  that names a security is also counted in its position's dividends.
- Online banking for securities accounts (FinTS): a depot the bank lists
  is set up as a securities account in the group "Investments", with the
  connection's only checking account as its reference account (unless
  the user cleared it);
  synchronizing fetches its holdings with their prices and values, and its
  purchases, sales and transfers (the last 90 days at first, older ones on
  request, never more than 90 days back by itself), merged with the
  entries made by hand without duplicates. Movements that can't be used
  are counted and reported, and don't hold the next synchronization back.
  A depot whose bank asks for a TAN every time is left out of
  "Synchronize" and synchronized on its own; the synchronization summary
  says so. An account linked before that has no transactions and for
  which the bank reports holdings or movements becomes a securities
  account; the summary says so too.
- Every account can have a reference account, where its money moves to and
  from by default (for a securities account its clearing account, where
  its payments are looked for).
- Account settings: an account without transactions can become a
  securities account by hand, and a securities account another type while
  it has no entries (its recorded holdings and prices are deleted with
  the change, after asking); a securities account added by hand goes to the group
  "Investments"; a valued securities account's balance can't be typed; a
  reference account can be chosen for securities and savings accounts;
  deleting a securities account names its entries and recorded holdings.

### Changed

- The database format is now version 2. A database of Kontofux 0.0.1 is
  converted when it is opened, without losing anything; before it is first
  saved in the new format, the original file is kept next to it as
  `database.kfxdb.v1.bak` (until the password or the remembered PINs
  change). No such copy is kept if that first save already changes them,
  or strengthens the password's key derivation, which Kontofux does when
  opening a database whose settings are weaker than today's: the copy
  would keep the old secrets. Kontofux 0.0.1 can't open a database once a
  newer version has saved it.

### Fixed

- The online banking progress dialog no longer opens on top of a question
  of the bank operation (such as the PIN, when it is not stored), where it
  blocked the question and the operation could not go on.

## [0.0.1] - 2026-12-09

The first release.

### Added

- Encrypted database (XChaCha20-Poly1305, key derived from the password with
  Argon2id) with accounts in groups, transactions, categories, rules and
  comments.
- Overview, reports by salary-to-salary period, budgets, recurring payments
  and a forecast to the end of the period.
- Online banking with FinTS PIN/TAN through the kontofux-fints library, in a
  separate, sandboxed bank helper process: account setup, synchronisation,
  TAN procedures, electronic statements, SEPA transfers, instant and
  scheduled transfers, standing orders.
- Bank lookup by bank code in the FinTS institute list of the German banking
  industry; Kontofux's FinTS product registration is built in.
- Import of CAMT (camt.052, camt.053, camt.054), MT940 and MT942 statement
  files.
- English and German user interface.

[Unreleased]: https://github.com/kontofux/kontofux/compare/v0.0.2...HEAD
[0.0.2]: https://github.com/kontofux/kontofux/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/kontofux/kontofux/releases/tag/v0.0.1
