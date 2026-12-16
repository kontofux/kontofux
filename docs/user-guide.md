# Using Kontofux

How to set up and use Kontofux's main features. For what Kontofux can and
can't do, see the [README](../README.md#features).

## Your database

On the first start Kontofux asks for a password and creates an encrypted
database. Everything Kontofux knows — accounts, transactions, categories,
bank connections, stored statements — is kept inside it (statements as
encrypted files next to it). Without the password the data can't be read,
and it can't be recovered either: choose a strong password you won't
forget. It can be changed later under main menu → **Change Password…**.

Accounts can be added by hand (**Add Account** on the overview), sorted into
groups, and filled with transactions manually, from statement files or by
bank synchronization. The sidebar lists **All Accounts**, then each group
with its accounts indented below it; selecting a row shows that account,
group or all accounts. Transactions can be given a category and a comment
(see [Reports](#reports)). A new database comes with a list of common
categories (salary, rent, groceries, mobility, …); subcategories are shown
with their category, as in "Groceries › Supermarket". The overview shows the total balance, income and spending of the current
month (or the latest month with transactions before it), and the
development of your balance over a day, week, month, quarter or year.

Every account, group and transaction has a menu: the **⋮** button on its
row, a right-click, a long press, or the Menu key / Shift+F10. On the
Transactions tab, **Search** (Ctrl+F) finds transactions by counterparty,
purpose, IBAN, comment, category or amount; the filter button narrows the
list to unreviewed or pending entries and changes the order. Category and
amount are in columns, followed by the row's menu and the arrow that expands
it; in a narrow window the category is under the amount (with large text the
menu, too). A category too long
for its column is shown in full when you point at it or expand the row. A
row shows the payee in one line and the purpose in at most two. Expanded, it
shows everything known about the transaction, and every value can be selected
and copied: first who the money went to or came from (name, IBAN, BIC), the
purpose in the lines your bank's statement has, dates and, in a list of several
accounts, which of yours it is on; then its category and what else you can
change. **More From the Bank** at the end opens to references (such as the
mandate of a direct debit) and your bank's codes. A transaction your bank gives
no name for is called what the bank calls the booking. The search finds a
purpose however many spaces the bank put between its words, and the purpose and
IBAN as the details show them.

Where your bank says more, the details have it: for a payment in another
currency the **Amount in Foreign Currency** with the exchange rate and the bank's
**Fees**; when and with which card it was paid; on whose behalf somebody was paid,
e.g. the shop behind a payment service (**Ultimate Recipient**; the search finds
it); why a payment was returned, in the bank's words; invoice numbers and what
the payer wrote with them. Fees given back and interest received say
"credited". If your bank booked several payments as one, **Payments in This
Batch** opens to each of them (the search finds their names, too; a long batch
shows 100 more at a time). Old transfers may have an account number and bank
code instead of an IBAN. For a returned or reversed payment the other side is
the **Counterparty**: your bank names the parties of the original payment. A
very long text from your bank shows its beginning and **Show More**.

Not every bank sends the other side's IBAN, and for card payments there is
none. If you sent the transfer with Kontofux and your bank's booking has its
reference, the details show the recipient's IBAN and BIC "From your transfer"
(also after the order is removed from **Payment Orders**), and for a transfer between
your accounts those of your other account. What your bank sent is never
replaced.

A dot in the accent colour at the start of
a row marks a transaction you haven't
reviewed yet; **Reviewed** in its menu (or Ctrl+M) changes that. Pending transactions — announced by
the bank but not booked yet — are striped and say **Pending** under the amount. Negative
amounts and spending are shown in red (red text means nothing else; warnings
are badges, see Reports). With red-green colour blindness, turn on
Preferences → General → **Colours for Red-Green Colour Blindness**: negative
amounts and passed limits then show in orange-red, income in blue, and
category colours change to ones that stay apart; it applies at once.

To change several transactions at once, select them: Ctrl+click (or
Alt+click) selects or deselects one, Shift+click selects everything from the
last one to the clicked one, and from the keyboard Ctrl+Space, Shift+Up/Down
and Ctrl+A do the same. On a touch screen, the **Select** button shows a
check box on every row; a tap then selects. The bar at the bottom marks the
selected transactions as reviewed or unreviewed, sets their category or
deletes them (after asking), and so does the menu of any selected
transaction (right-click or its ⋮ button), headed by how many transactions
it acts on. Ctrl+M marks the selection as reviewed (or unreviewed, if all
already are) and Delete deletes it (after asking), wherever the keyboard
focus is on the Transactions tab, except while typing in a text field. Each can be undone with
**Undo** (marking
transactions that already are reviewed, or unreviewed, changes nothing and
keeps the previous **Undo**). Escape ends
the selection. Only transactions you can see stay selected: a search, a
filter or a collapsed month drops the hidden ones.

Deleting a transaction or an account, and importing a statement file, can be
undone with **Undo** in the message that follows, as long as nothing else
changed meanwhile. Deleting an account also deletes its transactions,
stored statements, bank link and payment orders; Kontofux lists them before
it asks.

## Reports

The **Reports** tab shows where your money went, one period at a time, for
the account or group selected in the sidebar (all accounts by default). It
counts pending transactions. Everything it computes stays in your encrypted
database.
Until your accounts have transactions it says "No Reports Yet".

**Periods.** By default a period runs from one salary to the next: Kontofux
finds your salary among regular incomes and asks you to confirm it (or to
choose another payer, or none, under **Choose Salary…**). If the salary is
late, a note says when it was expected; the period stays open until it
arrives. Use the arrows (or Alt+Left and Alt+Right) for earlier periods; the
menu next to them switches to calendar months or periods starting on a fixed
day of the month. Its first section names whose periods it sets: all
accounts, the group or the account selected in the sidebar. So your checking
account can run from salary to salary while a credit card follows calendar
months. An account follows its group, and a group follows all accounts, until
you choose something else for it; **Same as …** makes it follow again. Salary
periods always start when your salary arrives, also for an account it isn't
paid into (a credit card set to salary periods shows what you spent with it
since your salary). Budgets, trends, averages and the forecast use the
periods of the selection shown: a group uses its periods also for accounts in
it that have periods of their own.

**Warnings.** What needs a look carries a badge with an icon and words: amber
with a triangle when a limit comes close (a budget 90 % used, or spent faster
than the period allows), red with a round sign when it is passed (a budget
exceeded, more spent than earned, or the balance expected below zero before
your next salary, "Short by 8 € until your salary"). In the current period,
**Needs Attention** at the top lists the three most urgent; selecting one
moves to its budget, the forecast or the spending by category.

**Summary.** Income is all money that came in, spending all money that went
out (never below zero, shown in red), and what is left over is the
difference: for a single account, exactly how its balance changed, and in
red with its minus sign when it went down. Each is compared with the
average of earlier periods. A note says what income and spending include
besides your income and purchases: refunds, and money moved from or to
savings or your other accounts. The savings rate looks only at what you
really earned and spent: refunds lower the spending they belong to, and
moving money between your accounts is neither. So moving 500 € from your
checking account to savings doesn't lower your savings rate, and a large
refund doesn't count as income there. In the current salary period a
sentence says when your last salary arrived, how much you spent since then
and what is left, and how that compares with what you usually spent by this
day.

**Transfers between your accounts.** Money you move between your own
accounts is neither income nor spending where both accounts are counted:
with **All Accounts** every such move cancels out. For one account (or a
group) a move to an account outside it shows as its own line, **To Savings
and Investments** (a savings, investment or securities account, or one you
keep savings on) or **To Your Other Accounts**, and money coming back as **From …**, so
you never seem to have received more than you did. Kontofux finds such
transfers by itself when the counterparty's IBAN is one of your accounts, or
when an opposite booking of the same amount is on another of your accounts
in Kontofux within five days (bank holidays and weekends delay bookings) and
nothing else fits; if two bookings could fit, it doesn't guess. Money from
someone else's account (a friend paying you back) is never taken for the
other side of such a pair unless the booking it would pair with names your
account or you marked it as a transfer, and an equal amount alone is never
enough: one of the two bookings must also name one of your accounts (its
IBAN, account number or name), say it is a transfer ("Umbuchung"), be named
like you, or be a card statement paid to your card account. Accounts you
have outside Kontofux (a depot, an account at another bank) can be added
under **Transfers Between Your Accounts…** in the Reports menu (**Your Other
Accounts**), saying whether you keep savings there. Transactions named like an
account holder or described as a transfer ("Umbuchung", "Übertrag") are only
suggested there (and in a hint on the Reports tab): **Yes** marks them as
transfers (with an IBAN, it adds the account, so later ones are found too),
**No** means Kontofux won't suggest that payee again. Possible payments of
securities purchases and sales are suggested there too (see "Payments and
dividends" under "Securities accounts"). In the transaction
list, a transfer shows a transfer icon and its other account ("To
“Tagesgeld”"); **Transfer Between My Accounts** in its menu or details, or
**Mark as Transfer Between My Accounts** / **Mark as Not a Transfer** for a
selection, decides it yourself, and your decision always wins. After marking
a transaction to or from an IBAN that isn't yours yet, **Always…** offers to
add it to your other accounts.

**Forecast** (current period). What your checking, credit card and cash
accounts are expected to hold when the period ends (before your next salary,
in salary periods), with a likely range, and about how much you can spend
per day until then. It starts from today's balance (pending transactions
included), takes off the regular payments still due before the period ends
(listed under **Still Due**: a payment already booked, also one your bank
shows ahead of its date, isn't counted again), and the everyday spending of
your last six periods: the usual amount gives the expected balance, cheaper
and more expensive periods the range. The chart shows the balance so far,
the expected balance as a dashed line in the shaded range and dots where
payments are due. With less than two complete periods of history only the
payments still due are shown, and while your salary is late there is no
forecast until it arrives. The per-day amount is never below zero, and money
still to come in (in calendar months, for example, your salary at the end of
the month) only counts from the day it arrives.

**Budgets** set a limit per period for a category (and its subcategories):
**Add Budget…** suggests what you usually spent, and **Carry Over** adds
what is left of a period to the next one (or takes overspending from it).
A refund gives budget back in the period it arrives, also when the purchase
was in an earlier one; what a budget used never goes below zero. Without
**Carry Over** a refund larger than that period's spending is lost there;
with it, the refund counts in full ("120 € refunded") and carries on. Each
budget shows what you spent of it and what is left or how much you are over;
its bar is grey up to the limit, amber when nearly used up, and red with a
mark at the limit when exceeded, and a badge warns when it is nearly used up,
spent faster than the period allows, or exceeded. A new amount applies
from the current period on; earlier periods keep theirs. If a budget's
category stops counting as spending (under **Categories and Rules…**), the
budget is paused: it says so and can be removed, and it comes back as it was
if the category counts as spending again.

**By category.** Spending lists your purchases by category, then money moved
to savings and to your other accounts; income lists income by category,
**Refunded Spending** (money back in spending categories, by category) and
money moved from savings or your other accounts. Each line is compared with
the average of earlier periods; select one to see its transactions on the
Transactions tab (**Show All** there shows every transaction again). A category's menu also shows its trend over all periods
and sets a budget. The **Income and Spending** chart shows every period;
select a bar to view that period. **Category Trend** shows one category over
all periods with its average and, if it has one, its budget. A chart wider
than the window moves sideways with horizontal scrolling (on a touchpad, or
Shift and the mouse wheel) or the scrollbar below it; scrolling up or down
over it scrolls the page.

**Fixed Costs and Subscriptions.** Payments that repeat (rent, insurance,
subscriptions, phone bills) are found in the last two years, yearly and
half-yearly ones in the last four: how often they
come, when the next one is due, the expected amount (whether it varies, and
"was …" after a recent price change) and about how much they add up to per
month. Regular income, payments that may have ended (the next one is late)
and ended ones are grouped below. A payment's menu shows its transactions,
changes it (**Change…**), or tells Kontofux that it **Has Ended** or is **Not
Recurring** (both can be undone; an ended one can be marked **Still Active**
again, and a new payment brings it back by itself). The forecast relies only
on payments Kontofux is sure about: a yearly payment once it came three times,
or twice by the same direct debit mandate.

**Mark as Recurring.** If Kontofux hasn't recognised a regular payment (a new
contract, a yearly fee paid once so far), choose **Mark as Recurring…** in the
transaction's menu, its details, or for several selected payments of one
counterparty. Pick how often it repeats, confirm the expected amount and the
next payment: the forecast, "Still due" and the fixed costs count on it at
once. Later payments of the same counterparty within about 15 % of the amount
belong to it; if Kontofux finds the payment by itself as well, your settings
win. **Remove Mark** in its menu in the fixed costs takes the mark back (with
undo).

**Categories.** Kontofux categorises transactions automatically (shown dimmed in the
transaction list). To change one, choose **Change Category…** in its menu; if
the transaction has a counterparty, IBAN or mandate, Kontofux offers
**Always…** to create a rule for similar transactions; **Automatic** in the
category list goes back to what the rules give. **Categorise Transactions…**
in the Reports menu (or the hint shown when many transactions have no
category) groups the transactions without a category by payee:
choosing a category for a group saves a rule, so later ones get it too. If
that rule would also change transactions outside the group, the rule editor
opens first so you can check it.
**Categories and Rules…** lets you add, rename, recolour and delete
categories, decide what a category counts as (spending, income, savings or
not counted), and edit your rules or switch off built-in ones.

## Securities accounts

A securities account (depot) holds securities instead of money. Its value
in the sidebar is the value of its holdings; when its prices are more than
three days old, the sidebar names their day ("prices from 2 Dec"). Price
changes are never income or spending: a securities account has no
transactions, and its purchases and sales are paid from another account,
where they count as money saved or taken back.

With a securities account selected, the main view shows **Overview** and
**Holdings**:

- **Overview** shows the account's value with the day of its prices (with a
  warning once they are more than five days old), its unrealised gain (what
  the securities held gained since they were bought) and what was realised
  this year, how the value is spread over the types of security (shares,
  ETFs, funds, bonds and others), and the value over time, from the
  holdings recorded for it.
- **Holdings** lists the **Positions** (sorted by value, name or gain, and
  for one type of security only if you choose; sold ones under **Closed
  Positions**) or the **Movements**: the purchases, sales, transfers and
  splits, newest first. A position's price is named with its day when it is
  older than the statement.

Choose a position to see its detail: its value and gain, where its cost
comes from ("from your entries": the purchases recorded, first in, first
out, fees included; or "from your bank": the average purchase price your
bank reports), its value over time, what it realised and the taxes
withheld, the dividends attributed to it, and its purchases and sales. A
figure Kontofux can't know is shown as "—", never estimated; for example
the gain of securities transferred in without a known cost. When your
entries don't explain the quantity your bank reports, the detail says by
how much, and a warning sign marks the position in the list. Gains are
shown before taxes: Kontofux doesn't compute taxes, and its figures are no
tax statement. Losses are shown in red, and every gain has its sign.

A group with only securities accounts has no Reports, and its Transactions
page says where purchases and sales are.

### Purchases, sales and prices

Kontofux computes a position's cost and gains itself from its purchases
and sales, also when your bank reports only an average purchase price or
none: keep the list of a position's purchases, sales, transfers and splits
complete, and its cost comes "from your entries".

- **Add Purchase…** in the **+** menu of **Holdings**, or the **+** next to
  **Purchases and Sales** in a position's detail (purchase, sale, transfer
  in, transfer out or split), adds an entry; choosing an entry in either
  list opens it. Quantities and prices are read exactly as typed, in your
  number format, with as many decimal places as they have (never rounded);
  a number that could also be read with a thousands separator, such as
  "1.000" with a decimal point, is refused rather than guessed.
- For a purchase or sale, the **Amount Paid** or **Amount Received** (what
  moved on the account that paid) is computed from quantity × price plus
  the fees (minus the fees and the taxes withheld for a sale), rounded to
  the cent; enter another amount where your statement says so.
- A split is entered as the units before and after it (1 and 4 for a 1:4
  split); a split that doesn't divide every purchase exactly is refused.
- An entry from your bank keeps its security, type, dates, quantity and the
  amount the bank reported; you can add its price, fees, taxes and a note.
  It can't be deleted (the next synchronization would bring it back), but
  switching off **Count This Entry** (saved with the entry) leaves it out
  until you switch it on again. Your own entries can be deleted.
- When your entries don't explain the quantity your bank reports, the
  position's detail offers what may be missing: **Add Purchase**, **Add
  Sale**, **Add Split** (with the ratio and day that would explain it) or
  **Use Bank's Average Price**, which prepares a transfer in of the
  missing units at the bank's average purchase price, marked as an
  estimate. When an entry of yours may describe the same movement as one
  from your bank, the detail says so; **Review Entry** opens yours.
- **From the Bank** in a position's detail shows what else your bank says
  about it, where it says it: the accrued interest, the value in another
  currency, where the price is from, what is blocked and until when, how it is
  kept, and the maturity and interest rate of a bond or the terms of an option.
  An entry from your bank has the same at the end, for example the amount in
  a foreign currency or that the securities moved in a corporate action.
- **Security Type** in a position's detail sets its type; **Automatic**
  goes back to the guess from its name.
- **Add Security…** adds a security (name, optionally its ISIN, which is
  checked, and WKN; bonds are held as a nominal amount) and then asks for
  its first purchase (or another first entry); cancelling that doesn't
  keep the security, which would show nowhere without an entry.
- **Edit Security** (the pencil in a position's detail, or next to the
  security in an entry) changes a security's name, ISIN, WKN and type; its
  currency and whether it is held as a nominal amount only while no entry
  or recorded price uses it. Of a security your bank reports, the ISIN and
  WKN it has stay as they are (the bank finds it by them; one it lacks can
  be added once), and without either its name; an ISIN, WKN or name
  another security has already is refused. A security nothing uses any
  more can be removed there (**Remove Security**). A security is shared
  by all your securities accounts.
- **Update Prices…** (a securities account whose prices don't come from
  your bank) records a price for each position on a day: its value is the
  quantity held then times the price. Kontofux keeps every day of the last
  three months, before that the newest prices of each week, and after two
  years those of each month: prices for a day that wouldn't be kept are
  refused.
- **Get Older Movements From Bank…** (a linked securities account) fetches
  purchases, sales and transfers from a day you choose; most banks ask for
  a TAN for that.

### Payments and dividends

A purchase is paid from one of your accounts and a sale's proceeds arrive
on one: Kontofux links that transaction to the entry. A linked payment is
money moved to or from the securities account, not spending or income: the
transaction list shows it with the transfer icon as "To “Broker Depot”" (or
"From …"), and for that account alone the Reports show it as **To Savings
and Investments**. Dividends stay income (**Interest & Dividends**); a
dividend that names the security is also counted in its position's
**Dividends received**.

- Kontofux links a payment by itself when it is booked on the securities
  account's **Reference Account** (without one: on the other accounts of
  its bank connection) within five days of the settlement date, for
  exactly the amount paid or received, when nothing else fits and it shows
  that it is the trade: its text names the depot number, the ISIN or the
  WKN, or (on the reference account) the securities account's bank is the
  other party, or its text speaks of a securities trade. A transaction
  that fits only by its amount and day could be anything, rent for
  example: it is suggested, not linked. If two could fit, it doesn't
  guess. A dividend is
  attributed when it is booked there, its text names the ISIN or WKN of a
  security of that account and says it is a dividend ("Dividende",
  "Ausschüttung", "Ertrag").
