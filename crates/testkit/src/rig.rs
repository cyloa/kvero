//! An sshd with database servers behind it, for the Docker tests of the engine and the app.
//!
//! The sshd publishes port 22 on a loopback port Docker picks. The servers join its network
//! namespace (`--network container:…`: this machine has no address pools left for new
//! networks) and listen on shifted ports: PostgreSQL 5433, 5434, …; SQL Server 1435; MySQL 3307;
//! MariaDB 3308; the two without TLS 3309 and 3310. Through the tunnel they are
//! `localhost:<port>`; for connections without SSH the sshd also publishes their ports on
//! loopback. The servers with TLS have a certificate for `localhost` from the rig's own CA.
//!
//! The containers are named `kvero-test-<scope>-…` and removed when the rig is dropped, also
//! when the test fails. The key the sshd takes is made for the rig in its temporary folder.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::docker::{Containers, docker, docker_ok, published, unique_id};
use crate::{make_certs, run_ok, ssh};

pub const PG_IMAGE: &str = "postgres:17-alpine";
/// The image of [`PgTls::PostQuantum`]: PostgreSQL 18 on OpenSSL 3.5.
pub const PG_PQ_IMAGE: &str = "postgres:18-alpine";
pub const PG_USER: &str = "tester";
pub const PG_PASSWORD: &str = "pg-secret";
pub const PG_DB: &str = "app";

pub const MSSQL_IMAGE: &str = "mcr.microsoft.com/mssql/server:2022-latest";
/// Names the image of [`Other::Mssql`] in place of [`MSSQL_IMAGE`], to run a test against
/// another version of SQL Server (`mcr.microsoft.com/mssql/server:2017-latest`).
pub const MSSQL_IMAGE_VAR: &str = "KVERO_TEST_MSSQL_IMAGE";
pub const MSSQL_PASSWORD: &str = "Kvero-test-1";

pub const MY_USER: &str = "tester";
pub const MY_PASSWORD: &str = "my-secret";
pub const MY_ROOT_PASSWORD: &str = "root-secret";
pub const MY_DB: &str = "app";

/// The rig's passwords, which no message of this crate shows.
pub(crate) const PASSWORDS: &[&str] = &[MSSQL_PASSWORD, MY_PASSWORD, MY_ROOT_PASSWORD, PG_PASSWORD];

/// The port of the rig's first PostgreSQL server; the others count up from it.
const PG_PORT: u16 = 5433;

/// How a PostgreSQL server of the rig is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PgTls {
    Off,
    /// `ssl = on` with a certificate for `localhost` signed by the rig's CA.
    On,
    /// As `On`, on PostgreSQL 18 ([`PG_PQ_IMAGE`]) with `ssl_groups` naming the hybrid
    /// post-quantum key exchange `X25519MLKEM768` first, which its OpenSSL (3.5) knows. Without
    /// it in `ssl_groups` PostgreSQL 18 takes X25519; PostgreSQL 17 cannot be told to take it at
    /// all, its `ssl_ecdh_curve` leaves OpenSSL one curve (P-256 unless set).
    PostQuantum,
}

pub struct Pg {
    pub container: String,
    /// The port inside the sshd's namespace: 5433, 5434, …
    pub port: u16,
    /// The same port published on 127.0.0.1, for connections without SSH.
    pub published: u16,
}

/// The servers of the rig other than PostgreSQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Other {
    /// `mcr.microsoft.com/mssql/server:2022-latest` on port 1435, TLS with the rig's certificate.
    Mssql,
    /// The same on port 1436 as a server that knows only outdated TLS: TLS 1.0 with the CBC
    /// cipher `AES256-SHA` and RSA key exchange, as SQL Server 2012 on an old Windows, which
    /// `rustls` does not speak. Its cipher list lowers OpenSSL's security level, without which
    /// the image serves no TLS 1.0. Its own `sqlcmd` cannot log in, so the rig waits for its log
    /// to say it is ready. Not in one rig with
    /// [`Other::Mssql`]: both would take SQL Server's fixed ports 1431 and 1434 in the sshd's
    /// network namespace, and the second does not start.
    MssqlLegacy,
    /// `mysql:8.4` on port 3307, TLS with the rig's certificate, `mysql_native_password` loaded.
    Mysql,
    /// `mariadb:11` on port 3308, TLS with the rig's certificate.
    Mariadb,
    /// `mysql:8.4` on port 3309 without TLS (`--tls-version=` turns it off).
    MysqlPlain,
    /// `mariadb:11` on port 3310 without TLS (`--skip-ssl`).
    MariadbPlain,
}

