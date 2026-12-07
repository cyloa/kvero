//! Chunks: blocks of complete rows, each cell one tag byte plus its payload, with one offset per
//! cell. A driver builds them with [`ChunkBuilder`]; nothing is decoded until a cell is read.

use crate::value::Cell;

/// A chunk is handed on when it reaches this many rows…
pub const CHUNK_ROWS: usize = 512;
/// …or this many bytes of cells, whichever comes first.
pub const CHUNK_BYTES: usize = 1 << 20;

const TAG_NULL: u8 = 0;
const TAG_INT: u8 = 1;
const TAG_FLOAT: u8 = 2;
const TAG_BOOL: u8 = 3;
const TAG_TEXT: u8 = 4;
const TAG_BYTES: u8 = 5;

/// A block of complete rows, row-major. Built only by [`ChunkBuilder`], so its text cells are
/// valid UTF-8 by construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    cells: Vec<u8>,
    /// Start of every cell in `cells`, plus the end of the last one.
    offsets: Vec<u32>,
    columns: usize,
    rows: usize,
}

impl Chunk {
    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    /// The heap memory this chunk holds, for the result's memory budget.
    pub fn memory(&self) -> usize {
        self.cells.capacity() + self.offsets.capacity() * 4
    }

    /// The cell at (`row`, `col`) of this chunk. Panics when out of range, like slice indexing.
    pub fn cell(&self, row: usize, col: usize) -> Cell<'_> {
        assert!(row < self.rows && col < self.columns, "cell ({row}, {col}) outside the chunk");
        let i = row * self.columns + col;
        let start = self.offsets[i] as usize;
        let end = self.offsets[i + 1] as usize;
        let payload = &self.cells[start + 1..end];
        match self.cells[start] {
            TAG_INT => Cell::Int(i64::from_le_bytes(payload.try_into().expect("8-byte integer cell"))),
            TAG_FLOAT => Cell::Float(f64::from_le_bytes(payload.try_into().expect("8-byte float cell"))),
            TAG_BOOL => Cell::Bool(payload[0] != 0),
            // SAFETY: text cells are only written by `ChunkBuilder::push_text`, which takes a
            // `&str`, and `Chunk` has no other constructor and no mutable access to `cells`.
            TAG_TEXT => Cell::Text(unsafe { std::str::from_utf8_unchecked(payload) }),
            TAG_BYTES => Cell::Bytes(payload),
            _ => Cell::Null,
        }
    }
}

/// Builds chunks for a driver: push the cells of a row in column order, call
/// [`end_row`](ChunkBuilder::end_row), and hand on [`take`](ChunkBuilder::take) whenever
/// [`is_full`](ChunkBuilder::is_full) says so, and once more at the end.
#[derive(Debug)]
pub struct ChunkBuilder {
    columns: usize,
    cells: Vec<u8>,
    offsets: Vec<u32>,
    rows: usize,
    in_row: usize,
    row_limit: usize,
    byte_limit: usize,
}

impl ChunkBuilder {
    pub fn new(columns: usize) -> ChunkBuilder {
        ChunkBuilder::with_limits(columns, CHUNK_ROWS, CHUNK_BYTES)
    }

