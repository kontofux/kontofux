# Changelog

All notable changes to Kontofux are documented in this file. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
Kontofux adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
A release's section is also its release notes on GitHub.

## [Unreleased]

### Added

- **The forecast looks over the next period, too.** In the Reports it now
  answers whether your balance and your next salary cover all you have to pay
  until the salary after that: the lowest balance until your salary and in the
  next period, each with its day. The chart shows both periods, every payment
  still due shows the balance it leaves, and your salary is one of them. If the
  money runs short only in the next period, an amber warning says so.
- With **All Accounts** or a group, the forecast has a row for each checking
  account with its own lowest balance; choosing it shows that account's
  forecast.
- The forecast counts what you have ordered: transfers on a later date and
  standing orders from your bank's lists, and orders sent with Kontofux that
  aren't booked yet. Each payment counts once, also if it is a recurring
  payment as well. A scheduled transfer your bank drops from its list on its
  day stays until it is booked.
- **Credit card bills in the forecast.** In a credit card's settings you can
  choose the checking account its bill is **Paid From**, the **Statement Day** and
  the day it is **Debited On**, for a bill that is always paid in full. **Next
  Debit** shows about how much is debited next and when, and the forecast counts
  the bill on that day instead of the card's balance today: what is on it, and
  what you usually spend until the statement day. A bill that is booked, paid
  early or paid by a standing order isn't counted again; one whose direct debit
  came back is, with the next bill debited, until you pay it again.
- **Internal transfers.** Between your own accounts with the same bank login,
  New Transfer offers **Internal Transfer** where your bank does: usually without
  a check of the recipient's name, and at many banks without a TAN. If your
  bank doesn't take one to that account, nothing is sent, and Kontofux
  proposes a normal transfer instead.
- **Return a direct debit.** Where your bank offers it, a direct debit's
  details have **Return…**, and an account's menu **Returnable Direct Debits**:
  Kontofux fetches the list from your bank, asks why you return the debit and
  shows every detail before anything is sent. If you owe the money, you still
  owe it. If your bank doesn't answer, the return is never sent again until you
  have checked what became of it.
- **Trusted recipients.** Many banks ask for no TAN for transfers to recipients you
  trust. Where your bank offers it, a bank connection has **Trusted Recipients**:
  fetch the list, add a recipient, change or remove one. You see every detail
  before anything is sent. Before a change or removal Kontofux reads the list
  again, and sends nothing if the entry isn't exactly as you saw it.
- **Exemption orders** ("Freistellungsaufträge"). Where your bank offers it, a
  bank connection has **Exemption Orders**: see what you have exempted from tax
  and how much of it is used, submit a new order, change or delete one. A joint
  order needs you to say that your partner agrees. Before a change or deletion
  Kontofux reads the list again, as for trusted recipients.
- **Did the instant transfer arrive?** If your bank had no final answer right
  after sending, Kontofux asks again with each synchronization, for two weeks
  and never with a TAN. A transfer that failed after all is told after the
  synchronization, with what to do. **Payment Orders** and the transaction's
  details say when your bank last answered, and the details keep the status
  when the order is removed.
- **A recurring payment that changes goes on.** If an insurance becomes much
  dearer, or its payee, IBAN or mandate changes, choose **Mark as Recurring…**
  for the new payment and pick the existing one under **Belongs To**: the new
  amount is expected from then on, the old one no longer, and the earlier
  payments stay with it. That works after the first changed payment, also for
  yearly ones. **Remove Mark** separates them again.
- **Kontofux asks if it may be the same.** If a recurring payment is missing and
  one other payment with the same name, IBAN or creditor came on its day,
  Kontofux asks whether it belongs to it, in the Reports and in the payment's
  details. **Yes** lets the recurring payment go on with the new amount, **No**
  is remembered.

### Changed

- If your salary is late, there still is a forecast: it assumes the salary for
  the next banking day and names the lowest balance without it. With less than
  three complete periods it counts the payments still due.
- Recurring payments of an account you keep twice are found once, also where
  the two copies name the payee differently, and recognized as recurring in
  both. Where you have such an account, existing figures change: the
  recurring payments and their sums, everyday spending and with it the
  forecast and the usual values of budgets.
- Recurring payments you marked by hand learn from new payments: the amount
  you confirmed counts until the next payment, then the latest one is
  expected; a single payment of quite another amount changes nothing. For
  recurring payments you marked earlier, the expected amount, and with it the
  forecast, may therefore change after the update.
- The new, higher amount of a direct debit is expected at once, no longer only
  after it came twice, if its mandate has no other payments, it came on time and
  it is at most double the old one.
- **Standing Orders** and **Scheduled Transfers** show the last list of your
  bank at once, with its date, also without a connection. A synchronization
  brings new lists along where your bank offers them without a TAN; a list
  that fails or comes only in part never replaces a complete one. An order
  is changed or deleted only after the list was fetched again. With
  **Automatic Fetching…** you choose for each account whether its lists come
  with each synchronization if no TAN is needed, also if your bank asks for
  one for each list (which you can skip), or only when you fetch them.
- After a wrong TAN or a refused approval, a synchronization, **Fetch Older
  Transactions…** and **Fetch New** statements ask for no further one. Before,
  they went on with the next account, which could lock your TAN method.
- If your bank wants a TAN for logging in before it takes an order, the dialog
  says so. Before, it showed the order, as if the TAN were for that.
- If you import a file first and synchronize the account later, equal amounts
  to the same shop every day or two are recognized, too: as many as the file
  has are left out. Before, they were there twice and marked as possible
  duplicates. What your bank has more of is still added and marked.
