//! The chunked result store (PLAN section 6).
//!
//! Rows arrive from a driver as [`Chunk`]s: up to 512 rows or 1 MiB of cells, each cell one tag
//! byte plus its payload, with one offset per cell. A [`ResultSet`] keeps them as `Arc<Chunk>`,
//! so the UI thread, a pin and an export can share them without copying, and a cell is found
//! by a binary search over chunk starts plus two offset reads. Nothing is decoded until a cell
//! is drawn.
//!
//! The parts: [`chunk`](Chunk) holds the rows, [`set`](ResultSet) one result set and where it is
//! in its life, [`view`] a sorted and filtered view of a settled one, and [`chart`] what a chart
//! of one draws. What a cell holds and how values compare is [`crate::value`]'s: its
//! [`Cell`](crate::value::Cell) and text writers are named there only.

pub mod chart;
mod chunk;
mod set;
pub mod view;

pub use self::chunk::{CHUNK_BYTES, CHUNK_ROWS, Chunk, ChunkBuilder};
pub use self::set::{ResultSet, ResultState};

/// Results built by hand for the store's tests.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::driver::{Column, ColumnKind};
    use crate::value::Cell;

    pub fn cols(n: usize, kind: ColumnKind) -> Vec<Column> {
        (0..n).map(|i| Column::new(format!("c{i}"), "t", kind)).collect()
    }

    /// A complete one-column result from `cells`, in chunks of `per_chunk` rows.
    pub fn one_column(kind: ColumnKind, cells: &[Cell], per_chunk: usize) -> ResultSet {
        let mut rs = ResultSet::new(cols(1, kind));
        let mut b = ChunkBuilder::with_limits(1, per_chunk, CHUNK_BYTES);
        for c in cells {
            b.push(*c);
            b.end_row();
            if b.is_full() {
                rs.push(b.take().unwrap());
            }
        }
        if let Some(c) = b.take() {
            rs.push(c);
        }
        rs.set_state(ResultState::Complete);
        rs
    }
}
