//! Reading an answer of the query API on a worker thread (PLAN-APPINSIGHTS section 3, "Reading
//! the response"): the buffer as it arrived, decompressed as it is parsed, its tables cut into
//! chunks of rows and handed to the core thread through a bounded channel. The core thread
//! takes a chunk when the result store wants more; until then the worker waits on the full
//! channel. Dropping the receiving end (a cancel, a result the sink stopped, the run's end)
//! ends the worker at its next chunk, and the buffer with it.
//!
//! The answer is `{"tables":[{"name","columns":[{"name","type"}],"rows":[[…]]}], "render",
//! "statistics", "error"}`. Azure sends the parts in that order, columns before rows, but the
//! parser takes any order: rows met before their columns are kept until the columns come. The
//! cells are read as section 5 of the plan says, in both forms old samples show (numbers and
//! booleans as JSON values or as strings).
//!
//! **Sizes.** The answer is read up to a limit counted decompressed, which the run gives (what
//! the result's memory budget leaves): past it the result ends with an error that says so, and
//! nothing beyond it was built, a single huge cell neither. The parts that are built whole in
//! memory before they are handed on (the render, the statistics, the error, a table's columns,
//! rows met before their columns) are each held to [`PART_LIMIT`], which no answer of Azure
//! Monitor comes near.

use std::cell::Cell;
use std::fmt;
use std::io::{self, Read};
use std::rc::Rc;

use kvero_core::driver::{Column, ColumnKind, Engine};
use kvero_core::result::{Chunk, ChunkBuilder};
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::http::{Body, BodyReader};

/// Chunks on their way to the core thread at most: enough to keep the worker busy while the
/// core thread hands one on, little enough that a paused result holds a few megabytes.
const CHANNEL: usize = 4;

/// The most one part built whole in memory may take of the answer (see the module's
/// documentation): Azure's statistics are 2 KB, its render and error objects less.
pub(super) const PART_LIMIT: u64 = 1024 * 1024;

/// A part of the answer, in the order it was read.
#[derive(Debug)]
pub(super) enum Part {
    /// A table starts, with these columns.
    Columns(Vec<Column>),
    /// Rows of the table that started last.
    Rows(Chunk),
    /// The answer's `render` object: how the query asks to be drawn.
    Render(Value),
    /// The answer's `statistics` object.
    Statistics(Value),
    /// The answer's `error` object, which a 200 carries for a partial result.
    Error(Value),
}

/// What the worker sends: a part, or why the answer could not be read. The reason names the
/// place in the answer, never a value of it.
pub(super) type Parsed = Result<Part, String>;

/// Starts the worker on `body`, read up to `limit` bytes decompressed; its parts come on the
/// receiver, which ends after the last one.
pub(super) fn spawn(body: Body, limit: u64) -> Result<mpsc::Receiver<Parsed>, std::io::Error> {
    let (tx, rx) = mpsc::channel(CHANNEL);
    std::thread::Builder::new().name("kvero-azure-logs".into()).spawn(move || parse(&body, limit, &tx))?;
    Ok(rx)
}

/// Parses `body` into `tx`, the core thread's end: until the answer's end, the first thing that
/// cannot be read, or the receiver is gone.
fn parse(body: &Body, limit: u64, tx: &mpsc::Sender<Parsed>) {
    let window = Rc::new(Window::default());
    let ctx = Ctx { tx, stopped: Cell::new(false), window: &window };
    let mut reader = Windowed { inner: body.reader(limit), window: window.clone() };
    let r = {
        let mut de = serde_json::Deserializer::from_reader(&mut reader);
        AnswerSeed(&ctx).deserialize(&mut de).and_then(|()| de.end())
    };
    if let Err(e) = r
        && !ctx.stopped.get()
    {
        let why = match (window.over.get(), reader.inner.too_large()) {
            (Some(part), _) => format!("its {part} {} larger than {}, far more than Azure Monitor sends", verb(part), size(PART_LIMIT)),
            (None, true) => format!(
                "it is larger than {} once decompressed, more than the result's memory budget (memory_budget_mb) leaves room for. Ask for less: project the columns needed, summarize, or a shorter time range",
                size(limit)
            ),
            (None, false) => reason(&e),
        };
        let _ = tx.blocking_send(Err(why));
    }
}

/// "is" or "are" for a part's name.
fn verb(part: &str) -> &'static str {
    if part.ends_with('s') { "are" } else { "is" }
}

