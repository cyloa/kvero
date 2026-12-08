//! The schemas of every connection used so far, and completion waiting for their levels.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use kvero_core::config::Connection;
use kvero_core::driver::DbError;
use kvero_core::schema::{SchemaCache, SchemaPart, SchemaRequest};
use kvero_engine::TabId;

use super::ConnSchema;

/// The schema of each connection used so far, by connection id, and the completion that waits
/// for levels of one of them. They stand apart from the window: what is loaded, retargeted
/// after a change of the profiles, and when a waiting completion may be offered again is the
/// same whoever shows it (PLAN-TUI section 3). Each [`ConnSchema`] still holds the sidebar's tree
/// beside its cache, which the window reaches through its own methods (`state::schema`).
#[derive(Default)]
pub struct Schemas {
    by_connection: HashMap<String, ConnSchema>,
    /// Completion that asked for levels it lacks, until they all came and it was offered again,
    /// or the text it was asked for changed.
    pub completion: Option<CompletionWait>,
}

/// Completion waits for the schema: the tab and its connection, whether it was asked for
/// (Ctrl+Space), the editor's text version then, and the levels it waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionWait {
    pub tab: TabId,
    pub connection: String,
    pub explicit: bool,
    pub version: u64,
    /// The levels that have not arrived yet. Completion is offered again once the last of them
    /// has, not on each: a `union *` waits for the columns of every table, hundreds of them,
    /// and offering again on each arrival held the window for as long as they all took. They
    /// arrive whichever tab shows meanwhile.
    pub awaiting: HashSet<SchemaRequest>,
    /// When the last of them arrived while another tab showed: completion is offered when its
    /// tab shows again.
    pub ready_at: Option<Instant>,
}

/// What a level arriving did ([`Schemas::arrived`]).
#[derive(Debug, PartialEq, Eq)]
pub struct Arrived {
    /// The cache took it: it was not an answer from before a retarget or an F5 refresh.
    pub taken: bool,
    /// What the tree asks for next, as nodes open again after F5, to be sent.
    pub more: Vec<SchemaRequest>,
    /// It was the last level completion waited for: completion may be offered again.
    pub completion_ready: bool,
}

impl Schemas {
    /// The schema of `conn`, made on first use. When the profile changed engine or database
    /// since, it is forgotten for the new target, and kept, so the old target's answers still
    /// on their way are known for what they are.
    pub fn of(&mut self, conn: &Connection) -> &mut ConnSchema {
        let cs = self.by_connection.entry(conn.id.clone()).or_insert_with(|| ConnSchema::new(conn));
        if !cs.fits(conn) {
            cs.retarget(conn);
        }
        cs
    }

    /// The schema of connection `id`, if it was used.
    pub fn get(&self, id: &str) -> Option<&ConnSchema> {
        self.by_connection.get(id)
    }

