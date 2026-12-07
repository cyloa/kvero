//! The columns a KQL query has at each point of its pipes, followed operator by operator
//! (PLAN-APPINSIGHTS section 6, "Completion through the pipes", A5): from the source table's
//! columns, which the schema cache holds, through `project`, `extend`, `summarize`, `join` and the
//! rest, to the columns completion offers after the last `|`.
//!
//! The names KQL gives a column the query does not name are followed too, as the server makes
//! them (checked against Kustainer, section 10): a column alone keeps its name, `bin(timestamp,
//! 1h)` and `tostring(x)` take their first argument's, `count()` is `count_`, `avg(x)` is
//! `avg_x`, `strlen(x)` is `strlen_x`, `d.a` on a `dynamic` column is `d_a`, and anything else is
//! `Column1`, `Column2` …; a name given twice gets a number (`Name1`), as a right-side column of
//! a `join` does.
//!
//! Only what the tokens say is read; nothing is rejected. The statements, `let`s, operator
//! options and `join`'s right side are read as the MCP client's gate reads them
//! ([`super::syntax`]), names as the server reads them ([`super::names`]). An operator this
//! module does not know keeps the columns as they are, and a source it cannot see into (a saved
//! function, a table whose columns are still loading) gives no columns; an option the gate
//! could not read either leaves the columns after it unknown. Either way the shape is marked not
//! exact, so completion offers too much or too little only where it cannot know better, and the
//! Kustainer test checks only exact shapes.
//!
//! [`eval`] follows statements, `let`s and sources, [`operators`] each operator, [`expr`] the
//! names and types of expressions, from the tables in [`naming`]; [`columns`] keeps the columns
//! on the way.

use std::sync::Arc;

use super::code::CodeBuf;

mod columns;
mod eval;
mod expr;
mod naming;
mod operators;
#[cfg(test)]
pub(super) mod tests;

pub(super) use columns::Columns;
pub use columns::{Column, Shape};
pub(super) use eval::Eval;

/// What the catalog knows of a table's columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableColumns {
    Known(Vec<Column>),
    /// The table list or the table's columns are not loaded yet: the caller loads them, and
    /// completion is asked again when they arrive.
    Pending,
    /// No table of the target has this name (a saved function, a name the query made up).
    NotATable,
}

/// The tables of the target as far as they are loaded: the schema cache, seen from KQL.
pub trait Catalog {
    /// The columns of the table named exactly `name`: KQL names are case sensitive.
    fn columns(&self, name: &str) -> TableColumns;
    /// The names of the tables, for a `union` with wildcards (`union App*`); none while the
    /// table list is not loaded.
    fn table_names(&self) -> Option<Vec<String>>;
    /// [`Catalog::columns`], shared rather than copied where they are known: a catalog that
    /// keeps its tables' columns as KQL reads them gives them without making them again, which
    /// a `union *` over hundreds of tables would on every keystroke. What it does not know
    /// comes back as `columns` gives it.
    fn known_columns(&self, name: &str) -> Result<Arc<[Column]>, TableColumns> {
        match self.columns(name) {
            TableColumns::Known(cols) => Ok(cols.into()),
            other => Err(other),
        }
    }
    /// The names of the target's saved functions and views, with their case, for the MCP
    /// client's check, which refuses a text that writes one (`assist::check::kql_tables`);
    /// `None` while they are not loaded, and from a catalog that does not load them, so that
    /// the check waits rather than takes there to be none.
    fn function_names(&self) -> Option<Vec<String>> {
        None
    }
}

/// The columns the tabular statement of `block` gives (the last one, after its `let`s), as
/// [`Catalog`] knows the tables. What it had to wait for is left out, and the shape then is
/// not exact; so it is for text whose brackets do not pair up, which the server would not
/// take.
pub fn block_shape(block: &str, catalog: &dyn Catalog) -> Shape {
    let buf = CodeBuf::new(block);
    let code = buf.code();
    let mut eval = Eval::new(catalog);
    let Some(mut shape) = eval.statements(code).map(Shape::from) else { return Shape::default() };
    shape.exact &= code.balanced();
    shape
}
