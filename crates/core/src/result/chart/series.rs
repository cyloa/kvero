//! Rows into series: the points of each series as the rows give them (a series per value of
//! the series columns and y column, or per row of `make-series` arrays), the categories of a
//! text x, points at one x combined, categories put in order.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::Value;

use super::classify::{Class, Elements, array};
use super::kinds::Acc;
use super::layout::Layout;
use super::{Combine, Kind, Order, Point, Resolved, Series, XKind, text_ticks, time_ticks};
use crate::driver::{Column, ColumnKind};
use crate::result::ResultSet;
use crate::value::{self, Cell, Number, write_plain};

/// What the rows of a chart give: its series with their points, the categories of a text x,
/// the ticks every time counts from, and how many rows had no x.
pub(super) struct Drawn {
    pub(super) series: Vec<Series>,
    pub(super) categories: Vec<String>,
    /// The ticks of the earliest point of a time x, 0 for another x.
    pub(super) time_base: i64,
    /// An x comes more than once within a series, before combining.
    pub(super) x_repeats: bool,
    pub(super) skipped: usize,
}

/// The points the rows `rows` of `result` give, drawn as `r` resolved them: grouped into series,
/// the points of one series at one x combined, the categories of a text x put in order, the
/// points of lines and areas sorted by x, and summed into running totals.
pub(super) fn draw(result: &ResultSet, rows: &[u32], r: &Resolved, classes: &[Class]) -> Drawn {
    let columns = result.columns();
    let layout = &r.layout;
    let mut grouped = Grouped::default();
    if layout.arrays {
        grouped.arrays(result, rows, layout, columns, classes[layout.x]);
    } else {
        // A pie's slices are categories whatever x holds.
        let x_class = if r.kind == Kind::Pie { Class::Text } else { classes[layout.x] };
        grouped.rows(result, rows, layout, columns, x_class);
    }
    let x_repeats = !layout.arrays && grouped.series.iter().any(|s| repeats(&s.points));
    if x_repeats && let Some(how) = r.combine {
        for s in &mut grouped.series {
            s.points = combined(std::mem::take(&mut s.points), how);
        }
    }
    if r.x_kind == XKind::Text && r.order != Order::Query {
        grouped.order(r.order);
    }
    for s in &mut grouped.series {
        if r.sort {
            s.points.sort_by(|a, b| a.x.compare(b.x));
        }
        if r.accumulate {
            // Running totals in the order drawn; a NULL adds nothing and stays a gap.
            let mut total = 0.0;
            for p in &mut s.points {
                if let Some(y) = p.y {
                    total += y;
                    p.y = total.is_finite().then_some(total);
                }
            }
        }
    }
    let time_base = grouped.series.iter().flat_map(|s| &s.points).filter_map(|p| if let RawX::Ticks(t) = p.x { Some(t) } else { None }).min().unwrap_or(0);
    let series = grouped
        .series
        .into_iter()
        .map(|s| Series {
            name: s.name,
            y_column: s.y_column,
            values: s.values,
            points: s.points.into_iter().map(|p| Point { x: p.x.offset(time_base), y: p.y, row: p.row }).collect(),
        })
        .collect();
    Drawn { series, categories: grouped.categories, time_base, x_repeats, skipped: grouped.skipped }
}

/// The rows to draw in the result's order, which is the order of a query's `order by`; rows
/// beyond the result's are dropped.
pub(super) fn rows_in_order<'a>(result: &ResultSet, rows: Option<&'a [u32]>) -> Cow<'a, [u32]> {
    let n = result.rows();
    match rows {
        None => Cow::Owned((0..u32::try_from(n).unwrap_or(u32::MAX)).collect()),
        Some(r) if r.is_sorted() && r.last().is_none_or(|&l| u64::from(l) < n) => Cow::Borrowed(r),
        Some(r) => {
            let mut v: Vec<u32> = r.iter().copied().filter(|&i| u64::from(i) < n).collect();
            v.sort_unstable();
            v.dedup();
            Cow::Owned(v)
        }
    }
}

