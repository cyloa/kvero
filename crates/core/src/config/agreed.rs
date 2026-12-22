//! What the user agreed an MCP client may do, beside what `connections.toml` says it may.
//!
//! The file is read again when it changes on disk, and any program of the user's can write it,
//! the MCP client's shell among them. A change that lets a client do more (a higher `mcp`, an
//! `env = "prod"` gone, which had every run asked about) must not happen silently, so it is held
//! back until the user says yes. [`Agreed`] is what the file said when the user last did, or set
//! it in Kvero. What closes something holds at once ([`Agreed::follow`]).
//!
//! The Azure view's tables are kept whole, and the connections listed under them are built from
//! the agreed tables as well as from the file's: the listing may not name them yet when the file
//! changes. Which of them are open to a client is then the stricter of the two.
//!
//! The record ([`Agreed::to_toml`]) keeps it across restarts, for a change made while Kvero is
//! closed. Of a profile it holds the id, the level and the production mark, no name, host or
//! user; of the Azure tables their keys (an id, or a server's host) and what they open.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use super::ConnectionsFile;
use super::azure::{AzField, AzScope, AzValue, CloudConfig};
use super::model::{Cloud, Connection, Env, McpAccess};

/// How far a connection is open to an MCP client, in the two settings that decide it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Opening {
    pub mcp: McpAccess,
    /// It is marked as production: a client's every run is asked about.
    pub prod: bool,
}

impl Opening {
    pub fn of(c: &Connection) -> Opening {
        Opening { mcp: c.mcp, prod: c.env == Some(Env::Prod) }
    }

    /// The stricter of the two, setting by setting.
    fn stricter(self, other: Opening) -> Opening {
        Opening { mcp: self.mcp.min(other.mcp), prod: self.prod || other.prod }
    }

    /// Holds `c` to this: a higher level and a production mark that is gone are taken back.
    /// Whether anything was. The mark matters only where a client may come at all, so on a
    /// connection that is off for MCP the environment is the file's.
    pub fn hold(self, c: &mut Connection) -> bool {
        let before = (c.mcp, c.env);
        if self.prod && c.mcp != McpAccess::Off {
            c.env = Some(Env::Prod);
        }
        c.mcp = c.mcp.min(self.mcp);
        (c.mcp, c.env) != before
    }
}

/// What the user agreed to. The default is nothing: every connection is off.
#[derive(Clone, Debug, Default)]
pub struct Agreed {
    /// The profiles by id.
    profiles: BTreeMap<String, Opening>,
    /// The `[azure.*]` tables, with the settings that decide what is open to a client.
    azure: ConnectionsFile,
    /// The state of the file ([`Agreed::state_of`]) that the user was asked about and did not
    /// agree to: it is not asked about again.
    pub declined: Option<String>,
}

/// The keys of the record beside the Azure tables.
const DECLINED: &str = "declined";
const CONNECTION: &str = "connection";

impl Agreed {
    /// All that `file` opens.
    pub fn of(file: &ConnectionsFile) -> Agreed {
        let profiles = file.connections().iter().map(|c| (c.id.clone(), Opening::of(c))).collect();
        Agreed { profiles, azure: file.azure_openings(), declined: None }
    }

    /// `file` was read again: what closes something is taken over. A connection that is new
    /// starts closed, as nobody agreed to anything for it; one that is gone is forgotten.
    pub fn follow(&mut self, file: &ConnectionsFile) {
        let agreed = std::mem::take(&mut self.profiles);
        self.profiles = file.connections().iter().map(|c| (c.id.clone(), agreed.get(&c.id).copied().unwrap_or_default().stricter(Opening::of(c)))).collect();
        let now = file.azure_openings();
        if !azure_opens_more(&now, &self.azure) {
            self.azure = now;
        }
    }

    /// How far the profile `id` is open.
    pub fn profile(&self, id: &str) -> Opening {
        self.profiles.get(id).copied().unwrap_or_default()
    }

