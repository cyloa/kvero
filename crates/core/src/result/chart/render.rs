//! The render object of an Azure Monitor answer, or of a SQL statement's chart hint: how the
//! query asks for its result to be drawn.

use serde_json::{Map, Value};

use super::{Axis, Chart, Choice, Combine, Kind, Legend, Order, Stacking, YSplit};
use crate::driver::Engine;
use crate::sql::{Token, tokenize};
use crate::words::Keyword;

/// A property of a render hint that takes one of a few words: None where the query does not
/// set it, the value read once, or the text as written (trimmed) where it is none of the words
/// Kvero knows, which the chart then says it does not draw.
pub type Prop<T> = Option<Result<T, String>>;

/// What KQL's `render` asks for, as the query API sends it with every answer (with
/// `include-render=true`): the visualization and every property Azure Data Explorer knows, of
/// which Azure Monitor's own page lists only `kind`, `series` and `title`. The chart takes them
/// all, with Azure Data Explorer's meaning ([`super::build`]).
///
/// A SQL statement asks with a comment that reads as KQL's `render` ([`Render::from_sql`]), which
/// can also set two properties of Kvero's own, `combine` and `order`.
///
/// A property the query does not set is None, false or empty. What the service sends is read
/// leniently: unknown keys are skipped, a property of the wrong type counts as not set, and a
/// number or a flag may come as text. A property that takes one of a few words is read into
/// its value here, once, in any case ([`Prop`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Render {
    /// The chart asked for, as the query names it (`timechart`, `piechart`, `card`); see
    /// [`Render::kind`] for those Kvero draws.
    pub visualization: String,
    pub title: Option<String>,
    /// Running totals instead of the values.
    pub accumulate: bool,
    /// Whether the query ends in `order by` before the `render`: then the rows are drawn in
    /// their order, else line, time and area charts sort them by x.
    pub is_query_sorted: bool,
    /// Stacking (`default`, `unstacked`, `stacked`, `stacked100`), or what is none of them
    /// (`map`) as written.
    pub kind: Prop<Stacking>,
    pub legend: Prop<Legend>,
    /// The columns whose values, joined, name a row's series.
    pub series: Vec<String>,
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    pub x_axis: Prop<Axis>,
    pub x_column: Option<String>,
    pub x_title: Option<String>,
    pub y_axis: Prop<Axis>,
    pub y_columns: Vec<String>,
    pub y_split: Prop<YSplit>,
    pub y_title: Option<String>,
    pub anomaly_columns: Vec<String>,
    /// Kvero's own: how the points of one series at one x combine (`sum`, `avg`, `count`,
    /// `min`, `max`).
    pub combine: Prop<Combine>,
    /// Kvero's own: the order of a text x's categories (`query`, `desc`, `asc`).
    pub order: Prop<Order>,
    /// `series=()` in a SQL hint: no column names series, though a text column would. The
    /// service never sends it.
    pub no_series: bool,
}

impl Render {
    /// The render object `v` of an answer, or None when it asks for nothing: the service sends
    /// one with every answer, all null (`visualization` null) without a `render` in the query.
    pub fn from_json(v: &Value) -> Option<Render> {
        let o = v.as_object()?;
        let visualization = text(get(o, "visualization"))?;
        Some(Render {
            visualization,
            title: text(get(o, "title")),
            accumulate: flag(get(o, "accumulate")),
            is_query_sorted: flag(get(o, "isQuerySorted")),
            kind: prop(get(o, "kind")),
            legend: prop(get(o, "legend")),
            series: names(get(o, "series")),
            y_min: bound(get(o, "yMin")),
            y_max: bound(get(o, "yMax")),
            x_axis: prop(get(o, "xAxis")),
            x_column: text(get(o, "xColumn")),
            x_title: text(get(o, "xTitle")),
            y_axis: prop(get(o, "yAxis")),
            y_columns: names(get(o, "yColumns")),
            y_split: prop(get(o, "ySplit")),
            y_title: text(get(o, "yTitle")),
            anomaly_columns: names(get(o, "anomalyColumns")),
            combine: prop(get(o, "combine")),
            order: prop(get(o, "order")),
            no_series: false,
        })
    }

    /// The kind of chart asked for, if Kvero draws it: the kinds of [`Kind::parse`], and two
    /// of Azure Data Explorer's that are one of them with a property, `stackedareachart` (an
    /// area chart, stacked: [`Render::stacking`]) and `anomalychart` (a time chart, whose
    /// anomalies are not drawn: [`Render::is_anomaly_chart`]). None for the others (`card`,
    /// `ladderchart`, `pivotchart`, `timepivot`, `treemap`).
    pub fn kind(&self) -> Option<Kind> {
        if self.is_stacked_area_chart() {
            Some(Kind::Area)
        } else if self.is_anomaly_chart() {
            Some(Kind::Time)
        } else {
            Kind::parse(&self.visualization)
        }
    }

