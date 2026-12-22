# MCP

Kvero includes a Model Context Protocol (MCP) server so AI coding assistants (such as Claude Code)
can help write, validate, and run queries without ever seeing your database data. **The client
writes the query, Kvero executes it in the GUI, and the client only receives result metadata.**

## Quick start

1. Open Kvero and enable MCP on the connections you want to expose (set `mcp = "schema"` or
   `mcp = "run"` in the connection form or `connections.toml`).
2. Run `kvero mcp --print-config` to print the Claude Code registration command and recommended
   sandbox settings, then apply them.
3. From inside the AI client's shell, run `kvero mcp --check-sandbox` to verify that direct paths
   to your credentials and databases are blocked.

## Setup and sandbox checks

`kvero mcp` runs as a stdio MCP server started by your AI client and forwards tool calls to the
open Kvero window (if the window is not running, tool calls return an error).

Because an AI client with shell access could bypass Kvero and read database credentials directly
(via CLI database tools, SSH, the Azure CLI, credential directories `~/.azure`, `~/.azd`,
`~/.Azure`, and `.IdentityService`, the keyring, clipboard, or query history), those paths must be
blocked in the client's own sandbox settings. So must writing to Kvero's config folder:
`connections.toml` holds the `mcp` level and the environment of each connection, and a client that can
edit it could give itself more.

- `kvero mcp --print-config` prints the Claude Code registration command along with recommended
  settings to block those paths (it never modifies client config itself). Kvero's config, state, and
  runtime folders are closed to both reading and writing, in the permission rules and in the sandbox.
  If the config folder, or a file in it, is a link (into a synced folder or a dotfiles repository),
  its real location is closed too. For example:

  ```json
  {
    "permissions": {
      "deny": ["Read(//home/me/.config/kvero/**)", "Edit(//home/me/.config/kvero/**)"]
    },
    "sandbox": {
      "filesystem": {
        "denyRead": ["//home/me/.config/kvero"],
        "denyWrite": ["//home/me/.config/kvero"]
      }
    }
  }
  ```

  Print and merge the settings again after moving the folder, and once if you set Claude Code up with
  a Kvero version that did not close the config folder yet.
