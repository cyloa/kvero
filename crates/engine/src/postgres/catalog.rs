//! What the catalog says of the types of a result's columns that tokio-postgres does not know:
//! an enum's values in their order, a domain's base, an array's element, a range's element, a
//! composite type's fields ([`Driver::schema_of`]).
//!
//! The connection's schema session reads them for every result. A type the tab's own
//! transaction made, not committed yet, only that transaction sees: then the tab's session reads
//! it, between the user's statements, in a savepoint that keeps the transaction as it was
//! whatever happens to the read ([`PgSession::orders_in_transaction`]).

use std::collections::HashMap;

use kvero_core::collate::Order;
use kvero_core::driver::{Column, ColumnKind, DbError, Engine, FromSchema, SchemaSource, Stage, TextRules};
use tokio_postgres::SimpleQueryMessage;
use tokio_postgres::types::Type;

use super::{PgSession, element_order, order_of, text_rules_of};
use crate::driver::Driver;
use crate::session::TxState;

/// A type as the catalog describes it ([`types_sql`]): its `typtype`, the element of an
/// array, the base of a domain, its name, an enum's values in their order, the element type of
/// a range or multirange, and the types of a composite type's fields in their order.
pub(super) struct CatalogType {
    kind: String,
    element: Option<u32>,
    base: Option<u32>,
    name: String,
    labels: Vec<String>,
    subtype: Option<u32>,
    fields: Vec<u32>,
}

/// How deep types over types are followed: a domain over an array of a domain is three.
const TYPE_DEPTH: u32 = 8;

/// [`order_of`] for the type of id `oid`, read from `catalog` where tokio-postgres does not
/// know it: an enum by its values, a composite type field by field, a range and a multirange by
/// their element type, a domain as its base, an array by its elements.
pub(super) fn order_by_id(oid: u32, catalog: &HashMap<u32, CatalogType>, depth: u32) -> Option<Order> {
    if let Some(t) = Type::from_oid(oid) {
        return order_of(&t);
    }
    let t = catalog.get(&oid).filter(|_| depth < TYPE_DEPTH)?;
    match (t.kind.as_str(), t.element, t.base) {
        ("e", _, _) => Some(Order::enumeration(t.labels.clone(), TextRules::EXACT)),
        ("c", _, _) => Some(Order::record(t.fields.iter().map(|&f| value_by_id(f, catalog, depth + 1)).collect())),
        ("r", _, _) => t.subtype.map(|e| Order::range(element_by_id(e, catalog, depth + 1))),
        ("m", _, _) => t.subtype.map(|e| Order::multirange(element_by_id(e, catalog, depth + 1))),
        ("d", _, Some(base)) => order_by_id(base, catalog, depth + 1),
        (_, Some(element), _) => Some(Order::array(element_by_id(element, catalog, depth + 1))),
        _ => None,
    }
}

/// How a value of the type of id `oid` compares as a field of a composite value: as
/// [`order_by_id`] has it (an array field as an array), else as an array's element would.
fn value_by_id(oid: u32, catalog: &HashMap<u32, CatalogType>, depth: u32) -> Order {
    order_by_id(oid, catalog, depth).unwrap_or_else(|| element_by_id(oid, catalog, depth))
}

/// [`element_order`] for the type of id `oid`, read from `catalog` where tokio-postgres does
/// not know it.
fn element_by_id(oid: u32, catalog: &HashMap<u32, CatalogType>, depth: u32) -> Order {
    if let Some(t) = Type::from_oid(oid) {
        return element_order(&t);
    }
    let Some(t) = catalog.get(&oid).filter(|_| depth < TYPE_DEPTH) else { return Order::Bytes };
    match (t.kind.as_str(), t.element, t.base) {
        ("d", _, Some(base)) => element_by_id(base, catalog, depth + 1),
        (_, Some(_), _) => Order::Bytes,
        _ => order_by_id(oid, catalog, depth).unwrap_or_else(|| Order::element(ColumnKind::from_type_name(Engine::Postgres, &t.name), text_rules_of(&t.name))),
    }
}

