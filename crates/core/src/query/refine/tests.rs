use super::*;
use serde_json::json;

fn col(name: &str, type_name: &str, kind: ColumnKind) -> Column {
    Column::new(name, type_name, kind)
}

/// An Azure Monitor `requests` result's columns, as far as these tests need them.
fn requests() -> Vec<Column> {
    vec![
        col("timestamp", "datetime", ColumnKind::TimestampTz),
        col("name", "string", ColumnKind::Text),
        col("duration", "real", ColumnKind::Float),
        col("resultCode", "long", ColumnKind::Integer),
        col("success", "bool", ColumnKind::Bool),
        col("customDimensions", "dynamic", ColumnKind::Json),
        col("customMeasurements", "dynamic", ColumnKind::Json),
        col("Region", "string", ColumnKind::Text),
    ]
}

/// The JSON of a cell with `leaf` at `path`, a string of JSON at each [`Step::Parse`].
fn rooted(path: &[Step], leaf: &serde_json::Value) -> serde_json::Value {
    let mut v = leaf.clone();
    for step in path.iter().rev() {
        v = match step {
            Step::Key(k) => json!({ k.as_str(): v }),
            Step::Index(i) => {
                let mut a = vec![json!(null); *i];
                a.push(v);
                serde_json::Value::Array(a)
            }
            Step::Parse => serde_json::Value::String(v.to_string()),
        };
    }
    v
}

/// What "Copy the path" copies for `path` inside the dynamic column `name`.
fn kql_path(name: &str, path: &[Step]) -> String {
    path_text(Engine::AzureLogs, &col(name, "dynamic", ColumnKind::Json), path)
}

fn kql(col: usize, value: Value<'_>, how: How) -> Result<String, Refusal> {
    refine(Engine::AzureLogs, None, "requests\n| take 10", &requests(), col, value, how).map(|r| r.written)
}

#[test]
fn a_cell_becomes_a_where_after_the_query() {
    let r = refine(Engine::AzureLogs, None, "requests\n| take 10", &requests(), 1, Value::Cell(Cell::Text("GET /")), How::Only).unwrap();
    assert_eq!(r.sql, "requests\n| take 10\n| where name == 'GET /'");
    assert_eq!(r.written, "| where name == 'GET /'");
    assert_eq!(kql(1, Value::Cell(Cell::Text("it's")), How::Without).as_deref(), Ok("| where name != 'it\\'s'"));
    assert_eq!(
        kql(0, Value::Cell(Cell::Text("2026-12-08T02:00:00.1234567Z")), How::Only).as_deref(),
        Ok("| where timestamp == datetime(2026-12-08T02:00:00.1234567Z)")
    );
    assert_eq!(kql(2, Value::Cell(Cell::Float(12.5)), How::Only).as_deref(), Ok("| where duration == 12.5"));
    assert_eq!(kql(3, Value::Cell(Cell::Int(404)), How::Without).as_deref(), Ok("| where resultCode != 404"));
    assert_eq!(kql(4, Value::Cell(Cell::Bool(false)), How::Only).as_deref(), Ok("| where success == false"));
}

#[test]
fn null_and_the_empty_string_are_asked_about_by_name() {
    assert_eq!(kql(1, Value::Cell(Cell::Text("")), How::Only).as_deref(), Ok("| where isempty(name)"));
    assert_eq!(kql(1, Value::Cell(Cell::Null), How::Without).as_deref(), Ok("| where isnotempty(name)"));
    assert_eq!(kql(3, Value::Cell(Cell::Null), How::Only).as_deref(), Ok("| where isnull(resultCode)"));
    assert_eq!(kql(5, Value::Cell(Cell::Null), How::Without).as_deref(), Ok("| where isnotnull(customDimensions)"));
}

