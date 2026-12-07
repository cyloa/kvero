//! Which columns a chart draws from: x, the values and the series, by the rules of its kind
//! and the columns the choice or the render hint names; the same rules for the chart's menu
//! ([`fits`]) and for the chart setup ([`roles`]), so the two never disagree with the chart.

use super::classify::{Class, Elements, classes, default_for, holds};
use super::{Choice, Kind, Render};
use crate::driver::Column;
use crate::result::ResultSet;

/// The columns named for x, y and series, the user's choice over the render hint's: by name, as
/// a query names them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Named {
    pub x: Option<String>,
    /// Empty: by the kind's rules.
    pub ys: Vec<String>,
    /// None: by the kind's rules; empty: no series column.
    pub series: Option<Vec<String>>,
}

impl Named {
    pub(super) fn of(choice: &Choice, hint: Option<&Render>) -> Named {
        let hint_series = hint.and_then(|r| if r.no_series { Some(Vec::new()) } else { Some(r.series.clone()).filter(|s| !s.is_empty()) });
        Named {
            x: choice.x_column.clone().or_else(|| hint.and_then(|r| r.x_column.clone())),
            ys: choice.y_columns.clone().unwrap_or_else(|| hint.map(|r| r.y_columns.clone()).unwrap_or_default()),
            series: choice.series.clone().or(hint_series),
        }
    }
}

/// For each kind of [`Kind::CHARTS`], whether it draws `result` with the columns `choice` and
/// the render hint name, else the sentence why not, as [`build`](super::build) says it: the
/// kinds the chart's menu greys out, and those the empty state offers instead. The kinds that
/// draw come first, the one drawn without a choice of kind (the hint's, else
/// [`default_kind`](super::default_kind)) first among them, then in the menu's order. Cheap: it
/// looks at the columns, not at the rows.
pub fn fits(result: &ResultSet, choice: &Choice) -> Vec<(Kind, Result<(), String>)> {
    let columns = result.columns();
    let classes = classes(result);
    let hint = result.render().map(|r| &**r);
    let named = Named::of(choice, hint);
    let first = hint.and_then(Render::kind).filter(|k| *k != Kind::Table).unwrap_or_else(|| default_for(&classes));
    let mut out: Vec<(Kind, Result<(), String>)> = Kind::CHARTS.into_iter().map(|k| (k, layout(k, columns, &classes, &named).map(|_| ()))).collect();
    out.sort_by_key(|(k, fit)| (fit.is_err(), *k != first));
    out
}

/// Which columns of a result can be x, a y or a series column of a chart of one kind, each
/// with the sentence why not where it cannot ([`roles`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roles {
    pub x: Vec<Result<(), String>>,
    pub y: Vec<Result<(), String>>,
    pub series: Vec<Result<(), String>>,
}

/// Per column of `result`, whether it can be x, a y or a series column of a `kind`, by what it
/// holds: the chart setup greys out the others, with the reason as their tooltip. Which column
/// is already taken for another role is the setup's to say.
pub fn roles(result: &ResultSet, kind: Kind) -> Roles {
    let columns = result.columns();
    let classes = classes(result);
    let mut roles = Roles { x: Vec::new(), y: Vec::new(), series: Vec::new() };
    for (column, &class) in columns.iter().zip(&classes) {
        let name = &column.name;
        let x = x_role(kind, column, class);
        // A y of scalar rows, or the arrays of a `make-series` result: which of the two the
        // chart draws depends on the other columns, so either will do here.
        let y = y_role(kind, false, column, class).or_else(|why| y_role(kind, true, column, class).map_err(|_| why));
        let series = match class {
            _ if kind == Kind::Pie => Err("A pie chart has no series: its slices are the values of x.".to_string()),
            Class::Array(_) => Err(format!("{name} holds arrays, which name no series.")),
            _ => Ok(()),
        };
        roles.x.push(x);
        roles.y.push(y);
        roles.series.push(series);
    }
    roles
}