/// The query that reads the types of ids `oids` from the catalog, with the types they are over
/// (an array's element, a domain's base, a range's element, a composite's fields) and an enum's
/// values by `enumsortorder`. No statement
/// of the user's is prepared, so nothing depends on `search_path`, and the catalog is read anew
/// each time, as `ALTER TYPE … ADD VALUE` changes an enum. It reads the catalog alone: it casts
/// none of the user's data and calls no function that fails on what it reads.
pub(super) fn types_sql(oids: &[u32]) -> String {
    let mut oids = oids.to_vec();
    oids.sort_unstable();
    oids.dedup();
    let list: Vec<String> = oids.iter().map(u32::to_string).collect();
    // An array's element is followed only for arrays: other types have a `typelem` too
    // (`point`'s is `float8`).
    let element = "CASE WHEN p.typcategory = 'A' THEN p.typelem ELSE 0::pg_catalog.oid END";
    // A multirange names its range's element through `pg_range.rngmultitypid`, which servers
    // before PostgreSQL 14 do not have: read through `to_jsonb`, the query runs on them too.
    let subtype = "coalesce((SELECT r.rngsubtype FROM pg_catalog.pg_range r WHERE r.rngtypid = p.oid \
         OR (pg_catalog.to_jsonb(r) ->> 'rngmultitypid')::pg_catalog.oid = p.oid LIMIT 1), 0::pg_catalog.oid)";
    let fields = "ARRAY(SELECT a.atttypid FROM pg_catalog.pg_attribute a WHERE p.typtype = 'c' AND a.attrelid = p.typrelid \
         AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum)";
    format!(
        "WITH RECURSIVE t(oid) AS (SELECT unnest('{{{list}}}'::pg_catalog.oid[]) \
         UNION SELECT u.x FROM pg_catalog.pg_type p JOIN t ON p.oid = t.oid, \
         unnest(ARRAY[{element}, p.typbasetype, {subtype}] || {fields}) AS u(x) WHERE u.x <> 0) \
         SELECT p.oid, p.typtype, {element}, p.typbasetype, p.typname, e.enumlabel, {subtype}, {fields}::pg_catalog.text \
         FROM t JOIN pg_catalog.pg_type p ON p.oid = t.oid LEFT JOIN pg_catalog.pg_enum e ON e.enumtypid = p.oid \
         ORDER BY p.oid, e.enumsortorder",
        list = list.join(",")
    )
}

/// The types [`types_sql`] read, by their ids.
pub(super) fn read_types(msgs: &[SimpleQueryMessage]) -> HashMap<u32, CatalogType> {
    let mut catalog: HashMap<u32, CatalogType> = HashMap::new();
    for m in msgs {
        let SimpleQueryMessage::Row(r) = m else { continue };
        let get = |i| r.try_get(i).ok().flatten();
        let id = |i| get(i).and_then(|v: &str| v.parse::<u32>().ok()).filter(|&o| o != 0);
        let Some(oid) = id(0) else { continue };
        let t = catalog.entry(oid).or_insert_with(|| CatalogType {
            kind: get(1).unwrap_or("").to_string(),
            element: id(2),
            base: id(3),
            name: get(4).unwrap_or("").to_string(),
            labels: Vec::new(),
            subtype: id(6),
            fields: get(7).map(|f| f.trim_matches(['{', '}']).split(',').filter_map(|x| x.parse().ok()).collect()).unwrap_or_default(),
        });
        if let Some(label) = get(5) {
            t.labels.push(label.to_string());
        }
    }
    catalog
}

/// The type id a column asks the catalog about.
pub(super) fn type_source(c: &Column) -> Option<u32> {
    match c.schema_source {
        Some(SchemaSource::PostgresType(oid)) => Some(oid),
        _ => None,
    }
}

/// Per column, the order `catalog` gives its type.
pub(super) fn orders_of(columns: &[Column], catalog: &HashMap<u32, CatalogType>) -> Vec<FromSchema> {
    columns.iter().map(|c| FromSchema { order: type_source(c).and_then(|oid| order_by_id(oid, catalog, 0)), ..FromSchema::default() }).collect()
}

/// The savepoint the read in a transaction of the user's runs in.
const SAVEPOINT: &str = "kvero_type_lookup";

