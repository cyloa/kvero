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
cargo test -p kvero-core --test tsql_ranges -- --ignored --test-threads=2  # how T-SQL is cut, against SQL Server, needs Docker
cargo test -p kvero-core --test kql_kustainer -- --ignored      # KQL columns against Kustainer, needs Docker (3.5 GB image)
cargo test -p kvero-core --test kql_kustainer_mcp -- --ignored  # what the MCP client's KQL checks refuse, against Kustainer
cargo run --release -p kvero --example measure               # start-up time and memory, offscreen
```

The snapshots go to `$KVERO_SNAPSHOT_DIR` (default `$TMPDIR/kvero-app-snapshots`). Tests that
need Docker start their own `kvero-test-…` containers and remove them. No test uses your own
connections, keys, agent or keyring: each brings a SQLite file in a temporary folder or its own
containers.

`KVERO_TEST_MSSQL_IMAGE` names another image of SQL Server
(`mcr.microsoft.com/mssql/server:2017-latest`) for the tests that start the shared test servers'
SQL Server and for `tsql_ranges`, which use 2022 without it. The SQL Server with outdated TLS stays
on 2022, and the other databases have no such variable. A change to how T-SQL is cut into
statements needs `tsql_ranges` on 2017, 2019, 2022 and 2025: the versions differ in syntax.

`CLAUDE.md` holds the rules for working on the code. The design notes and plans that some comments
cite (`PLAN.md`, `PLAN-APPINSIGHTS.md` and the like) are kept outside this repository.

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
sh contrib/build-code-changes.sh  # what of the update runs at build time (see below)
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

### Updating a dependency

Build scripts and procedural macros run on `cargo build`, `check`, `clippy` and `test`, and in
an editor's rust-analyzer, with the rights of the user who builds. So a new version is read
before anything is built with it. Until step 4, nothing runs code of a crate:

1. Close the editor, or turn off rust-analyzer's reload on manifest changes
   (`rust-analyzer.cargo.autoreload`): it runs the new build scripts as soon as `Cargo.lock`
   changes.
2. Update the one crate, not everything: `cargo update -p <crate>` (a plain `cargo update` moves
   every crate at once). Cargo only resolves versions here.
3. Read what runs at build time: `sh contrib/build-code-changes.sh` lists the crates the update
   added or changed that have a build script or are a procedural macro, with the diff of each
   build script, and the `cargo vet` command for each macro's. A build script that is new, that
   starts running programs, reaching the network, or reading files outside the crate and
   `OUT_DIR`, stops the update until it is understood.
4. Run the checks: `cargo vet`, `cargo deny check`, `sh contrib/vendor-advisories.sh`.
5. Build and test with `--locked`, so that nothing else moves.
6. Commit the `Cargo.lock` change on its own, with the review.
