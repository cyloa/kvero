# Installing Kvero

Build the release binary (requires Rust 1.88 or later for edition 2024):

```sh
cargo build --release -p kvero
```

Connecting to old SQL Servers that know only outdated TLS (TLS 1.0 or 1.1, `tls_legacy` in a
profile) needs OpenSSL, which the default build leaves out. Turn it on with the `legacy-tls`
feature:

```sh
cargo build --release -p kvero --features legacy-tls
```

On Linux and macOS it uses the system's OpenSSL. On Windows OpenSSL is built from source into
the binary, which needs Perl and `make` at build time (for example Strawberry Perl, which brings
both), and makes the binary a few MB larger.

## Linux

Install the binary, desktop entry, and icon for the current user:

```sh
install -Dm755 target/release/kvero ~/.local/bin/kvero
install -Dm644 contrib/kvero.desktop ~/.local/share/applications/kvero.desktop
install -Dm644 crates/app/icons/kvero-256.png ~/.local/share/icons/hicolor/256x256/apps/kvero.png
update-desktop-database ~/.local/share/applications 2>/dev/null || true
gtk-update-icon-cache ~/.local/share/icons/hicolor 2>/dev/null || true
```

Make sure `~/.local/bin` is in the `PATH` used by your desktop launcher; otherwise, set the full
binary path on the `Exec=` line in `kvero.desktop`. The desktop entry name (`kvero`) matches the
Wayland app ID and X11 class so window rules and docks can associate the window with its launcher
entry.

### Runtime dependencies (Linux)

- `libdbus-1` (Secret Service keyring, file dialog)
- `xdg-desktop-portal` with a backend for your desktop that has a file chooser (optional: for
  **Browse…**; without it, paths are typed)
- OpenSSL `libssl` (only for a build with the `legacy-tls` feature)
- `wl-copy` / `wl-paste` (Wayland) or `xclip` (X11) for clipboard copy/paste and chart PNG copy
- Standard C libraries and a Wayland compositor or X11 server
- System `ssh` binary (only needed for SSH profiles with `via = "system"`)

## Windows

Build with `cargo build --release -p kvero` (or cross-compile using `contrib/windows/cargo.sh`) and
copy `target/release/kvero.exe` to a directory on your `PATH`.

The application icon and version information are embedded in `kvero.exe`, and clipboard, keyring (Windows Credential
Manager), and TLS root certificates use native Windows APIs with no extra runtime libraries. The
system `ssh.exe` is only needed for SSH profiles with `via = "system"`.

## MCP setup

After installing, run `kvero mcp --print-config` to print the Claude Code registration command and
sandbox settings that block other paths to your database credentials (see [`mcp.md`](mcp.md)). This
command only prints instructions and does not modify any client config.

## Uninstalling

Linux:

```sh
rm ~/.local/bin/kvero ~/.local/share/applications/kvero.desktop ~/.local/share/icons/hicolor/256x256/apps/kvero.png
claude mcp remove --scope user kvero    # if registered with Claude Code
```

Windows: remove `kvero.exe` (and run `claude mcp remove --scope user kvero` if registered).

User data is left in place: config in `~/.config/kvero/` (`%APPDATA%\kvero\`), state in
`~/.local/state/kvero/` (`%LOCALAPPDATA%\kvero\state\`), and saved passwords in the system keyring.