impl Other {
    pub fn port(self) -> u16 {
        match self {
            Other::Mssql => 1435,
            Other::MssqlLegacy => 1436,
            Other::Mysql => 3307,
            Other::Mariadb => 3308,
            Other::MysqlPlain => 3309,
            Other::MariadbPlain => 3310,
        }
    }

    /// A short name, for container names and the names of connections to the server.
    pub fn label(self) -> &'static str {
        match self {
            Other::Mssql => "mssql",
            Other::MssqlLegacy => "mssql-legacy",
            Other::Mysql => "mysql",
            Other::Mariadb => "mariadb",
            Other::MysqlPlain => "mysql-plain",
            Other::MariadbPlain => "mariadb-plain",
        }
    }

    pub fn is_mariadb(self) -> bool {
        matches!(self, Other::Mariadb | Other::MariadbPlain)
    }

    /// The server has TLS.
    pub fn tls(self) -> bool {
        !matches!(self, Other::MysqlPlain | Other::MariadbPlain)
    }

    /// The same server without TLS.
    pub fn plain(self) -> Option<Other> {
        match self {
            Other::Mysql => Some(Other::MysqlPlain),
            Other::Mariadb => Some(Other::MariadbPlain),
            _ => None,
        }
    }

    /// The flags the server's own client needs to log in over TCP: without TLS, MySQL's
    /// `caching_sha2_password` asks for the server's key, and MariaDB's client would insist on TLS.
    fn client_flags(self) -> &'static [&'static str] {
        match self {
            Other::MysqlPlain => &["--get-server-public-key"],
            Other::MariadbPlain => &["--skip-ssl"],
            _ => &[],
        }
    }
}

pub struct Server {
    pub kind: Other,
    pub container: String,
    /// The port inside the sshd's namespace.
    pub port: u16,
    /// The same port published on 127.0.0.1, for connections without SSH.
    pub published: u16,
}

pub struct Rig {
    /// First, so the containers are removed before the folder they mount goes.
    _containers: Containers,
    /// The rig's key, certificates and whatever the test keeps there.
    pub dir: tempfile::TempDir,
    /// The sshd's container.
    pub sshd: String,
    /// The sshd's port 22, published on 127.0.0.1.
    pub ssh_port: u16,
    /// The private key the sshd takes for `tester` and `kbd`, without a passphrase.
    pub key: PathBuf,
    pub pgs: Vec<Pg>,
    pub others: Vec<Server>,
    /// The CA that signed the TLS servers' certificates.
    pub ca: PathBuf,
}

