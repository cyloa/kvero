use super::measure::{digit_counts, measure_sql};
use super::statement::{Block, has_distinct_from, statement_block};
use super::table::*;
use super::values::ValuesTable;
use super::write::{Val, check, copy_text, literal, plain_decimal};
use super::*;
use crate::driver::Column;
use crate::value::{Cell, Decimal};

fn col(name: &str, source: usize, kind: ColumnKind, type_sql: &str, key: bool) -> UploadColumn {
    UploadColumn { name: name.into(), source, kind, type_sql: type_sql.into(), collation: None, key }
}

/// A cell of a column of `family` on `engine` as its literal, or why it is refused.
fn lit(engine: Engine, family: Family, kind: ColumnKind, cell: Cell<'_>) -> Result<String, String> {
    let v = check(engine, &family, kind, cell)?;
    let mut out = String::new();
    literal(&Dialect::of(engine.sql_dialect().unwrap()), &v, &mut out);
    Ok(out)
}

const TS: Family = Family::Timestamp { fraction: Some(6), utc: false };

#[test]
fn types_are_chosen_per_engine_from_the_kind_and_the_measure() {
    let m = ColumnMeasure { texts: 3, max_bytes: 12, int_digits: 4, frac_digits: 2, ..ColumnMeasure::default() };
    let t = |e, k| choose(e, k, &m).type_sql;
    assert_eq!(t(Engine::Mssql, ColumnKind::Integer), "bigint");
    assert_eq!(t(Engine::Postgres, ColumnKind::Float), "double precision");
    assert_eq!(t(Engine::Mysql, ColumnKind::Float), "double");
    assert_eq!(t(Engine::Mssql, ColumnKind::Decimal), "decimal(6,2)");
    assert_eq!(t(Engine::Mysql, ColumnKind::Decimal), "decimal(6,2)");
    assert_eq!(t(Engine::Postgres, ColumnKind::Decimal), "numeric");
    assert_eq!(t(Engine::Mssql, ColumnKind::Text), "nvarchar(12)");
    assert_eq!(t(Engine::Mysql, ColumnKind::Text), "varchar(12)");
    assert_eq!(t(Engine::Postgres, ColumnKind::Text), "text");
    assert_eq!(t(Engine::Mssql, ColumnKind::TimestampTz), "datetimeoffset(7)");
    assert_eq!(t(Engine::Mssql, ColumnKind::Timestamp), "datetime2(7)");
    assert_eq!(t(Engine::Mysql, ColumnKind::Uuid), "char(36)");
    assert_eq!(t(Engine::Postgres, ColumnKind::Binary), "bytea");
    assert_eq!(t(Engine::Sqlite, ColumnKind::Date), "TEXT");
    assert_eq!(t(Engine::Postgres, ColumnKind::Interval), "interval");
    assert_eq!(t(Engine::Mssql, ColumnKind::Interval), "nvarchar(12)");
    // MySQL keeps no offset, and says so.
    assert!(choose(Engine::Mysql, ColumnKind::TimestampTz, &m).note.unwrap().contains("UTC"));
    // Long text goes past the row.
    let long = ColumnMeasure { texts: 1, max_bytes: 5_000, ..ColumnMeasure::default() };
    assert_eq!(choose(Engine::Mssql, ColumnKind::Text, &long).type_sql, "nvarchar(max)");
    assert_eq!(choose(Engine::Mysql, ColumnKind::Text, &ColumnMeasure { max_bytes: 20_000, ..long }).type_sql, "longtext");
    // A column of empty texts still has a length.
    assert_eq!(choose(Engine::Mssql, ColumnKind::Text, &ColumnMeasure::default()).type_sql, "nvarchar(1)");
}

#[test]
fn a_decimal_beyond_the_servers_digits_goes_as_text() {
    let m = ColumnMeasure { texts: 1, max_bytes: 50, int_digits: 30, frac_digits: 12, ..ColumnMeasure::default() };
    let c = choose(Engine::Mssql, ColumnKind::Decimal, &m);
    assert_eq!(c.type_sql, "nvarchar(50)");
    assert!(c.note.unwrap().contains("42 digits"));
    assert_eq!(choose(Engine::Mysql, ColumnKind::Decimal, &m).type_sql, "decimal(42,12)");
    let wide_scale = ColumnMeasure { frac_digits: 31, int_digits: 1, ..m };
    assert_eq!(choose(Engine::Mysql, ColumnKind::Decimal, &wide_scale).type_sql, "varchar(50)");
}

#[test]
fn an_untyped_column_is_typed_by_what_it_holds() {
    let base = ColumnMeasure::default();
    let k = |m: ColumnMeasure| choose(Engine::Postgres, ColumnKind::Other, &m).type_sql;
    assert_eq!(k(ColumnMeasure { integers: 4, nulls: 1, ..base.clone() }), "bigint");
    assert_eq!(k(ColumnMeasure { integers: 4, reals: 1, ..base.clone() }), "double precision");
    assert_eq!(k(ColumnMeasure { blobs: 2, ..base.clone() }), "bytea");
    assert_eq!(k(ColumnMeasure { integers: 2, texts: 1, ..base.clone() }), "text");
    assert_eq!(k(ColumnMeasure { nulls: 3, ..base }), "text");
}

#[test]
fn families_are_read_from_the_targets_types() {
    let f = |e, t| family_of(e, t, ColumnKind::Text);
    assert_eq!(f(Engine::Mssql, "nvarchar(40)"), Family::Text { max: Some(40), unit: Unit::Utf16 });
    assert_eq!(f(Engine::Mssql, "varchar(max)"), Family::Text { max: None, unit: Unit::Chars });
    assert_eq!(f(Engine::Mssql, "datetime"), Family::Timestamp { fraction: Some(3), utc: false });
    assert_eq!(f(Engine::Mssql, "datetime2(2)"), Family::Timestamp { fraction: Some(2), utc: false });
    assert_eq!(f(Engine::Mssql, "decimal(10,2)"), Family::Decimal(Some((10, 2))));
    assert_eq!(f(Engine::Mssql, "binary(8)"), Family::Binary { max: Some(8) });
    assert_eq!(f(Engine::Postgres, "numeric"), Family::Decimal(None));
    assert_eq!(f(Engine::Postgres, "numeric(12,3)"), Family::Decimal(Some((12, 3))));
    assert_eq!(f(Engine::Postgres, "timestamp(3) with time zone"), Family::TimestampTz { fraction: Some(3) });
    assert_eq!(f(Engine::Postgres, "timestamp without time zone"), TS);
    assert_eq!(f(Engine::Postgres, "character varying(20)"), Family::Text { max: Some(20), unit: Unit::Chars });
    assert_eq!(f(Engine::Postgres, "character varying"), Family::Text { max: None, unit: Unit::Chars });
    assert_eq!(f(Engine::Postgres, "public.mood"), Family::Other);
    assert_eq!(f(Engine::Mysql, "int(11) unsigned"), Family::Integer);
    assert_eq!(f(Engine::Mysql, "tinyint(1)"), Family::Integer);
    assert_eq!(f(Engine::Mysql, "text"), Family::Text { max: Some(65_535), unit: Unit::Bytes });
    assert_eq!(f(Engine::Mysql, "time"), Family::Time { fraction: Some(0), duration: true });
    assert_eq!(f(Engine::Mysql, "enum('a','b')"), Family::Other);
    // MySQL's datetime holding a timestamp with a time zone: in UTC.
    assert_eq!(family_of(Engine::Mysql, "datetime(6)", ColumnKind::TimestampTz), Family::Timestamp { fraction: Some(6), utc: true });
    assert_eq!(f(Engine::Sqlite, "INTEGER"), Family::Integer);
}