#[test]
fn a_value_inside_a_dynamic_is_compared_as_its_json_type() {
    let at = |k: &str| vec![Step::Key(k.into())];
    let (region, dur, flag) = (at("Region"), at("duration ms"), at("cached"));
    let west = json!("west");
    assert_eq!(kql(5, Value::Inner(&region, &rooted(&region, &west)), How::Only).as_deref(), Ok("| where tostring(customDimensions.Region) == 'west'"));
    let n = json!(12.5);
    assert_eq!(kql(6, Value::Inner(&dur, &rooted(&dur, &n)), How::Without).as_deref(), Ok("| where todouble(customMeasurements['duration ms']) != 12.5"));
    let i = json!(3);
    assert_eq!(
        kql(6, Value::Inner(&dur, &rooted(&dur, &i)), How::Only).as_deref(),
        Ok("| where todouble(customMeasurements['duration ms']) == 3"),
        "3.4 is no 3"
    );
    let b = json!(true);
    assert_eq!(kql(5, Value::Inner(&flag, &rooted(&flag, &b)), How::Only).as_deref(), Ok("| where tobool(customDimensions.cached) == true"));
    let null = json!(null);
    assert_eq!(kql(5, Value::Inner(&flag, &rooted(&flag, &null)), How::Only).as_deref(), Ok("| where isnull(customDimensions.cached)"));
    let deep = vec![Step::Key("items".into()), Step::Index(0), Step::Key("where".into())];
    assert_eq!(
        kql(5, Value::Inner(&deep, &rooted(&deep, &west)), How::Only).as_deref(),
        Ok("| where tostring(customDimensions.items[0]['where']) == 'west'"),
        "a KQL word in brackets"
    );
    let obj = json!({"a": 1});
    assert_eq!(kql(5, Value::Inner(&region, &rooted(&region, &obj)), How::Only), Err(Refusal::Whole));
    assert_eq!(kql(5, Value::Cell(Cell::Text("{\"a\":1}")), How::Only), Err(Refusal::Whole), "a whole dynamic");
    assert_eq!(kql(5, Value::Cell(Cell::Text("not json")), How::Only), Err(Refusal::NotJson), "nothing inside to use");
    assert_eq!(
        kql(5, Value::Cell(Cell::Text("\"west\"")), How::Only).as_deref(),
        Ok("| where tostring(customDimensions) == 'west'"),
        "a dynamic of one string"
    );
}

#[test]
fn extend_makes_a_column_of_a_value_inside_a_dynamic() {
    let path = vec![Step::Key("Operation Name".into())];
    let v = json!("GET /");
    assert_eq!(
        kql(5, Value::Inner(&path, &rooted(&path, &v)), How::Extend).as_deref(),
        Ok("| extend Operation_Name = tostring(customDimensions['Operation Name'])")
    );
    let n = json!(2.5);
    let dur = vec![Step::Key("duration".into())];
    assert_eq!(
        kql(6, Value::Inner(&dur, &rooted(&dur, &n)), How::Extend).as_deref(),
        Ok("| extend customMeasurements_duration = todouble(customMeasurements.duration)"),
        "the result has a duration"
    );
    let region = vec![Step::Key("Region".into())];
    assert_eq!(
        kql(5, Value::Inner(&region, &rooted(&region, &v)), How::Extend).as_deref(),
        Ok("| extend customDimensions_Region = tostring(customDimensions.Region)")
    );
    let element = vec![Step::Index(1)];
    assert_eq!(kql(5, Value::Inner(&element, &rooted(&element, &json!([1]))), How::Extend).as_deref(), Ok("| extend customDimensions_1 = customDimensions[1]"));
    assert_eq!(kql(1, Value::Cell(Cell::Text("a")), How::Extend), Err(Refusal::NotInside));
    let mut taken = requests();
    taken.push(col("customDimensions_Region", "string", ColumnKind::Text));
    let r = refine(Engine::AzureLogs, None, "requests", &taken, 5, Value::Inner(&region, &rooted(&region, &v)), How::Extend).unwrap();
    assert_eq!(r.written, "| extend customDimensions_Region2 = tostring(customDimensions.Region)");
}

#[test]
fn a_kql_block_without_one_query_is_refused() {
    let r = refine(Engine::AzureLogs, None, "T | take 1; U | take 1", &requests(), 1, Value::Cell(Cell::Text("a")), How::Only);
    assert_eq!(r, Err(Refusal::Kql(kql::Refusal::Batch)));
    assert!(!r.unwrap_err().to_string().contains("check"), "said as a filter's refusal, not a check's");
}