    /// A builder with other chunk limits, for tests that need many small chunks.
    pub fn with_limits(columns: usize, rows: usize, bytes: usize) -> ChunkBuilder {
        ChunkBuilder { columns, cells: Vec::new(), offsets: vec![0], rows: 0, in_row: 0, row_limit: rows.max(1), byte_limit: bytes.max(1) }
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    /// Complete rows waiting in the builder.
    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    /// The pending rows reached the row or byte limit of a chunk.
    pub fn is_full(&self) -> bool {
        self.rows >= self.row_limit || self.cells.len() >= self.byte_limit
    }

    fn begin(&mut self, tag: u8) -> bool {
        if self.in_row >= self.columns {
            debug_assert!(false, "more cells than the {} columns in a row", self.columns);
            return false;
        }
        self.cells.push(tag);
        true
    }

    fn end_cell(&mut self) {
        let end = u32::try_from(self.cells.len()).expect("a chunk stays far below 4 GiB");
        self.offsets.push(end);
        self.in_row += 1;
    }

    pub fn push_null(&mut self) {
        if self.begin(TAG_NULL) {
            self.end_cell();
        }
    }

    pub fn push_i64(&mut self, v: i64) {
        if self.begin(TAG_INT) {
            self.cells.extend_from_slice(&v.to_le_bytes());
            self.end_cell();
        }
    }

    pub fn push_f64(&mut self, v: f64) {
        if self.begin(TAG_FLOAT) {
            self.cells.extend_from_slice(&v.to_le_bytes());
            self.end_cell();
        }
    }

    pub fn push_bool(&mut self, v: bool) {
        if self.begin(TAG_BOOL) {
            self.cells.push(v as u8);
            self.end_cell();
        }
    }

    pub fn push_text(&mut self, v: &str) {
        if self.begin(TAG_TEXT) {
            self.cells.extend_from_slice(v.as_bytes());
            self.end_cell();
        }
    }

    pub fn push_bytes(&mut self, v: &[u8]) {
        if self.begin(TAG_BYTES) {
            self.cells.extend_from_slice(v);
            self.end_cell();
        }
    }

    pub fn push(&mut self, cell: Cell<'_>) {
        match cell {
            Cell::Null => self.push_null(),
            Cell::Int(v) => self.push_i64(v),
            Cell::Float(v) => self.push_f64(v),
            Cell::Bool(v) => self.push_bool(v),
            Cell::Text(v) => self.push_text(v),
            Cell::Bytes(v) => self.push_bytes(v),
        }
    }

    /// Ends the current row; missing trailing cells become NULL.
    pub fn end_row(&mut self) {
        debug_assert_eq!(self.in_row, self.columns, "row ended with too few cells");
        while self.in_row < self.columns {
            self.push_null();
        }
        self.in_row = 0;
        self.rows += 1;
    }

    /// The complete rows as a chunk, or `None` when there are none. Cells of an unfinished row
    /// stay in the builder.
    pub fn take(&mut self) -> Option<Chunk> {
        if self.rows == 0 {
            return None;
        }
        let complete = self.rows * self.columns;
        let boundary = self.offsets[complete] as usize;
        let rest_cells = self.cells.split_off(boundary);
        let rest_offsets: Vec<u32> = std::iter::once(0).chain(self.offsets[complete + 1..].iter().map(|o| o - boundary as u32)).collect();
        let mut cells = std::mem::replace(&mut self.cells, rest_cells);
        let mut offsets = std::mem::replace(&mut self.offsets, rest_offsets);
        offsets.truncate(complete + 1);
        cells.shrink_to_fit();
        offsets.shrink_to_fit();
        let rows = std::mem::take(&mut self.rows);
        Some(Chunk { cells, offsets, columns: self.columns, rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ColumnKind;
    use crate::result::ResultSet;
    use crate::result::testing::cols;

    #[test]
    fn cells_round_trip_through_chunks() {
        let row: [Cell; 6] = [Cell::Null, Cell::Int(-7), Cell::Float(2.5), Cell::Bool(true), Cell::Text("grüße"), Cell::Bytes(&[0xde, 0xad])];
        let mut b = ChunkBuilder::with_limits(6, 3, CHUNK_BYTES);
        let mut rs = ResultSet::new(cols(6, ColumnKind::Other));
        for _ in 0..10 {
            for c in row {
                b.push(c);
            }
            b.end_row();
            if b.is_full() {
                rs.push(b.take().unwrap());
            }
        }
        rs.push(b.take().unwrap());
        assert!(b.take().is_none());
        assert_eq!(rs.rows(), 10);
        assert_eq!(rs.chunks().len(), 4);
        assert!(rs.bytes() > 0);
        for r in 0..10 {
            for (c, want) in row.iter().enumerate() {
                assert_eq!(rs.cell(r, c), Some(*want), "row {r} col {c}");
            }
        }
        assert_eq!(rs.cell(10, 0), None);
        assert_eq!(rs.cell(0, 6), None);
    }

    #[test]
    fn chunks_close_at_the_byte_limit() {
        let mut b = ChunkBuilder::new(1);
        let big = "x".repeat(400 * 1024);
        for _ in 0..2 {
            b.push_text(&big);
            b.end_row();
            assert!(!b.is_full());
        }
        b.push_text(&big);
        b.end_row();
        assert!(b.is_full());
        assert_eq!(b.take().unwrap().rows(), 3);
    }

    #[test]
    fn take_keeps_an_unfinished_row() {
        let mut b = ChunkBuilder::new(2);
        b.push_i64(1);
        b.push_i64(2);
        b.end_row();
        b.push_text("half");
        let c = b.take().unwrap();
        assert_eq!(c.rows(), 1);
        b.push_text("done");
        b.end_row();
        let c2 = b.take().unwrap();
        assert_eq!(c2.cell(0, 0), Cell::Text("half"));
        assert_eq!(c2.cell(0, 1), Cell::Text("done"));
    }

    #[test]
    fn zero_column_results_count_rows() {
        let mut b = ChunkBuilder::new(0);
        b.end_row();
        b.end_row();
        let mut rs = ResultSet::new(Vec::new());
        rs.push(b.take().unwrap());
        assert_eq!(rs.rows(), 2);
    }
}
