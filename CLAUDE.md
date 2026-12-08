# Kvero

A query tool for MSSQL, MySQL, PostgreSQL and SQLite behind SSH hosts. `docs/dev/plans/PLAN.md` is
the design; read the sections for the part you work on before changing it. `CONTRIBUTING.md` has
the tests to run, `docs/dev/` the plans, measurements and what is left open.

`docs/dev/` is a private repository of its own, checked out in place and ignored by this public
one: commit a change there in `docs/dev/`, and never copy its text into this repository. A
public clone has no `docs/dev/`; comments that cite a plan (`PLAN-APPINSIGHTS.md` section 9,
`PLAN.md` 4.2) refer to it.

## Build and test

```sh
cargo build --workspace
cargo test -p <crate>
cargo clippy -p <crate> --all-targets
cargo fmt
```

`rustfmt.toml` holds the format; `cargo fmt` leaves `vendor/` alone. One shared `target/`. A cargo command that says "Blocking waiting for file lock" is waiting for
another build and will go on by itself.

## Crates

| Crate | Holds | May depend on |
| --- | --- | --- |
| `crates/platform` (`kvero-platform`) | Everything OS-specific: paths, clipboard, font lookup, memory, file watching. Also `Secret`, the one type that holds a password and wipes it | nothing of ours |
| `crates/core` (`kvero-core`) | Config, secrets, values (what is a number, how cells compare), result store, SQL lexer, driver interface, export. No network, no UI | platform |
| `crates/ssh` (`kvero-ssh`) | SSH sessions, known_hosts, ssh_config, tunnels | platform |
| `crates/engine` (`kvero-engine`) | Core thread (commands in, events out), drivers, Local scratch database, history | platform, core, ssh |
| `crates/ui` (`kvero-ui`) | Canvas, text, widgets. No database knowledge | platform |
| `crates/app` (`kvero`) | The binary: state, layout, keys, glue | all |
| `crates/testkit` (`kvero-testkit`) | The Docker rig, SSH keys and certificates the tests of every crate share. Only ever a dev-dependency | nothing of ours |

## Rules

- OS-specific code lives in `crates/platform` only: no `libc::`, `std::os::unix`, or Linux-only
  helper programs (`fc-match`, `wl-copy`, `xclip`) anywhere else. Portable `std` is fine anywhere.
  Four switches stay outside it on purpose, because moving them would make platform depend on
  tokio, the keyring crate, tiberius, winit, or OpenSSH syntax: which keyring store core opens
  (`core/src/secrets.rs`), how ssh reaches the agent and chooses the host's OpenSSH flavour
  (`ssh/src/session/auth.rs`, `ssh/src/system.rs`), whether SQL Server takes a Windows login
  (`Sspi` in `engine/src/mssql/login.rs`), and the window's frame colours, icon and Wayland
  application id (`ui/src/window/os.rs`). Each has an arm for every other target.
- `core` never depends on `ui`, `ui` never on `core`, `ssh` or `engine`.
- The app uses the engine only through what `kvero_engine` exports at its root; the engine's
  modules are private. The engine's own tests reach driver sessions through
  `kvero_engine::testing` (its `testing` feature).
- Passwords and passphrases never go into config files, history, logs, error messages or test
  output.
- Files that hold customer data (history, scratch database, session) are created through
  `kvero_platform::paths` so they are private to the user.
- Comments and doc comments say what the code is for and why, in plain sentences. UI code from
  `../CyloaFiles` is copied, never referenced by path, and not named in the code or docs.
- Do not open windows on the desktop to test: render offscreen (snapshot tests) instead. The
  person at this machine is working on it.
- GUI tests live in `crates/app/tests/gui/`, one file per feature. They build their rig with
  `Rig::builder()` and get the modal on top by its type (`r.modal::<T>()`).
- Docker is available for integration tests. Other containers on this machine belong to other
  projects: name ours `kvero-test-…`, publish ports on `127.0.0.1` with a port Docker picks,
  and remove what a test started. Tests that need Docker are `#[ignore]`d and say so.
- Never use the user's own connections to develop or test: not their `~/.ssh` keys, agent or
  `ssh_config` hosts, not their `connections.toml`, keyring entries or any connection string of
  theirs. A test brings its own database: a SQLite file in a temporary folder, or for a server a
  temporary Docker container (with its own sshd and throwaway keys when SSH is involved). The
  app run for a test gets its own `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` and
  `HOME`, so it cannot read or change the real ones.
- Do not commit; the user decides when. A commit message is one short line.
