//! Export and copy, in one set of row formats ([`RowFormat`]) written by one row writer:
//! [`ExportSink`] streams a result into any `io::Write` (an export's file, `--exec`'s output),
//! and [`copy_selection`] formats a selection of loaded rows for the clipboard. [`ExportFile`] is
//! the file an export writes, which takes its target's place only once the export is complete.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use kvero_platform::paths::Replacement;

use crate::driver::{Column, ColumnKind, Flow, Message, Sink};
use crate::result::{Chunk, ResultSet};
use crate::sql;
use crate::upload::Dialect;
use crate::upload::values::ValuesTable;
pub use crate::upload::values::{VALUES_MAX_BYTES, VALUES_MAX_ROWS};
use crate::upload::write::{Val, literal};
use crate::value::{Cell, Decimal, Number, number, write_f64, write_plain};

/// CSV as RFC 4180 describes it, with the options Excel needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvOptions {
    /// `,` by default; `;` for spreadsheets in locales with a decimal comma.
    pub delimiter: char,
    /// A UTF-8 byte order mark at the start, so Excel reads the file as UTF-8.
    pub bom: bool,
    /// CRLF line ends as the RFC says; LF when off.
    pub crlf: bool,
    /// A first line with the column names.
    pub header: bool,
    /// "Excel-safe": whether a value that a spreadsheet would run as a formula gets a `'`
    /// before it ([`ExcelSafe`]).
    pub excel_safe: ExcelSafe,
    /// How NULL is written, unquoted: empty by default, or the text an import reads as NULL,
    /// such as `NULL` or `\N`. A value whose text is this text is quoted, as empty text is, so
    /// a NULL stays apart from text wherever a reader knows the NULL text (PostgreSQL's
    /// `COPY … CSV` never reads a quoted field as NULL).
    pub null: String,
}

impl Default for CsvOptions {
    fn default() -> CsvOptions {
        CsvOptions { delimiter: ',', bom: false, crlf: true, header: true, excel_safe: ExcelSafe::WithBom, null: String::new() }
    }
}

/// Whether CSV puts a `'` before a value whose text a spreadsheet would run as a formula (it
/// starts with `=`, `+`, `-`, `@`, a tab or a carriage return, and is not simply a number; a
/// float's `-Infinity` too), so a value like `=HYPERLINK(…)` from the database stays text. This
/// changes the data written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExcelSafe {
    /// When the file has a byte order mark ([`CsvOptions::bom`]): such a file is made for Excel.
    #[default]
    WithBom,
    Always,
    Never,
}

impl CsvOptions {
    /// CSV as text for the clipboard: the column names first and LF line ends, as text on the
    /// desktop has them; no byte order mark, which is for files.
    pub fn clipboard() -> CsvOptions {
        CsvOptions { crlf: false, ..CsvOptions::default() }
    }

    /// Whether text that looks like a formula gets its `'`.
    pub fn guards_formulas(&self) -> bool {
        match self.excel_safe {
            ExcelSafe::WithBom => self.bom,
            ExcelSafe::Always => true,
            ExcelSafe::Never => false,
        }
    }