/// A size as the messages say it: in MB, or in KB below one.
pub(super) fn size(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    match bytes {
        b if b >= MB => format!("{} MB", b / MB),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

/// Why an answer could not be read, by the place in it: serde_json's own text may quote a
/// value of the answer, which is data of the user's and stays out of an error.
fn reason(e: &serde_json::Error) -> String {
    let at = format!("line {}, column {}", e.line(), e.column());
    match e.classify() {
        serde_json::error::Category::Io => "the answer could not be decompressed".to_string(),
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => format!("the answer is not valid JSON ({at})"),
        serde_json::error::Category::Data => format!("the answer is not in the form of the query API ({at})"),
    }
}

/// How much of the answer the part being read may still take: shared between the reader,
/// which serde_json holds while it parses, and the visitors, which know the part.
#[derive(Default)]
struct Window {
    /// Bytes read so far, decompressed.
    read: Cell<u64>,
    /// The part built whole that is being read, and the count of bytes it must not pass.
    part: Cell<Option<(&'static str, u64)>>,
    /// The part that passed its limit.
    over: Cell<Option<&'static str>>,
}

/// The body's reader, counting what it reads against the [`Window`].
struct Windowed {
    inner: BodyReader,
    window: Rc<Window>,
}

impl Read for Windowed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let w = &*self.window;
        // One byte past a part's limit is read, to know that it goes on.
        let room = match w.part.get() {
            Some((_, end)) => usize::try_from((end + 1).saturating_sub(w.read.get())).unwrap_or(usize::MAX).min(buf.len()),
            None => buf.len(),
        };
        let n = self.inner.read(&mut buf[..room])?;
        w.read.set(w.read.get() + n as u64);
        if let Some((part, end)) = w.part.get()
            && w.read.get() > end
        {
            w.over.set(Some(part));
            return Err(io::Error::other(format!("the {part} of the answer is too large")));
        }
        Ok(n)
    }
}

/// What the parts are sent through, whether the receiver went away, and the window that holds
/// a part to its limit.
struct Ctx<'a> {
    tx: &'a mpsc::Sender<Parsed>,
    stopped: Cell<bool>,
    window: &'a Window,
}

impl Ctx<'_> {
    /// `read` with the answer held to [`PART_LIMIT`] more bytes: for the part `name`, which is
    /// built whole in memory before it is handed on.
    fn part<T>(&self, name: &'static str, read: impl FnOnce() -> T) -> T {
        self.window.part.set(Some((name, self.window.read.get() + PART_LIMIT)));
        let out = read();
        self.window.part.set(None);
        out
    }

    /// Hands `part` on, waiting while the channel is full. A receiver that is gone stops the
    /// parse, through an error that is not reported.
    fn send<E: de::Error>(&self, part: Part) -> Result<(), E> {
        if self.tx.blocking_send(Ok(part)).is_err() {
            self.stopped.set(true);
            return Err(E::custom("stopped"));
        }
        Ok(())
    }
}

/// The answer's top level.
struct AnswerSeed<'c, 'a>(&'c Ctx<'a>);

impl<'de> DeserializeSeed<'de> for AnswerSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for AnswerSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an answer of the query API")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "tables" => map.next_value_seed(TablesSeed(self.0))?,
                "render" => self.0.send(Part::Render(self.0.part("render", || map.next_value())?))?,
                "statistics" => self.0.send(Part::Statistics(self.0.part("statistics", || map.next_value())?))?,
                "error" => self.0.send(Part::Error(self.0.part("error", || map.next_value())?))?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// `tables`: each one a result set of its own.
struct TablesSeed<'c, 'a>(&'c Ctx<'a>);

impl<'de> DeserializeSeed<'de> for TablesSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TablesSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of tables")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(TableSeed(self.0))?.is_some() {}
        Ok(())
    }
}

/// One table: its columns, then its rows; rows that come first wait for the columns.
struct TableSeed<'c, 'a>(&'c Ctx<'a>);

impl<'de> DeserializeSeed<'de> for TableSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for TableSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a table")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let ctx = self.0;
        let mut kinds: Option<Vec<ColumnKind>> = None;
        let mut early: Option<Value> = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "columns" => {
                    let columns = columns(&ctx.part("columns", || map.next_value::<Value>())?).ok_or_else(|| de::Error::custom("columns"))?;
                    let k: Vec<ColumnKind> = columns.iter().map(|c| c.kind).collect();
                    ctx.send(Part::Columns(columns))?;
                    if let Some(rows) = early.take() {
                        RowsSeed { ctx, kinds: &k }.deserialize(rows).map_err(de::Error::custom)?;
                    }
                    kinds = Some(k);
                }
                "rows" => match &kinds {
                    Some(k) => map.next_value_seed(RowsSeed { ctx, kinds: k })?,
                    None => early = Some(ctx.part("rows before their columns", || map.next_value())?),
                },
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if kinds.is_none() && early.is_some() {
            return Err(de::Error::custom("a table without columns"));
        }
        Ok(())
    }
}

/// A table's `columns`: each `{"name", "type"}`.
fn columns(v: &Value) -> Option<Vec<Column>> {
    v.as_array()?
        .iter()
        .map(|c| {
            let name = c.get("name")?.as_str()?;
            let ty = c.get("type").and_then(Value::as_str).unwrap_or("");
            Some(Column::new(name, ty, ColumnKind::from_type_name(Engine::AzureLogs, ty)))
        })
        .collect()
}

/// A table's `rows`, into chunks that go to the core thread as they fill.
struct RowsSeed<'c, 'a, 'k> {
    ctx: &'c Ctx<'a>,
    kinds: &'k [ColumnKind],
}

