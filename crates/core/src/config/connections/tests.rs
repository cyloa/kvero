use super::*;
use crate::assist::shape::SchemaLimit;
use crate::config::{
    AzureTarget, AzureTargetKind, Cloud, DbAuth, Env, Keyword, McpAccess, Port, Script, ScriptField, ScriptWhen, SshAuth, SshVia, TlsMode, endpoint_problem,
    parse_command_line, valid_endpoint, valid_guid,
};
use crate::driver::{Engine, TimeRange};
use kvero_platform::paths::Replacement;

const PLAN_EXAMPLE: &str = r#"# My servers
[ssh.acme-jump]
host = "jump.acme.example"      # or an alias from ~/.ssh/config
user = "andreas"
auth = "agent"                  # agent | key | password
# key  = "~/.ssh/id_ed25519"
# jump = "other-profile"
# via  = "system"

[[connection]]
id = "k3f9q2"                   # stable; keyring entries hang on it, so renaming is safe
name = "ACME ERP prod"
group = "ACME"
env = "prod"                    # prod | staging | dev: tab colour, and protect (below)
engine = "mssql"
ssh = "acme-jump"
host = "10.0.4.12"              # as seen from the SSH host
port = 1435
database = "erp"
user = "report"

# The test copy.
[[connection]]
id = "t7c1aa"
name = "ACME ERP test"
group = "ACME"
engine = "mssql"
ssh = "acme-jump"
host = "10.0.4.13"
database = "erp"
"#;

#[test]
fn reads_the_plan_example() {
    let f = ConnectionsFile::parse(PLAN_EXAMPLE).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    assert!(!f.needs_save());
    let p = f.ssh_profile("acme-jump").unwrap();
    assert_eq!(p.host, "jump.acme.example");
    assert_eq!(p.user.as_deref(), Some("andreas"));
    assert_eq!(p.auth, SshAuth::Agent);
    let c = f.connection("k3f9q2").unwrap();
    assert_eq!(c.name, "ACME ERP prod");
    assert_eq!(c.env, Some(Env::Prod));
    assert!(c.is_protected());
    assert_eq!(c.engine, Engine::Mssql);
    assert_eq!(c.effective_port(), Some(Port::Known(1435)));
    assert_eq!(c.tls(), TlsMode::Prefer);
    assert_eq!(f.connection("t7c1aa").unwrap().effective_port(), Some(Port::Known(1433)));
    assert_eq!(f.to_toml(), PLAN_EXAMPLE);
}

#[test]
fn problems_name_the_profile_and_the_field() {
    let text = r#"
weird = 1
[ssh.broken]
user = "x"
[ssh.loop-a]
host = "a"
jump = "loop-b"
[ssh.loop-b]
host = "b"
jump = "loop-a"

[[connection]]
id = "a1"
name = "Bad port"
engine = "postgres"
host = "h"
port = 70000

[[connection]]
id = "a2"
name = "Bad engine"
engine = "oracle"
host = "h"

[[connection]]
id = "a3"
name = "Fine"
engine = "pg"
host = "h"
colour = "red"
ssh = "nowhere"

[[connection]]
id = "a3"
name = "Same id"
engine = "mysql"
host = "h"

[[connection]]
name = "No host"
engine = "mysql"
"#;
    let f = ConnectionsFile::parse(text).unwrap();
    let shown: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    let expect = [
        "file, field \"weird\": unknown entry, ignored",
        "SSH profile \"broken\", field \"host\": missing; give a host name or an alias from ~/.ssh/config",
        "connection \"Bad port\", field \"port\": 70000 is not a port (1 to 65535)",
        "connection \"Bad engine\", field \"engine\": not one of postgres, mssql, mysql, sqlite, azure-logs",
        "connection \"Fine\", field \"colour\": unknown field, ignored",
        "connection \"Same id\", field \"id\": \"a3\" is used by another connection",
        "connection \"Fine\", field \"ssh\": no SSH profile \"nowhere\"",
        "SSH profile \"loop-a\", field \"jump\": jump hosts loop through \"loop-a\"",
    ];
    for e in expect {
        assert!(shown.iter().any(|s| s == e), "missing problem: {e}\nall: {shown:#?}");
    }
    assert!(shown.iter().any(|s| s.starts_with("connection \"No host\", field \"host\"")), "{shown:#?}");
    let ids: Vec<&str> = f.connections().iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["a3"]);
}

#[test]
fn missing_ids_are_generated_and_saved_first() {
    let text = "[[connection]]\nname = \"Local pg\" # mine\nengine = \"postgres\"\nhost = \"localhost\"\n";
    let f = ConnectionsFile::parse(text).unwrap();
    assert!(f.needs_save());
    let id = &f.connections()[0].id;
    assert_eq!(id.len(), 6);
    assert_eq!(f.to_toml(), format!("[[connection]]\nid = \"{id}\"\nname = \"Local pg\" # mine\nengine = \"postgres\"\nhost = \"localhost\"\n"));
    let again = ConnectionsFile::parse(&f.to_toml()).unwrap();
    assert_eq!(&again.connections()[0].id, id);
    assert!(!again.needs_save());
}

#[test]
fn edits_keep_comments_and_order() {
    let mut f = ConnectionsFile::parse(PLAN_EXAMPLE).unwrap();

    let mut c = f.connection("k3f9q2").unwrap().clone();
    c.port = Some(1436);
    c.read_only = true;
    c.tls = Some(TlsMode::Verify);
    c.group = None;
    f.update_connection(c).unwrap();
    let out = f.to_toml();
    assert!(out.contains("port = 1436\n"), "{out}");
    assert!(out.contains("host = \"10.0.4.12\"              # as seen from the SSH host"));
    assert!(out.contains("env = \"prod\"                    # prod | staging | dev"));
    assert!(out.contains("read_only = true"));
    assert!(out.contains("tls = \"verify\""));
    assert!(!out.contains("group = \"ACME\"\nenv"));
    assert!(out.contains("# The test copy."));

    let dup = f.duplicate_connection("k3f9q2").unwrap();
    let ids: Vec<&str> = f.connections().iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["k3f9q2", dup.as_str(), "t7c1aa"]);
    let out = f.to_toml();
    let at = |s: &str| out.find(s).unwrap();
    assert!(at("ACME ERP prod\"") < at("ACME ERP prod (copy)") && at("ACME ERP prod (copy)") < at("ACME ERP test"), "{out}");

    let mut n = Connection::new(Engine::Postgres);
    n.name = "Shop".into();
    n.host = Some("db.shop".into());
    let id = f.add_connection(n).unwrap();
    assert!(f.remove_connection("t7c1aa").is_ok());
    assert!(f.remove_connection("t7c1aa").is_err());
    let out = f.to_toml();
    assert!(!out.contains("ACME ERP test"));
    assert!(out.contains(&format!("id = \"{id}\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db.shop\"")), "{out}");

    let reread = ConnectionsFile::parse(&out).unwrap();
    assert!(reread.problems().is_empty(), "{:?}", reread.problems());
    assert_eq!(reread.connections(), f.connections());

    let mut bad = Connection::new(Engine::Mysql);
    bad.name = "x".into();
    let err = f.add_connection(bad).unwrap_err();
    assert_eq!(err[0].field(), Some("host"));
}

#[test]
fn ssh_profiles_rename() {
    let mut f = ConnectionsFile::parse(PLAN_EXAMPLE).unwrap();
    let mut p = f.ssh_profile("acme-jump").unwrap().clone();
    p.name = "acme".into();
    p.port = Some(2222);
    f.update_ssh("acme-jump", p).unwrap();
    assert!(f.connections().iter().all(|c| c.ssh.as_deref() == Some("acme")));
    let out = f.to_toml();
    assert!(out.contains("[ssh.acme]\nhost = \"jump.acme.example\"      # or an alias"), "{out}");
    assert!(out.contains("port = 2222"));
    assert!(!out.contains("acme-jump"));

    let hop = SshProfile { name: "inner".into(), host: "10.0.0.2".into(), jump: Some("acme".into()), ..SshProfile::default() };
    f.add_ssh(hop).unwrap();
    let looped = SshProfile { name: "acme".into(), host: "x".into(), jump: Some("inner".into()), ..SshProfile::default() };
    assert!(f.update_ssh("acme", looped).is_err());
    assert!(f.add_ssh(SshProfile { name: "inner".into(), host: "y".into(), ..SshProfile::default() }).is_err());

    let reread = ConnectionsFile::parse(&f.to_toml()).unwrap();
    assert!(reread.problems().is_empty(), "{:?}", reread.problems());
    assert_eq!(reread.ssh_profile("inner").unwrap().jump.as_deref(), Some("acme"));

    let mut empty = ConnectionsFile::default();
    empty.add_ssh(SshProfile { name: "h".into(), host: "host".into(), auth: SshAuth::Key, key: Some("~/.ssh/id".into()), ..SshProfile::default() }).unwrap();
    assert_eq!(empty.to_toml(), "[ssh.h]\nhost = \"host\"\nauth = \"key\"\nkey = \"~/.ssh/id\"\n");
}

#[test]
fn tls_modes_read_and_reject() {
    let text = "[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"postgres\"\nhost = \"h\"\ntls = \"verify-full\"\ntls_ca = \"~/ca.pem\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"postgres\"\nhost = \"h\"\ntls = \"maybe\"\n";
    let f = ConnectionsFile::parse(text).unwrap();
    let a = f.connection("a").unwrap();
    assert_eq!(a.tls(), TlsMode::Verify);
    assert_eq!(a.tls_ca.as_deref(), Some("~/ca.pem"));
    assert!(f.connection("b").is_none());
    let shown: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    assert_eq!(shown, ["connection \"B\", field \"tls\": not one of off, prefer, require, verify"]);
    for m in TlsMode::ALL {
        assert_eq!(TlsMode::parse(m.key()), Some(m));
    }
}

/// `tls_legacy` is off unless the file says so, and a profile without it gets the line only once
/// it is on: allowing the outdated handshake for one server adds one line. Taken back, a written
/// line stays, as `false`, as other written keys do.
#[test]
fn tls_legacy_reads_and_writes_only_when_on() {
    let text = "[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"mssql\"\nhost = \"h\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"mssql\"\nhost = \"h\"\ntls_legacy = true\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(!f.connection("a").unwrap().tls_legacy);
    assert!(f.connection("b").unwrap().tls_legacy);
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let mut a = f.connection("a").unwrap().clone();
    a.tls_legacy = true;
    f.update_connection(a.clone()).unwrap();
    assert_eq!(f.to_toml().matches("tls_legacy = true").count(), 2, "{}", f.to_toml());
    a.tls_legacy = false;
    f.update_connection(a).unwrap();
    assert_eq!(f.to_toml().matches("tls_legacy = true").count(), 1, "{}", f.to_toml());
    assert_eq!(f.to_toml().matches("tls_legacy = false").count(), 1, "{}", f.to_toml());
}

/// A SQL Server instance is read and written as its own key. Without a port it has none in
/// effect (the SQL Server Browser gives it), which behind SSH cannot be asked: the port is
/// missing then. Another engine's instance is warned about and not used.
#[test]
fn instance_reads_writes_and_needs_a_port_behind_ssh() {
    let text = "[ssh.bastion]\nhost = \"b\"\n\n[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"mssql\"\nhost = \"h\"\ninstance = \"SALES\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"mssql\"\nhost = \"h\"\ninstance = \"SALES\"\nport = 50000\nssh = \"bastion\"\n\n[[connection]]\nid = \"c\"\nname = \"C\"\nengine = \"postgres\"\nhost = \"h\"\ninstance = \"SALES\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    let a = f.connection("a").unwrap().clone();
    assert_eq!((a.instance(), a.effective_port()), (Some("SALES"), Some(Port::FromBrowser("SALES"))));
    let b = f.connection("b").unwrap();
    assert_eq!((b.instance(), b.effective_port()), (Some("SALES"), Some(Port::Known(50000))));
    let c = f.connection("c").unwrap();
    assert_eq!((c.instance(), c.effective_port()), (None, Some(Port::Known(5432))));
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems, ["connection \"C\", field \"instance\": not used by PostgreSQL"]);

    let behind_ssh = Connection { ssh: Some("bastion".into()), ..a.clone() };
    f.update_connection(behind_ssh).unwrap_err();
    f.update_connection(Connection { instance: Some("HR".into()), ..a }).unwrap();
    assert!(f.to_toml().contains("instance = \"HR\""), "{}", f.to_toml());
}