    fn eol(&self) -> &'static str {
        if self.crlf { "\r\n" } else { "\n" }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TsvOptions {
    pub header: bool,
    /// How NULL is written, so it differs from empty text: `NULL` by default (`--exec` output),
    /// or `\N` as MySQL's `LOAD DATA` and PostgreSQL's `COPY` read it. A backslash in text is
    /// doubled, so no text reads as `\N`; text that is `NULL` does read as `NULL`, which TSV has
    /// no way to quote.
    pub null: String,
    /// The rows go to a terminal, which would obey a control character in a value or a column's
    /// name (move the cursor, change what was printed before): the ones without an escape of
    /// their own are escaped too, as `\u{1b}`. Off by default: whoever reads the file, the pipe
    /// or the clipboard gets every value as it is.
    pub terminal: bool,
}

impl Default for TsvOptions {
    fn default() -> TsvOptions {
        TsvOptions { header: true, null: "NULL".to_string(), terminal: false }
    }
}

/// How rows are written out: into a file (an export, `--exec`) or as text for the clipboard.
/// [`ExportSink`] and [`copy_selection`] both write through one row writer, so a format comes out
/// the same in a file and on the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowFormat {
    /// CSV as RFC 4180 describes it, with the options Excel needs. NULL is an empty field (or
    /// the text [`CsvOptions::null`] names) and empty text a quoted one (`""`), so the two stay
    /// apart. Every value is its text as sent.
    Csv(CsvOptions),
    /// One JSON object per row and line, keyed by column name (a second `id` is `id_2`): numbers
    /// as numbers, also exact decimals sent as text (as sent where that is JSON's spelling, else
    /// in their plain one: `12.50`, but `5` for `+5`), NaN and infinities as null, bytes as a
    /// `0x…` string.
    JsonLines,
    /// TSV with backslash escapes (`\t`, `\n`, `\r`, `\\`), one line per row: the format of
    /// `kvero --exec`.
    Tsv(TsvOptions),
    /// TSV for pasting into a spreadsheet: NULL is an empty cell, and a value with a tab, line
    /// break or quote is quoted the way spreadsheets write and read it. `header` puts the column
    /// names first.
    SpreadsheetTsv { header: bool },
    /// A JSON array with one object per row, one row per line, its values as in
    /// [`RowFormat::JsonLines`].
    JsonArray,
    /// The values as a SQL list, `('a','b',…)`, for carrying keys from one server to another,
    /// written for the dialect it is pasted into, as the upload writes its literals
    /// ([`crate::upload::write`]): numbers unquoted (a decimal sent as text as sent where that is
    /// a SQL literal, else in its plain spelling), NaN and infinities quoted as each dialect's
    /// float takes them; text quoted with `'` doubled (`N'…'` for non-ASCII text in MSSQL,
    /// PostgreSQL's text with a `\` as an escape string, which reads alike whatever
    /// `standard_conforming_strings` is); booleans as `true` and `false` for PostgreSQL, else 1
    /// and 0; bytes as the escape string `E'\\x…'::bytea` for PostgreSQL, `X'…'` for MySQL and
    /// SQLite, else `0x…`. NULLs are skipped (`IN (NULL)` never matches) and repeated values
    /// appear once.
    ///
    /// A MySQL string with a backslash is written in hex with its character set
    /// (`_utf8mb4 X'…'`), which a session reads alike with or without `NO_BACKSLASH_ESCAPES`; a
    /// SQL Server string is cut where a backslash stands before a line break, which its parser
    /// takes for a line continuation.
    SqlList(sql::Dialect),
    /// The values as a KQL list, `('a','b',…)`, for its `in` (Azure Monitor Logs): numbers
    /// unquoted, NaN and the infinities as `real(nan)`, `real(+inf)` and `real(-inf)`, text as a
    /// KQL string with `\` escapes, datetimes, guids and timespans in their typed literals,
    /// booleans as `true` and `false`, and bytes, which KQL has no literal for, as their `0x…`
    /// text in a string. NULLs are skipped and repeated values appear once, as in a SQL list.
    KqlList,
    /// The rows as a derived table for the `FROM` or `JOIN` of a statement on the dialect's
    /// server (PLAN-UPLOAD section 8, [`crate::upload::values`]), each value written for its
    /// column. A value its column cannot hold stops it ([`try_copy_selection`] says why), and so
    /// do more than [`VALUES_MAX_ROWS`] rows or [`VALUES_MAX_BYTES`].
    ValuesTable(Dialect),
}

/// Whether a spreadsheet would read `text` as a formula: it starts with a formula character and
/// is not simply a number such as `-3` or `+1.5e3`. Simply a number is one with nothing around
/// it: after a tab or a space, or before one, the formula character is not a number's sign.
fn looks_like_formula(text: &str) -> bool {
    let starts = text.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let number = Decimal::parse(text).is_some_and(|d| d.text() == text);
    starts && !number
}