/// How often a rollback to [`SAVEPOINT`] is tried before the transaction is taken as lost.
const ROLLBACK_TRIES: usize = 3;

impl PgSession {
    /// The orders of the columns' types that the session's own transaction made and has not
    /// committed, which the schema session cannot see: of the types this session did not know
    /// when it connected (the schema session read the others), when the session is in a
    /// transaction that has not failed. Asked between the user's statements, never during one.
    ///
    /// The read is the catalog query of [`types_sql`] in a savepoint, so that an error in it
    /// (a cancel, the user's `statement_timeout` or `lock_timeout`, a lock on the catalog)
    /// leaves the transaction as it was: rolled back to the savepoint, which is released, the
    /// transaction goes on unaborted, with nothing of the read in it. The savepoint takes no
    /// transaction id (it writes nothing), the read takes no predicate lock (PostgreSQL's
    /// serializable isolation does not track the system catalogs) and uses the transaction's
    /// snapshot, which the user's statement before it already took, so a later `SET
    /// TRANSACTION` is refused as it was before. The tab's cancel reaches the catalog query alone:
    /// the savepoint's commands run outside any run of the session ([`crate::cancel::Runs`]),
    /// after every cancel on its way has reached the server, so neither a late cancel of the
    /// user's statement nor a new one can abort the transaction where no savepoint holds it.
    ///
    /// An error is returned only when the transaction could not be brought back (the session
    /// went, or the rollback to the savepoint failed three times): then it may have ended or
    /// failed, as the tab's state shows.
    pub(super) async fn orders_in_transaction(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        let unknown = |types: &HashMap<u32, (String, ColumnKind)>, c: &Column| type_source(c).filter(|oid| !types.contains_key(oid));
        let oids: Vec<u32> = columns.iter().filter_map(|c| unknown(&self.types, c)).collect();
        let none = vec![FromSchema::default(); columns.len()];
        if oids.is_empty() || self.transaction() != TxState::Open || !self.is_alive() {
            return Ok(none);
        }
        // Waits until a cancel on its way (the user's statement's) has reached the server.
        drop(self.runs.begin().await);
        if let Err(e) = self.request(&format!("SAVEPOINT {SAVEPOINT}")).await {
            // Nothing was read, and there is no savepoint to go back to.
            return if self.transaction() == TxState::Open { Ok(none) } else { Err(e) };
        }
        let read = {
            let _run = self.runs.begin().await;
            self.request(&types_sql(&oids)).await
        };
        drop(self.runs.begin().await);
        let found = match &read {
            Ok(msgs) => {
                let asked: Vec<Column> =
                    columns.iter().map(|c| c.clone().with_schema_source(unknown(&self.types, c).map(SchemaSource::PostgresType))).collect();
                orders_of(&asked, &read_types(msgs))
            }
            Err(_) => none,
        };
        let release = format!("RELEASE SAVEPOINT {SAVEPOINT}");
        if read.is_ok() && self.request(&release).await.is_ok() && self.transaction() == TxState::Open {
            return Ok(found);
        }
        let mut last = None;
        for _ in 0..ROLLBACK_TRIES {
            if !self.is_alive() {
                break;
            }
            match self.request(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}; {release}")).await {
                Ok(_) if self.transaction() == TxState::Open => return Ok(found),
                Ok(_) => {}
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| DbError::new(Stage::Query, "the transaction could not be brought back after reading a type made in it")))
    }

    /// A request of [`PgSession::orders_in_transaction`], given up after [`REQUEST_WAIT`]: the
    /// network under the session died, and with it the session, which is given up.
    async fn request(&mut self, sql: &str) -> Result<Vec<SimpleQueryMessage>, DbError> {
        match tokio::time::timeout(REQUEST_WAIT, self.client.simple_query(sql)).await {
            Ok(r) => r.map_err(|e| self.error(&e, None, Stage::Query)),
            Err(_) => {
                self.give_up();
                Err(DbError::new(Stage::Disconnected, "the server did not answer the reading of a type made in the transaction"))
            }
        }
    }
}

/// How long a request of the read in a transaction waits for the server.
const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
