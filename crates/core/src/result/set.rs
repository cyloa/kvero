//! One result set: its columns and the chunks received so far, and where it is in its life.

use std::sync::Arc;

use super::Chunk;
use super::chart::Render;
use crate::driver::{Column, FromSchema};
use crate::value::{Cell, write_display};

/// Where a result is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultState {
    /// Rows are arriving.
    Loading,
    /// The driver stopped reading at a page boundary; scrolling near the end fetches more.
    Paused,
    /// Every row is here.
    Complete,
    /// The result ended early (memory budget, cancel, or an error) and cannot load more. It can
    /// be sorted and filtered, but the UI must say the rows are not all there.
    Truncated,
}

/// One result set: its columns and the chunks received so far.
#[derive(Clone, Debug)]
pub struct ResultSet {
    columns: Vec<Column>,
    chunks: Vec<Arc<Chunk>>,
    /// The global row index of each chunk's first row.
    starts: Vec<u64>,
    rows: u64,
    bytes: u64,
    state: ResultState,
    /// How the query asks for the result to be drawn (KQL's `render`), shared by the clones the
    /// UI and a pin take.
    render: Option<Arc<Render>>,
}

impl ResultSet {
    pub fn new(columns: Vec<Column>) -> ResultSet {
        ResultSet { columns, chunks: Vec::new(), starts: Vec::new(), rows: 0, bytes: 0, state: ResultState::Loading, render: None }
    }

    /// The chart the query asks for, if it asks for one ([`Render`]): a driver attaches it
    /// ([`ResultSet::set_render`]), and the results pane opens the result as that chart.
    pub fn render(&self) -> Option<&Arc<Render>> {
        self.render.as_ref()
    }

    pub fn set_render(&mut self, render: Option<Arc<Render>>) {
        self.render = render;
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Takes what the schema says of the columns, one per column, which comes after the result
    /// began ([`Column::schema_source`]): their orders and the names of their types; None keeps
    /// a column as it is. The columns whose order or type name changed, none when `found` does
    /// not have one for each column.
    pub fn use_from_schema(&mut self, found: &[FromSchema]) -> Vec<usize> {
        if found.len() != self.columns.len() {
            return Vec::new();
        }
        let mut changed = Vec::new();
        for (i, (c, f)) in self.columns.iter_mut().zip(found).enumerate() {
            let order = f.order.is_some() && c.order != f.order;
            let name = f.type_name.as_ref().is_some_and(|n| *n != c.type_name);
            if order {
                c.order = f.order.clone();
            }
            if let Some(n) = f.type_name.as_ref().filter(|_| name) {
                c.type_name = n.clone();
            }
            if order || name {
                changed.push(i);
            }
        }
        changed
    }

    pub fn chunks(&self) -> &[Arc<Chunk>] {
        &self.chunks
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Heap memory held by the chunks, for the memory budget.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn state(&self) -> ResultState {
        self.state
    }

    pub fn set_state(&mut self, state: ResultState) {
        self.state = state;
    }

    /// Sorting and filtering need every row that will ever arrive.
    pub fn is_settled(&self) -> bool {
        matches!(self.state, ResultState::Complete | ResultState::Truncated)
    }

    pub fn push(&mut self, chunk: Chunk) {
        self.push_shared(Arc::new(chunk));
    }

    /// Appends a chunk that is also held elsewhere. Empty chunks are dropped.
    pub fn push_shared(&mut self, chunk: Arc<Chunk>) {
        debug_assert_eq!(chunk.columns(), self.columns.len(), "chunk does not match the columns");
        if chunk.rows() == 0 {
            return;
        }
        self.starts.push(self.rows);
        self.rows += chunk.rows() as u64;
        self.bytes += chunk.memory() as u64;
        self.chunks.push(chunk);
    }

    /// The chunk holding `row` and the row's index inside it.
    pub fn locate(&self, row: u64) -> Option<(&Chunk, usize)> {
        if row >= self.rows {
            return None;
        }
        let i = self.starts.partition_point(|&s| s <= row) - 1;
        Some((&self.chunks[i], (row - self.starts[i]) as usize))
    }

    /// The cell at (`row`, `col`); `None` outside the loaded rows or columns.
    pub fn cell(&self, row: u64, col: usize) -> Option<Cell<'_>> {
        if col >= self.columns.len() {
            return None;
        }
        self.locate(row).map(|(c, r)| c.cell(r, col))
    }

    /// Writes the cell's one-line grid text into `out` (cleared first), cut to about
    /// `max_bytes`. Returns whether it was cut. See [`write_display`].
    pub fn display(&self, row: u64, col: usize, out: &mut String, max_bytes: usize) -> bool {
        out.clear();
        match self.cell(row, col) {
            Some(cell) => write_display(cell, out, max_bytes),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::ColumnKind;
    use crate::result::testing::one_column;
    use crate::value::{Cell, write_display};

    #[test]
    fn display_formats_and_cuts() {
        let cases: &[(Cell, usize, &str, bool)] = &[
            (Cell::Null, 512, "NULL", false),
            (Cell::Int(42), 512, "42", false),
            (Cell::Float(0.1), 512, "0.1", false),
            (Cell::Float(1.0), 512, "1", false),
            (Cell::Float(1e300), 512, "1e300", false),
            (Cell::Float(f64::NEG_INFINITY), 512, "-Infinity", false),
            (Cell::Bool(false), 512, "false", false),
            (Cell::Text("a\r\nb\nc\td"), 512, "a⏎b⏎c d", false),
            (Cell::Text("abcdef"), 4, "abcd…", true),
            (Cell::Text("ääää"), 5, "ää…", true),
            (Cell::Bytes(&[1, 0xab]), 512, "0x01AB", false),
            (Cell::Bytes(&[1, 2, 3, 4]), 6, "0x0102…", true),
        ];
        for (cell, max, want, cut) in cases {
            let mut s = String::from("old");
            s.clear();
            assert_eq!(write_display(*cell, &mut s, *max), *cut, "{cell:?}");
            assert_eq!(s, *want, "{cell:?}");
        }
        let rs = one_column(ColumnKind::Text, &[Cell::Text("hello")], 512);
        let mut s = String::from("stale");
        assert!(!rs.display(0, 0, &mut s, 512));
        assert_eq!(s, "hello");
    }
}
