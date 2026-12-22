# SSH

Each SSH profile (configured under `[ssh.<name>]` in `connections.toml`; see
[`configuration.md`](configuration.md)) opens a single shared session on first use for all database
connections that reference it. Keepalives run every 30 seconds by default, and the session closes
after its last connection ends. If a session drops, affected tabs are marked disconnected; the next
query reconnects automatically (never mid-batch) and notifies you that any temporary tables, session
`SET` options, or open transactions from the previous session are lost.

PostgreSQL and SQL Server connect directly over the SSH channel without opening a local TCP port.
Connection errors report which stage failed: pre-connect script, DNS lookup, TCP to the SSH host,
host key check, SSH login, channel open to `host:port` (including the SSH server's reason), TLS
handshake, or database login.

Where the cause is known, a sentence under the error says what to check: a port nothing listens on,
a server that does not answer, a name that is not found, a TLS certificate, a wrong login, or an
unknown database. Behind an SSH host it speaks of that host's side, where the connection to the
database starts.

If an SSH profile sets `before = "<script>"`, Kvero runs that script before opening the session
(for `ProxyJump` chains, outermost jump host first). See [`scripts.md`](scripts.md).

## Authentication

Kvero supports:
- **SSH agent:** Uses `$SSH_AUTH_SOCK` on Linux and Windows. On Windows, when `SSH_AUTH_SOCK` is
  unset, Kvero automatically connects to the Windows OpenSSH agent named pipe. Setting
  `SSH_AUTH_SOCK=""` disables agent access.
- **Key files:** Type the key's path in the SSH profile form, or choose it with **Browse…**, which
  starts in `~/.ssh`. Passphrase is prompted once and optionally saved to the keyring.
- **Passwords:** Optionally saved to the keyring. A saved password is sent only to the host, port and
  user it was given for, through the same jump hosts; once `connections.toml` names others, Kvero
  asks (see [`configuration.md`](configuration.md#when-a-login-goes-to-another-server)).
- **Keyboard-interactive prompts:** Multi-round prompts (such as 2FA codes) open in a dialog. It
  says which login asks, and marks the server's text and questions as the server's. Control and
  invisible characters in them are written out (`\u{202e}`), and text past 16 lines is left out.

Every interactive prompt (host key, password, or passphrase) displays the full connection chain
(local machine, jump hosts, SSH host, and database) with the prompting host highlighted.

## `~/.ssh/config` support

An SSH profile's `host` can be an alias from `~/.ssh/config` (`%USERPROFILE%\.ssh\config` on
Windows; Kvero ignores MSYS2/Cygwin `HOME` on Windows so `.ssh` matches Windows OpenSSH). Kvero
reads `HostName`, `User`, `Port`, `IdentityFile`, `ProxyJump`, `HostKeyAlias`, and the host key
options listed below.

Environment variable expansion (`${NAME}`) is supported in `IdentityFile`, `UserKnownHostsFile`,
`RevokedHostKeys`, and `Include`, matching OpenSSH 8.4+. An unset variable causes a configuration
error (except in `Include`, which is skipped). Hosts configured with `ProxyCommand` are rejected by
the built-in SSH client; use `via = "system"` instead. Other `ssh_config` directives are ignored.

An `Include` that names a file that does not exist is skipped, as in OpenSSH. If the file (or the
folder a wildcard is looked up in) exists but cannot be read, Kvero does not connect and names it,
because a `RevokedHostKeys` in it would otherwise be missed. Files need not be UTF-8: a comment in
another encoding does no harm.

## Host key verification

Host keys are checked against `~/.ssh/known_hosts` and the system-wide files
`/etc/ssh/ssh_known_hosts` and `/etc/ssh/ssh_known_hosts2` (`%ProgramData%\ssh` on Windows).
`UserKnownHostsFile` and `GlobalKnownHostsFile` from `~/.ssh/config` override these defaults for
matching hosts. You can also override the system files with `KVERO_GLOBAL_KNOWN_HOSTS` (a
`PATH`-style list, or empty to disable system files).

- **Unknown host:** Displays the key fingerprint with three choices: **Cancel** (default, so an
  accidental Enter does not trust the host), **Trust once**, or **Trust and save** (writes to your
  user `known_hosts` file, never the system file).
- **Host known by another key:** If `known_hosts` lists the host, but only with keys of other types
  than the one it presents, the same question becomes a warning. Kvero asks the server for the
  recorded types first, so the recorded key is gone: the server was reinstalled, its key type was
  replaced, or someone is intercepting the connection.
- **Revoked key:** Keys marked `@revoked` in any user or system file, or listed in
  `RevokedHostKeys` (plain public keys or an `ssh-keygen -k` KRL matching keys, hashes, or
  certificates by serial or key ID), are rejected. If a configured `RevokedHostKeys` file cannot be
  read, all keys are rejected (matching OpenSSH).
- **Changed key:** Fails hard with instructions for removing the old entry; there is no override
  button. The error displays the recorded key alongside the presented key, including the date it
  was trusted if it was saved by Kvero. Because `known_hosts` does not store timestamps, Kvero
  records the host, fingerprint, and date in `trusted-host-keys` (under the state directory; see
  [`configuration.md`](configuration.md#file-locations)) when you trust and save a key.

A host name or `HostKeyAlias` that `known_hosts` would read as other hosts too is refused before
connecting, with the character that is wrong: a `,`, `*`, `?` or white space anywhere in it, or a
`!`, `|`, `#` or `@` in front.

Both the built-in client and `via = "system"` accept host certificates signed by a CA trusted via
`@cert-authority` (using a signature algorithm allowed by `CASignatureAlgorithms`), and reject
certificates with invalid signatures or revoked CAs. If a certificate fails another check (such as
expiration or a hostname mismatch), it is ignored and the prompt falls back to the underlying host
key with a one-line explanation (e.g., `"The host's certificate was not used: it expired on
2026-10-01."`).

## MySQL tunneling

Because the MySQL driver cannot take an arbitrary stream directly, Kvero opens a temporary loopback
port that accepts a single connection, forwards it over the SSH channel, and immediately closes the
listener. Note that another local process could theoretically connect to that loopback port in the
brief window between binding and accepting.

## System SSH (`via = "system"`)

Setting `via = "system"` spawns the system `ssh -W` binary (one process per database connection,
communicating over stdin/stdout without opening a local port). Use this when you need OpenSSH
features not supported by the built-in client, such as `ProxyCommand`, hardware keys without an
agent, or GSSAPI.

System SSH runs with `BatchMode=yes`, so it cannot prompt interactively: password auth is not
supported, and key files must either use an SSH agent or have no passphrase. Host key verification
uses the same files and rules as the built-in client.

On Windows, the runtime directory path passed to `ssh.exe` cannot contain spaces or `%`. Kvero uses
the 8.3 short path automatically where the NTFS volume supports short names; if short names are
disabled on a volume whose user profile path contains spaces or `%`, `via = "system"` will report
an error explaining why.