fn cell(result: &ResultSet, row: u32, col: usize) -> Cell<'_> {
    result.cell(u64::from(row), col).unwrap_or(Cell::Null)
}

/// Where a point is on x, before a time is made an offset from the chart's base.
#[derive(Clone, Copy, Debug)]
enum RawX {
    Ticks(i64),
    Number(f64),
    Category(u32),
}

impl RawX {
    /// Points of one series have x of one form.
    fn compare(self, other: RawX) -> Ordering {
        match (self, other) {
            (RawX::Ticks(a), RawX::Ticks(b)) => a.cmp(&b),
            (RawX::Number(a), RawX::Number(b)) => a.total_cmp(&b),
            (RawX::Category(a), RawX::Category(b)) => a.cmp(&b),
            _ => Ordering::Equal,
        }
    }

    fn offset(self, base: i64) -> f64 {
        match self {
            RawX::Ticks(t) => (i128::from(t) - i128::from(base)) as f64,
            RawX::Number(f) => f,
            RawX::Category(c) => f64::from(c),
        }
    }
}

struct RawPoint {
    x: RawX,
    y: Option<f64>,
    row: u32,
}

struct RawSeries {
    name: String,
    y_column: usize,
    values: Vec<String>,
    points: Vec<RawPoint>,
}

/// The series as the rows give them, the categories of a text x, and how many rows had no x.
#[derive(Default)]
struct Grouped {
    series: Vec<RawSeries>,
    categories: Vec<String>,
    /// The index of each category by its value ([`key_of`]).
    category_index: HashMap<String, u32>,
    skipped: usize,
}

impl Grouped {
    /// The index of the category of `cell`'s value, a new one at the end the first time, named
    /// by its [`label`]. `key` and `text` are room to work in.
    fn category(&mut self, cell: Cell<'_>, key: &mut String, text: &mut String) -> u32 {
        key.clear();
        key_of(cell, key, text);
        if let Some(&i) = self.category_index.get(key.as_str()) {
            return i;
        }
        let i = self.categories.len() as u32;
        self.categories.push(text.clone());
        self.category_index.insert(key.clone(), i);
        i
    }

    /// A row a point of each y column: the series are the distinct values of the series
    /// columns in the order they first appear, each with a series per y column.
    fn rows(&mut self, result: &ResultSet, rows: &[u32], layout: &Layout, columns: &[Column], x_class: Class) {
        let x_kind = columns[layout.x].kind;
        let mut groups: HashMap<String, usize> = HashMap::new();
        let mut names: Vec<(String, Vec<String>)> = Vec::new();
        let mut points: Vec<Vec<RawPoint>> = Vec::new();
        let (mut key, mut name, mut text) = (String::new(), String::new(), String::new());
        for &row in rows {
            let c = cell(result, row, layout.x);
            let x = match x_class {
                Class::Time => time_ticks(x_kind, c).map(RawX::Ticks),
                Class::Number => number(x_kind, c).map(RawX::Number),
                _ => Some(RawX::Category(self.category(c, &mut key, &mut text))),
            };
            let Some(x) = x else {
                self.skipped += 1;
                continue;
            };
            series_key(result, row, &layout.series, &mut key, &mut name, &mut text);
            let g = match groups.get(key.as_str()) {
                Some(&g) => g,
                None => {
                    groups.insert(key.clone(), names.len());
                    names.push((name.clone(), series_values(result, row, &layout.series)));
                    points.extend(layout.ys.iter().map(|_| Vec::new()));
                    names.len() - 1
                }
            };
            for (i, &y) in layout.ys.iter().enumerate() {
                points[g * layout.ys.len() + i].push(RawPoint { x, y: number(columns[y].kind, cell(result, row, y)), row });
            }
        }
        let mut points = points.into_iter();
        for (group, values) in &names {
            for &y in &layout.ys {
                let name = series_name(group, &layout.series, &layout.ys, &columns[y].name);
                self.series.push(RawSeries { name, y_column: y, values: values.clone(), points: points.next().unwrap_or_default() });
            }
        }
    }

