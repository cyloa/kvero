use kvero_core::driver::{Column, ColumnKind};
use kvero_core::upload::{ColumnMeasure, Measure};

use super::*;

fn conn(engine: Engine) -> Connection {
    Connection { id: "shop".into(), name: "Shop".into(), host: Some("db.example".into()), database: Some("shop".into()), ..Connection::new(engine) }
}

fn source() -> UploadSource {
    UploadSource { tab: Some(1), sql: "SELECT id, price * 1.1 AS new_price, note FROM orders".into() }
}

/// Three Local columns: an integer key, a computed number, a text of up to 30 characters with
/// NULL in two rows.
fn prepared() -> UploadPrepared {
    let columns =
        vec![Column::new("id", "INTEGER", ColumnKind::Integer), Column::new("new_price", "", ColumnKind::Other), Column::new("note", "TEXT", ColumnKind::Text)];
    let measure = Measure {
        rows: 1_234,
        columns: vec![
            ColumnMeasure { integers: 1_234, max_bytes: 4, max_chars: 4, int_digits: 4, bytes: 4_000, ..ColumnMeasure::default() },
            ColumnMeasure { reals: 1_234, max_bytes: 6, max_chars: 6, int_digits: 3, frac_digits: 2, bytes: 6_000, ..ColumnMeasure::default() },
            ColumnMeasure { texts: 1_232, nulls: 2, max_bytes: 30, max_chars: 30, bytes: 20_000, ..ColumnMeasure::default() },
        ],
    };
    UploadPrepared { columns, measure }
}

fn target() -> Vec<TargetColumn> {
    let c = |name: &str, type_sql: &str| TargetColumn { name: name.into(), type_sql: type_sql.into(), collation: None };
    vec![c("id", "int"), c("price", "decimal(10,2)"), c("note", "varchar(20)")]
}

fn ready(engine: Engine) -> UploadForm {
    let mut f = UploadForm::new(7, 2, conn(engine), source(), "the result of orders", None);
    assert_eq!(f.phase(), Phase::Preparing);
    assert!(f.message().contains("Copying and measuring the result of orders"), "{}", f.message());
    f.prepared(&prepared());
    f
}

/// Without a target table each column takes the type chosen from what Local holds; the dialog
/// says how many rows go where.
#[test]
fn columns_start_with_the_types_chosen_from_local() {
    let f = ready(Engine::Mssql);
    assert_eq!(f.phase(), Phase::Ready);
    let rows = f.column_rows();
    assert_eq!(
        rows,
        [
            ("id".to_string(), "bigint".to_string(), None, false),
            ("new_price".to_string(), "float".to_string(), None, false),
            ("note".to_string(), "nvarchar(30)".to_string(), None, false),
        ]
    );
    assert!(f.message().starts_with("1,234 rows (about "), "{}", f.message());
    assert!(f.message().contains("go to Shop (mssql · db.example"), "{}", f.message());
}

/// The target table's columns are read once it is named, matched by name, and declared as they
/// are there; a match chosen by hand takes its column's type. A value too long for its column
/// is said under its type, and the upload refused with the field.
#[test]
fn target_columns_are_matched_and_give_their_types() {
    let mut f = ready(Engine::Mssql);
    assert_eq!(f.table_to_read(), None);
    f.set_table("dbo.products");
    assert_eq!(f.table_to_read().as_deref(), Some("dbo.products"));
    assert_eq!(f.table_message(), Some("Reading the columns of dbo.products…"));
    // Asked once: pressing again while it reads asks nothing more.
    assert_eq!(f.table_to_read(), None);
    f.target_read("dbo.products", target());
    let rows = f.column_rows();
    assert_eq!(rows[0], ("id".to_string(), "int".to_string(), Some("id".to_string()), false));
    assert_eq!(rows[1].2, None, "new_price is no target column's name");
    assert_eq!(rows[2], ("note".to_string(), "varchar(20)".to_string(), Some("note".to_string()), false));
    assert_eq!(f.table_message(), Some("2 of 3 columns matched with dbo.products's"));
    assert_eq!(f.column_messages(2).0, Some("its longest value has 30 characters, more than varchar(20) holds"));
    f.set_match(1, Some("price"));
    assert_eq!(f.column_rows()[1], ("new_price".to_string(), "decimal(10,2)".to_string(), Some("price".to_string()), false));
    // Too long a note: nothing goes.
    f.set_statement(false);
    assert!(f.decide().is_none());
    f.set_type(2, "nvarchar(40)");
    assert_eq!(f.column_messages(2).0, None);
    let d = f.decide().expect("decided");
    assert_eq!(d.spec.name, "u_orders");
    assert_eq!(d.spec.columns[1].type_sql, "decimal(10,2)");
    assert!(!d.large);
    assert_eq!(d.statement, None);
    // The match taken away gives the chosen type back.
    f.set_match(1, None);
    assert_eq!(f.column_rows()[1].1, "float");
}

