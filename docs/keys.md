# Keys, editor, and results

- [Keyboard shortcuts](#keyboard-shortcuts)
- [Shortcut overview](#shortcut-overview)
- [Every action: the command palette](#every-action-the-command-palette)
- [Choosing files](#choosing-files)
- [Sidebar and tabs](#sidebar-and-tabs)
- [Editor](#editor)
- [Results grid](#results-grid)
- [Row details and filters from values](#row-details-and-filters-from-values)
- [Cell viewer](#cell-viewer)

For chart view (`F4`) and chart shortcuts, see [`charts.md`](charts.md).

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `F1` | [Every action and its key](#every-action-the-command-palette), found by typing what it does; also goes to a table. `F1` again or `Esc` closes it |
| `Shift+F1` | [Overview of all shortcuts](#shortcut-overview). `Shift+F1` again or `Esc` closes it |
| `Ctrl+,` | [Settings](configuration.md#settingstoml) |
| `Ctrl+P` / `Ctrl+K` | Connection switcher (fuzzy match on name, group, host, database; recent first). `Enter` opens in the current tab, `Ctrl+Enter` in a new tab. The last line is **New connection…**, also when nothing matches |
| `Ctrl+Enter` | Run the selection, or the statement under the cursor (in the sidebar, opens the selected connection in a new tab instead). In KQL tabs (Azure Monitor Logs), a query is a block separated by blank lines: runs the block under the cursor (including its `let` statements), or each block in the selection in order |
| `Ctrl+Shift+Enter` | Run the entire editor (each block in order in KQL tabs) |
| `Esc` | In order: close completion popup, close find bar, leave cell viewer, switch from chart back to grid, clear the filter of the grid or of the schema tree, cancel running or paused query (a click on the band over the results that shows it running does the same), cancel running export |
| `Ctrl+T` / `Ctrl+W` | Open new tab on the same connection, right after the current one / close tab (asks about changes not saved to the tab's file, which **Save and close** or `Ctrl+S` saves first, and about an open transaction; text in no file closes without asking, as `Ctrl+Shift+T` brings it back; switching connection and quitting also ask about a transaction) |
| `Ctrl+Shift+T` | Reopen the last closed tab where it was, with its text, file, name and the results it showed, on a new session. Tabs closed at once (Close others / to the right / all) come back at once. The last 20 closed tabs that held something are kept, also across a restart; their results only while Kvero runs, and only as many as fit the memory budget (`memory_budget_mb`). Results from before the tab's connection was changed to point elsewhere come back marked so: pinning them or exporting them in full waits for the query to run again |
| `Ctrl+Shift+O` | Find a tab by typing its name, connection or file |
| `Ctrl+B` | Fold the sidebar away, or bring it back |
| `Ctrl+Shift+B` / `Ctrl+Shift+M` | Show the Connections view / the [Azure view](azure.md), with the keyboard in the sidebar |
| `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+1`..`Ctrl+8`, `Ctrl+9` | Next / previous tab, jump to tab 1–8, jump to last tab (in the order the tabs are in) |
| `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` | Move the current tab one place left / right |
| `F2` | Outside the sidebar: rename the current tab |
| `Shift+F10` / Menu key | In the editor: [its menu](#the-editors-menu) at the cursor, whose last item, **This tab**, leads to the current tab's menu. In the results and on a Query Store page: the current tab's menu. After a KQL error naming a table or column in App Insights' other naming, both start with rewriting the block in the target's names, see [Azure Monitor Logs](configuration.md#azure-monitor-logs) |
| `Ctrl+Space` | Autocomplete tables and columns (also opens automatically after `.`, `FROM `, `JOIN `, and while typing). In KQL tabs, also completes operators after `\|`, chart types after `render`, and functions (auto-opens after `.`, `\| `, `join `, `lookup `, `union ` in lowercase, since KQL keywords are case-sensitive). After `.` or `['` on a `dynamic` column (`customDimensions.`, also a level deeper), it offers the keys that column held in results already loaded on the connection this session, the most common first; it sends no query, and the keys are kept in memory only, never shown to MCP clients |
| `Ctrl+R` / `Ctrl+Shift+R` | Search query history for this connection / all connections (`Enter` inserts, `Ctrl+Enter` opens a new tab on the original connection) |
| `Ctrl+F` | Find in editor (`Enter` / `↓` next match, `Shift+Enter` / `↑` previous, `Esc` closes with match selected, `Ctrl+F` again selects the search text). In the results, open the filter |
| `Ctrl+O` / `Ctrl+S` / `Ctrl+Shift+S` | Open / save / save as (see [Choosing files](#choosing-files)). Saving without an extension appends `.sql` (`.kql` in KQL tabs). Opening accepts any extension (such as `.kql` or `.csl`) as text on the current tab |
| `F6` / `Shift+F6` | Cycle focus between editor, results, and sidebar |
| `F3` | Toggle the cell viewer beside the results |
| `F4` / `Shift+F4` | Toggle chart view / open chart menu (see [`charts.md`](charts.md)) |
| `Alt+Left` / `Alt+S` / `Alt+Enter` | In chart view: zoom out one step / isolate focused series (toggle) / re-run query over the zoomed time range (Azure Monitor Logs) |
| `Ctrl+Alt+C` | In chart view: copy chart as PNG |
| `F5` | Refresh schema for the active connection (preserves expanded nodes and the tree's filter) |
| `Ctrl+E` | Open export dialog, or cancel a running export |
| `Ctrl+Shift+P` | Pin result as a Local table (also **Pin into Local…** in the grid's context menu) |
| `Ctrl+Shift+L` | Upload rows: from a Local tab into a server tab's temporary table, or from a server tab pull a pin/Local result ([Local](local.md#uploading-rows-to-a-server)). Uses `L` because IBus intercepts `Ctrl+Shift+U` and `Ctrl+Shift+E` for Unicode and emoji input |
| `Ctrl+C` / `Ctrl+Shift+C` | In results: copy selection as TSV / TSV with column headers |
| `Space` | In results: open or close the selected rows' details (see [Row details](#row-details-and-filters-from-values)) |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Increase / decrease / reset font size |
| `Ctrl+N` | New connection |
| `Ctrl+D` | In connection list: duplicate the selected connection |
| `Ctrl+Shift+A` | Open the first pending MCP approval card (or click the status bar badge) |
| `Ctrl+Shift+D` | On Azure Monitor Logs: open time range picker (or click the toolbar/status bar range). On a SQL Server statement over a [Query Store](query-store.md#the-time-range): pick the range that stands in its text |
| `Ctrl+Shift+Q` | On SQL Server: list the ready queries over the database's [Query Store](query-store.md) (slow queries, load, waits, who runs what), and its [page](query-store.md#the-page) first |
| `Alt+1`..`Alt+7` | In the editor on Azure Monitor Logs: insert a [starter query](#starter-queries) without running it. On a [Query Store page](query-store.md#the-page), which has more keys of its own: `Alt+1`..`Alt+5` show a query's tabs |
| `Enter`, `Ctrl+Enter`, `F2`, `Delete`, `Shift+F10` / Menu key | In connection list: open, open in new tab, edit, delete (with confirmation), context menu. Double-click opens in a new tab, `Ctrl`+double-click in the current tab |
| `Tab` | In sidebar: switch focus between connection list and schema tree |
| `Enter` / `→` / `←` / `Shift+F10` or Menu key | In schema tree: insert table or column name at cursor / expand / collapse node / context menu |
| Typing | In schema tree: [filter it](#finding-a-table). `Backspace` takes the last character back, `Ctrl+V` pastes, `Esc` empties the filter |

## Choosing files

Every field that takes a file (open, save as, export, a chart's picture, a SQLite file, CA
certificates, an SSH key, a script's command, the Azure CLI in the settings) has a **Browse…**
button beside it, which opens the system's file dialog. `Ctrl+O` in the form does the same. The
dialog starts at the file or folder the field names, and Kvero stays usable while it is open.

- Choosing a file to open opens it at once; choosing where to save a tab or a picture saves at
  once. The system's dialog asks before replacing a file, so Kvero does not ask again for that
  one. A path typed into the field is asked about as before.
- In the export dialog and the connection forms, the file chosen goes into the field, and nothing
  happens until you press the form's own button. In a script's command, the program is replaced
  and the arguments stay.
- Saving to a symbolic link replaces the file it leads to, and the link stays. A link that another
  user made in a folder others can write to, such as `/tmp`, is refused: it could lead to any file
  of yours.
- Paths can always be typed, with `~` for the home folder. `Tab` completes what is typed, and goes
  on to the next control once there is nothing to complete.
- **Open** lists the files opened or saved last until you type: `↓` and `Enter`, or a click, opens
  one.

On a system without a file dialog there is no **Browse…** button (see
[Known limits](limits.md)).

## Shortcut overview

`Shift+F1` shows all keyboard shortcuts, grouped by where they apply. You can also open the overview
with the keyboard icon at the bottom of the activity bar, from the
[command palette](#every-action-the-command-palette), or with **every key** in the status bar when
the results grid has focus.

- Type to filter by action (`cancel`), by a related word (`abort`) or by key (`ctrl+e`).
- Scroll with the mouse wheel, `↑` / `↓` or `PageUp` / `PageDown`.
- The overview is for reference only. To run an action, press `F1` to switch to the command palette;
  `Shift+F1` switches back.

## Every action: the command palette

`F1` opens a list of everything Kvero can do, each with its key, from anywhere in the main window:
the editor, the results, the sidebar, a Query Store page, the cell viewer, or the find bar. With
nothing typed it is the list of the keys, in groups. Type what you want to do, in your own words
(`stop` finds **Cancel the query**, `dark` finds where the colors are set), or a key (`ctrl+e`), and
press `Enter` or click a line. It does what the key does, from where the keyboard was.

- What cannot be done now is dimmed and says why (`No result yet`, `No transaction is open`).
- Actions without a key are in it too: **Commit the transaction** and **Roll back the
  transaction**, copying as CSV or JSON, duplicating or pinning a tab, saving a chart's picture. They
  ask the same questions as the menus and the editor do: `COMMIT` asks on a production connection.
- Some lines only tell what a key does, such as typing to filter the rows; choosing one says in the
  status bar where the key works.
- Once something is typed, the tables and views of the current tab's schema that have been loaded
  follow the actions. Choosing one shows it in the schema tree, opened to its columns.

## Sidebar and tabs

The activity bar left of the sidebar switches its upper part between Connections and the
[Azure view](azure.md); clicking the view already up folds the sidebar away, as `Ctrl+B` does. The
icons at the bottom open the [shortcut overview](#shortcut-overview) and the
[settings](configuration.md#settingstoml).
`F6` reaches the sidebar whichever view is up. In the Azure view, typing on a row filters the
tree and selects the best match, `Ctrl+V` pastes into the filter and `Esc` empties it; on a
resource or database row, `Enter`, `Ctrl+Enter`, `Left`, `Right` and the Menu key work as on a
connection row. In a row's menu, `Right` opens the second menu of an item with a **▸**, and `Esc`
or `Left` goes back.

Add a connection with `Ctrl+N`, the **+** on the Connections header, **New connection…** in the
menu of that header, of a group (the form then has the group filled in) or of the empty part of the
list, or the last line of the switcher (`Ctrl+P`). Without any connections yet, the list has a
button for it.

Each connection has a dot colored by its environment: filled when a tab has an active session on that
connection, hollow otherwise; Local's is always filled. The switcher shows the same dots. Under
**This tab**, and in the list of tabs (`Ctrl+Shift+O`), the dot is about that tab's own session. A
bar highlights the active tab's connection, and a mark after a name says that this tab (bright) or
another one (faint) works on it. The row under the pointer has two buttons: open in this tab, and
open in a new tab. If a connection (or its SSH profile) uses a pre-connect script, the connection's
context menu includes **Run `<script>` now** and **Show last output** (see
[`scripts.md`](scripts.md)).

Rest the pointer on a button or a mark for what it does or means and its key, on a name the sidebar
cuts for all of it, and on a statement in the history for the whole of it (the start of a long
one), how it went and when. The parts of the status bar that can be clicked have tooltips too.

The schema pane below the connection list follows the active tab. Its top level loads automatically
on first connect (or earlier on click / `F5`; Local loads immediately), child levels load on expand,
and the schema refreshes automatically after DDL statements (`CREATE`, `ALTER`, `DROP`). Tabs not
backed by a file are titled using the connection name and the first table queried.

### Finding a table

Typing in the schema tree filters it, in KQL tabs too: what stays are the tables, views, routines
and other entries with the text anywhere in their name, in upper or lower case, under the schemas
they are in. The cursor goes to the best match, so `Enter` inserts it. Several words must all
match: `sales ord` and `sales.ord` find `orders` in the schema `sales`, and `sales.` lists that
schema. A click into the field above the tree, or `F6` and then `Tab`, brings the keyboard there.
Emptying the filter (`Esc`, or the **✕** in the field) leaves the row under the cursor selected,
and opens nothing but what it is in.

The filter looks through the schemas of the database the tab works in (on MySQL, through the
databases), also those not opened yet: it loads the names of their tables and routines. It does not
load:

- **Columns:** those of tables that were opened are found. A line under the tree says that the
  others were not searched.
- **Other databases** on a SQL Server, and in a database with more than 50 schemas all but the
  default one. A line under the tree says how many were not searched; opening one includes it.
- **The server's own schemas,** such as `sys` and `pg_catalog`. Opening one includes it.

Each connection has a filter of its own, which its tabs share as they share its tree.

A tab with changes not saved to its file has a dot in place of its close button, which comes back
under the pointer. Closing it asks: **Save and close** (or `Ctrl+S`) writes the file first,
**Close without saving** leaves the file as it is, and `Ctrl+Shift+T` brings the tab back with its
changes. If the file changed on disk since the tab read or saved it, Kvero asks before replacing it;
if it cannot be written, the tab stays open and the status bar says why.

Tabs can be dragged to another place (`Esc` while dragging puts the tab back); the session keeps
their order. Double-click a tab (or press `F2`) to give it a name of your own, which the session
keeps; an empty name goes back to the one worked out from its file or text. Right-click a tab (or
press `Shift+F10` in the results, or choose **This tab** in the editor's menu) for **Rename…**,
**Duplicate** (a copy right after it, on a session of its own and without the file), **Pin tab**,
**Change connection…**, **Close**, **Close others**, **Close to the right**, **Close all**,
**Reopen closed tab** and **Copy file path**. Closing several tabs asks once if any has changes not
saved to its file, naming those (**Save and close** saves them all, and leaves open the ones whose
file changed on disk or cannot be written), and also when more than 20 close and some with text in
no file or history do not fit among the 20 that `Ctrl+Shift+T` keeps (tabs whose text is kept
elsewhere make room first). It leaves open the tabs with an open transaction and MCP tabs a client
is using; one `Ctrl+Shift+T` brings the closed ones back. Rest the pointer on a tab for its whole
name, its connection, its file and what it is doing; `Ctrl+Shift+O` lists the tabs, the current and
the pinned ones marked.

A pinned tab stays at the left, shows a pin instead of its close button and leaves out its
connection; in a narrow window it gets narrower than the others, down to the start of its name. **Close others**, **Close to the right**, **Close all** and a middle click leave it
open; `Ctrl+W` or **Close** in its menu close it. The session keeps it pinned.

A tab with an open transaction shows **TX** (**TX!** once it failed) whether it is the current
tab or not. A tab whose query ended while another tab showed has a check mark before its name, or
a red mark if the query failed, until you look at it; a query that paused on its first page
counts as ended. While a transaction is open, the status bar says so too: click **transaction open**
for **Commit** and **Roll back**, which run like the same statements typed in the editor (a failed
transaction can only be rolled back). Double-click the strip past the tabs to open a new tab, or
right-click it for **New tab**, **Reopen closed tab** and **Find a tab…**.

## Editor

Standard editing shortcuts: `Ctrl+Z` undo, `Ctrl+Shift+Z` or `Ctrl+Y` redo, `Ctrl+/` toggle line
comments, and `Tab` / `Shift+Tab` indent and unindent selected lines.

Clipboard copy and paste use `wl-copy`/`wl-paste` (Wayland) or `xclip` (X11) on Linux, and the
native Win32 clipboard on Windows. Pasting ignores clipboard payloads larger than 16 MiB or
containing invalid UTF-8.

### The editor's menu

Right-click the editor, or press `Shift+F10` or the Menu key, for **Run** (**Run the selection**
when text is selected), **Run all**, **Cut**, **Copy**, **Paste**, and **Select all**. A right-click
moves the cursor to where you click, unless you click inside the selection, which stays. On Azure
Monitor Logs the menu also has the [starter queries](#starter-queries). **This tab** leads to the
tab's menu.

### Starter queries

On Azure Monitor Logs, an empty editor lists starter queries above the key reference: failed
requests by name and result code, slowest requests by name (percentiles and count), exceptions by
type and message, failing dependencies by target, type, and result code, requests and failures over
time (as a time chart), and traces by severity. They use the target's table names (`requests` for
Application Insights, `AppRequests` for workspaces). Workspaces also offer data volume by table
(from `Usage`) and, once the schema's table list has loaded, only the starters whose tables exist.
None of them filter on time; the tab's time range applies.

Click a starter, or press its key (`Alt+1`, `Alt+2`, ...), to put it in the editor. It is not run.
When the editor already has text, the same keys, or right-clicking the editor and choosing from
**Insert a starter query**, insert it as a separate query, separated by blank lines: after the query
the cursor is in, or at the cursor between queries.

### Questions before a run

A `DELETE` or `UPDATE` without a `WHERE` asks before it runs, on every connection and on Local. The
question names the table and says that every row of it goes or changes; where something else may
limit the statement (a join, `USING`, `TOP`, `LIMIT`), it says only that there is no `WHERE`. In a
batch, it gives the statement's number and marks its lines. A `WHERE` inside a subquery does not
count, nor does one in a MySQL version comment (`/*!80000 WHERE … */`), which an older server skips.
A selection that leaves the `WHERE` out asks too.

On a connection with `env = "prod"`, everything but a plain read asks. The steps around a careful
change do not, as they change nothing: `BEGIN` (`START TRANSACTION`, `BEGIN TRAN`), `SAVEPOINT`
(`SAVE TRAN`), and `ROLLBACK`, alone or several of them. `COMMIT` asks. On MySQL and MariaDB, a
`BEGIN` asks while a transaction is open, because beginning another commits it.

**Cancel** has the focus. The run button and `Ctrl+Enter` work once the question has been up for a
moment.

### MySQL client commands

MySQL scripts can include standard `mysql` CLI commands:
- `DELIMITER` (`\d`), `\g`, `\G`, and `\c` delimit or clear statements as in the `mysql` client.
- `\u db` switches the active database like `USE db;`, even mid-statement (executed before the
  statement, matching the CLI).
- `\q`, `quit`, and `exit` stop execution during **Run all**.
- Other CLI commands (`\W`, `status`, `pager`, `tee`, `prompt`, `charset`, etc.) are skipped and
  logged one per line in the messages pane.
- `system` (`\!`) and `source` (`\.`) are never executed and never read local files.

Pressing `Ctrl+Enter` on a client command line executes only that command. MCP clients cannot send
MySQL client commands.

## Results grid

- **Navigation and selection:** Arrow keys move the cell cursor (`Shift` extends selection),
  `Page Up`/`Page Down` scroll by page, `Home`/`End` jump to the first/last column (`Ctrl+Home`/
  `Ctrl+End` for first/last row), `Ctrl+A` selects all, `Shift+Space` selects full rows,
  `Ctrl+Space` selects full columns, dragging selects a range, and clicking row numbers selects
  rows. Drag column borders to resize, or double-click a border to auto-fit.
- **Filtering:** Start typing in the grid, or press `Ctrl+F`, to filter rows (case-insensitive
  substring match across any cell). A filter bar appears above the grid with the match count and a
  clear button (`✕`). Use `Backspace` to edit and `Esc` to clear. While the grid has the keyboard,
  the status bar shows this and the other keys to start with, if there is room.
- **Sorting:** Click a column header to sort ascending (this also selects the column), click again
  for descending, and a third time to restore server order. The header shows the sort arrow and the
  status bar shows the row count and sort order. Rest the pointer on a header that is cut for the
  column's whole name and its type.
- **Paused results:** Sorting and filtering operate on the full result set. On a paused result, a
  prompt offers to load the remaining rows (up to the memory budget) before applying the sort or
  filter; `Enter` loads them. Selection, copy, the cell viewer, and **Loaded rows** export all
  follow the active sort and filter.

### Context menu

Right-clicking a cell (clicking outside the current selection moves the selection there first)
offers:

- **Copy** / **Copy with column names** / **Copy as CSV** / **Copy as JSON**
- **Copy as SQL list:** Copies the cursor's column across selected rows as `('a','b',...)` using
  the tab's SQL dialect (numbers unquoted, single quotes doubled, NULLs and duplicates omitted) for
  pasting into an `IN` clause. In KQL tabs, this becomes **Copy as KQL list** for `in (...)` with
  backslash-escaped strings.
- **Copy as VALUES table:** Copies selected rows (or all loaded rows if only one cell is selected)
  as a derived table such as `(VALUES (17, 9.90), ...) AS u (id, price)` in the tab's dialect
  (`ROW(...)` on MySQL 8.0.19+, `SELECT ... UNION ALL` on MariaDB), with uniform column types.
  Capped at 5,000 rows or 1 MB since the database parses every literal.
- **Copy column name**
- **Open the row** / **Close the row:** Shows or hides the selected rows' details (`Space`).
- **Add ...:** With one cell selected, adds the cell's value to the query as a filter and runs it
  (see [Filters from values](#filters-from-values)).
- **Show this operation** (Azure Monitor Logs, not in MCP tabs): offered when the result has the
  operation ID column (`operation_Id` for Application Insights, `OperationId` for workspaces) and
  the cursor's row has a value in it. Opens a new tab on the same connection and runs a query
  listing every request, dependency, exception, trace, event, page view, and availability result
  of that operation in time order. The query filters on time itself, so the tab's range is "Set
  in query": one day either side of the row's time (`timestamp` or `TimeGenerated`), or, without
  that column, the range the result was run with. If neither is known (a result run with "Set in
  query", or whose query filters on its own time), the query has no time filter and searches the
  whole retention period. Not offered for a result from before its connection was changed to
  point at another target: run the query again.
- **Cell viewer**, **Show as chart** ([`charts.md`](charts.md)), **Pin into Local…**
  ([`local.md`](local.md), not in Local tabs), **Export**, and (in Local tabs) **Upload to...**
- **Times in local time** (results with times that carry an offset: KQL `datetime`, SQL
  `timestamptz` or `datetimeoffset`): shows them on this computer's clock, each with the offset of
  its own moment after it (`2018-02-01T18:33:09.788+01:00`; summer and winter times get theirs).
  The time columns' headers say `(local)` and the status bar says "times in local time" while it
  is on. It is the result's choice, shared with its chart, and a new run starts again with the
  times as sent. Only the grid's cells change: copy, export, sorting, the cell viewer, the row
  details and the **Add ...** filters keep each value as the server sent it.

Times with an offset line up in their column: the fraction of a second is padded with zeros to
the most digits among the column's loaded values (KQL sends `06:59:59Z` beside `17:33:09.788Z`,
shown as `06:59:59.000Z`). This too is in the grid's cells only.

## Row details and filters from values

A row can open under itself to list its columns, one line per column with its name and value. This
makes a row with many columns readable at a glance. Click the chevron at the left of the row
number, or press `Space` to open the selected rows (all of them close again if they were all open;
with more than 100 rows selected, only the cursor's row opens; rows of large values open until
they hold 20,000 lines, starting with the cursor's, and `Space` again opens more). Columns holding JSON (Azure Monitor
`dynamic` columns such as `customDimensions` and `customMeasurements`, PostgreSQL `json`/`jsonb`,
MySQL `JSON`, and any text column whose value is a JSON object or array, as SQL Server, MariaDB
and SQLite keep JSON) also list their members, indented under them, at every level. Members
start folded: click the chevron before a line's name to show what it holds, and again to hide
it. A member that is a
string holding JSON opens as what it holds, as the Azure portal shows it: App Insights stores an
object inside `customDimensions` that way (`"cart": "{\"items\": 2}"` lists `items` under `cart`).
Up to 200 members of an object or array show, then a line counts the rest; values over 256 KB are
not expanded.

Clicking a line moves the cell cursor to its column, so `F3`, `Ctrl+C` and the cell viewer show its
value. Right-clicking a line offers **Copy the value**, **Copy the column's name** (for a member:
**Copy the path**, written as the tab's server reads it: `customDimensions.Region` in KQL,
`json_extract(doc, '$.region')` on SQLite), the filter items below, **Show this operation** on
the operation ID line of a row on Azure Monitor Logs (see [Context menu](#context-menu)), and
**Close the row**. Sorting, filtering the grid, or a new run closes the open rows.

### Filters from values

The **Add ...** items write the value into the query that produced the result, then run that
query at once. The menu shows exactly what is added; a text too long for the menu is named by what
it does ("Add | where …: only this value") and shown in full in its tooltip. `Ctrl+Z` in the
editor takes it out again. A result of a selection (part of a statement, the first lines of a KQL
block) is filtered in that text, which is selected and runs alone, as it ran before.

- **KQL (Azure Monitor Logs):** A `| where` line goes after the query's last operator (before a
  trailing `| render`): `| where name == 'GET /'` or `!=`. An empty string uses `isempty()` /
  `isnotempty()`, and a null uses `isnull()` / `isnotnull()`. A member of a dynamic column is
  converted to its JSON type first, such as `| where tostring(customDimensions.Region) == 'west'`
  or `| where todouble(customMeasurements['duration ms']) == 12.5`, and a string holding JSON is
  parsed on the way: `| where todouble(parse_json(tostring(customDimensions.cart)).items) == 2`.
  A number is compared as a double, since a measurement that shows `3` can be 3.4 in another row
  (a whole number past 2^53 as a long).
  For a member there is also
  **Add | extend ...**, which makes it a column of its own:
  `| extend Region = tostring(customDimensions.Region)`. The new column takes the member's name,
  with the dynamic's name in front where the result already has a column of that name.
- **SQL:** The condition goes into the outermost `SELECT`'s `WHERE`, ANDed with the existing
  condition (wrapped in parentheses if that has an `OR`), or into a new `WHERE` placed before
  `GROUP BY`, `ORDER BY`, `LIMIT` and similar clauses: `WHERE status = 'open'`, `<>`, `IS NULL`,
  `IS NOT NULL`. A column with an alias is compared by its expression (`WHERE o.id = 7` for
  `o.id AS order_id`), and a column from `t.*` by its table (`WHERE t.id = 7`). A column computed
  by an aggregate goes into `HAVING` instead. On PostgreSQL, a `real` value is compared as one
  (`price = CAST(9.9 AS real)`), since the plain literal would be compared as a double and miss.
  A member inside JSON is read with the server's own JSON functions (PostgreSQL's `->` and
  `->>`, MySQL's `JSON_EXTRACT`, SQL Server's `JSON_VALUE`, SQLite's `json_extract`) and compared
  as its JSON type, a string holding JSON parsed on the way. Every row is read so, and none may
  stop the query: text is read as JSON only where it is JSON (`IS JSON`, `JSON_VALID`, `ISJSON`,
  `json_valid`), so a row of other text is passed over, and PostgreSQL compares a number or a
  boolean as `jsonb` (`(doc -> 'n')::jsonb = '2'::jsonb`), so another row's text there fails no
  cast. On SQLite, `cart.items = 2` in a text column is
  `json_extract(CASE WHEN json_valid(json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart'))
  THEN json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart') END, '$.items') = 2`.

Where the value can't be written in for certain, the item is greyed out, and its tooltip says why.
This happens for a statement that is not a single `SELECT` (several statements, `INSERT`, `EXEC`,
`SHOW`), a `SELECT` combined with `UNION`/`INTERSECT`/`EXCEPT`, `SELECT ... INTO`, a column
computed by a window function, a column from one of several `*`s (whose table isn't known), a
column name a `*` gives twice (two tables of a join), MySQL `FLOAT` values (the server sends them
rounded to 6 digits), a KQL block with several queries or with `fork`/`facet`, a whole JSON object
or array, a JSON column's value on a SQL connection, a string holding JSON on the way on
PostgreSQL before 16 (it has no `IS JSON`), a string over 4,000 characters on the way on SQL
Server (whose `JSON_VALUE` reads none), a member whose name has a `"` on SQLite (whose JSON paths
cannot name it), values over 4 KB, MCP tabs, and results whose statement is no longer in the editor. If the statement was edited after it ran,
nothing is changed and the status bar asks you to run it again first.

## Cell viewer

Press `F3` to toggle the cell viewer, which displays the full value under the cursor wrapped in the
editor font, along with a header showing the column name, type, and size. It updates as you move
the cursor.

- Valid JSON and XML are pretty-printed (invalid payloads display raw).
- Binary values render as a hex dump with offsets sized to the pane width.
- Values up to 32 MB (`cell_viewer_mb` in `settings.toml`, or twice that after pretty-printing)
  display in full. Larger values (and binary values beyond 64 KB) show a prefix along with the total
  size.
- Click inside the pane to select text; `Ctrl+A` selects all and `Ctrl+C` copies the selection (or
  the entire value if nothing is selected, or the displayed prefix if truncated). Scroll with arrow
  keys, `Page Up`/`Page Down`, `Space`, `Home`, and `End`.