#[test]
fn numbers_are_written_for_their_column() {
    let int = |c| lit(Engine::Mssql, Family::Integer, ColumnKind::Text, c);
    assert_eq!(int(Cell::Int(-42)), Ok("-42".into()));
    assert_eq!(int(Cell::Text("1.5e3")), Ok("1500".into()));
    assert_eq!(int(Cell::Text(" 7 ")), Ok("7".into()));
    assert!(int(Cell::Text("1.5")).unwrap_err().contains("whole"));
    assert!(int(Cell::Text("abc")).unwrap_err().contains("not a number"));
    assert_eq!(int(Cell::Float(3.0)), Ok("3".into()));

    let dec = |e, ps, c| lit(e, Family::Decimal(ps), ColumnKind::Decimal, c);
    assert_eq!(dec(Engine::Mssql, Some((10, 2)), Cell::Text("12.50")), Ok("12.5".into()));
    assert_eq!(dec(Engine::Mssql, Some((10, 2)), Cell::Text("-.5E-1")), Ok("-0.05".into()));
    // More digits after the point are rounded half away from zero, as the servers do.
    assert_eq!(dec(Engine::Mssql, Some((10, 2)), Cell::Text("1.005")), Ok("1.01".into()));
    assert_eq!(dec(Engine::Mssql, Some((10, 2)), Cell::Float(5.5 * 1.1)), Ok("6.05".into()));
    assert_eq!(dec(Engine::Postgres, Some((4, 2)), Cell::Text("-0.004")), Ok("0.00".into()));
    assert_eq!(dec(Engine::Mysql, Some((5, 0)), Cell::Text("-12.5")), Ok("-13".into()));
    // Rounding may carry into a digit the column has no room for.
    assert_eq!(dec(Engine::Mssql, Some((4, 2)), Cell::Text("9.995")), Ok("10.00".into()));
    assert!(dec(Engine::Mssql, Some((3, 2)), Cell::Text("9.995")).unwrap_err().contains("before the point"));
    assert!(dec(Engine::Mssql, Some((4, 2)), Cell::Text("123")).unwrap_err().contains("before the point"));
    assert_eq!(dec(Engine::Mysql, None, Cell::Float(0.1)), Ok("0.1".into()));
    assert_eq!(dec(Engine::Postgres, None, Cell::Text("NaN")), Ok("'NaN'".into()));
    assert!(dec(Engine::Mssql, None, Cell::Text("NaN")).unwrap_err().contains("NaN"));

    let float = |e, c| lit(e, Family::Float, ColumnKind::Float, c);
    assert_eq!(float(Engine::Postgres, Cell::Float(f64::INFINITY)), Ok("'Infinity'".into()));
    assert_eq!(float(Engine::Sqlite, Cell::Float(f64::NEG_INFINITY)), Ok("-9e999".into()));
    assert!(float(Engine::Mysql, Cell::Float(f64::NAN)).is_err());
    assert_eq!(float(Engine::Mssql, Cell::Float(1.5)), Ok("1.5".into()));
}

#[test]
fn decimals_are_expanded_without_their_exponent() {
    let p = |s| plain_decimal(&Decimal::parse(s).unwrap());
    assert_eq!(p("1.5e3").as_deref(), Some("1500"));
    assert_eq!(p("-1.5E-2").as_deref(), Some("-0.015"));
    assert_eq!(p("+.50e1").as_deref(), Some("5"));
    assert_eq!(p("0e9").as_deref(), Some("0"));
    assert_eq!(p("12.340").as_deref(), Some("12.34"));
    assert_eq!(p("1e2000"), None);
    assert_eq!(digit_counts("-0012.3400"), (2, 2));
    assert_eq!(digits(Cell::Float(1e-5)), Some((0, 5)));
    assert_eq!(digits(Cell::Int(-1234)), Some((4, 0)));
    assert_eq!(digits(Cell::Text("1.25e2")), Some((3, 0)));
    assert_eq!(digits(Cell::Text("abc")), None);
}

#[test]
fn booleans_and_uuids_and_bytes() {
    let b = |e, c| lit(e, Family::Bool, ColumnKind::Text, c);
    assert_eq!(b(Engine::Postgres, Cell::Text("Yes")), Ok("true".into()));
    assert_eq!(b(Engine::Mssql, Cell::Text("f")), Ok("0".into()));
    assert_eq!(b(Engine::Mssql, Cell::Int(1)), Ok("1".into()));
    assert_eq!(b(Engine::Mysql, Cell::Text("true")), Ok("1".into()));
    assert_eq!(b(Engine::Sqlite, Cell::Bool(false)), Ok("0".into()));
    assert!(b(Engine::Mssql, Cell::Int(2)).is_err());

    let u = |c| lit(Engine::Postgres, Family::Uuid, ColumnKind::Uuid, c);
    assert_eq!(u(Cell::Text("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa")), Ok("'aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa'".into()));
    assert_eq!(u(Cell::Bytes(&[0x3d; 16])), Ok("'3d3d3d3d-3d3d-3d3d-3d3d-3d3d3d3d3d3d'".into()));
    // Bytes as the target converts them: SQL Server's first three groups byte-reversed.
    let bytes: Vec<u8> = (0..16).map(|i| i * 0x11).collect();
    assert_eq!(u(Cell::Bytes(&bytes)), Ok("'00112233-4455-6677-8899-aabbccddeeff'".into()));
    let ms = lit(Engine::Mssql, Family::Uuid, ColumnKind::Uuid, Cell::Bytes(&bytes));
    assert_eq!(ms, Ok("'33221100-5544-7766-8899-aabbccddeeff'".into()));
    assert!(u(Cell::Text("nope")).is_err());

    let bin = |e, max, c| lit(e, Family::Binary { max }, ColumnKind::Binary, c);
    assert_eq!(bin(Engine::Mssql, None, Cell::Bytes(&[0xca, 0xfe])), Ok("0xCAFE".into()));
    assert_eq!(bin(Engine::Postgres, None, Cell::Bytes(&[0xca])), Ok("E'\\\\xCA'::bytea".into()));
    assert_eq!(bin(Engine::Mysql, None, Cell::Text("A")), Ok("X'41'".into()));
    assert_eq!(bin(Engine::Sqlite, None, Cell::Bytes(&[0x00, 0xff])), Ok("X'00FF'".into()));
    assert!(bin(Engine::Mssql, Some(1), Cell::Bytes(&[1, 2])).unwrap_err().contains("2 bytes"));
}