- `kvero mcp --check-sandbox` (run from inside the client's shell) checks each path and reports
  whether it is `blocked` or `reachable`.
- `kvero --exec` also refuses to run when `CLAUDECODE` is set, preventing query output from landing
  in the model's context.

Sandbox caveats:
- **`AZURE_CONFIG_DIR` and `AZD_CONFIG_DIR`:** The Azure CLI and `azd` resolve relative paths (and
  unexpanded `~` paths) against their current working directory, which sandbox rules cannot
  reliably match. Both commands warn if either variable is relative, and `--check-sandbox` reports
  `unsure`. Set them to absolute paths.
- **No `XDG_RUNTIME_DIR` (including Windows by default):** When `XDG_RUNTIME_DIR` is unset, Kvero
  uses a private fallback runtime folder instead of a shared session runtime folder, so the snippet
  from `--print-config` cannot block other session sockets (such as D-Bus or Wayland) by denying
  that directory.

## Per-connection access levels

Connections are hidden from MCP clients by default. Enable access per connection in the connection
form (next to the environment selector) or from a group's context menu:

| `mcp` | Allowed tools |
| --- | --- |
| `off` | None; the connection is not listed |
| `schema` | `list_connections`, `describe` (tables, columns, keys, indexes, row estimates), `check_sql` (prepares a single statement without running it), `propose` (opens SQL in a background tab with the client's note at the top, marked unread until opened) |
| `run` | Everything in `schema`, plus `explain` and `run` (both require user approval) |

`describe` and `check_sql` need no approval, but they may have to connect first: they use the
connection's schema session, as the schema tree does. Such a connect can ask you what any connect can:
a password or passphrase, an unknown SSH host key, outdated TLS, or whether a
[script](scripts.md#trust-prompts-and-mcp) may run. The dialog then starts with "Raised by a request
of an MCP client, not by you", followed by the client's name and project as on the approval card.
Cancel it if you did not expect it: the request then fails.

### When `connections.toml` changes outside Kvero

Any program that can write to `connections.toml` could raise a connection's `mcp` level, so Kvero does
not take such a change over silently. When the file was changed outside Kvero and would now let an MCP
client do more, Kvero opens one dialog that names each connection and what changes:

- a higher `mcp` level, also one that comes from the Azure view's `[azure.global]` tables
- `env = "prod"` replaced or removed on a connection that is open to MCP (every run on `prod` needs
  your approval, and it never offers to allow further runs)
- a new connection that has an `mcp` level

Until you choose **Allow**, the stricter of the old and the new settings holds for all MCP requests,
and such a connection keeps its `prod` marking in Kvero. **Keep as before** leaves the file as it is
and is not asked again until the file changes what it opens. To allow a connection later, open its
form, set **MCP** (and the environment), and save. What you set in Kvero's own forms and menus needs no
confirmation, and a change that closes something applies at once.

This also covers edits made while Kvero was closed: `mcp-agreed.toml` in the state folder records the
levels you agreed to (connection IDs, levels, and `prod` markings; for the Azure view the IDs and
hosts of its tables). The first start of a version that keeps this record takes over the file's settings
as they are.

Only the level and the environment are checked this way. A changed target or account of a connection
is taken over without a question; it ends the grants you gave for that connection, and what you
approved there does not run at the new one (see [Approval workflow](#approval-workflow)).

## Approval workflow

When an MCP client requests `run` or `explain`, Kvero shows a badge in the status bar (and sends a
desktop notification if the window is not focused). Press `Ctrl+Shift+A` or click the badge to open
the approval card, which shows:
- The requesting client's project directory
- The target connection (in its environment color)
- Syntax-highlighted SQL with numbered statements (`1–2` beside a line that starts two)
- The client's note

The SQL comes first. Long SQL and a long note show a few rows each and say how many there are; `↑`,
`↓` and the mouse wheel scroll through them. In a small window the card itself scrolls and opens on
the SQL, the reason field and the switches. A note may have 1000 characters: a request with a longer
one, or with invisible or reordering characters in its note, is refused.

From the card you can:
- **Run** the request as written
- **Edit** it in the connection's MCP tab (pressing `Ctrl+Enter` submits the entire editor; a bar
  above the editor controls whether your edits are returned to the client)
- **Reject** it with a message sent back to the client

The approval card never pops open automatically, and its buttons stay disabled for 1 second after
appearing or regaining window focus to prevent accidental confirmation. Use `Tab` to move through
the reason field, switches, and buttons, `PageUp`/`PageDown` to cycle through queued requests, and
`Esc` to close the card while leaving the request pending. A switch that is scrolled out of view does
not react to a key: the key brings it into view first.

On `dev` and `staging` connections, the card offers an option to allow read-only runs for the
remainder of the client session or for 15 minutes (rate-limited to 60 runs per minute). On `prod`
and connections without an environment, every run requires individual approval. So it does on a SQL
Server connection that signs in with Microsoft Entra ID, whatever its environment: its card warns that
the login may be able to write (see [below](#execution-and-data-isolation)).

A grant is for the connection as it was when you gave it. It ends, and later runs get a card again,
when the profile's target, account or an SSH host on the way changes, when its environment is no
longer `dev` or `staging`, or when its MCP level is no longer `run`. Changing the profile back does
not restore it.

An approval, like a grant, fixes two things:
- **What the client may see**: the connection's `mcp_counts` and `mcp_schemas` as they were when you
  answered the card. What you tighten later applies at once, also to a request you approved before.
  What you loosen counts for the requests you approve after that; a grant keeps the settings it was
  given with until it ends. For a request you edited, the settings on its card and those when you
  press `Ctrl+Enter` both count, the stricter of each.
- **Where it runs**: the connection's target, account and SSH hosts. When one of them changes,
  nothing you approved before runs at the new place. A request you approved that waits for its tab,
  and any that runs, is refused, its run is stopped, and the client is told to call again; so is a
  `check_sql`, a `describe` or a KQL request waiting for its tables. A request still waiting for you
  stays, and its card says that the target changed; one that only a grant covered and that has not
  started joins it. A new name or environment alone changes nothing here: a run you approved
  individually still runs, that once.

## Execution and data isolation

Approved queries run in the connection's dedicated **MCP tab** (which keeps its last 10 results):

- Sessions open read-only on the server.
- Only plain read-only statements are permitted (no writes, `ANALYZE`, `SHOW`, `INTO`, or variable
  assignments).
- Functions known to have side effects are refused as well (`nextval`, `dblink`, `query_to_xml`,
  `GET_LOCK` and others of the servers and their extensions and plugins). That is a list of names,
  so it cannot judge a function of your own: one that does something the read-only transaction does
  not stop or undo, such as taking a lock, does it here too. Give the connection a login that may
  not call such functions.
- The clients of a connection share its MCP tab, and so its session, which the rollback does not
  reset. Refused is a function that leaves a lock there, reaches another connection or the
  outside, or changes how a later statement is checked, limited or resolved (`set_config`).
  Allowed is one that leaves only a number for a later call of the same kind (`setseed`,
  `LAST_INSERT_ID(5)`), so do not rely on `random()` being random there.
- `EXPLAIN` can be sent in two ways: as the text of `run`, which returns the server's plan as rows
  to your grid, or by giving `explain` the statement without it, which returns a reduced plan to the
  client. Neither runs the statement (`ANALYZE` is refused), but planning can call functions:
  PostgreSQL calls those declared `IMMUTABLE`, and `STABLE` ones for its estimates; MySQL and MariaDB
  run some subqueries. No function of the list is called that way, but one of your own can be.
- On PostgreSQL and MySQL, the messages of a run you approved on its card show the planner's
  estimate of its rows and cost. It is asked for once the first statement has started: nothing of a
  request is planned before you approve it, nor anywhere but where you approved it to run. The
  client is not told the estimate.
- On engines that support it (PostgreSQL and MySQL), each statement is verified as a single
  statement via server-side prepare.
- Queries execute inside a read-only transaction that is always rolled back.
- On SQL Server, `run` and `explain` need a login that is seen to only read, because `BEGIN TRAN ...
  ROLLBACK` does not undo all side effects. Kvero asks the server before each request. Nothing runs
  when the login can write, when that cannot be established (but for the one case of Entra logins
  below), or when the check fails or takes longer than 30 seconds. The client is told which of these
  it was. If nothing could be established, the MCP tab shows where and why, with the server's own
  words if there were any.
  - **The login can write:** it has a permission, role or ownership beyond reading, connecting and
    viewing definitions or state, on the server or in any database it can open. On Azure SQL
    Database only the connection's own database is asked. Kvero knows the permissions that only
    read; any other counts as writing. Membership in a fixed role that writes, such as
    `db_datawriter`, is enough, whatever is denied beside it. A permission granted on a table,
    column or schema does not count when a `DENY` takes it back.
  - **It cannot be established:** the login may have rights that Kvero is not shown. That holds for
    - a Windows login that SQL Server lists any Windows group for. Windows puts every user in
      some, so expect this for most;
    - a login denied `VIEW DEFINITION` on anything, or reading the system catalog
      (`db_denydatareader`);
    - a login without `VIEW ANY DATABASE`, as shared hosts often have it: a database that is not
      shown can still let it in, so that the one it uses is read-only is not enough;
    - a user of a contained database that has no login;
    - a connection to `master` on Azure SQL Database.
  - **An Entra login is yours to decide:** how rights through its groups show is not documented, so
    no Microsoft Entra login is ever shown to only read. When the check finds nothing that writes, and
    the groups are all that is open, a request runs if you approved it on its card or edited it
    there. The card says that the login may be able to write, and there are no grants. The checks of
    the statement hold as anywhere: what Kvero recognizes as a write is refused before it gets a
    card. What is left is a side effect it does not recognize, such as that of a function of your
    own, with a right the login has through a group. This holds for every SQL database the Azure
    view lists, and for SQL databases in Fabric, which have no other logins. An Entra login that is
    found to write, such as the server's Entra admin, or that one of the points above applies to, is
    refused.
  - **What the check leaves out:** `tempdb`; a database the login cannot open, for example one that
    is offline, being restored or a mirror; `EXECUTE` on a type or an XML schema; and what `public`
    and `guest` may do with SQL Server's own objects, where a permission somebody granted looks
    like the many the server comes with. On Azure SQL Managed Instance it also leaves out who owns
    an endpoint or a Service Broker object.
  - A database that is starting, being recovered or changing its state, or whose only seat is
    taken, may open a moment later, so the request is refused; send it again.
  - A permission granted after the check is not noticed before the next request: all batches of the
    request under way can use it.
  - The check is tested with SQL logins on SQL Server 2017, 2019, 2022 and 2025. What it asks of
    Azure SQL Database, Managed Instance, older servers and Windows or Entra logins follows
    Microsoft's documentation and has not been tried on real ones.
  - Best is a SQL login with `db_datareader` in the databases it needs, and `SHOWPLAN` for `explain`.
    An Entra login needs the same rights.
- MCP tabs never prompt to approve pre-connect scripts; if a connection or its SSH profile uses a
  `before` script that has not been approved yet, the MCP connect fails until you open and approve
  it once in Kvero (see [`scripts.md`](scripts.md)). The same holds for an Azure CLI named in
  `settings.toml` (see [`configuration.md`](configuration.md#settingstoml)).
- Nor do they prompt when a login goes to another server than it was given for (see
  [`configuration.md`](configuration.md#when-a-login-goes-to-another-server)): the MCP connect fails
  until you open the connection once in Kvero.

You see the full result rows in the grid, while the MCP client receives only:
- Column names and types
- Row counts (unless `mcp_counts = false`)
- Whether more rows exist (unless `mcp_counts = false`)
- Coarse execution duration
- Outcome status

An answer follows the connection's MCP settings as they are when it is sent: what you tighten while
a request is under way applies to its whole answer, and what you loosen adds nothing to a run or
plan you had approved before.

Errors return only the server error code, error position, and Kvero's own message, not raw server
error text. Server messages are returned only as a count. Query history tags MCP runs and records
the SQL of rejected requests.

## Azure Monitor Logs (KQL)

On `azure-logs` connections, MCP clients write KQL using the same tools, with the following
differences:

- **`check_sql`** validates the query using `getschema` over a 1-minute time range without executing
  it. Syntax and semantic errors return the KQL error code (`SYN0002`, `SEM0100`), position in the
  client's text, and Kvero's own message.
- **`describe`** returns table columns and types from workspace or App Insights metadata.
- **`explain`** is not supported (Azure Monitor Logs has no query plans).
- **Timespan handling:** `propose` and `run` accept an optional `timespan` (`P1D`, `PT1H`, `query`
  for "Set in query", or an ISO 8601 `start/end` pair). If omitted, `run` uses the MCP tab's
  current range (new MCP tabs inherit the profile's default), except for a query that filters on
  its own time (a `where` on `TimeGenerated` or `timestamp`), which runs with none, as in the
  editor; a `timespan` the client names for `run` is always sent, and for `propose` becomes the
  new tab's range. The approval card shows the range and whether the client requested it, or "set
  in query" and the column the query filters on. Run responses return the resolved `start/end`
  range (or `query`) and omit `rolled_back` since KQL is read-only.

### KQL validation rules

Both `run` and `propose` enforce strict fail-closed checks so data values cannot leak through
dynamically generated column names or external calls:

- **Single query per call:** Multi-block text (separated by blank lines) and multi-statement
  queries (separated by `;` outside brackets) are rejected. Allowed leading declarations are
  `let x = ...`, `set option = value`, `declare query_parameters (...)`, `declare pattern P`,
  `alias database d = ...`, and `restrict access to (...)`. (For example,
  `let pattern = ...; pattern;` counts as two queries and is rejected.)
- **Disallowed operators and commands:**
  - `fork` and `facet` (branches cannot be statically validated)
  - Management commands (starting with `.`), `externaldata`, and `inline_external_table`
  - Cross-resource functions: `workspace()`, `app()`, `resource()`, `adx()`, `arg()`, `cluster()`,
    and `database()`, including bracketed forms (`['database'](...)`, `[@'database'](...)`)
  - Wildcard `union`, `search`, and `find` (`union *`, `find in (App*)`), as well as `search` or
    `find` without `in (...)`, which also read views (`KQL_WILDCARD`)
- **Unknown operators:** A word after a `|` that Kvero does not know is left to the server, so a
  typo such as `| sumarize count()` comes back as the server's syntax error (`SYN0002`) with its
  position. Function calls after such a word are checked as everywhere else. With a query in its
  parentheses (`| jion (T | take 1) on Id`) the text is rejected (`KQL_OPERATOR`), as Kvero cannot
  tell what an operator it does not know would read there.
- **`evaluate` plugin allowlist (`KQL_PLUGIN`):** Only plugins whose output columns are fixed,
  derived from input columns, or named in the query are allowed: `narrow`, `dcount_intersect`,
  `rows_near`, `schema_merge`, `autocluster`, `basket`, `diffpatterns`, `diffpatterns_text`,
  `ipv4_lookup`, `ipv6_lookup`, `geo_line_lookup`, `geo_polygon_lookup`, and user analytics plugins
  (`active_users_count`, `activity_counts_metrics`, `activity_engagement`, `activity_metrics`,
  `new_activity_metrics`, `funnel_sequence_completion`, `sequence_detect`, `session_count`,
  `sliding_window_counts`). Plugins such as `pivot` and `bag_unpack` (which name columns from data
  values) and `request`, `ai_*`, `python`, and `r` (which make outbound calls) are rejected.
- **Functions and views (`KQL_FUNCTION`):** Only built-in KQL functions and query-local `let`
  functions are allowed. Saved functions and views (including keyword-named ones like `with()`), as
  well as `table()`, `materialized_view()`, `external_table()`, and `graph()`, are rejected because
  their definitions could derive column names from data values (or leak values via patterns like
  `project-keep ['hun*']`).
- **Table verification (`KQL_NOT_A_TABLE`, `KQL_TABLES_UNREAD`):** Every table name referenced at
  the start of a query or in `union`, `join`, `lookup`, `in (...)`, or `toscalar(...)` must exist
  in the target's metadata or be defined in the query itself (for example, `PivotF | count` is
  rejected if `PivotF` is a saved function). If metadata cannot be fetched, the request is rejected.
- **Column metadata filtering:** A column name is returned to the client only if it belongs to the
  target schema, appears explicitly in the client's query, is predicted by query shape (same logic
  as completion), or is generated by an allowed plugin; any other column name is replaced with
  `(withheld)`. Column types must be standard KQL type names, otherwise `(withheld)`.