    /// The stacking asked for, None when the query asks for none or for something else (`map`).
    pub fn stacking(&self) -> Option<Stacking> {
        match &self.kind {
            Some(k) => k.as_ref().ok().copied(),
            None => self.is_stacked_area_chart().then_some(Stacking::Stacked),
        }
    }

    /// Whether the visualization is `anomalychart`: a time chart, whose anomalies the chart
    /// does not draw.
    pub fn is_anomaly_chart(&self) -> bool {
        self.visualization.trim().eq_ignore_ascii_case("anomalychart")
    }

    /// Whether the visualization is `stackedareachart`: an area chart, stacked.
    fn is_stacked_area_chart(&self) -> bool {
        self.visualization.trim().eq_ignore_ascii_case("stackedareachart")
    }

    /// The chart hint of a SQL statement: the last comment of `sql` that stands on a line of its
    /// own (nothing but blanks before it and after it on its lines) and reads `render
    /// <visualization> [with (<name>=<value>, …)]`, as a `--` (or MySQL's `#`) or a `/* */`
    /// comment. The comments are found with the lexer of `engine`'s dialect, so a `-- render` inside a
    /// string is none. Values are written as KQL writes them: bare words and numbers,
    /// "quoted" or 'quoted' text, and lists in parentheses (`yColumns=(q1, q2)`), or, as KQL
    /// lets them, after the property with commas (`yColumns=q1, q2`). A comment beside code, or
    /// one that only starts with the word (`-- render this later`), is no hint. None for KQL,
    /// whose `render` the service reads, and without a hint.
    pub fn from_sql(engine: Engine, sql: &str) -> Option<Render> {
        let dialect = engine.sql_dialect()?;
        tokenize(dialect, sql).iter().rev().find_map(|t| Render::from_comment(sql, t))
    }

    /// The chart hint that token `t` of `src` is, if it is one: a comment on a line of its own
    /// that reads as [`Render::from_sql`] reads a hint.
    pub(super) fn from_comment(src: &str, t: &Token) -> Option<Render> {
        if !t.kind.is_comment() || !on_own_line(src, t.start, t.end) {
            return None;
        }
        let text = t.text(src);
        let body = if let Some(b) = text.strip_prefix("/*") {
            // A MySQL executable comment (`/*!50001 …`) is code, and its closing alone a token.
            if b.starts_with('!') || !b.ends_with("*/") || b.len() < 2 {
                return None;
            }
            &b[..b.len() - 2]
        } else {
            text.strip_prefix("--").or_else(|| text.strip_prefix('#'))?
        };
        parse_hint(body)
    }

    /// The comment line that asks for this render, which [`Render::from_sql`] reads back:
    /// `-- render columnchart with (kind=stacked, title="Sales by quarter")`. Properties come in
    /// a fixed order, only those set; `isQuerySorted`, which the service works out, is left out.
    pub fn to_comment(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        let set = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(String::from);
        let word = |out: &mut Vec<String>, name: &str, v: Option<&str>| {
            if let Some(v) = v {
                out.push(format!("{name}={}", value(v)));
            }
        };
        let list = |out: &mut Vec<String>, name: &str, items: &[String]| match items {
            [] => {}
            [one] => out.push(format!("{name}={}", value(one))),
            many => out.push(format!("{name}=({})", many.iter().map(|n| value(n)).collect::<Vec<_>>().join(", "))),
        };
        word(&mut out, "kind", self.kind.as_ref().map(written));
        if let Some(t) = &self.title {
            out.push(format!("title={}", quoted(t)));
        }
        if let Some(x) = set(&self.x_column) {
            out.push(format!("xColumn={}", value(&x)));
        }
        list(&mut out, "yColumns", &self.y_columns);
        if self.no_series && self.series.is_empty() {
            out.push("series=()".into());
        } else {
            list(&mut out, "series", &self.series);
        }
        if self.accumulate {
            out.push("accumulate=true".into());
        }
        word(&mut out, "combine", self.combine.as_ref().map(written));
        word(&mut out, "order", self.order.as_ref().map(written));
        for (name, v) in [("xTitle", &self.x_title), ("yTitle", &self.y_title)] {
            if let Some(v) = v {
                out.push(format!("{name}={}", quoted(v)));
            }
        }
        word(&mut out, "legend", self.legend.as_ref().map(written));
        for (name, v) in [("yMin", self.y_min), ("yMax", self.y_max)] {
            if let Some(v) = v {
                out.push(format!("{name}={v}"));
            }
        }
        word(&mut out, "xAxis", self.x_axis.as_ref().map(written));
        word(&mut out, "yAxis", self.y_axis.as_ref().map(written));
        word(&mut out, "ySplit", self.y_split.as_ref().map(written));
        list(&mut out, "anomalyColumns", &self.anomaly_columns);
        let visualization = self.visualization.trim();
        if out.is_empty() { format!("-- render {visualization}") } else { format!("-- render {visualization} with ({})", out.join(", ")) }
    }

