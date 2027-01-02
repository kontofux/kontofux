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

Accounts can be added by hand or from your bank, sorted into groups, and
filled with transactions manually, from statement files or by bank
synchronization (see [Accounts and groups](#accounts-and-groups)). The
sidebar lists **All Accounts**, then each group with its accounts indented
below it; selecting a row shows that account, group or all accounts in the
tabs **Overview** (see [The Overview](#the-overview)), **Transactions**,
**Holdings** (where securities accounts are selected), **Reports** and
**Statements**. Transactions can be given a category and a comment (see
[Reports](#reports)). A new database comes with a list of common categories
(salary, rent, groceries, mobility, …); subcategories are shown with their
category, as in "Groceries › Supermarket".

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
amounts and spending are shown in red; a positive balance, a booking or a total
keeps the normal text colour. A figure that tells how something developed is
coloured by whether that is good or bad, not by its sign: green when it is
better, red when it is worse. These are the gain or loss of securities, the
change of your balance on the Overview, the income or spending of a complete
period against what is usual, and a fixed cost's new price. So more spending
is red and a cheaper subscription green. Such a figure always has its sign or
says "more" or "less", and screen readers say "gain" or "loss"; single
categories and a period still running are never coloured. Red text means
nothing else; warnings are badges, see Reports. With red-green colour
blindness, turn on Preferences → General → **Colours for Red-Green Colour
Blindness**: negative amounts, worse developments and passed limits then show
in orange-red, better developments and income in blue, and category colours
change to ones that stay apart; it applies at once.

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
it asks. If it has statements, the question also offers to save them as files
first (see [Exporting and importing statements](#exporting-and-importing-statements)).

## Dates

Dates in numbers look as your system writes them (in GNOME: Settings → System →
Region & Language → **Formats**), whatever language the texts are in. To choose
another format, open Preferences → Localization → **Date Format**; its list
shows the last day of the year in each: 31.12.2026, 31/12/2026, 31-12-2026,
12/31/2026 and 2026-12-31. It applies at once. Headings, charts and sentences
name the month ("31 December 2026") in the language of the texts.

Every field for a date can be typed in and has a calendar at its end. When you
leave the field, the date is written out in your format, so you see which day
Kontofux understood. You can type it

- in your format, also without leading zeros (1.5.2026),
- as 2026-12-31 or 31.12.2026, whatever format you use,
- with slashes or dashes and the year at the end (03/04/2026) in the order of
  your format. With 2026-12-31 as your format, such a date is refused: it could
  be two different days, and Kontofux doesn't guess.

The year needs four digits. A date that can't be read is marked, stays as you
typed it, and nothing is saved or sent until it is corrected.

Files are independent of this: a table file is read in the **Date Format** of
its columns (see [Table files](#table-files-csv)), and the names of backups,
copies and statements always have dates like 2026-12-31.

The Flatpak may lack the data of a less common region; dates then look like
2026-12-31 or as usual in the language of the texts. Choose your format in
Preferences in that case.

## Accounts and groups

The **+** button above the account list opens a menu: **New Account…** adds
an account by hand (in the group selected in the sidebar, unless you choose
another), **New Bank Connection…** connects your bank (see
[Adding a bank](#adding-a-bank)), and **New Account Group…** adds an empty
group: enter its name, and whether it shows its total. A name another group
has already is refused.

Every account is in exactly one group, and a group can hold any kind of
account, also securities accounts together with others (see
[Groups with accounts and securities accounts](#groups-with-accounts-and-securities-accounts)).
**Show Total** in a group's menu, or in **Edit Group…**, shows the sum of its
accounts under the group's name, the same sum as the Overview's: balances as
your bank reports them, securities accounts with their value, loans and
credit cards with their negative balances. Amounts in different currencies
are never added up: each currency has its own line. A negative total is red.
It is off for every group until you switch it on.

A group stays when its last account leaves it. Selecting an empty group says
how to fill it, with **New Account…**. Only an empty group can be deleted:
**Delete Group** in its menu (with **Undo**).

**Moving accounts and groups.** Drag an account to where it should be: a
line shows where it will land, in its group or in another one, and dropped
on a group's row it becomes the last account of that group, also of an empty
one. Drag a group to move it with its accounts above or below another group;
**All Accounts** stays first. Near the top or bottom of the list it scrolls.
Without dragging, the menus of accounts and groups have **Move Up** and
**Move Down**, and an account's menu has **Move to Group**, with the other
groups and **New Group…**, which creates a group and moves the account into
it. Alt+Up and Alt+Down move the account or group whose row has the keyboard
focus; an account at the edge of its group moves on into the next group.
Every move can be undone with **Undo** in its message, and a screen reader
says where it went ("Giro, 2 of 3 in Savings"). On a touch screen, moving
your finger scrolls the list, and a long press opens the menu with the same
moves. An account moved into a group whose report periods you set follows
that group's periods (see [Reports](#reports)), unless it has its own.

### A credit card's bill

If a credit card's bill is debited from one of your checking accounts, always
in full, say so in the card's settings (**Edit Account**), and the forecast
counts it on its day:

- **Paid From**: the checking account, in the card's currency;
- **Statement Day**: the day of the month up to which purchases are on the
  bill. In a month without that day it is the last one;
- **Debited On**: the day of the month the bill leaves the account, in the
  next month if it isn't after the statement day; on a weekend or bank holiday
  the next banking day.

**Next Debit** then shows about how much is debited next, and when. If the
card's bill is paid in instalments, leave the days at **Not Set**: the monthly
payment is a recurring one then.

If a bill's direct debit came back, you still owe the money: the forecast counts
it with the next bill debited, unless you have paid it since or ordered a
transfer of the same amount to the card. If you enter the card's transactions by
hand, enter the return there, too.

If Kontofux finds no earlier bill on the account, it says so there: it would
count your past bills as everyday spending or a recurring payment and the
next one on top. Give the last ones the category **Credit Card Statement**. With
several cards, set the days of each of them: then Kontofux tells by the day and
the amount which card a bill is for where its text doesn't say.

## The Overview

The **Overview** tab tells how much there is, which way it is going, what
came in or went out and what is still due, for what is selected in the
sidebar. It doesn't repeat the Reports: averages, categories and the savings
rate stay there.

- When something needs a look (a budget exceeded, the balance expected below
  zero before your salary), a row at the top says so and leads to Reports.
- **Total Balance** (all accounts), the group's name or **Balance** (one
  account), and below it how it changed since the current period began, e.g.
  "+1.359,90 € since 28 Nov": green when it went up, red when it went down.
  The period is the one the Reports tab shows first (by default from your
  last salary). Where the selection holds securities accounts and other
  accounts, the balance is split into **Accounts** and **Securities**.
- **Since 28 November** lists the parts of that change: **Moved In** and
  **Moved Out** (money between the selection and your other accounts),
  **Income** and **Spending** (the same figures as on the Reports tab), and
  for securities accounts **Securities**, what the securities gained or lost
  (green or red), with the day of their prices ("Prices of 16 December").
  **Still Being Booked** names what is left: pending transactions (Income
  and Spending count them already, the balance doesn't), entries the bank
  dates after the period, transactions you entered by hand in an account that is
  synchronized, a purchase paid but not in the holdings yet, a transfer whose
  other side is booked in another period. Lines that are 0 are left out. A part Kontofux can't know
  is "—" with the reason below it, never an estimate (see
  [Groups with accounts and securities accounts](#groups-with-accounts-and-securities-accounts)).
  Transactions in another currency than most of the selection's are left
  out of the parts, and a note names them.
- **Latest Transactions**: the five newest, pending ones marked. Choosing
  one shows it opened in the Transactions tab; **All** opens the tab.
- **Coming Up**: the next payments due in this period and what is still due
  before your salary; **Forecast** leads to the forecast in Reports. Without
  a checking account, credit card or cash account in the selection (a
  savings account, a loan, a group of savings) there is no Coming Up; with
  securities, **Largest Positions** shows instead (**Holdings** opens the
  tab).
- **Financial Development**: the balance over a day, week, month, quarter
  or year, securities included. Pending transactions count once they are
  booked. An account is in it from the day on its balance is known; before
  that, the line is dashed and shows the other accounts, and a note below
  names the account and why (see [Past balances](#past-balances)). Where an
  account joins, the line is interrupted: the difference is no gain.

A group of only securities accounts shows its value and change, a row per
securities account with its value and gain, and the chart. One securities
account has cards of its own (see [Securities accounts](#securities-accounts)).
What needs the analysis of your transactions (the change, its parts, Coming
Up, the attention row) appears a moment after unlocking, in its place. In a
narrow window everything stands in one column.

### Past balances

Banks and files give Kontofux today's balance and the transactions. A balance
of the past is today's less what was booked since, so it is right only if all
transactions since then are there, each once. Kontofux checks that with the
balances your bank names in its statements and shows a past balance only where
it can know it, never an estimate. Before that, the note below **Financial
Development** gives the reason:

- **No earlier transactions** (or statements of a securities account's
  holdings): the history starts there. **Fetch Older Transactions…** or a file
  from your bank reaches further back.
- **Transactions may be there twice**: transactions from two sources (your
  bank and a file, say) overlap, or are marked as possible duplicates. Delete
  what is there twice, and mark one of two as reviewed if they really are two
  (this doesn't help where most transactions of a time are there twice).
  If much is there twice, start the account's transactions anew: delete them
  all (what you added to them goes with them: categories you chose, notes, attached
  documents), choose **Allow Deleted Transactions Again…** in the account's menu (else
  they stay away), and synchronize, which reads the last 90 days again. For
  what is older, use **Fetch Older Transactions…** as far as your bank goes, and
  import a file only for the time before that.
- **Transactions don't add up to your bank's balance**: some are missing, there
  twice or were changed.
- **Enter its balance and the balance date in Edit Account**: a file brought
  transactions but no balance.
- **A transaction is in another currency**: what it took from the account isn't
  known.
- **The next synchronization or import will tell**: whether an entry made by
  hand, or one your bank dates ahead, is in the balance already.

In the **Transactions** tab, the line with a day's date shows on its right the
balance at the end of that day, after all its transactions. It is the balance
of what is selected in the sidebar, whatever you search or filter. For a group
or All Accounts it is there on the days on which all their accounts are known,
if they share a currency; securities accounts don't count, as their value
between two statements isn't known. Pending transactions aren't in it, and a
day with nothing else has none. Where a day has no balance, the note below
**Financial Development** usually says why; accounts in several currencies have
none together.

Accounts you keep by hand, such as cash, have a balance you typed in. Among
several accounts they count with it also before their first entry (a loan, too), and the note
names them with the amount. Selected alone, such an account starts at its first
entry.

The change of the balance on the Overview is "—" with the same reason if the
balance from before the period isn't known.

Kontofux can't notice everything. If your bank names no balances in its
statements, or the transactions come from tables (CSV), nothing shows that one
is missing, was deleted by mistake or got another amount: the balances before
it are then off by its amount. An entry you make by hand for an earlier day in
an account that is synchronized shifts the past until the next
synchronization, which replaces the balance. If you correct the balance of an
account you keep by hand in **Edit Account**, all its past balances shift by the
difference. To keep them, add a transaction with the difference instead.

## Reports

The **Reports** tab shows where your money went, one period at a time, for
the account or group selected in the sidebar (all accounts by default). It
counts pending transactions. Everything it computes stays in your encrypted
database.
Until your accounts have transactions it says "No Reports Yet". Groups with
securities accounts, and selections without a checking account, credit card
or cash account, show some figures differently: see
[Groups with accounts and securities accounts](#groups-with-accounts-and-securities-accounts).

**Periods.** By default a period runs from one salary to the next: Kontofux
finds your salary among regular incomes and asks you to confirm it (or to
choose another payer, or none, under **Choose Salary…**). If the salary is
late, a note says when it was expected; the period stays open until it
arrives. A bonus or a 13th salary paid between two salaries, even one as
large as your salary, starts no period, and neither does a salary paid less
than 20 days after the last one until its usual day has passed (except in
December, when salaries often come early). Use the arrows (or Alt+Left and
Alt+Right) for earlier periods; the menu next to them switches to calendar months or periods starting on a fixed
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
exceeded, more spent than received while the balance went down too, or the
balance expected below zero before your next salary, "Short by 8 € until
your salary"). Payments that recur, such as rent paid in full at the start
of the period, don't count as spending too fast. An account you only fill
from another of yours (a household account, a credit card) isn't "over"
while it has money left, and a credit card alone never is. In the current
period, **Needs Attention** at the top lists the three most urgent;
selecting one moves to its budget, the forecast or the spending by category.

**Summary.** **Income** is what you earned: salary, interest, dividends,
money from other people. **Spending** is what you spent, in red. Money you
only move between your own accounts is neither, also for a single account:
a note says how much moved ("Moved: 500,00 € in, 1.200,00 € out") and
**Moved Money** lists it (see below). A refund is taken off the spending of
its category; what comes back beyond what was spent there in the period
(a tax refund, say) is income, under **Refunded Spending**. A salary your
employer took back and paid again counts once. **Left Over** is income less
spending plus the money moved: exactly how the balance changed ("Change of
the balance"), in red with its minus sign when it went down; where securities
accounts are selected it includes what was put into them ("with what was
invested"), while their price changes are in no figure (see
[Groups with accounts and securities accounts](#groups-with-accounts-and-securities-accounts)).
The savings rate is the share of your income you didn't spend: moving 500 €
from your checking account to savings doesn't lower it. In the current
salary period a sentence says when your last salary arrived, how much you
spent since then and what is left, and how that compares with what you
usually spent by this day.

**What is usual.** Income, spending and what is left over show what is usual
for them, e.g. "Usually 2.900,00 € (last 12 periods)". In the words of the
Reports tab: "Usually" is the middle of up to 12 complete periods, or of
those since a lasting change, so a one-off doesn't change it; payments that
come every two months or less often (a yearly insurance) count with their
share of a month. A one-time bonus, a tax refund or a holiday doesn't move
it; a pay rise or a new rent counts from its third period on ("Usually …
(3 periods since it changed)"). A period is complete when it is over, began
after the selection's first transaction, and none of its accounts has a gap
in its history then (for example the months between an old statement file
and the first synchronization). What is usual shows from three complete
periods on; until then the tab says how many there are. A complete period is
compared with it: "18 % more than usual" (more income green, more spending
red; within 5 %, "about as usual", without colour). The current period is
compared only by the same day ("… spent so far. Usually … by this day"),
never with whole periods.

**Transfers between your accounts.** Money you move between your own
accounts is neither income nor spending where both accounts are counted:
with **All Accounts** every such move cancels out. For one account (or a
group) a move to an account outside it is listed under **Moved Money**, as
**To Savings and Investments** (a savings, investment or securities account,
or one you keep savings on) or **To Your Other Accounts**, and money coming
back as **From …**, so you never seem to have earned or spent more than you
did. Categories that count as savings, and those that count as neither
income nor spending, are listed there too. Kontofux finds such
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
suggested there, and a hint on the Reports tab names how many there are and
their sum: until you answer, they count as income or spending. **Yes** marks them as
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

**Forecast** (shown with the current period). Whether the money on your
checking, credit card and cash accounts and your next salary cover what has
to be paid, until the current period ends and over the next one. It starts
from today's balance (pending transactions included, also money still to
come in that the bank shows with a later day of this period) and adds every
payment to come, each once:

- the transfers on a later date and standing orders your bank listed, and
  what you ordered with Kontofux since. A standing order your bank lists
  takes the place of the recurring payment found for it;
- recurring payments Kontofux is sure about, in and out;
- the bills of credit cards you have set the days for (see "A credit card's
  bill"): what is owed at the end of the statement day, until then with what
  you usually spend with the card. What you pay to the card before the debit
  lowers the bill, and a standing order to the card of at least half the bill
  takes its place. The card's own balance isn't counted as well; without the
  days it is, as money you owe today. A line names the day from which purchases
  are only debited after the forecast;
- your next salary, if it comes as usual;
- everyday spending as in the periods that make what is usual: the usual
  amount gives the expected balance, cheaper and more expensive periods the
  likely range.

The rows at the top name the **lowest balance** of each period, with its day,
and the balance expected at its end. That of the next period covers all its
payments, from the day of your next salary to the day before the one after:
the rent on the 1st as well as an insurance on the 15th. Below them stands
about how much you can spend per day until your next salary. The per-day
amount is never below zero, and money still to come in only counts from the
day it arrives. The chart shows the balance so far, the expected balance as a
dashed line in the shaded range, dots where payments are due, a ring at the
lowest balance of each period and a line where the next period starts.

If a balance drops below zero, a badge says so: red if it happens before the
current period ends, amber if only in the next one, as an estimate that far
ahead is less sure. With **All Accounts** or a group, each checking account
has a row of its own with its lowest balance until the current period ends
and, below it, in the next one, because a sum can hide that one of them runs
dry; choosing it shows that account's forecast.

**Still Due** and **Due in the Next Period** list the payments, where each is
known from, and the balance expected after it. A payment that is booked
already, also one your bank shows ahead of its date, isn't counted again. A
late one counts today and is waited for up to 15 days, longer if your bank
wasn't asked for the account since. "Outcome unknown" marks an order your
bank gave no clear answer to: the forecast counts the more careful case.
Entries your bank has booked with a date after the current period are listed
as "already in the balance".

If your salary is late, the forecast assumes it for the next banking day, says
so, and names the lowest balance without it. As nobody knows how long the money
has to last, there is no amount per day until it is there. With less than three
complete periods of history there is no estimate of everyday spending: the
forecast then counts the payments alone. The line at the bottom says what it is
based on and of when your bank's lists are.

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

**By category.** **Spending by Category** lists what you spent by
category, net of refunds; **Income by Category** lists your income by
category and, as **Refunded Spending**, refunds beyond what was spent in
their category; **Moved Money** lists what moved to and from savings, your
other accounts and categories that count as neither income nor spending
(such as a card bill paid from this account). Each category is compared with its average over the
same periods that make what is usual ("18 % above the average of 6
periods", never coloured: whether more for health or travel is bad isn't
Kontofux's to say). Categories have an average rather than a middle value,
as most of them have periods without any spending. Select a line to see its
transactions on the Transactions tab (**Show All** there shows every
transaction again). A category's menu also shows its trend over all periods
and sets a budget. The **Income and Spending** chart shows every period
since the selection's first transaction, once there are three complete
periods (as for what is usual); select a bar to view that period.
**Category Trend** shows one category over these periods with its average
and, if it has one, its budget. A chart wider
than the window moves sideways with horizontal scrolling (on a touchpad, or
Shift and the mouse wheel) or the scrollbar below it; scrolling up or down
over it scrolls the page.

**Fixed Costs and Subscriptions.** Payments that repeat (rent, insurance,
subscriptions, phone bills) are found in the last two years, yearly and
half-yearly ones in the last four: how often they
come, when the next one is due, the expected amount (whether it varies, and
after a recent price change the difference, "+1,00 € · was 9,99 €": red when
a fixed cost became dearer, green when it became cheaper) and about how much
they add up to per month. Savings plans, money moved regularly to savings or
into a securities account, are no fixed costs: they are listed under
**Regular Savings**. A payment more than 15 days late is listed as "expected
…, not booked" and no longer counts in the forecast. Regular income,
payments that may have ended (the next one is late) and ended ones are grouped below. A payment's menu shows its transactions,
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
win. The amount you confirm counts until the next payment comes; from then on
the latest amount is expected. A single payment of quite another amount, such
as a bonus with your salary, changes nothing until it comes a second time. By
direct debit a higher amount counts at once if the mandate has no other payments,
it comes on time and is at most double the old one, as a mandate stands for one
contract; that goes for the payments Kontofux found by itself, too. A much lower
one counts once it came twice.
**Remove Mark** in its menu in the fixed costs
takes the mark back (with undo).

**When the amount or the payee changes.** An insurance becomes much dearer, or
is debited by another company, with another IBAN or mandate: then Kontofux may
not see that it is the same recurring payment. If exactly one other payment
came on the day a recurring one is missing (monthly or less often), with the
same name, IBAN or creditor and between half and double the amount, Kontofux
asks below the recurring payment, and in the details of the payment: **Does
this payment belong to it?** **Yes** lets it go on with that payment and its
amount, **No** isn't asked again for this payment; both can be undone. For money
you receive, Kontofux doesn't ask if it is more than usual: that may be a single
payment. In every other case, or to change the rhythm or the amount, choose **Mark as Recurring…**
for the new payment and pick the existing one under **Belongs To** (the
likeliest is at the top, ended ones are listed, too). It goes on with the new
payment: one entry with its whole history, its rhythm, the new amount and the
next date, all of which you can change before saving. The old amount isn't
expected any more; you don't have to end the old entry first. This also works
if the old payee was paid once more after the first payment to the new one. If it
is paid again later, that payment counts as a recurring payment of its own.
Choosing an older payment only adds it to the history. **Remove Mark**
separates them again: if you had marked the new payment before, mark it again,
and if the old one had ended, choose **Has Ended** again.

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

With a securities account selected, the main view shows **Overview**,
**Holdings** and **Statements**:

- **Overview** shows the account's value with the day of its prices (with a
  warning once they are more than five days old), its unrealised gain (what
  the securities held gained since they were bought) and what was realised
  this year, its largest positions, how the value is spread over the types
  of security (shares, ETFs, funds, bonds and others), and the value over
  time, from the holdings recorded for it.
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
how much, and a warning sign marks the position in the list.

You don't have to enter anything for an account your bank keeps up to date.
Its value is right, and so is the unrealised gain if your bank reports an
average purchase price. What a sale earned is only known if all purchases
before it are: most banks send the purchases of the last months only, so for
a position you have had for longer, **Realised** shows "—" until you add the
older ones (see "Purchases, sales and prices"). Enter them with the day they
were made: the oldest are sold first, so older ones entered as of today
don't tell what an earlier sale cost. A split your bank sends as a delivery
makes the gain of later sales unknown too: switch off **Count This Entry**
for it and add the split. The same goes for **Realised** of this year while
your bank's data doesn't show whether there were sales; a line below the
figures says how many positions are missing in it. In the year you set the
account up, sales from before may be missing, which a line says as well. The
detail of such a position says that purchases are missing, without a warning
sign: nothing is wrong. The sign stays for real differences, for example
when your own entries don't add up to what the bank reports, or a sale is
missing.

Gains are shown before taxes: Kontofux doesn't compute taxes, and its
figures are no tax statement. Gains are shown in green and losses in red,
each with its sign.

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
  only one, and those whose text speaks of a securities trade
  ("Wertpapierkauf", "WP-Kauf"), however old (the newest 100). **Yes**
  links it (or records it as a new entry), **No** means it won't be
  suggested for that account again.
- A payment that isn't linked still counts as a purchase or sale in the
  Reports and on the Overview, money moved to or from savings instead of
  spending or income, when its text proves it: it names the securities
  account's number, or an ISIN or a WKN (named as such) together with a
  word for a purchase or a sale. A bank's name, "Kauf", "Order" or a trade
  word alone are not enough, and a text about a fee, interest or a tax
  isn't a trade. A payment without such proof stays spending or income
  (and is suggested) until you link it, so no money disappears from the
  figures by mistake.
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

### Groups with accounts and securities accounts

A group can hold securities accounts together with other accounts, for
example the savings account and the securities account of your retirement
provision. Such a group, and **All Accounts** with a securities account,
have the tabs **Overview**, **Transactions**, **Holdings**, **Reports** and
**Statements**; a group of only securities accounts has **Overview**,
**Holdings** and **Statements**.

**Holdings** of a selection with one securities account is exactly that
account's page. With several, the top shows their sums ("—" if the value of
one isn't known or their currencies differ), and each securities account has
a heading with its value, its gain, the day of old prices and its own **+**
menu (**Add Purchase…** and the rest act on that account), with its
positions below. The same security in two securities accounts is two rows,
each opening its own detail. Sorting works within each securities account; a
chosen type of security leaves out the accounts without one, and their
headings then sum what is shown. The closed positions of all of them are
under one heading and the movements are one list, each row naming its
securities account.

**What changed.** On the Overview, the change of such a group since the
period began is split into what was paid in (**Moved In**), income such as
interest and dividends, spending such as fees, and what the securities
gained or lost (**Securities**). A purchase paid from an account in the
group is money moving inside it, so it is in none of these; a purchase paid
from an account outside the group is moved in, and a sale's proceeds paid
out of it are moved out. For example: 500,00 € come in from your checking
account, the savings account earns 7,60 € interest and buys fund units for
500,00 €, and the securities, worth 21.027,70 € before the period and
22.140,00 € now, gained 612,30 €. The Overview shows Moved In 500,00 €,
Income 7,60 € and Securities +612,30 €, together +1.119,90 €.

The securities' part comes from the holdings your bank reported (or you
recorded) on the day before the period began, or up to 14 days earlier
(more than three days earlier, the line names that day: "Securities since
24 November"), and the newest ones since, less what was bought and plus what was sold in between.
Fees and taxes of a purchase or sale lower it; dividends aren't part of it,
they are income on the account they were paid to. There is no percentage for
the period: with money moving in between, no simple one would be honest.

A figure Kontofux can't know is "—" with the reason below it, and then
nothing else is named as left over. The reasons, and what helps:

- "no value from before this period", "no new prices since …" or "no prices
  yet": synchronize the securities account, or record its prices with
  **Update Prices…**;
- "a statement of holdings arrived incomplete": synchronize again;
- "the purchases and sales don't explain how the holdings changed" (your
  bank sends only holdings, or a spin-off): add the missing entries;
- "securities were transferred in or out": their value on that day isn't
  known, so the gain of this period isn't either;
- "a purchase or sale has no amount and no linked payment": add the amount
  paid in the entry;
- "a purchase or sale isn't linked to its payment": in a group with other
  accounts, Kontofux can't tell whether it was paid from inside the group or
  from outside. Link its payment (**Payment** → **Change…** in the entry),
  and the figure appears. With **All Accounts** every payment is inside;
  what such a purchase may explain there is shown as **Trades Not Linked**
  (entries dated after the period stay under **Still Being Booked**);
- "a payment of securities isn't linked to its purchase or sale": a payment
  taken for a purchase or sale by its text; link it to its entry;
- "the amounts are in several currencies".

**Reports** of a group with securities accounts count purchases and sales
paid inside the group as nothing, and those paid from outside as money
moved. Dividends and interest stay income, and Left Over includes what was
invested. The **Securities** block shows, for the period shown, the value
at the start, what was bought and sold, the gain or loss and the value at
the end, each value with its day ("Value on 27 November"), with "—" and its
reason as on the Overview. Earlier periods work as far back as the recorded
holdings allow (see "Update Prices…" above for what Kontofux keeps).

A group without a checking account, credit card or cash account, such as
savings and securities, has no savings rate, budgets, **Needs Attention**,
spending pace or salary hints in its Reports: 7,60 € of interest and no
spending would read as a savings rate of 100 %. Its **Moved Money** comes
right after the summary, and **Moved In per Period** replaces the Income and
Spending chart, with a dashed line for what usually comes in. A savings plan
paid into a securities account is listed under **Regular Savings**, also
when it is paid from inside the group.

## Locking

Main menu → **Lock** (Ctrl+L) closes the database and asks for the password
again. Kontofux also locks by itself when the screen locks, before the
computer suspends, and after it hasn't been used for a while (15 minutes
unless changed under Preferences → General). It never locks in the middle
of talking to your bank, such as sending a payment, but once that has
finished. If your latest changes could not be saved, it tries once more
before locking; if that fails too, it stays unlocked and tells you so.

## Adding a bank

Kontofux connects to German banks via FinTS with PIN/TAN. Choose **New Bank
Connection…** in the **+** menu above the account list (or **Connect Your
Bank…** while there are no accounts yet) and enter your bank code
(Bankleitzahl) or IBAN. Kontofux looks your bank up in the list of FinTS banks of the German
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

**Through a plugin.** Once you allowed plugins and turned one on (see
[Plugins](#plugins)), **New Bank Connection…** first asks how Kontofux
reaches your accounts: **Online Banking (FinTS)** or one of your plugins. A
plugin's connection asks only for what the plugin needs, such as your user
name for a website, or the access credentials an account service gave you
(paste them, or **Read From File…**), and then lists the accounts like a
bank does. Plugin connections only read balances and transactions:
transfers, standing orders, statements and securities need FinTS.

## Which banks work

Kontofux reaches an account in one of three ways:

- **FinTS**: Kontofux talks to your bank directly. It works with the banks in
  the FinTS list of the German banking industry that name a PIN/TAN server
  there (Kontofux looks it up when you add a bank). What each bank offers over
  FinTS differs: most offer checking and savings accounts, many their credit
  cards and securities accounts.
- **open-banking.io** (an optional plugin, not part of Kontofux): reaches
  banks through PSD2, the EU's account-access rules, through the service
  open-banking.io. Kontofux offers only the plugin, not the service: you
  need your own open-banking.io account (a paid service, from €3 a month;
  its terms and fees are between you and open-banking.io), and your bank's
  approval usually has to be renewed every 180 days on open-banking.io's
  website (Kontofux reminds you from 14 days before). The plugin isn't
  released yet: it will be published after Kontofux 0.0.8, signed by the
  Kontofux project, in the
  [Kontofux plugins](https://github.com/kontofux/kontofux-plugins/releases)
  repository; then install it as [Plugins](#plugins) describes. By law PSD2
  covers only payment accounts (checking accounts and most credit cards),
  not savings accounts, securities accounts, loans or building-society
  accounts.
- **Import from file**: any account whose online banking exports CAMT, MT940,
  CSV, QIF or OFX files. For the CSV files of the banks marked below
  Kontofux knows the format; for others you map the columns once and save
  them as a profile ([Importing transactions from files](#importing-transactions-from-files)).

The list shows common banks as of December 2026. Banks change what they
offer; if something here is out of date, please
[open an issue](https://github.com/kontofux/kontofux/issues).

| Bank or card | FinTS | open-banking.io | Notes |
|---|---|---|---|
| Sparkassen | yes | yes | Credit cards: not over open-banking.io; over FinTS depending on the Sparkasse. CSV format known. |
| Volksbanken and Raiffeisenbanken | yes | yes | |
| Deutsche Bank | yes | yes | Also the Miles & More credit card (FinTS, bank code 50070439). CSV format known. |
| Postbank | yes | yes | Credit cards over FinTS. |
| Commerzbank | yes | yes | Credit cards over FinTS. |
| comdirect | yes | yes | |
| HypoVereinsbank | yes | yes | FinTS must be switched on in online banking first. |
| DKB | yes | yes | Including credit cards. CSV format known. |
| ING | yes | yes | FinTS reads accounts and the securities account, but sends no transfers. CSV format known. |
| Consorsbank | yes | yes | CSV format known. |
| Targobank | yes | yes | |
| norisbank | yes | yes | |
| 1822direkt | yes | – | FinTS reads accounts only (no transfers). |
| Sparda-Banken, PSD Banken, BBBank, GLS Bank | yes | yes | Sparda-Bank Baden-Württemberg may no longer offer FinTS. |
| Santander, Openbank | no | yes | |
| N26 | no | yes | CSV format known. |
| Revolut, Wise | no | yes | CSV format known. |
| bunq, Vivid, Tomorrow, C24 | no | yes | |
| Klarna | no | yes | |
| PayPal | no | yes | CSV format known. |
| Trade Republic | no | not yet | Not yet offered by open-banking.io (cash account only, with little detail); the securities account not at all. |
| Scalable Capital | no | no | |
| American Express (Germany) | no | no | Amex offers PSD2 access only for French cards. Import its CSV export: Kontofux doesn't know its format yet, so map the columns once and save them as a profile. |
| Hanseatic Bank (GenialCard), Advanzia (Gebührfrei Mastercard), TF Bank, easybank (formerly Barclays), Amazon Visa | no | no | Import their file exports. |

"–" means: not confirmed. Accounts that neither FinTS nor open-banking.io
reach can still be kept up to date by importing their statements; for some
of them a plugin may come later. An account that both reach is kept up to
date by one of them at a time ([One source per account](#one-source-per-account)).

## Plugins

Plugins let Kontofux read accounts it has no built-in support for: a
website, such as a card issuer's online account, or an account service
(open banking) you have your own access to. They are optional and off until
you allow them; Kontofux works without any.

**Allowing and installing.** Preferences → **Plugins** → **Allow Plugins**.
Off, no plugin runs and nothing is sent to any; plugin connections keep
their accounts and transactions but aren't updated. **Install from File…**
installs a plugin file (`.kfxplugin`) you downloaded: Kontofux checks it,
copies it into its own plugin folder (`plugins/` in
[your data folder](#where-your-data-is); a file of the same name there is
never replaced) and lists it under **Installed Plugins**. In the Flatpak,
plugins may later also come as Flatpak extensions, which update with the
app; none is published yet.
Kontofux never downloads plugins or looks for updates itself.

**Who signed it.** Every plugin file is signed by its developer. Plugins
signed by the Kontofux project are trusted (its key's fingerprint:
`72ec 3bb7 2b80 e81d 4db4 ed4e 4693 ce38 6eb3 624e 2e47 0d1f 0cc2 c988 4016 39d0`). A plugin by another developer is
installed, but used only once you add that developer under **Trusted
Developers…**: compare the fingerprint Kontofux shows with the one the
developer published (on their website, not in the file or a message), then
enter the fingerprint or the developer's minisign public key. The "key id"
next to it proves nothing. Removing a developer there stops their plugins;
their approvals and connections stay until you trust the key again. A
plugin of the same name by another developer is never taken as an update of
the one you approved: forget that one first.

**Approving.** Before a plugin runs for the first time, **Review…** shows
what it may do: the hosts it sends its connections' data to, the sign-in
pages it shows, the kinds of accounts it reads and what it keeps (nothing
secret, your password, or access credentials); **Approve** allows exactly
that. A later version by the same developer that asks for nothing more is
approved by itself; one that asks for more, an older version, or the same
version with other content asks again and shows what changed. Each plugin
has its own switch (**Turned On**). **Forget Plugin…** removes its approval
and what its connections keep for it (sign-in data and remembered
secrets); the connections, their accounts and transactions stay, and can be
set up again. **Remove** deletes a plugin file you installed.

A plugin runs in a separate, locked-down process for each operation (see
the [threat model](threat-model.md)): it reaches only the hosts it was
approved for and gets only its own connection's data. Its problems are
worded by Kontofux, e.g. "The website has changed and the plugin can't read
it any more": update the plugin, or import a file from the website
meanwhile.

**Signing in to a website.** A website plugin signs in through Kontofux's
sign-in window, every time, like a browser you sign in with: the window
shows the site's own login page and its address, with your user name filled
in; you press the site's button and answer any second step or CAPTCHA. The
window shows only the hosts the plugin declared and stops anything else
("Kontofux stopped a page outside this sign-in."), keeps nothing on disk,
and closes once you are signed in, handing the plugin only the session
cookies of its hosts: the plugin never gets your password. **Cancel**
cancels the operation. The window needs Linux 6.7 or later; where it can't
start locked down, it doesn't start. The sign-in window is open to screen
readers (natively while GNOME's screen reader is on, with xdg-dbus-proxy
installed), but whether they can also read the website's page in it hasn't
been checked yet, neither natively nor in the Flatpak. The window can only
publish its own contents to them, never read or operate your other
programs.

With **Remember Password** (in the setup or the connection's details)
Kontofux asks for the password once in its own dialog, the window fills it
in, and it is stored in the encrypted database once the sign-in worked;
from then on it is filled in for you. It is stored only if the site didn't
show its login form again and you didn't change the filled-in password.
One case remains: a site that shows its error without loading the form
again and then accepts a password you typed into a field of its own can
still get a mistyped password stored. It is deleted as soon as the plugin
reports it wrong, and Kontofux asks again. If a site changed so that
Kontofux can't fill in its form, you can still sign in by hand, and
Kontofux tells you afterwards that the plugin needs an update.

**Account services and their consent.** An account service's plugin, such
as open-banking.io's, uses the access you set up at that service, with your
own account there: Kontofux offers only the plugin, not the service. The
access credentials (the service's file, pasted or read with **Read From
File…**) are kept in the encrypted database and given only to that plugin;
**Forget Credentials…** in **Bank Connections** deletes them (set the
connection up again to enter new ones). Your bank's consent at the service
ends after a while (with PSD2 usually 180 days): from 14 days before,
**Bank Connections** shows "Access ends on …" and the synchronization says
so; **Renew Access** opens the service's page where you renew it. After the
end, that bank's accounts aren't updated until you renew it. The service
asks your bank with every synchronization, and banks allow only a few such
requests a day (about four): synchronizing more often ends in "The provider
is receiving too many requests right now", and Kontofux never tries again by
itself. Turning a plugin off or forgetting it doesn't end your consent or
your subscription at the service: revoke them there.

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
to yours. If Kontofux got none of the transactions that sum is for, the row
says so.

To fetch balances and transactions, press the **Synchronize** button in the
header bar (Ctrl+R): all linked accounts are updated, the first time with the
last 90 days. Electronic statements of accounts set to fetch them
automatically come along (see [Electronic statements](#electronic-statements)). Single accounts can be synchronized from their context menu,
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
booked transactions it got and says so. Transactions, booked or pending, in
another currency than the account's are left out and the summary says how
many; they are not added later either. Messages your bank sends you are
shown after the operation. A transaction from your bank or a statement file that you delete stays
deleted: the next synchronization or import of the same period doesn't bring
it back. Deleting or editing such a transaction doesn't change the account
balance, which is the one your bank reported. Kontofux remembers up to 1000
deleted transactions per account (the oldest are forgotten beyond that); the
account's menu → **Allow Deleted Transactions Again…** forgets them, so that
the next synchronization or import may bring them back. That synchronization
reads the last 90 days again; for older ones use **Fetch Older Transactions…**.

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

### Pending transactions are missing

Banks decide whether they send pending transactions over FinTS, and some
show them only in their own app: Kontofux can't show what it doesn't get. Some
send them together with the booked ones, some only in a list of their own.
Kontofux asks for that list with every synchronization if your bank offers it
for the account, but never if your bank wants a TAN for it: then pending
transactions may be missing, and the summary says so the first time.

If the list can't be fetched one day, the pending transactions you have from
it stay until the next one comes or they are booked. If none comes, they
disappear 30 days after their date, unless you added a category, a comment or
a document to them. Some banks list only the transactions of the day: then one
from yesterday can disappear until it is booked. If your bank refuses the list,
or the connection is lost while Kontofux asks for it, Kontofux asks again on
the next day. If your bank ends the connection because of it more than once,
or refuses the login after it, Kontofux waits a week, so that this doesn't cost
you a second TAN with every synchronization.

If your bank's app shows some and Kontofux doesn't, you can look at what the
bank sent. Quit Kontofux, start it from a terminal with

```sh
flatpak run --env=G_MESSAGES_DEBUG=kontofux_banking_fints::read io.github.kontofux.Kontofux
```

or, if it is installed without Flatpak, with

```sh
G_MESSAGES_DEBUG=kontofux_banking_fints::read kontofux
```

and synchronize while your bank's app shows a pending transaction. For each
account two lines appear that start with “account 1 of the synchronization”.
They say how many booked and pending transactions the bank sent, in which
format, what became of the bank's own list (HKVMK), and whether your bank
offers it and a few other services for the account. They hold no names,
amounts or account numbers, so you can include them when you report the
problem.

## One source per account

An account is kept up to date by one connection at a time. When a
connection you set up (or whose accounts you fetch again) lists an account
another connection already keeps up to date, such as your checking account
through FinTS and through open-banking.io (the same IBAN), Kontofux asks
instead of adding it twice: **Keep** the connection that has it (the
default), **Switch** it to the new one, or **Keep as a Separate Account**
(its bookings then appear twice in totals and reports). A card without an
IBAN that may be one you have offers **This Is Another Card** as well.

**Switch** asks first and lists what the account loses, e.g. from FinTS to
a plugin: transfers and instant transfers, standing orders and scheduled
transfers, fetching its electronic statements, and its bank's other
services such as payee verification. A backup is made first, **Undo** in
the message takes the switch back, and you can switch back later the same
way. Bookings up to the switch stay as the earlier connection fetched them;
the new one adds those from then on. Around the switch both may report the
same booking: Kontofux leaves out what it recognises and marks the rest as
**Possible duplicate** (see [Importing transactions from files](#importing-transactions-from-files)),
and the synchronization's summary says how many. What both booked in the
last three days before the first synchronization may be there twice and
marked, as another payment of the same amount can still follow: delete one of
the two then. If the earlier connection
never fetched the account's transactions, you choose the first day the new
one adds bookings for. Older history can't be fetched through the new
connection later, so the earlier connection's days never come in twice. A
securities account keeps its connection, and an account with a payment
whose outcome is still open can switch only once you checked it.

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

The **Statements** tab lists the stored statements of what is selected in the
sidebar: one account, a group or all accounts, newest first, with a heading
per year; where several accounts are shown, each row names its account. New
statements are marked until you open them. An account that has some shows a
document button in the sidebar, which, like **Statements** in the account's
menu, selects the account and opens the tab. Choosing a statement opens it
in your PDF viewer (from a temporary decrypted copy that is removed two
minutes later, or when Kontofux quits); **Save As…** stores a decrypted copy
where you choose. The bin deletes the statement after asking, since your bank
may not send it a second time; **Undo** in the message that follows brings it
back, later only the backup made before does (one for all statements you delete
within an hour). If your bank still offers it,
**Fetch New** brings it again. A statement your bank sends with information on the
closing of the account (with the time you have to object to it) or on its
terms has a button that shows it.

**Fetch New** downloads the PDF statements your bank offers for the accounts
shown, leaving out accounts for which your bank said it has none. They are
stored encrypted next to the database, and only once they are stored are
they acknowledged to a bank that requires that; a statement Kontofux can't
keep stays waiting in your online banking. When new ones arrived, **Show** on
the message opens the tab.

**Automatic fetching.** **Automatic Fetching…** on the tab lists the linked
accounts shown, each with a switch; it is off until you switch it on. Choose
**How Often**: **Daily**, **Every Few Days** (2 to 30), **Weekly** on a
weekday, or **Monthly** on a day of the month (in a shorter month, its last
day). It starts as weekly on today's weekday, since banks don't always issue
statements on the same day. New statements are then fetched together with
your transactions when you synchronize, with the same connection and the
same PIN: at the first synchronization on or after the day they are due, and
then not again until the next time is due. If you didn't use Kontofux for a
while, the next synchronization fetches once, not once for every day missed.
Synchronizing one account fetches only its statements, and getting older
transactions fetches none. **Fetch New** always works, and it counts: a daily
fetch doesn't run again on the same day. The line under the buttons and
**Automatic Fetching…** say when the next fetch is, e.g. "Every Monday, next
from 21 December 2026". The synchronization's message counts the new
statements ("…, 1 new statement") and offers **Show**.

**When your bank asks for a TAN.** A synchronization fetches the
transactions of all accounts of a bank first, then the statements that are
due, with one login and one PIN. The synchronization window says what it is
doing, e.g. "Fetching transactions for Giro" or "Fetching statements for
Giro". If your bank asks for a TAN (or an approval in your banking app) for
statements, Kontofux asks for it in that window like for any other TAN,
naming the account it is for, and offers **Skip**. Your transactions are
fetched either way. **Skip** synchronizes without those statements: they are
asked for again on the next day you synchronize, and skipping doesn't count
as a failure; a TAN you don't answer in time counts as skipped. **Cancel**
stops the synchronization, as everywhere. If a bank is contacted only for
statements, the window says so while it logs in ("Fetching statements from
Sparkasse"), and skipping that TAN skips the statements of all its accounts.
Where your bank asks for a TAN each time, **Automatic Fetching…** says so
("Your bank asks for a TAN each time."); you can still switch it on.

**When fetching fails.** A failure is a sentence in the synchronization's
summary, and the next synchronization tries again on the next day. After
failures on three days in a row automatic fetching pauses, with the reason
on the tab and in **Automatic Fetching…**; a **Fetch New** that succeeds
resumes it. A bank that a synchronization contacts only for statements asks
for your PIN as usual (unless it is remembered): if you cancel that, the bank
is skipped for the day, without counting as a failure, and asked again on
the next day.

### Exporting and importing statements

Banks often offer a statement only once or for a limited time. You can keep
yours as PDF files and add files to an account:

- **Export All…** on the **Statements** tab saves all statements shown (of the
  account, the group or all accounts selected in the sidebar) in a folder you
  choose. **The files are not encrypted**: anyone who can open the folder can
  read them. A file that is there already is never replaced: a statement the
  folder has already is counted as "already there", and another file with the
  same name makes Kontofux use a name with a number at its end. If something
  can't be exported, the message names it and why. If a file may have stayed in
  the folder incomplete, for example because you unplugged the disk, the message
  names it, too: delete it, or an import would take it for a statement. The
  same goes for the last file if the computer went off during an export. The
  names of the files, for example
  `statement-2026-005_from-2026-05-01_to-2026-05-31.pdf`, hold the number,
  year and period; among several accounts, the account's name comes first.
- **Import…** on the tab, with one account selected, adds PDF files to that
  account, several at once (up to 4,096 files of at most 16 MB each, 1 GB
  together). A list shows them before anything is imported. Kontofux doesn't
  look into the PDF files: it recognises number, year and period only by the
  name of a file it exported itself, so don't rename those. For any other
  file you can set the date with the calendar button of its row, or leave it
  empty: the statement is then listed by its file's name. A file the account
  has already is left out, however it is named, and the list says so.
  **Undo** in the message afterwards removes all of them again, and a backup
  is made before.

A statement you imported isn't added a second time when your bank sends
exactly the same document later. If the bank makes a new document of it (some
print the day of the download on it), both are listed, and you can delete one.

**To remove an account and add it again** without losing its statements:

1. Select the account in the sidebar, open the **Statements** tab and choose
   **Export All…**. Or choose **Delete…** in the account's menu: the
   question says how many statements it has, and **Export Statements…** saves
   them. The question then comes back with the result; the account is deleted
   only when you choose **Delete** there.
2. Check that the folder has as many files as the message says.
3. Delete the account. This deletes its transactions, too: they come again only
   as far back as your bank sends them, or from files you import.
4. Add the account again, by hand or from your bank connection.
5. Select the new account, open its **Statements** tab, choose **Import…**, and
   select all files in the folder (Ctrl+A).
6. Look through the list and choose **Import**. The statements have their
   numbers, periods and dates again, as far as your bank named them. What it
   sent with a statement as text (the information on the closing of the account
   or on its terms) isn't in the files, nor is the day a statement arrived: one
   your bank sent with nothing but a file name has no date, and is listed by
   that name under the year of the import. You can set its date in the list.
7. The files stay in the folder, unencrypted. Delete them once you don't need
   them any more.

## Importing transactions from files

Main menu → **Import Transactions from File…** (Ctrl+I) reads statement
files, CAMT (XML: camt.052 account reports, camt.053 statements and
camt.054 notifications, such as the itemisation of a direct debit
collection), MT940, MT942, OFX and QIF, also several packed in a ZIP
archive, and table files (CSV and other text tables). Kontofux recognises
the format (asking only when it can't) and the account (asking when that
isn't clear), shows what is new, and skips entries it already has — also
those that came in through a bank sync. Several statements of the same
account in one file (e.g. one per day) take one choice. Spreadsheets
(XLSX, ODS) and PDF files can't be read: export CSV instead.

**Import Into** decides for each account in the file where its entries go:
**Do Not Import**, **Create New Account**, or one of your accounts
(securities accounts aren't offered). When the file names an account, by its
IBAN or by bank code and account number, that isn't in Kontofux yet, **Create
New Account** is already chosen, and **Import** creates the account and
imports into it in one step. Its **Name** (your bank's name, looked up by the
bank code, else the account holder or the IBAN), **Type** and **Group** (the
group of an account you have at the same bank, else a new one named after
the bank, or **New Group…**) can be changed; **Taken from the File** shows
what the account gets from the file: IBAN, BIC, bank code and account
number, holder and currency. A file without a balance (MT942, some CAMT
files, tables) offers **Current Balance (Optional)**: without it the new
account starts at 0, its balance is off by the difference, and no past balances
are shown until you enter it, also later in **Edit Account** (together with the
**Balance Date**). A file that names no
currency (QIF, most tables) is read in the account's currency; a new
account asks for it (**Currency**). Entries in another currency than the
account's are left out and counted. Nothing is created before you press
**Import**, and **Undo** in its message removes the new accounts and groups
together with the entries. A QIF file whose dates could be day-first or
month-first asks which (**Order of Day and Month**).

### Table files (CSV)

For a table Kontofux shows **Columns**: what it found, to check before
anything is imported. A banner says whether it **recognised** the file's
format (the settings of a built-in or your own profile are applied), found
a **similar** one (check the columns), or doesn't know it.

- **File**: the **Encoding** and **Delimiter** (changing them reads the file
  again), the **Header Row** (0 if there is none) and the **First Booking
  Row**. **Read as a Statement File…** reads it as another format.
- **Values**: the **Date Format**, how amounts are written (decimal comma
  or point) and **Money Out and In**: minus means money out (or, as on
  most credit card statements, money in), separate columns for out and in,
  a column that says out or in, or S and H after the amount. Where the file
  doesn't tell, Kontofux asks (**Choose…**).
- **Status Texts** and **Direction Texts**: what each text of the status
  column means (booked, pending, or not a booking: left out) and which way
  each text of a direction column says the money went.
- **Columns**: what each column holds (booking date, amount, payer or
  payee, IBAN, purpose, …; **Not Imported** for the rest), with a value of
  the file and how sure Kontofux is (**Certain**, **Likely**,
  **Uncertain**).

The preview below shows the first rows as they will be imported, every row
that can't be read with its row, column and value, and the rows left out at
the end (totals, closing lines). **Save as Profile** with a name keeps these
settings: the next file of this format is then read without these steps
(**Update the Profile** if you changed one). Kontofux knows the CSV files of
several banks and services (marked in [Which banks work](#which-banks-work));
their profiles are listed in
[docs/import-profiles.md](import-profiles.md), with the format of profile
files.

**Import Profiles** on the dialog's first page lists your profiles: the
account each was last used for, **Export…** (shows exactly what the file
will contain first: how the format is read — column names, formats, status
words — and never values from a file; a profile whose names look like data
from a bank file isn't exported), **Delete** (with **Undo**) and **Add a
Profile File…** to use one someone shared.

### Possible duplicates

An entry of a file that looks like a booking the account already has from
another source (a bank synchronization, another file format, or entered by
hand) — the same amount, booked within a few days — but isn't certainly
the same, is a **possible duplicate**. **Possible
Duplicates** in the import lists them for each account, each beside the
booking it looks like, with a switch: off, the entry is left out as the
same booking; on, it is imported. Those Kontofux is sure about start off.
An entry imported without your choice is marked **Possible duplicate**: the
mark is shown in the transaction list and its details, and goes once you
mark the transaction reviewed or edit it. If it is the same booking, delete
one of the two. The same happens the other way round, when you import a file
first and synchronize the account with your bank later. A transaction from
your bank is left out if there is just one of its amount in the file within
three days, and either both are of the same day and don't name different
people or shops, or they are a few days apart and name the same. Equal amounts
to the same shop every day or two, as at a bakery, are counted: as many as the
file has are left out, and if your bank has more, the others are added and
marked. So are all others that look like one of the file: those of the first
and last three days your bank sends, for example, equal amounts every day
or two if the file names no shop, and equal amounts within a few days that came
from two files: one of them may be there twice already. If you removed a bank connection and set the
account up again, transactions that look like one from the earlier connection
are added and marked, too, and so are those that look like one you moved into
the account from another.

One source may report a collective transfer as one booking, another each of its
payments. Kontofux adds both and marks what came second: the total, or each of
the payments. The details of a marked one name the other version. Keep one of
the two: delete the total, or all of the payments, and mark what you keep
reviewed. If some of the payments are gone already, keep the total and delete
the rest.

If the details say that your bank has reported both, keep both: the one that
looks the same is another booking.

The synchronization's summary says how many were left out and names up
to three, first those where one of the two names no person or shop (worth a
look: only the amount and the day are the same). The details of a transaction
show under **Also Reported by Your Bank** which one was left out for it.

Kontofux can be wrong there, if the file has a payment your bank doesn't know
and your bank one the file lacks. To get back what was left out: delete the
transaction from the file, choose **Allow Deleted Transactions Again…** in the
account's menu (others you deleted may come back too), and fetch the time with
**Fetch Older Transactions…**. Import the file again then if its transaction
should stay as well: Kontofux asks about it. After switching an account to
another connection, this only works for days since the switch: enter the
transaction yourself otherwise.

An entry you left out of an import is asked about again if you import the
file once more.

### Import History

Main menu → **Import History** lists the files you imported, newest first,
with their format, account and what each import did ("12 new · 3 already
there · …", and how many of its entries are still there). **Remove Import**
removes the entries an import added, after a question that says how many go
and what stays: entries you changed (edited, categorised, commented,
reviewed, given an attachment, moved), entries your bank has reported since
(they stand for your bank's), entries a later import holds too (they stay
with that import), and entries that may be a transaction from your bank you
deleted (the same amount within two weeks, or the payments of a collective
transfer whose total you deleted): your bank's copy won't come
back, so this may be the only one. If it is another one, delete it yourself.
If it was the payments from your bank that you deleted, the total stays where
your bank gave the whole transfer a reference and the payments none of their
own; otherwise check after the removal that the transfer is still there.
After **Allow Deleted Transactions Again…** Kontofux no longer knows which you
deleted: fetch that time with **Fetch Older Transactions…** first, then remove
the import, or the only copy may go. Details the import added to other
entries and an account balance it took over stay; pending entries its
bookings replaced don't come back. A backup is made first, and **Undo**
takes the removal back. A removed file can be imported again.

## Transfers and standing orders

Main menu → **New Transfer…**, or an account's context menu → **New
Transfer…** / **Standing Orders** / **Scheduled Transfers**. Where your bank
offers them, a transfer can be an instant transfer or be executed on a
chosen date (**Execute On**, typed or picked in the calendar); standing orders can be created, changed (also from a later
execution on), suspended for a number of executions or until a date, and
deleted; transfers scheduled for a later date can be changed or deleted.

If the recipient is another of your accounts with the same bank login and your
bank offers it, **New Transfer…** switches on **Internal Transfer**: the money
moves as soon as possible, usually without a check of the recipient's name and,
at many banks, without a TAN. It has no date and isn't an instant transfer;
switch it off for a normal transfer. Kontofux doesn't switch it on if you
chose a date or an instant transfer already. Your bank decides which accounts
it takes internal transfers to, and says so only when one is sent: if yours
isn't among them, or it refuses the transfer, nothing is sent, and **Correct and
Try Again** brings back the form for a normal transfer, which you review and
send as usual.

If a standing order wouldn't run on the day you enter, a first execution is
changed to the next execution day, and a last one to the execution day before
it (to a later one only if there is none before). Kontofux says so below the date, and
**Continue** asks you to look at it once before it goes on. If you change the
schedule afterwards, the day you entered counts again.

**Standing Orders** and **Scheduled Transfers** open at once with the list
your bank last sent; below the title, "As of …" says when that was. Fetch a new
list with the button at the top left. A synchronization brings new lists along
where your bank offers them without a TAN, unless you choose otherwise.

**Automatic Fetching…** in either list is the choice for both lists of the
account:

- **If No TAN Is Needed** (until you choose): with each synchronization, which
  leaves out a list your bank asks for a TAN for.
- **With Each Synchronization**: also if your bank asks for a TAN (or an
  approval). The synchronization window then asks for it after your transactions
  have been fetched, naming the list. Banks ask **for each list on its own**, so
  it may be two TANs for one account, and some ask again for each further page
  of a long list. Each time you can choose **Skip**: the synchronization goes on
  without that list and asks again on the next day you synchronize.
- **Only by Hand**: when you fetch a list yourself.

The list says which of these applies, and the dialog for which lists your bank
asks for a TAN, as far as it said so or asked for one before.

If a TAN is wrong or too late, or you refuse the approval in your bank's app, the
synchronization asks for no further one, and the summary says so: statements due
come with the next synchronization, the other lists with one on another day. The
same goes for a TAN for transactions, e.g. with **Fetch Older Transactions…**, and
for **Fetch New** statements: what your bank gives without a TAN still comes, for
the rest try again. Enter the next TAN with care: banks may lock a TAN method
after a few wrong ones.

An older list stays when a new one can't be fetched, or when your bank sends
only a part of it. A note above the list says when it may not be up to date: after you sent
an order that changes it, after restoring a backup, when the last fetch
failed, or when your bank may hold more orders than it shows. "No Standing
Orders" appears only if your bank said that there are none. A scheduled
transfer whose day has passed is **Due since** that day: fetch the list to see
whether it was executed.

If you change, suspend or delete an order of an older list, Kontofux fetches
the list again first, which may ask for your PIN and a TAN, and goes on only
if your bank still holds exactly that order. If it was changed or executed
meanwhile, or if your bank holds two that are the same, Kontofux says so and
shows the new list, in which you choose the order again.

### Returning a direct debit

If you don't agree with a direct debit, your bank takes it back. Where your
bank offers this online, open the transaction and choose **Return…** next to
**Direct Debit**, or **Returnable Direct Debits** in the account's context menu.
Kontofux then fetches your bank's list of the direct debits you can return,
which may ask for your PIN and a TAN. It isn't kept: what can be returned
changes by the day. For a transaction, Kontofux goes on only if one debit in the
list clearly is that transaction; otherwise look for it in the list yourself.

Choose why you return it: you **object** to it (within eight weeks after the
booking, without giving a reason), or you **gave no mandate** for it (up to 13
months). Then check every detail. If your bank says beforehand what it charges,
that is shown, too. Only **Return Direct Debit** sends the return.

- **If you owe the money, you still owe it.** A return ends no contract, and
  the creditor usually has to pay a fee, which it may ask of you. If the amount
  is wrong, it is often better to ask the creditor first.
- Direct debits between companies (SEPA business-to-business) can't be
  returned; the list says so.
- If your bank doesn't answer, it isn't known whether it has carried the return
  out. Kontofux never sends it again by itself, and doesn't let you return the
  same debit again, until you recorded what you found in **Payment Orders**. If
  your bank's list shows the debit as returned later, or the money comes back,
  Kontofux records it itself, unless it could be another debit's.
- Kontofux can't tell two debits apart that have the same day, amount, creditor and
  references. After returning one, return the other in your bank's online banking.

### Trusted recipients

Many banks keep a list of recipients you trust, and may carry out transfers to
them without asking for a TAN. Where your bank offers this online, open **Bank
Connections** in the main menu, choose the connection and press **Trusted
Recipients**. The row appears once Kontofux has talked to the bank, e.g. after a
synchronization. The list belongs to your login, not to one account.
**Fetch Trusted Recipients** gets it from your bank, which may ask for your PIN
and a TAN. Kontofux doesn't keep it.

- **New Trusted Recipient** (the plus button) takes a name for the entry, the
  recipient's name and the IBAN. Fetch the list first: Kontofux compares your
  order with it, so that nothing is added twice. Check the IBAN well: whoever can use your online
  banking may then send money there without a TAN.
- The pencil changes an entry. Some banks let you change only parts of it, or
  nothing; the other fields can't be edited then. To change anything else, remove
  the entry and add a new one. Kontofux never does that by itself.
- The bin removes an entry. Your bank then asks for a TAN again for transfers to
  this recipient.

Before anything is sent you see every detail, for a change also what the entry
said before. Your bank usually asks for a TAN for each of these orders. Before a change or a
removal Kontofux reads your bank's list once more; if your bank wants a TAN for
that, too, it asks twice, and each time the window says what the TAN is for. If
the entry is no longer exactly as you saw it, nothing is sent: fetch the list
again and look at it first. If your bank sent only a part of the list, Kontofux
says so; whether the rest has another entry with the same number can't be seen
then.

If your bank doesn't answer, it isn't known whether it has carried the order out.
Kontofux never sends it again by itself. **Payment Orders** shows it, and the next
list you fetch settles it if it shows what became of it. Otherwise, e.g. if your
bank sent only a part of the list before you added the recipient, look it up in
your bank's online banking and record it there yourself. Until then the same
order can't be sent again with this login. Kontofux never suggests
trusting somebody, and trusts nobody by itself, e.g. after a transfer.

### Exemption orders

With an exemption order ("Freistellungsauftrag") your bank in Germany pays interest
and other investment income without deducting tax, up to the amount you set for a
year. Where your bank offers this online, open **Bank Connections** in the main
menu, choose the connection and press **Exemption Orders**. As the trusted
recipients, the list belongs to your login and not to one account, and Kontofux
fetches it only when you press **Fetch Exemption Orders** and doesn't keep it.

For each order you see the amount, how long it holds, the marital status it was
given for, and how much of it was used and is left, as far as your bank says so.
Many banks list an order once for each year. A certificate of the tax office
("NV-Bescheinigung") is listed, too, but can't be changed here; nor can an order
your bank doesn't say enough about, or one with an entry Kontofux can't read.
Kontofux doesn't show which accounts an order is for, nor the number of a
certificate.

- **New Exemption Order** (the plus button) takes the amount a year, the first
  day, the last day or none for an order that holds until you revoke it, and your
  marital status. It goes to the bank of the connection.
- The pencil changes an order, the bin deletes it: always with all its entries, if
  your bank lists it for several years. Your bank decides whether you can set an
  amount below what was used already, and tells you if not.
- **Married, taxed jointly** is for a joint order, which needs your partner's
  consent. Turn on **My Partner Agrees** only if you have it: Kontofux tells your bank
  so, and never assumes it.

Your exemption orders at all banks together may not exceed the legal limit.
Kontofux doesn't check that: it doesn't know your orders at other banks, and the
limit changes with the law.

Some banks also list orders held at another institution, e.g. a fund company. If you
change or delete one, the review, the TAN dialog and **Payment Orders** say so, with
that institution's bank code.

You see every detail before anything is sent, and your bank usually asks for a TAN.
Before a change or deletion Kontofux reads your bank's list once more, and sends
nothing if the order is no longer as you saw it, as for
[trusted recipients](#trusted-recipients). An order without an answer from your bank
is handled as described there, too.

Your bank's list isn't kept, but each order you send is: with its amount and marital
status it stays in **Payment Orders**, encrypted like everything else in your
database, until you remove it there, and in the backups and copies made meanwhile.

### Choosing a recipient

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
filled in as with **Choose…**, ready for the amount.

The **+** button above the transactions starts a new transfer while an
account you can send money from is shown: one linked to a FinTS bank
connection whose bank offers transfers for it. Its menu has **Transfer To**
and **Add Transaction…**, for one you enter by hand. For every other account
the button adds a transaction. With a group or all accounts it starts a
transfer if you can send money from one of them and all are linked to a bank;
if one is kept by hand, it adds a transaction and **New Transfer…** is in its
menu. The button's tooltip says which. The transfer starts from the account
shown (of several, the first you can send money from), also with Ctrl+T; if
you can't send money from the account shown, Kontofux says so and asks you to
choose one under **From Account**, which lists the accounts you can send money
from.

Savings accounts can usually send money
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
wrong payee to you. Some banks also ask you to confirm a name that matches:
then the dialog says **Payee Name Matches**, and **Continue** goes on. If
Kontofux can't read the result your bank sent, it says so before you
authorize the payment and afterwards: the name may match or not, so check
name and IBAN again.

If you cancelled a new transfer, or your bank refused it or never got it,
**Correct and Try Again** on the last page brings back the form with what you
typed. The corrected transfer is a new one: you review it again, your bank
checks the payee again and asks for a new TAN or approval. The first attempt
stays in **Payment Orders**. Kontofux doesn't offer this when the bank may have
executed the transfer.

Log out or shut down only once the order is done: until its outcome is
saved, also while it waits for your TAN or approval, your desktop names
Kontofux as a reason to wait. If you go ahead anyway, the order's outcome is
unknown the next time you start Kontofux.

After an instant transfer Kontofux asks your bank for up to half a minute
whether the money arrived. **Instant Transfer Status** below "Transfer Sent"
says what the bank reported: **Received by Payee**, **Not Confirmed Yet** (the
bank had no final answer), **Failed** (in red: the money should come back to
your account) or **Not Reported by Bank**. Once the transfer is booked and
Kontofux recognised the booking, the details of its transaction show the
status as well, and so does **Payment Orders**; the details keep it when you
remove the order. Where the bank had no final answer, Kontofux asks again with
each synchronization of the account, for two weeks and never with a TAN. Until
then it says **Not Confirmed When Last Asked** and when your bank last answered;
your account or the payee can tell more. If the transfer turns out to have
failed, Kontofux tells you after the synchronization: check that the money came
back before you send it again. That the transfer is booked only means that the
money left your account.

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
comparison. Some banks want a TAN for logging in first: that dialog says so and
shows no payment. If your bank shows one then, cancel.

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
- **Before risky changes**: an import, removing an import, switching an
  account to another connection, deleting an account, a category or a
  statement, importing statements, a password change, and a restore. The five
  newest of these are kept. Deleting several statements one after the other
  makes only one, before the first, so that it doesn't push out the others.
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
`database.kfxdb.v1.bak` to `database.kfxdb.v5.bak` (see below), `backups/`
(see [Backups](#backups)), `attachments/` (encrypted statements),
`plugins/` (the plugins you installed, see [Plugins](#plugins)) and
`settings.xml` (preferences, not secret). Back up
the directory to back up Kontofux; the backup is as safe as your password.
Copies Kontofux keeps open with the password they were made with and hold
the PINs remembered then, also after you change your password: delete them
if you think an old password became known.

When a newer version of Kontofux first opens a database in an older format,
it converts it once and tells you so. The file as the older version left it
is kept as `database.kfxdb.v<N>.bak` (Kontofux 0.0.8, for example, keeps a
database of 0.0.7 as `database.kfxdb.v4.bak`): the older version can still
open that copy, but not the converted file. If a copy of that name exists
already with other contents, the new one is called
`database.kfxdb.v4-2.bak` and so on, and the message names it.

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
orders, return a direct debit, and change the trusted recipients and exemption orders
of the connection (after a synchronization), with every step a bank asks for: any PIN and any six-digit TAN are
accepted (except `000000`, which the demo bank refuses), larger amounts
are approved "on another device" by themselves after a few seconds, and
the payee check warns about a name that doesn't fit. After a synchronization
you can also try internal transfers between these accounts, which need no TAN
there. Nothing is ever sent, so
a transfer you try never shows up as a transaction; the demo has one that looks
sent and booked (to Erika Mustermann, a few days back).
Developers can also use a local demo bank (see `docs/development.md`).
