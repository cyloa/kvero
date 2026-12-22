# Known limits

- **No inline grid editing:** `INSERT`, `UPDATE`, `DELETE`, and DDL statements are run from the
  editor. A `DELETE` or `UPDATE` without a `WHERE` prompts for confirmation on every connection. On
  `prod` connections, so does anything other than a plain `SELECT`, `WITH`, `SHOW`, or `EXPLAIN`
  and the steps that begin or roll back a transaction (see
  [Questions before a run](keys.md#questions-before-a-run)). Pinning or refreshing a result whose
  SQL does more than read prompts too. What a procedure, a trigger, or dynamic SQL does is not
  looked at, and `kvero --exec` never prompts. Full-result export is only available for read-only
  queries.
- **SQL Server:**
  - Supports SQL logins and, on Windows, the signed-in Windows user (`auth = "windows"`, through
    Negotiate: Kerberos where the domain has an SPN for the profile's host and port, NTLM
    otherwise). Logging in as a different Windows account is not supported, and the server gets
    no delegated credentials (no "double hop" to linked servers).
  - With `tls = "off"` and no SSH host, SQL Server encrypts only the login message itself, so the
    Windows login's later answer (the NTLM response) crosses the network unencrypted, where it
    could be captured for an offline attack or a relay. Use `tls = "verify"` with
    `auth = "windows"`. `prefer` and `require` encrypt that response but do not check the server's
    certificate, so someone in the network path who poses as the server still gets it. An SSH host
    protects only the way to that host.
  - Entra ID auth uses the Azure CLI (`az`) or a pasted token only. Interactive browser login,
    device code flow, and built-in service principal auth are not supported (a service principal
    already signed into `az` works).
  - Azure Government and Azure China endpoints are detected by hostname
    (`*.database.usgovcloudapi.net`, `*.database.chinacloudapi.cn`); `az` is signed in to them in a
    folder of Kvero's own ([configuration](configuration.md#azure-clouds-other-than-global-azure)).
    Only the public cloud has been tested.
  - Azure SQL's `Redirect` connection policy is not followed; if connecting through a jump host
    inside Azure, set the server's connection policy to `Proxy`.
  - [Query Store](query-store.md) is tested with SQL Server 2017, 2022 and 2025. SQL Server 2016 and
    Azure SQL get the texts written for them, which have not run there yet. Plans are shown as XML,
    without a drawing.
  - Named instances behind SSH require an explicit port because SSH does not forward UDP for the
    SQL Server Browser service.
- **MariaDB:** Accounts that log in with the `ed25519` or `parsec` plugin are not supported; the login
  fails with an error that names the plugin. Use an account with `mysql_native_password`.
- **Azure Monitor Logs (Application Insights and Log Analytics):**
  - Azure truncates results at 500,000 rows or 64 MB of data, whichever comes first. Kvero displays
    the returned rows and logs a warning suggesting `project`, `summarize`, or a shorter time
    range. Truncated results cannot be pinned or exported in full; existing target files or pinned
    tables are left unchanged and an error explains why.
  - Azure enforces a limit of 5 concurrent queries per user (additional queries queue for up to 3
    minutes) and 200 requests per 30 seconds.
  - Canceling stops the client download immediately, but Azure provides no server-side cancellation
    API, so the query may keep running on the backend.
  - Queries against Basic and Auxiliary tables may incur per-GB scan charges; Kvero does not warn
    before running them.
  - Time ranges are typed and sent in UTC. The grid and charts can show times in local time, for
    display only.
  - Responses larger than `memory_budget_mb` are rejected rather than partially read.
  - Authentication uses the Azure CLI only (no API keys or browser sign-in). Global Azure and Azure
    in China are supported (`cloud`), Azure Government is not; only global Azure has been tested.
  - MCP clients are restricted to one validated query at a time, with no saved functions, a fixed
    allowlist of `evaluate` plugins, and no cross-resource queries (see [`mcp.md`](mcp.md)).
- **Temporary table uploads behind connection poolers:** Uploaded tables are created as temporary
  tables in the tab's session. Behind a transaction-mode pooler like PgBouncer, subsequent
  statements may land on a different backend connection where the table does not exist ("relation
  does not exist"), leaving the temporary table behind on a connection reused by other clients.
  Kvero cannot detect transaction pooling; use **Copy as VALUES table** instead.
- **Screen readers:** Not supported. Kvero draws its window itself and does not describe it to the
  system's accessibility interface.
- **Pre-connect scripts:** Scripts run directly without a shell (invoke `sh -c` or similar if you
  need shell features), and MCP tabs refuse unapproved scripts rather than prompting (see
  [`scripts.md`](scripts.md)).
- **Sorting and filtering:** Only apply to rows already loaded in the grid. Paused results must be
  loaded first (up to `memory_budget_mb`). Filtering matches text anywhere in a row; per-column
  filters are not supported.
- **Editor find:** Supports find only (no find-and-replace) and selects the current match without
  highlighting other matches.
- **Cell viewer wrapping and large values:**
  - Wrapping is calculated using monospace character widths, so glyphs from fallback fonts with
    different widths can cause slightly uneven line lengths. Lines longer than 4 KB are split
    across multiple display lines.
  - Values larger than 1 MB are formatted on a background thread while the pane shows a loading
    message (roughly 0.2 s for 32 MB of JSON and 0.3 s for 32 MB of XML, using around 190 MB of
    memory while displayed). The rest of the UI stays responsive.
- **Clipboard and large pastes:** Pasting ignores clipboard payloads larger than 16 MiB or
  containing invalid UTF-8. Pasting or undoing very large blocks of text in the editor is slow
  (roughly 0.2 s for 10,000 lines).
- **File dialog:** **Browse…** uses the desktop portal (`org.freedesktop.portal.FileChooser`) on
  Linux and the system's own dialog on Windows. Without a session bus or on another system there is
  no button; if the portal turns out to have no file chooser, Kvero says so and paths are typed. On
  Wayland the dialog is not tied to Kvero's window, so it can end up behind it. Whether a file
  chosen for saving may be replaced is the dialog's question: one that does not ask replaces it.
- **Windows Credential Manager secret size:** Saved passwords and passphrases on Windows are
  limited to 1,280 UTF-16 characters by Credential Manager; longer secrets stay in memory for the
  session only.