/// Appends a cell's text or a column name as a CSV field, with the Excel-safe `'` when `guard`
/// is set and the text needs it; quoted also when `quote` is set.
fn push_csv_text(out: &mut String, text: &str, delimiter: char, guard: bool, quote: bool) {
    if guard && looks_like_formula(text) {
        let mut guarded = String::with_capacity(text.len() + 1);
        guarded.push('\'');
        guarded.push_str(text);
        push_csv_field(out, &guarded, delimiter, quote);
    } else {
        push_csv_field(out, text, delimiter, quote);
    }
}

/// Appends a cell as a CSV field: NULL as `null`, unquoted, and a value whose text is `null` or
/// empty quoted (`""` for empty text), so a NULL stays apart from text. A cell may get its
/// Excel-safe `'` as the same text would: besides text, only a float's `-Infinity` reads as a
/// formula.
fn push_csv_cell(out: &mut String, cell: Cell<'_>, delimiter: char, guard: bool, null: &str, scratch: &mut String) {
    let text = match cell {
        Cell::Null => return out.push_str(null),
        Cell::Text(t) => t,
        other => {
            scratch.clear();
            write_plain(other, scratch);
            scratch.as_str()
        }
    };
    push_csv_text(out, text, delimiter, guard, text.is_empty() || text == null);
}

/// Appends `field` to `out`, quoted when `quote` is set or it holds the delimiter, a quote or a
/// line break.
fn push_csv_field(out: &mut String, field: &str, delimiter: char, quote: bool) {
    if quote || field.contains([delimiter, '"', '\n', '\r']) {
        out.push('"');
        for c in field.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

/// Appends a JSON string literal.
fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A decimal sent as text as JSON and a SQL list write it: as sent when `as_sent` (the text is
/// already a number in the format's grammar), else in its plain spelling
/// ([`Decimal::canonical`]: `+5` is `5`, `.5` is `0.5`, ` 5` is `5`). The text is kept where it
/// can be because the plain spelling drops a fraction's trailing zeros (`12.50`). An exponent
/// stays as written either way, which both grammars read.
fn spelled<'a>(d: &Decimal<'a>, as_sent: bool) -> Cow<'a, str> {
    if as_sent { Cow::Borrowed(d.text()) } else { d.canonical() }
}

/// Appends a cell of a `kind` column as a JSON value. What [`number`] reads as a number is a
/// JSON number: a decimal sent as text as sent where that is JSON's spelling of it
/// ([`Decimal::is_json`]), else in its plain spelling ([`spelled`]); NaN and the infinities, also
/// when sent as text, are null as JSON has neither. Booleans are JSON's, bytes a `0x…` string,
/// other text a string.
fn push_json_value(out: &mut String, kind: ColumnKind, cell: Cell<'_>, scratch: &mut String) {
    match (number(kind, cell), cell) {
        (Some(Number::Int(i)), _) => write_plain(Cell::Int(i), out),
        (Some(Number::Float(f)), _) if !f.is_finite() => out.push_str("null"),
        (Some(Number::Float(f)), _) => write_f64(f, out),
        (Some(Number::Decimal(d)), _) => out.push_str(&spelled(&d, d.is_json())),
        (None, Cell::Bool(b)) => out.push_str(if b { "true" } else { "false" }),
        (None, Cell::Text(t)) => push_json_string(out, t),
        (None, Cell::Bytes(_)) => {
            scratch.clear();
            write_plain(cell, scratch);
            push_json_string(out, scratch);
        }
        // `number` reads every integer and float, so what is left is NULL.
        (None, _) => out.push_str("null"),
    }
}

/// Column names made unique for JSON keys: a second `id` becomes `id_2`.
fn json_keys(columns: &[Column]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(columns.len());
    for c in columns {
        let mut key = c.name.clone();
        let mut n = 2;
        while keys.contains(&key) {
            key = format!("{}_{n}", c.name);
            n += 1;
        }
        keys.push(key);
    }
    keys
}

/// Backslash escapes for TSV files, so every row stays one line and the text is unambiguous;
/// for a `terminal` also of the other control characters ([`TsvOptions::terminal`]).
fn push_tsv_escaped(out: &mut String, s: &str, terminal: bool) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if terminal && c.is_control() => out.extend(c.escape_default()),
            c => out.push(c),
        }
    }
}