/// The statement needs a key matched with its target column and a column to set; a key column
/// with NULL is refused; the name must be one statements write without quotes.
#[test]
fn keys_names_and_the_statement() {
    let mut f = ready(Engine::Postgres);
    f.set_table("products");
    f.table_to_read();
    f.target_read("products", target());
    f.set_type(2, "text");
    // "Write a statement" is ticked at first: it needs a key.
    assert!(f.decide().is_none());
    assert!(f.notes()[0].starts_with("The statement joins by the key: tick its columns"), "{:?}", f.notes());
    f.set_key(2, true);
    assert_eq!(f.column_messages(2).1, Some("NULL in 2 rows: a key column cannot be"));
    assert!(f.decide().is_none());
    f.set_key(2, false);
    f.set_key(0, true);
    f.set_name("Fixes");
    assert!(f.decide().is_none());
    assert_eq!(f.name_message(), Some("lower case: PostgreSQL folds an unquoted name to it"));
    f.set_name("fixes");
    f.set_match(1, Some("price"));
    let d = f.decide().expect("decided");
    let plan = d.statement.expect("a statement");
    assert_eq!(plan.target, "products");
    assert_eq!(plan.keys, [("id".to_string(), "id".to_string())]);
    assert_eq!(plan.sets, [("new_price".to_string(), "price".to_string()), ("note".to_string(), "note".to_string())]);
    assert!(d.spec.columns[0].key);
}

/// "Upload again" fills the dialog in as the upload was: name, types, keys, and the matches once
/// the target's columns are read again.
#[test]
fn an_upload_again_starts_as_it_was() {
    let mut f = ready(Engine::Postgres);
    f.set_name("fixes");
    f.set_table("products");
    f.table_to_read();
    f.target_read("products", target());
    f.set_match(1, Some("price"));
    f.set_type(2, "text");
    f.set_key(0, true);
    let d = f.decide().expect("decided");
    let again = f.again(&d.spec);
    assert_eq!(again.matches, [Some("id".to_string()), Some("price".to_string()), Some("note".to_string())]);
    let label = again.source_label.clone();
    let mut g = UploadForm::new(8, 2, conn(Engine::Postgres), again.source.clone(), &label, Some(again));
    g.prepared(&prepared());
    assert_eq!(g.table_to_read().as_deref(), Some("products"));
    g.target_read("products", target());
    let rows = g.column_rows();
    assert_eq!(rows[1], ("new_price".to_string(), "decimal(10,2)".to_string(), Some("price".to_string()), false));
    assert!(rows[0].3);
    assert_eq!(g.decide().expect("decided").spec.name, "fixes");
}

/// The rows of an upload as the status bar tells them, and the names suggested.
#[test]
fn notes_and_names() {
    assert_eq!(uploaded_note("#fixes", 1_234, true, true), "Uploaded 1,234 rows into #fixes (temporary, this tab's session)");
    assert!(uploaded_note("u", 1, true, false).ends_with("duplicate keys were not looked for"));
    assert_eq!(suggest("SELECT * FROM \"Order Lines\" WHERE x"), "u_order_lines");
    assert_eq!(suggest("SELECT 1"), "upload");
    assert_eq!(pin_sql("my pin"), "SELECT * FROM \"my pin\"");
}

/// A pin going back to a server of its source's engine starts with its source's types; a type
/// Kvero does not know (an alias type, an enum) keeps the one chosen from what Local holds.
#[test]
fn a_pins_own_types_come_first() {
    let mut f = UploadForm::new(7, 2, conn(Engine::Mssql), source(), "the pin orders", None);
    f.source_types = vec![("note".into(), "varchar(40)".into()), ("new_price".into(), "dbo.price_type".into())];
    f.prepared(&prepared());
    let rows = f.column_rows();
    assert_eq!(rows[2].1, "varchar(40)");
    assert_eq!(rows[1].1, "float");
    assert_eq!(rows[0].1, "bigint");
}

/// A matched column's collation goes with its text type, or another text type typed instead, but
/// not with a type of another kind, which the server would refuse with it.
#[test]
fn a_collation_goes_with_text_types_only() {
    let mut f = ready(Engine::Mssql);
    let mut cols = target();
    cols[2].collation = Some("Latin1_General_CI_AS".into());
    f.set_table("products");
    f.table_to_read();
    f.target_read("products", cols);
    f.set_statement(false);
    f.set_type(2, "nvarchar(40)");
    assert_eq!(f.decide().expect("decided").spec.columns[2].collation.as_deref(), Some("Latin1_General_CI_AS"));
    f.set_type(2, "sql_variant");
    assert_eq!(f.decide().expect("decided").spec.columns[2].collation, None);
}
