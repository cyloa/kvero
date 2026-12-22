# Local: joining results across servers

Kvero includes an ephemeral scratch SQLite database (**Local**) for combining query results from
different servers. Pinned tables live in Kvero's runtime directory (see
[`configuration.md`](configuration.md#file-locations)) and are deleted when Kvero exits.

1. Run a query on one server and press `Ctrl+Shift+P` (or right-click the grid and choose **Pin
   into Local…**) to pin the result under a name (e.g., `orders`).
2. Run a query on another server and pin that result (e.g., `customers`).
3. Open a **Local** tab (from the connection switcher or the sidebar) and join them:
   ```sql
   SELECT ... FROM orders o JOIN customers c ON c.id = o.customer_id
   ```

## How pinning works

Pinning re-runs the query and streams rows directly into a Local table without passing through the
grid. The pin appears immediately in the sidebar under **Local** with live progress (connecting,
running, row count). Press `Delete` or use its context menu to cancel it. Multiple pins can run
concurrently.

Once finished, the sidebar shows the pin's source, row count, and age. Its context menu provides
**Refresh** and **Refresh all** (which re-runs every source query and then re-runs the Local tab's
query; a `DELETE` or `UPDATE` without a `WHERE` in it is asked about first). If a refresh fails, is canceled, or hits a server truncation cap (such as Azure Monitor's
result limit), the existing table is left intact. A Local tab's schema pane lists pinned tables and
updates automatically as they are added or removed.

A [watch of who runs a SQL Server database's queries](query-store.md#the-watch) also keeps its rows
here and stands among the pins. It has no **Refresh**, as it saw what ran then.

### Type mapping and comparisons

Source types map to SQLite storage classes as follows:
- Integers and booleans -> `INTEGER`
- Floats -> `REAL`
- Decimals -> `NUMERIC`
- Dates and times -> `TEXT` (exact string as returned by the server)
- UUIDs -> lowercase `TEXT` (so SQL Server and PostgreSQL UUIDs match)
- Binary -> `BLOB`

Custom collations preserve source comparison semantics: exact comparison for decimals, semantic
comparison for dates, times, and intervals, server collation rules (case, accents, trailing spaces)
for text, declaration order for enums, and content comparison for PostgreSQL network addresses and
arrays.

### Limits

- There is no predicate pushdown: each pinned query fetches its full result, so filter in the source
  queries.
- When joining two text columns with different source collations (for example, one case-insensitive
  and one case-sensitive), comparison follows the left operand of `=` (standard SQLite behavior).
  Kvero logs a note in the messages pane when this happens; use `COLLATE` to control it explicitly.
- The scratch database uses WAL mode with an 8 MB page cache, so large pins live on disk rather than
  in RAM, and pins can be refreshed while a Local result is paused.

## Uploading rows to a server

You can also move data in the opposite direction: upload rows from a Local query or a pinned table
into a temporary table on a server tab's session, then use your own `UPDATE`, `INSERT`, or `DELETE`
to apply changes against the server's tables (for example, comparing ERP orders with a storefront in
Local and updating mismatched rows).

1. **Choose source and target:** In a Local tab with results, press `Ctrl+Shift+L` (or choose
   **Upload to...** in the grid context menu) and pick an open server tab or a connection (which
   opens in a new tab). From a server tab, press `Ctrl+Shift+L` (or use **Upload from Local into
   this tab...** on Local in the sidebar, or **Upload into this tab...** on a pin) to pick a pin or
   Local tab result.
2. **Map columns and keys:** The dialog shows the row count and destination.
   - Enter the target table name (e.g., `products`) and press `Enter` to load its columns.
   - Upload columns match by name automatically, and you can remap (e.g., `new_price` -> `price`) or
     unmatch them. Matched columns inherit the target column's exact type so joins and assignments
     need no casts; unmatched columns infer a type from their data (editable).
   - Values exceeding a column's length or precision are flagged below the column before uploading;
     extra decimal places beyond the column's scale are rounded the same way the server would.
   - Check the key columns: they become `NOT NULL` and form the temporary table's primary key after
     loading, letting the server catch duplicate keys under its own collation rules (case, trailing
     spaces).
   - Click **Upload**.
3. **Inspect the temporary table:** The status bar reports e.g. `"Uploaded 1,234 rows into #fixes
   (temporary, this tab's session)"`. The table appears under **Temporary** at the top of the tab's
   schema tree with its columns, and autocomplete picks it up.
4. **Optional statement template:** If **Write a statement** is checked, Kvero appends a template to
   the editor with a transaction start, a `SELECT` showing rows where current and new values differ,
   and an `UPDATE`. Kvero does not run it automatically; review it, run it step by step, and commit
   or roll back yourself.

### Upload behavior and details

- The Local query runs once into a snapshot copy in the scratch file, and both validation and upload
  read from that copy so concurrent pin refreshes do not affect it. The query must be read-only.
- Every value is validated against its target column type before creating the temporary table. If
  the server still rejects a value (such as invalid XML), the upload fails with the offending row
  and key and drops the temporary table.
- Uploads larger than 1 million rows or 100 MB prompt for an extra confirmation since server temp
  space is shared.
- The target tab cannot have an open transaction.
- Transfer method by engine: `COPY` on PostgreSQL, bulk load on SQL Server, and batched `INSERT` on
  MySQL, MariaDB, and SQLite.
- Uploads themselves are not saved in query history, though any SQL statements you run afterward are.
- Temporary tables live for the duration of the tab's session. Running `DROP` or `DISCARD TEMP` (or
  pressing `F5` if the session no longer has the table) removes them from the schema tree. The tree
  context menu can insert or copy the table name, or drop it (disabled while inside a transaction
  where a rollback would restore it). If the session disconnects, the table is marked gone and its
  menu lets you re-upload with the same settings against the current rows.
- Pressing `Esc` during an upload cancels it and drops the temporary table (even if it had just
  completed).

For small row sets, **Copy as VALUES table** in the grid context menu (see [`keys.md`](keys.md))
generates a derived table you can paste directly into a `FROM` or `JOIN` clause. Because it creates
nothing on the server, it works on read-only connections, accounts without temporary table
privileges, and behind transaction-mode connection poolers.
