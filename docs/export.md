# Export

Press `Ctrl+E` to open the export dialog (titled after the source table when known, such as
"Export orders"). You can pick a format, output file path, and row scope. Choose the file with
**Browse…** (or `Ctrl+O`) in the system's file dialog, or type its path (supporting `~` expansion,
`Tab` completion, and automatic extension if omitted).

## Formats

| Format | Details | Default NULL | NULL / escaping behavior |
| --- | --- | --- | --- |
| **CSV** | RFC 4180; comma, semicolon, tab, or pipe delimiter; optional header; optional Excel mode (UTF-8 BOM + `'` prefix before `=`, `+`, `-`, `@` to prevent formula evaluation) | Empty field | Empty strings write as `""` and strings matching the chosen NULL token are quoted (e.g., `"NULL"`), keeping them distinct from SQL NULL |
| **JSON Lines** | One JSON object per row | `null` | Standard JSON encoding |
| **TSV** | Tab-separated values with backslash escapes | `NULL` | Backslashes are doubled so only SQL NULL writes as `\N`, though the literal string `NULL` matches SQL NULL when "NULL as" is `NULL` |

For CSV and TSV, **NULL as** lets you choose an empty field, `NULL`, or `\N` (compatible with MySQL
`LOAD DATA` and PostgreSQL `COPY`).

The dialog remembers your last export settings (format, delimiter, header, Excel option, and
per-format NULL representation) across restarts.

## Row scope

- **Loaded rows:** Exports the rows currently loaded in the grid (respecting active sorting and
  filtering) on a background thread.
- **Full result:** Re-runs the query on a separate session in the tab's current database and streams
  rows directly to disk without loading them into the grid, pulling the next page only as the
  writer catches up. This option is only available for read-only queries (to avoid re-executing
  writes) and is disabled while a transaction is open in the tab. Kvero warns if the query relies
  on temporary tables or session `SET` options, since the separate session will not have them.

## Progress and safety

The status bar shows the number of exported rows while an export is running. Press `Esc` (when no
query is running in the tab) or `Ctrl+E` to cancel it.

Exports write to a temporary file alongside the destination and rename it into place on completion,
so canceled, failed, or server-truncated exports (such as Azure Monitor's result cap) leave any
existing target file untouched. Overwriting an existing file prompts for confirmation first, unless
you chose that file in the system's dialog, which asks itself.

For copying results directly to the clipboard in various formats, use the grid context menu (see
[`keys.md`](keys.md)). For scripted TSV exports from the command line, use `kvero --exec` (see
[`running.md`](running.md)).
