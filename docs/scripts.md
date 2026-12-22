# Pre-connect scripts

Pre-connect scripts let Kvero run a local program before connecting to a database or SSH host (for
example, to add your current IP address to a firewall allow-list or start a local tunnel helper).

## Configuration

Define reusable scripts as `[script.<name>]` tables in `connections.toml` and reference them via
`before` on an SSH profile or a database connection:

```toml
[script.azure-fw]
run = ["~/.local/bin/allow-my-ip", "--resource-group", "prod"]
timeout = 30        # seconds (default 30, max 600)
when = "first"      # "first" (default) | "always"

[ssh.acme-jump]
host = "jump.acme.example"
before = "azure-fw"

[[connection]]
id = "k3f9q2"
name = "ACME ERP prod"
engine = "mssql"
host = "acme.database.windows.net"
database = "erp"
user = "report"
before = "azure-fw"
```

- **`run`**: Command and arguments as a list of strings. Kvero starts the program directly without
  a shell (leading `~` is expanded on the program path only; shell pipes, redirects, and globbing
  are not interpreted unless you explicitly invoke a shell such as `["sh", "-c", "..."]`).
- **`timeout`**: Maximum runtime in seconds (default `30`, clamped to `1..=600`).
- **`when`**:
  - `first` (default): Runs once before the first connection that needs it in the current Kvero
    process, and again only if a connection is later rejected by an allow-list (see below).
  - `always`: Runs before every new database session (or every new SSH session for an SSH profile's
    script).

`before` is supported on `[ssh.<name>]` profiles and on network database connections (PostgreSQL,
SQL Server, MySQL/MariaDB). SQLite and Azure Monitor Logs connections cannot set `before`
directly, though an Azure Monitor Logs connection with an `ssh` profile still runs that SSH
profile's `before` script.

You can also edit scripts in the GUI via **Script...** next to **Before connecting** in the
connection and SSH profile forms. **Browse…** beside its command chooses the program in the system's
file dialog and keeps the arguments; put an argument with spaces in double quotes.

## Execution order and sharing

Before any network step, Kvero runs the scripts for the connection's SSH chain (outermost jump host
first), followed by the connection's own `before` script. If the same script appears more than once
in the chain, it runs only once at its first position.

- **Deduplication:** Concurrent connects that need the same script (such as multiple tabs restoring
  at startup) share a single run rather than launching duplicates.
- **Process cleanup:** Each script runs with empty stdin in its own process group (or Job Object on
  Windows). On timeout, or if every waiting connect cancels, the entire process group is terminated.
- **Failures and output:** A non-zero exit or timeout stops the connection at the **Script** stage
  and shows the last 40 lines of output under the error. Kvero keeps the last 64 KB of output in
  memory (reading for up to 1 second after exit in case a child holds the pipe open). From a
  connection's context menu, you can run **Run `<script>` now** or **Show last output**. Connection
  **Test** also runs the script and reports how long it took.

## Automatic retry on allow-list rejection

If connecting fails in a way that looks like a firewall or allow-list block (unreachable SSH host or
database, SQL Server error `40615`, MySQL error `1130`, or PostgreSQL `pg_hba` rejection), Kvero
re-runs the relevant script(s) once with `KVERO_REASON=retry`, `KVERO_FAILED_STAGE`, and (when
reported by the server) `KVERO_SEEN_ADDRESS`, then retries the connection once.

## Environment variables

Scripts inherit Kvero's environment plus the following variables (variables that do not apply are
cleared so inherited values cannot spoof them; secrets are never passed):

| Variable | Value |
| --- | --- |
| `KVERO_SCRIPT` | Script name (`<name>` from `[script.<name>]`) |
| `KVERO_REASON` | `first`, `always`, `retry`, `test`, or `manual` |
| `KVERO_FOR` | `connection` or `ssh` |
| `KVERO_HOST` | Target host (database host or resolved SSH host) |
| `KVERO_PORT` | Target port (empty if none configured) |
| `KVERO_SSH_PROFILE` | SSH profile name (if applicable) |
| `KVERO_CONNECTION_ID` | Connection `id` (when `KVERO_FOR=connection`, empty for unsaved connections) |
| `KVERO_CONNECTION_NAME` | Connection `name` (when `KVERO_FOR=connection`) |
| `KVERO_ENGINE` | Connection engine (when `KVERO_FOR=connection`) |
| `KVERO_FAILED_STAGE` | On `retry`: `ssh`, `database`, or `login` |
| `KVERO_SEEN_ADDRESS` | On `retry`: client IP address reported by the server, if any |

## Trust prompts and MCP

Because `connections.toml` is reloaded automatically and may live in a synced folder, Kvero asks for
confirmation before running a script for a connection or SSH profile for the first time, and asks
again if the script's `run` command or arguments change.

The question shows the whole command: a long one wraps and scrolls (`↑` `↓` or the wheel). Characters
that would not show in it or in a name (control characters, text direction overrides, zero-width and
unusual spaces) are spelled out, such as `\u{202e}`. Read all of it before you choose **Run**.

Approvals are stored per connection/profile in `trusted-scripts` (under Kvero's state directory; see
[`configuration.md`](configuration.md#file-locations)). Only the command and argument list are
hashed, not the target script file's contents, so editing your script does not re-trigger prompts.
The Azure CLI that `settings.toml` can name is approved the same way (see
[`configuration.md`](configuration.md#settingstoml)).

MCP tabs (the client's `run` and `explain`) never ask about a script and refuse to run an unapproved
one. Open the connection once in Kvero to approve the script before using it via MCP.

A client's `describe` and `check_sql` use the connection's schema session, as the schema tree and
completion do. If that session is not open yet, the request connects it, and Kvero may ask you whether
the script may run. The dialog then says first that a request of an MCP client raised the question,
with the client's name. **Don't run** fails the request.