- If you remove a bank connection and set the account up again, perhaps through
  another service, transactions that look like one from the earlier connection
  are marked as possible duplicates, and so are those that look like one you
  moved into the account from another. Before, they were there twice without
  a mark.
- If a collective transfer comes as one booking from your bank and payment by
  payment from a file, or the other way round, what comes second is marked as
  possible duplicates, and the details say what belongs together. Before, both
  were there without a mark and counted twice.
- The database format is now version 6, with room for the standing orders
  and scheduled transfers your bank lists and for more kinds of orders. Your
  database is converted the first time Kontofux 0.0.10 opens it, without
  losing anything; **Kontofux 0.0.9 and older can't open the converted
  file**. The file as it was is kept next to it as `database.kfxdb.v5.bak`
  (for a database of an older version `database.kfxdb.v4.bak` or below),
  and older versions of Kontofux can still open it, without what you did
  since; **Preferences → Backups** lists it until you delete it. If a file
  of that name with other contents is there already, the copy gets the next
  free name (`database.kfxdb.v5-2.bak`, …), and the message after the
  conversion names it.

## [0.0.9] - 2027-01-02

### Added

- **Pending transactions of more banks.** Some banks name pending
  transactions only in a list of their own, which Kontofux didn't ask for.
  It is fetched with every synchronization now, if your bank offers it for
  the account without a TAN; if it wants one, the summary says so once. If
  the list can't be fetched, the pending transactions you have from it stay
  as they are, for 30 days at most. If your bank refuses the list or the
  connection breaks over it, Kontofux asks again the next day; if your bank
  breaks it again, a week later.
- Where your bank names the sum of an account's pending transactions but
  Kontofux got none of them, **Edit Account** says so. If pending
  transactions your bank's app shows are missing in Kontofux, two lines in
  the log tell what the bank sent and offers, without personal data (see
  "Pending transactions are missing" in the user guide).
- The transactions list shows the **balance at the end of each day** at the
  right of the day's date, as discreet as the date: of the selected account,
  or of all accounts of a group or of All Accounts together. A search or a
  filter doesn't change it. Days whose balance can't be known have none; the
  note below **Financial Development** on the Overview usually says why.
  Accounts in several currencies have none together.
- **Export All…** on the Statements tab saves the statements shown as PDF
  files in a folder, and **Import…** adds PDF files to an account, several
  at once: with number, period and date again if Kontofux exported them,
  otherwise with a date you can enter. So you can remove an account, add it
  again and keep its statements, which your bank may not send a second time.
  **Delete Account?** says how many statements the account has and offers to
  export them first. The user guide has the steps.
- A single statement can be deleted, with **Undo** and a backup before it
  (one for all you delete within an hour).
- **Dates can be typed everywhere**, also in transfers and standing orders,
  and every date field has a calendar. Other ways to write a date are
  understood too, 2026-12-31 always; one that could mean two days, such as
  03/04/2026, is read only in the order of your date format, never guessed.
  If you type a first or last execution on which a standing order doesn't
  run, the form tells you the day it was changed to before it goes on.
- **Date Format** in Preferences → Localization: dates like 31.12.2026 are
  shown and typed as your system writes them, or in the format you choose
  (31.12.2026, 31/12/2026, 31-12-2026, 12/31/2026 or 2026-12-31). A change
  applies at once. Imported files, file names and what is sent to your bank
  don't depend on it.
- **Instant Transfer Status** says at a glance whether an instant transfer
  arrived ("Received by Payee"): right below "Transfer Sent" after sending
  it, and in the details of its transaction in the transactions list, below
  the recipient. Payment Orders shows the same few words instead of a
  sentence. While Kontofux waits for your bank to confirm the arrival, it
  says so.
- **Correct and Try Again** after a new transfer that was cancelled, refused
  or not sent brings back the form with what you typed, for example to
  correct the payee's name. The corrected transfer is reviewed, checked by
  your bank and authorized like any other.

### Changed

- The **+** button above the transactions starts a new transfer for accounts
  you can send money from; **Add Transaction…** moved to its menu. For
  accounts kept by hand (and groups with one) it still adds a transaction.
- Synchronizing an account with your bank after importing a file for it no
  longer adds what the file brought already a second time without a word,
  also with **Fetch Older Transactions…**: a transaction is left out if day,
  amount and name fit exactly one from the file, and marked as a possible
  duplicate if it only may be the same. The summary says how many and which,
  and the details of a transaction show what was left out for it (**Also
  Reported by Your Bank**). The user guide says how to get one back.
  Accounts without imported files are synchronized as before.
- After switching an account to another connection, the same rule decides
  which of its transactions are left out. Before, the amount and a day
  within three days were enough.
- Dates in numbers follow your system's date format instead of the language
  of the texts: with English texts and German formats, for example, you see
  31.12.2026 instead of 2026-12-31. Dates with the month's name stay in the
  language of the texts, and screen readers read every date that way.
- **Transfer To** is no longer offered for accounts whose bank offers no
  transfers, and for accounts of plugins, which only read.
- **Save As…** for a statement proposes a longer file name with its period,
  so that the file can be imported again. Statements without a number or a
  full period are listed by the end of their period, if your bank names it,
  instead of the day they arrived.
- A click on an empty area of a page or dialog ends typing: the text field
  loses its frame and blinking cursor. What you typed stays.

### Fixed