#[test]
fn a_sql_cell_becomes_a_condition_in_where() {
    let cols = vec![col("id", "int4", ColumnKind::Integer), col("note", "text", ColumnKind::Text), col("doc", "jsonb", ColumnKind::Json)];
    let pg =
        |c: usize, cell: Cell<'_>, how: How| refine(Engine::Postgres, None, "SELECT * FROM t ORDER BY id", &cols, c, Value::Cell(cell), how).map(|r| r.sql);
    assert_eq!(pg(0, Cell::Int(7), How::Only).as_deref(), Ok("SELECT * FROM t WHERE id = 7 ORDER BY id"));
    assert_eq!(pg(1, Cell::Text("O'Brien"), How::Without).as_deref(), Ok("SELECT * FROM t WHERE note <> 'O''Brien' ORDER BY id"));
    assert_eq!(pg(1, Cell::Null, How::Only).as_deref(), Ok("SELECT * FROM t WHERE note IS NULL ORDER BY id"));
    assert_eq!(pg(1, Cell::Null, How::Without).as_deref(), Ok("SELECT * FROM t WHERE note IS NOT NULL ORDER BY id"));
    assert_eq!(pg(2, Cell::Text("{}"), How::Only), Err(Refusal::Whole));
    assert_eq!(pg(2, Cell::Text(" [1]"), How::Only), Err(Refusal::Whole));
    assert_eq!(pg(2, Cell::Text("\"open\""), How::Only), Err(Refusal::JsonValue), "a JSON string is no whole object");
    assert_eq!(pg(0, Cell::Int(7), How::Extend), Err(Refusal::NotInside));
    let path = vec![Step::Key("a".into())];
    let v = json!(1);
    assert_eq!(refine(Engine::Postgres, None, "SELECT * FROM t", &cols, 2, Value::Inner(&path, &rooted(&path, &v)), How::Extend), Err(Refusal::NotInside));
    let long = "x".repeat(MAX_LITERAL + 1);
    assert_eq!(pg(1, Cell::Text(&long), How::Only), Err(Refusal::TooLong));
    let ms = refine(Engine::Mssql, None, "SELECT note FROM t", &cols[1..2], 0, Value::Cell(Cell::Text("Grüße")), How::Only).unwrap();
    assert_eq!(ms.sql, "SELECT note FROM t WHERE note = N'Grüße'");
}

/// A single-precision float shows the shortest text that reads back as it, which as a double
/// is another number: PostgreSQL's `real` compares as one only with the literal cast to it, and
/// MySQL's FLOAT shows rounded to 6 digits, which no literal finds.
#[test]
fn a_single_precision_float_is_compared_as_one() {
    let f = |engine: Engine, type_name: &str, cell: Cell<'_>, how: How| {
        let cols = vec![col("price", type_name, ColumnKind::Float)];
        refine(engine, None, "SELECT price FROM t", &cols, 0, Value::Cell(cell), how).map(|r| r.written)
    };
    assert_eq!(f(Engine::Postgres, "float4", Cell::Float(9.9), How::Only).as_deref(), Ok("WHERE price = CAST(9.9 AS real)"));
    assert_eq!(f(Engine::Postgres, "float4", Cell::Float(9.9), How::Without).as_deref(), Ok("WHERE price <> CAST(9.9 AS real)"));
    assert_eq!(f(Engine::Postgres, "float8", Cell::Float(9.9), How::Only).as_deref(), Ok("WHERE price = 9.9"));
    assert_eq!(f(Engine::Postgres, "float4", Cell::Null, How::Only).as_deref(), Ok("WHERE price IS NULL"));
    assert_eq!(f(Engine::Mysql, "float", Cell::Text("1.23457"), How::Only), Err(Refusal::Rounded));
    assert_eq!(f(Engine::Mysql, "float", Cell::Null, How::Without).as_deref(), Ok("WHERE price IS NOT NULL"));
    assert_eq!(f(Engine::Mysql, "double", Cell::Float(1.2345678), How::Only).as_deref(), Ok("WHERE price = 1.2345678"));
    assert_eq!(f(Engine::Mssql, "real", Cell::Float(9.9), How::Only).as_deref(), Ok("WHERE price = 9.9"), "SQL Server makes the literal a real");
    assert!(Refusal::Rounded.to_string().contains("FLOAT"));
}