#[test]
fn dates_are_checked_for_what_the_target_holds() {
    let d = |e, s| lit(e, Family::Date, ColumnKind::Date, Cell::Text(s));
    assert_eq!(d(Engine::Mssql, "2026-02-28"), Ok("'2026-02-28'".into()));
    assert!(d(Engine::Mssql, "2026-02-30").unwrap_err().contains("no day 30"));
    assert_eq!(d(Engine::Postgres, "2024-02-29"), Ok("'2024-02-29'".into()));
    assert_eq!(d(Engine::Postgres, "0044-03-15 BC"), Ok("'0044-03-15 BC'".into()));
    assert!(d(Engine::Mysql, "0044-03-15 BC").unwrap_err().contains("BC"));
    assert_eq!(d(Engine::Postgres, "infinity"), Ok("'infinity'".into()));
    assert!(d(Engine::Mssql, "-infinity").unwrap_err().contains("infinity"));
    assert!(d(Engine::Mysql, "0000-00-00").unwrap_err().contains("zero date"));
    assert!(d(Engine::Mssql, "2026-01-01 10:00:00").unwrap_err().contains("time of day"));
    assert!(d(Engine::Mssql, "12345-01-01").unwrap_err().contains("9999"));
    assert!(d(Engine::Mssql, "yesterday").unwrap_err().contains("not a date"));
}

#[test]
fn timestamps_keep_their_wall_clock_or_move_to_utc() {
    let ts = |e, f, s| lit(e, f, ColumnKind::Timestamp, Cell::Text(s));
    // SQL Server reads the T form under every DATEFORMAT and language.
    assert_eq!(ts(Engine::Mssql, TS, "2026-12-05 10:11:12.5"), Ok("'2026-12-05T10:11:12.5'".into()));
    // An offset is dropped where the column has none, as the servers drop it.
    assert_eq!(ts(Engine::Postgres, TS, "2026-12-05 10:11:12+02"), Ok("'2026-12-05 10:11:12'".into()));
    // MySQL's datetime holding a timestamp with a time zone: moved to UTC, across midnight.
    let utc = Family::Timestamp { fraction: Some(6), utc: true };
    assert_eq!(ts(Engine::Mysql, utc, "2026-01-01 01:30:00+02:00"), Ok("'2025-12-31 23:30:00'".into()));
    assert!(ts(Engine::Mssql, Family::Timestamp { fraction: Some(3), utc: false }, "2026-01-01 00:00:00.1234").unwrap_err().contains("3"));
    assert!(ts(Engine::Mssql, Family::Timestamp { fraction: Some(0), utc: false }, "2026-01-01 00:00:00.5").is_err());
    assert!(ts(Engine::Mysql, TS, "2026-01-01 24:00:00").unwrap_err().contains("24:00"));
    assert_eq!(ts(Engine::Postgres, TS, "2026-01-01 24:00:00"), Ok("'2026-01-01 24:00:00'".into()));

    let tz = |e, s| lit(e, Family::TimestampTz { fraction: Some(7) }, ColumnKind::TimestampTz, Cell::Text(s));
    assert_eq!(tz(Engine::Mssql, "2026-12-05 10:00:00+05:30"), Ok("'2026-12-05T10:00:00+05:30'".into()));
    // No offset is UTC; an offset with seconds, which SQL Server does not write, moves to UTC.
    assert_eq!(tz(Engine::Mssql, "2026-12-05 10:00:00"), Ok("'2026-12-05T10:00:00+00:00'".into()));
    assert_eq!(tz(Engine::Mssql, "1900-01-01 10:00:00+00:19:32"), Ok("'1900-01-01T09:40:28+00:00'".into()));
    assert_eq!(tz(Engine::Postgres, "2026-12-05 10:00:00-08"), Ok("'2026-12-05 10:00:00-08:00'".into()));
}

#[test]
fn times_are_a_time_of_day_except_mysqls() {
    let t = |e, f, s| lit(e, f, ColumnKind::Time, Cell::Text(s));
    let day = Family::Time { fraction: Some(7), duration: false };
    let duration = Family::Time { fraction: Some(0), duration: true };
    assert_eq!(t(Engine::Mssql, day, "10:11:12.25"), Ok("'10:11:12.25'".into()));
    assert!(t(Engine::Mssql, day, "25:00:00").unwrap_err().contains("time of day"));
    assert!(t(Engine::Mssql, day, "-01:00:00").is_err());
    assert_eq!(t(Engine::Postgres, day, "24:00:00"), Ok("'24:00:00'".into()));
    assert_eq!(t(Engine::Postgres, day, "10:00:00+02"), Ok("'10:00:00+02:00'".into()));
    assert_eq!(t(Engine::Mysql, duration, "-838:59:59"), Ok("'-838:59:59'".into()));
    assert!(t(Engine::Mysql, duration, "839:00:00").unwrap_err().contains("838"));
    assert!(t(Engine::Mysql, duration, "10:00:00.5").unwrap_err().contains("fractions"));
}