    /// The schema of connection `id`, to change, if it was used: unlike [`Schemas::of`], one not
    /// used yet is not made.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut ConnSchema> {
        self.by_connection.get_mut(id)
    }

    /// The schema cache of connection `id`, which KQL checks and answers name columns from.
    pub fn cache(&self, id: &str) -> Option<&SchemaCache> {
        self.get(id).map(|s| &s.cache)
    }

    /// Forgets every schema, as at the start: what is needed is asked for again.
    pub fn clear(&mut self) {
        self.by_connection.clear();
    }

    /// The profiles changed to `connections`: the schemas of the connections that do not `stay`
    /// where they were (they point elsewhere now, or went) are forgotten, as after F5 but
    /// asking for nothing, and kept, so the answers to what was on their way, which the engine
    /// still sends from the old target, are dropped rather than taken for the new target's.
    /// Completion waiting for them asks the new target once they have come.
    pub fn moved(&mut self, connections: &[Connection], stays: impl Fn(&str) -> bool) {
        for (id, cs) in self.by_connection.iter_mut().filter(|(id, _)| !stays(id)) {
            match connections.iter().find(|c| c.id == *id) {
                Some(c) => cs.retarget(c),
                None => cs.forget(),
            }
        }
    }

    /// A level of `connection`'s schema arrived at `now`, or could not be loaded: the tree and
    /// the cache take it, a failure holds back what nobody asked for, and completion that
    /// waited for it learns whether it was the last.
    pub fn arrived(&mut self, connection: &str, request: &SchemaRequest, result: &Result<SchemaPart, DbError>, now: Instant) -> Arrived {
        let (mut taken, mut more) = (false, Vec::new());
        if let Some(cs) = self.by_connection.get_mut(connection) {
            taken = cs.apply(request, result);
            if taken && let Err(e) = result {
                if e.stage.is_connect() {
                    // The schema session could not connect: completion and the tree do not try
                    // again by themselves for a while.
                    cs.connect_failed(now);
                } else {
                    // A level that failed otherwise (Azure Monitor answering 429): completion
                    // does not ask for it again by itself for a while.
                    cs.level_failed(request, now);
                }
            }
            // Nodes open again after F5 as their levels come.
            more = cs.take_requests();
        }
        let completion_ready = self.completion_arrived(connection, request, now);
        Arrived { taken, more, completion_ready }
    }

    /// A schema level arrived, or failed: once the last level completion waits for has, it is
    /// ready to be offered again, with what is there (a level that failed is not asked for again
    /// by itself, so this ends). A level it does not wait for changes nothing. Whether it is
    /// ready now.
    fn completion_arrived(&mut self, connection: &str, request: &SchemaRequest, now: Instant) -> bool {
        let Some(w) = self.completion.as_mut() else { return false };
        if w.connection != connection || !w.awaiting.remove(request) || !w.awaiting.is_empty() {
            return false;
        }
        w.ready_at = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kvero_core::driver::{Engine, Stage};
    use kvero_core::schema::SchemaPath;

    use super::*;

    fn conn(id: &str, engine: Engine, db: Option<&str>) -> Connection {
        let mut c = Connection::new(engine);
        c.id = id.to_string();
        c.database = db.map(str::to_string);
        c
    }

    fn columns(table: &str) -> SchemaRequest {
        SchemaRequest::Columns { path: SchemaPath::new(None, None), table: table.to_string() }
    }

    /// A schema is made on first use, and one whose profile points at another database or
    /// engine since is retargeted when it is next used, not made again.
    #[test]
    fn a_schema_follows_its_profile_when_it_is_used() {
        let mut s = Schemas::default();
        let erp = conn("a", Engine::Mysql, Some("erp"));
        assert!(s.get("a").is_none());
        assert_eq!(s.of(&erp).load_roots(), Some(SchemaRequest::Databases));
        assert!(!s.get("a").unwrap().untouched());
        let crm = conn("a", Engine::Mysql, Some("crm"));
        assert!(s.of(&crm).untouched(), "retargeted: the tree loads again");
        assert!(s.get("a").unwrap().fits(&crm));
        assert!(s.cache("a").is_some());
        assert!(s.cache("b").is_none());
    }

    /// After a change of the profiles, the schemas of the connections that stay are kept, a
    /// moved one is retargeted and one that went is forgotten.
    #[test]
    fn moved_profiles_retarget_or_forget_their_schemas() {
        let mut s = Schemas::default();
        for c in [conn("stays", Engine::Sqlite, Some("/a")), conn("moves", Engine::Mysql, Some("erp")), conn("goes", Engine::Postgres, None)] {
            s.of(&c).load_roots();
        }
        let now = [conn("stays", Engine::Sqlite, Some("/a")), conn("moves", Engine::Mssql, Some("erp"))];
        s.moved(&now, |id| id == "stays");
        assert!(!s.get("stays").unwrap().untouched());
        let moved = s.get("moves").unwrap();
        assert!(moved.untouched() && moved.fits(&now[1]));
        assert!(s.get("goes").unwrap().untouched(), "forgotten, and kept for what is on its way");
    }

    /// Completion that waits for two levels is ready once the second came, not before; a level
    /// of another connection, or one it does not wait for, changes nothing.
    #[test]
    fn completion_is_ready_once_the_last_level_it_waits_for_came() {
        let mut s = Schemas::default();
        let c = conn("a", Engine::Sqlite, Some("/a"));
        s.of(&c);
        let (t1, t2) = (columns("t1"), columns("t2"));
        s.completion = Some(CompletionWait {
            tab: 1,
            connection: "a".into(),
            explicit: true,
            version: 7,
            awaiting: [t1.clone(), t2.clone()].into_iter().collect(),
            ready_at: None,
        });
        let now = Instant::now();
        let empty: Result<SchemaPart, DbError> = Ok(SchemaPart::Columns(Vec::new()));
        assert!(!s.arrived("b", &t1, &empty, now).completion_ready, "another connection's");
        assert!(!s.arrived("a", &columns("t3"), &empty, now).completion_ready, "not waited for");
        assert!(!s.arrived("a", &t1, &empty, now).completion_ready);
        let later = now + Duration::from_secs(1);
        assert!(s.arrived("a", &t2, &empty, later).completion_ready);
        assert_eq!(s.completion.as_ref().and_then(|w| w.ready_at), Some(later));
    }

    /// A level that fails to connect holds back what nobody asked for; one that fails
    /// otherwise is not asked for by completion for a while, and holds back nothing else.
    #[test]
    fn a_failed_level_holds_back_what_nobody_asked_for() {
        let mut s = Schemas::default();
        let c = conn("a", Engine::Sqlite, Some("/a"));
        let roots = s.of(&c).load_roots().expect("the top level");
        let now = Instant::now();
        let refused = Err(DbError::new(Stage::Tcp, "refused"));
        let a = s.arrived("a", &roots, &refused, now);
        assert!(a.taken && !a.completion_ready);
        assert!(s.get("a").unwrap().held_back(now));
        let t1 = columns("t1");
        let cs = s.of(&c);
        cs.connected();
        assert_eq!(cs.want_for_completion(vec![t1.clone()]), vec![t1.clone()]);
        assert!(s.arrived("a", &t1, &Err(DbError::new(Stage::Schema, "429")), now).taken);
        let cs = s.get("a").unwrap();
        assert!(cs.failed_lately(&t1, now) && !cs.held_back(now));
    }
}