/// The column named `name`: by its exact name, else in any case.
fn find_column(columns: &[Column], name: &str) -> Option<usize> {
    let name = name.trim();
    columns.iter().position(|c| c.name == name).or_else(|| columns.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
}

/// The columns a chart draws from.
pub(super) struct Layout {
    pub(super) x: usize,
    /// Whether x and the y columns hold arrays, each row a series (`make-series`).
    pub(super) arrays: bool,
    /// The columns whose values, joined, name a row's series.
    pub(super) series: Vec<usize>,
    pub(super) ys: Vec<usize>,
}

/// Which column is x, which are y and which name series, by the rules of `kind` and what the
/// choice or the render hint names.
pub(super) fn layout(kind: Kind, columns: &[Column], classes: &[Class], named: &Named) -> Result<Layout, String> {
    if columns.is_empty() {
        return Err("The result has no columns.".into());
    }
    let find = |names: &[String], property: &str| -> Result<Vec<usize>, String> {
        names.iter().map(|n| find_column(columns, n).ok_or_else(|| format!("The result has no column {}, which {property} names.", n.trim()))).collect()
    };
    let x_named = match &named.x {
        Some(n) => Some(find(std::slice::from_ref(n), "xColumn")?[0]),
        None => None,
    };
    let ys_named = find(&named.ys, "yColumns")?;
    let series_named = match &named.series {
        Some(s) => Some(find(s, "series")?),
        None => None,
    };
    let name = |i: usize| &columns[i].name;

    if kind == Kind::Pie {
        let x = x_named.unwrap_or(0);
        x_role(kind, &columns[x], classes[x])?;
        let size = match (ys_named.first(), x_named) {
            (Some(&y), _) => y,
            (None, None) if columns.len() > 1 => 1,
            (None, None) => return Err("The result has one column: a pie chart takes the slices' sizes from a second one.".into()),
            (None, Some(_)) => (0..columns.len())
                .find(|&i| i != x && classes[i] == Class::Number)
                .ok_or_else(|| format!("No column besides {} holds numbers for the slices' sizes.", name(x)))?,
        };
        y_role(kind, false, &columns[size], classes[size])?;
        return Ok(Layout { x, arrays: false, series: Vec::new(), ys: vec![size] });
    }

    // `make-series` gives x as an array of times and y as arrays of numbers, with no scalar
    // column of times: each row is a series. A query that only happens to include a list of
    // timestamps beside scalar y columns stays scalar.
    let has_array_y = if ys_named.is_empty() {
        classes.contains(&Class::Array(Elements::Numbers))
    } else {
        ys_named.iter().all(|&y| classes[y] == Class::Array(Elements::Numbers))
    };
    let array_x = match x_named {
        Some(x) => matches!(classes[x], Class::Array(_)).then_some(x),
        None if !classes.contains(&Class::Time) && has_array_y => classes.iter().position(|c| *c == Class::Array(Elements::Times)),
        None => None,
    };
    let x = match array_x.or(x_named) {
        Some(x) => {
            x_role(kind, &columns[x], classes[x])?;
            x
        }
        None => match kind {
            Kind::Time => {
                classes.iter().position(|c| *c == Class::Time).ok_or_else(|| "This result has no time column: a time chart draws over times.".to_string())?
            }
            Kind::Area | Kind::Scatter | Kind::Line => {
                if !matches!(classes[0], Class::Time | Class::Number) {
                    return Err(format!(
                        "{} takes x from the first column, {}, which holds {}: it needs numbers or times.",
                        kind.a_words_capital(),
                        name(0),
                        holds(&columns[0], classes[0])
                    ));
                }
                0
            }
            _ => 0,
        },
    };
    let arrays = array_x.is_some();

    let series = match series_named {
        // One text column names the series; further ones are ignored, as the portal does.
        None => (0..columns.len()).find(|&i| i != x && classes[i] == Class::Text && !ys_named.contains(&i)).into_iter().collect(),
        Some(s) => s,
    };
    let ys: Vec<usize> = if ys_named.is_empty() {
        (0..columns.len()).filter(|&i| i != x && !series.contains(&i) && y_role(kind, arrays, &columns[i], classes[i]).is_ok()).collect()
    } else {
        for &y in &ys_named {
            y_role(kind, arrays, &columns[y], classes[y])?;
        }
        ys_named
    };
    if ys.is_empty() {
        let what = if arrays { "arrays of numbers" } else { "numbers" };
        return Err(format!("No column besides {} holds {what}.", name(x)));
    }
    Ok(Layout { x, arrays, series, ys })
}

/// Whether `column`, of `class`, can be x of a `kind`, else the sentence why not: the one rule
/// the chart ([`layout`], for a column named for x) and the chart setup ([`roles`]) both follow.
/// A time chart needs times, line, area and scatter charts numbers or times, the others take
/// anything; of `make-series` arrays, a time chart takes those of times, the charts with axes
/// but a table those of numbers or times, and a pie none, its slices being values.
fn x_role(kind: Kind, column: &Column, class: Class) -> Result<(), String> {
    let name = &column.name;
    match class {
        Class::Array(e) => match (kind, e) {
            (Kind::Time, Elements::Times) | (Kind::Area | Kind::Scatter | Kind::Line | Kind::Column | Kind::Bar, Elements::Times | Elements::Numbers) => Ok(()),
            (Kind::Time, _) => Err(format!("A time chart needs times along x, and {name} holds arrays of something else.")),
            (Kind::Pie, _) => Err(format!("A pie chart names its slices by values, and {name} holds arrays.")),
            _ => Err(format!("{name} holds arrays of neither numbers nor times.")),
        },
        _ => {
            let (fits, wants) = match kind {
                Kind::Time => (class == Class::Time, "times"),
                Kind::Area | Kind::Scatter | Kind::Line => (matches!(class, Class::Time | Class::Number), "numbers or times"),
                _ => (true, ""),
            };
            if fits { Ok(()) } else { Err(format!("{} needs {wants} along x, and {name} holds {}.", kind.a_words_capital(), holds(column, class))) }
        }
    }
}

/// Whether `column`, of `class`, can be a y of a `kind`, else the sentence why not: numbers,
/// or with `arrays` (a `make-series` result, a series per row) arrays of numbers; a pie's sizes
/// are numbers whatever the other columns hold. The one rule of [`layout`] and [`roles`].
fn y_role(kind: Kind, arrays: bool, column: &Column, class: Class) -> Result<(), String> {
    let (fits, wants) = match (kind, arrays) {
        (Kind::Pie, _) => (class == Class::Number, "numbers for the slices' sizes"),
        (_, true) => (class == Class::Array(Elements::Numbers), "arrays of numbers"),
        (_, false) => (class == Class::Number, "numbers"),
    };
    if fits { Ok(()) } else { Err(format!("{} holds {}, not {wants}.", column.name, holds(column, class))) }
}