/// Whether the decimal `d`, read from `cell`, is a SQL number literal of every dialect as it was
/// sent: with no white space around it, and no plus sign, which SQL reads as an operator. `.5`,
/// `5.`, `007` and an exponent form are literals in all four; outside PostgreSQL one with an
/// exponent is a float's.
fn is_sql_spelling(cell: Cell<'_>, d: &Decimal<'_>) -> bool {
    matches!(cell, Cell::Text(t) if t == d.text() && !t.starts_with('+'))
}

/// A cell of a `kind` column as a SQL list writes it for `dialect` (see [`RowFormat::SqlList`]):
/// as the value the upload would write ([`Val`]), in the upload's literal of a session of which
/// nothing is known ([`literal`]). `None` for NULL, which the list leaves out. What [`number`]
/// reads as a number is unquoted: a decimal sent as text as sent where that is a SQL number
/// literal ([`is_sql_spelling`]), else in its plain spelling ([`spelled`]). NaN and the
/// infinities, also when sent as text, are quoted, as a float's are, and each dialect's float
/// column takes the string.
pub(crate) fn sql_value(dialect: sql::Dialect, kind: ColumnKind, cell: Cell<'_>) -> Option<String> {
    let val = match (number(kind, cell), cell) {
        (Some(Number::Int(i)), _) => Val::Num(Cow::Owned(i.to_string())),
        (Some(Number::Float(f)), _) if f.is_nan() => Val::Special("NaN"),
        (Some(Number::Float(f)), _) if f.is_infinite() => Val::Special(if f > 0.0 { "Infinity" } else { "-Infinity" }),
        (Some(Number::Float(f)), _) => {
            let mut text = String::new();
            write_f64(f, &mut text);
            Val::Num(Cow::Owned(text))
        }
        (Some(Number::Decimal(d)), _) => Val::Num(spelled(&d, is_sql_spelling(cell, &d))),
        (None, Cell::Bool(b)) => Val::Bool(b),
        (None, Cell::Bytes(b)) => Val::Bytes(Cow::Borrowed(b)),
        (None, Cell::Text(t)) => Val::Text(Cow::Borrowed(t)),
        // `number` reads every integer and float, so what is left is NULL.
        (None, _) => return None,
    };
    let mut v = String::new();
    literal(&Dialect::of(dialect), &val, &mut v);
    Some(v)
}

/// A cell as a KQL list writes it (see [`RowFormat::KqlList`]); `None` for null.
pub(crate) fn kql_value(kind: ColumnKind, cell: Cell<'_>) -> Option<String> {
    let mut v = String::new();
    match (number(kind, cell), cell) {
        (Some(Number::Int(i)), _) => write_plain(Cell::Int(i), &mut v),
        (Some(Number::Float(f)), _) if f.is_nan() => v.push_str("real(nan)"),
        (Some(Number::Float(f)), _) if f.is_infinite() => v.push_str(if f > 0.0 { "real(+inf)" } else { "real(-inf)" }),
        (Some(Number::Float(f)), _) => write_f64(f, &mut v),
        (Some(Number::Decimal(d)), _) => v.push_str(&spelled(&d, false)),
        (None, Cell::Bool(b)) => v.push_str(if b { "true" } else { "false" }),
        (None, Cell::Bytes(_)) => {
            let mut hex = String::new();
            write_plain(cell, &mut hex);
            v.push_str(&format!("'{hex}'"));
        }
        (None, Cell::Text(t)) if matches!(kind, ColumnKind::TimestampTz | ColumnKind::Timestamp | ColumnKind::Date) && is_kql_datetime(kind, t) => {
            v.push_str("datetime(");
            v.push_str(t);
            v.push(')');
        }
        (None, Cell::Text(t)) if kind == ColumnKind::Uuid && crate::config::valid_guid(t) => {
            v.push_str("guid(");
            v.push_str(t);
            v.push(')');
        }
        (None, Cell::Text(t)) if kind == ColumnKind::Interval && is_kql_timespan(t) => {
            v.push_str("timespan(");
            v.push_str(t);
            v.push(')');
        }
        (None, Cell::Text(t)) => v.push_str(&crate::kql::string_literal(t)),
        (None, _) => return None,
    }
    Some(v)
}

