# Keys, editor, and results

- [Keyboard shortcuts](#keyboard-shortcuts)
- [Sidebar and tabs](#sidebar-and-tabs)
- [Editor](#editor)
- [Results grid](#results-grid)
- [Cell viewer](#cell-viewer)

For chart view (`F4`) and chart shortcuts, see [`charts.md`](charts.md).

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Ctrl+P` / `Ctrl+K` | Connection switcher (fuzzy match on name, group, host, database; recent first). `Enter` opens in the current tab, `Ctrl+Enter` in a new tab |
| `Ctrl+Enter` | Run the selection, or the statement under the cursor (in the sidebar, opens the selected connection in a new tab instead). In KQL tabs (Azure Monitor Logs), a query is a block separated by blank lines: runs the block under the cursor (including its `let` statements), or each block in the selection in order |
| `Ctrl+Shift+Enter` | Run the entire editor (each block in order in KQL tabs) |
| `Esc` | In order: close completion popup, close find bar, leave cell viewer, switch from chart back to grid, clear grid filter, cancel running or paused query, cancel running export |
| `Ctrl+T` / `Ctrl+W` | Open new tab on the same connection / close tab (prompts on unsaved text or open transaction; switching connection and quitting also prompt) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+1`..`Ctrl+8`, `Ctrl+9` | Next / previous tab, jump to tab 1–8, jump to last tab |
| `Ctrl+Space` | Autocomplete tables and columns (also opens automatically after `.`, `FROM `, `JOIN `, and while typing). In KQL tabs, also completes operators after `\|`, chart types after `render`, and functions (auto-opens after `.`, `\| `, `join `, `lookup `, `union ` in lowercase, since KQL keywords are case-sensitive) |
| `Ctrl+R` / `Ctrl+Shift+R` | Search query history for this connection / all connections (`Enter` inserts, `Ctrl+Enter` opens a new tab on the original connection) |
| `Ctrl+F` | Find in editor (`Enter` / `↓` next match, `Shift+Enter` / `↑` previous, `Esc` closes with match selected, `Ctrl+F` again selects the search text) |
| `Ctrl+O` / `Ctrl+S` / `Ctrl+Shift+S` | Open / save / save as (`Tab` completes paths). Saving without an extension appends `.sql` (`.kql` in KQL tabs). Opening accepts any extension (such as `.kql` or `.csl`) as text on the current tab |
| `F6` / `Shift+F6` | Cycle focus between editor, results, and sidebar |
| `F3` | Toggle the cell viewer beside the results |
| `F4` / `Shift+F4` | Toggle chart view / open chart menu (see [`charts.md`](charts.md)) |
| `Alt+Left` / `Alt+S` / `Alt+Enter` | In chart view: zoom out one step / isolate focused series (toggle) / re-run query over the zoomed time range (Azure Monitor Logs) |
| `Ctrl+Alt+C` | In chart view: copy chart as PNG |
| `F5` | Refresh schema for the active connection (preserves expanded nodes) |
| `Ctrl+E` | Open export dialog, or cancel a running export |
| `Ctrl+Shift+P` | Pin result as a Local table |
| `Ctrl+Shift+L` | Upload rows: from a Local tab into a server tab's temporary table, or from a server tab pull a pin/Local result ([Local](local.md#uploading-rows-to-a-server)). Uses `L` because IBus intercepts `Ctrl+Shift+U` and `Ctrl+Shift+E` for Unicode and emoji input |
| `Ctrl+C` / `Ctrl+Shift+C` | In results: copy selection as TSV / TSV with column headers |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Increase / decrease / reset font size |
| `Ctrl+N` / `Ctrl+D` | In connection list: new connection / duplicate selected connection |
| `Ctrl+Shift+A` | Open the first pending MCP approval card (or click the status bar badge) |
| `Ctrl+Shift+T` | On Azure Monitor Logs: open time range picker (or click the toolbar/status bar range) |
| `Enter`, `Ctrl+Enter`, `F2`, `Delete`, Menu key | In connection list: open, open in new tab, edit, delete (with confirmation), context menu |
| `Tab` | In sidebar: switch focus between connection list and schema tree |
| `Enter` / `→` / `←` | In schema tree: insert table or column name at cursor / expand or collapse node |

## Sidebar and tabs

Each connection in the sidebar has a dot colored by its environment: filled when a tab has an active
session on that connection, hollow otherwise. A bar highlights the active tab's connection. If a
connection (or its SSH profile) uses a pre-connect script, the connection's context menu includes
**Run `<script>` now** and **Show last output** (see [`scripts.md`](scripts.md)).

The schema pane below the connection list follows the active tab. Its top level loads automatically
on first connect (or earlier on click / `F5`; Local loads immediately), child levels load on expand,
and the schema refreshes automatically after DDL statements (`CREATE`, `ALTER`, `DROP`). Tabs not
backed by a file are titled using the connection name and the first table queried.

## Editor

Standard editing shortcuts: `Ctrl+Z` undo, `Ctrl+Shift+Z` or `Ctrl+Y` redo, `Ctrl+/` toggle line
comments, and `Tab` / `Shift+Tab` indent and unindent selected lines.

Clipboard copy and paste use `wl-copy`/`wl-paste` (Wayland) or `xclip` (X11) on Linux, and the
native Win32 clipboard on Windows. Pasting ignores clipboard payloads larger than 16 MiB or
containing invalid UTF-8.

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
- **Filtering:** Start typing in the grid to filter rows (case-insensitive substring match across
  any cell). A filter bar appears above the grid with the match count and a clear button (`✕`). Use
  `Backspace` to edit and `Esc` to clear.
- **Sorting:** Click a column header to sort ascending (this also selects the column), click again
  for descending, and a third time to restore server order. The header shows the sort arrow and the
  status bar shows the row count and sort order.
- **Paused results:** Sorting and filtering operate on the full result set. On a paused result, a
  prompt offers to load the remaining rows (up to the memory budget) before applying the sort or
  filter. Selection, copy, the cell viewer, and **Loaded rows** export all follow the active sort
  and filter.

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
- **Copy column name**, **Cell viewer**, **Show as chart** ([`charts.md`](charts.md)), **Export**,
  and (in Local tabs) **Upload to...**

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
