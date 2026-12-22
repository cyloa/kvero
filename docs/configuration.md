# Configuration

All configuration files are plain TOML and can be edited by hand. Kvero reloads `connections.toml`
automatically when the window regains focus after the file changes. Only a change that would let an MCP
client do more waits for your confirmation (see [`mcp.md`](mcp.md#when-connectionstoml-changes-outside-kvero)).

Problems in `connections.toml`, `settings.toml` and `colors.toml` show in the window when Kvero
starts or reads the file again: a notice names the file and the first problem, and **Messages**
lists them all, also under the messages of the next query. The rest of the file still applies. A
file that cannot be read at all is shown the same way, with the line it goes wrong at but not that
line's text, which could hold a password.

See [File locations](#file-locations) below for where config and state files live on Linux and
Windows.

## `connections.toml`

```toml
# Optional pre-connect script (see scripts.md)
# [script.azure-fw]
# run = ["~/.local/bin/allow-my-ip"]
# timeout = 30                  # seconds (default 30, max 600)
# when = "first"                # first (default) | always

[ssh.acme-jump]
host = "jump.acme.example"      # hostname or alias from ~/.ssh/config
user = "andreas"
port = 2222
auth = "key"                    # agent (default) | key | password
key  = "~/.ssh/id_ed25519"
# jump = "other-profile"        # ProxyJump through another SSH profile
# via  = "system"               # use system `ssh -W` instead (see ssh.md)
# before = "azure-fw"           # pre-connect script name (see scripts.md)

[[connection]]
id = "k3f9q2"                   # stable ID used to key saved passwords, so renaming is safe
name = "ACME ERP prod"
group = "ACME"
env = "prod"                    # prod | staging | dev (tab color; prod prompts before writes)
engine = "mssql"                # postgres | mssql | mysql | sqlite | azure-logs (see below)
ssh = "acme-jump"
# before = "azure-fw"           # pre-connect script name (see scripts.md)
host = "10.0.4.12"              # reachable from the SSH host
port = 1435
database = "erp"
user = "report"
# auth = "windows"              # SQL Server on Windows only: sign in as current Windows user
                                # (no user or password); default is "sql"
# auth = "entra-cli"            # Azure SQL: get a Microsoft Entra ID token from the Azure CLI
                                # for the signed-in `az login` account (no user or password);
                                # host must be the server name (*.database.windows.net), not an IP
# auth = "entra-token"          # Azure SQL: paste an Entra ID token on connect (kept in memory
                                # until expiry, never written to disk)
# tenant = "contoso.onmicrosoft.com"  # entra-cli: target tenant (defaults to az's current tenant)
# account = "ann@contoso.com"   # entra-cli: reject tokens belonging to any other account
# subscription = "2222..."      # entra-cli: ask az by this subscription's ID, so by the account and
                                # tenant az keeps for it ("Save as connection…" writes it)
# tls = "prefer"                # off | prefer | require | verify (default: verify, or prefer behind SSH;
                                # always verify for Entra ID logins); only verify checks the
                                # server's certificate, see "TLS modes and certificates"
# tls_ca = "~/certs/acme-ca.pem"  # with verify: trust only the CA certificates in this file
# tls_legacy = true             # SQL Server only: allow outdated TLS via OpenSSL (only in a
                                # build with the legacy-tls feature; see install.md)
# instance = "SALES"            # SQL Server only: named instance (host\SALES); without a port,
                                # resolved via SQL Server Browser (not supported behind SSH)
# read_only = true              # open PostgreSQL and MySQL sessions read-only
# mcp = "schema"                # off (default) | schema | run (see mcp.md)
# mcp_schemas = ["dbo"]         # restrict MCP visibility to these schemas (databases on MySQL)
# mcp_details = false           # expose defaults, checks, enum values, comments, and view bodies
# mcp_counts = true             # include row counts in MCP run results

[[connection]]
id = "a1b2c3"
name = "Scratch file"
engine = "sqlite"
database = "~/data/scratch.sqlite"
```

### Environment

`env` colors the connection, and `prod` makes Kvero
[ask before anything but a read](keys.md#questions-before-a-run). In the form for a new connection,
the environment is set to prod while the name, group, or host has the word `prod`, `production`, or
`live` in it (`ERP PROD`, `db.live.example.com`, `prod2`), or a word that ends in `prod`
(`erpprod01`), but not for `pre-prod` or `nonprod`. The form says why, and an environment you choose
yourself, **None** included, is left alone. Opening a saved connection never changes its environment.
A duplicate keeps the environment it was copied with; without one, the name you give it can set it.

### Passwords and keyring

Passwords are never written to `connections.toml`:

- **Linux:** Stored in the Secret Service keyring under `kvero/<id>`.
- **Windows:** Stored in Windows Credential Manager as generic credentials named
  `<kind>@kvero/<owner>` (for example, `database-password@kvero/k3f9q2`). Secrets are limited to
  1,280 UTF-16 characters by Credential Manager; longer values stay in memory for the session only.
- **No keyring:** If no keyring service is available (or `KVERO_KEYRING=off` is set), Kvero prompts
  once per session and keeps secrets in memory.

### When a login goes to another server

`connections.toml` may come from a synced folder, so a change in it is not taken as your word on
where a saved password may go. Kvero records what each one was given for: engine, host, port or
instance, user, TLS mode and `tls_ca`, and the SSH hosts on the way. For an SSH password it is the
profile's host, port and user, and its jump hosts.

- When the file names something else, the saved password is not sent. The password question comes
  instead and names the old and the new server. With **Remember** ticked, your answer replaces the
  saved password; without it, it holds until Kvero closes.
- A stricter TLS mode alone (such as `prefer` to `verify`) asks nothing.
- What you change in Kvero's own forms is your word: the saved password goes along.
- Key passphrases are not part of this, as they never leave your computer.
- A Windows login (`auth = "windows"`) has no saved password, but signs you in to whatever server
  is named. It follows the same rules: Kvero asks once before it goes to another server.
- An Entra ID token has rules of its own (see
  [Entra ID notes](#entra-id-notes-azure-sql)).

The first start of a version with this check takes the servers in `connections.toml` at that time as
the ones your saved passwords and Windows logins are for.

### TLS modes and certificates

| `tls` | Encrypted | Certificate checked |
| --- | --- | --- |
| `off` | no (SQL Server still encrypts the login message) | no |
| `prefer` | when the server offers TLS, otherwise not | no |
| `require` | always; without TLS the connection fails | no |
| `verify` | always | yes: a trusted CA signed it, and it is for `host` |

Only `verify` protects against someone in the network path. With `prefer` and `require`, whoever
poses as the server can take the login and read or change the data, although the connection is
encrypted. Behind an SSH host, the tunnel protects the way to that host, not the way from there to
the database.

With `verify`, the trusted CA certificates come from one place, the first of these that has any.
They are not added together:

1. `tls_ca`, if set. No other certificate is trusted then, and a file that cannot be read or holds
   no CA certificate is an error.
2. `$SSL_CERT_FILE`, if set.
3. The system's: its CA bundle on Linux, the certificate store on Windows.
4. Without any of these, a list built into Kvero (Mozilla's).

So `$SSL_CERT_FILE` replaces the system's certificates. A file with only a private CA in it makes
servers with a certificate from a public CA fail; for one server with a private CA, use `tls_ca`.

### Entra ID notes (Azure SQL)

Entra ID logins fetch a token before opening a network connection, so **Test** shows a "Sign-in
token" stage first. If `az` is not signed in, Kvero prompts you to run `az login` (with `--tenant`
if the connection specifies one). Tokens from `az` are cached in memory until shortly before they
expire, so multiple connections in the same tenant only invoke `az` once.

A token opens every Azure SQL database your account may open, so it goes without a question only to
Azure SQL's own servers: hosts under `database.windows.net`, `database.usgovcloudapi.net`, and
`database.chinacloudapi.cn`, checked against the certificates your computer trusts. For any other
host, and for a connection with a `tls_ca` of its own, Kvero asks once per connection and host
before it runs `az`. A pasted token (`auth = "entra-token"`) is asked for again when the connection
names another host that is not Azure SQL's.

Servers in Azure China (`*.database.chinacloudapi.cn`) and Azure Government
(`*.database.usgovcloudapi.net`) are recognized by their hostname. See
[Azure clouds other than global Azure](#azure-clouds-other-than-global-azure) for how `az` is signed
in to them alongside global Azure.

Most Entra ID users only exist in a specific database, so set `database` explicitly; otherwise the
login defaults to `master` and is rejected. For paused serverless Azure SQL databases (with any auth
method), the first login fails after ~15 seconds with a waking-up error; wait about a minute and
try again.

## Azure Monitor Logs

An `azure-logs` connection queries Application Insights or a Log Analytics workspace using KQL over
the Azure Monitor query API. It does not use `host`, `port`, `database`, `user`, or `password`; it
targets a resource by ID and authenticates via the Azure CLI.

```toml
[[connection]]
id = "k3m9tq"
name = "Shop telemetry"
engine = "azure-logs"
app_id = "6d1c..."              # Application Insights Application ID (classic tables)
# workspace = "a9f2..."         # Log Analytics Workspace ID (workspace tables); set one or the other
# cloud = "china"               # the Azure cloud: "global" (the default) or "china" (Azure in China)
auth = "entra-cli"              # only supported option, and the default
# tenant = "contoso.onmicrosoft.com"  # passed to az via --tenant
# account = "someone@contoso.com"     # reject tokens for any other account
# subscription = "2222..."            # ask az by this subscription's ID (see the Azure view)
timespan = "P1D"                # default time range for new tabs, or "query" for "Set in query"
wait = 180                      # server-side timeout in seconds (max 600)
env = "prod"
# ssh = "contoso-jump"          # optional: tunnel HTTPS traffic through an SSH profile
# endpoint = "https://..."      # optional: override API host (see restrictions below)
# tls_ca = "~/ca.pem"           # optional: custom CA cert (useful with a local test endpoint)
```

- **Target ID:** Find an Application Insights Application ID on its "API Access" page in the Azure
  portal, or via `az monitor app-insights component show --app <name> -g <group> --query appId`. It
  exposes classic table names (`requests`, `traces`, `customDimensions`). Find a Log Analytics
  Workspace ID on its "Overview" page; it exposes all workspace tables (`AppRequests`, `AppTraces`,
  VM/container tables, and custom `_CL` tables).
- **Permissions:** The signed-in account needs **Log Analytics Reader** on the workspace, and
  **Reader** on the Application Insights resource for App Insights targets. Newly assigned roles can
  take up to an hour to take effect in Azure.
- **Authentication:** Uses `az login` via the `[azure] cli` setting below (the same flow as Entra ID
  for Azure SQL). API keys are not supported.
- **`cloud`:** The Azure cloud the target is in. `global` (the default) queries
  `api.applicationinsights.io` or `api.loganalytics.azure.com`. `china` queries Azure in China
  (operated by 21Vianet) at `api.applicationinsights.azure.cn` or `api.loganalytics.azure.cn`, with
  tokens for those APIs; `az` is signed in to it separately, see
  [Azure clouds other than global Azure](#azure-clouds-other-than-global-azure). Azure Government
  is not supported for Azure Monitor Logs.
- **`timespan`:** Default range for new tabs: an ISO 8601 duration (`PT30M`, `PT4H`, `P1D`, `P7D`),
  a `start/end` pair, or `query` (omit the API timespan so the query's own `where` clause controls
  it). Defaults to `P1D`. All times are UTC. Each tab can override its range from the toolbar above
  the editor, the status bar, or `Ctrl+Shift+D` (presets, "Set in query", or "Custom..."). Tab
  ranges are saved with the session, and loading a query from history restores its original range
  (unless the query set its own times; see below).
- **Queries that filter on time:** As in the Azure portal, a query block whose `where` (or
  `filter`) compares `TimeGenerated` or `timestamp` with `>`, `>=`, `<`, `<=`, `==`, `between`
  or `!between` runs as "Set in query" whatever the tab's range, since Azure would otherwise apply
  the tab's range on top of the query's own filter (`where timestamp > ago(7d)` under "Last 24
  hours" would return one day). This counts in `let` statements and subqueries too, not in strings
  or comments. While such a block is under the cursor, the toolbar shows "Set in query" in grey with
  the column it filters on and the range you chose; picking a range still sets the tab's range,
  which applies again once the filter is gone. Run all and a selection of several blocks decide
  block by block; where only some blocks filter on time, the toolbar keeps your range and says how
  many go without it. History lists such runs as "set in query", and loading one keeps the tab's
  range as it is. The chart's `Alt+Enter` always sends the zoomed range.
- **`wait`:** Server-side timeout in seconds (default `180`, maximum `600`, matching Azure's cap).
- **`endpoint`:** Overrides the API host. Because the bearer token is sent with every request, only
  the Azure Monitor query API hosts of the profile's `cloud` (global: `api.loganalytics.azure.com`,
  `api.loganalytics.io`, `api.applicationinsights.io`; china: `api.loganalytics.azure.cn`,
  `api.applicationinsights.azure.cn`) or loopback addresses (`localhost`, `127.0.0.1`, `::1`, for
  local testing) are allowed, with any port and path. Other hosts, including the other cloud's API,
  are rejected. So is a loopback address together with `ssh`: behind the SSH host it is that host's
  own, and whatever listens there would get the token.
- **HTTP proxy:** Connections without `ssh` honor `HTTPS_PROXY` (for `http://` proxies, including
  `user:password@`) and `NO_PROXY` (`*`, hostnames/subdomains, IP addresses, CIDR ranges like
  `10.0.0.0/8`, with optional `:port`), following `curl` rules. Both variables are read at startup.
- **Connection form:** Shows a "Target" selector and ID field instead of host/port, plus time range
  and timeout fields. The Azure cloud, account and tenant are under "Advanced"; `endpoint` and
  `tls_ca` only appear there if already set in the profile. Certificate verification is always enabled.
- **Finding the target:** **Find…** beside the ID field lists the Application Insights resources and
  Log Analytics workspaces the Azure CLI's account can read, by name, kind, resource group,
  subscription ID and location; type to narrow the list. Enter fills in the target, its ID and, if
  the form has none yet, the name; nothing is saved until **Save**, and `Esc` goes back to the form
  unchanged. The list comes from Azure Resource Graph, with a token `az` gets for Azure Resource
  Manager (`https://management.azure.com/`, or `https://management.chinacloudapi.cn` for
  `cloud = "china"`) using the form's tenant and account. That token is sent only to the cloud's
  Resource Manager, through the profile's `ssh` host or proxy like queries; only a profile without
  `ssh` sends it to a loopback `endpoint` instead, for local testing. Resource Graph lists only
  resources the account has at least **Reader** on, up to 5,000 (the list says when it was cut).
  If it finds nothing, the ID can still be typed.
- **Testing:** **Test** acquires the token, connects (directly or over SSH), runs `print 1`, and
  reports the signed-in account, tenant, and target.
- **Schema tree:** For workspaces, tables that ingested data in the last 30 days are listed first
  under "Tables with data", ordered by size in MB (fetched from the `Usage` table; refresh with
  `F5`), with the full list under "All tables". Application Insights targets list their tables
  directly without querying `Usage`. A table's context menu offers **Latest 100 rows**
  (`T | top 100 by TimeGenerated desc`, by the time column the metadata names for the table), or
  **First 100 rows** (`T | take 100`) for a table without one. Hovering a table or column shows the
  description the metadata gives for it.
- **Errors:** Syntax errors are marked in the editor where the server says. A semantic error such
  as `SEM0100` (a name that could not be resolved) has no position: Kvero marks the name it quotes
  in the block that ran (inside the operator the message names, never in a string or comment), and
  Messages shows its line and column. Once the schema is loaded, a line after the error names what
  was probably meant when one name is clearly closest: a column or table differing in case or by a
  typo (`Did you mean TimeGenerated?`), or, for an App Insights classic name on a workspace
  (`requests`, `timestamp`, `customDimensions`), the workspace's name (`AppRequests`,
  `TimeGenerated`, `Properties`), and the reverse on an App Insights target. Then the editor's menu
  and the tab's (`Shift+F10` or the Menu key, outside the sidebar) and the messages' context menu
  (right-click) start with **Rewrite the block in this workspace's names** (or this App Insights
  resource's): table and column names are replaced by their tokens, never inside strings or
  comments, columns according to the block's tables, leaving names the block assigns itself. It is
  one edit that `Ctrl+Z` undoes, and the query is not run. The entry is gone once the text changes.
- **MCP:** Clients write KQL; see [`mcp.md`](mcp.md) for restrictions and timespan handling.

### Azure clouds other than global Azure

The Azure CLI is signed in to one cloud at a time per configuration folder. So that global Azure and
another cloud work side by side, Kvero runs `az` for global Azure as you have it set up (`~/.azure`,
or your `AZURE_CONFIG_DIR`), and for every other cloud (Azure China for Azure Monitor Logs and Azure
SQL, Azure Government for Azure SQL) in a folder of its own for that cloud:
`azure-cli/AzureChinaCloud` or `azure-cli/AzureUSGovernment` in Kvero's state folder
(`~/.local/state/kvero` on Linux; `kvero\state` in the local application data folder on Windows).
Kvero creates the folder, private to you, with a configuration that names its cloud, and sets
`AZURE_CONFIG_DIR` and `AZURE_CLOUD_NAME` when it runs `az` there.

Sign in to that cloud once with `az login` run with `AZURE_CONFIG_DIR` set to the folder; the error
on the "Sign-in token" stage gives the full path. For example on Linux:

```sh
AZURE_CONFIG_DIR=~/.local/state/kvero/azure-cli/AzureChinaCloud az login
```

and in PowerShell:

```powershell
$env:AZURE_CONFIG_DIR = "$env:LOCALAPPDATA\kvero\state\azure-cli\AzureChinaCloud"; az login
```

Your own `az` commands for global Azure are unaffected. The state folder is among the folders
`kvero mcp --print-config` hides from an MCP client's sandbox, so these sign-ins are hidden too.

## The Azure view (`[azure]`)

The [Azure view](azure.md) keeps its settings in `connections.toml`, next to the profiles, in
`[azure.global]` and the tables under it. The view shows global Azure only; a resource in another
cloud can still be a profile (`cloud`). **Use the Azure CLI** writes the table, and the view's
menus write the rest; you can also edit them by hand. Without the table, Kvero does not run `az`
for the view.

```toml
[azure.global]
# refresh_after = 60            # minutes until a shown view lists again (default 60; 0 = by hand only)
# env = "dev"                   # for everything listed, unless set further down
# mcp = "schema"                # off (default) | schema | run, for everything listed
# mcp_tenants = ["1111…"]       # the tenants `mcp` here holds for (the menu writes it)
# timespan = "P1D"              # App Insights and workspaces: as on an azure-logs profile
# wait = 180
# ssh = "contoso-jump"          # SQL only: through this SSH profile
# before = "contoso-firewall"   # SQL only: run this pre-connect script first

[azure.global.tenant.11111111-1111-4111-8111-111111111111]
env = "dev"

[azure.global.subscription.22222222-2222-4222-8222-222222222222]
env = "prod"
mcp = "off"
# hide = true                   # leave it out of the tree, the switcher and MCP

# An App Insights resource by its Application ID, or a workspace by its Workspace ID.
[azure.global.resource.6d1c0000-0000-4000-8000-000000000000]
name = "shop-ai"                # the name it was listed with, for you to read
mcp = "run"
mcp_counts = false

# A SQL server or managed instance by its host, and one database after a `/`.
[azure.global.resource."shop-sql.database.windows.net"]
tenant = "33333333-3333-4333-8333-333333333333"
ssh = "contoso-jump"

[azure.global.resource."shop-sql.database.windows.net/orders"]
tenant = "33333333-3333-4333-8333-333333333333"
mcp = "schema"
mcp_schemas = ["sales"]
```

- What is listed takes the closest setting: its own table, its server's, its subscription's,
  its tenant's, then the view's.
- A table keyed by a host must name its `tenant`, and applies only to a server listed in that
  tenant: a deleted server's name can be taken by someone else, and its settings must not
  follow the name. A host table without `tenant` is reported as a problem and applies to
  nothing, and the menus do not write into it until you add the tenant. In a table they make,
  the menus write the tenant for you.
- `mcp_schemas` is not inherited. It counts in the table of an App Insights resource, a
  workspace, a database or a managed instance. A SQL server's databases do not take it from the
  server's table, which is warned about.
- `mcp` on the view holds for the tenants in `mcp_tenants`; a tenant listed later starts with
  MCP off. A hand-written `mcp` without `mcp_tenants` holds for every tenant.
- A value that cannot be read is reported at its field, and what is listed under that table is
  closed to MCP, so a typo never inherits a more open level from above. The table's other values
  still hold. A key that a table cannot take (such as `timespan` on a server, or `ssh` on an App
  Insights resource) is warned about.
- `hide = true` holds for everything under the table: `hide = false` further down does not show a
  row again.
- Two tables whose keys differ only in case are one thing's. The second is reported and ignored,
  and what is listed under them is closed to MCP until you remove one.
- `ssh` and `before` name an SSH profile and a script of this file, as on a profile. Renaming
  either in Kvero renames it here too.
- The view's look (which view is up, the grouping, the kinds shown, the rows opened) is kept in
  the session, not here.

## `settings.toml`

Open the settings with `Ctrl+,` or the gear at the bottom of the activity bar. **Save** writes only
the values you changed to this file and keeps everything else in it, including comments and unknown
keys. Changes apply immediately, with these exceptions:

- `row_page`, `memory_budget_mb` and `paused_timeout_minutes` apply from the next run, in open
  tabs too.
- `keepalive_seconds` and `crash_dumps` apply after a restart.

An invalid value in the file is reported under its field, and saving replaces it with the value the
field shows. If the file has a syntax error, Kvero reports it and does not open or overwrite the
file until it is fixed.

You can also edit the file by hand. Kvero reads it at startup and when you save the settings.
Every option has a default; the file can be omitted. Out-of-range or invalid values fall back to
their defaults, which the window says at the start.

```toml
[font]
ui = "Liberation Sans"          # defaults to system sans/monospace fonts when omitted
mono = "JetBrains Mono"
ui_size = 9.75                  # points (6 to 72; 9.75 pt = 13 px body text; UI scales from ui_size)
editor_size = 9.75              # points (6 to 72)
grid_size = 9.75                # points (6 to 72)

[results]
row_page = 1000                 # rows loaded before pausing (10 to 1,000,000)
memory_budget_mb = 256          # max memory per result set in MB (16 to 65,536), and for closed tabs' results together
cell_viewer_mb = 32             # max value size shown in full in the cell viewer in MB (1 to 1,024)
paused_timeout_minutes = 10     # cancel paused results after N minutes (0 to 1,440; 0 = never)

[ssh]
keepalive_seconds = 30          # keepalive interval in seconds (0 to 3,600; 0 disables keepalives)

[debug]
crash_dumps = false             # set true to allow core dumps of the window and --exec (note: memory holds rows and passwords)

[azure]
cli = "~/.local/bin/az"         # path to Azure CLI for entra-cli logins and the Azure view (defaults to `az` on PATH)
view = true                     # the Azure view in the activity bar; false hides it, and the bar with it
```

`cli` names a program that Kvero runs on this computer, so it needs your approval: Kvero shows the
program and asks before it runs for the first time, and again when the setting names another one.
Without the setting, `az` on `PATH` runs without a question. The approval is kept in
`trusted-scripts` (see [File locations](#file-locations)), like those of
[pre-connect scripts](scripts.md#trust-prompts-and-mcp). MCP tabs never ask: they fail until you
have opened a connection that needs `az` in the window and approved it.

To share profiles between machines, put only `connections.toml` in the synced folder (it can be a
symbolic link there), not the whole config folder: `settings.toml` is for this machine, and anyone
who can change it can name a program in it.

The environment variables `KVERO_FONT` and `KVERO_MONO_FONT` override `ui` and `mono`, which is
useful for trying out a font.

`[azure]` here and the `[azure.<cloud>]` tables of `connections.toml` are not the same: this one
holds how Kvero runs on this machine, those hold the Azure view's settings, which a synced
`connections.toml` takes along.

## Colors (`colors.toml`)

Colors are loaded from `colors.toml` in the config directory if present, otherwise from the active
Omarchy theme (`~/.local/state/omarchy/current/theme/colors.toml`), falling back to built-in
defaults (Omarchy's Catppuccin palette). Theme changes reload live while Kvero is running. A color
in your own `colors.toml` that is not 6-digit hex keeps its built-in default, which the window says.

A theme provides a base palette in 6-digit hex; all other UI surfaces, borders, and text colors are
derived automatically (`crates/ui/src/theme.rs`) to preserve contrast in both light and dark themes:

```toml
background = "#1e1e2e"
foreground = "#cdd6f4"
accent     = "#89b4fa"
red        = "#f38ba8"          # color1..color6 aliases are also accepted
green      = "#a6e3a1"
yellow     = "#f9e2af"
blue       = "#89b4fa"
magenta    = "#cba6f7"
cyan       = "#94e2d5"
```

## File locations

On Linux, Kvero uses XDG directories with `0600` file permissions (`0700` for directories). On
Windows, it uses AppData directories with protected user-only DACLs. Setting `XDG_CONFIG_HOME`,
`XDG_STATE_HOME`, `XDG_CACHE_HOME`, or `XDG_RUNTIME_DIR` to an absolute path overrides these on both
platforms.

| Purpose | Linux | Windows |
| --- | --- | --- |
| Config (`connections.toml`, `settings.toml`, `colors.toml`) | `~/.config/kvero/` | `%APPDATA%\kvero\` |
| State (`history.db`, `session`, `trusted-host-keys`, `trusted-scripts`, `mcp-agreed.toml`, `credential-targets`) | `~/.local/state/kvero/` | `%LOCALAPPDATA%\kvero\state\` |
| Cache | `~/.cache/kvero/` | `%LOCALAPPDATA%\kvero\cache\` |
| Runtime (Local scratch DB, MCP control socket) | `$XDG_RUNTIME_DIR/kvero/` (fallback `~/.cache/kvero/run/`) | `%LOCALAPPDATA%\kvero\run\` |

State files:
- `history.db`: query history (retained for 180 days, up to 64 MB). Passwords, keys, and tokens in
  a statement, its comments, and its error are replaced by `'***'`. Where Kvero cannot tell which
  value is the password, it hides every string of the statement.
- `session`: open tabs (SQL text, connection, cursor position, file path), last export settings, and
  the paths of the last 20 files opened or saved (the **Open** dialog lists the latest eight that
  are still there)
- `trusted-host-keys`: hostnames, fingerprints, and trust dates for SSH host keys saved via Kvero
  (if missing or corrupted, only the dates are lost)
- `trusted-scripts`: approved pre-connect scripts per connection or SSH profile (see
  [`scripts.md`](scripts.md)), and the approved Azure CLI of [`settings.toml`](#settingstoml)
- `mcp-agreed.toml`: how far you agreed to open each connection to MCP clients (see
  [`mcp.md`](mcp.md#when-connectionstoml-changes-outside-kvero))
- `credential-targets`: which server each saved password and login was given for (see
  [When a login goes to another server](#when-a-login-goes-to-another-server)); it holds no password
- `azure/global.json`: the Azure view's last listing, so its rows and connections are there at the
  next start (see [`azure.md`](azure.md))
- Runtime files (including the **Local** scratch database) are removed on exit.