#[test]
fn text_is_measured_in_its_columns_unit() {
    let t = |e, max, unit, s| lit(e, Family::Text { max: Some(max), unit }, ColumnKind::Text, Cell::Text(s));
    // One character, two UTF-16 units, four bytes.
    assert!(t(Engine::Postgres, 1, Unit::Chars, "😀").is_ok());
    assert!(t(Engine::Mssql, 1, Unit::Utf16, "😀").unwrap_err().contains("2 UTF-16 units"));
    assert!(t(Engine::Mysql, 3, Unit::Bytes, "😀").unwrap_err().contains("4 bytes"));
    assert!(t(Engine::Postgres, 10, Unit::Chars, "a\0b").unwrap_err().contains("NUL"));
    // A number in a text column is its text.
    assert_eq!(lit(Engine::Mssql, Family::Text { max: None, unit: Unit::Utf16 }, ColumnKind::Integer, Cell::Int(5)), Ok("'5'".into()));
    // KQL's timespan, which PostgreSQL does not read, goes as its seconds.
    assert_eq!(lit(Engine::Postgres, Family::Interval, ColumnKind::Interval, Cell::Text("1.02:03:04.5")), Ok("'93784.5 seconds'".into()));
    assert_eq!(lit(Engine::Postgres, Family::Interval, ColumnKind::Interval, Cell::Text("3 days")), Ok("'3 days'".into()));
}

#[test]
fn copy_text_escapes_what_copy_reads() {
    let c = |v: Val<'_>| {
        let mut out = String::new();
        copy_text(&v, &mut out);
        out
    };
    assert_eq!(c(Val::Null), "\\N");
    assert_eq!(c(Val::Text("a\tb\nc\\d\r".into())), "a\\tb\\nc\\\\d\\r");
    assert_eq!(c(Val::Bytes((&[0xca, 0xfe][..]).into())), "\\\\xCAFE");
    assert_eq!(c(Val::Bool(true)), "t");
}

#[test]
fn rows_are_written_for_the_way_they_go_in() {
    let cols = vec![col("id", 1, ColumnKind::Integer, "bigint", true), col("name", 0, ColumnKind::Text, "nvarchar(10)", false)];
    let cells = [Cell::Text("it's"), Cell::Int(7)];
    let mut out = RowText::default();
    // MySQL's rows go in by INSERT, as tuples.
    let my_cols = vec![col("id", 1, ColumnKind::Integer, "bigint", true), col("name", 0, ColumnKind::Text, "varchar(10)", false)];
    let tuples = Rows::new(Dialect::of(sql::Dialect::Mysql), &my_cols);
    assert_eq!(tuples.fill(), Fill::Insert);
    tuples.write(|i| cells[i], &mut out).unwrap();
    assert_eq!(out.text, "(7,'it''s')");
    assert_eq!(out.keys, "id = 7");

    let pg = Rows::new(Dialect::of(sql::Dialect::Postgres), &cols);
    assert_eq!(pg.fill(), Fill::Copy);
    pg.write(|i| cells[i], &mut out).unwrap();
    assert_eq!(out.text, "7\tit's");

    // SQL Server's bulk load: each value apart, as text, NULL as None.
    let rows = Rows::new(Dialect::of(sql::Dialect::Mssql), &cols);
    assert_eq!(rows.fill(), Fill::Load);
    rows.write(|i| cells[i], &mut out).unwrap();
    assert_eq!(out.values, [Loaded::Text(Some("7".into())), Loaded::Text(Some("it's".into()))]);
    assert_eq!(out.keys, "id = 7");
    rows.write(|i| [Cell::Null, Cell::Int(8)][i], &mut out).unwrap();
    assert_eq!(out.values, [Loaded::Text(Some("8".into())), Loaded::Text(None)]);

    let null_key = [Cell::Text("x"), Cell::Null];
    let e = rows.write(|i| null_key[i], &mut out).unwrap_err();
    assert_eq!(e.column, "id");
    assert!(e.why.contains("NULL"));

    let long = [Cell::Text("far too long a name"), Cell::Int(1)];
    let e = rows.write(|i| long[i], &mut out).unwrap_err();
    assert_eq!(e.to_string(), "name is 19 UTF-16 units long, more than the column's 10");
    // The value itself is never in the refusal.
    assert!(!e.to_string().contains("far too long"));
}