- **Payment** in an entry shows the linked transaction; **Change…** lists
  the transactions within ten days of its date that went the right way
  and pay for no other entry, and **Remove Link** removes the link (and
  Kontofux won't link one by itself again). A payment always goes the
  entry's way: changing a purchase into a sale leaves its payment
  unlinked (until you change it back), and Kontofux looks for the right
  one by itself.
- **Record as Securities Purchase…** (or **Sale…**) in a transaction's menu
  adds an entry for it, with its day and amount, linked to it: the main
  way for a securities account you keep by hand. With several securities
  accounts it is recorded in the one paid from that account, or asks.
- Payments Kontofux isn't sure about are suggested under **Transfers
  Between Your Accounts…** (and in the hint on the Reports tab): a
  transaction that fits an entry only by its amount and day, or not as the
  only one, and recent ones whose text speaks of a securities trade ("Wertpapierkauf", "WP-Kauf",
  "Sparplan"). **Yes** links it (or records it as a new entry), **No**
  means it won't be suggested for that account again.
- Your own choices always win: **Mark as Not a Transfer** keeps a
  transaction from being a payment, and links you made or removed stay as
  they are when Kontofux looks for payments again (after a
  synchronization, an import, a change of entries or of the reference
  account). Deleting a transaction removes its link; a pending payment
  that gets booked keeps it.

### Account settings of a securities account

In the account's settings (**Edit Account**), **Type** can become
**Securities Account** only for an account without transactions, and a
securities account keeps its type once it has entries. Without entries it
can become another type again, for example after your bank's account was
taken for a securities account: its recorded holdings and prices are
deleted with the change, and Kontofux asks before. Its
balance is the value of its holdings once they have prices and can't be
typed then. **Reference Account** (also for savings accounts: the one account their
**Transfer To** offers, see "Transfers and standing orders") is the
account its money moves to and from: any other account that isn't a
securities account, of any bank or none. Changing it looks for the
payments of the securities account there anew; links you made stay. If
you set it to none, Kontofux doesn't choose one again by itself. A
securities account you add by hand goes to the group **Investments**
unless you choose another. Deleting a securities account
names how many entries and recorded holdings go with it.

## Locking

Main menu → **Lock** (Ctrl+L) closes the database and asks for the password
again. Kontofux also locks by itself when the screen locks, before the
computer suspends, and after it hasn't been used for a while (15 minutes
unless changed under Preferences → General). It never locks in the middle
of talking to your bank, such as sending a payment, but once that has
finished. If your latest changes could not be saved, it tries once more
before locking; if that fails too, it stays unlocked and tells you so.