- **Financial Development** no longer shows past balances that can't be
  known, for example far below zero because transactions from your bank and
  from a file are there twice. Kontofux compares the transactions with the
  balances your bank names in its statements and shows each account from the
  day on its balance is known. Before that, the line is dashed and shows the
  other accounts, and a note below the chart names the account and the
  reason. An account whose history starts later (a loan, a credit card, a
  securities account) no longer looks like a gain or a loss: the line is
  interrupted there. Accounts you keep by hand count among others with the
  balance you typed in, also before their first entry, and the note names
  them. The change below the balance is "—" with the reason if the balance
  before the period isn't known, and the forecast's line starts where the
  balance is known. The line and the change no longer count pending
  transactions: they aren't in the balance yet, so every earlier day was off
  by their sum. In the Overview's list, they are part of **Still Being
  Booked**. See "Past balances" in the user guide.
- The payee check of banks that send its result only in a separate report
  (e.g. Volksbanken, Raiffeisenbanken and Commerzbank) is now read. Kontofux
  said "found a problem" even when the name matched, and didn't show the
  account holder's name when it almost matched.
- A payee name that matches but that your bank wants confirmed is no longer
  shown as a warning with "Send Anyway", nor as "You chose to send it
  anyway" afterwards. Payment Orders also shows it right for earlier
  transfers if your bank sent the result directly. For banks that send only
  the report, Kontofux didn't keep the result of earlier transfers: Payment
  Orders now says that it couldn't read it.
- If Kontofux can't read the result of the payee check, it says so when you
  confirm the transfer and on the last page, instead of leaving it out. A
  payee name that doesn't match stands out in the TAN and approval dialogs.
- Pending transactions that a bank sends in the list of pending ones but
  doesn't mark as pending are shown. Kontofux left them out without a word.
- West of Germany, an evening's synchronization no longer misses what the
  bank has already dated on its next day, nor drops pending transactions
  because of that.
- The backup made before an import or a deletion always holds the version
  from before it. If Kontofux was locked or closed right after the change,
  it could already hold the version after it.
- **Remove Import** could delete the only copy of a transaction your bank
  had reported too, which no synchronization brings back: one Kontofux had
  left out because of the imported one after switching the account to
  another connection, or one whose copy from the bank you had deleted. Both
  stay now, and the question says how many; so do the payments of a
  collective transfer whose total from your bank you deleted. (What version 0.0.8 left out
  isn't known any more once an account was synchronized for ten days after
  the switch: look at what goes before you remove an older import of such an
  account.)
- After switching an account to another connection, transactions Kontofux
  had left out because the account has them from the earlier connection came
  in again with later synchronizations, marked as possible duplicates or,
  for the day of the switch, unmarked. They stay away now, also when you
  delete the transaction they were recognised as, or remove the connection
  and set it up again. Copies that are there already stay: delete the one
  you don't want.
- If an account had a payment twice from two files, a synchronization could
  take the second one for another payment of the same amount a few days away
  and leave that one out. Deleting the duplicate then lost the payment. Near
  such duplicates everything is added and marked now.
- If a file or **Edit Account** replaces the balance, Kontofux no longer
  takes it for the one your bank dated on a later day.
- After **Allow Deleted Transactions Again…**, the next synchronization
  reads the last 90 days again. Before, it read only the last days, and
  older deleted transactions stayed away without a word.
- **New Transfer** (Ctrl+T) starts from the selected account instead of
  always the first one. If you can't send money from it, the form says so
  and you choose one. Accounts whose bank offers no transfers are no longer
  listed.
- What a sale of securities earned is shown as "—" where Kontofux doesn't
  know all purchases before it. Banks send the purchases of the last months
  only, so the gain of a sale from an older savings plan was computed from
  the wrong ones (for example +50 € instead of +710 €). Positions whose
  purchases are all known keep their figure. The same goes for sales after a
  split that the bank sent as a delivery of securities, and for older
  purchases entered with a later day than they were made.
- **Realised** in this year no longer says 0,00 € where your bank didn't
  send whether there were sales, but "—". A line below says how many
  positions the sum leaves out, and in the year you set the account up, that
  sales from before may be missing.
- **Use Bank's Average Price** and **Add Purchase** in a position's detail
  propose a day before the purchases already known if older ones are
  missing, also where the bank reports a later purchase day. An estimate you
  added with a later day gives no realised gain any more until you correct
  its day.
- A position of a securities account that only your bank keeps up to date
  has no warning sign any more just because the bank didn't send its older
  purchases. Real differences keep it.
- Where a position's entries sell more than they hold, its detail says so,
  instead of "Your entries explain -330 of the 0 your bank reports".
- **Add Purchase…** in a securities account's menu and **Record as
  Securities Purchase…** or **Sale…** ask for the security instead of
  selecting the first one of the list.
- The forecast, **Coming Up** and the warning about a low balance wait for a
  late regular payment for at most 15 days. A yearly one was counted as
  still due for half a year, also when it had long been paid in another way.
  In **Fixed Costs and Subscriptions** it is then listed as "expected …, not
  booked".
- Suspending a standing order until a date that isn't after today or is more
  than a year ahead is refused in the form, which says why.
- An end-to-end reference that Kontofux made for another order is reported
  in the form, by its name, instead of only after the review.
- When Kontofux opens, the cursor is in the password field: you can type
  your password without clicking into it first. The first start and the page
  that offers a backup also begin at their first field.
- **Category Trend** in the reports names no category while it shows none.
- Importing a table could close Kontofux if a date with a time was followed
  by a damaged time zone.

## [0.0.8] - 2026-12-27

This version converts your database to a new format (version 5) the first
time it opens it, and Kontofux 0.0.7 and older can't open the converted
file. A copy of the file as it was is kept next to it as
`database.kfxdb.v4.bak` (see "Changed").

### Added