/// Whether `t` is a valid datetime value that can go straight inside `datetime(...)`.
fn is_kql_datetime(kind: ColumnKind, t: &str) -> bool {
    !t.is_empty()
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'.' | b'+' | b' '))
        && crate::collate::point_nanos(t, kind == ColumnKind::TimestampTz).is_some()
}

/// Whether `t` is a valid .NET / KQL timespan value that can go straight inside `timespan(...)`.
fn is_kql_timespan(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.' | b':')) && crate::collate::interval_clock(t).is_some()
}

/// Appends `items` to `out` with `sep` between them, each as `write` puts it: the one loop over
/// a row's cells, and over a header's names, that every format goes through.
fn separated<T>(out: &mut String, sep: &str, items: impl IntoIterator<Item = T>, mut write: impl FnMut(&mut String, T)) {
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        write(out, item);
    }
}

/// Appends the values of a row to a list, each as `value` writes it for its column's kind: each
/// once, and none for NULL.
fn list_values<'a>(
    cells: impl Iterator<Item = Cell<'a>>,
    kinds: &[ColumnKind],
    listed: &mut HashSet<String>,
    out: &mut String,
    value: impl Fn(ColumnKind, Cell<'a>) -> Option<String>,
) {
    for (i, cell) in cells.enumerate() {
        if let Some(v) = value(kinds[i], cell)
            && !listed.contains(&v)
        {
            if !listed.is_empty() {
                out.push(',');
            }
            out.push_str(&v);
            listed.insert(v);
        }
    }
}

/// Writes rows in one [`RowFormat`] into a text buffer: what opens the output, each result set's
/// start, each row, and what closes the output.
#[derive(Debug)]
struct RowWriter {
    format: RowFormat,
    /// Result sets begun, and rows written.
    sets: u32,
    rows: u64,
    /// The current set's column kinds, and its JSON keys.
    kinds: Vec<ColumnKind>,
    keys: Vec<String>,
    /// The values a SQL list has so far: each goes in once.
    listed: HashSet<String>,
    scratch: String,
    /// A VALUES table's writer, from its result set's start.
    values: Option<ValuesTable>,
    /// Why the rows stopped: a value a VALUES table's column cannot hold.
    error: Option<String>,
}

impl RowWriter {
    fn new(format: RowFormat) -> RowWriter {
        RowWriter { format, sets: 0, rows: 0, kinds: Vec::new(), keys: Vec::new(), listed: HashSet::new(), scratch: String::new(), values: None, error: None }
    }

    /// What comes before everything: CSV's byte order mark, the `[` of an array, the `(` of a
    /// list.
    fn open(&self, out: &mut String) {
        match &self.format {
            RowFormat::Csv(o) if o.bom => out.push('\u{feff}'),
            RowFormat::JsonArray => out.push('['),
            RowFormat::SqlList(_) | RowFormat::KqlList => out.push('('),
            _ => {}
        }
    }