## Adding a bank

Kontofux connects to German banks via FinTS with PIN/TAN. Open the main
menu → **Add Bank Connection…** and enter your bank code (Bankleitzahl) or
IBAN. Kontofux looks your bank up in the list of FinTS banks of the German
banking industry and fills in its name and FinTS server address; check that
the bank shown is yours. If the list names no server for it (or your bank
has a newer address), enter the address your bank publishes, usually on its
website. Then enter your online banking login name (and customer ID if
your bank uses one) and connect: your bank
asks for your PIN and usually a TAN. Then choose your TAN method (and, where
your bank asks for one, your TAN device) and decide for each account whether
to add it, link it to an existing account, or leave it out. A securities
account (depot) your bank lists is added as a securities account, in the
group **Investments**; it can be linked only to a securities account or to
an account without transactions, which then becomes one. If the
connection has exactly one checking account, it becomes the reference
account of its securities accounts (the account purchases are paid from)
and savings accounts (the account they transfer to), unless you chose
one or set it to none; savings accounts added before get it at their
next synchronization. You can change it in the account's settings at any
time. Connections are
managed (TAN method, account list, removal) under **Bank Connections**.
Removing a connection keeps your accounts and transactions.

Your PIN is asked for each time unless you check **Remember PIN** in the PIN
dialog (or turn it on in the connection's details): then it is kept inside
the encrypted database, so it is only as safe as your database password,
and stored only once your bank has accepted it. If your bank rejects a
remembered PIN, Kontofux deletes it and asks again; TANs are never stored.

## FinTS product registration

Since August 2019 banks only admit FinTS software that is registered with
the German banking industry (Deutsche Kreditwirtschaft). Every program sends
its registration number with each connection. Kontofux is registered: the
builds the Kontofux project publishes have the number built in and send it
for you. There is nothing to enter, and Kontofux never shows the number.

A build of Kontofux made from source without the number (see
[Building Kontofux](building.md#the-fints-product-registration)) can't
connect to banks: it doesn't contact the bank at all and says that the
build has no FinTS registration. Everything that doesn't talk to a bank
works as usual, including importing statement files.

## Synchronizing accounts

What else your bank says about an account is in **Edit Account** under **From the
Bank**, with the day it is of: the kind of account, transactions announced but
not booked yet, the credit line and how much of it is used, limits for transfers,
interest rates, and when a credit card is charged. Kontofux only shows these; some
banks give the whole balance under **Pending Transactions**, so it is never added
to yours.

To fetch balances and transactions, press the **Synchronize** button in the
header bar (Ctrl+R): all linked accounts are updated, the first time with the
last 90 days. Single accounts can be synchronized from their context menu,
and **Bank Connections** → a connection → **Fetch Older Transactions…** gets
older history (most banks ask for a TAN for that; a bank keeps only a
limited history, and Kontofux tells you when it sent less). Transactions
already in Kontofux are recognised and not added twice; your categories and
comments stay. If the bank says more about one of them than Kontofux has, such
as the original amount of a payment abroad, it is added to the details: the
summary says how many were “completed with more details”. After an update from
Kontofux 0.0.1 or 0.0.2, the first synchronization of each account reads the
last 90 days again once for that. Transactions your bank hasn't booked yet are marked
**Pending**, or **Future** when the bank has them on its books for a later
date; they are replaced by the booking once it arrives and don't count
towards the balance. If the bank didn't send everything, Kontofux adds the
booked transactions it got and says so. Messages your bank sends you are
shown after the operation. A transaction from your bank or a statement file that you delete stays
deleted: the next synchronization or import of the same period doesn't bring
it back. Deleting or editing such a transaction doesn't change the account
balance, which is the one your bank reported. Kontofux remembers up to 1000
deleted transactions per account (the oldest are forgotten beyond that); the
account's menu → **Allow Deleted Transactions Again…** forgets them, so that
the next synchronization or import may bring them back.

A securities account linked to your bank gets the securities it holds and
their value, and the purchases, sales and transfers of the last 90 days
(later on, since the last synchronization); older ones come when you ask
for older history (most banks want a TAN for that). If your bank asks for a
TAN every time it sends the holdings, **Synchronize** leaves that account
out, so that a TAN isn't needed for every synchronization, and its summary
and the account's **Holdings** say so: synchronize it from its context menu
or with its connection. If it asks for one only for the purchases, sales and
transfers, only those are left out, and the holdings stay up to date.
Kontofux goes by what your bank's parameters say: if they want a TAN for
the purchases, sales and transfers, **Synchronize** leaves them out even
where your bank wouldn't ask for one then (earlier versions read them);
synchronizing the account on its own gets them. An account linked earlier
that has no transactions and that your bank reports as a securities
account becomes one with its next synchronization, and Kontofux tells you
so; an account with transactions is never changed.

## TAN procedures

- TANs by text message or from an app: type the TAN.
- pushTAN / decoupled approval in your banking app: approve there; Kontofux
  notices the approval by itself (**Check Now** asks the bank at once).
- photoTAN and QR codes: shown in the dialog (zoomable).
- chipTAN with a flicker code: size and speed adjustable and remembered; the
  start code and the details for manual entry are always shown too.
- chipTAN manual: the details to type into your TAN generator are shown.

chipTAN USB (a TAN generator connected by cable) is not supported.

## Electronic statements

**Fetch Electronic Statements** in the main menu, or **Fetch New** in the
statements of an account or group, downloads the PDF statements your bank
offers. They are stored encrypted next to the database, and only once they
are stored are they acknowledged to a bank that requires that; a statement
Kontofux can't keep stays waiting in your online banking. When new ones
arrived, **Show** on the message lists them.

Main menu → **Statements** lists the stored statements of what is selected
in the sidebar: one account, a group, or all accounts (one list per
account, with its group's name). An account's context menu → **Statements**
lists that account's.
New statements are marked until you open them; an account that has some
shows a document button in the sidebar, which opens its statements.
**Open** shows a statement in your PDF viewer (from a temporary decrypted
copy that is removed two minutes later, or when Kontofux quits); **Save
As…** stores a decrypted copy where you choose. A statement your bank sends
with information on the closing of the account (with the time you have to
object to it) or on its terms can be expanded to read that.

## Importing transactions from files

Main menu → **Import Transactions from File…** (Ctrl+I) reads CAMT (XML: camt.052 account
reports, camt.053 statements and camt.054 notifications, such as the
itemisation of a direct debit collection), MT940 and MT942 files. Kontofux
recognises the format (asking only when it can't) and the account (asking when that
isn't clear), shows what is new, and skips entries it already has — also
those that came in through a bank sync. Several statements of the same
account in one file (e.g. one per day) take one choice; **New Account**
creates a single account for them.

## Transfers and standing orders

Main menu → **New Transfer…**, or an account's context menu → **New
Transfer…** / **Standing Orders** / **Scheduled Transfers**. Where your bank
offers them, a transfer can be an instant transfer or be executed on a
chosen date; standing orders can be created, changed (also from a later
execution on), suspended for a number of executions or until a date, and
deleted; transfers scheduled for a later date can be changed or deleted.

To send money to one of your own accounts or to a contact of your address
book, press **Choose…** next to **Recipient** and pick it: the list holds
your accounts in Kontofux (in euro, with an IBAN; not securities accounts)
and your accounts outside Kontofux (**Your Other Accounts** under
**Transfers Between Your Accounts…**) under **Your Accounts**, then your
contacts under **Address Book** (see "Address book"), and you can search it
by name, note or IBAN. Choosing one fills in the account holder's name, the
IBAN and the BIC, and a contact's default purpose unless you typed a
purpose; you can still change everything before the review. Choosing
another recipient replaces what Kontofux filled in, and changing the IBAN
removes it (a purpose and a BIC you typed stay). **Edit Address
Book…** at the bottom of the list opens the address book. If you type the
IBAN of one of your accounts or contacts, Kontofux names it below
**Recipient** and fills in the holder's name unless you typed one. The
account the money leaves from is never offered, and a transfer to it is
refused.

Quicker: **Transfer To** in a linked account's context menu lists your
accounts and opens a new transfer from that account to the one you pick,
filled in as with **Choose…**, ready for the amount. While the
transactions of one linked account are shown, the **+** button above them
has a menu with **New Transfer…** and **Transfer To** as well; the button
itself still adds a transaction. Savings accounts can usually send money
only to their reference account: a savings account that has one (**Edit
Account** → **Reference Account**) offers only that account here (nothing
if it has no IBAN, or the savings account's own); without one, and for
every other account, all your accounts are offered. Securities accounts have no **Transfer To**, and it
never lists contacts. Only this shortcut is restricted: **New Transfer…**
and **Choose…** always offer all your accounts, since banks differ.

Kontofux shows IBANs in blocks of four characters. The gaps between the blocks
are only drawn, there are no spaces in the IBAN: selecting or copying one
anywhere in Kontofux gives letters and digits only, and an IBAN typed or
pasted with spaces, dashes or dots (or in lower case) is taken without them,
in upper case.

Kontofux checks the details (IBAN, characters SEPA allows, your bank's
limits and lead times) and has the order written exactly as your bank will
get it before showing everything for review: if a character had to be
replaced (e.g. "ü" is sent as "ue"), the review lists it under **Sent
Differently**. Nothing is sent until you press **Send Transfer** (or the
button of the order), and exactly what you reviewed is sent. If your bank's
Verification of Payee reports that the name doesn't match the account, you
decide whether to cancel or send anyway — "Send Anyway" moves the risk of a
wrong payee to you.

Log out or shut down only once the order is done: until its outcome is
saved, also while it waits for your TAN or approval, your desktop names
Kontofux as a reason to wait. If you go ahead anyway, the order's outcome is
unknown the next time you start Kontofux.

Sent orders are listed under **Payment Orders**, the newest first; **Show
Older Orders** at the end of the list adds older ones. An order you should
check is always listed, however old it is. If Kontofux can't tell whether
the bank received a transfer (e.g. the connection dropped), it says so and
never sends it again by itself: check with your bank, then mark the
order there. Kontofux keeps track of such orders until you have checked them,
and learns by itself when the bank turns out to have accepted one; an order
it can't match to one of its own is listed with **Dismiss**. The next
synchronization (or statement import) recognises the booking by its
end-to-end reference. Before you review a transfer to the same IBAN with
the same amount as one whose outcome is open or that was sent in the last
24 hours, Kontofux reminds you of it. Should an order Kontofux recorded as
not executed turn up on your account after all, it warns you: check for a
double payment. If you ask your bank about an order, its details have the
order ID and the reference the bank gave it, if it did.

Always check payee and amount on your TAN device or in your banking app
before confirming: that confirmation is what the bank executes. Kontofux
shows the payment you are authorising in its TAN and approval dialogs for
comparison.

## Address book

Main menu → **Address Book** lists the people and companies you pay, or
are paid by, regularly, sorted by name; type to search by name, note or
IBAN. **+** (or **Add Contact**) adds one, choosing a contact edits it, and
**Remove Contact** in the editor removes it. Every change can be undone
from the message that confirms it.

A contact is one account: the account holder's name exactly as the bank
knows it (your bank's Verification of Payee compares it), the IBAN, and
optionally the BIC (filled in from the bank directory for German IBANs), a
default purpose that a new transfer to the contact starts with, and a note
that is only for you (e.g. "Landlord"; it is never sent). Someone with two
accounts gets two contacts. Kontofux refuses an IBAN that another contact
has already, and one of your own accounts that **Choose…** offers as yours
already (accounts in another currency and securities accounts aren't
offered there, so their IBANs can be contacts).

After a transfer your bank accepted, **Save to Address Book…** on the
result page adds its payee, filled in for you to check; a transaction's
menu offers **Add Payee to Address Book…** when the other side's IBAN is known,
from your bank or from the transfer you sent. Neither appears for an IBAN that is yours or already in the address
book. Contacts are kept only in your encrypted database.

## Backups

Kontofux keeps backups of your database by itself, in the folder `backups/`
next to it (see [Where your data is](#where-your-data-is)):

- **Automatically** when you first change something each day (or each week,
  see below): the database as it was before that change, so the backup is
  how your data looked at the start of the day.
- **Before risky changes**: an import, deleting an account or a category,
  a password change, and a restore. The five newest of these are kept.
- **Back Up Now** in Preferences → **Backups** makes one you keep until you
  delete it.

Preferences → **Backups** shows them, newest first, with the reason, the
size and whether a backup opens with **Other password** than your database
has now. There you can turn **Back Up Automatically** off (this also stops
the backups before risky changes), choose **How Often** (every day or every
week) and how many **Automatic Backups Kept** (2 to 50; the oldest are
deleted once there are more), and open the folder. A backup on the same
disk protects against mistakes and a damaged file, not against losing the
disk: see **Save a Copy…** below. A backup costs little space until the
database changes after it was made; a disk that is almost full gets no new
backups, and Kontofux says so once.

**Restore…** on a backup first checks it (a backup made with another
password asks for that password) and tells you what it holds: how many
accounts and transactions, the newest booking, and what restoring it
changes. Your current database is kept as a backup first, so **Undo** in the
message after the restore (or restoring that backup later) brings it back.
Payment orders that were not finished in the backup are never sent again:
their outcome is marked as unknown, so check them with your bank. The next
synchronization fetches the bookings since the backup was made. Restoring
waits until a bank operation has finished.

Each backup opens with the password your database had when it was made and
holds the bank PINs remembered then, also after you change your password.
After a password change Kontofux tells you how many backups still open with
the earlier one; **Delete Backups With Another Password…** deletes them
(except the copies of what a restore or another program replaced, which may
be your newest data) if you think an old password became known. A single backup can be deleted with the
button on its row.

**Save a Copy…** in the main menu saves a copy of the database where you
choose, e.g. on a USB stick or another disk. The copy opens with the
password you have now, also after you change it, and contains the
remembered bank PINs: keep it somewhere safe. To use it, put it in place of
`database.kfxdb` while Kontofux is closed.

If another program replaces the database file while Kontofux has it open
(e.g. a sync tool, or a copy put back by hand), Kontofux stops saving and
says so. **Keep My Version…** then saves your version over it; the other
version is kept in `backups/` ("Replaced by another program") and can be
restored like any backup. Payment orders sent from the other version (e.g.
on another computer) are only in that backup: Kontofux doesn't track them
any more, so check their outcome with your bank.

## Where your data is

- Native installation: `~/.local/share/kontofux/`
- Flatpak: `~/.var/app/io.github.kontofux.Kontofux/data/kontofux/`

`database.kfxdb` (the encrypted database), `database.kfxdb.bak` (the
version from before your last session, as protection against damage),
`database.kfxdb.v1.bak`, `database.kfxdb.v2.bak`, … (your database as an
older version of Kontofux left it, kept when a newer version first converted
it; Kontofux tells you when it converts the database, and the older version
can still open that file), `backups/` (see [Backups](#backups)),
`attachments/` (encrypted statements) and `settings.xml` (preferences, not
secret). Back up the directory to back up Kontofux; the backup is as safe
as your password. Copies Kontofux keeps open with the password they were
made with and hold the PINs remembered then, also after you change your
password: delete them if you think an old password became known.

If `database.kfxdb` is ever damaged, the password page offers **Restore
Backup…**: choose a backup; the damaged file is kept in `backups/` and the
backup is put in its place. Changes made after the backup was made are not
in it. If `database.kfxdb` is missing but backups or documents of it are
there, Kontofux says so instead of creating a new database, and offers to restore
a backup or to start over (the backups and documents found are moved to
a folder `orphaned-<date and time>`, nothing is deleted). If Kontofux can't
write to the folder (e.g. on a disk mounted read-only), it says so and names
the folder instead of opening the database.

## Trying Kontofux with demo data

Start Kontofux with `--dev` (Flatpak: `flatpak run io.github.kontofux.Kontofux
--dev`) to get a separate database filled with demo accounts and
transactions. It never touches your real data, and its window title starts
with "DEMO". Online banking in this mode talks to no real bank. The demo
database comes with a bank connection "Demo Bank (offline)" for its
checking and savings accounts, so you can try transfers and standing
orders with every step a bank asks for: any PIN and any six-digit TAN are
accepted (except `000000`, which the demo bank refuses), larger amounts
are approved "on another device" by themselves after a few seconds, and
the payee check warns about a name that doesn't fit. Nothing is ever sent, so
a transfer you try never shows up as a transaction; the demo has one that looks
sent and booked (to Erika Mustermann, a few days back).
Developers can also use a local demo bank (see `docs/development.md`).