- Import CSV tables, OFX and QIF files besides CAMT, MT940 and MT942, also
  several statements packed in a ZIP archive. For a table, **Columns**
  shows what Kontofux found and lets you change it: the encoding and the
  delimiter, the header row and the first booking row, the date format, how
  amounts are written and which way the money went (a minus sign, separate
  columns for out and in, a direction column, S or H), what each status and
  direction text means, and what each column holds, with how sure Kontofux
  is. A preview shows the first rows as they will be imported and every row
  that can't be read, with its row, column and value. A QIF file whose
  dates read either way asks for the order of day and month.
- Import profiles: Kontofux recognises the CSV files of Sparkasse (giro and
  credit card), ING, DKB (also the older format), N26, Deutsche Bank,
  Consorsbank, Revolut, Wise and PayPal, and applies their settings. **Save
  as Profile** keeps your own settings for a format, so the next file of it
  is read without these steps. **Import Profiles** on the import's first
  page lists them, exports one (showing first exactly what the file will
  contain: how the format is read, never values from a file) and adds one
  someone shared.
- Possible duplicates: an entry of a file that looks like a booking the
  account already has from another source (a bank synchronization,
  another file format, entered by hand) but isn't certainly the same is
  shown beside it under **Possible Duplicates**, with a switch to leave it
  out or import it. One imported without your choice is marked **Possible
  duplicate** in the transaction list and its details until you mark it
  reviewed or edit it.
- **Import History** in the main menu lists the files you imported, with
  what each import did. **Remove Import** removes what an import added,
  after saying what stays: entries you changed since, entries your bank has
  reported since and entries a later import holds too. A backup is made
  first, and **Undo** takes it back.
- Plugins (optional, off until you allow them): read accounts Kontofux has
  no built-in support for, from a website or an account service you have
  your own access to. Preferences → **Plugins**: **Allow Plugins**, the
  installed plugins with a switch each, **Install from File…**, **Trusted
  Developers…** and **Forget Plugin…**. A plugin is used only if it is
  signed by the Kontofux project or by a developer you added by
  fingerprint, and after you approved what it may do (the hosts it sends
  its connections' data to, its sign-in pages, the kinds of accounts it
  reads, what it keeps); an update that asks for more asks again. Each
  plugin runs in a sandboxed process of its own for every operation,
  reaches only its approved hosts and gets only its own connection's data.
  Plugin connections read balances and transactions; **New Bank
  Connection…** then asks whether to use FinTS or a plugin. The project
  hasn't published a plugin yet; the first one follows after this release
  (see below). Its plugin signing key has the fingerprint
  `72ec 3bb7 2b80 e81d 4db4 ed4e 4693 ce38 6eb3 624e 2e47 0d1f 0cc2 c988 4016 39d0`.
- Website plugins sign in through Kontofux's sign-in window every time: the
  site's own login page in a locked-down window (only the plugin's hosts,
  nothing kept on disk), your user name filled in; you sign in yourself,
  second step and CAPTCHA included, and the plugin gets the session, never
  your password. The window needs Linux 6.7 or later. With **Remember
  Password** the password is filled in too, once a sign-in with it worked.
  If the site changed so that its form can't be filled in, you can still
  sign in by hand and are told that the plugin needs an update. The sign-in
  window is open to screen readers (natively while GNOME's screen reader is
  on, with xdg-dbus-proxy installed), but whether they can also read the
  website's page in it hasn't been checked yet, neither natively nor in the
  Flatpak. It can only publish its own contents to them, never read or
  operate other programs.