    /// A result set starts with `cols`. In CSV and both TSVs a later set comes after an empty
    /// line, with column names of its own where they are asked for.
    fn columns(&mut self, cols: &[Column], out: &mut String) {
        let later = self.sets > 0;
        self.sets += 1;
        self.kinds = cols.iter().map(|c| c.kind).collect();
        let names = cols.iter().map(|c| c.name.as_str());
        match &self.format {
            RowFormat::Csv(o) => {
                if later {
                    out.push_str(o.eol());
                }
                if o.header {
                    let guard = o.guards_formulas();
                    separated(out, o.delimiter.encode_utf8(&mut [0; 4]), names, |out, n| push_csv_text(out, n, o.delimiter, guard, false));
                    out.push_str(o.eol());
                }
            }
            RowFormat::Tsv(o) => {
                if later {
                    out.push('\n');
                }
                if o.header {
                    separated(out, "\t", names, |out, n| push_tsv_escaped(out, n, o.terminal));
                    out.push('\n');
                }
            }
            RowFormat::SpreadsheetTsv { header } => {
                if later {
                    out.push('\n');
                }
                if *header {
                    separated(out, "\t", names, |out, n| push_csv_field(out, n, '\t', false));
                    out.push('\n');
                }
            }
            RowFormat::JsonLines | RowFormat::JsonArray => self.keys = json_keys(cols),
            RowFormat::SqlList(_) | RowFormat::KqlList => {}
            // One table, of the first result set.
            RowFormat::ValuesTable(d) if !later => self.values = Some(ValuesTable::start(*d, cols, out)),
            RowFormat::ValuesTable(_) => {}
        }
    }

    /// One row of the current result set, its cells in column order.
    fn row<'a>(&mut self, cells: impl Iterator<Item = Cell<'a>>, out: &mut String) {
        let RowWriter { format, rows, kinds, keys, listed, scratch, values, error, sets } = self;
        match format {
            RowFormat::Csv(o) => {
                let guard = o.guards_formulas();
                separated(out, o.delimiter.encode_utf8(&mut [0; 4]), cells, |out, cell| push_csv_cell(out, cell, o.delimiter, guard, &o.null, scratch));
                out.push_str(o.eol());
            }
            RowFormat::Tsv(o) => {
                separated(out, "\t", cells, |out, cell| {
                    if cell.is_null() {
                        out.push_str(&o.null);
                    } else {
                        scratch.clear();
                        write_plain(cell, scratch);
                        push_tsv_escaped(out, scratch, o.terminal);
                    }
                });
                out.push('\n');
            }
            RowFormat::SpreadsheetTsv { .. } => {
                separated(out, "\t", cells, |out, cell| {
                    scratch.clear();
                    write_plain(cell, scratch);
                    push_csv_field(out, scratch, '\t', false);
                });
                out.push('\n');
            }
            RowFormat::JsonLines | RowFormat::JsonArray => {
                let lines = matches!(format, RowFormat::JsonLines);
                out.push_str(match (lines, *rows) {
                    (true, _) => "{",
                    (false, 0) => "\n  {",
                    (false, _) => ",\n  {",
                });
                separated(out, if lines { "," } else { ", " }, cells.enumerate(), |out, (i, cell)| {
                    push_json_string(out, &keys[i]);
                    out.push_str(if lines { ":" } else { ": " });
                    push_json_value(out, kinds[i], cell, scratch);
                });
                out.push_str(if lines { "}\n" } else { "}" });
            }
            // One list of all the values, not a line per row.
            RowFormat::SqlList(dialect) => list_values(cells, kinds, listed, out, |kind, cell| sql_value(*dialect, kind, cell)),
            RowFormat::KqlList => list_values(cells, kinds, listed, out, kql_value),
            RowFormat::ValuesTable(_) => {
                // The first result set's rows, until a value its column cannot hold.
                let Some(table) = values.as_mut().filter(|_| *sets == 1 && error.is_none()) else { return };
                if let Err(r) = table.row(cells, out) {
                    *error = Some(format!("Row {}: {r}", *rows + 1));
                    return;
                }
            }
        }
        *rows += 1;
    }

    /// What closes the output: the `]` of an array, the `)` of a list.
    fn close(&self, out: &mut String) {
        match self.format {
            RowFormat::JsonArray => out.push_str(if self.rows == 0 { "]" } else { "\n]" }),
            RowFormat::SqlList(_) | RowFormat::KqlList => out.push(')'),
            RowFormat::ValuesTable(_) => {
                if let Some(t) = &self.values {
                    t.end(out);
                }
            }
            _ => {}
        }
    }
}