    /// `make-series`: each row a series per y column, named by its series columns, its points
    /// zipped from the arrays of x and of y. An x that is no time or number is no point; a y
    /// array shorter than x's leaves gaps.
    fn arrays(&mut self, result: &ResultSet, rows: &[u32], layout: &Layout, columns: &[Column], x_class: Class) {
        let (mut key, mut name, mut text) = (String::new(), String::new(), String::new());
        for &row in rows {
            let Some(xs) = text_of(cell(result, row, layout.x)).and_then(array) else {
                self.skipped += 1;
                continue;
            };
            let xs: Vec<Option<RawX>> = xs
                .iter()
                .map(|v| match (x_class, v) {
                    (Class::Array(Elements::Times), Value::String(s)) => text_ticks(s, true).map(RawX::Ticks),
                    (Class::Array(Elements::Numbers), v) => json_number(v).map(RawX::Number),
                    _ => None,
                })
                .collect();
            series_key(result, row, &layout.series, &mut key, &mut name, &mut text);
            for &y in &layout.ys {
                let ys: Vec<Option<f64>> = text_of(cell(result, row, y)).and_then(array).unwrap_or_default().iter().map(json_number).collect();
                let points = xs.iter().enumerate().filter_map(|(i, x)| x.map(|x| RawPoint { x, y: ys.get(i).copied().flatten(), row })).collect();
                let name = series_name(&name, &layout.series, &layout.ys, &columns[y].name);
                self.series.push(RawSeries { name, y_column: y, values: series_values(result, row, &layout.series), points });
            }
        }
    }

    /// Puts the categories in `order` by their totals over every series (ties as they came),
    /// and the points of each series in the order of their categories.
    fn order(&mut self, order: Order) {
        let mut totals = vec![0.0; self.categories.len()];
        for p in self.series.iter().flat_map(|s| &s.points) {
            if let (RawX::Category(c), Some(y)) = (p.x, p.y) {
                totals[c as usize] += y;
            }
        }
        let mut by: Vec<u32> = (0..self.categories.len() as u32).collect();
        match order {
            Order::Query => return,
            Order::ValueDesc => by.sort_by(|&a, &b| totals[b as usize].total_cmp(&totals[a as usize])),
            Order::ValueAsc => by.sort_by(|&a, &b| totals[a as usize].total_cmp(&totals[b as usize])),
        }
        let mut place = vec![0u32; by.len()];
        for (new, &old) in by.iter().enumerate() {
            place[old as usize] = new as u32;
        }
        let mut old: Vec<Option<String>> = std::mem::take(&mut self.categories).into_iter().map(Some).collect();
        self.categories = by.iter().map(|&c| old[c as usize].take().unwrap_or_default()).collect();
        for i in self.category_index.values_mut() {
            *i = place[*i as usize];
        }
        for s in &mut self.series {
            for p in &mut s.points {
                if let RawX::Category(c) = p.x {
                    p.x = RawX::Category(place[c as usize]);
                }
            }
            s.points.sort_by(|a, b| a.x.compare(b.x));
        }
    }
}

/// What tells the x of a point from another within one series: the ticks, the number's bits
/// (-0 as 0), the category.
fn x_key(x: RawX) -> u64 {
    match x {
        RawX::Ticks(t) => t as u64,
        RawX::Number(f) => (if f == 0.0 { 0.0 } else { f }).to_bits(),
        RawX::Category(c) => u64::from(c),
    }
}

/// Whether an x comes more than once among `points`.
fn repeats(points: &[RawPoint]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(points.len());
    points.iter().any(|p| !seen.insert(x_key(p.x)))
}