- Support for plugins of account services, which reach banks through PSD2
  with your own access to the service: their connections show when your
  bank's consent at the service ends (from 14 days before, in **Bank
  Connections** and after a synchronization), and **Renew Access** opens
  the service's page; **Forget Credentials…** deletes the access
  credentials kept for one. The first such plugin, for
  [open-banking.io](https://open-banking.io) (many European banks, with
  your own paid account there), is not part of this release: it will be
  published after Kontofux 0.0.8, signed by the Kontofux project, in the
  [plugins repository](https://github.com/kontofux/kontofux-plugins).
- One source per account: a connection that lists an account another
  connection already keeps up to date (for example the same checking
  account through FinTS and through an account service) asks whether to
  keep the current one, switch the account to the new one, or keep it as a
  separate account. Switching says what the account loses (e.g. transfers
  and statements when it leaves FinTS), makes a backup first and can be
  undone; bookings from both around the switch are recognised or marked as
  possible duplicates.
- A transaction's details show the card holder where an account has cards
  in several names.
- "Which banks work" in the user guide lists common German banks and cards
  and how Kontofux reaches them.
- Demo plugins for trying all this in dev mode (`--dev`) without any real
  service, in a build made with `-Dplugins=demo-website,demo-aggregator`: a
  website plugin with its demo sign-in page, and an account service.
- For plugin developers
  ([docs/plugins.md](https://github.com/kontofux/kontofux/blob/v0.0.8/docs/plugins.md)):
  the plugin interface 1.0 (`kontofux:plugin@1.0.0`), with the promise that
  every later Kontofux of the same major version (the 1.x worlds) runs
  plugins built for it; a breaking change comes only with a new major
  version of Kontofux. The plugin SDK, the test kit with a fake host and
  replayed fixtures, a template, and the runner `kontofux-plugin-dev` (run
  live, against a test server or replayed, record scrubbed fixtures, pack
  and check bundles). The Flatpak has the extension point
  `io.github.kontofux.Kontofux.Plugin` for plugins as Flatpak extensions.

### Changed

- The database format is now version 5, with import records and profiles,
  plugins and their approvals, and where each account's bookings come from.
  Your database is converted the first time Kontofux 0.0.8 opens it, without
  losing anything; **Kontofux 0.0.7 and older can't open the converted
  file**. The file as it was is kept next to it as `database.kfxdb.v4.bak`
  (for a database of an older version `database.kfxdb.v3.bak` or below),
  and older versions of Kontofux can still open it; **Preferences →
  Backups** lists it until you delete it. If a file of that name with other
  contents is there already, the copy gets the next free name
  (`database.kfxdb.v4-2.bak`, …), and the message after the conversion
  names it.
- Transactions, booked or pending, in another currency than the account's
  are no longer imported or synchronized into it: they are left out and
  counted ("… in another currency than the account's were not imported"),
  and not added later either.
- Backups are also made before removing an import and before an account
  switches its connection.
- A bank request Kontofux can't make fails at once ("Kontofux could not make
  this request, so nothing was sent.") instead of after a wait.
- Building from source now also needs Rust 1.95 for the plugin host and
  WebKitGTK 6.0 for the sign-in window; both can be left out
  (`-Dplugin_host=disabled`, `-Dlogin_window=disabled`, see
  [docs/building.md](https://github.com/kontofux/kontofux/blob/v0.0.8/docs/building.md)).

### Fixed

- Other programs of your session could start Kontofux's actions over the
  session bus without you, such as a synchronization or removing a budget.
  Kontofux now ignores actions activated that way; only Quit (as GNOME
  Shell's menu sends it) and showing its window still work.

## [0.0.7] - 2026-12-18

This version converts your database to a new format (version 4) the first
time it opens it, and Kontofux 0.0.6 and older can't open the converted
file. A copy of the file as it was is kept next to it as
`database.kfxdb.v3.bak` (see "Changed").

### Added

- Move accounts and groups in the account list by dragging them, with
  **Move Up**, **Move Down** and **Move to Group** in their menus, or with
  Alt+Up and Alt+Down. Every move can be undone.
- The **+** button above the account list is a menu: **New Account…**,
  **New Bank Connection…** and **New Account Group…**, which adds an empty
  group.
- **Show Total** in a group's menu and in **Edit Group…** shows the sum of
  its accounts in the account list (off until you switch it on).
- A **Statements** tab next to Overview, Transactions and Reports lists the
  statements of the account, group or all accounts selected, newest first
  by year.
- Electronic statements can be fetched automatically with each
  synchronization: per account, daily, every few days, weekly on a weekday
  or monthly on a day (**Automatic Fetching…** on the Statements tab; off
  by default). They come with the same connection and PIN as your
  transactions, after them, at most once when due. A TAN your bank asks for
  them is asked in the synchronization window, for the account it names,
  and can be skipped: then they are fetched on the next day you
  synchronize. Where your bank asks for a TAN each time, **Automatic
  Fetching…** says so. If fetching fails on three days in a row, automatic
  fetching pauses until **Fetch New** succeeds once, and the tab says why.
  If you cancel the PIN of a bank contacted only for statements, it is
  skipped until the next day.
- When importing a file, **Create New Account** creates the account the
  file is about and imports into it in one step: it is already chosen when
  the file names an account Kontofux doesn't have, and its name, type and
  group are filled in from the file and your bank's name. A file without a
  balance asks for the current one. **Undo** removes the account again.
- Groups can hold securities accounts together with other accounts, e.g.
  the savings account and the securities account of a retirement
  provision. Such a group, a group of only securities accounts and All
  Accounts have a **Holdings** tab that shows every securities account in
  it, each under a heading with its value, gain and its own **+** menu. A
  group of only securities accounts no longer has an empty Transactions
  tab.
- Reports of a group with securities accounts have a **Securities** block:
  the value at the start and end of the period, what was bought and sold,
  and the gain or loss.
- Money moved between your own accounts has its own line in Reports
  ("Moved: … in, … out") and its own list, **Moved Money**, together with
  categories that count as neither income nor spending (such as a card bill).
  A purchase for a securities account in the selection paid from an account
  outside it counts as money moved in, a sale's proceeds paid out of it as
  moved out; paid from inside, it is neither. Where a purchase or sale isn't
  linked to its payment, the figure is "—" and says so.

### Changed

- The database format is now version 4, with group totals and the
  schedules for fetching statements. Your database is converted the first
  time Kontofux 0.0.7 opens it, without losing anything; **Kontofux 0.0.6
  and older can't open the converted file**. The file as it was is kept
  next to it as `database.kfxdb.v3.bak` (for a database of Kontofux 0.0.2
  or older `database.kfxdb.v2.bak` or `database.kfxdb.v1.bak`), and older
  versions of Kontofux can still open it; **Preferences → Backups** lists
  it until you delete it. If a file of that name with other contents is
  there already, the copy gets the next free name
  (`database.kfxdb.v3-2.bak`, …), and the message after the conversion
  names it.
- The Overview is new: your balance and how it changed since your salary
  arrived, split into money moved in and out, income, spending and what
  your securities gained or lost (green or red); a row when something needs
  attention; the latest transactions (choose one to see it in the list);
  what is still due before your salary, or the largest positions of a
  savings group; and a smaller chart. Its income and spending are the
  Reports tab's, without transfers between your own accounts.
- Developments are coloured: gains and better figures green (blue with the
  colours for red-green colour blindness), losses and worse ones red. This
  applies to the gains of securities, the change of your balance on the
  Overview, income and spending of a complete period compared with what is
  usual (more spending is red), and a fixed cost's new price ("+1,00 € ·
  was 9,99 €"). Balances and totals keep the normal colour.
- Income and spending in Reports are what you really earned and spent, also
  for a single account: money moved between your accounts is neither,
  refunds lower the spending of their category (a refund beyond it, such as
  a tax refund, is income), and a salary taken back and paid again counts
  once. Left Over is still exactly the change of the balance.
- What is usual for income, spending and what is left over ("Usually
  2.900,00 € (last 12 periods)") is the middle of up to 12 complete periods,
  or of those since a lasting change, instead of the average of 6, and the
  Reports tab says so: a one-time bonus, a tax refund or a holiday no longer
  moves it, a pay rise counts from its third period. It, the forecast, budget
  suggestions and the Reports' charts need three complete periods; periods
  with a gap in an account's history don't count.
- A period still running is no longer compared with whole periods ("90 %
  less than usual" on its second day).
- Bank transfers are taken for securities purchases and sales by their
  text only when it proves it: the securities account's number, or an
  ISIN or WKN with a word for a purchase or sale. Weaker texts stay
  spending or income and are suggested for linking, however old.
- Payments the bank already dates after the end of the current period are
  listed under Still Due and count in the next period.
- Savings plans are listed under **Regular Savings** instead of fixed costs.
- Reports of a group without a checking account, credit card or cash
  account show no savings rate, budgets, spending pace or salary hints;
  its money moved in comes first, with a chart of it per period.
- The hint about possible transfers between your accounts names their sum
  and says that they count as income or spending until you answer.
- A group stays when its last account leaves it, until you delete it with
  **Delete Group**.
- The synchronization window says what it is doing, e.g. "Fetching
  transactions for Giro", and a TAN dialog says what the TAN is for.
- The statements window, and **Statements**, **Fetch Electronic
  Statements** and **Add Bank Connection…** in the main menu, are gone: the
  Statements tab and the **+** menu have them. An account's
  **Statements** and its badge of new statements open the tab.
- In a window too narrow for the names of all tabs, the tab switcher moves
  to the bottom.

### Fixed

- Average income and spending of an account no longer count money that
  only passed through it, such as savings moved on to a broker (they could
  be several times your salary).
- The Overview no longer counts transfers between your own accounts as
  income and spending, and uses the same period as Reports.
- An account filled from another of yours, and a credit card, no longer
  read as "more spent than received" while money is left; rent paid in
  full no longer counts as spending too fast.
- A credit card bill whose booking on the card is missing is no longer
  left out of the account that paid it, and card bills from before the
  card's history count as spending.
- A 13th salary or a bonus as large as your salary no longer splits a
  salary period.
- Trend charts and their averages start with the selection's own history
  instead of counting empty periods before it.
- **Undo** in an older message no longer takes back a newer change: it
  says that other changes were made since.
- The warning "GtkText - did not receive a focus-out event" no longer
  appears when unlocking, creating the database or changing the password.

## [0.0.6] - 2026-12-17

Version 0.0.5 was not published: its changes, listed in
[its own section](https://github.com/kontofux/kontofux/blob/v0.0.6/CHANGELOG.md#005---2026-12-16),
are part of this release.

### Added

- Backups of your database, in the folder `backups/` next to it: one when
  you first change something each day (or week), one before an import,
  before deleting an account or a category, before a password change and
  before a restore, and one whenever you choose **Back Up Now**. A backup
  costs little space until the database changes after it. Backups on the
  same disk don't help if you lose the disk: see **Save a Copy…** below.
- Preferences → **Backups**: turn automatic backups on or off, choose how
  often and how many of them are kept (2 to 50, 10 by default), open the
  folder, and see every backup with its reason, its size and "Other
  password" if it doesn't open with the password your database has now. Of
  the backups before risky changes the five newest are kept; those you make
  yourself stay until you delete them. Each backup can be restored or
  deleted. **Delete Backups With Another Password…** deletes them together,
  except the copies of what a restore or another program replaced, which may
  be your newest data.
- Restoring a backup first checks it (asking for its password if it was
  made with another one) and says what it holds and what restoring
  changes. Your current database is kept as a backup first, and **Undo**
  brings it back. Payment orders that were not finished in the backup are
  never sent again: their outcome is marked as unknown. The password page
  offers the same list when the database is damaged or missing.
- Main menu → **Save a Copy…** saves a copy of the database where you
  choose, for example on a USB stick, after saying that it opens with your
  current password and holds the remembered bank PINs.
- When another program replaced the database file while Kontofux had it
  open, **Keep My Version…** saves your version over it; the other version
  is kept as a backup until you delete it.
- Kontofux tells you when it converts your database to a newer format
  ("Converting Database…" while unlocking), and that the old file is kept
  for older versions of Kontofux. This version doesn't change the format:
  only a database from Kontofux 0.0.2 or older is converted.

### Changed

- Changing your password or the remembered bank PINs no longer deletes the
  copies Kontofux keeps (the backup of the last session and the original of
  a converted database). Like every backup, they open with the password they
  were made with and hold the PINs remembered then. After a password change
  Kontofux tells you how many backups still open with an earlier password;
  delete them if someone else may know it.
- Documents (statements, receipts) a backup still refers to are kept as
  long as that backup exists.
- The strength text under a weak password is shown in red.
- Saving needs less memory, and the backup of the last session is made
  without reading and writing the whole database again.

### Fixed

- If the database file is missing but backups or documents of it are
  there, Kontofux no longer offers to create a new database that would
  replace them: it offers to restore a backup or to start over, moving what
  it found into a folder of its own (nothing is deleted).
- The backup of the last session is no longer replaced by a database file
  that was damaged on disk or changed by another program.
- Restoring a backup always leaves a database file in place, also if it is
  interrupted.
- A database that opens with the right password but that this version of
  Kontofux can't read is no longer reported as damaged; Kontofux says so,
  offers no restore and leaves the file alone.
- A change that was refused halfway no longer leaves part of it in the
  database.
- A data folder Kontofux can't write to (e.g. on a disk mounted read-only)
  is named as such instead of "The database file could not be read".

## [0.0.5] - 2026-12-16

Not published: these changes are part of 0.0.6.

### Changed

- Everything but the GNOME user interface can now be shared with apps for
  other systems: the application's texts, rules and view models, the
  session, saving, undo, the report analysis, locking and unlocking, and
  running bank operations are in a crate without a user interface toolkit
  (`kontofux-app`). The bank helper is started by Kontofux's own launcher
  instead of GIO, with the same environment, working directory and
  descriptors. The GNOME app keeps its dialogs and shows and asks the same
  as before: nothing changes for users.
- Every change is now also built and tested on 64-bit ARM Linux, and the
  shared crates on Windows and macOS.

### Fixed

- The shared crates work on other systems than Linux: the database lock
  works on systems other than Linux and macOS (it did nothing there), and
  saving no longer reports an error on Windows. Nothing changes on Linux.
- A PIN or TAN dialog no longer appears for a bank operation that has
  already failed because the bank helper stopped right after asking.

## [0.0.4] - 2026-12-13

### Added

- An address book (main menu → "Address Book") for the people and companies
  you pay regularly: account holder, IBAN, optional BIC, an optional default
  purpose for new transfers and a private note, sorted by name and searchable
  by name, note or IBAN. Adding, changing and removing a contact can be undone.
  "Save to Address Book…" adds the payee of a transfer your bank accepted,
  "Add Payee to Address Book…" in a transaction's menu its other side.
- **Choose…** next to "Recipient" in a transfer, standing order or scheduled
  transfer lists your own accounts (in Kontofux and outside it) and your
  contacts, searchable by name, note or IBAN, and fills in holder, IBAN and
  BIC, and a contact's default purpose unless you typed one. A typed IBAN of an
  own account or a contact is named below "Recipient" and fills in an empty
  name. A transfer to the account it is sent from is refused.
- "Transfer To" in a linked account's menu, and in the menu of the
  transactions' "+" button while one linked account is shown, opens a new
  transfer to the own account picked, filled in. A savings account with a
  reference account offers only that one there; New Transfer isn't
  restricted.
- A savings account gets its login's only checking account as reference
  account, like a securities account: when its bank connection is set up,
  or at its next synchronization (never over one chosen or set to none).
- Main menu → "Statements" lists the stored electronic statements of what is
  selected in the sidebar: one account, a group or all accounts, with "Fetch
  New" for all of them. The sidebar's badge of new statements opens the
  account's statements, and the message after "Fetch Electronic Statements"
  has a "Show" button when new ones arrived.
- Kontofux keeps everything your bank says, not only what it showed before,
  and shows it where it belongs:
  - A transaction's expanded row: for a payment in another currency the
    amount in that currency with the exchange rate, the bank's fees and
    interest ("credited" where they went to your account), when and with
    which card it was paid, on whose behalf somebody was paid (such as the
    shop behind a payment service), why a payment was returned, invoice
    numbers and what the payer wrote with them, and the single payments of a
    batch booking under **Payments in This Batch**. References such as the
    mandate of a direct debit, and the bank's codes, are under **More From
    the Bank**. A transaction the bank gives no name for is called what the
    bank calls the booking.
  - An account's "Edit Account", under **From the Bank**: the kind of
    account, transactions announced but not booked yet, the credit line and
    how much of it is used, limits for transfers, interest rates, and when a
    credit card is charged. These are only shown, never added to a balance.
  - A securities position's detail and the entries from your bank, under
    **From the Bank**: for example the accrued interest, the value in
    another currency, where the price is from, what is blocked and until
    when, and a bond's maturity and interest rate.
  - A statement with information on the closing of the account (and the
    time you have to object to it) or on its terms can be expanded to read
    it, and a payment order you asked your bank about shows the order ID and
    reference the bank gave it, if it did.
- Demo mode (`--dev`): a newly created demo database has a few made-up
  contacts, a sent transfer with its booking, and a bank connection "Demo
  Bank (offline)" for its checking and savings accounts, so transfers,
  standing orders, the payee check and the PIN, TAN and approval dialogs can
  be tried without any bank. Nothing is sent: the demo bank runs inside
  Kontofux's sandboxed bank helper without network access and works only in
  demo mode.

### Changed

- The database format is now version 3, with the address book and room for
  all a bank says. A database of Kontofux 0.0.1 or 0.0.2 is converted when
  it is opened, without losing anything; before it is first saved in the
  new format, the original file is kept next to it as
  `database.kfxdb.v2.bak` (for a database of 0.0.1 `database.kfxdb.v1.bak`)
  until the password or the remembered PINs change. No such copy is kept if
  that first save already changes them, or strengthens the password's key
  derivation: the copy would keep the old secrets. Kontofux 0.0.2 and older
  can't open a database once a newer version has saved it.
- After the update, the first synchronization of each account reads the
  last 90 days again, once, so it takes longer than usual. Transactions you
  have are recognised and not added twice: they are completed with what the
  bank says beyond what Kontofux kept before (the summary counts them as
  "completed with more details"), and your categories, comments and changes
  stay. Where Kontofux 0.0.1 or 0.0.2 lost a part of a purpose or an IBAN
  (behind `IBAN+`, `BIC+` or `PURP+` in some banks' MT940), it is shown, if
  it is clear which transaction it belongs to.
- **Synchronize** (all accounts) leaves out a securities account's
  purchases, sales and transfers if your bank's parameters say they need a
  TAN, and keeps its holdings up to date; the summary and the account's
  Holdings say so. Synchronize the account on its own to get them. That
  holds also where your bank wouldn't ask for the TAN then: Kontofux 0.0.2
  read them there.
- "Import Bank Statements…" is now called "Import Transactions from File…"
  (still Ctrl+I), so that "Statements" always means the documents your bank
  sends.
- The transaction list's rows line up like a table: category, amount, menu
  button and arrow are in the same place in every row, and "Pending" is under
  the amount. In a narrow window the category is there too. A row shows the
  purpose in at most two lines, without the runs of spaces banks pad lines
  with; the search finds a purpose whatever spaces separate its words, and
  the IBANs the details show.
- An expanded transaction shows everything known about it, and every value
  can be selected and copied: first who the money went to or came from, as
  "Recipient" or "Payer" with the name in full, IBAN and BIC (for a returned
  or reversed payment the parties of the original one, as "Counterparty"),
  then the purpose in the bank's lines, the dates and, in a list of several
  accounts, the account with its IBAN; then the category and what else you
  can change. If your bank didn't send the recipient's IBAN or BIC of a
  transfer you sent with Kontofux, they are shown "From your transfer"; for
  a transfer between your accounts, from your other account. New are also
  when a transfer was sent with Kontofux, the purchase or sale of securities
  a payment belongs to, your bank's reference and how the transaction got
  into Kontofux. The stored texts are unchanged.
- IBANs are shown in blocks of four characters, in a font of their own made
  from GNOME's Adwaita Mono, in which 0 and O look different. The gaps are
  not in the text: copying an IBAN gives letters and digits only. IBAN fields
  take a pasted or typed IBAN without its spaces, dashes or dots and in upper
  case.
- The sidebar indents the accounts below their group, and the menu buttons
  of groups and accounts line up in one column. New balances,
  synchronization times and statements no longer move the keyboard focus.
- Scrolling up or down over a chart with a long history scrolls the page
  instead of stopping at the chart. The charts move sideways with horizontal
  scrolling, Shift and the mouse wheel, or their scrollbar.
- Kontofux stays fast with a long history and takes less memory: editing,
  undoing and saving, opening the Transactions tab, switching accounts,
  searching, filtering and scrolling, "Mark as Recurring…", "Transfers
  Between Your Accounts…" and the payments and dividends of securities
  accounts no longer slow down noticeably with the number of transactions.
  "Payment Orders" opens at once: it lists the newest 50 orders and all that
  need your attention, **Show Older Orders** adds more. "New Transfer",
  "Standing Orders" and "Scheduled Transfers" open at once the first time
  after Kontofux started, and show that online banking is being checked.
- Changes are saved together a moment after the last of a series of edits
  (at most 3 seconds after the first) instead of after every single one,
  which spares the disk and the battery. Quitting, closing the window,
  locking, logging out and shutting down save everything first; sending a
  payment and what the bank reports are saved at once.
- Logging out or shutting down while a transfer or another order is being
  sent to your bank waits until its outcome is known and saved: the desktop
  names Kontofux as the reason. If you go ahead anyway, the order is listed
  with an unknown outcome the next time, as before, and is never sent again
  by itself.
- Preferences no longer has an "Online Banking" page. The banking library's
  version is now part of the troubleshooting information (About Kontofux →
  Troubleshooting), and the About dialog's legal section names the banking
  library and the source of the bank directory.

### Fixed

- Some bank data was read incompletely: in MT940, text behind an IBAN, BIC
  or purpose code, and an IBAN or BIC beside an old account number; in camt,
  a booking that names only your own account had it as the counterparty.
  These are read correctly now, and the bookings Kontofux stored before are
  still recognised.
- Expanding a transaction with a long comment, reference or category no
  longer pushes the amounts, menus and arrows of all rows out of the window:
  long values take several lines. In narrow windows with large text a
  securities account's figures, positions and movements, the choice of the
  security type above them and the buttons in "Payment Orders" are no longer
  cut off either, nor, with text of any size, the gain and the buttons in a
  position's detail.
- The transaction list can be used from the keyboard alone: the arrow keys
  and Tab no longer stop at a month's heading, and Home, End, Page Up and
  Page Down move through the list from there. So can the positions and
  movements of a securities account, whose rows the keyboard didn't reach at
  all; after changing or deleting a movement you are back at its place.
- Selecting another account or sort order with the transaction list scrolled
  down always shows the list from its top; it could show its end.
- German: every entry of the main menu has its own access key; some shared
  theirs, such as "Find Transactions" and "Lock".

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

[Unreleased]: https://github.com/kontofux/kontofux/compare/v0.0.9...HEAD
[0.0.9]: https://github.com/kontofux/kontofux/compare/v0.0.8...v0.0.9
[0.0.8]: https://github.com/kontofux/kontofux/compare/v0.0.7...v0.0.8
[0.0.7]: https://github.com/kontofux/kontofux/compare/v0.0.6...v0.0.7
[0.0.6]: https://github.com/kontofux/kontofux/compare/v0.0.5...v0.0.6
[0.0.5]: https://github.com/kontofux/kontofux/compare/v0.0.4...v0.0.5
[0.0.4]: https://github.com/kontofux/kontofux/compare/v0.0.2...v0.0.4
[0.0.2]: https://github.com/kontofux/kontofux/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/kontofux/kontofux/releases/tag/v0.0.1