impl Rig {
    /// An sshd, one PostgreSQL server per entry of `pgs` on ports 5433, 5434, …, and the
    /// `others`, all up and taking logins. `scope` names the containers
    /// (`kvero-test-<scope>-…`): the crate or test file they belong to.
    pub fn start(scope: &str, pgs: &[PgTls], others: &[Other]) -> Rig {
        let sshd_image = ssh::sshd_image();
        let id = unique_id();
        let name = |what: &str| format!("kvero-test-{scope}-{what}-{id}");
        let dir = tempfile::tempdir().expect("a temporary folder");
        let key = dir.path().join("id_test");
        let public = ssh::keygen(&key, "");
        let certs = make_certs(dir.path());
        // SQL Server takes its port and TLS settings from mssql.conf.
        std::fs::write(
            certs.join("mssql.conf"),
            format!(
                "[network]\ntcpport = {}\ntlscert = /certs/server.crt\ntlskey = /certs/server-644.key\ntlsprotocols = 1.2\nforceencryption = 0\n",
                Other::Mssql.port()
            ),
        )
        .expect("mssql.conf");
        run_ok(Command::new("chmod").arg("644").arg(certs.join("mssql.conf")));
        std::fs::write(
            certs.join("mssql-legacy.conf"),
            format!(
                "[network]\ntcpport = {}\ntlscert = /certs/server.crt\ntlskey = /certs/server-644.key\ntlsprotocols = 1.0\ntlsciphers = AES256-SHA:@SECLEVEL=0\nforceencryption = 0\n",
                Other::MssqlLegacy.port()
            ),
        )
        .expect("mssql-legacy.conf");
        run_ok(Command::new("chmod").arg("644").arg(certs.join("mssql-legacy.conf")));

        let mut containers = Containers::new();
        let sshd = name("sshd");
        let ports: Vec<String> = std::iter::once(22)
            .chain((0..pgs.len()).map(|i| PG_PORT + i as u16))
            .chain(others.iter().map(|o| o.port()))
            .map(|p| format!("127.0.0.1::{p}"))
            .collect();
        let auth = format!("AUTHORIZED_KEYS={public}");
        let mut options: Vec<&str> = ports.iter().flat_map(|p| ["-p", p.as_str()]).collect();
        options.extend(["-e", &auth]);
        let ssh_port = containers.run(&sshd, &options, sshd_image, &[]).published(22);

        let net = format!("container:{sshd}");
        let mount = format!("{}:/certs:ro", certs.display());
        let mut servers = Vec::new();
        for (i, tls) in pgs.iter().enumerate() {
            let port = PG_PORT + i as u16;
            let container = name(&format!("pg{}", i + 1));
            let env = [format!("POSTGRES_USER={PG_USER}"), format!("POSTGRES_PASSWORD={PG_PASSWORD}"), format!("POSTGRES_DB={PG_DB}")];
            let mut options = vec!["--network", &net];
            for e in &env {
                options.extend(["-e", e.as_str()]);
            }
            let port_arg = format!("port={port}");
            match tls {
                PgTls::Off => {
                    containers.run(&container, &options, PG_IMAGE, &["-c", &port_arg]);
                }
                PgTls::On | PgTls::PostQuantum => {
                    let (image, groups) = match tls {
                        PgTls::PostQuantum => (PG_PQ_IMAGE, " -c ssl_groups=X25519MLKEM768:X25519:prime256v1"),
                        _ => (PG_IMAGE, ""),
                    };
                    let script = format!(
                        "cp /certs/server.crt /certs/server.key /var/lib/postgresql/ && \
                         chown postgres /var/lib/postgresql/server.* && chmod 600 /var/lib/postgresql/server.key && \
                         exec docker-entrypoint.sh postgres -c {port_arg} -c ssl=on \
                         -c ssl_cert_file=/var/lib/postgresql/server.crt -c ssl_key_file=/var/lib/postgresql/server.key{groups}"
                    );
                    options.extend(["-v", &mount, "--entrypoint", "sh"]);
                    containers.run(&container, &options, image, &["-c", &script]);
                }
            }
            servers.push(Pg { container, port, published: published(&sshd, port) });
        }
        let mut rest = Vec::new();
        for &o in others {
            let container = name(o.label());
            start_other(&mut containers, o, &container, &net, &mount);
            rest.push(Server { kind: o, container, port: o.port(), published: published(&sshd, o.port()) });
        }
        let rig = Rig { _containers: containers, dir, sshd, ssh_port, key, pgs: servers, others: rest, ca: certs.join("ca.crt") };
        rig.wait_ready();
        // The image trusts loopback connections, and the tunnel arrives on loopback: ask for the
        // password there too. The data folder is `$PGDATA`, which moved in PostgreSQL 18's image.
        for (i, pg) in rig.pgs.iter().enumerate() {
            docker(&[
                "exec",
                &pg.container,
                "sh",
                "-c",
                r#"sed -i -E 's/^(host\s+all\s+all\s+(127\.0\.0\.1\/32|::1\/128)\s+)trust/\1scram-sha-256/' "$PGDATA/pg_hba.conf""#,
            ]);
            rig.psql(i, "SELECT pg_reload_conf()");
        }
        rig
    }

