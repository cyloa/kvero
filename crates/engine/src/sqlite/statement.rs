//! One statement prepared through SQLite's C interface, which the session both describes and
//! steps. rusqlite's `Statement` panics on column names that are not UTF-8 and does not hand out
//! its handle, so describing its columns took a second prepare of the same text (M11). This one
//! is prepared once: its column names, declared types and origins are read lossily from it, and
//! its rows come from it too.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::NonNull;

use kvero_core::collate::{Collate, Order};
use kvero_core::driver::{Column, ColumnKind, Engine, TextRules};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ffi};

/// A statement prepared on a connection, finalized when dropped.
pub(super) struct Prepared<'c> {
    conn: &'c Connection,
    stmt: NonNull<ffi::sqlite3_stmt>,
}

impl<'c> Prepared<'c> {
    /// Prepares `sql`, which must hold one statement, on `conn`: `None` when it holds none (only
    /// comments or spaces). The errors are rusqlite's, as `Connection::prepare` makes them: one
    /// at a place in the text carries its offset, and a text with a second statement after the
    /// first is `MultipleStatement`.
    pub(super) fn new(conn: &'c Connection, sql: &str) -> rusqlite::Result<Option<Prepared<'c>>> {
        let (prepared, tail) = prepare_one(conn, sql)?;
        if tail < sql.len() && prepare_one(conn, &sql[tail..])?.0.is_some() {
            return Err(rusqlite::Error::MultipleStatement);
        }
        Ok(prepared)
    }

    fn ptr(&self) -> *mut ffi::sqlite3_stmt {
        self.stmt.as_ptr()
    }

    pub(super) fn column_count(&self) -> usize {
        // SAFETY: the statement is prepared and not finalized.
        usize::try_from(unsafe { ffi::sqlite3_column_count(self.ptr()) }).unwrap_or(0)
    }

    /// Whether SQLite prepared the statement again since it was made: at its first step, when
    /// the schema changed in between (another connection replaced a table it reads).
    pub(super) fn prepared_again(&self) -> bool {
        // SAFETY: the statement is prepared and not finalized.
        unsafe { ffi::sqlite3_stmt_status(self.ptr(), ffi::SQLITE_STMTSTATUS_REPREPARE, 0) > 0 }
    }

    /// Whether running the statement leaves the database as it was.
    pub(super) fn readonly(&self) -> bool {
        // SAFETY: the statement is prepared and not finalized.
        unsafe { ffi::sqlite3_stmt_readonly(self.ptr()) != 0 }
    }

    /// The result columns: their names and declared types as SQLite has them, with what is not
    /// UTF-8 shown as U+FFFD, and how their text compares ([`compared_by`]). A column SQLite
    /// cannot name stays without a name.
    pub(super) fn columns(&self) -> Vec<Column> {
        (0..self.column_count())
            .map(|i| {
                let i = i as c_int;
                // SAFETY: the statement is prepared and not finalized, and `i` is below its count.
                let (name, decl, (rules, order)) = unsafe {
                    (text(ffi::sqlite3_column_name(self.ptr(), i)), text(ffi::sqlite3_column_decltype(self.ptr(), i)), compared_by(self.conn, self.ptr(), i))
                };
                let kind = ColumnKind::from_type_name(Engine::Sqlite, &decl);
                Column::new(name, decl, kind).with_text(rules).with_order(order)
            })
            .collect()
    }

    /// Steps to the next row: true while there is one. At the end, and after an error, the
    /// statement is reset, which lets go of what it holds of the database, as rusqlite does.
    pub(super) fn step(&mut self) -> rusqlite::Result<bool> {
        // SAFETY: the statement is prepared and not finalized, on its connection's thread.
        let rc = unsafe { ffi::sqlite3_step(self.ptr()) };
        match rc {
            ffi::SQLITE_ROW => Ok(true),
            done => {
                // SAFETY: as above.
                unsafe { ffi::sqlite3_reset(self.ptr()) };
                if done == ffi::SQLITE_DONE { Ok(false) } else { Err(failure(self.conn, rc)) }
            }
        }
    }

    /// The value of column `i` of the row the statement is on; `i` is below the column count.
    pub(super) fn value(&self, i: usize) -> ValueRef<'_> {
        let i = i as c_int;
        // SAFETY: the statement is on a row and `i` is below its column count. The type is read
        // before the value, and the pointer before its length, as SQLite's documentation asks;
        // what they point to lives until the next step, which takes `&mut self`.
        unsafe {
            let bytes = |p: *const u8| {
                let n = usize::try_from(ffi::sqlite3_column_bytes(self.ptr(), i)).unwrap_or(0);
                if p.is_null() || n == 0 { &[][..] } else { std::slice::from_raw_parts(p, n) }
            };
            match ffi::sqlite3_column_type(self.ptr(), i) {
                ffi::SQLITE_INTEGER => ValueRef::Integer(ffi::sqlite3_column_int64(self.ptr(), i)),
                ffi::SQLITE_FLOAT => ValueRef::Real(ffi::sqlite3_column_double(self.ptr(), i)),
                ffi::SQLITE_TEXT => ValueRef::Text(bytes(ffi::sqlite3_column_text(self.ptr(), i))),
                ffi::SQLITE_BLOB => ValueRef::Blob(bytes(ffi::sqlite3_column_blob(self.ptr(), i).cast())),
                _ => ValueRef::Null,
            }
        }
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        // SAFETY: this is the statement's only finalize.
        unsafe { ffi::sqlite3_finalize(self.ptr()) };
    }
}

