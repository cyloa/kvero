# Kvero

A lightweight, keyboard-driven database query tool written in Rust for Linux (Wayland and X11) and
Windows. It supports PostgreSQL, SQL Server, MySQL/MariaDB, SQLite, and Azure Monitor Logs
(Application Insights and Log Analytics via KQL).

The UI is software-rendered on the CPU instead of using a browser engine or heavy GUI toolkit, which
keeps startup time and memory usage low.

## Features

- **SSH tunneling:** Shares one SSH session per profile across all database connections behind it.
  Supports SSH agent, key files, password and keyboard-interactive auth, `ProxyJump`,
  `~/.ssh/config` aliases, and `~/.ssh/known_hosts`, and reports which stage failed on connection
  errors and what to check.
- **Paged results:** Loads the first 1,000 rows and pauses until you scroll near the bottom. Results
  stop at a 256 MB memory limit by default (configurable) and show a notice when capped.
- **Cross-server joins:** Pin results from different servers into a local scratch SQLite database
  (**Local**) and join them with SQL.
- **Slow queries:** Ready queries and charts over SQL Server's Query Store, a page that goes from
  the busy hours to a query's plans on one screen, and ways to find the login, program and computer
  behind a slow query.
- **MCP server:** AI coding assistants can inspect schemas, validate queries, and propose SQL in a
  tab. Running a query requires your approval, and the client only receives metadata (column names,
  types, row counts, and status), not cell values.

## Build & run

```sh
cargo build --release -p kvero
./target/release/kvero                              # launch GUI
./target/release/kvero --exec <connection> '<sql>'  # run headless and print TSV
./target/release/kvero mcp --print-config           # print MCP client config
```

On Linux, runtime dependencies are `libdbus-1` (for the Secret Service keyring and the file dialog),
OpenSSL's `libssl`, and `wl-copy`/`wl-paste` or `xclip` for clipboard access. See
[`docs/install.md`](docs/install.md) for Linux and Windows installation details.

## Configuration

Add a connection with Ctrl+N, or write it into `connections.toml`: config files are plain TOML in
`~/.config/kvero/` (`%APPDATA%\kvero\` on Windows). Example `connections.toml`:

```toml
[ssh.acme-jump]
host = "jump.acme.example"      # hostname or alias from ~/.ssh/config
port = 2222

[[connection]]
id = "k3f9q2"                   # stable ID used to look up saved passwords
name = "ACME ERP prod"
env = "prod"                    # prod | staging | dev (tab color; prod prompts before writes)
engine = "mssql"                # postgres | mssql | mysql | sqlite | azure-logs
ssh = "acme-jump"
host = "10.0.4.12"              # reachable from the SSH host
port = 1435
database = "erp"
user = "report"
```

Passwords are stored in the system keyring, not in `connections.toml`.

## Keybindings

| Key | Action |
| --- | --- |
| F1 | Every action and its key; type what you want to do, or a table's name |
| Shift+F1 | Overview of all keyboard shortcuts |
| Ctrl+, | Settings |
| Ctrl+N | New connection |
| Ctrl+P | Switch connection |
| Ctrl+Enter / Ctrl+Shift+Enter | Run statement under cursor / run entire editor |
| Esc | Close active popup or panel, or cancel running query |
| Ctrl+T / Ctrl+W | New tab / close tab |
| Ctrl+R | Search query history |
| Ctrl+E | Export results |
| Ctrl+Shift+P | Pin results as a Local table |

## Documentation

- [Running](docs/running.md): `--exec`, Windows notes, environment variables
- [Installing](docs/install.md): Linux and Windows setup, runtime dependencies
- [Configuration](docs/configuration.md): connection options, settings, colors, file locations
- [The Azure view](docs/azure.md): App Insights, workspaces and Azure SQL from what `az` is signed in to
- [Query Store](docs/query-store.md): slow queries on SQL Server and Azure SQL, and who ran them
- [Keys, editor, and results](docs/keys.md) · [Charts](docs/charts.md)
- [Export](docs/export.md) · [SSH](docs/ssh.md) · [Pre-connect scripts](docs/scripts.md) · [Local](docs/local.md) · [MCP](docs/mcp.md)
- [Known limits](docs/limits.md) · [Contributing](CONTRIBUTING.md)

## License

MIT. See [`LICENSE`](LICENSE) and [`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md).