    /// The render that draws `chart` as `choice` asks, for "Write the chart into the query": its
    /// kind and stacking, its title and axis properties, the columns the choice names (else
    /// those the hint the chart was built with names, so the query draws the same columns
    /// again), its running total, combining and order, `yAxis=log` when `y_log` and
    /// `ySplit=panels` when `panels`. A pie's combining by sum, which it always does, is left
    /// out.
    pub fn of(chart: &Chart, choice: &Choice, y_log: bool, panels: bool) -> Render {
        let series = choice.series.clone().or_else(|| chart.named.series.clone());
        Render {
            visualization: chart.kind.key().to_string(),
            title: chart.title.clone(),
            accumulate: chart.accumulate,
            is_query_sorted: false,
            kind: (chart.kind.stacks() && chart.stacking != Stacking::Unstacked).then_some(Ok(chart.stacking)),
            legend: chart.legend_hidden.then_some(Ok(Legend::Hidden)),
            no_series: series.as_ref().is_some_and(Vec::is_empty),
            series: series.unwrap_or_default(),
            y_min: chart.y_min,
            y_max: chart.y_max,
            x_axis: chart.x_log.then_some(Ok(Axis::Log)),
            x_column: choice.x_column.clone().or_else(|| chart.named.x.clone()),
            x_title: chart.x_title.clone(),
            y_axis: y_log.then_some(Ok(Axis::Log)),
            y_columns: choice.y_columns.clone().unwrap_or_else(|| chart.named.ys.clone()),
            y_split: panels.then_some(Ok(YSplit::Panels)),
            y_title: chart.y_title.clone(),
            anomaly_columns: Vec::new(),
            combine: chart.combine.filter(|c| !(chart.kind == Kind::Pie && *c == Combine::Sum)).map(Ok),
            order: Some(chart.order).filter(|o| *o != Order::Query).map(Ok),
        }
    }
}

/// The visualizations a SQL hint may name: Kvero's kinds and the rest of KQL's, which the chart
/// says it does not draw.
const VISUALIZATIONS: &[&str] = &[
    "timechart", "linechart", "areachart", "stackedareachart", "columnchart", "barchart", "scatterchart", "piechart", "anomalychart", "table", "card",
    "ladderchart", "pivotchart", "timepivot", "treemap",
];

/// Whether `src[start..end]` has nothing but blanks before it on its first line and after it on
/// its last: what the SQL lexer takes for blanks, spaces, tabs, carriage returns, vertical tabs,
/// form feeds and byte order marks. A no-break space or another Unicode space is code to it and
/// to the servers, so a comment beside one is beside code. Only the blanks are read, not the
/// rest of a long line, which holds many comments to ask about.
fn on_own_line(src: &str, start: usize, end: usize) -> bool {
    let blank = [' ', '\t', '\r', '\u{b}', '\u{c}', '\u{feff}'];
    let before = src[..start].trim_end_matches(blank);
    let after = src[end..].trim_start_matches(blank);
    (before.is_empty() || before.ends_with('\n')) && (after.is_empty() || after.starts_with('\n'))
}

/// A value as a hint writes it: bare when it is a word or a number, else quoted.
fn value(v: &str) -> String {
    let word = v.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let number = v.parse::<f64>().is_ok_and(f64::is_finite) && !v.contains(['(', ')', ',', '=', '"', '\'']);
    if word || number { v.to_string() } else { quoted(v) }
}

/// `v` in double quotes, with `"`, `\` and line breaks escaped as KQL escapes them, so it stays
/// on the comment's line.
fn quoted(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A piece of a hint's text.
#[derive(Clone, Debug, PartialEq)]
enum Piece {
    /// A bare word or number, or quoted text with its escapes undone.
    Word(String),
    Open,
    Close,
    Comma,
    Equals,
}

/// The pieces of `text`, None when a quote is not closed.
fn pieces(text: &str) -> Option<Vec<Piece>> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' | ')' | ',' | '=' => {
                chars.next();
                out.push(match c {
                    '(' => Piece::Open,
                    ')' => Piece::Close,
                    ',' => Piece::Comma,
                    _ => Piece::Equals,
                });
            }
            '"' | '\'' => {
                chars.next();
                let mut s = String::new();
                loop {
                    match chars.next()? {
                        q if q == c => break,
                        '\\' => match chars.next()? {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            e => s.push(e),
                        },
                        ch => s.push(ch),
                    }
                }
                out.push(Piece::Word(s));
            }
            _ => {
                let mut s = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_whitespace() || matches!(ch, '(' | ')' | ',' | '=' | '"' | '\'') {
                        break;
                    }
                    s.push(ch);
                    chars.next();
                }
                out.push(Piece::Word(s));
            }
        }
    }
    Some(out)
}