/// Prepares the first statement of `sql`: it (or `None` when there is none) and where the text
/// after it starts.
fn prepare_one<'c>(conn: &'c Connection, sql: &str) -> rusqlite::Result<(Option<Prepared<'c>>, usize)> {
    let Ok(len) = c_int::try_from(sql.len()) else {
        return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_TOOBIG), None));
    };
    let mut stmt = std::ptr::null_mut();
    let mut tail: *const c_char = std::ptr::null();
    // SAFETY: the handle is `conn`'s, open on this thread; SQLite reads `len` bytes of `sql`,
    // and hands back a statement or NULL, and a pointer into `sql` where it stopped.
    let rc = unsafe { ffi::sqlite3_prepare_v2(conn.handle(), sql.as_ptr().cast(), len, &mut stmt, &mut tail) };
    if rc != ffi::SQLITE_OK {
        return Err(prepare_failure(conn, rc, sql));
    }
    let rest = if tail.is_null() { sql.len() } else { (tail as usize).saturating_sub(sql.as_ptr() as usize).min(sql.len()) };
    Ok((NonNull::new(stmt).map(|stmt| Prepared { conn, stmt }), rest))
}

/// The error SQLite reports on `conn` for `rc`, as rusqlite words it.
fn failure(conn: &Connection, rc: c_int) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(rc), message(conn, rc))
}

/// A failed prepare of `sql`: a syntax error carries where in the text it is.
fn prepare_failure(conn: &Connection, rc: c_int, sql: &str) -> rusqlite::Error {
    let error = ffi::Error::new(rc);
    if error.code == ffi::ErrorCode::Unknown {
        // SAFETY: the handle is `conn`'s, on this thread.
        let offset = unsafe { ffi::sqlite3_error_offset(conn.handle()) };
        if offset >= 0 {
            let msg = message(conn, rc).unwrap_or_else(|| "error".to_owned());
            return rusqlite::Error::SqlInputError { error, msg, sql: sql.to_owned(), offset };
        }
    }
    rusqlite::Error::SqliteFailure(error, message(conn, rc))
}

/// The connection's message for `rc`, or SQLite's general one when the connection's last error
/// is another.
fn message(conn: &Connection, rc: c_int) -> Option<String> {
    // SAFETY: the handle is `conn`'s, on this thread; both calls hand back NULL or a string that
    // lives until the next call on the connection, read at once.
    unsafe {
        let db = conn.handle();
        let p = if ffi::sqlite3_errcode(db) == rc { ffi::sqlite3_errmsg(db) } else { ffi::sqlite3_errstr(rc) };
        (!p.is_null()).then(|| text(p))
    }
}

/// A string SQLite hands back, read lossily; NULL is empty.
///
/// # Safety
///
/// `p` is NULL or a NUL-terminated string that lives until this copy is made.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

/// How SQLite compares the text of result column `i` of `stmt`, a statement prepared on `conn`:
/// by the collation of the table column it comes from, which SQLite does not report with a
/// result. `NOCASE` ignores the case of ASCII letters alone, and `RTRIM` trailing spaces. A
/// column that is no table column (an expression), and one with any other collation, compares
/// byte for byte as far as Local knows: an application's own collation is not there to ask.
/// A pinned enum, address or array has the collation of its order ([`Order::name`]), which
/// the column then has too, so the grid sorts it as Local does.
///
/// # Safety
///
/// `stmt` is a statement prepared on `conn` and not finalized, and `i` is below its column count.
unsafe fn compared_by(conn: &Connection, stmt: *mut ffi::sqlite3_stmt, i: c_int) -> (TextRules, Option<Order>) {
    // SAFETY: as the caller promises; SQLite hands NULL or strings that live as long as `stmt`.
    let (db, table, column) =
        unsafe { (ffi::sqlite3_column_database_name(stmt, i), ffi::sqlite3_column_table_name(stmt, i), ffi::sqlite3_column_origin_name(stmt, i)) };
    if db.is_null() || table.is_null() || column.is_null() {
        return (TextRules::EXACT, None);
    }
    let mut collation = std::ptr::null();
    // SAFETY: the handle is `conn`'s, on this thread; the names are NUL-terminated strings of
    // SQLite's, and the outputs not asked for are NULL, which SQLite allows.
    let rc = unsafe {
        let null = std::ptr::null_mut();
        ffi::sqlite3_table_column_metadata(conn.handle(), db, table, column, null, &mut collation, null.cast(), null.cast(), null.cast())
    };
    if rc != ffi::SQLITE_OK || collation.is_null() {
        return (TextRules::EXACT, None);
    }
    // SAFETY: a NUL-terminated string SQLite keeps until the schema changes, read at once.
    let name = unsafe { text(collation) };
    let order = Order::from_name(&name).filter(|o| o.type_word().is_some());
    (collation_rules(&name), order)
}

/// What the collation `name` ignores (see [`compared_by`]): SQLite's built-in ones, and Local's
/// own text collations, which a pinned column declares.
fn collation_rules(name: &str) -> TextRules {
    if let Some(Order::Collate(Collate::Text(rules))) = Order::from_name(name) {
        rules
    } else if name.eq_ignore_ascii_case("NOCASE") {
        TextRules { case: true, ascii: true, ..TextRules::EXACT }
    } else if name.eq_ignore_ascii_case("RTRIM") {
        TextRules { trailing_spaces: true, ..TextRules::EXACT }
    } else {
        TextRules::EXACT
    }
}