    /// Waits until every server takes logins and the sshd answers.
    fn wait_ready(&self) {
        for pg in &self.pgs {
            let port = pg.port.to_string();
            let ready = || docker_ok(&["exec", &pg.container, "pg_isready", "-q", "-h", "127.0.0.1", "-p", &port, "-U", PG_USER]);
            wait_for(&pg.container, Duration::from_secs(120), ready);
        }
        ssh::wait_for_banner(self.ssh_port);
        for s in &self.others {
            let ready = || match s.kind {
                Other::Mssql => self.sqlcmd_ok(s, "SELECT 1"),
                // Its own sqlcmd does not speak TLS 1.0, so the log says when it is ready: the
                // listener comes first, and logins work once the databases are recovered.
                Other::MssqlLegacy => {
                    let log = Command::new("docker").args(["logs", &s.container]).output();
                    log.is_ok_and(|o| {
                        let out = String::from_utf8_lossy(&o.stdout);
                        out.contains("ready for client connections") && out.contains("Recovery is complete")
                    })
                }
                _ => {
                    let (port, root) = (format!("-P{}", s.port), format!("-p{MY_ROOT_PASSWORD}"));
                    let admin = if s.kind.is_mariadb() { "mariadb-admin" } else { "mysqladmin" };
                    let mut a = vec!["exec", &s.container, admin, "ping", "-h127.0.0.1", &port, "-uroot", &root];
                    a.extend(s.kind.client_flags());
                    docker_ok(&a)
                }
            };
            // The entrypoints start a server for their set-up first; the real one listens on
            // the port, and SQL Server takes 10 to 30 s.
            wait_for(&s.container, Duration::from_secs(180), ready);
        }
    }

    fn sqlcmd_ok(&self, s: &Server, sql: &str) -> bool {
        let server = format!("127.0.0.1,{}", s.port);
        docker_ok(&["exec", &s.container, "sh", "-c", SQLCMD, "sqlcmd", "-C", "-S", &server, "-U", "sa", "-P", MSSQL_PASSWORD, "-b", "-Q", sql])
    }

    /// The server of kind `o`.
    pub fn other(&self, o: Other) -> &Server {
        self.others.iter().find(|s| s.kind == o).expect("the rig has that server")
    }

    /// Runs SQL with psql inside the server's container, as the superuser over its socket.
    pub fn psql(&self, pg: usize, sql: &str) -> String {
        let p = &self.pgs[pg];
        docker(&["exec", &p.container, "psql", "-X", "-q", "-At", "-U", PG_USER, "-d", PG_DB, "-p", &p.port.to_string(), "-c", sql])
    }

