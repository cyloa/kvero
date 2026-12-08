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