#[test]
fn the_tables_statements_quote_every_name() {
    let mut cols = vec![col("id", 0, ColumnKind::Integer, "bigint", true), col("na]me", 1, ColumnKind::Text, "nvarchar(10)", false)];
    assert_eq!(create_sql(Engine::Mssql, "fixes", &cols), "CREATE TABLE #fixes ([id] bigint NOT NULL, [na]]me] nvarchar(10) COLLATE DATABASE_DEFAULT)");
    cols[1].collation = Some("Latin1_General_CI_AS".into());
    assert!(create_sql(Engine::Mssql, "fixes", &cols).contains("nvarchar(10) COLLATE Latin1_General_CI_AS"));
    let pg = vec![col("id", 0, ColumnKind::Integer, "bigint", true)];
    assert_eq!(create_sql(Engine::Postgres, "fixes", &pg), "CREATE TEMP TABLE fixes (\"id\" bigint NOT NULL)");
    assert_eq!(create_sql(Engine::Mysql, "fixes", &pg), "CREATE TEMPORARY TABLE fixes (`id` bigint NOT NULL)");
    assert_eq!(insert_head(Engine::Mssql, "fixes", &pg), "INSERT INTO #fixes ([id]) VALUES ");
    assert_eq!(copy_sql("fixes", &pg), "COPY fixes (\"id\") FROM STDIN");
    // SQL Server's bulk load stages every value as text, bytes as bytes, then converts them.
    let staged = [cols[0].clone(), cols[1].clone(), col("b", 2, ColumnKind::Binary, "varbinary(20)", false)];
    assert_eq!(
        load_create_sql(&staged),
        "IF OBJECT_ID('tempdb..#kvero_upload_rows') IS NOT NULL DROP TABLE #kvero_upload_rows; CREATE TABLE #kvero_upload_rows (n bigint NOT NULL, \
         v0 nvarchar(max) COLLATE DATABASE_DEFAULT NULL, v1 nvarchar(max) COLLATE Latin1_General_CI_AS NULL, v2 varbinary(max) NULL)"
    );
    assert_eq!(load_insert_sql("fixes", &staged, None), "INSERT INTO #fixes ([id], [na]]me], [b]) SELECT v0, v1, v2 FROM #kvero_upload_rows");
    assert!(load_insert_sql("fixes", &staged, Some((3, 4))).ends_with("FROM #kvero_upload_rows WHERE n BETWEEN 3 AND 4"));
    assert_eq!(key_sql(Engine::Mssql, "fixes", &pg).unwrap(), "ALTER TABLE #fixes ADD PRIMARY KEY ([id])");
    assert_eq!(key_sql(Engine::Sqlite, "fixes", &pg).unwrap(), "CREATE UNIQUE INDEX temp.\"_kvero_key_fixes\" ON fixes (\"id\")");
    assert_eq!(key_sql(Engine::Mssql, "fixes", &cols[1..]), None);
    assert_eq!(
        duplicates_sql(Engine::Mssql, "fixes", &pg).unwrap(),
        "SELECT TOP 10 [id], count(*) FROM #fixes GROUP BY [id] HAVING count(*) > 1 ORDER BY count(*) DESC"
    );
    assert_eq!(
        duplicates_sql(Engine::Postgres, "fixes", &pg).unwrap(),
        "SELECT \"id\", count(*) FROM fixes GROUP BY \"id\" HAVING count(*) > 1 ORDER BY count(*) DESC LIMIT 10"
    );
    assert_eq!(
        duplicates_sql(Engine::Mysql, "fixes", &pg).unwrap(),
        "SELECT `id`, count(*) FROM fixes GROUP BY `id` HAVING count(*) > 1 ORDER BY count(*) DESC LIMIT 10"
    );
    assert_eq!(
        duplicates_sql(Engine::Sqlite, "fixes", &pg).unwrap(),
        "SELECT \"id\", count(*) FROM fixes GROUP BY \"id\" HAVING count(*) > 1 ORDER BY count(*) DESC LIMIT 10"
    );
    assert_eq!(duplicates_sql(Engine::AzureLogs, "fixes", &pg), None, "no SQL, no upload");
    assert_eq!(duplicates_sql(Engine::Mssql, "fixes", &cols[1..]), None, "no key columns");
    assert_eq!(analyze_sql(Engine::Postgres, "fixes").unwrap(), "ANALYZE fixes");
    assert_eq!(analyze_sql(Engine::Mysql, "fixes"), None);
    assert_eq!(drop_sql(Engine::Postgres, "fixes", None), "DROP TABLE IF EXISTS pg_temp.\"fixes\"");
    assert_eq!(drop_sql(Engine::Mysql, "fixes", None), "DROP TEMPORARY TABLE IF EXISTS fixes");
    // MySQL's table is in the database it was made in, wherever the session is now.
    assert_eq!(drop_sql(Engine::Mysql, "fixes", Some("shop")), "DROP TEMPORARY TABLE IF EXISTS `shop`.fixes");
    // SQL Server 2012 and 2014 have no DROP TABLE IF EXISTS.
    assert_eq!(drop_sql(Engine::Mssql, "fixes", None), "IF OBJECT_ID('tempdb..#fixes') IS NOT NULL DROP TABLE #fixes");
    assert_eq!(drop_sql(Engine::Sqlite, "fixes", None), "DROP TABLE IF EXISTS temp.\"fixes\"");
    // A NULL stays NULL in MySQL's timestamp, whatever explicit_defaults_for_timestamp says.
    let ts = vec![col("id", 0, ColumnKind::Integer, "bigint", true), col("shipped", 1, ColumnKind::Timestamp, "timestamp", false)];
    assert_eq!(create_sql(Engine::Mysql, "fixes", &ts), "CREATE TEMPORARY TABLE fixes (`id` bigint NOT NULL, `shipped` timestamp NULL)");
    assert_eq!(create_sql(Engine::Postgres, "fixes", &ts), "CREATE TEMP TABLE fixes (\"id\" bigint NOT NULL, \"shipped\" timestamp)");
}

#[test]
fn names_are_plain_identifiers() {
    assert_eq!(name_problem(Engine::Mssql, "fixes"), None);
    assert!(name_problem(Engine::Mssql, "").is_some());
    assert!(name_problem(Engine::Mssql, "1st").is_some());
    assert!(name_problem(Engine::Mssql, "my fixes").is_some());
    assert!(name_problem(Engine::Postgres, "Fixes").unwrap().contains("lower case"));
    assert!(name_problem(Engine::Mysql, "_kvero_x").unwrap().contains("reserved"));
    assert!(name_problem(Engine::Postgres, "select").unwrap().contains("reserved word"));
    assert!(name_problem(Engine::Mssql, &"x".repeat(61)).is_some());
    assert_eq!(shown_name(Engine::Mssql, "fixes"), "#fixes");
    assert!(target_problem(Engine::AzureLogs, false).is_some());
    assert!(target_problem(Engine::Postgres, true).unwrap().contains("VALUES"));
    assert_eq!(target_problem(Engine::Postgres, false), None);
}

#[test]
fn the_name_check_reads_what_the_session_has() {
    assert_eq!(name_check_sql(Engine::Mssql, "fixes"), "SELECT OBJECT_ID('tempdb..#fixes')");
    assert_eq!(name_check_sql(Engine::Postgres, "fixes"), "SELECT pg_catalog.to_regclass('fixes')::pg_catalog.text");
    assert!(name_taken(Engine::Mssql, "fixes", &[Cell::Int(-123)]).unwrap_err().contains("#fixes"));
    assert_eq!(name_taken(Engine::Mssql, "fixes", &[Cell::Null]), Ok(()));
    assert!(name_taken(Engine::Postgres, "orders", &[Cell::Text("public.orders")]).unwrap_err().contains("public.orders"));
    assert!(name_taken(Engine::Mysql, "fixes", &[Cell::Null, Cell::Int(0)]).unwrap_err().contains("USE"));
    assert!(name_taken(Engine::Mysql, "fixes", &[Cell::Text("shop"), Cell::Int(1)]).unwrap_err().contains("hide"));
    assert_eq!(name_taken(Engine::Mysql, "fixes", &[Cell::Text("shop"), Cell::Int(0)]), Ok(()));
    assert!(name_taken(Engine::Sqlite, "fixes", &[Cell::Int(1)]).is_err());
    assert_eq!(read_settings(&[Cell::Text("shop"), Cell::Text("STRICT_TRANS_TABLES,NO_BACKSLASH_ESCAPES"), Cell::Int(67_108_864)]), (false, Some(67_108_864)));
    assert_eq!(read_settings(&[Cell::Text("shop"), Cell::Text(""), Cell::Text("1024")]), (true, Some(1024)));
}

