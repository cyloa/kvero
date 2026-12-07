//! Which column is what: what each column of a result holds as the rules of the kinds see it
//! (times, numbers, text, `make-series` arrays), and the kind a result draws as without a choice.

use serde_json::Value;

use super::{Kind, text_ticks};
use crate::driver::{Column, ColumnKind};
use crate::result::ResultSet;
use crate::value::Cell;

/// What a column holds, as the rules of the kinds see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Time,
    Number,
    /// Text, which names series and categories.
    Text,
    /// JSON arrays, as `make-series` gives them, by what they hold.
    Array(Elements),
    /// Anything else (flags, uuids, intervals, bytes): categories at most.
    Other,
}

/// What a column of JSON arrays holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Elements {
    Times,
    Numbers,
    Other,
}

/// The kind of chart for a result whose query asks for none (F4 on a SQL result): a time chart
/// when a column holds times (or `make-series` arrays of them), a line chart when the first
/// column holds numbers, else a column chart. The same for any rows of it ([`classify`]).
pub fn default_kind(result: &ResultSet) -> Kind {
    default_for(&classes(result))
}

pub(super) fn default_for(classes: &[Class]) -> Kind {
    let make_series = classes.contains(&Class::Array(Elements::Times)) && classes.contains(&Class::Array(Elements::Numbers));
    if classes.contains(&Class::Time) || make_series {
        Kind::Time
    } else if classes.first() == Some(&Class::Number) {
        Kind::Line
    } else {
        Kind::Column
    }
}

pub(super) fn classes(result: &ResultSet) -> Vec<Class> {
    (0..result.columns().len()).map(|col| classify(result, col)).collect()
}

/// A column's class by its kind, and where the kind does not tell, by its first value in the
/// whole result that is not NULL: whether a JSON column holds arrays, and what a column of no
/// known type holds (SQLite's expressions, which have no declared type). The whole result, not
/// the rows drawn, so a filter that leaves none of them for a moment (typed letter by letter),
/// or only their NULLs, draws the same columns as x and y.
fn classify(result: &ResultSet, col: usize) -> Class {
    let kind = result.columns()[col].kind;
    match kind {
        ColumnKind::Date | ColumnKind::Timestamp | ColumnKind::TimestampTz => return Class::Time,
        k if k.is_numeric() => return Class::Number,
        ColumnKind::Text => return Class::Text,
        ColumnKind::Json | ColumnKind::Other => {}
        _ => return Class::Other,
    }
    let Some(first) = (0..result.rows()).map(|r| result.cell(r, col).unwrap_or(Cell::Null)).find(|c| !c.is_null()) else { return Class::Other };
    if let Cell::Text(t) = first
        && let Some(e) = elements(t)
    {
        return Class::Array(e);
    }
    match (kind, first) {
        (ColumnKind::Other, Cell::Int(_) | Cell::Float(_)) => Class::Number,
        (ColumnKind::Other, Cell::Text(_)) => Class::Text,
        _ => Class::Other,
    }
}

/// What the JSON array `text` holds, by its first element that is not null; None when `text` is
/// no array. An array of nulls alone holds numbers as far as a chart goes: a series of gaps.
fn elements(text: &str) -> Option<Elements> {
    let items = array(text)?;
    Some(match items.iter().find(|v| !v.is_null()) {
        None | Some(Value::Number(_)) => Elements::Numbers,
        Some(Value::String(s)) if text_ticks(s, true).is_some() => Elements::Times,
        Some(Value::String(s)) if s.trim().parse::<f64>().is_ok() => Elements::Numbers,
        Some(_) => Elements::Other,
    })
}

/// The elements of the JSON array `text`; None when it is no array.
pub(super) fn array(text: &str) -> Option<Vec<Value>> {
    if !text.trim_start().starts_with('[') {
        return None;
    }
    match serde_json::from_str(text) {
        Ok(Value::Array(items)) => Some(items),
        _ => None,
    }
}

/// What `column` holds, for an explanation.
pub(super) fn holds(column: &Column, class: Class) -> String {
    match class {
        Class::Time => "times".into(),
        Class::Number => "numbers".into(),
        Class::Text => "text".into(),
        Class::Array(_) => "arrays".into(),
        Class::Other if column.type_name.is_empty() => "values of no known type".into(),
        Class::Other => format!("{} values", column.type_name),
    }
}