impl<'de> DeserializeSeed<'de> for RowsSeed<'_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RowsSeed<'_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of rows")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut b = ChunkBuilder::new(self.kinds.len());
        while seq.next_element_seed(RowSeed { b: &mut b, kinds: self.kinds })?.is_some() {
            if b.is_full()
                && let Some(chunk) = b.take()
            {
                self.ctx.send(Part::Rows(chunk))?;
            }
        }
        if let Some(chunk) = b.take() {
            self.ctx.send(Part::Rows(chunk))?;
        }
        Ok(())
    }
}

/// One row: a cell per column. Cells past the columns are left out, and missing ones are null.
struct RowSeed<'b, 'k> {
    b: &'b mut ChunkBuilder,
    kinds: &'k [ColumnKind],
}

impl<'de> DeserializeSeed<'de> for RowSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RowSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a row")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut filled = 0;
        loop {
            match self.kinds.get(filled) {
                Some(&kind) => {
                    if seq.next_element_seed(CellSeed { b: &mut *self.b, kind })?.is_none() {
                        break;
                    }
                    filled += 1;
                }
                None => {
                    if seq.next_element::<IgnoredAny>()?.is_none() {
                        break;
                    }
                }
            }
        }
        for _ in filled..self.kinds.len() {
            self.b.push_null();
        }
        self.b.end_row();
        Ok(())
    }
}

/// One cell of a column of `kind`, in either form: a number or bool as JSON or as a string.
struct CellSeed<'b> {
    b: &'b mut ChunkBuilder,
    kind: ColumnKind,
}

impl<'de> DeserializeSeed<'de> for CellSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl CellSeed<'_> {
    /// A number, which a text column (a decimal's exact digits, a dynamic's, a string's) keeps
    /// as its digits.
    fn number(self, n: Number) {
        match (self.kind, n) {
            (ColumnKind::Integer, Number::Int(v)) => self.b.push_i64(v),
            (ColumnKind::Integer | ColumnKind::Float, Number::Float(v)) => self.b.push_f64(v),
            (ColumnKind::Float, Number::Int(v)) => self.b.push_f64(v as f64),
            (ColumnKind::Float, Number::Big(v)) => self.b.push_f64(v as f64),
            (ColumnKind::Bool, Number::Int(v)) => self.b.push_bool(v != 0),
            (_, Number::Int(v)) => self.b.push_text(&v.to_string()),
            (_, Number::Big(v)) => self.b.push_text(&v.to_string()),
            (_, Number::Float(v)) => self.b.push_text(&v.to_string()),
        }
    }
}

/// A JSON number as serde_json reads it.
#[derive(Clone, Copy)]
enum Number {
    Int(i64),
    /// Past `i64`: no KQL integer is, so it is kept as written.
    Big(u64),
    Float(f64),
}

impl<'de> Visitor<'de> for CellSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a cell")
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.b.push_null();
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        self.b.push_null();
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<(), E> {
        match self.kind {
            ColumnKind::Bool => self.b.push_bool(v),
            ColumnKind::Integer => self.b.push_i64(i64::from(v)),
            ColumnKind::Float => self.b.push_f64(f64::from(u8::from(v))),
            // A dynamic's bool comes as JSON `true` (A1); it shows as the word.
            _ => self.b.push_text(if v { "true" } else { "false" }),
        }
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> {
        self.number(Number::Int(v));
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> {
        self.number(i64::try_from(v).map_or(Number::Big(v), Number::Int));
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<(), E> {
        self.number(Number::Float(v));
        Ok(())
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        match self.kind {
            ColumnKind::Float => match float(v) {
                Some(f) => self.b.push_f64(f),
                None => self.b.push_text(v),
            },
            ColumnKind::Integer => match v.trim().parse::<i64>() {
                Ok(i) => self.b.push_i64(i),
                Err(_) => self.b.push_text(v),
            },
            ColumnKind::Bool if v.trim().eq_ignore_ascii_case("true") => self.b.push_bool(true),
            ColumnKind::Bool if v.trim().eq_ignore_ascii_case("false") => self.b.push_bool(false),
            // Text as sent: a string, a guid, a datetime with its fraction as Azure trimmed it,
            // a timespan in .NET's `c` form, a decimal's exact digits, a dynamic's JSON text.
            _ => self.b.push_text(v),
        }
        Ok(())
    }

    /// A dynamic sent as JSON itself rather than as its text: kept as its JSON text.
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
        let v = Value::deserialize(de::value::MapAccessDeserializer::new(map))?;
        self.b.push_text(&v.to_string());
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        let v = Value::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
        self.b.push_text(&v.to_string());
        Ok(())
    }
}

/// A real sent as a string: `NaN`, `Infinity` and `-Infinity` as .NET writes them (A1), or
/// a number's digits (old samples).
fn float(s: &str) -> Option<f64> {
    match s.trim() {
        "NaN" => Some(f64::NAN),
        "Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        t => t.parse().ok().filter(|f: &f64| f.is_finite()),
    }
}