/// `auth` is the server's own login unless the file says otherwise, in any of SQL Server's
/// spellings; the default is not written. A Windows login takes no password and keeps the user
/// it no longer needs. Another engine's profile that names one is warned about and logs in with
/// its own login.
#[test]
fn auth_reads_writes_and_is_sql_servers_alone() {
    let text = "[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"mssql\"\nhost = \"h\"\nuser = \"report\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"mssql\"\nhost = \"h\"\nauth = \"Integrated\"\n\n[[connection]]\nid = \"c\"\nname = \"C\"\nengine = \"postgres\"\nhost = \"h\"\nauth = \"windows\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    let a = f.connection("a").unwrap().clone();
    assert_eq!((a.auth, a.auth(), a.uses_password()), (DbAuth::Sql, DbAuth::Sql, true));
    let b = f.connection("b").unwrap();
    assert_eq!((b.auth(), b.uses_password()), (DbAuth::Windows, false));
    let c = f.connection("c").unwrap();
    assert_eq!((c.auth, c.auth(), c.uses_password()), (DbAuth::Windows, DbAuth::Sql, true));
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    assert_eq!(problems, ["connection \"C\", field \"auth\": only SQL Server has a Windows login; the server's own login is used"]);

    assert!(!f.to_toml().contains("auth = \"sql\""), "{}", f.to_toml());
    f.update_connection(Connection { auth: DbAuth::Windows, ..a.clone() }).unwrap();
    let written = f.to_toml();
    assert!(written.contains("user = \"report\"\nauth = \"windows\""), "{written}");
    assert_eq!(f.connection("a").unwrap().user.as_deref(), Some("report"));
    let wrong = ConnectionsFile::parse("[[connection]]\nid = \"d\"\nname = \"D\"\nengine = \"mssql\"\nhost = \"h\"\nauth = \"kerberos\"\n").unwrap();
    assert!(wrong.problems().iter().any(|p| p.to_string().contains("one of sql, windows")), "{:?}", wrong.problems());
}

/// The Entra ID logins (PLAN-ENTRA section 6): `entra-cli` and `entra-token`, with the optional
/// tenant and account, written back as read. They take no password, and always check the
/// certificate: also behind SSH, where a profile naming no mode otherwise gets `prefer`. A mode
/// that does not check, a tenant that is no domain or GUID, and another engine's profile are
/// warned about.
#[test]
fn entra_logins_read_write_and_check_the_certificate() {
    let text = "[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"mssql\"\nssh = \"jump\"\nhost = \"x.database.windows.net\"\n\
                database = \"shop\"\nauth = \"entra-cli\"\ntenant = \"contoso.onmicrosoft.com\"\naccount = \"ann@contoso.com\"\n\n\
                [[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"mssql\"\nhost = \"h\"\nauth = \"entra-token\"\ntls = \"require\"\ntenant = \"a b\"\n\n\
                [[connection]]\nid = \"c\"\nname = \"C\"\nengine = \"mysql\"\nhost = \"h\"\nauth = \"az\"\n\n\
                [[connection]]\nid = \"d\"\nname = \"D\"\nengine = \"mssql\"\nhost = \"10.0.4.12\"\nauth = \"entra-cli\"\n\n\
                [[connection]]\nid = \"e\"\nname = \"E\"\nengine = \"mssql\"\nhost = \"10.0.4.12\"\nuser = \"report\"\n\n\
                [ssh.jump]\nhost = \"j\"\n";
    let f = ConnectionsFile::parse(text).unwrap();
    let a = f.connection("a").unwrap();
    assert_eq!((a.auth(), a.tenant.as_deref(), a.account.as_deref()), (DbAuth::EntraCli, Some("contoso.onmicrosoft.com"), Some("ann@contoso.com")));
    assert!(!a.uses_password());
    assert_eq!(a.tls(), TlsMode::Verify, "behind SSH too");
    assert_eq!(f.connection("b").unwrap().auth(), DbAuth::EntraToken);
    assert_eq!(f.connection("c").unwrap().auth(), DbAuth::Sql, "another engine logs in with its own login");
    assert!(f.connection("d").is_none(), "an Entra ID login to an IP address could never work");
    assert!(f.connection("e").is_some(), "a SQL login to an IP address is fine");
    assert!(is_ip_address("10.0.4.12") && is_ip_address("[::1]") && is_ip_address(" fe80::1 "));
    assert!(!is_ip_address("x.database.windows.net") && !is_ip_address("localhost") && !is_ip_address(""));
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    assert_eq!(
        problems,
        [
            "connection \"B\", field \"tls\": an Entra ID login always checks the certificate; set tls = \"verify\" or the login is refused",
            "connection \"B\", field \"tenant\": a domain or a GUID: letters, digits, '.' and '-' only",
            "connection \"C\", field \"auth\": only SQL Server and Azure Monitor Logs have an Entra ID login; the server's own login is used",
            "connection \"D\", field \"host\": an Entra ID login needs the server's name (….database.windows.net), not an IP address: the certificate and Azure's gateway go by the name",
        ]
    );
    let written = f.to_toml();
    assert!(written.contains("auth = \"entra-cli\"\ntenant = \"contoso.onmicrosoft.com\"\naccount = \"ann@contoso.com\"\n"), "{written}");
    assert_eq!(ConnectionsFile::parse(&written).unwrap().connection("a"), Some(a), "read back as written");
}

/// The MCP keys of PLAN-MCP section 9: off unless opted in, counts on unless turned
/// off, the schema list kept as written; defaults are not written, a wrong value says so.
#[test]
fn mcp_keys_read_write_and_reject() {
    let text = "[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"postgres\"\nhost = \"h\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nengine = \"mssql\"\nhost = \"h\"\nmcp = \"run\"\nmcp_schemas = [\"dbo\", \" \"]\nmcp_details = true\nmcp_counts = false\n\n[[connection]]\nid = \"c\"\nname = \"C\"\nengine = \"mysql\"\nhost = \"h\"\nmcp = \"always\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    let a = f.connection("a").unwrap().clone();
    assert_eq!((a.mcp, a.mcp_schemas.clone(), a.mcp_details, a.mcp_counts), (McpAccess::Off, None, false, true));
    assert!(SchemaLimit::of(&a).sees("anything"));
    let b = f.connection("b").unwrap().clone();
    assert_eq!(b.mcp, McpAccess::Run);
    assert_eq!(b.mcp_schemas.as_deref(), Some(&["dbo".to_string()][..]));
    assert!(b.mcp_details && !b.mcp_counts);
    let limit = SchemaLimit::of(&b);
    assert!(limit.sees("dbo") && !limit.sees("DBO") && !limit.sees("acme"));
    assert!(f.connection("c").is_none());
    let shown: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    assert_eq!(shown, ["connection \"C\", field \"mcp\": not one of off, schema, run"]);
    f.update_connection(a.clone()).unwrap();
    f.update_connection(b).unwrap();
    assert_eq!(f.to_toml(), text, "unchanged profiles write nothing");

    let mut a2 = a;
    a2.mcp = McpAccess::Schema;
    a2.mcp_schemas = Some(vec!["public".into(), "crm".into()]);
    f.update_connection(a2.clone()).unwrap();
    let out = f.to_toml();
    assert!(out.contains("mcp = \"schema\"\nmcp_schemas = [\"public\", \"crm\"]\n"), "{out}");
    assert!(!out.split("id = \"a\"").nth(1).unwrap().split("[[connection]]").next().unwrap().contains("mcp_counts"));
    assert_eq!(ConnectionsFile::parse(&out).unwrap().connection("a"), Some(&a2));
    for l in McpAccess::ALL {
        assert_eq!(McpAccess::parse(l.key()), Some(l));
    }
    assert!(McpAccess::Off < McpAccess::Schema && McpAccess::Schema < McpAccess::Run);
}

/// A direct connection verifies the certificate unless its profile says otherwise; one behind
/// SSH keeps `prefer`. The default is not written to the file.
#[test]
fn tls_default_depends_on_ssh() {
    let text = "[ssh.j]\nhost = \"jump\"\n\n[[connection]]\nid = \"d\"\nname = \"Direct\"\nengine = \"postgres\"\nhost = \"db\"\n\n[[connection]]\nid = \"s\"\nname = \"Tunnelled\"\nengine = \"mssql\"\nssh = \"j\"\nhost = \"10.0.0.1\"\n\n[[connection]]\nid = \"p\"\nname = \"Chosen\"\nengine = \"mysql\"\nhost = \"db\"\ntls = \"prefer\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert_eq!(f.connection("d").unwrap().tls(), TlsMode::Verify);
    assert_eq!(f.connection("s").unwrap().tls(), TlsMode::Prefer);
    assert_eq!(f.connection("p").unwrap().tls(), TlsMode::Prefer, "a written prefer stays");
    for id in ["d", "s", "p"] {
        let c = f.connection(id).unwrap().clone();
        f.update_connection(c).unwrap();
    }
    assert_eq!(f.to_toml(), text, "unchanged profiles write nothing");

    // Taking SSH away from a profile that names no mode makes it verify, without writing it.
    let mut s = f.connection("s").unwrap().clone();
    s.ssh = None;
    f.update_connection(s).unwrap();
    assert_eq!(f.connection("s").unwrap().tls(), TlsMode::Verify);
    // Adding SSH to one keeps prefer as its default; choosing verify there is written.
    let mut d = f.connection("d").unwrap().clone();
    d.ssh = Some("j".into());
    f.update_connection(d).unwrap();
    assert_eq!(f.connection("d").unwrap().tls(), TlsMode::Prefer);
    let mut d = f.connection("d").unwrap().clone();
    d.tls = Some(TlsMode::Verify);
    f.update_connection(d).unwrap();
    let out = f.to_toml();
    assert_eq!(out.matches("tls = ").count(), 2, "only the chosen modes are written: {out}");
    let back = ConnectionsFile::parse(&out).unwrap();
    assert_eq!(back.connections(), f.connections());

    // A new direct connection from a blank form verifies, and writes no mode.
    let mut n = Connection::new(Engine::Postgres);
    n.name = "New".into();
    n.host = Some("db.example".into());
    assert_eq!(n.tls(), TlsMode::Verify);
    let id = f.add_connection(n).unwrap();
    assert!(!f.to_toml().split(&format!("id = \"{id}\"")).nth(1).unwrap().contains("tls"));
}

/// Connections written as an inline array are read, edited, removed and saved like
/// `[[connection]]` tables.
#[test]
fn inline_connection_arrays_are_edited_in_place() {
    let text = "connection = [{ name = \"A\", engine = \"postgres\", host = \"h1\" }, { id = \"b\", name = \"B\", engine = \"mysql\", host = \"h2\" }]\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    assert!(f.needs_save(), "the generated id is written");
    let a = f.connections()[0].id.clone();
    let again = ConnectionsFile::parse(&f.to_toml()).unwrap();
    assert_eq!(again.connections()[0].id, a, "the id stays the same from start to start");
    let mut b = f.connection("b").unwrap().clone();
    b.host = Some("h3".into());
    f.update_connection(b).unwrap();
    assert!(f.remove_connection(&a).is_ok());
    let out = f.to_toml();
    assert!(out.contains("[[connection]]") && out.contains("host = \"h3\"") && !out.contains("h1"), "{out}");
    let back = ConnectionsFile::parse(&out).unwrap();
    assert_eq!(back.connections(), f.connections());
}

