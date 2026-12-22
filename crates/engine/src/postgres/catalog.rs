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

/// How long the name of a composite type's collation may be ([`Order::name`]), which spells out
/// the order of every field of every type within it. A type is expanded for each field that uses
/// it, so a few types of many fields within each other would grow without limit, on the core
/// thread and again wherever the name is written or read. Two levels of a hundred fields each
/// stay well below it.
const MAX_RECORD: usize = 256 * 1024;

/// How long the names of the collations of one result's columns may be together.
const MAX_RESULT: usize = 16 * 1024 * 1024;

/// An order, and the length of its collation's name.
#[derive(Clone, Debug)]
struct Built {
    order: Order,
    size: usize,
}

impl Built {
    /// An order made of no other type of the database's own, whose name is written to measure it.
    fn plain(order: Order) -> Built {
        Built { size: order.name().len(), order }
    }

    /// `of` its element, whose collation's name `prefix` stands before.
    fn over(self, prefix: &str, of: fn(Order) -> Order) -> Built {
        Built { order: of(self.order), size: prefix.len() + self.size }
    }

    /// A composite type of `fields`; None when its collation's name would be longer than
    /// [`MAX_RECORD`].
    fn record(fields: Vec<Built>) -> Option<Built> {
        // Each field's name follows its length, an underscore before each of the two.
        let size = fields.iter().fold("record".len(), |size, f| size.saturating_add(f.size + f.size.to_string().len() + 2));
        (size <= MAX_RECORD).then(|| Built { order: Order::record(fields.into_iter().map(|f| f.order).collect()), size })
    }
}

/// The orders of the types tokio-postgres does not know, by their definitions in `catalog`. Each
/// type is built once for each depth it is met at and shared by the fields and columns that use
/// it.
struct TypeOrders<'a> {
    catalog: &'a HashMap<u32, CatalogType>,
    /// What [`TypeOrders::by_id`] built, by the type's id and depth.
    built: HashMap<(u32, u32), Option<Built>>,
}

