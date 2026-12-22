# Running Kvero

```sh
cargo build --release -p kvero
./target/release/kvero                              # launch GUI
./target/release/kvero --exec <connection> '<sql>'  # run headless and print TSV
./target/release/kvero --exec <connection> -        # read SQL from stdin
./target/release/kvero mcp                          # start stdio MCP server (invoked by client)
./target/release/kvero mcp --print-config           # print MCP client config
./target/release/kvero mcp --check-sandbox          # check what a sandboxed shell can reach
```

## Headless mode (`--exec`)

`<connection>` can be a connection's `name` or `id` from `connections.toml`, or `local`.

`--exec` writes result sets as TSV to stdout (`NULL` for SQL NULLs, backslash-escaped special
characters, and a blank line between result sets) and prints messages and errors to stderr (after a
failed connect also what to check).

Text from a server or a config file cannot send commands to the terminal. When stdout is a terminal,
control characters in values and column names are escaped too (`\u{1b}` for Esc); piped or redirected
output has them as they are. Questions, messages, and errors on stderr always show control
characters, text direction overrides, and invisible characters this way.

Exit codes:
- `0`: query succeeded
- `1`: connection or server error
- `2`: usage or configuration error

`--exec` runs the SQL as given: it does not ask before a write on a `prod` connection or before a
`DELETE` or `UPDATE` without a `WHERE`, as the window does.

Interactive prompts (passwords, SSH passphrases, pasted Entra ID tokens, unknown SSH host keys,
legacy TLS confirmation, unapproved pre-connect scripts, an unapproved Azure CLI named in
`settings.toml`, and logins that go to
[another server](configuration.md#when-a-login-goes-to-another-server)) are asked on the terminal.
Without a terminal, prompts are declined and the run fails. Press `Ctrl+C` to cancel a prompt.

When an SSH server asks questions of its own (keyboard-interactive login), Kvero first says which
server asks, and every line from it starts with `(user@host)`. A question without that is Kvero's.

`kvero --exec` refuses to run inside Claude Code (when `CLAUDECODE` is set, exiting with `2`) so
query results cannot leak into the model's context; AI assistants should use the MCP server instead
(see [`mcp.md`](mcp.md)).

## Windows notes

On Windows, `kvero.exe` is built as a GUI subsystem binary, so launching the app does not open a
console window. `--exec` and `mcp --print-config` / `--check-sandbox` attach to and write to the
terminal they were started from.

Because `cmd` and PowerShell do not wait for GUI subsystem binaries by default, redirect or pipe
the output, or run `start /wait /b kvero --exec ...` in `cmd` if you need the prompt to wait and
`%ERRORLEVEL%` to reflect the exit code.

## Environment variables

| Variable | Effect |
| --- | --- |
| `KVERO_KEYRING=off` | Disable system keyring access in both GUI and `--exec` modes |
| `KVERO_GLOBAL_KNOWN_HOSTS` | `PATH`-style list of system `known_hosts` files (empty disables them; see [`ssh.md`](ssh.md)) |
| `HTTPS_PROXY`, `NO_PROXY` | HTTP proxy settings for direct Azure Monitor Logs connections (read at startup) |
| `SSL_CERT_FILE` | PEM file of the CA certificates to trust instead of the system's when a server's TLS certificate is checked; a connection's `tls_ca` replaces both (see [`configuration.md`](configuration.md#tls-modes-and-certificates)) |
| `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR` | Override default config, state, cache, and runtime directories on both Linux and Windows (must be absolute paths) |

For installation steps and Linux runtime dependencies, see [`install.md`](install.md).