#[test]
fn syntax_errors_carry_the_line() {
    let err = ConnectionsFile::parse("[[connection]]\nname = \n").unwrap_err();
    assert!(err.to_string().contains("line 2"), "{err}");
}

#[test]
fn ids_are_unique_and_plain() {
    let mut taken = Vec::new();
    for _ in 0..200 {
        let id = generate_id(&taken.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(valid_id(&id) && id.len() == 6);
        assert!(!taken.contains(&id));
        taken.push(id);
    }
}

#[test]
fn save_writes_the_file() {
    let dir = std::env::temp_dir().join(format!("kvero-core-test-{}", generate_id(&[])));
    let path = dir.join("connections.toml");
    let mut f = ConnectionsFile::parse(PLAN_EXAMPLE).unwrap();
    f.save(&path).unwrap();
    let back = ConnectionsFile::load(&path).unwrap();
    assert_eq!(back.to_toml(), PLAN_EXAMPLE);
    assert!(ConnectionsFile::load(&dir.join("missing.toml")).unwrap().connections().is_empty());

    // A temporary file left from a crash, made with the usual mode, does not hand its mode on.
    std::fs::write(dir.join("connections.toml.tmp"), "stale").unwrap();
    f.save(&path).unwrap();
    if let Some(m) = kvero_platform::paths::mode(&path) {
        assert_eq!(m, 0o600);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The temporary files of saves to `path` beside it, under way or left over.
fn temporary_files(path: &Path) -> Vec<PathBuf> {
    paths::temporary_files(path, NewFile::Private.suffix())
}

/// Each save writes a temporary file of its own, made new: none is a fixed name that another
/// save, or a link left there, shares. Those of a process that is gone are removed.
#[test]
fn saves_use_temporary_files_of_their_own() {
    let dir = std::env::temp_dir().join(format!("kvero-core-test-{}", generate_id(&[])));
    let path = dir.join("connections.toml");
    kvero_platform::paths::create_private_dir(&dir).unwrap();
    // A fixed name another save would have used, and one left by a crashed process.
    std::fs::write(dir.join("connections.toml.tmp"), "not ours").unwrap();
    let stale = dir.join(".connections.toml.4294967295-0.kvero-tmp");
    std::fs::write(&stale, "stale").unwrap();
    let mut f = ConnectionsFile::parse(PLAN_EXAMPLE).unwrap();
    f.save(&path).unwrap();
    assert_eq!(ConnectionsFile::load(&path).unwrap().to_toml(), PLAN_EXAMPLE);
    assert_eq!(std::fs::read_to_string(dir.join("connections.toml.tmp")).unwrap(), "not ours");
    assert!(!stale.exists(), "the crashed process's temporary file is removed");
    assert!(temporary_files(&path).is_empty(), "{:?}", temporary_files(&path));
    // Saves under way at once each have their own.
    let a = Replacement::create(&path, NewFile::Private.suffix(), true).unwrap();
    let b = Replacement::create(&path, NewFile::Private.suffix(), true).unwrap();
    assert_ne!(a.part(), b.part());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// B37: a symlinked connections.toml stays a link, and the file it points to is the one
/// written, also through a chain of links.
#[cfg(unix)]
#[test]
#[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
fn saving_through_a_symlink_keeps_the_link() {
    let dir = std::env::temp_dir().join(format!("kvero-core-test-{}", generate_id(&[])));
    let real = dir.join("dotfiles").join("connections.toml");
    kvero_platform::paths::create_private_dir(real.parent().unwrap()).unwrap();
    std::fs::write(&real, PLAN_EXAMPLE).unwrap();
    let config = dir.join("config");
    kvero_platform::paths::create_private_dir(&config).unwrap();
    let link = config.join("connections.toml");
    std::fs::soft_link("../dotfiles/connections.toml", &link).unwrap();
    let second = config.join("second.toml");
    std::fs::soft_link("connections.toml", &second).unwrap();

    for path in [&link, &second] {
        let mut f = ConnectionsFile::load(path).unwrap();
        let id = f.connections()[0].id.clone();
        assert!(f.remove_connection(&id).is_ok());
        f.save(path).unwrap();
        assert!(std::fs::symlink_metadata(path).unwrap().file_type().is_symlink(), "{}", path.display());
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), f.to_toml());
        assert!(temporary_files(&real).is_empty() && temporary_files(path).is_empty());
    }
    assert!(ConnectionsFile::load(&real).unwrap().connections().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// B24 and B25: a `connection` or `ssh` entry of a shape edits cannot be written to is
/// reported, and edits are refused rather than saved over it.
#[test]
fn unusable_shapes_are_reported_and_never_written_over() {
    let mut new = Connection::new(Engine::Postgres);
    new.name = "New".into();
    new.host = Some("db.example".into());

    for text in ["[connection]\nid = \"abc123\"\nname = \"ERP\"\nengine = \"postgres\"\nhost = \"10.0.0.5\"\n", "connection = \"oops\"\n"] {
        let mut f = ConnectionsFile::parse(text).unwrap();
        assert!(f.problems().iter().any(|p| p.field() == Some("connection") && p.severity == Severity::Skipped), "{:?}", f.problems());
        assert!(f.add_connection(new.clone()).is_err(), "{text}");
        assert_eq!(f.to_toml(), text);
    }

    let text = "[[ssh]]\nhost = \"jump.example\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(f.problems().iter().any(|p| p.field() == Some("ssh")), "{:?}", f.problems());
    let p = SshProfile { name: "jump".into(), host: "jump.example".into(), ..SshProfile::default() };
    assert!(f.add_ssh(p.clone()).is_err());
    assert_eq!(f.to_toml(), text);
    // Connections are still saved: the `[[ssh]]` stays as written.
    assert!(f.add_connection(new.clone()).is_ok());
    assert!(f.to_toml().starts_with(text), "{}", f.to_toml());

    // An inline array that holds something other than a table.
    let text = "connection = [{ id = \"a\", name = \"A\", engine = \"postgres\", host = \"h1\" }, { id = \"b\", name = \"B\", engine = \"mysql\", host = \"h2\" }, \"oops\"]\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert_eq!(f.connections().len(), 2);
    let shown: Vec<String> = f.problems().iter().map(Problem::to_string).collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].starts_with("connection \"#3\": expected a table"), "{shown:?}");
    let mut b = f.connection("b").unwrap().clone();
    b.host = Some("h3".into());
    assert!(f.update_connection(b).is_err());
    assert_eq!(f.connection("b").unwrap().host.as_deref(), Some("h2"));
    assert!(f.add_connection(new.clone()).is_err());
    assert!(f.remove_connection("a").is_err());
    assert!(f.duplicate_connection("a").is_err());
    assert_eq!(f.connections().len(), 2);
    assert_eq!(f.to_toml(), text);

    // An empty inline array holds nothing to lose.
    let mut f = ConnectionsFile::parse("connection = []\n").unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let id = f.add_connection(new.clone()).unwrap();
    assert!(ConnectionsFile::parse(&f.to_toml()).unwrap().connection(&id).is_some(), "{}", f.to_toml());

    // A skipped SSH profile is not written over by a new one of the same name.
    let text = "[ssh.jump]\nhost = \"jump.example\"\nauth = \"bogus\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(f.ssh_profiles().is_empty());
    assert!(f.add_ssh(p).is_err());
    assert_eq!(f.to_toml(), text);
}

/// B36: an entry skipped as broken that shares its id with the loaded one is neither changed
/// nor removed in its place.
#[test]
fn edits_reach_the_loaded_entry_when_a_broken_one_shares_its_id() {
    let text = "[[connection]]\nid = \"abc123\"\nname = \"Broken\"\nengine = \"postgres\"\nhost = \"old\"\nport = 70000\n\n[[connection]]\nid = \"abc123\"\nname = \"ERP\"\nengine = \"postgres\"\nhost = \"erp\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert_eq!(f.connections().len(), 1);
    let mut c = f.connection("abc123").unwrap().clone();
    assert_eq!(c.name, "ERP");
    c.host = Some("erp2".into());
    f.update_connection(c).unwrap();
    let out = f.to_toml();
    assert!(out.contains("host = \"old\"\nport = 70000") && out.contains("host = \"erp2\""), "{out}");
    assert!(f.remove_connection("abc123").is_ok());
    let out = f.to_toml();
    assert!(out.contains("name = \"Broken\"") && !out.contains("ERP"), "{out}");
    // The deleted connection stays deleted on the next start.
    assert!(ConnectionsFile::parse(&out).unwrap().connections().is_empty());
}

/// Each keyword's trait items are its own, each of its words reads as its value and as no
/// other, and an edit keeps the user's spelling of a word while it means the same: only the
/// field that changed is written.
#[test]
fn keywords_keep_the_users_spelling() {
    fn same<K: Keyword + std::fmt::Debug>(own: &[K]) {
        assert_eq!(<K as Keyword>::all().collect::<Vec<_>>(), own);
        for &k in own {
            assert_eq!(<K as Keyword>::parse(<K as Keyword>::key(k)), Some(k));
        }
        for (k, words) in K::WORDS {
            for w in *words {
                assert_eq!(K::parse(&format!(" {} ", w.to_uppercase())), Some(*k), "{w}");
                assert_eq!(K::WORDS.iter().filter(|(_, ws)| ws.contains(w)).count(), 1, "{w}");
            }
        }
    }
    same(&Engine::ALL);
    same(&Env::ALL);
    same(&McpAccess::ALL);
    same(&SshAuth::ALL);
    same(&SshVia::ALL);
    same(&TlsMode::ALL);

    let text = "[ssh.j]\nhost = \"jump\"\nauth = \"Agent\"\nvia = \"russh\"\n\n[[connection]]\nid = \"a\"\nname = \"A\"\nenv = \"production\"\nengine = \"postgresql\"\nssh = \"j\"\nhost = \"db\"\ntls = \"verify-full\"\nmcp = \"none\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let c = f.connection("a").unwrap().clone();
    assert_eq!((c.env, c.engine, c.tls, c.mcp), (Some(Env::Prod), Engine::Postgres, Some(TlsMode::Verify), McpAccess::Off));
    let p = f.ssh_profile("j").unwrap().clone();
    assert_eq!((p.auth, p.via), (SshAuth::Agent, SshVia::Builtin));
    f.update_connection(c.clone()).unwrap();
    f.update_ssh("j", p.clone()).unwrap();
    assert_eq!(f.to_toml(), text, "unchanged profiles write nothing");

    f.update_connection(Connection { port: Some(5433), ..c }).unwrap();
    f.update_ssh("j", SshProfile { via: SshVia::System, ..p }).unwrap();
    let out = f.to_toml();
    let expect = text.replace("russh", "system").replace("mcp = \"none\"\n", "mcp = \"none\"\nport = 5433\n");
    assert_eq!(out, expect);
}

/// The "is not one of" messages list what the reader accepts, `via` included.
#[test]
fn wrong_words_are_named_with_the_choices() {
    let text = "[ssh.j]\nhost = \"jump\"\nvia = \"putty\"\n\n[ssh.k]\nhost = \"jump\"\nauth = \"kerberos\"\n\n[[connection]]\nid = \"a\"\nname = \"A\"\nengine = \"postgres\"\nhost = \"db\"\nenv = \"qa\"\n\n[[connection]]\nid = \"b\"\nname = \"B\"\nhost = \"db\"\n";
    let f = ConnectionsFile::parse(text).unwrap();
    let shown: Vec<String> = f.problems().iter().map(Problem::to_string).collect();
    assert_eq!(
        shown,
        [
            "SSH profile \"j\", field \"via\": not one of builtin, system",
            "SSH profile \"k\", field \"auth\": not one of agent, key, password",
            "connection \"A\", field \"env\": not one of prod, staging, dev",
            "connection \"B\", field \"engine\": missing; one of postgres, mssql, mysql, sqlite, azure-logs",
        ]
    );
    assert_eq!(f.problems()[0].ssh_field(), Some(SshField::Via));
    assert_eq!(f.problems()[2].conn_field(), Some(ConnField::Env));
}

/// A profile whose file names no TLS mode still names none after an edit, whatever its SSH
/// setting becomes; one that names the default mode keeps naming it.
#[test]
fn a_profile_naming_no_tls_mode_names_none_after_an_edit() {
    let text = "[ssh.j]\nhost = \"jump\"\n\n[[connection]]\nid = \"s\"\nname = \"Tunnelled\"\nengine = \"postgres\"\nssh = \"j\"\nhost = \"10.0.0.1\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    let mut s = f.connection("s").unwrap().clone();
    assert_eq!((s.tls, s.tls()), (None, TlsMode::Prefer));
    s.ssh = None;
    s.port = Some(5433);
    f.update_connection(s).unwrap();
    let s = f.connection("s").unwrap().clone();
    assert_eq!((s.tls, s.tls()), (None, TlsMode::Verify));
    assert!(!f.to_toml().contains("tls"), "{}", f.to_toml());

    // Naming the mode that is the default is written, and read back as named.
    f.update_connection(Connection { ssh: Some("j".into()), tls: Some(TlsMode::Prefer), ..s }).unwrap();
    assert!(f.to_toml().contains("tls = \"prefer\""), "{}", f.to_toml());
    let back = ConnectionsFile::parse(&f.to_toml()).unwrap();
    assert_eq!(back.connection("s").unwrap().tls, Some(TlsMode::Prefer));
}

/// A connection without an id in an array that can't take one gets an id made from its place,
/// so an edit elsewhere (which reads the file again) leaves it as it was.
#[test]
fn stand_in_ids_stay_through_an_edit() {
    let text = "connection = [{ name = \"A\", engine = \"postgres\", host = \"h1\" }, { id = \"entry-1\", name = \"B\", engine = \"mysql\", host = \"h2\" }, \"oops\"]\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(!f.needs_save(), "nothing can be written to the array");
    let ids: Vec<String> = f.connections().iter().map(|c| c.id.clone()).collect();
    assert_eq!(ids, ["entry-1-2", "entry-1"]);
    f.add_ssh(SshProfile { name: "j".into(), host: "jump".into(), ..SshProfile::default() }).unwrap();
    assert_eq!(f.connections().iter().map(|c| c.id.clone()).collect::<Vec<_>>(), ids);
    assert_eq!(ConnectionsFile::parse(text).unwrap().connections()[0].id, ids[0], "and from start to start");
}

/// A command written where a script's name belongs may hold a password: no problem repeats it,
/// neither the file's nor the form's.
#[test]
fn a_command_in_the_place_of_a_script_is_not_repeated() {
    for command in ["/opt/vpn/up.sh --password hunter2", "vpn-up hunter2", "PASS=hunter2", "https://ops:hunter2@vpn"] {
        let text = format!(
            "[ssh.jump]\nhost = \"j\"\nbefore = \"{command}\"\n\n[azure.global]\nbefore = \"{command}\"\n\n\
             [[connection]]\nid = \"c1\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"h\"\nbefore = \"{command}\"\n"
        );
        let mut f = ConnectionsFile::parse(&text).unwrap();
        let mut said: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
        assert_eq!(said.len(), 3, "{said:?}");
        said.extend(f.validate_connection(&f.connection("c1").unwrap().clone()).iter().map(|p| p.to_string()));
        said.extend(f.validate_ssh(&f.ssh_profile("jump").unwrap().clone(), Some("jump")).iter().map(|p| p.to_string()));
        assert_eq!(said.len(), 5, "{said:?}");
        let refused = f.set_azure(Cloud::Global, &AzScope::View, AzField::Before, Some(AzValue::Text(command.into()))).unwrap_err();
        said.extend(refused.iter().map(|p| p.to_string()));
        for s in said {
            assert!(s.contains("no script of that name") && !s.contains("hunter2"), "{s}");
        }
    }
}

/// An SSH profile `name` that jumps through `jump`.
fn hop(name: &str, jump: Option<&str>) -> SshProfile {
    SshProfile { name: name.into(), host: format!("{name}.example"), jump: jump.map(Into::into), ..SshProfile::default() }
}

/// Q13: the one way jump hosts are followed. A chain ends at a profile without a jump, however
/// long; a profile that jumps through itself and a ring are loops through the profile that comes
/// round again; a name no profile has is missing, whether it is the first or a jump.
#[test]
fn jump_chains_end_loop_or_miss() {
    let names = |c: Vec<&SshProfile>| c.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    let long: Vec<SshProfile> = (1..=20).map(|i| hop(&format!("p{i}"), (i < 20).then(|| format!("p{}", i + 1)).as_deref())).collect();
    assert_eq!(names(jump_chain(&long, "p1").unwrap()), (1..=20).map(|i| format!("p{i}")).collect::<Vec<_>>());
    assert_eq!(names(jump_chain(&long, "p20").unwrap()), ["p20"]);

    let broken = [hop("self", Some("self")), hop("a", Some("b")), hop("b", Some("a")), hop("into", Some("a")), hop("gap", Some("gone"))];
    assert_eq!(jump_chain(&broken, "self"), Err(JumpError::Loop("self".into())));
    assert_eq!(jump_chain(&broken, "a"), Err(JumpError::Loop("a".into())));
    assert_eq!(jump_chain(&broken, "into"), Err(JumpError::Loop("a".into())));
    assert_eq!(jump_chain(&broken, "gap"), Err(JumpError::Missing("gone".into())));
    assert_eq!(jump_chain(&broken, "nowhere"), Err(JumpError::Missing("nowhere".into())));
    assert_eq!(JumpError::Loop("a".into()).to_string(), "jump hosts loop through \"a\"");
    assert_eq!(JumpError::Missing("gone".into()).to_string(), "no SSH profile \"gone\"");
    let login = JumpError::Missing("ops:hunter2@jump".into()).to_string();
    assert!(login.contains("no SSH profile") && !login.contains("hunter2") && !login.contains("ops"), "{login}");
}

/// Q13: what the file says about each: a loop skips the profile and those that jump into it, a
/// jump to a missing profile is reported and the profile kept, and a long chain is fine. An
/// edit that would make a loop is refused.
#[test]
fn broken_jump_chains_in_the_file() {
    let mut text =
        String::from("[ssh.self]\nhost = \"s\"\njump = \"self\"\n\n[ssh.gap]\nhost = \"g\"\njump = \"gone\"\n\n[ssh.into]\nhost = \"i\"\njump = \"self\"\n");
    for i in 1..=20 {
        text.push_str(&format!("\n[ssh.p{i}]\nhost = \"h{i}\"\n"));
        if i < 20 {
            text.push_str(&format!("jump = \"p{}\"\n", i + 1));
        }
    }
    let mut f = ConnectionsFile::parse(&text).unwrap();
    let shown: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    assert_eq!(
        shown,
        [
            "SSH profile \"self\", field \"jump\": jump hosts loop through \"self\"",
            "SSH profile \"gap\", field \"jump\": no SSH profile \"gone\"",
            "SSH profile \"into\", field \"jump\": jump hosts loop through \"self\"",
        ]
    );
    let kept: Vec<&str> = f.ssh_profiles().iter().map(|p| p.name.as_str()).collect();
    let expected: Vec<String> = std::iter::once("gap".to_string()).chain((1..=20).map(|i| format!("p{i}"))).collect();
    assert_eq!(kept, expected);

    let refused = f.add_ssh(hop("me", Some("me"))).unwrap_err();
    assert!(refused.iter().any(|p| p.to_string() == "SSH profile \"me\", field \"jump\": jump hosts loop through \"me\""), "{refused:?}");
    let refused = f.update_ssh("p20", hop("p20", Some("p1"))).unwrap_err();
    assert_eq!(refused.iter().map(ToString::to_string).collect::<Vec<_>>(), ["SSH profile \"p20\", field \"jump\": jump hosts loop through \"p20\""]);
}

/// A jump the form names that no profile has is said once, as stopping the save: it was said a
/// second time as a note, which the form showed in its place. A profile missing further down
/// the chain is a note, as in the file, and one that jumps through itself is a loop.
#[test]
fn a_missing_jump_is_said_once() {
    let f = ConnectionsFile::parse("[ssh.gap]\nhost = \"g\"\njump = \"gone\"\n").unwrap();
    let said = |p: SshProfile| f.validate_ssh(&p, None).iter().map(|q| (q.to_string(), q.severity)).collect::<Vec<_>>();
    assert_eq!(said(hop("new", Some("nowhere"))), [("SSH profile \"new\", field \"jump\": no SSH profile \"nowhere\"".to_string(), Severity::Skipped)]);
    assert_eq!(said(hop("new", Some("gap"))), [("SSH profile \"new\", field \"jump\": no SSH profile \"gone\"".to_string(), Severity::Warning)]);
    assert_eq!(said(hop("me", Some("me"))), [("SSH profile \"me\", field \"jump\": jump hosts loop through \"me\"".to_string(), Severity::Skipped)]);
}

/// A note does not stop a save: a profile that jumps through one whose own jump is missing is
/// added and changed, as the same chain read from the file is kept with its note. A problem
/// that skips the profile still stops it.
#[test]
fn a_note_does_not_stop_saving_a_profile() {
    let mut f = ConnectionsFile::parse("[ssh.gap]\nhost = \"g\"\njump = \"gone\"\n").unwrap();
    f.add_ssh(hop("new", Some("gap"))).unwrap();
    assert!(f.ssh_profile("new").is_some());
    f.update_ssh("new", hop("renamed", Some("gap"))).unwrap();
    assert!(f.ssh_profile("renamed").is_some() && f.ssh_profile("new").is_none());
    let refused = f.add_ssh(hop("other", Some("nowhere"))).unwrap_err();
    assert!(refused.iter().all(|p| p.severity == Severity::Skipped), "{refused:?}");
    assert!(f.ssh_profile("other").is_none());
}

/// A profile's labels (name, group, environment, the MCP keys) are not where it connects: a
/// relabelled profile has the same place, and takes nothing else over. Anything else, as the
/// login or the TLS mode in effect, is part of the place.
#[test]
fn labels_are_not_the_place() {
    let mut a = Connection::new(crate::driver::Engine::Postgres);
    (a.id, a.host, a.user) = ("k3f9q2".into(), Some("db".into()), Some("app".into()));
    let labels = Connection {
        name: "Shop".into(),
        group: Some("ACME".into()),
        env: Some(Env::Prod),
        mcp: McpAccess::Run,
        mcp_schemas: Some(vec!["sales".into()]),
        mcp_details: true,
        mcp_counts: false,
        ..a.clone()
    };
    assert_eq!(labels.place(), a.place(), "labels alone change no place");
    let b = Connection { host: Some("elsewhere".into()), ..labels.clone() };
    assert_ne!(a.place(), b.place());
    let mut c = a.clone();
    c.relabel(&b);
    assert_eq!(c.place(), a.place(), "the labels moved, the place stayed");
    assert_eq!((c.name.as_str(), c.env, c.mcp, c.mcp_counts), ("Shop", Some(Env::Prod), McpAccess::Run, false));
    assert_ne!(Connection { user: Some("admin".into()), ..a.clone() }.place(), a.place());
    assert_ne!(Connection { auth: DbAuth::Windows, ..a.clone() }.place(), a.place(), "another login");
    assert_eq!(Connection { tls: Some(a.default_tls()), ..a.clone() }.place(), a.place(), "the default named or not");
    // The script before connecting acts before a new session only, so it changes none that is
    // open, and goes over with the labels.
    let scripted = Connection { before: Some("acme-firewall".into()), ..a.clone() };
    assert_eq!(scripted.place(), a.place());
    let mut d = a.clone();
    d.relabel(&scripted);
    assert_eq!(d.before.as_deref(), Some("acme-firewall"));
    // Allowing outdated TLS is neither: it changes no place, and does not go over either.
    let legacy = Connection { tls_legacy: true, ..a.clone() };
    assert_eq!(legacy.place(), a.place());
    d.relabel(&legacy);
    assert!(!d.tls_legacy);
}

/// The readers know a key by reading it: every field of a profile is known whatever its value,
/// and any other key is warned about, an SSH profile's `name` too (the table's own name is its
/// name).
#[test]
fn every_field_is_known_and_nothing_else() {
    let mut text = String::from("[ssh.box]\n");
    for f in crate::config::SshField::ALL {
        text += &format!("{} = 1\n", f.key());
    }
    text += "extra = 1\n\n[script.go]\n";
    for f in ScriptField::ALL {
        text += &format!("{} = 1\n", f.key());
    }
    text += "extra = 1\n\n[[connection]]\n";
    for f in ConnField::ALL {
        text += &format!("{} = 1\n", f.key());
    }
    text += "extra = 1\n";
    let f = ConnectionsFile::parse(&text).unwrap();
    let unknown: Vec<String> = f.problems().iter().filter(|p| p.message.contains("unknown")).map(|p| p.to_string()).collect();
    assert_eq!(
        unknown,
        [
            "script \"go\", field \"name\": unknown field, ignored",
            "script \"go\", field \"extra\": unknown field, ignored",
            "SSH profile \"box\", field \"name\": unknown field, ignored",
            "SSH profile \"box\", field \"extra\": unknown field, ignored",
            "connection \"#1\", field \"extra\": unknown field, ignored",
        ]
    );
}

const AZURE_EXAMPLE: &str = r#"[[connection]]
id = "k3m9tq"
name = "Shop telemetry"
engine = "azure-logs"
app_id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"   # an App Insights resource's Application ID
# tenant = "contoso.onmicrosoft.com"
timespan = "P1D"                  # the time range of new tabs
wait = 180                        # server-side timeout in seconds
env = "prod"

[[connection]]
id = "w0rksp"
name = "Shop logs"
engine = "log-analytics"
workspace = "BBBBBBBB-2222-4222-8222-BBBBBBBBBBBB"
auth = "entra-cli"
tenant = "contoso.onmicrosoft.com"
account = "ann@contoso.com"
timespan = "query"
endpoint = "https://api.loganalytics.io/"
tls_ca = "~/ca.pem"
ssh = "jump"

[ssh.jump]
host = "j"
"#;

/// An Azure Monitor Logs profile (PLAN-APPINSIGHTS section 8): its target, the Azure CLI's
/// token as its only login (also when `auth` is not written), its time range and timeout with
/// their defaults, and an endpoint; read and written back as the user wrote it, comments too.
#[test]
fn azure_logs_profiles_read_and_write_back() {
    let mut f = ConnectionsFile::parse(AZURE_EXAMPLE).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let a = f.connection("k3m9tq").unwrap().clone();
    assert_eq!(a.engine, Engine::AzureLogs);
    assert_eq!(a.azure_target(), Some(AzureTarget::App("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into())));
    assert_eq!((a.auth, a.auth(), a.uses_password()), (DbAuth::EntraCli, DbAuth::EntraCli, false), "auth defaults to the Azure CLI");
    assert_eq!((a.timespan(), a.wait(), a.tls()), (TimeRange::parse("P1D").unwrap(), 180, TlsMode::Verify));
    assert_eq!(a.effective_port(), None, "an API's URL names its port");
    let w = f.connection("w0rksp").unwrap();
    assert_eq!(w.azure_target(), Some(AzureTarget::Workspace("BBBBBBBB-2222-4222-8222-BBBBBBBBBBBB".into())));
    assert_eq!((w.timespan(), w.wait()), (TimeRange::Query, crate::config::DEFAULT_WAIT));
    assert_eq!(w.tls(), TlsMode::Verify, "behind SSH too");
    assert_eq!(f.to_toml(), AZURE_EXAMPLE, "nothing changes on reading");

    let edited = Connection { timespan: TimeRange::parse("PT30M"), wait: Some(600), ..a };
    f.update_connection(edited.clone()).unwrap();
    let written = f.to_toml();
    assert!(
        written.contains("timespan = \"PT30M\"                  # the time range of new tabs\nwait = 600                        # server-side timeout"),
        "{written}"
    );
    assert!(!written.contains("auth = \"entra-cli\"\ntimespan"), "the default login is not written: {written}");
    assert_eq!(ConnectionsFile::parse(&written).unwrap().connection("k3m9tq"), Some(&edited), "read back as written");
}

/// The API's URL and token resource per target and cloud, and an endpoint in place of the API's
/// host.
#[test]
fn azure_targets_give_url_and_resource() {
    let app = AzureTarget::App("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
    assert_eq!(app.base_url(Cloud::Global, None), "https://api.applicationinsights.io/v1/apps/aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    assert_eq!(app.resource(Cloud::Global), "https://api.applicationinsights.io");
    assert_eq!(app.base_url(Cloud::China, None), "https://api.applicationinsights.azure.cn/v1/apps/aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    assert_eq!(app.resource(Cloud::China), "https://api.applicationinsights.azure.cn");
    assert_eq!(app.label(), "App Insights");
    let ws = AzureTarget::Workspace("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
    assert_eq!(ws.base_url(Cloud::Global, None), "https://api.loganalytics.azure.com/v1/workspaces/bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
    assert_eq!(ws.resource(Cloud::Global), "https://api.loganalytics.io");
    assert_eq!(ws.base_url(Cloud::China, None), "https://api.loganalytics.azure.cn/v1/workspaces/bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
    assert_eq!(ws.resource(Cloud::China), "https://api.loganalytics.azure.cn");
    for cloud in Cloud::ALL {
        assert_eq!(ws.base_url(cloud, Some("https://127.0.0.1:8443/")), "https://127.0.0.1:8443/v1/workspaces/bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
        assert_eq!(ws.base_url(cloud, Some("https://fake.test/azure")), "https://fake.test/azure/v1/workspaces/bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
    }
    assert_eq!(ws.id(), "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
    let mut c = Connection::new(Engine::Postgres);
    c.app_id = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
    assert_eq!(c.azure_target(), None, "only Azure Monitor Logs has a target");
    assert!(valid_guid("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa") && valid_guid("AAAAAAAA-1111-4111-8111-AAAAAAAAAAAA"));
    for bad in ["", "aaaaaaaa", "aaaaaaaa111141118111aaaaaaaaaaaa", "aaaaaaaa-1111-4111-8111-aaaaaaaaaaag", "{aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa}"] {
        assert!(!valid_guid(bad), "{bad}");
    }
    assert!(valid_endpoint("https://127.0.0.1:8443", Cloud::Global) && valid_endpoint("https://api.loganalytics.io/", Cloud::Global));
    for bad in ["http://localhost", "https://", "https://:1", "https://u:p@localhost", "https://localhost/?a", "https://local host", "ftp://localhost"] {
        assert!(!valid_endpoint(bad, Cloud::Global) && !valid_endpoint(bad, Cloud::China), "{bad}");
    }
}

/// Every request sends the Azure CLI's token for the Azure Monitor API of the profile's cloud,
/// so an endpoint names only that API's hosts, or this computer for the tests' fake server; its
/// port and path are free. Any other host, a look-alike name or another cloud's API (which wants
/// another token) is refused, and the message says why.
#[test]
fn an_endpoint_names_only_azure_monitor_or_this_computer() {
    for good in [
        "https://api.loganalytics.azure.com",
        "https://api.loganalytics.io/",
        "https://API.ApplicationInsights.io:443/some/path",
        "https://localhost:8443",
        "https://127.0.0.1:8443/azure",
        "https://127.7.8.9",
        "https://[::1]:8443",
    ] {
        assert_eq!(endpoint_problem(good, Cloud::Global, None), None, "{good}");
    }
    for bad in [
        "https://collector.example.net",
        "https://api.loganalytics.io.example.net",
        "https://203.0.113.7:8443/v1",
        "https://api.loganalytics.us",
        "https://api.loganalytics.azure.cn",
        "https://localhost.example.net",
        "https://[::ffff:127.0.0.1]",
        "https://0.0.0.0:8443",
    ] {
        let why =
            endpoint_problem(bad, Cloud::Global, None).unwrap_or_else(|| panic!("{bad} passes: the token for https://api.loganalytics.io would be sent there"));
        assert!(
            why.starts_with("the Azure CLI's token for Azure Monitor in Global Azure would be sent to ") && why.contains("api.loganalytics.azure.com"),
            "{bad}: {why}"
        );
    }
    for bad in ["https://localhost:port", "https://[::1]x", "https://[::1", "https://api.loganalytics.io:99999"] {
        assert_eq!(
            endpoint_problem(bad, Cloud::Global, None).as_deref(),
            Some("not an https:// URL of a host (and a path), without a user, query or fragment"),
            "{bad}"
        );
    }
}

/// A profile in Azure in China names that cloud's two API hosts or this computer; global Azure's
/// hosts are refused there, as its token is China's. A host of the other cloud's API is refused
/// with the `cloud` that reaches it.
#[test]
fn an_endpoint_follows_the_profiles_cloud() {
    for good in ["https://api.loganalytics.azure.cn", "https://API.ApplicationInsights.azure.cn/v1", "https://localhost:8443", "https://[::1]:8443"] {
        assert_eq!(endpoint_problem(good, Cloud::China, None), None, "{good}");
    }
    for bad in [
        "https://api.loganalytics.io",
        "https://api.applicationinsights.io",
        "https://api.loganalytics.azure.com",
        "https://api.loganalytics.azure.cn.example.net",
    ] {
        let why = endpoint_problem(bad, Cloud::China, None).unwrap_or_else(|| panic!("{bad} passes in China"));
        assert!(
            why.starts_with("the Azure CLI's token for Azure Monitor in Azure in China (21Vianet) would be sent to ")
                && why.contains("only api.loganalytics.azure.cn, api.applicationinsights.azure.cn may be named"),
            "{bad}: {why}"
        );
    }
    assert!(
        endpoint_problem("https://api.loganalytics.io", Cloud::China, None)
            .unwrap()
            .ends_with("; api.loganalytics.io is the API of Global Azure, which cloud = \"global\" chooses")
    );
    assert!(
        endpoint_problem("https://api.applicationinsights.azure.cn", Cloud::Global, None)
            .unwrap()
            .ends_with("; api.applicationinsights.azure.cn is the API of Azure in China (21Vianet), which cloud = \"china\" chooses")
    );
    assert!(!endpoint_problem("https://collector.example.net", Cloud::China, None).unwrap().contains("cloud ="), "no cloud reaches it");
}

/// Behind an SSH host `localhost` is that host's own, so the token must not go there: the
/// reader leaves out a profile with `ssh` and an endpoint on this computer, the form does not
/// save it, and a connect refuses it before a token is asked for. A query API's own host is
/// reached through SSH as without.
#[test]
fn an_endpoint_on_this_computer_is_refused_behind_ssh() {
    let guid = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
    let entry = |id: &str, endpoint: &str, ssh: &str| {
        format!("[[connection]]\nid = \"{id}\"\nname = \"{id}\"\nengine = \"azure-logs\"\napp_id = \"{guid}\"\nendpoint = \"{endpoint}\"\n{ssh}\n")
    };
    let text = [
        "[ssh.jump]\nhost = \"jump.example\"\n\n".to_string(),
        entry("near", "https://localhost:8443", ""),
        entry("name", "https://LOCALHOST:8443", "ssh = \"jump\""),
        entry("v4", "https://127.7.8.9/azure", "ssh = \"jump\""),
        entry("v6", "https://[::1]:8443", "ssh = \"jump\"\ncloud = \"china\""),
        entry("api", "https://api.loganalytics.io", "ssh = \"jump\""),
    ]
    .concat();
    let f = ConnectionsFile::parse(&text).unwrap();
    assert_eq!(f.connections().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["near", "api"]);
    let why = |host: &str| {
        format!(
            "behind the SSH profile \"jump\", {host} is the SSH host's own, and what listens there would get the Azure CLI's token: \
             leave the endpoint out, or connect without SSH"
        )
    };
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    let of = |id: &str, host: &str| format!("connection \"{id}\", field \"endpoint\": {}", why(host));
    assert_eq!(problems, [of("name", "localhost"), of("v4", "127.7.8.9"), of("v6", "::1")]);

    let c = Connection { ssh: Some("jump".into()), ..f.connection("near").unwrap().clone() };
    let refused: Vec<String> = f.validate_connection(&c).iter().map(ToString::to_string).collect();
    assert_eq!(refused, [of("near", "localhost")], "the form says it at the field");
    let mut edited = f.clone();
    assert!(edited.update_connection(c.clone()).is_err(), "and does not save it");
    let e = connect_check(&c).unwrap_err();
    assert_eq!((e.stage, e.message), (Stage::Tcp, format!("the endpoint cannot be used: {}", why("localhost"))));
    assert!(connect_check(f.connection("api").unwrap()).is_ok());
    let elsewhere = endpoint_problem("https://collector.example.net", Cloud::Global, Some("jump")).unwrap();
    assert!(!elsewhere.contains("this computer"), "not offered behind SSH: {elsewhere}");
}

/// `cloud` is read in Azure's words and the Azure CLI's, written only when it is not global
/// Azure, and used by Azure Monitor Logs alone.
#[test]
fn the_cloud_is_read_written_and_azure_monitors_alone() {
    let entry = |id: &str, engine: &str, body: &str| format!("[[connection]]\nid = \"{id}\"\nname = \"{id}\"\nengine = \"{engine}\"\n{body}\n");
    let guid = "app_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"";
    let text = [
        entry("cn", "azure-logs", &format!("{guid}\ncloud = \"china\"")),
        entry("cn2", "azure-logs", &format!("{guid}\ncloud = \"AzureChinaCloud\"")),
        entry("gl", "azure-logs", &format!("{guid}\ncloud = \"public\"")),
        entry("none", "azure-logs", guid),
        entry("gov", "azure-logs", &format!("{guid}\ncloud = \"usgov\"")),
        entry("pg", "postgres", "host = \"h\"\ncloud = \"china\""),
    ]
    .concat();
    let f = ConnectionsFile::parse(&text).unwrap();
    let cloud = |id: &str| f.connection(id).unwrap().cloud;
    assert_eq!([cloud("cn"), cloud("cn2"), cloud("gl"), cloud("none")], [Cloud::China, Cloud::China, Cloud::Global, Cloud::Global]);
    assert!(f.connection("gov").is_none(), "a cloud Kvero does not know is not taken for another");
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    assert_eq!(problems, ["connection \"gov\", field \"cloud\": not one of global, china", "connection \"pg\", field \"cloud\": not used by PostgreSQL",]);

    let mut f = ConnectionsFile::parse("").unwrap();
    let mut c = Connection::new(Engine::AzureLogs);
    c.name = "telemetry".into();
    c.workspace = Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
    f.add_connection(c.clone()).unwrap();
    assert!(!f.to_toml().contains("cloud"), "global Azure is not written: {}", f.to_toml());
    let id = f.connections()[0].id.clone();
    c.id = id.clone();
    c.cloud = Cloud::China;
    f.update_connection(c.clone()).unwrap();
    assert!(f.to_toml().contains("cloud = \"china\""), "{}", f.to_toml());
    assert_eq!(ConnectionsFile::parse(&f.to_toml()).unwrap().connection(&id), Some(&c), "read back as written");
    assert!(
        c.place() != {
            let mut g = c.clone();
            g.cloud = Cloud::Global;
            g.place()
        },
        "another cloud needs a new session"
    );
}

/// What is wrong with an Azure Monitor Logs profile is named at its field: no target, both,
/// an ID that is no GUID, another login, a bad endpoint or timeout leave it out; the fields of
/// database servers are not used, and other engines do not use this one's.
#[test]
fn azure_logs_problems_name_the_field() {
    let entry = |id: &str, body: &str| format!("[[connection]]\nid = \"{id}\"\nname = \"{id}\"\nengine = \"azure-logs\"\n{body}\n");
    let guid = "app_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"";
    let text = [
        entry("none", ""),
        entry("both", &format!("{guid}\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"")),
        entry("short", "workspace = \"bbbbbbbb\""),
        entry("sql", &format!("{guid}\nauth = \"sql\"")),
        entry("token", &format!("{guid}\nauth = \"entra-token\"")),
        entry("http", &format!("{guid}\nendpoint = \"http://127.0.0.1\"")),
        entry("away", &format!("{guid}\nendpoint = \"https://collector.example.net\"")),
        entry("slow", &format!("{guid}\nwait = 601")),
        entry("span", &format!("{guid}\ntimespan = \"P1M\"")),
        entry("db", &format!("{guid}\nhost = \"h\"\nport = 1\ndatabase = \"d\"\nuser = \"u\"\ntls = \"off\"")),
        "[[connection]]\nid = \"pg\"\nname = \"pg\"\nengine = \"postgres\"\nhost = \"h\"\nworkspace = \"x\"\ntimespan = \"P1D\"\nwait = 5\nendpoint = \"https://x\"\n".to_string(),
    ]
    .concat();
    let f = ConnectionsFile::parse(&text).unwrap();
    let loaded: Vec<&str> = f.connections().iter().map(|c| c.id.as_str()).collect();
    assert_eq!(loaded, ["db", "pg"]);
    let problems: Vec<String> = f.problems().iter().map(ToString::to_string).collect();
    assert_eq!(
        problems,
        [
            "connection \"none\", field \"app_id\": missing; an App Insights resource's Application ID (app_id), or a Log Analytics workspace ID (workspace)",
            "connection \"both\", field \"workspace\": app_id names the target already; give app_id or workspace, not both",
            "connection \"short\", field \"workspace\": not an ID: a GUID such as aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa",
            "connection \"sql\", field \"auth\": Azure Monitor Logs signs in through the Azure CLI only: auth = \"entra-cli\"",
            "connection \"token\", field \"auth\": Azure Monitor Logs signs in through the Azure CLI only: auth = \"entra-cli\"",
            "connection \"http\", field \"endpoint\": not an https:// URL of a host (and a path), without a user, query or fragment",
            "connection \"away\", field \"endpoint\": the Azure CLI's token for Azure Monitor in Global Azure would be sent to collector.example.net: \
             only api.loganalytics.azure.com, api.loganalytics.io, api.applicationinsights.io may be named, or this computer (localhost, 127.0.0.1, ::1) \
             for tests",
            "connection \"slow\", field \"wait\": 601 is outside 1 to 600 seconds",
            "connection \"span\", field \"timespan\": not a time range: a duration such as P1D, PT30M or PT1H30M, or \"query\"",
            "connection \"db\", field \"host\": not used by Azure Monitor Logs",
            "connection \"db\", field \"port\": not used by Azure Monitor Logs",
            "connection \"db\", field \"database\": not used by Azure Monitor Logs",
            "connection \"db\", field \"user\": not used by Azure Monitor Logs",
            "connection \"db\", field \"tls\": Azure Monitor Logs always checks the certificate (against tls_ca, if set); it is not used",
            "connection \"pg\", field \"workspace\": not used by PostgreSQL",
            "connection \"pg\", field \"timespan\": not used by PostgreSQL",
            "connection \"pg\", field \"wait\": not used by PostgreSQL",
            "connection \"pg\", field \"endpoint\": not used by PostgreSQL",
        ]
    );
    assert_eq!(f.connection("db").unwrap().tls(), TlsMode::Verify, "the certificate is checked all the same");
}

/// `validate_connection` rejects the same bad `wait`, `port`, `timespan`, and `endpoint`
/// syntax (`:0`, `:+443`, non-IPv6 brackets) that `read_connection` rejects, so
/// `add_connection` never writes a profile that `reread()` drops.
#[test]
fn validate_connection_matches_read_connection_and_endpoint_syntax() {
    let mut f = ConnectionsFile::parse("").unwrap();
    let base = || {
        let mut c = Connection::new(crate::driver::Engine::AzureLogs);
        c.name = "ai".into();
        c.app_id = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
        c
    };
    let mut bad_wait = base();
    bad_wait.wait = Some(0);
    assert!(f.add_connection(bad_wait).is_err());
    let mut huge_wait = base();
    huge_wait.wait = Some(601);
    assert!(f.add_connection(huge_wait).is_err());
    let mut zero_span = base();
    zero_span.timespan = Some(crate::driver::TimeRange::Last(std::time::Duration::ZERO));
    assert!(f.add_connection(zero_span).is_err());
    let mut pg_zero_port = Connection::new(crate::driver::Engine::Postgres);
    pg_zero_port.name = "pg".into();
    pg_zero_port.host = Some("db".into());
    pg_zero_port.port = Some(0);
    assert!(f.add_connection(pg_zero_port).is_err());
    for bad in ["https://localhost:0", "https://localhost:+443", "https://[127.0.0.1]:8443", "https://[localhost]"] {
        assert!(crate::config::endpoint_problem(bad, Cloud::Global, None).is_some(), "{bad}");
    }
    assert!(crate::config::endpoint_problem("https://[::1]:8443", Cloud::Global, None).is_none());
}

const SCRIPT_EXAMPLE: &str = r#"[script.acme-firewall]
run = ["~/bin/acme-allow-me", "--rule", "kvero"]   # program and arguments, no shell
timeout = 120                                      # seconds; default 30, at most 600
when = "first"                                     # first | always

[script.knock]
run = ["sh", "-c", " knock  $KVERO_HOST ", ""]
when = "Always"

[ssh.acme-jump]
host = "jump.acme.example"
before = "acme-firewall"

[[connection]]
id = "a2sql1"
name = "ACME Azure SQL"
engine = "mssql"
host = "acme.database.windows.net"
before = "acme-firewall"
"#;

/// PLAN-CONNECT-SCRIPT section 2: scripts as `[script.<name>]` tables, named by connections and
/// SSH profiles in `before`. Read with their defaults, the arguments exactly as written (spaces
/// and an empty one too), and written back as the user wrote them, comments and spelling too.
#[test]
fn scripts_read_and_write_back() {
    let mut f = ConnectionsFile::parse(SCRIPT_EXAMPLE).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let fw = f.script("acme-firewall").unwrap().clone();
    assert_eq!(fw.run, ["~/bin/acme-allow-me", "--rule", "kvero"]);
    assert_eq!((fw.timeout, fw.timeout(), fw.when), (Some(120), std::time::Duration::from_secs(120), ScriptWhen::First));
    let knock = f.script("knock").unwrap();
    assert_eq!(knock.run, ["sh", "-c", " knock  $KVERO_HOST ", ""], "arguments as written");
    assert_eq!((knock.timeout, knock.timeout().as_secs(), knock.when), (None, 30, ScriptWhen::Always));
    assert_eq!(knock.command_line(), r#"sh -c " knock  $KVERO_HOST " """#);
    assert_eq!(f.ssh_profile("acme-jump").unwrap().before.as_deref(), Some("acme-firewall"));
    assert_eq!(f.connection("a2sql1").unwrap().before.as_deref(), Some("acme-firewall"));

    // An edit of a connection or profile leaves the scripts and their spelling alone.
    let mut c = f.connection("a2sql1").unwrap().clone();
    c.port = Some(1433);
    f.update_connection(c).unwrap();
    let mut p = f.ssh_profile("acme-jump").unwrap().clone();
    p.before = None;
    f.update_ssh("acme-jump", p).unwrap();
    let out = f.to_toml();
    assert!(out.starts_with(&SCRIPT_EXAMPLE[..SCRIPT_EXAMPLE.find("[ssh.acme-jump]").unwrap()]), "{out}");
    assert!(out.contains("[ssh.acme-jump]\nhost = \"jump.acme.example\"\n\n"), "{out}");
    assert!(out.contains("before = \"acme-firewall\"\nport = 1433\n"), "{out}");

    // A new script goes after the others; a connection that names it is written with it.
    let mut new = Script { name: "vpn".into(), run: vec!["/opt/vpn up".into(), " ".into()], ..Script::default() };
    f.add_script(new.clone()).unwrap();
    let mut n = Connection::new(Engine::Postgres);
    (n.name, n.host, n.before) = ("Shop".into(), Some("db.shop".into()), Some("vpn".into()));
    let id = f.add_connection(n).unwrap();
    let out = f.to_toml();
    assert!(out.contains("\n[script.vpn]\nrun = [\"/opt/vpn up\", \" \"]\n"), "{out}");
    let reread = ConnectionsFile::parse(&out).unwrap();
    assert!(reread.problems().is_empty(), "{:?}", reread.problems());
    assert_eq!(reread.script("vpn"), Some(&new));
    assert_eq!(reread.connection(&id).unwrap().before.as_deref(), Some("vpn"));
    // Taken, or not a name that can be written.
    for name in ["vpn", "a.b", " x", ""] {
        new.name = name.into();
        let problems = f.add_script(new.clone()).unwrap_err();
        assert_eq!(problems[0].script_field(), Some(ScriptField::Name), "{name:?}: {problems:?}");
    }

    // A file with no scripts gets one as a table of its own.
    let mut empty = ConnectionsFile::default();
    empty.add_script(Script { name: "s".into(), run: vec!["x".into()], timeout: Some(5), when: ScriptWhen::Always }).unwrap();
    assert_eq!(empty.to_toml(), "[script.s]\nrun = [\"x\"]\ntimeout = 5\nwhen = \"always\"\n");
}

/// PLAN-CONNECT-SCRIPT sections 2 and 10 (S1): what is checked. A script with no program, or a
/// time out of range, is left out. A connection or SSH profile naming a script that is missing
/// is kept with a warning (the script may still be added, and it does not connect until then);
/// the form refuses to save it. A script on SQLite or Azure Monitor Logs, which have no network
/// step of ours to run before, leaves the connection out.
#[test]
fn script_problems_name_the_script_and_the_field() {
    let text = r#"
[script.empty]
run = []
[script.blank]
run = ["  ", "x"]
[script.notalist]
run = "sh -c x"
[script.slow]
run = ["x"]
timeout = 601
[script.never]
run = ["x"]
timeout = 0
[script.sometimes]
run = ["x"]
when = "sometimes"
[script.mixed]
run = ["x", 1]
[script.ok]
run = ["x"]

[ssh.jump]
host = "j"
before = "gone"

[[connection]]
id = "c1"
name = "Missing script"
engine = "postgres"
host = "h"
before = "nowhere"

[[connection]]
id = "c2"
name = "File"
engine = "sqlite"
database = "/tmp/x.db"
before = "ok"

[[connection]]
id = "c3"
name = "Logs"
engine = "azure-logs"
app_id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"
before = "ok"
"#;
    let f = ConnectionsFile::parse(text).unwrap();
    let shown: Vec<(String, Severity)> = f.problems().iter().map(|p| (p.to_string(), p.severity)).collect();
    let skipped = |s: &str| (s.to_string(), Severity::Skipped);
    let warned = |s: &str| (s.to_string(), Severity::Warning);
    for e in [
        skipped("script \"empty\", field \"run\": missing; the program and its arguments, such as [\"~/bin/allow-me\", \"--rule\", \"kvero\"]"),
        skipped("script \"blank\", field \"run\": missing; the program and its arguments, such as [\"~/bin/allow-me\", \"--rule\", \"kvero\"]"),
        skipped("script \"notalist\", field \"run\": expected a list of strings, found string"),
        skipped("script \"slow\", field \"timeout\": 601 is outside 1 to 600 seconds"),
        skipped("script \"never\", field \"timeout\": 0 is outside 1 to 600 seconds"),
        skipped("script \"sometimes\", field \"when\": not one of first, always"),
        skipped("script \"mixed\", field \"run\": expected a list of strings, found a integer"),
        warned("SSH profile \"jump\", field \"before\": no script \"gone\""),
        warned("connection \"Missing script\", field \"before\": no script \"nowhere\""),
        skipped("connection \"File\", field \"before\": SQLite has no network step to run a script before; leave before out"),
        skipped("connection \"Logs\", field \"before\": Azure Monitor Logs has no network step to run a script before; leave before out"),
    ] {
        assert!(shown.contains(&e), "missing problem: {e:?}\nall: {shown:#?}");
    }
    let scripts: Vec<&str> = f.scripts().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(scripts, ["ok"]);
    let ids: Vec<&str> = f.connections().iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c1"], "kept with a missing script; left out on SQLite and Azure Monitor Logs");
    assert!(f.ssh_profile("jump").is_some());

    // The form refuses what the file only warns about.
    let c = f.connection("c1").unwrap().clone();
    let problems = f.validate_connection(&c);
    assert_eq!(problems.iter().map(|p| (p.conn_field(), p.severity)).collect::<Vec<_>>(), [(Some(ConnField::Before), Severity::Skipped)]);
    let p = f.ssh_profile("jump").unwrap().clone();
    let problems = f.validate_ssh(&p, Some("jump"));
    assert_eq!(problems.iter().map(|p| (p.ssh_field(), p.severity)).collect::<Vec<_>>(), [(Some(SshField::Before), Severity::Skipped)]);
    for (field, bad) in [
        (ScriptField::Run, Script { name: "n".into(), ..Script::default() }),
        (ScriptField::Run, Script { name: "n".into(), run: vec![String::new()], ..Script::default() }),
        (ScriptField::Timeout, Script { name: "n".into(), run: vec!["x".into()], timeout: Some(0), ..Script::default() }),
        (ScriptField::Timeout, Script { name: "n".into(), run: vec!["x".into()], timeout: Some(601), ..Script::default() }),
    ] {
        let problems = f.validate_script(&bad, None);
        assert_eq!(problems.iter().map(|p| p.script_field()).collect::<Vec<_>>(), [Some(field)], "{bad:?}");
    }

    // A `script` entry of another shape is reported, and no script is written over it.
    let mut odd = ConnectionsFile::parse("script = \"x\"\n").unwrap();
    assert_eq!(odd.problems()[0].to_string(), "file, field \"script\": expected [script.<name>] tables; scripts can't be saved until it is fixed");
    assert!(odd.add_script(Script { name: "s".into(), run: vec!["x".into()], ..Script::default() }).is_err());
    assert_eq!(odd.to_toml(), "script = \"x\"\n");
}

/// Editing a script keeps its table where it is; a rename follows into every connection and SSH
/// profile that names it in `before`, and the name may stay as it was.
#[test]
fn a_script_is_edited_and_renamed_where_it_is() {
    let text = "[script.fw]\nrun = [\"a\"]\n\n[script.other]\nrun = [\"b\"]\n\n[ssh.jump]\nhost = \"j\"\nbefore = \"fw\"\n\n\
                [[connection]]\nid = \"c1\"\nname = \"C\"\nengine = \"postgres\"\nhost = \"h\"\nbefore = \"fw\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    let edited = Script { name: "fw".into(), run: vec!["a".into(), "--more".into()], timeout: Some(60), ..Script::default() };
    f.update_script("fw", edited).unwrap();
    assert!(f.to_toml().starts_with("[script.fw]\nrun = [\"a\", \"--more\"]\ntimeout = 60\n\n[script.other]"), "{}", f.to_toml());
    let renamed = Script { name: "acme-fw".into(), run: vec!["a".into()], ..Script::default() };
    f.update_script("fw", renamed).unwrap();
    assert!(f.to_toml().starts_with("[script.acme-fw]\nrun = [\"a\"]\n\n[script.other]"), "{}", f.to_toml());
    assert_eq!(f.ssh_profile("jump").unwrap().before.as_deref(), Some("acme-fw"));
    assert_eq!(f.connection("c1").unwrap().before.as_deref(), Some("acme-fw"));
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let taken = Script { name: "other".into(), run: vec!["a".into()], ..Script::default() };
    assert!(f.update_script("acme-fw", taken).is_err(), "a name another script has");
    assert!(f.update_script("gone", Script::default()).is_err());
}

/// The command line the form shows reads back as the arguments it was written from.
#[test]
fn a_command_line_reads_back_as_its_arguments() {
    for run in [
        vec!["~/bin/allow-me", "--rule", "kvero"],
        vec!["az", "sql", "server", "firewall-rule", "create", "--name", "my rule"],
        vec!["sh", "-c", "echo \"$KVERO_HOST\" > 'x' \\ done", ""],
        vec!["C:\\Tools\\allow.cmd", "it's"],
    ] {
        let s = Script { run: run.iter().map(|a| a.to_string()).collect(), ..Script::default() };
        assert_eq!(parse_command_line(&s.command_line()).unwrap(), s.run, "{}", s.command_line());
    }
    assert_eq!(parse_command_line("  a  \"b c\"d  ").unwrap(), ["a", "b cd"]);
    assert_eq!(parse_command_line("").unwrap(), Vec::<String>::new());
    assert!(parse_command_line("a \"b").is_err());
    assert!(parse_command_line("a \\").is_err());
}

/// What each engine uses follows from how it reaches its data: a server has a host, port, login
/// and TLS mode, SQL Server its instances and outdated TLS too; a file has none of them and no
/// SSH; an API has its target, time range, timeout and endpoint, and no database or read-only
/// switch.
#[test]
fn engines_use_what_their_reach_has() {
    use ConnField as F;
    let uses = |e: Engine, fields: &[ConnField]| fields.iter().map(|f| e.uses(*f)).collect::<Vec<_>>();
    let server = [F::Ssh, F::Before, F::Host, F::Port, F::User, F::Tls, F::TlsCa, F::Database, F::ReadOnly];
    for e in [Engine::Postgres, Engine::Mysql, Engine::Mssql] {
        assert!(uses(e, &server).iter().all(|u| *u), "{e:?}");
        assert!(!uses(e, &[F::AppId, F::Workspace, F::Timespan, F::Wait, F::Endpoint]).iter().any(|u| *u), "{e:?}");
    }
    assert_eq!(uses(Engine::Mssql, &[F::Instance, F::TlsLegacy, F::Tenant, F::Account]), [true; 4]);
    assert_eq!(uses(Engine::Postgres, &[F::Instance, F::TlsLegacy, F::Tenant, F::Account]), [false; 4]);
    let file = [F::Database, F::ReadOnly, F::Ssh, F::Before, F::Host, F::Port, F::Tls, F::TlsCa];
    assert_eq!(uses(Engine::Sqlite, &file), [true, true, false, false, false, false, false, false]);
    let api = [F::Ssh, F::TlsCa, F::AppId, F::Workspace, F::Timespan, F::Wait, F::Endpoint, F::Tenant, F::Account];
    assert!(uses(Engine::AzureLogs, &api).iter().all(|u| *u));
    let no_api = [F::Before, F::Host, F::Port, F::Instance, F::Database, F::User, F::Tls, F::ReadOnly, F::McpDetails];
    assert!(!uses(Engine::AzureLogs, &no_api).iter().any(|u| *u));
    for e in Engine::ALL {
        assert!(uses(e, &[F::Id, F::Name, F::Engine, F::Auth, F::Mcp]).iter().all(|u| *u), "{e:?}");
        assert_eq!(DbAuth::default_for(e), e.logins()[0]);
    }
    assert_eq!(Engine::AzureLogs.logins(), [DbAuth::EntraCli]);
    assert_eq!(Engine::Sqlite.reach(), Reach::File);
}

/// A profile without what its engine does not use is one the reader has nothing of that kind to
/// warn about, and it keeps what the engine does use. A login the engine does not have becomes
/// its own.
#[test]
fn without_unused_leaves_out_what_the_reader_warns_about() {
    for engine in Engine::ALL {
        let mut c = Connection::new(engine);
        (c.id, c.name, c.group, c.ssh, c.before) = ("x".into(), "X".into(), Some("G".into()), Some("j".into()), Some("s".into()));
        (c.host, c.port, c.instance, c.database, c.user) = (Some("db.example".into()), Some(1), Some("SALES".into()), Some("d".into()), Some("u".into()));
        (c.auth, c.tenant, c.account) = (DbAuth::Windows, Some("contoso.com".into()), Some("ann".into()));
        (c.app_id, c.workspace, c.timespan, c.wait, c.endpoint) = (
            Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into()),
            Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into()),
            TimeRange::parse("P7D"),
            Some(5),
            Some("https://127.0.0.1".into()),
        );
        (c.read_only, c.tls, c.tls_ca, c.tls_legacy, c.mcp_details) = (true, Some(TlsMode::Require), Some("ca.pem".into()), true, true);
        let warned: Vec<ConnField> = check_connection(&c).iter().filter_map(|p| p.conn_field()).collect();
        let mut kept = c.clone();
        kept.without_unused();
        for field in ConnField::ALL {
            let named = c.clone().leave_out(field);
            if !engine.uses(field) {
                assert_eq!(warned.contains(&field), named, "{engine:?} warns about {field:?} it names: {warned:?}");
                assert!(!kept.clone().leave_out(field), "{engine:?} leaves out {field:?}");
            } else if field != ConnField::Auth {
                assert_eq!(kept.clone().leave_out(field), named, "{engine:?} keeps {field:?}");
            }
        }
        assert_eq!(kept.auth, c.auth(), "{engine:?}");
        let left: Vec<String> =
            check_connection(&kept).iter().map(ToString::to_string).filter(|p| p.contains("not used") || p.contains("leave before out")).collect();
        assert!(left.is_empty(), "{engine:?}: {left:?}");
    }
    // `tls = "verify"` agrees with what Azure Monitor Logs already does: no warning, and kept.
    let mut verified = Connection {
        id: "az".into(),
        name: "Logs".into(),
        app_id: Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into()),
        tls: Some(TlsMode::Verify),
        ..Connection::new(Engine::AzureLogs)
    };
    assert!(check_connection(&verified).is_empty(), "{:?}", check_connection(&verified));
    verified.without_unused();
    assert_eq!(verified.tls, Some(TlsMode::Verify));
}

/// The port a connect goes to: the profile's, the engine's default, or for a SQL Server instance
/// the Browser's; none for a file or an API.
#[test]
fn the_port_says_where_it_comes_from() {
    let mut c = Connection::new(Engine::Mssql);
    assert_eq!(c.effective_port(), Some(Port::Known(1433)));
    c.instance = Some(" SALES ".into());
    assert_eq!(c.effective_port(), Some(Port::FromBrowser("SALES")));
    assert_eq!(c.effective_port().and_then(Port::known), None);
    c.port = Some(50000);
    assert_eq!(c.effective_port().and_then(Port::known), Some(50000));
    let mysql = Connection { instance: Some("SALES".into()), ..Connection::new(Engine::Mysql) };
    assert_eq!(mysql.effective_port(), Some(Port::Known(3306)), "only SQL Server has instances");
    for engine in [Engine::Sqlite, Engine::AzureLogs] {
        assert_eq!(Connection { port: Some(1), ..Connection::new(engine) }.effective_port(), None, "{engine:?}");
    }
}

/// The kind of target an Azure Monitor Logs profile names is the one `azure_target` reads: an
/// App Insights resource when it names one, or neither.
#[test]
fn azure_target_kinds_follow_the_profile() {
    let guid = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
    let c =
        |app: Option<&str>, ws: Option<&str>| Connection { app_id: app.map(Into::into), workspace: ws.map(Into::into), ..Connection::new(Engine::AzureLogs) };
    assert_eq!(AzureTargetKind::of(&c(None, None)), AzureTargetKind::App);
    assert_eq!(AzureTargetKind::of(&c(None, Some(guid))), AzureTargetKind::Workspace);
    assert_eq!(AzureTargetKind::of(&c(Some(guid), Some(guid))), AzureTargetKind::App);
    assert_eq!(AzureTargetKind::of(&c(Some(" "), Some(guid))), AzureTargetKind::Workspace, "a blank app_id names nothing");
    for (app, ws) in [(Some(guid), None), (None, Some(guid)), (Some(" "), Some(guid))] {
        let c = c(app, ws);
        assert_eq!(c.azure_target().map(|t| t.kind()), Some(AzureTargetKind::of(&c)));
    }
    assert_eq!(AzureTargetKind::Workspace.id(&c(Some("a"), Some("w"))), Some("w"));
}

/// The check a driver makes where a connect starts refuses what the reader refuses, at the stage
/// that would fail: an Entra ID login without the certificate checked or to an IP address, an
/// Azure Monitor Logs profile without one target by its GUID, or with an endpoint its token must
/// not go to.
#[test]
fn connect_check_refuses_what_could_never_connect() {
    let refused = |c: &Connection| connect_check(c).err().map(|e| (e.stage, e.message));
    let mut entra = Connection { host: Some("x.database.windows.net".into()), auth: DbAuth::EntraCli, ..Connection::new(Engine::Mssql) };
    assert_eq!(refused(&entra), None);
    entra.tls = Some(TlsMode::Require);
    let unchecked = "an Entra ID login always checks the certificate; set tls = \"verify\" or the login is refused";
    assert_eq!(refused(&entra), Some((Stage::Tls, unchecked.to_string())));
    entra.tls = None;
    entra.host = Some("10.0.4.12".into());
    assert!(refused(&entra).is_some_and(|(stage, m)| stage == Stage::Tls && m.contains("not an IP address")));
    let sql = Connection { host: Some("10.0.4.12".into()), tls: Some(TlsMode::Off), ..Connection::new(Engine::Mssql) };
    assert_eq!(refused(&sql), None, "a SQL login may go anywhere");

    let guid = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
    let azure = |app: Option<&str>, ws: Option<&str>, endpoint: Option<&str>| Connection {
        app_id: app.map(Into::into),
        workspace: ws.map(Into::into),
        endpoint: endpoint.map(Into::into),
        ..Connection::new(Engine::AzureLogs)
    };
    assert_eq!(refused(&azure(Some(guid), None, Some("https://127.0.0.1:8443"))), None);
    assert_eq!(refused(&azure(Some(&format!(" {guid} ")), None, None)), None, "padded GUID agrees with azure_target");
    assert_eq!(refused(&azure(Some("   "), Some(guid), None)), None, "blank app_id names nothing");
    assert!(refused(&azure(None, None, None)).is_some_and(|(stage, m)| stage == Stage::Driver && m.starts_with("app_id: missing;")));
    assert!(refused(&azure(Some("   "), None, None)).is_some_and(|(stage, m)| stage == Stage::Driver && m.starts_with("app_id: missing;")));
    assert!(refused(&azure(Some(guid), Some(guid), None)).is_some_and(|(_, m)| m.contains("not both")));
    assert!(refused(&azure(None, Some("bbbbbbbb"), None)).is_some_and(|(_, m)| m.starts_with("workspace: not an ID")));
    let away = refused(&azure(Some(guid), None, Some("https://collector.example.net")));
    assert!(away.is_some_and(|(stage, m)| stage == Stage::Tcp && m.starts_with("the endpoint cannot be used:") && m.contains("collector.example.net")));
    assert!(valid_tenant("contoso.onmicrosoft.com") && valid_tenant(guid));
    assert!(!valid_tenant("-h") && !valid_tenant("--debug") && !valid_tenant(".contoso.com"));
}

/// A profile that names every field, none of them at what a new profile has: a new table gets
/// every key, in the profile's order; reading it back gives the profile again; and writing it
/// over its own table changes nothing.
#[test]
fn every_field_round_trips() {
    let every = Connection {
        id: "k3f9q2".into(),
        name: "Every field".into(),
        group: Some("ACME".into()),
        env: Some(Env::Staging),
        engine: Engine::Mssql,
        ssh: Some("acme-jump".into()),
        before: Some("acme-firewall".into()),
        host: Some("db.acme.example".into()),
        port: Some(1435),
        instance: Some("SALES".into()),
        database: Some("erp".into()),
        user: Some("report".into()),
        auth: DbAuth::EntraCli,
        tenant: Some("contoso.com".into()),
        account: Some("ann@contoso.com".into()),
        subscription: Some("cccccccc-3333-4333-8333-cccccccccccc".into()),
        app_id: Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into()),
        workspace: Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into()),
        cloud: Cloud::China,
        timespan: TimeRange::parse("P7D"),
        wait: Some(60),
        endpoint: Some("https://127.0.0.1:8443".into()),
        read_only: true,
        tls: Some(TlsMode::Require),
        tls_ca: Some("~/ca.pem".into()),
        tls_legacy: true,
        mcp: McpAccess::Run,
        mcp_schemas: Some(vec!["sales".into(), "hr".into()]),
        mcp_details: true,
        mcp_counts: false,
    };
    for field in ConnField::ALL.into_iter().filter(|&f| f != ConnField::Engine) {
        assert!(every.clone().leave_out(field), "{field:?} is what a new profile has");
    }
    let head = "[ssh.acme-jump]\nhost = \"jump.acme.example\"\n\n[script.acme-firewall]\nrun = [\"allow-me\"]\n";
    let mut f = ConnectionsFile::parse(head).unwrap();
    f.add_connection(every.clone()).unwrap();
    let written = f.to_toml();
    let keys = r#"
[[connection]]
id = "k3f9q2"
name = "Every field"
group = "ACME"
env = "staging"
engine = "mssql"
ssh = "acme-jump"
before = "acme-firewall"
host = "db.acme.example"
port = 1435
instance = "SALES"
database = "erp"
user = "report"
auth = "entra-cli"
tenant = "contoso.com"
account = "ann@contoso.com"
subscription = "cccccccc-3333-4333-8333-cccccccccccc"
app_id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"
workspace = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"
cloud = "china"
timespan = "P7D"
wait = 60
endpoint = "https://127.0.0.1:8443"
read_only = true
tls = "require"
tls_ca = "~/ca.pem"
tls_legacy = true
mcp = "run"
mcp_schemas = ["sales", "hr"]
mcp_details = true
mcp_counts = false
"#;
    assert_eq!(written, format!("{head}{keys}"));
    let mut back = ConnectionsFile::parse(&written).unwrap();
    assert_eq!(back.connection("k3f9q2"), Some(&every));
    back.update_connection(every.clone()).unwrap();
    assert_eq!(back.to_toml(), written);
    // Back to what a new profile has: a field with a default the file names stays named, at the
    // default; the others go.
    let blank = Connection { id: every.id.clone(), name: every.name.clone(), host: every.host.clone(), ..Connection::new(Engine::Mssql) };
    back.update_connection(blank.clone()).unwrap();
    let defaults = r#"
[[connection]]
id = "k3f9q2"
name = "Every field"
engine = "mssql"
host = "db.acme.example"
auth = "sql"
cloud = "global"
read_only = false
tls_legacy = false
mcp = "off"
mcp_details = false
mcp_counts = true
"#;
    assert_eq!(back.to_toml(), format!("{head}{defaults}"));
    assert_eq!(ConnectionsFile::parse(&back.to_toml()).unwrap().connection("k3f9q2"), Some(&blank));
}