/// `points` with those at one x combined into one, `how` says how, in the order each x first
/// came and with the row of its first point.
fn combined(points: Vec<RawPoint>, how: Combine) -> Vec<RawPoint> {
    let mut at: HashMap<u64, usize> = HashMap::with_capacity(points.len());
    let mut groups: Vec<(RawPoint, Acc)> = Vec::new();
    for p in points {
        let i = *at.entry(x_key(p.x)).or_insert_with(|| {
            groups.push((RawPoint { x: p.x, y: None, row: p.row }, Acc::new()));
            groups.len() - 1
        });
        groups[i].1.add(p.y);
    }
    groups
        .into_iter()
        .map(|(mut p, acc)| {
            p.y = how.value(&acc);
            p
        })
        .collect()
}

/// The text a cell names a category or a series with: as copied, NULL as the grid shows it.
fn label(cell: Cell<'_>, out: &mut String) {
    match cell {
        Cell::Null => out.push_str("NULL"),
        c => write_plain(c, out),
    }
}

/// Appends `cell`'s value to `key` so that no two values come out alike: a mark of its type,
/// the length of its [`label`], the label, which is left in `text`. Labels alone would make one
/// of a NULL and the text `NULL`, and of the values `a, b` and `c` and the values `a` and `b, c`,
/// once joined.
fn key_of(cell: Cell<'_>, key: &mut String, text: &mut String) {
    let cell = match cell {
        Cell::Float(v) if v == 0.0 && v.is_sign_negative() => Cell::Float(0.0),
        c => c,
    };
    let mark = match cell {
        Cell::Null => 'n',
        Cell::Int(_) => 'i',
        Cell::Float(_) => 'f',
        Cell::Bool(_) => 'b',
        Cell::Text(_) => 't',
        Cell::Bytes(_) => 'x',
    };
    text.clear();
    label(cell, text);
    let _ = write!(key, "{mark}{}:", text.len());
    key.push_str(text);
}

/// The values of the series columns of `row`: into `key` as one value per column
/// ([`key_of`]), which groups the rows, and into `name` their labels joined, for the legend.
/// Both are cleared first; `text` is room to work in.
fn series_key(result: &ResultSet, row: u32, columns: &[usize], key: &mut String, name: &mut String, text: &mut String) {
    key.clear();
    name.clear();
    for (i, &c) in columns.iter().enumerate() {
        key_of(cell(result, row, c), key, text);
        if i > 0 {
            name.push_str(", ");
        }
        name.push_str(text);
    }
}

/// The labels of the values of the series columns `columns` of `row`, one per column.
fn series_values(result: &ResultSet, row: u32, columns: &[usize]) -> Vec<String> {
    columns
        .iter()
        .map(|&c| {
            let mut text = String::new();
            label(cell(result, row, c), &mut text);
            text
        })
        .collect()
}

/// A series' legend text: its series columns' values, the y column's name when there are no
/// series columns, both when there are several y columns.
fn series_name(group: &str, series: &[usize], ys: &[usize], y_name: &str) -> String {
    match (series.is_empty(), ys.len()) {
        (true, _) => y_name.to_string(),
        (false, 1) => group.to_string(),
        (false, _) => format!("{group}: {y_name}"),
    }
}

/// A cell of a `kind` column as a number to draw ([`value::number`]): None for what is no number
/// and for NaN and the infinities, which have no place on an axis.
fn number(kind: ColumnKind, cell: Cell<'_>) -> Option<f64> {
    let f = match value::number(kind, cell)? {
        Number::Int(i) => i as f64,
        Number::Float(f) => f,
        Number::Decimal(d) => d.text().parse::<f64>().ok()?,
    };
    f.is_finite().then_some(f)
}

/// An element of a JSON array as a number to draw: a number, or one as text (KQL writes NaN
/// as `"NaN"`), finite.
fn json_number(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    f.filter(|f| f.is_finite())
}

fn text_of(cell: Cell<'_>) -> Option<&str> {
    if let Cell::Text(t) = cell { Some(t) } else { None }
}
