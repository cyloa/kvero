//! Kvero: what the tests of every crate share to run against real servers, so the rules of
//! CLAUDE.md are kept in one place instead of in each crate's copy.
//!
//! - [`mod@docker`]: Docker commands, and [`Container`], the guard every container a test starts
//!   goes through. It holds the names to `kvero-test-…` and the published ports to 127.0.0.1
//!   with a port Docker picks, and removes the container when it is dropped, also when the test
//!   fails. No message shows a password.
//! - [`ssh`]: the sshd image every suite runs (one Dockerfile, one tag that follows it),
//!   throwaway keys, and the waits for an sshd.
//! - [`certs`]: a CA and a certificate for `localhost`, for the servers' TLS.
//! - [`https`]: a fake HTTPS server in the test's process, which answers through a handler and
//!   records what it was sent, and a fake HTTP proxy, for the HTTPS client and Azure Monitor
//!   Logs.
//! - [`rig`]: an sshd with PostgreSQL, SQL Server, MySQL and MariaDB servers behind it.
//! - [`kusto`]: Kustainer, the Kusto engine in a container, which runs KQL as Azure Monitor
//!   Logs does, over its REST API.
//! - [`mod@env`]: the environment of a child process a test starts ([`isolated`]): folders of
//!   its own, nothing of the caller's.
//! - [`wine`]: whether the tests run under Wine, for the few tests of what Wine lacks.
//!
//! The tests that use Docker are `#[ignore]`d in their own crates and say so. Nothing here uses
//! the user's own SSH keys, agent, ssh_config, keyring or connections: every key is made for the
//! test in its temporary folder.
//!
//! The crate is a dev-dependency only; no crate that ships depends on it.

pub mod certs;
pub mod docker;
pub mod env;
pub mod https;
pub mod kusto;
pub mod rig;
pub mod ssh;
pub mod wine;

pub use certs::make_certs;
pub use docker::{Container, Containers, docker, docker_ok, docker_output, hide, listening, published, redact, unique_id, wait_listening};
pub use env::isolated;
pub use https::{Answer, FakeHttps, FakeProxy, Recorded, Tunnel};
pub use kusto::{KUSTO_DATABASE, KUSTO_IMAGE, Kusto};
pub use rig::{
    MSSQL_IMAGE, MSSQL_PASSWORD, MY_DB, MY_PASSWORD, MY_ROOT_PASSWORD, MY_USER, Other, PG_DB, PG_IMAGE, PG_PASSWORD, PG_PQ_IMAGE, PG_USER, Pg, PgTls, Rig,
    Server,
};
pub use ssh::{keygen, known_hosts_line, sshd_image, wait_for_banner};
pub use wine::{skip_under_wine, under_wine};

use std::process::Command;

/// Runs a helper program of the host (`ssh-keygen`, `openssl`, `chmod`) and panics with what it
/// said when it fails.
fn run_ok(cmd: &mut Command) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?} cannot run: {e}"));
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
}
