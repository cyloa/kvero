# Contributing

```sh
cargo test -p kvero                                          # the application, against SQLite files
cargo test -p kvero --test gui snapshots -- --ignored        # PPM images of every main state
cargo test -p kvero --test gui end_to_end -- --ignored       # through SSH, needs Docker
cargo test -p kvero-engine --test mssql outdated_tls -- --ignored                         # without OpenSSL, needs Docker
cargo test -p kvero-engine --features legacy-tls --test mssql outdated_tls -- --ignored   # with it (on Windows: Perl, make)
cargo test -p kvero-engine --test mcp_servers -- --ignored      # the MCP tools per engine, needs Docker
cargo test -p kvero-engine --test azure_logs -- --ignored       # Azure Monitor Logs through SSH, needs Docker
cargo test -p kvero-engine --test upload_servers -- --ignored --test-threads=2  # uploads and the VALUES copy per server, needs Docker
cargo test -p kvero-core --test kql_kustainer -- --ignored      # KQL columns against Kustainer, needs Docker (3.5 GB image)
cargo test -p kvero-core --test kql_kustainer_mcp -- --ignored  # what the MCP client's KQL checks refuse, against Kustainer
cargo run --release -p kvero --example measure               # start-up time and memory, offscreen
```

The snapshots go to `$KVERO_SNAPSHOT_DIR` (default `$TMPDIR/kvero-app-snapshots`). Tests that
need Docker start their own `kvero-test-…` containers and remove them. No test uses your own
connections, keys, agent or keyring: each brings a SQLite file in a temporary folder or its own
containers. `CLAUDE.md` holds the rules for working on the code. The design notes and plans that
some comments cite (`PLAN.md`, `PLAN-APPINSIGHTS.md` and the like) are kept outside this
repository.

## Third-party licenses

The patched crates in `vendor/` keep their own licenses (MIT or Apache-2.0), which are in their
folders.

`THIRD-PARTY-LICENSES.md` holds the licenses of every crate built into the binary, and a release
ships it next to the binary. Regenerate it when the dependencies change:

```sh
cargo install --locked cargo-about --features cli
cargo about generate -c contrib/about.toml contrib/about.hbs -o THIRD-PARTY-LICENSES.md
```

## Dependencies

Two tools check the crates the build pulls in. Run both after every change to `Cargo.lock`:

```sh
cargo install --locked cargo-deny cargo-vet
cargo deny check     # advisories, licenses, banned crates, where crates come from (deny.toml)
cargo vet            # whether every crate version has been reviewed (supply-chain/)
sh contrib/vendor-advisories.sh   # advisories against the crates in vendor/
```

`cargo deny check` fails on any RustSec advisory: a vulnerability, an unmaintained crate, a
yanked version. An advisory we accept goes into `ignore` in `deny.toml` with the reason. It also
refuses a license that `contrib/about.toml` does not accept, a crate from git or another
registry, and `ring` or `native-tls` (one crypto provider, one TLS stack). Crates in more than
one version are only warned about.

`cargo vet` takes the audits that Mozilla, Google, the Bytecode Alliance, Zcash, ISRG and Embark
publish, and lists every other crate version in `supply-chain/config.toml` under `exemptions`:
trusted as it was when the tool was set up, without a review of ours. A new crate or a new
version of one fails the check until someone reviews it (`cargo vet inspect`, or
`cargo vet diff` from the version before) and records the result with `cargo vet certify`, or
decides to exempt it. `cargo vet prune` drops exemptions that imported audits have come to cover.
The patched copies in `vendor/` are checked as the crates.io versions they come from.

`cargo deny check` does not see advisories against the crates in `vendor/`: a crate built from a
path is not matched to its crates.io release. `contrib/vendor-advisories.sh` checks the
crates.io versions the copies were taken from. When one has an advisory, the fix is merged
into the copy by hand, and its version in the copy's `Cargo.toml` raised to match.

Update dependencies on purpose and on their own (`cargo update -p <crate>` rather than a plain
`cargo update`), look at what changed, and build with `--locked` so that nothing else moves.
Build scripts and procedural macros run on `cargo build`, and in an editor's rust-analyzer, with
the rights of the user who builds.