#[test]
fn a_target_table_is_named_as_typed() {
    assert_eq!(name_parts(Engine::Mssql, "[my db].dbo.[Orders]"), Some(vec!["my db".into(), "dbo".into(), "Orders".into()]));
    assert_eq!(name_parts(Engine::Postgres, "public . \"Orders\""), Some(vec!["public".into(), "Orders".into()]));
    assert_eq!(name_parts(Engine::Postgres, "orders; drop table x"), None);
    assert_eq!(name_parts(Engine::Postgres, "a.b.c.d"), None);
    assert_eq!(name_parts(Engine::Postgres, "a."), None);
    let sql = target_columns_sql(Engine::Mssql, "[my db].dbo.Orders").unwrap();
    assert!(sql.contains("FROM [my db].sys.columns"));
    assert!(sql.contains("OBJECT_ID('[my db].dbo.Orders')"));
    // As typed: PostgreSQL folds the unquoted name as the user's statements will.
    let sql = target_columns_sql(Engine::Postgres, " Orders ").unwrap();
    assert!(sql.contains("to_regclass('Orders')"));
    let sql = target_columns_sql(Engine::Postgres, "public.\"it's\"").unwrap();
    assert!(sql.contains("to_regclass('public.\"it''s\"')"));
    let sql = target_columns_sql(Engine::Mysql, "shop.orders").unwrap();
    assert!(sql.contains("TABLE_SCHEMA = 'shop' AND TABLE_NAME = 'orders'"));
    assert!(target_columns_sql(Engine::Mysql, "a.b.c").is_err());
    assert!(target_columns_sql(Engine::Sqlite, "it's").is_err());
}

#[test]
fn which_temporary_tables_are_still_there() {
    let names = vec![("fixes".to_string(), None), ("it's".to_string(), Some("shop".to_string()))];
    let Some(StillThere::Query(q)) = still_there(Engine::Mssql, &names) else { panic!() };
    assert!(q.contains("(VALUES ('fixes'), ('it''s'))"));
    let Some(StillThere::Probes(p)) = still_there(Engine::Mysql, &names) else { panic!() };
    assert_eq!(p[0], ("fixes".to_string(), "SELECT 1 FROM fixes WHERE 1 = 0".to_string()));
    assert_eq!(p[1], ("it's".to_string(), "SELECT 1 FROM `shop`.`it's` WHERE 1 = 0".to_string()));
    assert_eq!(still_there(Engine::Postgres, &[]), None);
}

/// The dialog says which column will not fit its type before anything is sent: a text longer
/// than the column in the unit it counts, more digits before the point; more after it are
/// rounded, which it says without refusing.
#[test]
fn what_does_not_fit_its_type_is_said() {
    use crate::upload::fit_problem;
    let m = ColumnMeasure { texts: 3, max_bytes: 1_200, max_chars: 1_001, int_digits: 5, frac_digits: 3, ..ColumnMeasure::default() };
    let fit = |e, t| fit_problem(e, t, ColumnKind::Text, &m);
    assert_eq!(fit(Engine::Mssql, "nvarchar(1000)"), Some(("its longest value has 1,001 characters, more than nvarchar(1000) holds".into(), true)));
    assert_eq!(fit(Engine::Mssql, "nvarchar(1001)"), None);
    assert_eq!(fit(Engine::Mssql, "nvarchar(max)"), None);
    assert_eq!(fit(Engine::Mysql, "tinytext"), Some(("its longest value has 1,200 bytes, more than tinytext holds".into(), true)));
    assert_eq!(fit(Engine::Postgres, "text"), None);
    assert_eq!(fit(Engine::Mssql, "varbinary(1000)"), Some(("its longest value has 1,200 bytes, more than varbinary(1000) holds".into(), true)));
    let dec = |e, t| fit_problem(e, t, ColumnKind::Decimal, &m);
    assert_eq!(dec(Engine::Mssql, "decimal(6,2)"), Some(("a value has 5 digits before the point, more than decimal(6,2) holds".into(), true)));
    assert_eq!(dec(Engine::Mssql, "decimal(7,2)"), Some(("values with more than 2 digits after the point are rounded".into(), false)));
    assert_eq!(dec(Engine::Postgres, "numeric(8,3)"), None);
    assert_eq!(dec(Engine::Postgres, "numeric"), None);
}

#[test]
fn keys_and_rows_fit_the_servers_limits() {
    let key = |t: &str| col("k", 0, ColumnKind::Text, t, true);
    assert!(key_fits(Engine::Mssql, &[key("nvarchar(450)")]));
    assert!(!key_fits(Engine::Mssql, &[key("nvarchar(451)")]));
    assert!(!key_fits(Engine::Mssql, &[key("nvarchar(max)")]));
    assert!(key_fits(Engine::Mysql, &[key("varchar(768)")]));
    assert!(!key_fits(Engine::Mysql, &[key("varchar(769)")]));
    assert!(!key_fits(Engine::Mysql, &[key("longtext")]));
    assert!(key_fits(Engine::Postgres, &[key("text")]));

    let mut cols: Vec<UploadColumn> = (0..5).map(|i| col(&format!("c{i}"), i, ColumnKind::Text, &format!("varchar({})", 4_000 + i), false)).collect();
    cols[4].key = true;
    let changed = fit_mysql_row(&mut cols);
    // 5 × ~16 KB is beyond 64 KB: the longest that is no key goes outside the row.
    assert_eq!(changed, vec!["c3".to_string()]);
    assert_eq!(cols[3].type_sql, "longtext");
    assert_eq!(cols[4].type_sql, "varchar(4004)");
}

#[test]
fn the_measure_query_reads_back_per_column() {
    let sql = measure_sql("_kvero_upload_tmp_1", &["a".into(), "b\"c".into()]);
    assert!(sql.starts_with("SELECT count(*), sum(typeof(\"a\") = 'integer')"));
    assert!(sql.contains("kvero_int_digits(\"b\"\"c\")"));
    assert!(sql.ends_with("FROM \"_kvero_upload_tmp_1\""));
    let values: Vec<i64> = (0..21).collect();
    let m = Measure::read(2, |i| Cell::Int(values[i]));
    assert_eq!(m.rows, 0);
    assert_eq!(m.columns[0].integers, 1);
    assert_eq!(m.columns[0].bytes, 10);
    assert_eq!(m.columns[1].integers, 11);
    assert_eq!(m.columns[1].max_bytes, 16);
    assert_eq!(m.bytes(), 10 + 20);
}

