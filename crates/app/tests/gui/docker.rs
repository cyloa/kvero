//! The application's end-to-end rig: the Docker rig every crate's tests share
//! (`kvero_testkit::Rig`) with PostgreSQL, SQL Server and MySQL behind its sshd, on shifted ports
//! (5433, 1435, 3307) that only the sshd reaches, and the `connections.toml` that goes there
//! through it. The containers are named `kvero-test-app-…` and removed on drop.

pub use kvero_testkit::{MSSQL_PASSWORD, MY_PASSWORD, PG_PASSWORD};
use kvero_testkit::{Other, PgTls};

pub struct Rig(kvero_testkit::Rig);

impl Rig {
    pub fn start() -> Rig {
        Rig(kvero_testkit::Rig::start("app", &[PgTls::Off], &[Other::Mssql, Other::Mysql]))
    }

    /// `connections.toml` for the three servers behind the sshd.
    pub fn connections(&self) -> String {
        let rig = &self.0;
        format!(
            "[ssh.jump]\nhost = \"127.0.0.1\"\nuser = \"tester\"\nport = {}\nauth = \"key\"\nkey = \"{}\"\n\n\
[[connection]]\nid = \"pg\"\nname = \"Shop PG\"\nengine = \"postgres\"\nssh = \"jump\"\nhost = \"localhost\"\nport = {}\ndatabase = \"app\"\nuser = \"tester\"\n\n\
[[connection]]\nid = \"ms\"\nname = \"ERP SQL Server\"\nengine = \"mssql\"\nssh = \"jump\"\nhost = \"localhost\"\nport = {}\nuser = \"sa\"\n\n\
[[connection]]\nid = \"my\"\nname = \"CRM MySQL\"\nengine = \"mysql\"\nssh = \"jump\"\nhost = \"localhost\"\nport = {}\ndatabase = \"app\"\nuser = \"tester\"\n",
            rig.ssh_port,
            rig.key.display(),
            rig.pgs[0].port,
            rig.other(Other::Mssql).port,
            rig.other(Other::Mysql).port,
        )
    }
}