/// Streams result rows in a [`RowFormat`] into any `io::Write`: an export's file, `--exec`'s
/// standard output. Several result sets follow each other (see [`RowWriter::columns`]). The first
/// write error is kept: nothing more is written, the query is stopped ([`Flow::Stop`]), and
/// [`ExportSink::finish`] says what it was.
#[derive(Debug)]
pub struct ExportSink<W: Write> {
    out: W,
    writer: RowWriter,
    /// What is written next: a row, or a result set's start.
    line: String,
    error: Option<io::Error>,
}

impl<W: Write> ExportSink<W> {
    pub fn new(out: W, format: RowFormat) -> ExportSink<W> {
        let writer = RowWriter::new(format);
        let mut line = String::new();
        writer.open(&mut line);
        ExportSink { out, writer, line, error: None }
    }

    /// Writes one row of the current result set, its cells in column order: for rows that are
    /// not in a chunk, such as a loaded result in the grid's order.
    pub fn row<'a>(&mut self, cells: impl IntoIterator<Item = Cell<'a>>) {
        self.writer.row(cells.into_iter(), &mut self.line);
        self.flush_line();
    }

    /// Whether a write failed: nothing more is written, and [`ExportSink::finish`] says why.
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }

    /// The rows written so far.
    pub fn written(&self) -> u64 {
        self.writer.rows
    }

    /// Writes and clears the line buffer; once a write failed, nothing more is written. A row its
    /// format could not write fails the export as a write would.
    fn flush_line(&mut self) {
        if self.error.is_none()
            && let Some(e) = &self.writer.error
        {
            self.error = Some(io::Error::new(io::ErrorKind::InvalidData, e.clone()));
        }
        if self.error.is_none()
            && let Err(e) = self.out.write_all(self.line.as_bytes())
        {
            self.error = Some(e);
        }
        self.line.clear();
    }

    /// Closes the output (an array's `]`), flushes it, and returns the writer and the number of
    /// rows written, or the first write error.
    pub fn finish(mut self) -> io::Result<(W, u64)> {
        self.writer.close(&mut self.line);
        self.flush_line();
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.out.flush()?;
        Ok((self.out, self.writer.rows))
    }
}

impl<W: Write> Sink for ExportSink<W> {
    fn columns(&mut self, cols: &[Column]) {
        self.writer.columns(cols, &mut self.line);
        self.flush_line();
    }

    fn rows(&mut self, chunk: Chunk) -> Flow {
        for r in 0..chunk.rows() {
            self.row((0..chunk.columns()).map(|c| chunk.cell(r, c)));
        }
        if self.failed() { Flow::Stop } else { Flow::Continue }
    }

    fn message(&mut self, _: Message) {}
}

/// Formats the selected cells as `format` writes them: `rows` are result row indexes in display
/// order (after sort and filter), `cols` a column range. Rows past the loaded ones are skipped.
/// A format that can refuse rows (a VALUES table) gives what it wrote until then; the clipboard
/// takes [`try_copy_selection`], which says why.
pub fn copy_selection(rs: &ResultSet, rows: impl IntoIterator<Item = u64>, cols: Range<usize>, format: &RowFormat) -> String {
    let rows: Vec<u64> = rows.into_iter().collect();
    write_selection(rs, &rows, cols, format).0
}

/// [`copy_selection`], or why the rows cannot be written so: a value a VALUES table's column
/// cannot hold, or more rows or bytes than it takes.
pub fn try_copy_selection(rs: &ResultSet, rows: impl IntoIterator<Item = u64>, cols: Range<usize>, format: &RowFormat) -> Result<String, String> {
    let rows: Vec<u64> = rows.into_iter().filter(|&r| r < rs.rows()).collect();
    if let RowFormat::ValuesTable(_) = format {
        if rows.is_empty() {
            return Err("No rows to copy".into());
        }
        if rows.len() as u64 > VALUES_MAX_ROWS {
            return Err(format!("{} rows are more than a VALUES table takes ({VALUES_MAX_ROWS}): upload them instead", rows.len()));
        }
    }
    let (out, error) = write_selection(rs, &rows, cols, format);
    if let Some(e) = error {
        return Err(e);
    }
    if matches!(format, RowFormat::ValuesTable(_)) && out.len() > VALUES_MAX_BYTES {
        return Err(format!("The rows take more than the {} MiB a VALUES table takes: upload them instead", VALUES_MAX_BYTES >> 20));
    }
    Ok(out)
}