#[test]
fn a_path_is_written_as_kql_reads_it() {
    let path = [Step::Key("where".into()), Step::Index(0), Step::Key("0abc".into()), Step::Key("Region".into()), Step::Key("a b".into())];
    assert_eq!(kql_path("customDimensions", &path), "customDimensions['where'][0]['0abc'].Region['a b']");
    assert_eq!(kql_path("my col", &[Step::Key("a".into())]), "['my col'].a");
}

/// A string of JSON inside a dynamic (App Insights' way with an object in customDimensions) is
/// parsed on the way to what it holds.
#[test]
fn a_string_of_json_is_parsed_on_the_way() {
    let path = vec![Step::Key("cart".into()), Step::Parse, Step::Key("items".into())];
    let two = json!(2);
    assert_eq!(
        kql(5, Value::Inner(&path, &rooted(&path, &two)), How::Only).as_deref(),
        Ok("| where todouble(parse_json(tostring(customDimensions.cart)).items) == 2")
    );
    assert_eq!(
        kql(5, Value::Inner(&path, &rooted(&path, &two)), How::Extend).as_deref(),
        Ok("| extend items = todouble(parse_json(tostring(customDimensions.cart)).items)")
    );
    let deeper = [Step::Key("cart".into()), Step::Parse, Step::Key("skus".into()), Step::Parse, Step::Index(0)];
    assert_eq!(kql_path("customDimensions", &deeper), "parse_json(tostring(parse_json(tostring(customDimensions.cart)).skus))[0]");
    let sku = json!("A-1");
    assert_eq!(
        kql(5, Value::Inner(&deeper, &rooted(&deeper, &sku)), How::Extend).as_deref(),
        Ok("| extend skus_0 = tostring(parse_json(tostring(parse_json(tostring(customDimensions.cart)).skus))[0])")
    );
    assert_eq!(kql_path("payload", &[Step::Parse, Step::Key("a".into())]), "parse_json(tostring(payload)).a", "a dynamic that is a string of JSON");
}

/// A value inside JSON on a SQL server, a string of JSON on the way, is read with the server's
/// own JSON functions and compared as its JSON type; text is read as JSON only where it is
/// JSON, so a row of other text does not stop the query.
#[test]
fn a_value_inside_json_is_read_by_the_servers_functions() {
    let cols = vec![col("id", "int", ColumnKind::Integer), col("doc", "json", ColumnKind::Json)];
    let at = |engine: Engine, path: &[Step], v: &serde_json::Value, how: How| {
        refine(engine, Some("16.4"), "SELECT id, doc FROM t", &cols, 1, Value::Inner(path, &rooted(path, v)), how).map(|r| r.written)
    };
    let items = [Step::Key("cart".into()), Step::Parse, Step::Key("items".into())];
    let two = json!(2);
    let cases = [
        (Engine::Postgres, "WHERE ((CASE WHEN (doc ->> 'cart') IS JSON THEN (doc ->> 'cart')::jsonb END) -> 'items')::jsonb = '2'::jsonb"),
        (
            Engine::Mysql,
            "WHERE JSON_UNQUOTE(JSON_EXTRACT(CASE WHEN JSON_VALID(JSON_UNQUOTE(JSON_EXTRACT(doc, '$.cart'))) THEN JSON_UNQUOTE(JSON_EXTRACT(doc, '$.cart')) END, '$.items')) = 2",
        ),
        (
            Engine::Mssql,
            "WHERE TRY_CAST(JSON_VALUE(CASE WHEN ISJSON(JSON_VALUE(doc, '$.cart')) = 1 THEN JSON_VALUE(doc, '$.cart') END, '$.items') AS bigint) = 2",
        ),
        (
            Engine::Sqlite,
            "WHERE json_extract(CASE WHEN json_valid(json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart')) THEN json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart') END, '$.items') = 2",
        ),
    ];
    for (engine, want) in cases {
        assert_eq!(at(engine, &items, &two, How::Only).as_deref(), Ok(want), "{engine:?}");
    }
    let region = [Step::Key("region".into())];
    let eu = json!("eu");
    assert_eq!(at(Engine::Postgres, &region, &eu, How::Without).as_deref(), Ok("WHERE doc ->> 'region' <> 'eu'"));
    let deep = [Step::Key("a b".into()), Step::Index(0), Step::Key("ok".into())];
    let yes = json!(true);
    assert_eq!(at(Engine::Postgres, &deep, &yes, How::Only).as_deref(), Ok("WHERE (doc -> 'a b' -> 0 -> 'ok')::jsonb = 'true'::jsonb"));
    assert_eq!(at(Engine::Sqlite, &deep, &yes, How::Only).as_deref(), Ok("WHERE json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.\"a b\"[0].ok') = 1"));
    assert_eq!(at(Engine::Mssql, &deep, &yes, How::Only).as_deref(), Ok("WHERE JSON_VALUE(doc, '$.\"a b\"[0].ok') = 'true'"));
    let null = json!(null);
    assert_eq!(at(Engine::Mysql, &region, &null, How::Only).as_deref(), Ok("WHERE JSON_TYPE(JSON_EXTRACT(doc, '$.region')) = 'NULL'"));
    assert_eq!(
        at(Engine::Sqlite, &region, &null, How::Without).as_deref(),
        Ok("WHERE json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.region') IS NOT NULL")
    );
    // A text column of JSON: its path starts with the text's own.
    let text = vec![col("doc", "nvarchar", ColumnKind::Text)];
    let parsed = [Step::Parse, Step::Key("region".into())];
    let pg = refine(Engine::Postgres, Some("17.2"), "SELECT doc FROM t", &text, 0, Value::Inner(&parsed, &rooted(&parsed, &eu)), How::Only).map(|r| r.written);
    assert_eq!(pg.as_deref(), Ok("WHERE (CASE WHEN (doc) IS JSON THEN (doc)::jsonb END) ->> 'region' = 'eu'"));
    let ms = refine(Engine::Mssql, None, "SELECT doc FROM t", &text, 0, Value::Inner(&parsed, &rooted(&parsed, &eu)), How::Only).map(|r| r.written);
    assert_eq!(ms.as_deref(), Ok("WHERE JSON_VALUE(CASE WHEN ISJSON(doc) = 1 THEN doc END, '$.region') = 'eu'"));
    assert_eq!(at(Engine::Sqlite, &region, &json!({"a": 1}), How::Only), Err(Refusal::Whole));
}