    /// The Azure tables to hold the listed connections to, where `file`'s may open more.
    pub fn held_azure(&self, file: &ConnectionsFile) -> Option<&ConnectionsFile> {
        azure_opens_more(file, &self.azure).then_some(&self.azure)
    }

    /// The user set the profile `id` to `opening` in Kvero.
    pub fn agree(&mut self, id: &str, opening: Opening) {
        self.profiles.insert(id.to_string(), opening);
    }

    /// The user set `field` of the Azure view's tables in Kvero, as
    /// [`ConnectionsFile::set_azure`] wrote it into the file. A field that opens nothing is not
    /// kept here.
    pub fn agree_azure(&mut self, cloud: Cloud, scope: &AzScope, field: AzField, value: Option<AzValue>) {
        if AzField::OPENS.contains(&field) {
            // The file took it, and these tables have the same shape.
            let _ = self.azure.enable_azure(cloud);
            let _ = self.azure.set_azure(cloud, scope, field, value);
        }
    }

    /// `file` as far as it opens something, as one short text to compare and to keep. Another
    /// version of Kvero may write it otherwise: the user is then asked once more.
    pub fn state_of(file: &ConnectionsFile) -> String {
        let open: Vec<(&str, Opening)> = file.connections().iter().map(|c| (c.id.as_str(), Opening::of(c))).filter(|(_, o)| o.mcp != McpAccess::Off).collect();
        let digest = Sha256::digest(format!("{open:?} {:?}", file.azure_openings().azure_clouds()));
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The record of it. A profile it does not name is closed.
    pub fn to_toml(&self) -> String {
        let mut doc = self.azure.document().clone();
        if let Some(d) = &self.declined {
            doc.insert(DECLINED, value(d));
        }
        let mut tables = ArrayOfTables::new();
        for (id, o) in self.profiles.iter().filter(|(_, o)| **o != Opening::default()) {
            let mut t = Table::new();
            t.insert("id", value(id));
            t.insert("mcp", value(o.mcp.key()));
            if o.prod {
                t.insert("env", value(Env::Prod.key()));
            }
            tables.push(t);
        }
        if !tables.is_empty() {
            doc.insert(CONNECTION, Item::ArrayOfTables(tables));
        }
        doc.to_string()
    }

    /// Reads the record; `None` for a text that is not one. An entry that makes no sense opens
    /// nothing.
    pub fn parse(text: &str) -> Option<Agreed> {
        let mut doc: DocumentMut = text.parse().ok()?;
        let declined = doc.remove(DECLINED).and_then(|i| i.as_str().map(str::to_string));
        let tables = doc.remove(CONNECTION).and_then(|i| i.into_array_of_tables().ok()).unwrap_or_default();
        let word = |t: &Table, key: &str| t.get(key).and_then(Item::as_str).map(str::to_string);
        let profiles = tables
            .iter()
            .filter_map(|t| {
                let mcp = word(t, "mcp").and_then(|w| McpAccess::parse(&w)).unwrap_or_default();
                Some((word(t, "id")?, Opening { mcp, prod: word(t, "env").and_then(|w| Env::parse(&w)) == Some(Env::Prod) }))
            })
            .collect();
        Some(Agreed { profiles, azure: ConnectionsFile::parse(&doc.to_string()).ok()?, declined })
    }
}

/// Whether the Azure tables of `now` may open something that those of `before` did not.
fn azure_opens_more(now: &ConnectionsFile, before: &ConnectionsFile) -> bool {
    now.azure_clouds().iter().any(|c| {
        let blank = CloudConfig { cloud: c.cloud, ..CloudConfig::default() };
        c.may_open_more_than(before.azure(c.cloud).unwrap_or(&blank))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TENANT: &str = "11111111-1111-4111-8111-111111111111";
    const SUB: &str = "22222222-2222-4222-8222-222222222222";

    fn file(text: &str) -> ConnectionsFile {
        ConnectionsFile::parse(text).unwrap()
    }

    fn conn(id: &str, settings: &str) -> String {
        format!("[[connection]]\nid = \"{id}\"\nname = \"Shop {id}\"\nengine = \"postgres\"\nhost = \"db.example\"\n{settings}\n")
    }

    /// `c` of `file` as it is held to `agreed`: its level, its environment, and whether anything
    /// was held back.
    fn held(agreed: &Agreed, file: &ConnectionsFile, id: &str) -> (McpAccess, Option<Env>, bool) {
        let mut c = file.connection(id).unwrap().clone();
        let held = agreed.profile(id).hold(&mut c);
        (c.mcp, c.env, held)
    }

    /// What closes a connection holds as the file is read; what opens it is held back, and so
    /// is a level that a connection not known before brings with it.
    #[test]
    fn what_closes_holds_at_once_and_what_opens_waits() {
        let old = file(&(conn("a", "mcp = \"schema\"\nenv = \"prod\"") + &conn("b", "mcp = \"run\"")));
        let mut agreed = Agreed::of(&old);
        let new = file(&(conn("a", "mcp = \"run\"\nenv = \"dev\"") + &conn("b", "mcp = \"schema\"") + &conn("c", "mcp = \"schema\"")));
        agreed.follow(&new);
        assert_eq!(held(&agreed, &new, "a"), (McpAccess::Schema, Some(Env::Prod), true));
        assert_eq!(held(&agreed, &new, "b"), (McpAccess::Schema, None, false), "closed further");
        assert_eq!(held(&agreed, &new, "c"), (McpAccess::Off, None, true), "nobody agreed to a new one");
        // Back up to where it once was is a change like any other.
        agreed.follow(&old);
        assert_eq!(held(&agreed, &old, "b"), (McpAccess::Schema, None, true));
        // One that was gone comes back as a new one.
        agreed.follow(&file(&conn("a", "")));
        agreed.follow(&old);
        assert_eq!(held(&agreed, &old, "b"), (McpAccess::Off, None, true));
        assert!(!held(&Agreed::of(&new), &new, "a").2, "agreed to as it is");
    }

    /// The production mark is held where a client may come. On a connection that is off for MCP
    /// the environment is the file's, and the mark counts again once its level goes up.
    #[test]
    fn a_production_mark_is_held_where_a_client_may_come() {
        let mut agreed = Agreed::of(&file(&conn("a", "env = \"prod\"")));
        let unmarked = file(&conn("a", "env = \"staging\""));
        agreed.follow(&unmarked);
        assert_eq!(held(&agreed, &unmarked, "a"), (McpAccess::Off, Some(Env::Staging), false));
        let opened = file(&conn("a", "env = \"staging\"\nmcp = \"run\""));
        agreed.follow(&opened);
        assert_eq!(held(&agreed, &opened, "a"), (McpAccess::Off, Some(Env::Prod), true));
        agreed.agree("a", Opening { mcp: McpAccess::Run, prod: false });
        assert_eq!(held(&agreed, &opened, "a"), (McpAccess::Run, Some(Env::Staging), false));
    }

    /// The Azure tables are held back whole where they may open more, whatever the listing
    /// knows, and taken over where they only close. A setting made in Kvero is agreed to.
    #[test]
    fn azure_tables_that_may_open_more_wait() {
        let azure = |text: &str| file(&format!("[azure.global]\n{text}"));
        let sub = |s: &str| format!("mcp = \"run\"\nmcp_tenants = [\"{TENANT}\"]\n[azure.global.subscription.{SUB}]\n{s}\n");
        let old = azure(&sub("mcp = \"off\"\nenv = \"prod\"\nhide = true"));
        let opens = [
            sub("mcp = \"schema\"\nenv = \"prod\"\nhide = true"),
            sub("env = \"prod\"\nhide = true"),
            sub("mcp = \"off\"\nenv = \"dev\"\nhide = true"),
            sub("mcp = \"off\"\nenv = \"prod\""),
            sub("mcp = \"off\"\nenv = \"prod\"\nhide = true").replace(&format!("mcp_tenants = [\"{TENANT}\"]\n"), ""),
            format!("{}[azure.global.tenant.{TENANT}]\nenv = \"dev\"\n", sub("mcp = \"off\"\nenv = \"prod\"\nhide = true")),
        ];
        for text in &opens {
            let new = azure(text);
            let mut agreed = Agreed::of(&old);
            agreed.follow(&new);
            assert!(agreed.held_azure(&new).is_some(), "{text}");
        }
        let closed = azure("mcp = \"schema\"\nmcp_tenants = []\n");
        let mut agreed = Agreed::of(&azure(&format!("mcp = \"run\"\nmcp_tenants = [\"{TENANT}\"]\n")));
        agreed.follow(&closed);
        assert!(agreed.held_azure(&closed).is_none());
        // Up again to what it was: that waits. Set in Kvero, it does not.
        let mut up = closed.clone();
        up.set_azure(Cloud::Global, &AzScope::View, AzField::Mcp, Some(AzValue::Mcp(McpAccess::Run))).unwrap();
        agreed.follow(&up);
        assert!(agreed.held_azure(&up).is_some());
        agreed.agree_azure(Cloud::Global, &AzScope::View, AzField::Mcp, Some(AzValue::Mcp(McpAccess::Run)));
        assert!(agreed.held_azure(&up).is_none());
    }

    /// The record reads back as it was written, and names no host, user or connection. A text
    /// that is no record is none, and an entry that makes no sense opens nothing.
    #[test]
    fn the_record_reads_back_and_names_no_host() {
        let text = conn("a", "mcp = \"run\"\nenv = \"prod\"\nuser = \"ann\"")
            + &conn("b", "")
            + &format!("[azure.global]\nssh = \"jump\"\n[azure.global.tenant.{TENANT}]\nmcp = \"schema\"\nwait = 60\n");
        let all = file(&text);
        let mut agreed = Agreed::of(&all);
        agreed.declined = Some(Agreed::state_of(&all));
        let record = agreed.to_toml();
        for said in ["Shop", "db.example", "ann", "jump", "wait", "\"b\""] {
            assert!(!record.contains(said), "{said}: {record}");
        }
        let back = Agreed::parse(&record).unwrap();
        assert_eq!(held(&back, &all, "a"), (McpAccess::Run, Some(Env::Prod), false));
        assert_eq!((back.profile("b"), back.declined.as_deref()), (Opening::default(), agreed.declined.as_deref()));
        assert!(back.held_azure(&all).is_none());
        assert_eq!(back.to_toml(), record);

        assert!(Agreed::parse("[[connection").is_none());
        let odd = Agreed::parse("connection = 3\ndeclined = 4\nazure = \"x\"\n").unwrap();
        assert_eq!((odd.profile("a"), odd.declined.as_deref()), (Opening::default(), None));
        assert!(odd.held_azure(&all).is_some());
        let typo = Agreed::parse("[[connection]]\nid = \"a\"\nmcp = \"rnu\"\n").unwrap();
        assert_eq!(typo.profile("a"), Opening::default());
    }

    /// The state the user declined is that of what the file opens: a new name, a comment or a
    /// connection that is off for MCP does not change it.
    #[test]
    fn the_state_is_of_what_the_file_opens() {
        let open = file(&conn("a", "mcp = \"run\""));
        let same = file(&format!("# a note\n{}{}", conn("a", "mcp = \"run\"").replace("Shop", "Store"), conn("b", "env = \"prod\"")));
        assert_eq!(Agreed::state_of(&open), Agreed::state_of(&same));
        assert_ne!(Agreed::state_of(&open), Agreed::state_of(&file(&conn("a", "mcp = \"schema\""))));
        assert_ne!(Agreed::state_of(&open), Agreed::state_of(&file(&(conn("a", "mcp = \"run\"") + "[azure.global]\nmcp = \"run\"\n"))));
    }
}