    /// Lets `role` log in to server `pg` without a password (for the `--exec` tests, which have
    /// no terminal to type one).
    pub fn trust_role(&self, pg: usize, role: &str) {
        let p = &self.pgs[pg];
        self.psql(pg, &format!("CREATE ROLE {role} LOGIN; GRANT ALL ON SCHEMA public TO {role};"));
        docker(&["exec", &p.container, "sh", "-c", &format!(r#"sed -i '1i host all {role} all trust' "$PGDATA/pg_hba.conf""#)]);
        self.psql(pg, "SELECT pg_reload_conf()");
    }

    /// Runs T-SQL with sqlcmd inside the SQL Server container, as `sa`; the output without
    /// headers, one row per line. `-I` turns on quoted identifiers, as every other client has
    /// them; sqlcmd's own default is off, which SQL Server refuses filtered indexes under.
    pub fn sqlcmd(&self, sql: &str) -> String {
        let s = self.other(Other::Mssql);
        docker(&[
            "exec",
            &s.container,
            "sh",
            "-c",
            SQLCMD,
            "sqlcmd",
            "-C",
            "-S",
            &format!("127.0.0.1,{}", s.port),
            "-U",
            "sa",
            "-P",
            MSSQL_PASSWORD,
            "-b",
            "-I",
            "-h",
            "-1",
            "-W",
            "-Q",
            &format!("SET NOCOUNT ON; {sql}"),
        ])
    }

    /// Runs SQL with the mysql client inside the MySQL or MariaDB container, as root, in `app`.
    pub fn mysql(&self, o: Other, sql: &str) -> String {
        let s = self.other(o);
        let client = if o.is_mariadb() { "mariadb" } else { "mysql" };
        let (port, root) = (format!("-P{}", s.port), format!("-p{MY_ROOT_PASSWORD}"));
        let mut a = vec!["exec", &s.container, client, "-h127.0.0.1", &port, "-uroot", &root];
        a.extend(o.client_flags());
        a.extend(["--default-character-set=utf8mb4", "-N", "-B", MY_DB, "-e", sql]);
        docker(&a)
    }

    /// A known_hosts line for the sshd, so a run without a terminal need not ask.
    pub fn known_hosts_line(&self) -> String {
        ssh::known_hosts_line(self.ssh_port)
    }
}

/// Runs the image's own `sqlcmd` with the arguments after it: the image of 2017 has it in
/// another folder than the later ones.
const SQLCMD: &str = r#"for t in /opt/mssql-tools18 /opt/mssql-tools; do [ -x "$t/bin/sqlcmd" ] && exec "$t/bin/sqlcmd" "$@"; done; exit 127"#;

/// Starts server `o` of the rig in the sshd's namespace `net`, the certificates mounted from
/// `mount`.
fn start_other(containers: &mut Containers, o: Other, name: &str, net: &str, mount: &str) {
    match o {
        Other::Mssql | Other::MssqlLegacy => {
            let pass = format!("MSSQL_SA_PASSWORD={MSSQL_PASSWORD}");
            let options = ["--network", net, "-v", mount, "-e", "ACCEPT_EULA=Y", "-e", &pass, "-e", "MSSQL_MEMORY_LIMIT_MB=2048", "--entrypoint", "sh"];
            let conf = if o == Other::Mssql { "mssql.conf" } else { "mssql-legacy.conf" };
            let script = format!("mkdir -p /var/opt/mssql && cp /certs/{conf} /var/opt/mssql/mssql.conf && exec /opt/mssql/bin/sqlservr");
            let other_image = std::env::var(MSSQL_IMAGE_VAR).ok().filter(|_| o == Other::Mssql);
            containers.run(name, &options, other_image.as_deref().unwrap_or(MSSQL_IMAGE), &["-c", &script]);
        }
        Other::Mysql | Other::Mariadb | Other::MysqlPlain | Other::MariadbPlain => {
            let (image, prefix) = if o.is_mariadb() { ("mariadb:11", "MARIADB") } else { ("mysql:8.4", "MYSQL") };
            let env = [
                format!("{prefix}_ROOT_PASSWORD={MY_ROOT_PASSWORD}"),
                format!("{prefix}_DATABASE={MY_DB}"),
                format!("{prefix}_USER={MY_USER}"),
                format!("{prefix}_PASSWORD={MY_PASSWORD}"),
            ];
            let mut options = vec!["--network", net, "-v", mount];
            for e in &env {
                options.extend(["-e", e.as_str()]);
            }
            let port = format!("--port={}", o.port());
            let mut command = vec![port.as_str()];
            match o {
                Other::MysqlPlain => command.push("--tls-version="),
                Other::MariadbPlain => command.push("--skip-ssl"),
                _ => command.extend(["--ssl-ca=/certs/ca.crt", "--ssl-cert=/certs/server.crt", "--ssl-key=/certs/server-644.key"]),
            }
            if !o.is_mariadb() {
                command.extend(["--mysqlx=OFF", "--mysql-native-password=ON"]);
            }
            containers.run(name, &options, image, &command);
        }
    }
}

/// Waits up to `limit` until `ready` says the server in `container` is up.
fn wait_for(container: &str, limit: Duration, ready: impl Fn() -> bool) {
    let step = Duration::from_millis(250);
    for _ in 0..(limit.as_millis() / step.as_millis()) {
        if ready() {
            return;
        }
        std::thread::sleep(step);
    }
    let out = crate::docker_output(&["logs", "--tail", "40", container]);
    panic!("{container} did not come up: {}{}", crate::redact(&String::from_utf8_lossy(&out.stdout)), crate::redact(&String::from_utf8_lossy(&out.stderr)));
}
