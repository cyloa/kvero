//! Uploads (PLAN-UPLOAD): a Local result into a temporary table of a server tab's session,
//! matched with the table it is for, the statement written after it, the table in the schema
//! tree and in completion until a DROP takes it; a pin into a server tab, a name refused in the
//! dialog, and an upload cancelled.

use kvero::upload::{Phase, Target, UploadForm, UploadPick};

use super::*;

const SHOP: &str = "CREATE TABLE products (id INTEGER PRIMARY KEY, price REAL, note TEXT);\n\
                    INSERT INTO products VALUES (1, 5.0, 'a'), (2, 7.0, 'b'), (3, 9.0, 'c');\n\
                    SELECT * FROM products";

/// The value of row `row`, column `col` of the last result of the tab that shows.
fn last_cell(r: &Rig, row: u64, col: usize) -> String {
    let t = r.tab();
    let set = &t.results().last().expect("a result").set;
    let mut s = String::new();
    kvero_core::value::write_plain(set.cell(row, col).expect("the cell"), &mut s);
    s
}

fn ready(r: &mut Rig) {
    r.pump_until("the rows measured", |r| r.top::<UploadForm>().is_some_and(|f| f.phase() == Phase::Ready));
}

/// From a Local tab, Ctrl+Shift+L picks the target among the server tabs; the dialog reads the
/// target table's columns before it uploads, the user matches the new price with the price and
/// ticks the key. The table is then in the tab's schema tree and completion, and the statement
/// at the end of the editor updates the table through it. A DROP of the table takes it from both.
#[test]
fn a_local_result_updates_a_table_through_a_temporary_one() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("shop", "Shop", "shop.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    r.run_to_end(SHOP);
    let shop = r.tab().id();
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    r.run_to_end("SELECT 1 AS id, 5.5 AS new_price UNION ALL SELECT 3, 9.9");
    let local = r.tab().id();

    r.chord("L", M::CONTROL | M::SHIFT);
    let p = r.modal::<UploadPick>();
    assert_eq!(p.options[0].target, Target::Tab(shop));
    assert_eq!(p.options[0].source.tab, Some(local));
    r.key(NamedKey::Enter, NONE);
    // The dialog opens over the target tab.
    assert_eq!(r.tab().id(), shop);
    ready(&mut r);
    let f = r.modal_mut::<UploadForm>();
    assert!(f.message().starts_with("2 rows (about "), "{}", f.message());
    f.set_name("fixes");
    f.set_table("products");
    // Enter reads the target's columns first; nothing is sent yet.
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the target's columns", |r| r.modal::<UploadForm>().table_message().is_some_and(|m| m.contains("matched")));
    let f = r.modal_mut::<UploadForm>();
    assert_eq!(f.table_message(), Some("1 of 2 columns matched with products's"));
    f.set_match(1, Some("price"));
    f.set_key(0, true);
    assert_eq!(f.column_rows()[1].1, "REAL");
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the upload", |r| r.no_modal());
    assert_eq!(r.notice(), Some("Uploaded 2 rows into fixes (temporary, this tab's session). The statement is at the end of the editor: run it in parts"));
    let t = r.tab();
    assert_eq!(t.temporary().len(), 1);
    assert!(t.temporary()[0].key);

    // In the tree over the tables, and in completion after its alias.
    r.pump_until("the tree", |r| shown(r, "shop").first().is_some_and(|l| l == "Temporary"));
    assert_eq!(shown(&r, "shop")[..2], ["Temporary", "  fixes"]);
    let block = r.tab().editor().text();
    assert!(block.contains("UPDATE products"), "{block}");
    r.active_editor_mut().set_text("");
    r.type_text("SELECT * FROM fixes f WHERE f.");
    r.pump_until("the columns in the popup", |r| r.tab().editor().completion_open());
    assert_eq!(completion_labels(&r), ["id", "new_price"]);
    r.key(NamedKey::Escape, NONE);

    // The statement written, with a COMMIT after it: the prices are the new ones.
    let start = block.find("BEGIN").expect("the block's transaction");
    r.run_to_end(&format!("{}\nCOMMIT;\nSELECT id, price FROM products ORDER BY id", &block[start..]));
    assert!(r.tab().summary().unwrap().error.is_none(), "{:?}", r.tab().summary());
    assert_eq!([last_cell(&r, 0, 1), last_cell(&r, 1, 1), last_cell(&r, 2, 1)], ["5.5", "7", "9.9"]);

    // The user's DROP takes it from the list and the tree.
    r.run_to_end("DROP TABLE fixes");
    r.pump_until("the table gone", |r| r.tab().temporary().is_empty());
    r.pump_until("the tree without it", |r| shown(r, "shop").first().is_some_and(|l| l != "Temporary"));
}

/// In a server tab Ctrl+Shift+L picks a pin. A name that would hide a table is refused in the
/// dialog, which stays with the reason; another goes. Esc on a later upload cancels it, and
/// nothing more is made.
#[test]
fn a_pin_into_a_server_tab() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("shop", "Shop", "shop.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "shop.sqlite");
    r.run_to_end(SHOP);
    r.chord("P", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the pin", |r| r.pins().iter().any(|p| p.name == "products"));

    r.chord("L", M::CONTROL | M::SHIFT);
    let p = r.modal::<UploadPick>();
    assert_eq!(p.options[0].source.sql, "SELECT * FROM products");
    assert_eq!(p.options[0].source.tab, None);
    r.key(NamedKey::Enter, NONE);
    ready(&mut r);
    let f = r.modal_mut::<UploadForm>();
    assert!(f.message().starts_with("3 rows (about "), "{}", f.message());
    // Without a target table the statement cannot be written: the dialog says so.
    f.set_name("products");
    r.key(NamedKey::Enter, NONE);
    let f = r.modal_mut::<UploadForm>();
    assert!(f.notes()[0].starts_with("The statement needs the table the rows are for"), "{:?}", f.notes());
    f.set_statement(false);
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the refusal", |r| r.top::<UploadForm>().is_some_and(|f| f.phase() == Phase::Ready && !f.notes().is_empty()));
    let f = r.modal_mut::<UploadForm>();
    assert_eq!(f.notes()[0], "products names a table or view already, which a temporary table would hide; choose another name");
    f.set_name("p2");
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the upload", |r| r.no_modal());
    assert_eq!(r.notice(), Some("Uploaded 3 rows into p2 (temporary, this tab's session)"));

    // Cancelled while the dialog shows: nothing is made, the tab is free.
    r.chord("L", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    ready(&mut r);
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab().temporary().len(), 1);
    r.run_to_end("SELECT count(*) FROM p2");
    assert_eq!(last_cell(&r, 0, 0), "3");

    // Esc right after Upload: whether the cancel or the end came first, nothing of it stays.
    r.chord("L", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    ready(&mut r);
    let f = r.modal_mut::<UploadForm>();
    f.set_name("p3");
    f.set_statement(false);
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.modal::<UploadForm>().phase(), Phase::Uploading(_)));
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    let mut left = String::new();
    for _ in 0..50 {
        r.settle(std::time::Duration::from_millis(50));
        r.run_to_end("SELECT count(*) FROM sqlite_temp_master WHERE name = 'p3'");
        left = last_cell(&r, 0, 0);
        if left == "0" {
            break;
        }
    }
    assert_eq!(left, "0", "the cancelled upload's table is dropped");
    assert_eq!(r.tab().temporary().len(), 1);
}