/// The render a comment's text asks for (see [`Render::from_sql`]), read into the object the
/// service sends so that it is read as leniently.
fn parse_hint(body: &str) -> Option<Render> {
    let pieces = pieces(body)?;
    let mut it = pieces.into_iter().peekable();
    if !matches!(it.next(), Some(Piece::Word(w)) if w.eq_ignore_ascii_case("render")) {
        return None;
    }
    let Some(Piece::Word(visualization)) = it.next() else { return None };
    if !VISUALIZATIONS.iter().any(|v| v.eq_ignore_ascii_case(&visualization)) {
        return None;
    }
    let mut o = Map::new();
    o.insert("visualization".into(), Value::String(visualization));
    let mut no_series = false;
    match it.next() {
        None => {}
        Some(Piece::Word(w)) if w.eq_ignore_ascii_case("with") => {
            if it.next() != Some(Piece::Open) {
                return None;
            }
            // The property a further item after a comma belongs to (`yColumns=a, b`).
            let mut last: Option<String> = None;
            loop {
                let name = match it.next()? {
                    Piece::Close => break,
                    Piece::Word(w) => w,
                    _ => return None,
                };
                if it.peek() != Some(&Piece::Equals) {
                    // A further item of the list before it.
                    let list = o.get_mut(last.as_deref()?)?;
                    if let Value::String(first) = list {
                        *list = Value::Array(vec![Value::String(std::mem::take(first))]);
                    }
                    list.as_array_mut()?.push(Value::String(name));
                } else {
                    it.next();
                    let v = match it.next()? {
                        Piece::Word(w) => Value::String(w),
                        Piece::Open => {
                            let mut items = Vec::new();
                            loop {
                                match it.next()? {
                                    Piece::Close => break,
                                    Piece::Word(w) => items.push(Value::String(w)),
                                    Piece::Comma => {}
                                    _ => return None,
                                }
                            }
                            if name.eq_ignore_ascii_case("series") {
                                no_series = items.is_empty();
                            }
                            Value::Array(items)
                        }
                        _ => return None,
                    };
                    o.insert(name.clone(), v);
                    last = Some(name);
                }
                match it.next()? {
                    Piece::Comma => {}
                    Piece::Close => break,
                    _ => return None,
                }
            }
            if it.next().is_some() {
                return None;
            }
        }
        Some(_) => return None,
    }
    let mut r = Render::from_json(&Value::Object(o))?;
    r.no_series = no_series && r.series.is_empty();
    Some(r)
}

/// The property `name`, also when the service spells it in another case (Azure Data Explorer
/// writes the properties in lower case).
fn get<'a>(o: &'a Map<String, Value>, name: &str) -> &'a Value {
    o.get(name).or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)).unwrap_or(&Value::Null)
}

/// A property that takes one of a few words: its value, or the text as written (trimmed) where
/// it is none of them.
fn prop<T: Keyword>(v: &Value) -> Prop<T> {
    let t = text(v)?;
    Some(T::parse(&t).ok_or_else(|| t.trim().to_string()))
}

/// The word a property that takes one of a few words is written with: its value's, or the text
/// it was written with where it is none of them.
pub(super) fn written<T: Keyword>(v: &Result<T, String>) -> &str {
    match v {
        Ok(v) => v.key(),
        Err(text) => text,
    }
}

/// A text property: a string that is not blank, or a number's digits.
fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A flag: `true`, or the text `true`, or a number other than zero.
fn flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => s.trim().eq_ignore_ascii_case("true"),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => false,
    }
}

/// A list of column names: an array of them, or the comma-separated text a query writes.
fn names(v: &Value) -> Vec<String> {
    let list: Vec<&str> = match v {
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        Value::String(s) => s.split(',').collect(),
        _ => Vec::new(),
    };
    list.into_iter().map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect()
}

/// A bound of the y axis: a number, also as text; `"NaN"`, which the service sends for a bound
/// the query does not set, and anything else that is no finite number is not set.
fn bound(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    f.filter(|f| f.is_finite())
}