/// A JSON column whose value is a string of JSON: the string's text is read, not a member of the
/// string, which every row would miss.
#[test]
fn a_json_value_that_is_a_string_of_json_is_read_from_its_text() {
    let cols = vec![col("doc", "jsonb", ColumnKind::Json)];
    let path = [Step::Parse, Step::Key("a".into())];
    let one = json!(1);
    let root = rooted(&path, &one);
    assert_eq!(root, json!("{\"a\":1}"));
    let at = |engine: Engine| refine(engine, Some("16.1"), "SELECT doc FROM t", &cols, 0, Value::Inner(&path, &root), How::Only).map(|r| r.written);
    assert_eq!(at(Engine::Postgres).as_deref(), Ok("WHERE ((CASE WHEN (doc #>> '{}') IS JSON THEN (doc #>> '{}')::jsonb END) -> 'a')::jsonb = '1'::jsonb"));
    assert_eq!(
        at(Engine::Mysql).as_deref(),
        Ok("WHERE JSON_UNQUOTE(JSON_EXTRACT(CASE WHEN JSON_VALID(JSON_UNQUOTE(doc)) THEN JSON_UNQUOTE(doc) END, '$.a')) = 1")
    );
}

/// Each server's limits: PostgreSQL before 16 cannot pass over text that is no JSON, SQL
/// Server's JSON_VALUE reads no string over 4,000 characters, SQLite's paths name no member with
/// a `"` in its name.
#[test]
fn a_value_a_server_cannot_read_safely_is_refused() {
    let json = vec![col("doc", "jsonb", ColumnKind::Json)];
    let on = |engine: Engine, server: Option<&str>, cols: &[Column], path: &[Step], root: &serde_json::Value| {
        refine(engine, server, "SELECT doc FROM t", cols, 0, Value::Inner(path, root), How::Only).map(|r| r.written)
    };
    let items = [Step::Key("cart".into()), Step::Parse, Step::Key("items".into())];
    let cart = rooted(&items, &json!(2));
    assert_eq!(on(Engine::Postgres, Some("15.8"), &json, &items, &cart), Err(Refusal::OldPostgres));
    assert_eq!(on(Engine::Postgres, None, &json, &items, &cart), Err(Refusal::OldPostgres), "no version, no IS JSON");
    assert!(on(Engine::Postgres, Some("16.4 (Debian 16.4-1.pgdg120+1)"), &json, &items, &cart).is_ok());
    let region = [Step::Key("region".into())];
    assert!(on(Engine::Postgres, Some("9.6"), &json, &region, &json!({"region": "eu"})).is_ok(), "nothing to read as JSON");

    // SQL Server: a string of JSON of 4,001 characters read with JSON_VALUE, and one compared.
    let pad = "x".repeat(4000);
    let long_cart = json!({"cart": json!({"items": 2, "pad": pad}).to_string()});
    assert_eq!(on(Engine::Mssql, None, &json, &items, &long_cart), Err(Refusal::LongForSqlServer));
    assert!(on(Engine::Postgres, Some("17.0"), &json, &items, &long_cart).is_ok());
    let text = vec![col("doc", "nvarchar", ColumnKind::Text)];
    let own = [Step::Parse, Step::Key("items".into())];
    let long_text = json!(json!({"items": 2, "pad": pad}).to_string());
    assert!(on(Engine::Mssql, None, &text, &own, &long_text).is_ok(), "the column's own text is no JSON_VALUE's");
    let note = json!({"region": "y".repeat(4001)});
    assert_eq!(on(Engine::Mssql, None, &json, &region, &note), Err(Refusal::LongForSqlServer));
    assert!(on(Engine::Sqlite, None, &json, &region, &note).is_ok());

    let quoted = [Step::Key("say \"hi\"".into())];
    let said = json!({"say \"hi\"": "yes"});
    assert_eq!(on(Engine::Sqlite, None, &json, &quoted, &said), Err(Refusal::QuoteInPath));
    assert_eq!(on(Engine::Mssql, None, &json, &quoted, &said).as_deref(), Ok("WHERE JSON_VALUE(doc, '$.\"say \\\"hi\\\"\"') = 'yes'"));
    assert!(Refusal::OldPostgres.to_string().contains("16"));
}