#[test]
fn mysql_has_row_values_from_8_0_19_and_mariadb_never() {
    assert!(Dialect::for_server(sql::Dialect::Mysql, Some("8.0.19")).row_values);
    assert!(Dialect::for_server(sql::Dialect::Mysql, Some("8.4.3")).row_values);
    assert!(!Dialect::for_server(sql::Dialect::Mysql, Some("8.0.18-log")).row_values);
    assert!(!Dialect::for_server(sql::Dialect::Mysql, Some("11.4.2-MariaDB")).row_values);
    assert!(!Dialect::for_server(sql::Dialect::Postgres, Some("16.2")).row_values);
    assert!(Dialect::for_server(sql::Dialect::Mysql, Some("5.7.44")).json_type);
    assert!(!Dialect::for_server(sql::Dialect::Mysql, Some("11.4.2-MariaDB")).json_type);
    assert!(!Dialect::of(sql::Dialect::Mysql).json_type);
}

fn values_table(d: Dialect, columns: &[Column], rows: &[Vec<Cell<'_>>]) -> Result<String, Refused> {
    let mut out = String::new();
    let mut t = ValuesTable::start(d, columns, &mut out);
    for r in rows {
        t.row(r.iter().copied(), &mut out)?;
    }
    t.end(&mut out);
    Ok(out)
}

#[test]
fn a_values_table_takes_the_targets_form() {
    let cols = vec![
        Column::new("id", "int4", ColumnKind::Integer),
        Column::new("price", "numeric", ColumnKind::Decimal),
        Column::new("day", "date", ColumnKind::Date),
    ];
    let rows = vec![vec![Cell::Int(17), Cell::Text("9.90"), Cell::Text("2026-12-05")], vec![Cell::Int(18), Cell::Null, Cell::Null]];
    let t = |d| values_table(d, &cols, &rows).unwrap();
    assert_eq!(t(Dialect::of(sql::Dialect::Mssql)), "(VALUES\n  (17, 9.9, '2026-12-05'),\n  (18, NULL, NULL)\n) AS u (id, price, day)");
    assert_eq!(t(Dialect::of(sql::Dialect::Postgres)), "(VALUES\n  (17::int4, 9.9::numeric, '2026-12-05'::date),\n  (18, NULL, NULL)\n) AS u (id, price, day)");
    assert_eq!(
        t(Dialect::for_server(sql::Dialect::Mysql, Some("8.0.36"))),
        "(VALUES\n  ROW(17, 9.9, '2026-12-05'),\n  ROW(18, NULL, NULL)\n) AS u (id, price, day)"
    );
    assert_eq!(t(Dialect::of(sql::Dialect::Mysql)), "(\n  SELECT 17 AS id, 9.9 AS price, '2026-12-05' AS day\n  UNION ALL SELECT 18, NULL, NULL\n) AS u");
    assert_eq!(
        t(Dialect::of(sql::Dialect::Sqlite)),
        "(SELECT column1 AS id, column2 AS price, column3 AS day FROM (VALUES\n  (17, 9.9, '2026-12-05'),\n  (18, NULL, NULL)\n)) AS u"
    );
    // PostgreSQL's first row casts NULL too, so the column is typed.
    let nulls = vec![vec![Cell::Null, Cell::Null, Cell::Null]];
    assert_eq!(
        values_table(Dialect::of(sql::Dialect::Postgres), &cols, &nulls).unwrap(),
        "(VALUES\n  (NULL::int4, NULL::numeric, NULL::date)\n) AS u (id, price, day)"
    );
    // An enum, an array and a padded char take their own types; a type a cast cannot name
    // as written takes its family's.
    let own = vec![
        Column::new("m", "mood", ColumnKind::Text),
        Column::new("a", "_int4", ColumnKind::Other),
        Column::new("c", "bpchar(4)", ColumnKind::Text),
        Column::new("q", "Quoted Type", ColumnKind::Text),
    ];
    let row = vec![vec![Cell::Text("happy"), Cell::Text("{1,2}"), Cell::Text("ab  "), Cell::Text("x")]];
    assert_eq!(
        values_table(Dialect::of(sql::Dialect::Postgres), &own, &row).unwrap(),
        "(VALUES\n  ('happy'::mood, '{1,2}'::_int4, 'ab  '::bpchar(4), 'x'::text)\n) AS u (m, a, c, q)"
    );
    // A column whose type the result does not name, NULL in the first row: no cast, so the
    // rows after it give its type (here a number, which `NULL::text` would not match).
    let unnamed = vec![Column::new("e", "Quoted Type", ColumnKind::Other)];
    let rows = vec![vec![Cell::Null], vec![Cell::Int(5)]];
    assert_eq!(values_table(Dialect::of(sql::Dialect::Postgres), &unnamed, &rows).unwrap(), "(VALUES\n  (NULL),\n  (5)\n) AS u (e)");
    // Where MySQL's backslash is not known, a column with one has all its strings in hex.
    let texts = vec![Column::new("t", "VARCHAR", ColumnKind::Text), Column::new("u", "VARCHAR", ColumnKind::Text)];
    let mut out = String::new();
    let mut t = ValuesTable::start(Dialect::of(sql::Dialect::Mysql), &texts, &mut out);
    assert!(t.needs_hex(Cell::Text("a\\b")) && !t.needs_hex(Cell::Text("ab")));
    t.write_in_hex(&[true, false]);
    t.row([Cell::Text("a\\b"), Cell::Text("x")].into_iter(), &mut out).unwrap();
    t.row([Cell::Text("c"), Cell::Null].into_iter(), &mut out).unwrap();
    t.end(&mut out);
    assert_eq!(out, "(\n  SELECT _utf8mb4 X'615C62' AS t, 'x' AS u\n  UNION ALL SELECT _utf8mb4 X'63', NULL\n) AS u");
    // A MySQL time is cast in every row, so the column compares with a TIME column as a time.
    let times = vec![Column::new("t", "TIME", ColumnKind::Time), Column::new("j", "JSON", ColumnKind::Json)];
    let rows = vec![vec![Cell::Text("-838:59:59"), Cell::Text("[1]")], vec![Cell::Null, Cell::Null]];
    assert_eq!(
        values_table(Dialect::for_server(sql::Dialect::Mysql, Some("8.4.3")), &times, &rows).unwrap(),
        "(VALUES\n  ROW(CAST('-838:59:59' AS TIME(6)), CAST('[1]' AS JSON)),\n  ROW(NULL, NULL)\n) AS u (t, j)"
    );
    // MariaDB's JSON is text.
    assert_eq!(
        values_table(Dialect::for_server(sql::Dialect::Mysql, Some("11.4.2-MariaDB")), &times, &rows).unwrap(),
        "(\n  SELECT CAST('-838:59:59' AS TIME(6)) AS t, '[1]' AS j\n  UNION ALL SELECT NULL, NULL\n) AS u"
    );
}

/// The type of PostgreSQL's cast is a name the server sent. The names its results give go in as
/// they are; anything that is more than a name would be SQL of the server's in what the user
/// runs, so the column takes its family's cast instead.
#[test]
fn a_values_table_casts_to_whole_type_names_only() {
    let cast = |type_name: &str| {
        let cols = vec![Column::new("c", type_name, ColumnKind::Text)];
        let t = values_table(Dialect::of(sql::Dialect::Postgres), &cols, &[vec![Cell::Text("x")]]).unwrap();
        t.strip_prefix("(VALUES\n  ('x'::").and_then(|t| t.strip_suffix(")\n) AS u (c)")).unwrap().to_string()
    };
    for name in [
        "int4),(pg_sleep(9)", "int4)", "int4(", "int4()", "int4(1", "int4(1))", "int4(1)(2)", "int4(1,2,3)", "int4(,1)", "int4(1,)", "int4(a)", "f(g(1))",
        "int4,1", "numeric(5,-1)", "int4 ", "int4;", "int4--", "int4(1\n,2)", "4int", "(4)", "", "Mood", "\"Mood\"", "app.mood", "größe", "oid 16400",
    ] {
        assert_eq!(cast(name), "text", "{name:?}");
    }
    for name in [
        "int4", "_int4", "bpchar(4)", "varchar(20)", "_varchar", "numeric", "numeric(10,2)", "numeric(10, 2)", "time(3)", "timestamp(3)", "timestamptz(0)",
        "bit(8)", "varbit(8)", "inet", "tstzrange", "int4multirange", "mood", "citext", "a_domain_2",
    ] {
        assert_eq!(cast(name), name);
    }
}

#[test]
fn a_values_table_writes_per_column_and_refuses_what_its_column_cannot_hold() {
    // An untyped column (a SQLite expression) by its first value: a number column stays numbers.
    let cols = vec![Column::new("x", "", ColumnKind::Other)];
    let rows = vec![vec![Cell::Int(1)], vec![Cell::Text("2")]];
    assert_eq!(values_table(Dialect::of(sql::Dialect::Mssql), &cols, &rows).unwrap(), "(VALUES\n  (1),\n  (2)\n) AS u (x)");
    let bad = vec![vec![Cell::Int(1)], vec![Cell::Text("abc")]];
    let e = values_table(Dialect::of(sql::Dialect::Mssql), &cols, &bad).unwrap_err();
    assert_eq!(e.column, "x");
    let dates = vec![Column::new("d", "date", ColumnKind::Date)];
    assert!(values_table(Dialect::of(sql::Dialect::Mssql), &dates, &[vec![Cell::Text("infinity")]]).is_err());
}

#[test]
fn the_statement_block_follows_the_dialect() {
    let keys = vec![("id".to_string(), "order_id".to_string())];
    let sets = vec![("price".to_string(), "price".to_string())];
    let block = |engine, distinct_from| statement_block(&Block { engine, distinct_from, temp: "fixes", target: "dbo.orders", keys: &keys, sets: &sets });
    let ms = block(Engine::Mssql, false);
    assert!(ms.contains("BEGIN TRANSACTION;"));
    assert!(ms.contains("UPDATE t SET price = u.price\nFROM dbo.orders AS t\nJOIN #fixes AS u ON t.order_id = u.id;"));
    assert!(ms.contains("(t.price <> u.price OR (t.price IS NULL AND u.price IS NOT NULL)"));
    assert!(block(Engine::Mssql, true).contains("t.price IS DISTINCT FROM u.price"));
    let my = block(Engine::Mysql, false);
    assert!(my.contains("NOT (t.price <=> u.price)"));
    assert!(my.contains("UPDATE dbo.orders AS t\nJOIN fixes AS u ON t.order_id = u.id\nSET t.price = u.price;"));
    let pg = block(Engine::Postgres, true);
    assert!(pg.starts_with("-- The rows uploaded into fixes"));
    assert!(pg.contains("UPDATE dbo.orders AS t SET price = u.price\nFROM fixes AS u\nWHERE t.order_id = u.id;"));
    assert!(pg.ends_with("COMMIT; or ROLLBACK;\n"));
    // Nothing to set: the SELECT alone.
    let none = statement_block(&Block { engine: Engine::Postgres, distinct_from: true, temp: "fixes", target: "orders", keys: &keys, sets: &[] });
    assert!(!none.contains("UPDATE orders"));
    // Two keys, one of whose quoted name holds ` AND `: a line per key, the name whole.
    let keys = vec![("a".to_string(), "x AND y".to_string()), ("b".to_string(), "b".to_string())];
    let two = statement_block(&Block { engine: Engine::Postgres, distinct_from: true, temp: "fixes", target: "orders", keys: &keys, sets: &sets });
    assert!(two.contains("WHERE t.\"x AND y\" = u.a\n  AND t.b = u.b;"), "{two}");
    assert!(has_distinct_from(Engine::Mssql, Some("16.0.4135.4")));
    assert!(!has_distinct_from(Engine::Mssql, Some("15.0.2000.5")));
    assert!(!has_distinct_from(Engine::Mysql, Some("8.4.0")));
}

#[test]
fn the_source_is_one_plain_read() {
    assert_eq!(source_statement("SELECT * FROM orders WHERE x = ';';  "), Ok("SELECT * FROM orders WHERE x = ';'"));
    assert_eq!(source_statement("-- why\nWITH a AS (SELECT 1) SELECT * FROM a"), Ok("-- why\nWITH a AS (SELECT 1) SELECT * FROM a"));
    assert!(source_statement("SELECT 1; SELECT 2").unwrap_err().contains("one"));
    assert!(source_statement("").unwrap_err().contains("one"));
    assert!(source_statement("DELETE FROM orders").unwrap_err().contains("read"));
    assert!(source_statement("SELECT 'open").is_err());
    assert_eq!(
        make_copy_sql("_kvero_upload_tmp_1", 2, "SELECT 1, 2"),
        ["CREATE TABLE \"_kvero_upload_tmp_1\" (\"c0\", \"c1\")".to_string(), "INSERT INTO \"_kvero_upload_tmp_1\" SELECT 1, 2".to_string()]
    );
    assert_eq!(read_copy_sql("t", 5, Some(1)), "SELECT * FROM \"t\" WHERE rowid >= 5 ORDER BY rowid LIMIT 1");
    assert_eq!(rollback_sql(Engine::Mssql), "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION");
    for e in [Engine::Postgres, Engine::Mysql, Engine::Sqlite] {
        assert_eq!(rollback_sql(e), "ROLLBACK", "{e:?}");
    }
}