fn write_selection(rs: &ResultSet, rows: &[u64], cols: Range<usize>, format: &RowFormat) -> (String, Option<String>) {
    let cols = cols.start.min(rs.columns().len())..cols.end.min(rs.columns().len());
    let mut writer = RowWriter::new(format.clone());
    let mut out = String::new();
    writer.open(&mut out);
    writer.columns(&rs.columns()[cols.clone()], &mut out);
    // A VALUES table writes a column's strings alike, which it can know only from all its rows.
    if let Some(v) = writer.values.as_mut() {
        let hex: Vec<bool> = cols.clone().map(|c| rows.iter().any(|&r| v.needs_hex(rs.cell(r, c).unwrap_or(Cell::Null)))).collect();
        v.write_in_hex(&hex);
    }
    for &row in rows.iter().filter(|&&r| r < rs.rows()) {
        writer.row(cols.clone().map(|c| rs.cell(row, c).unwrap_or(Cell::Null)), &mut out);
    }
    writer.close(&mut out);
    (out, writer.error)
}

/// The suffix of an export's temporary file.
const PART_SUFFIX: &str = ".kvero-export";

/// The file an export writes: a temporary file of the export's own beside the target, made new
/// and private to the user (it holds customer data), which takes the target's place only once
/// the export is complete ([`ExportFile::commit`]). Dropped before that (a cancel, an error, the
/// engine shutting down), it is removed, and a file that was at the target stays as it was.
///
/// A target that is a symbolic link (a file kept elsewhere, as stow does) stays a link: the
/// export replaces the file at the end of the links, as [`kvero_platform::paths::replace`] does
/// for a saved `.sql` file, and its temporary file sits beside that file, so the rename stays
/// within one file system. All of this is a [`Replacement`]'s; an export fixes its name and makes
/// it private.
///
/// Its name is `.report.csv.<process>-<n>.kvero-export` (see
/// [`kvero_platform::paths::owned_file`]): two exports to one file, from two windows, never write
/// into the same one, and the one that completes last is the file.
#[derive(Debug)]
pub struct ExportFile(Replacement);

impl ExportFile {
    /// Creates the temporary file of a new export to `target`, beside the file it replaces; those
    /// left there by a process that is gone (a crash) are removed first. Links that lead round
    /// in a circle are an error.
    pub fn create(target: &Path) -> io::Result<ExportFile> {
        Replacement::create(target, PART_SUFFIX, true).map(ExportFile)
    }

    /// The temporary file the rows go to until then.
    pub fn part(&self) -> &Path {
        self.0.part()
    }

    /// Puts the complete file in the target's place ([`Replacement::commit`]): on disk before
    /// the rename, so after a crash the target is the old file or the new one, never a new one
    /// that is empty or cut. On failure it is removed, and the target is as it was.
    pub fn commit(self) -> io::Result<()> {
        self.0.commit()
    }
}

impl Write for ExportFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The temporary files of exports to `target` under way or left over (beside the file at the end
/// of its links, when it is a symbolic link): for the tests, of this crate and of the crates above
/// it (core's `testing` feature).
#[cfg(any(test, feature = "testing"))]
pub fn part_files(target: &Path) -> Vec<std::path::PathBuf> {
    let file = kvero_platform::paths::link_target(target).unwrap_or_else(|_| target.to_path_buf());
    kvero_platform::paths::temporary_files(&file, PART_SUFFIX)
}

#[cfg(test)]
mod tests;