/// A KQL number is compared as a double, as a measurement that shows 3 may be 3.4 in another
/// row; past 2^53, where a double is no longer exact, as a long.
#[test]
fn a_kql_number_is_compared_as_a_double_unless_it_is_too_big() {
    let dur = [Step::Key("duration".into())];
    let three = json!(3);
    assert_eq!(
        kql(6, Value::Inner(&dur, &rooted(&dur, &three)), How::Extend).as_deref(),
        Ok("| extend customMeasurements_duration = todouble(customMeasurements.duration)")
    );
    let big = json!(9_007_199_254_740_993_i64);
    assert_eq!(kql(6, Value::Inner(&dur, &rooted(&dur, &big)), How::Only).as_deref(), Ok("| where tolong(customMeasurements.duration) == 9007199254740993"));
    let negative = json!(-5);
    assert_eq!(kql(6, Value::Inner(&dur, &rooted(&dur, &negative)), How::Without).as_deref(), Ok("| where todouble(customMeasurements.duration) != -5"));
}

/// "Copy the path" copies what the tab's server reads: KQL's path, a SQL server's functions.
#[test]
fn a_path_is_copied_as_the_server_reads_it() {
    let path = [Step::Key("cart".into()), Step::Parse, Step::Key("items".into())];
    let text = col("doc", "TEXT", ColumnKind::Text);
    let json = col("doc", "jsonb", ColumnKind::Json);
    let own = [Step::Parse, Step::Key("cart".into()), Step::Parse, Step::Key("items".into())];
    assert_eq!(path_text(Engine::Sqlite, &text, &own), "json_extract(json_extract(doc, '$.cart'), '$.items')");
    assert_eq!(path_text(Engine::Postgres, &json, &path), "(doc ->> 'cart')::jsonb ->> 'items'");
    assert_eq!(path_text(Engine::Mysql, &json, &path), "JSON_EXTRACT(JSON_UNQUOTE(JSON_EXTRACT(doc, '$.cart')), '$.items')");
    assert_eq!(path_text(Engine::Mssql, &text, &own), "JSON_VALUE(JSON_VALUE(doc, '$.cart'), '$.items')");
    let dims = col("customDimensions", "dynamic", ColumnKind::Json);
    assert_eq!(path_text(Engine::AzureLogs, &dims, &path), "parse_json(tostring(customDimensions.cart)).items");
}
