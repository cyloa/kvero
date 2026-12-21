# Query Store: slow queries, and who ran them

SQL Server keeps a record of the queries it ran, with their plans, durations, CPU time, reads and
waits, in a part of each database called Query Store. Kvero has ready queries over it, goes on from
a query's row to its history and plans, and helps to find the login, program and computer behind
it. It works with SQL Server 2016 and later and with Azure SQL.

- [Opening it](#opening-it)
- [The page](#the-page)
- [The ready queries](#the-ready-queries)
- [The time range](#the-time-range)
- [From a query's row](#from-a-querys-row)
- [Who ran it](#who-ran-it)
- [When everybody shares one login](#when-everybody-shares-one-login)
- [What the waits mean](#what-the-waits-mean)
- [Reading the numbers](#reading-the-numbers)
- [State and rights](#state-and-rights)

Kvero only reads. Whatever would change the server (switching Query Store on, forcing a plan,
recording every run) is written into a tab as a script for you to read and run.

## Opening it

- `Ctrl+Shift+Q` lists the ready queries for the database the tab works in, each with the question
  it answers; the ones that open as a chart have a small chart at the right. Type to filter by what
  a query is called or what it answers, and press `Enter`. The line over the list has the
  [state of the store](#state-and-rights), in the warning colour where it stopped recording.
- In the schema tree, **Query Store** stands under each database. Its first line is the state of
  the store, such as "Recording, 30 days".
- **Open the page**, the first line of the list and the one under the state in the tree, shows the
  store on [one page](#the-page).

A ready query opens in a tab of its own beside the current one and runs at once, also on a `prod`
connection, as it only reads. What opens is ordinary SQL: change it, run it again, pin it or export
it. Every text names its database, so it shows the same database whatever the session is in.

## The page

The page puts the way to a slow query on one screen: when the server was busy, which queries made
the load, and for the one you choose, its history, plans, waits and who runs it. It opens in a tab
of its own, "Query Store · shop", one for each database; opening it again shows the one there.

- **The header** has the store's state, the range (the last 4 hours to the last 30 days), the
  measure (duration, CPU, reads or waits), when the last answer came, and a button that asks again.
  A store that stopped recording, or a right your login lacks, has a line of its own under it: what
  is wrong, since when, and what helps.
- **The chart** stacks the measure for the eight queries with the most of it, and all others in
  grey. Drag along it to pick hours: they are shaded, and the list, Plans and Waits are for them
  alone; ✕ on their chip, or `Esc`, goes back to the whole range. A click on a part of a column, or
  on a query in the legend, chooses that query, and the others fade; a second click takes the
  fading back. In the legend `Ctrl`+click hides a query and a double click shows it alone. A click
  on the chart's line folds it, and the line then gives the total.
- **The list** has the 50 queries with the most of the measure in those hours: its share of all,
  runs, average, longest, how many plans and timeouts, and the text with its procedure. A click on
  a column's head sorts by it, numbers with the largest first; the line over the list then says so,
  as the 50 stay the ones with the most of the measure. A right click has the menu of
  [a query's row](#from-a-querys-row). The server's own queries, and those that read a Query Store,
  are not in it: one of them chosen on the chart is "not in the list", and has no text on the page.
- **The query** has the start of its text (a click shows all of it), **Open its text**, which writes
  it into a tab to run, and five tabs:

| Tab | Shows |
| --- | --- |
| History | The measure per plan over the range. A line over the chart says since when a new plan runs and how a run compares with the plan before |
| Plans | Each plan with its runs, average and longest in the hours picked, the one that ran last first; a plan that did not run then has its average over all that is recorded. By CPU, reads or waits, also how long a run took. Under them the chosen plan as its steps |
| Waits | What the query waited for in those hours, and what that means; from SQL Server 2017. The waiting of a parallel plan's threads for each other is not counted, here as in the list |
| Who | **Now**: who runs it, and the open sessions that sent it last. **Over time**: the watch, the script that catches every run, and what it caught. Each asks only when you press it |
| Text | The whole text of the query |

**Force plan 7…** in Plans writes the script for the plan you chose there. Until you choose one it
offers the plan whose runs take clearly less than those of the plan that ran last, and says by how
much; for a slower plan it says that too, and for one that saves CPU or reads but takes longer. A
query with variants (SQL Server 2022 and later) shows which one each plan is of, and compares only
the plans of the same variant. The steps of a plan and the text can be selected with the
mouse; `Ctrl+C` copies the selection, or the plan's XML or the whole text when nothing is selected.
A table wider than the page scrolls sideways, with `Shift` and the wheel too.

The page asks the server when it first shows, and then only for what a change needs: another range
or measure asks for the chart, the list and History, and other hours for the list, each time with
Plans or Waits where that tab shows; another query asks for its History and Plans once you stop
moving the arrows. Its statements run one at a time on the
tab's own session. What a part showed stays until its new answer comes, a thin line moving over
it meanwhile. A part that fails shows the server's message without touching the others, and where a
right is missing, the `GRANT` an administrator can give it with. `Ctrl+Enter` asks for everything
again, and `Esc` cancels: a part left without an answer says
so, and one that still shows the answer to an earlier question says that `Ctrl+Enter` asks again.
Hours picked that have fallen out of the range since are dropped then. Times are in UTC, as the
page says beside them, with the day where it is not today. Once the connection's profile changes,
the page forgets what it showed and asks again; it stays with its database also when the profile
names another.

Each part's ⋯ has **Open as query**: its statement, with the hours picked as two times, in a tab
beside the page, to change, pin or export. It also asks that part alone again, and has what else
the part can do.

| Key | On the page |
| --- | --- |
| `F6` | The chart, the list, the query, then the sidebar |
| `↑` `↓` | In the list: choose a query; `Enter` goes to it. In Plans: choose a plan; `Enter` writes the script to force it. In Who: choose a button; `Enter` presses it |
| `←` `→`, `Enter` | On the chart: move along it, and choose the query there |
| `Space`, `Shift+←` `Shift+→` | On the chart: pick the hours there, and more of them |
| `←` `→` | In Who: scroll an answer wider than the page |
| `Alt+1` … `Alt+5` | History, Plans, Waits, Who, Text |
| `Alt+M`, `Ctrl+Shift+D` | The measure, the range |
| `Alt+S` | Sort the list, or the table of the query's tab |
| `Alt+Enter` | The menu of the part with the keyboard |
| `Alt+←` | Back out of a chart zoomed into |
| `Ctrl+C`, `Ctrl+A` | In Plans and Text: copy what is selected, or all of it; select everything |
| `Esc` | Cancel what runs, then show the whole chart, then drop the hours picked |
| `Ctrl+Enter` | Ask again |
| `Ctrl+Shift+Q` | The ready queries for the page's database |

The session keeps a page with its range, measure, hours, query and tab, but not its numbers: after
a restart it asks the server when it first shows; `Ctrl+Shift+T` brings back a page closed. A
table's name from the tree, a statement from the history and a file opened go into a new tab
beside the page. A page has no duplicate, as there is one for each database. Where the page is
under 1,200 pixels wide the query goes under the list, and under 900 the list leaves out the runs
and the longest run. The page is not offered on MCP tabs, nor where the ready queries cannot run.

## The ready queries

| Query | Answers |
| --- | --- |
| Load over time (chart) | When was the server busy? |
| Which queries make the load (chart) | Which eight queries was that, hour by hour? |
| Slowest queries | What takes the most time in total? Also by CPU, by reads and by average |
| Queries that got slower | The last 2 hours against the 7 days before, sorted by the time lost |
| Queries with more than one plan | Where does the choice of plan cost time? |
| Queries that are sometimes slow | The longest run took at least three times the average: often a parameter or a lock |
| What queries wait for (chart) | Locks, reads, log, network, waiting for a CPU |
| Queries that wait the longest | Which query waits, and for what? |
| Timeouts and errors | Runs the client gave up on, or that failed |
| Queries seen for the first time | What did a release bring? |
| One query, many texts | Which queries should have parameters? |
| Forced plans | Does forcing still work? |
| Is Query Store recording? | State, size, and how far back it goes |
| Who runs what now | Login, program, computer, query, wait, and who blocks it |

The two about waits need SQL Server 2017 or later. A query this server or your login cannot run is
greyed in the list, with the reason in place of its question. Where that can change, because
nothing is recorded yet or a right is missing, Kvero asks the server again each time you open the
list. In the schema tree, `F5` asks again.

## The time range

The range stands in the text, as `DATEADD(hour, -24, SYSDATETIMEOFFSET())`. The box over the editor
reads it there. A click on it, or `Ctrl+Shift+D`, offers the last 4 hours to the last 30 days; a
pick changes the text and runs the statement, and `Ctrl+Z` takes it back. A query that compares two
ranges shows "Set in query": change those in its text.

Query Store adds up per interval, an hour unless somebody changed it, so a short range has few
points.

## From a query's row

A right-click on a row with a `query_id` has these, under the query's number:

| Item | Does |
| --- | --- |
| History of this query | Its average duration over 7 days, a line per plan |
| Its plans | Each plan with its runs, average and longest run, and the plan as XML |
| Who runs it now | The requests that run it at this moment |
| Open sessions that sent it last | Who may have run it just now |
| Watch who runs it… | Records who runs it from now on ([below](#the-watch)) |
| Catch every run… | Writes the script of an event session ([below](#every-run)) |
| What was caught | Reads what that event session recorded, by login |
| Find it in App Insights… | Looks for its calls in an application's telemetry ([below](#when-everybody-shares-one-login)) |
| Open its text in a tab | The statement, with its parameters as `DECLARE` lines. Query Store keeps no values, so fill them in |
| Force this plan… / Stop forcing this plan… | On a row with a `plan_id`: the script |

They show on results of statements that read Query Store's views, yours as well as Kvero's.

## Who ran it

Query Store does not record who ran a query. There are three ways to find out, and none of them
reaches into the past unless something was recording then.

### Right now

**Who runs what now** and **Who runs it now** show the login, program, computer, address and
`CONTEXT_INFO` of each running request, what it waits for, and who blocks it. `request_ms` is the
time of the whole request, not of the statement that runs at the moment.

**Open sessions that sent it last** helps in the minutes after a slow run, as applications keep
their connections open. It is a hint: it lists sessions that sent the statement's batch last. It
does not find a statement inside a procedure. When it is empty, Kvero says that it cannot tell,
which is not the same as nobody.

### The watch

**Watch who runs what…** (in the list and in the tree) records everybody who runs something in the
database; **Watch who runs it…** on a row records one query. Once a second Kvero looks at the
requests that run and keeps them in [Local](local.md).

- It runs whatever tab you are in, on a connection of its own, until you stop it and for an hour at
  most. The status bar shows it: click there for **Who ran it** and **Stop the watch**. One watch
  runs at a time.
- **Who ran it** shows the seconds of each login per minute as a chart, and a list by login,
  program and query. It opens by itself when the watch sees the first run, unless you have moved on
  to something else.
- The seconds are estimates, as each look stands for the time since the one before. A run shorter
  than a second may fall between two looks; use **Catch every run…** for those (also in the menu of
  a watch of one query). The watch does see
  runs that end in a timeout, and who blocks whom.
- Its tables are ordinary Local tables to query or join: `watch_shop_1` for a database `shop`, and
  `watch_shop_1_texts` with each statement once. Their times are UTC.
- It ends by itself when its connection is lost or changed, or when the server takes longer than 5
  seconds to say who runs something. The status bar then says why. It never connects again on its
  own.
- Finding the number of a query can take longer on a busy server. Kvero then tries again a minute
  later, and the query's number stays empty until it is found.
- While another statement writes into Local, what the watch sees waits in memory and is written
  afterwards.

**A watch records people**: their logins, the names of their computers and when they worked. The
tables stay on your computer, in a file only you can read, and are gone when Kvero closes or when
you drop them in the sidebar. Recording colleagues may need an agreement where you work.

### Every run

**Catch every run…** writes the script of an Extended Events session that records each finished run
of one query that takes at least 5 ms, with its login, computer and program, in 1 MB of the
server's memory. Run the script, and later use **What was caught** on the query's row. The session
keeps running until it is dropped; the statement for that is the script's last line.

- The memory holds the newest runs. The reader says how many runs were seen and how many are kept.
  On a `prod` connection Kvero asks before the reader runs, as its text declares a variable.
- Runs that end in a timeout, are cancelled or fail are not recorded. "Timeouts and errors" counts
  those, and the watch sees who waits.
- A query with variants (SQL Server 2022 and later make them for queries whose best plan depends on
  a parameter) cannot be caught this way. Kvero says so and points to the watch.

### Auditing

Where auditing is on, the past is recorded already. Azure SQL can send its audit to a Log Analytics
workspace, which Kvero can query: the login, the client's address, the application, the statement
and its duration are there, but not the computer's name. SQL Server's audit files are read with
`sys.fn_get_audit_file` and also have the computer's name and what the application set with
`sp_set_session_context`.

## When everybody shares one login

A web application usually has one login for all its users, so every way above names the application
only. Three things get further:

1. **App Insights.** **Find it in App Insights…** asks for one of your
   [Azure Monitor Logs](configuration.md#azure-monitor-logs) connections and searches its recorded
   SQL calls for a piece of the statement. The result has the operation, the application's role and
   the signed-in user. Only a piece without values is searched for. The application has to record
   the text of its SQL calls, which is a setting of its SDK.
2. **`CONTEXT_INFO`.** An application that runs `SET CONTEXT_INFO 0x…` (up to 128 bytes, such as
   `user:17`) after it takes a connection is seen with it here, in the watch and in the event
   session.
3. **A comment in front of the statement**, such as Entity Framework's `TagWith` writes. The
   running request shows it, and Query Store leaves it out of the text.

Never put a user's number into a comment *inside* the statement: Query Store then keeps a query of
its own for every user.

## What the waits mean

| Category | The query waited for | Where to look next |
| --- | --- | --- |
| Lock | Another session's transaction | "Who runs what now" shows who blocks it. Long transactions, missing indexes |
| Buffer IO | Pages read from disk | "Slowest queries by reads". Missing indexes, or too little memory |
| Tran Log IO | The transaction log to be written | Many small commits, or a slow log disk |
| Log Rate Governor | Azure SQL's limit on log writes | Smaller batches, or a larger service tier |
| CPU | Its turn on a CPU, not the time it used one | "Slowest queries by CPU" |
| Parallelism | The other threads of a parallel plan | Added over all threads, so it can be far longer than the query. The chart leaves it out |
| Network IO | The client to take the rows | A client that reads slowly or asks for too many rows |
| Memory | Memory for a sort or a hash | Large sorts, or wrong row estimates |
| Buffer Latch, Latch | A page or structure in memory others use | Many inserts at the end of one index, or `tempdb` |
| Compilation | A plan to be made | "One query, many texts" |
| Worker Thread | A free thread | Too many requests at once, often behind a lock |
| Preemptive | Something outside SQL Server | Calls to the operating system or a linked server |

## Reading the numbers

- **Work in functions and triggers counts twice**: for the statement inside and for the one that
  called it. Totals and shares are too high where an application uses many of them.
- **Capture mode AUTO**, the default since SQL Server 2019, leaves out most queries that ran only
  once or twice. "One query, many texts" can look clean on an application that has that problem.
- **A query is recorded in the database its session is in**, not in the one it reads. A procedure
  is recorded in its own database.
- **Variants of a query** are added to the query they belong to. "Its plans" lists them under their own
  numbers; "Who runs it now" and the watch on such a row show everybody who runs the query, in any
  variant.
- Right after Query Store is switched on or cleared, every query is "seen for the first time".
- The lists leave out queries that read Query Store itself. The charts count them.

## State and rights

| State | Means |
| --- | --- |
| Off | The default before SQL Server 2022. The line under it writes the script that switches it on |
| Not recording: full (…), since … | It reached its largest size. The line under it writes the script for more room |
| Not recording: too many different queries at once, for the moment | The server pauses the recording and goes on by itself |
| Set to read only | Somebody switched the recording off and kept what is there |

| To | SQL Server 2022 and later | Before | Azure SQL Database |
| --- | --- | --- | --- |
| Read Query Store | `VIEW DATABASE PERFORMANCE STATE` | `VIEW DATABASE STATE` | `VIEW DATABASE STATE` |
| See who runs what, and watch | `VIEW SERVER PERFORMANCE STATE` | `VIEW SERVER STATE` | `VIEW DATABASE STATE` |
| See names of procedures | `VIEW DEFINITION` | `VIEW DEFINITION` | `VIEW DEFINITION` |
| Create the event session | `CREATE ANY EVENT SESSION`, and `ALTER ANY EVENT SESSION ENABLE` to start it | `ALTER ANY EVENT SESSION` | `ALTER ANY DATABASE EVENT SESSION` |

A store that should record and does not has a warning triangle before its line.

Where a right is missing, Kvero names it, with the `GRANT` for an administrator to run. On small
tiers and in elastic pools of Azure SQL Database, the addresses and blocking sessions need the
server's administrator or the role `##MS_ServerStateReader##`. Without it "Who runs what now" leaves
them out.