impl TypeOrders<'_> {
    fn new(catalog: &HashMap<u32, CatalogType>) -> TypeOrders<'_> {
        TypeOrders { catalog, built: HashMap::new() }
    }

    /// [`order_of`] for the type of id `oid`, read from the catalog where tokio-postgres does not
    /// know it: an enum by its values, a composite type field by field, a range and a multirange
    /// by their element type, a domain as its base, an array by its elements. None, so that its
    /// values compare as text, also for a composite type too large to spell out
    /// ([`MAX_RECORD`]).
    fn by_id(&mut self, oid: u32, depth: u32) -> Option<Built> {
        if let Some(t) = Type::from_oid(oid) {
            return order_of(&t).map(Built::plain);
        }
        if let Some(built) = self.built.get(&(oid, depth)) {
            return built.clone();
        }
        let built = self.build(oid, depth);
        self.built.insert((oid, depth), built.clone());
        built
    }

    fn build(&mut self, oid: u32, depth: u32) -> Option<Built> {
        let t = self.catalog.get(&oid).filter(|_| depth < TYPE_DEPTH)?;
        match (t.kind.as_str(), t.element, t.base) {
            ("e", _, _) => Some(Built::plain(Order::enumeration(t.labels.clone(), TextRules::EXACT))),
            ("c", _, _) => Built::record(t.fields.iter().map(|&f| self.value_by_id(f, depth + 1)).collect()),
            ("r", _, _) => t.subtype.map(|e| self.element_by_id(e, depth + 1).over("range_", Order::range)),
            ("m", _, _) => t.subtype.map(|e| self.element_by_id(e, depth + 1).over("multirange_", Order::multirange)),
            ("d", _, Some(base)) => self.by_id(base, depth + 1),
            (_, Some(element), _) => Some(self.element_by_id(element, depth + 1).over("array_", Order::array)),
            _ => None,
        }
    }

    /// How a value of the type of id `oid` compares as a field of a composite value: as
    /// [`TypeOrders::by_id`] has it (an array field as an array), else as an array's element
    /// would.
    fn value_by_id(&mut self, oid: u32, depth: u32) -> Built {
        self.by_id(oid, depth).unwrap_or_else(|| self.element_by_id(oid, depth))
    }

    /// [`element_order`] for the type of id `oid`, read from the catalog where tokio-postgres
    /// does not know it.
    fn element_by_id(&mut self, oid: u32, depth: u32) -> Built {
        if let Some(t) = Type::from_oid(oid) {
            return Built::plain(element_order(&t));
        }
        let Some(t) = self.catalog.get(&oid).filter(|_| depth < TYPE_DEPTH) else { return Built::plain(Order::Bytes) };
        match (t.kind.as_str(), t.element, t.base) {
            ("d", _, Some(base)) => self.element_by_id(base, depth + 1),
            (_, Some(_), _) => Built::plain(Order::Bytes),
            _ => self
                .by_id(oid, depth)
                .unwrap_or_else(|| Built::plain(Order::element(ColumnKind::from_type_name(Engine::Postgres, &t.name), text_rules_of(&t.name)))),
        }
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

/// Per column, the order `catalog` gives its type; none for the columns past [`MAX_RESULT`].
pub(super) fn orders_of(columns: &[Column], catalog: &HashMap<u32, CatalogType>) -> Vec<FromSchema> {
    let mut orders = TypeOrders::new(catalog);
    let mut left = MAX_RESULT;
    let order = |c| {
        let built = type_source(c).and_then(|oid| orders.by_id(oid, 0)).filter(|b| b.size <= left)?;
        left -= built.size;
        Some(built.order)
    };
    columns.iter().map(order).map(|order| FromSchema { order, ..FromSchema::default() }).collect()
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

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::time::{Duration, Instant};

    use super::*;

    const INT4: u32 = 23;
    const TEXT: u32 = 25;
    const DATE: u32 = 1082;
    /// `int4[]`.
    const INT4_ARRAY: u32 = 1007;

    fn of_kind(kind: &str, name: &str) -> CatalogType {
        CatalogType { kind: kind.into(), element: None, base: None, name: name.into(), labels: Vec::new(), subtype: None, fields: Vec::new() }
    }

    fn composite(fields: Vec<u32>) -> CatalogType {
        CatalogType { fields, ..of_kind("c", "composite") }
    }

    fn column(oid: u32) -> Column {
        Column::new("c", "t", ColumnKind::Text).with_schema_source(Some(SchemaSource::PostgresType(oid)))
    }

    /// The order of a column of the type of id `oid`, whose measured size is its name's.
    fn order(oid: u32, catalog: &HashMap<u32, CatalogType>) -> Option<Order> {
        let built = TypeOrders::new(catalog).by_id(oid, 0);
        if let Some(b) = &built {
            assert_eq!(b.size, b.order.name().len(), "{}", b.order.name());
        }
        let order = orders_of(&[column(oid)], catalog).remove(0).order;
        assert_eq!(order, built.map(|b| b.order));
        order
    }

    /// Types within types sort by all their parts: an enum by its values, a domain as its base,
    /// an array and a range by their elements, a composite field by field.
    #[test]
    fn types_order_by_their_definitions() {
        let catalog = HashMap::from([
            (90_001, CatalogType { labels: vec!["sad".into(), "ok".into(), "happy".into()], ..of_kind("e", "mood") }),
            (90_002, CatalogType { base: Some(90_001), ..of_kind("d", "my_mood") }),
            (90_003, CatalogType { element: Some(90_002), ..of_kind("b", "_my_mood") }),
            (90_004, CatalogType { subtype: Some(90_001), ..of_kind("r", "moods") }),
            (90_005, CatalogType { subtype: Some(DATE), ..of_kind("m", "days") }),
            (90_006, composite(vec![INT4, TEXT, 90_002, 90_003, INT4_ARRAY])),
            (90_007, composite(vec![90_006, 90_004, 90_006])),
            (90_008, of_kind("b", "citext")),
            (90_009, CatalogType { element: Some(90_008), ..of_kind("b", "_citext") }),
        ]);
        let named = |oid| order(oid, &catalog).map(|o| o.name());
        let mood = "enum_x_736164_6f6b_6861707079";
        assert_eq!(named(90_001).as_deref(), Some(mood));
        assert_eq!(named(90_002).as_deref(), Some(mood));
        assert_eq!(named(90_003), Some(format!("array_{mood}")));
        assert_eq!(named(90_004), Some(format!("range_{mood}")));
        assert_eq!(named(90_005).as_deref(), Some("multirange_date"));
        let inner = format!("record_7_decimal_6_binary_{}_{mood}_{}_array_{mood}_13_array_decimal", mood.len(), mood.len() + 6);
        assert_eq!(named(90_006), Some(inner.clone()));
        assert_eq!(named(90_007), Some(format!("record_{0}_{inner}_{1}_range_{mood}_{0}_{inner}", inner.len(), mood.len() + 6)));
        assert_eq!((named(90_008), named(90_010), named(INT4)), (None, None, None));
        assert_eq!(named(90_009), Some(format!("array_{}", Order::element(ColumnKind::Text, text_rules_of("citext")).name())));
        let record = order(90_006, &catalog).unwrap();
        assert_eq!(record.compare("(9,a,sad,,)", "(10,a,sad,,)"), Ordering::Less);
        assert_eq!(record.compare("(1,a,happy,,)", "(1,a,ok,,)"), Ordering::Greater);
        assert_eq!(record.compare("(1,a,ok,\"{ok,sad}\",)", "(1,a,ok,\"{ok,ok}\",)"), Ordering::Less);
    }

    /// Composite types of 40 fields each, every field of the next one: the two innermost levels
    /// are spelled out (1600 fields), eight are not. Each type is built once, so neither the
    /// orders nor their names take long, whatever the depth and the number of columns; what is
    /// too large compares as text.
    #[test]
    fn nested_types_of_many_fields_stay_small() {
        let nested = |levels: u32| -> HashMap<u32, CatalogType> {
            (0..levels).map(|i| (90_000 + i, composite(vec![if i + 1 < levels { 90_001 + i } else { INT4 }; 40]))).collect()
        };
        let two = order(90_000, &nested(2)).unwrap();
        let leaves = Order::record(vec![Order::record(vec![Order::element(ColumnKind::Integer, TextRules::EXACT); 40]); 40]);
        assert_eq!(two, leaves);

        let start = Instant::now();
        for levels in [3, 8, 20] {
            let catalog = nested(levels);
            let found = orders_of(&vec![column(90_000); 100], &catalog);
            let sizes: usize = found.iter().filter_map(|f| f.order.as_ref()).map(|o| o.name().len()).sum();
            assert!(sizes <= MAX_RESULT, "{levels} levels: {sizes}");
            for f in found.iter().filter_map(|f| f.order.as_ref()) {
                assert!(f.name().len() <= MAX_RECORD, "{levels} levels");
                assert_eq!(f.compare("(1,2)", "(1,3)"), Ordering::Less, "no value of the type: byte-wise");
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

        // A result of many columns, each just small enough.
        let found = orders_of(&vec![column(90_000); 2000], &nested(2));
        let sizes: usize = found.iter().filter_map(|f| f.order.as_ref()).map(|o| o.name().len()).sum();
        assert!(found[0].order.is_some() && found[1999].order.is_none() && sizes <= MAX_RESULT, "{sizes}");
    }
}
