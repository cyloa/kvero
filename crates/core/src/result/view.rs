//! A view of a settled result: its rows sorted by a column and filtered by what is typed, as the
//! grid shows them (PLAN section 5, "Results grid").
//!
//! [`build`] makes a [`View`] from a [`ViewSpec`]. It reuses what an earlier view of the same
//! result did: the sorted order when the sort is the same, and the rows the earlier filter
//! matched when the new filter can only match fewer of them (typed on from `ab` to `abc`). That
//! shortcut holds because a match has one meaning (`Contains`, the matcher), so it is taken here,
//! next to it, and nowhere else.
//!
//! The sort is a stable merge sort that can be stopped: a large result is viewed on a thread, and
//! a newer sort, a closed tab or a new run tells [`build`] the view is no longer wanted.

use std::cmp::Ordering;
use std::sync::Arc;

use super::ResultSet;
use crate::collate::Collate;
use crate::driver::{Column, ColumnKind, TextRules};
use crate::value::{self, Cell, write_plain};

/// What a view shows: the rows sorted by a column, and of them those where a cell contains a
/// text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewSpec {
    /// The column sorted by, and whether descending; None for the result's own order.
    pub sort: Option<(usize, bool)>,
    /// Rows where any cell contains it, ignoring case; empty for every row.
    pub filter: String,
}

impl ViewSpec {
    /// Neither sorted nor filtered: every row in the result's order.
    pub fn is_empty(&self) -> bool {
        self.sort.is_none() && self.filter.is_empty()
    }
}

/// A view of a result: which result row each display row shows, and the spec it was made for.
/// The default view shows every row in the result's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    spec: ViewSpec,
    /// The sort's order alone, which the next view with this sort and another filter starts from.
    sorted: Option<Arc<[u32]>>,
    /// Display row to result row; None for every row in the result's order.
    order: Option<Arc<[u32]>>,
}

impl View {
    /// What the view was made for.
    pub fn spec(&self) -> &ViewSpec {
        &self.spec
    }

    /// Display row to result row, or None when the view shows every row in the result's order.
    pub fn order(&self) -> Option<&[u32]> {
        self.order.as_deref()
    }
}

/// Why [`build`] made no view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoView {
    /// More rows can still come (the result is loading or paused), and sorting and filtering
    /// need every row that will ever arrive.
    Unsettled,
    /// The sort's column is not one of the result's.
    NoColumn,
    /// The stop check said the view is no longer wanted.
    Cancelled,
}

/// Rows a cancellable sort or filter handles between two asks of its stop check: a few
/// milliseconds of work.
pub const SORT_RUN: usize = 16_384;

/// The view of `set` that `spec` asks for. `previous` is an earlier view of the same result,
/// whose work is reused where it holds (see the module); it is never a view of another result.
/// The view shows every row in the result's order when `spec` asks for neither a sort nor a
/// filter, also while the result loads. The work gives up once `cancelled` says the view is no
/// longer wanted, asking it every [`SORT_RUN`] rows.
pub fn build(set: &ResultSet, spec: &ViewSpec, previous: Option<&View>, cancelled: &dyn Fn() -> bool) -> Result<View, NoView> {
    if spec.is_empty() {
        return Ok(View::default());
    }
    if !set.is_settled() {
        return Err(NoView::Unsettled);
    }
    // An earlier view with the same sort: its sorted order is this one's, and the rows its
    // filter matched may be where this filter starts.
    let earlier = previous.filter(|p| p.spec.sort == spec.sort);
    let sorted: Option<Arc<[u32]>> = match (spec.sort, earlier.and_then(|p| p.sorted.clone())) {
        (None, _) => None,
        (Some(_), Some(kept)) => Some(kept),
        (Some((col, descending)), None) => Some(sort_rows(set, col, descending, cancelled)?.into()),
    };
    let order = if spec.filter.is_empty() {
        sorted.clone()
    } else {
        let matcher = Contains::new(&spec.filter);
        // Typed on: only the rows the earlier filter matched can match this one.
        let narrowed = earlier.filter(|p| !p.spec.filter.is_empty() && matcher.narrows(&Contains::new(&p.spec.filter))).and_then(|p| p.order.as_deref());
        Some(filter_rows(set, &matcher, narrowed.or(sorted.as_deref()), cancelled)?.into())
    };
    Ok(View { spec: spec.clone(), sorted, order })
}

impl ResultSet {
    /// The row order that sorts the result by `col`, NULLs last in both directions; equal values
    /// keep their order. A view is made with [`build`]; this is the sort alone, for a caller that
    /// wants it once.
    pub fn sort(&self, col: usize, descending: bool) -> Result<Vec<u32>, NoView> {
        sort_rows(self, col, descending, &|| false)
    }
}

/// The row order that sorts `set` by `col`, NULLs last in both directions, asking `cancelled`
/// between runs of [`SORT_RUN`] rows.
///
/// Only the row numbers are sorted, 4 bytes a row and as much again while sorted runs are merged,
/// and each comparison reads its two cells from the chunks: a result that fills the memory budget
/// must not need several times that again to be sorted. The row number breaks ties, which keeps
/// equal values in order. Each run is sorted on its own, then the runs are merged in pairs, which
/// asks again every [`SORT_RUN`] rows: a slice sort cannot be stopped from its comparator, as one
/// that stops agreeing with itself may panic.
fn sort_rows(set: &ResultSet, col: usize, descending: bool, cancelled: &dyn Fn() -> bool) -> Result<Vec<u32>, NoView> {
    if !set.is_settled() {
        return Err(NoView::Unsettled);
    }
    let column = set.columns().get(col).ok_or(NoView::NoColumn)?;
    let cell = |row: u32| set.locate(row as u64).map_or(Cell::Null, |(c, r)| c.cell(r, col));
    let compare = |&a: &u32, &b: &u32| {
        let (x, y) = (cell(a), cell(b));
        let by_value = match (x.is_null(), y.is_null()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                let o = compare_in(column, x, y);
                if descending { o.reverse() } else { o }
            }
        };
        by_value.then(a.cmp(&b))
    };
    let mut order: Vec<u32> = (0..set.rows() as u32).collect();
    for run in order.chunks_mut(SORT_RUN) {
        if cancelled() {
            return Err(NoView::Cancelled);
        }
        run.sort_unstable_by(compare);
    }
    let n = order.len();
    if n <= SORT_RUN {
        return Ok(order);
    }
    let mut merged = vec![0u32; n];
    let mut width = SORT_RUN;
    while width < n {
        for start in (0..n).step_by(2 * width) {
            let (mid, end) = ((start + width).min(n), (start + 2 * width).min(n));
            let (mut i, mut j) = (start, mid);
            for (k, out) in merged[start..end].iter_mut().enumerate() {
                if k % SORT_RUN == 0 && cancelled() {
                    return Err(NoView::Cancelled);
                }
                let left = i < mid && (j >= end || compare(&order[i], &order[j]) != Ordering::Greater);
                if left {
                    *out = order[i];
                    i += 1;
                } else {
                    *out = order[j];
                    j += 1;
                }
            }
        }
        std::mem::swap(&mut order, &mut merged);
        width *= 2;
    }
    Ok(order)
}

/// The rows of `set` where any cell `matcher` finds, in the order of `order` (a sorted order, or
/// the rows an earlier filter matched) or in result order, asking `cancelled` every
/// [`SORT_RUN`] rows.
fn filter_rows(set: &ResultSet, matcher: &Contains, order: Option<&[u32]>, cancelled: &dyn Fn() -> bool) -> Result<Vec<u32>, NoView> {
    if !set.is_settled() {
        return Err(NoView::Unsettled);
    }
    let mut scratch = String::new();
    let mut row_matches = |row: u64| -> bool {
        let Some((chunk, r)) = set.locate(row) else { return false };
        (0..chunk.columns()).any(|c| {
            let cell = chunk.cell(r, c);
            if cell.is_null() {
                return false;
            }
            scratch.clear();
            write_plain(cell, &mut scratch);
            matcher.is_in(&scratch)
        })
    };
    let rows: Box<dyn Iterator<Item = u64>> = match order {
        Some(order) => Box::new(order.iter().map(|&r| r as u64)),
        None => Box::new(0..set.rows()),
    };
    let mut out = Vec::new();
    for (n, row) in rows.enumerate() {
        if n % SORT_RUN == 0 && cancelled() {
            return Err(NoView::Cancelled);
        }
        if row_matches(row) {
            out.push(row as u32);
        }
    }
    Ok(out)
}

/// Case-insensitive substring search by Unicode lower case, without allocating when needle and
/// cell are both ASCII. A cell that is not ASCII goes the Unicode way for an ASCII needle too:
/// some of its characters lower-case to ASCII (KELVIN SIGN to `k`), so comparing ASCII alone
/// would miss rows the same needle finds otherwise, and the view's narrowing, which relies on one
/// meaning of a match, would then keep them out.
struct Contains {
    /// The needle in lower case (ASCII's lower case is Unicode's for ASCII text).
    needle: String,
    ascii: bool,
}

impl Contains {
    fn new(needle: &str) -> Contains {
        let ascii = needle.is_ascii();
        Contains { needle: if ascii { needle.to_ascii_lowercase() } else { needle.to_lowercase() }, ascii }
    }

    /// Whether `hay` in lower case contains the needle.
    fn is_in(&self, hay: &str) -> bool {
        if self.needle.is_empty() {
            return true;
        }
        if self.ascii && hay.is_ascii() {
            let n = self.needle.as_bytes();
            hay.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
        } else {
            hay.to_lowercase().contains(&self.needle)
        }
    }

    /// Whether every text this finds, `earlier` finds too: this needle contains that one, so a
    /// text whose lower case contains this needle contains that one as well.
    fn narrows(&self, earlier: &Contains) -> bool {
        self.needle.contains(&earlier.needle)
    }
}

/// Compares two non-NULL cells of `column` as the grid sorts them: by the order of the
/// column's type where it has one ([`Order`](crate::collate::Order): an enum's values in their declared order, a
/// MySQL set by its bits, PostgreSQL's addresses and arrays by what they hold), as the server
/// and Local sort them, a text that is no value of the type after those that are; every other
/// column by [`compare_cells`].
pub fn compare_in(column: &Column, a: Cell<'_>, b: Cell<'_>) -> Ordering {
    if let (Some(order), Cell::Text(x), Cell::Text(y)) = (&column.order, a, b) {
        return order.compare(x, y);
    }
    compare_cells(column.kind, a, b)
}

/// Compares two non-NULL cells of a `kind` column as the grid sorts them: dates, times and
/// intervals sent as text by what they mean ([`Collate`]), as Local compares them, and every other
/// value by [`value::compare`]: numbers by their exact value (also when the server sent them as
/// text), NaN after every number, then text case-insensitively, then bytes. The order is total,
/// as sorting needs.
pub fn compare_cells(kind: ColumnKind, a: Cell<'_>, b: Cell<'_>) -> Ordering {
    if let (Cell::Text(x), Cell::Text(y)) = (a, b)
        && let Some(c) = Collate::of(kind, TextRules::EXACT)
    {
        return c.compare(x, y);
    }
    value::compare(kind, a, b)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    use super::*;
    use crate::result::testing::{cols, one_column};
    use crate::result::{CHUNK_ROWS, ChunkBuilder, ResultState};

    /// The sort and the filter alone, as the tests below ask for them.
    impl ResultSet {
        fn sort_checked(&self, col: usize, descending: bool, cancelled: &dyn Fn() -> bool) -> Result<Vec<u32>, NoView> {
            sort_rows(self, col, descending, cancelled)
        }

        fn filter(&self, needle: &str, order: Option<&[u32]>) -> Result<Vec<u32>, NoView> {
            filter_rows(self, &Contains::new(needle), order, &|| false)
        }
    }

    fn sorted(col: usize, descending: bool) -> ViewSpec {
        ViewSpec { sort: Some((col, descending)), filter: String::new() }
    }

    fn filtered(text: &str) -> ViewSpec {
        ViewSpec { sort: None, filter: text.into() }
    }

    fn never() -> impl Fn() -> bool {
        || false
    }

    #[test]
    fn sort_is_type_aware_with_nulls_last() {
        let ints = one_column(ColumnKind::Integer, &[Cell::Int(10), Cell::Null, Cell::Int(-3), Cell::Int(2)], 2);
        assert_eq!(ints.sort(0, false).unwrap(), vec![2, 3, 0, 1]);
        assert_eq!(ints.sort(0, true).unwrap(), vec![0, 3, 2, 1]);

        let decimals = one_column(ColumnKind::Decimal, &[Cell::Text("10.5"), Cell::Text("9.75"), Cell::Text("-0.5"), Cell::Text("100"), Cell::Text("-2")], 512);
        assert_eq!(decimals.sort(0, false).unwrap(), vec![4, 2, 1, 0, 3]);

        let text = one_column(ColumnKind::Text, &[Cell::Text("b"), Cell::Text("B"), Cell::Text("a"), Cell::Text("Ä")], 3);
        assert_eq!(text.sort(0, false).unwrap(), vec![2, 1, 0, 3]);

        let mixed = one_column(ColumnKind::Other, &[Cell::Text("x"), Cell::Float(1.5), Cell::Bytes(b"z"), Cell::Int(1)], 512);
        assert_eq!(mixed.sort(0, false).unwrap(), vec![3, 1, 0, 2]);

        let mut loading = one_column(ColumnKind::Integer, &[Cell::Int(1)], 512);
        loading.set_state(ResultState::Paused);
        assert_eq!(loading.sort(0, false), Err(NoView::Unsettled));
        assert_eq!(loading.filter("1", None), Err(NoView::Unsettled));
    }

    /// A complete one-column result of `column` from `cells`.
    fn of_column(column: Column, cells: &[Cell]) -> ResultSet {
        let mut rs = ResultSet::new(vec![column]);
        let mut b = ChunkBuilder::with_limits(1, 2, crate::result::CHUNK_BYTES);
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

    /// A column whose type has an order sorts by it, as the server and Local do: an enum in
    /// its declared order, addresses and arrays by what they hold. NULLs stay last both ways,
    /// and a text that is no value of the type comes after the values ascending.
    #[test]
    fn sort_by_the_order_of_the_column_type() {
        use crate::collate::Order;
        let labels = ["sad", "ok", "happy"].map(String::from).to_vec();
        let mood = Column::new("m", "mood", ColumnKind::Text).with_order(Some(Order::enumeration(labels, TextRules::EXACT)));
        let rs = of_column(mood, &[Cell::Text("happy"), Cell::Null, Cell::Text("sad"), Cell::Text("zzz"), Cell::Text("ok"), Cell::Text("sad")]);
        assert_eq!(rs.sort(0, false).unwrap(), vec![2, 5, 4, 0, 3, 1]);
        assert_eq!(rs.sort(0, true).unwrap(), vec![3, 0, 4, 2, 5, 1]);
        // Without the order, the same texts sort as text.
        let plain = of_column(Column::new("m", "mood", ColumnKind::Text), &[Cell::Text("happy"), Cell::Text("sad"), Cell::Text("ok")]);
        assert_eq!(plain.sort(0, false).unwrap(), vec![0, 2, 1]);

        let inet = Column::new("a", "inet", ColumnKind::Other).with_order(Some(Order::Network));
        let rs = of_column(inet, &[Cell::Text("::1"), Cell::Text("10.0.0.1"), Cell::Null, Cell::Text("9.0.0.1"), Cell::Text("10.0.0.0/8")]);
        assert_eq!(rs.sort(0, false).unwrap(), vec![3, 4, 1, 0, 2]);

        let ints = Column::new("l", "_int4", ColumnKind::Other).with_order(Some(Order::array(Order::Collate(Collate::Decimal))));
        let rs = of_column(ints, &[Cell::Text("{10}"), Cell::Text("{9}"), Cell::Text("{1,NULL}"), Cell::Null, Cell::Text("{1,2,3}"), Cell::Text("{}")]);
        assert_eq!(rs.sort(0, false).unwrap(), vec![5, 4, 2, 1, 0, 3]);

        // A MySQL set by its bits, matched by its collation.
        let ci = TextRules { case: true, ..TextRules::EXACT };
        let set = Column::new("s", "set", ColumnKind::Text).with_order(Some(Order::set(["a", "b", "c"].map(String::from).to_vec(), ci)));
        let rs = of_column(set, &[Cell::Text("c"), Cell::Text("A,B"), Cell::Text(""), Cell::Text("b")]);
        assert_eq!(rs.sort(0, false).unwrap(), vec![2, 3, 1, 0]);
    }

    /// What the schema gives later replaces none of the orders the result has, names a type
    /// where it knows one, and says which columns changed.
    #[test]
    fn orders_come_later() {
        use crate::collate::Order;
        use crate::driver::FromSchema;
        let mood = Order::enumeration(["sad", "ok"].map(String::from).to_vec(), TextRules::EXACT);
        let mut rs =
            ResultSet::new(vec![Column::new("m", "mood", ColumnKind::Text), Column::new("a", "inet", ColumnKind::Other).with_order(Some(Order::Network))]);
        let none = FromSchema::default();
        let ordered = FromSchema { order: Some(mood.clone()), ..FromSchema::default() };
        assert_eq!(rs.use_from_schema(std::slice::from_ref(&none)), Vec::<usize>::new(), "one per column");
        assert_eq!(rs.use_from_schema(&[ordered.clone(), none.clone()]), vec![0]);
        assert_eq!(rs.columns()[0].order, Some(mood.clone()));
        assert_eq!(rs.columns()[1].order, Some(Order::Network));
        assert_eq!(rs.use_from_schema(&[ordered, none.clone()]), Vec::<usize>::new(), "the same again");
        let named = FromSchema { type_name: Some("Address (inet)".into()), ..FromSchema::default() };
        assert_eq!(rs.use_from_schema(&[none, named]), vec![1]);
        assert_eq!(rs.columns()[1].type_name, "Address (inet)");
    }

    #[test]
    fn numeric_text_compares_exactly() {
        use Ordering::*;
        let cases = [
            ("1", "1.0", Equal),
            ("-0", "0", Equal),
            ("0.1", "0.10000000000000000001", Less),
            ("123456789012345678901", "123456789012345678900", Greater),
            ("-5", "-40", Greater),
            ("1e3", "999", Greater),
            ("abc", "1", Greater),
            // With an exponent, exactly: SQLite writes the literal `0.00001` as `1.0e-05` (B67).
            ("0.00001", "1.0e-05", Equal),
            ("1e3", "1000", Equal),
            ("1.5E+2", "150", Equal),
            ("-1e3", "-999", Less),
            ("0e5", "-0", Equal),
            ("12345678901234567.5", "1.23456789012345675e16", Equal),
            ("1e-400", "0", Greater),
            ("1e400", "9e399", Greater),
            ("1e99999999999999999999", "1e400", Greater),
            ("1e", "1", Greater),
        ];
        for (a, b, want) in cases {
            assert_eq!(compare_cells(ColumnKind::Decimal, Cell::Text(a), Cell::Text(b)), want, "{a} vs {b}");
        }
    }

    /// White space before an exponent makes the text no number (`1 e5`), as it makes it none for
    /// a float, JSON, the SQL list and the CSV formula guard: the sort read it as 100000, because
    /// it skipped white space around the digits before the exponent once more.
    #[test]
    fn white_space_inside_a_number_is_not_a_number() {
        use Ordering::*;
        let d = |a: &str, b: &str| compare_cells(ColumnKind::Decimal, Cell::Text(a), Cell::Text(b));
        assert_eq!(d("1 e5", "100000"), Greater, "text, after every number");
        assert_eq!(d("1 e5", "1e400"), Greater);
        assert_eq!(d("1\te5", "2"), Greater);
        assert_eq!(d(" 1e5 ", "100000"), Equal, "white space around a number is skipped");
    }

    /// Integers, floats and decimal text compare by their exact value, so the order is total
    /// (a sort may panic on one that is not, and a panic ends the app).
    #[test]
    fn mixed_numbers_order_totally() {
        let big = 1i64 << 53;
        let cells = [
            Cell::Int(big + 1),
            Cell::Int(big),
            Cell::Float(big as f64),
            Cell::Text("9007199254740993"),
            Cell::Text("9007199254740992.5"),
            Cell::Int(i64::MAX),
            Cell::Int(i64::MIN),
            Cell::Float(9_223_372_036_854_775_808.0),
            Cell::Float(-9_223_372_036_854_775_808.0),
            Cell::Float(0.1),
            Cell::Text("0.1"),
            Cell::Text("0.1000000000000000055511151231257827021181583404541015625"),
            Cell::Float(-0.0),
            Cell::Int(0),
            Cell::Text("-0"),
            Cell::Bool(true),
            Cell::Float(f64::NAN),
            Cell::Text("NaN"),
            Cell::Float(f64::INFINITY),
            Cell::Float(f64::NEG_INFINITY),
            Cell::Text("1e400"),
            Cell::Text("1e-400"),
            Cell::Text("1.0e-05"),
            Cell::Text("0.00001"),
            Cell::Float(1e-5),
            Cell::Text("not a number"),
            Cell::Text("Zebra"),
            Cell::Bytes(b"\x00"),
        ];
        for kind in [ColumnKind::Decimal, ColumnKind::Other] {
            let cmp = |a: &Cell, b: &Cell| compare_cells(kind, *a, *b);
            for a in &cells {
                for b in &cells {
                    assert_eq!(cmp(a, b), cmp(b, a).reverse(), "{kind:?}: {a:?} vs {b:?}");
                    for c in &cells {
                        if cmp(a, b) != Ordering::Greater && cmp(b, c) != Ordering::Greater {
                            assert_ne!(cmp(a, c), Ordering::Greater, "{kind:?}: {a:?} ≤ {b:?} ≤ {c:?}");
                        }
                    }
                }
            }
        }
        use Ordering::*;
        let d = |a: Cell, b: Cell| compare_cells(ColumnKind::Decimal, a, b);
        assert_eq!(d(Cell::Int(big + 1), Cell::Float(big as f64)), Greater);
        assert_eq!(d(Cell::Int(big), Cell::Float(big as f64)), Equal);
        assert_eq!(d(Cell::Text("9007199254740993"), Cell::Float(big as f64)), Greater);
        assert_eq!(d(Cell::Text("0.1"), Cell::Float(0.1)), Less);
        assert_eq!(d(Cell::Text("0.1000000000000000055511151231257827021181583404541015625"), Cell::Float(0.1)), Equal);
        assert_eq!(d(Cell::Int(i64::MAX), Cell::Float(9_223_372_036_854_775_808.0)), Less);
        assert_eq!(d(Cell::Float(f64::NAN), Cell::Float(f64::INFINITY)), Greater);

        // Sorting such a column works, and keeps equal values in order.
        let rs = one_column(ColumnKind::Decimal, &[Cell::Int(big), Cell::Float(big as f64), Cell::Int(big + 1), Cell::Null], 2);
        assert_eq!(rs.sort(0, false).unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(rs.sort(0, true).unwrap(), vec![2, 0, 1, 3]);
    }

    /// A result of `n` rows of one integer column with many repeats and some NULLs.
    fn scrambled(n: usize) -> ResultSet {
        let cells: Vec<Cell> = (0..n).map(|i| if i % 97 == 0 { Cell::Null } else { Cell::Int(((i * 7919) % 1013) as i64) }).collect();
        one_column(ColumnKind::Integer, &cells, CHUNK_ROWS)
    }

    /// M20: a sort of many runs merges to the order a plain sort gives.
    #[test]
    fn a_sort_in_runs_orders_as_one_sort() {
        let n = 5 * SORT_RUN + 123;
        let rs = scrambled(n);
        for desc in [false, true] {
            let got = rs.sort(0, desc).unwrap();
            let mut want: Vec<u32> = (0..n as u32).collect();
            want.sort_by(|&a, &b| {
                let (x, y) = (rs.cell(a as u64, 0).unwrap(), rs.cell(b as u64, 0).unwrap());
                let v = match (x, y) {
                    (Cell::Null, Cell::Null) => Ordering::Equal,
                    (Cell::Null, _) => Ordering::Greater,
                    (_, Cell::Null) => Ordering::Less,
                    (Cell::Int(p), Cell::Int(q)) => {
                        if desc {
                            q.cmp(&p)
                        } else {
                            p.cmp(&q)
                        }
                    }
                    _ => unreachable!(),
                };
                v.then(a.cmp(&b))
            });
            assert_eq!(got, want, "descending {desc}");
        }
    }

    /// M20: a cancelled sort or filter stops at the first ask of its stop check after the check
    /// says stop, the asks come every `SORT_RUN` rows, and it returns no order at all.
    #[test]
    fn a_cancelled_sort_stops_at_once_and_returns_nothing() {
        let n = 8 * SORT_RUN;
        let rs = scrambled(n);
        let looks = std::cell::Cell::new(0usize);
        let counting = || {
            looks.set(looks.get() + 1);
            false
        };
        assert_eq!(rs.sort_checked(0, false, &counting), rs.sort(0, false));
        let all = looks.get();
        assert!(all >= n / SORT_RUN * 3, "{all} looks for {n} rows");
        for stop_at in [1, 3, all / 2, all] {
            looks.set(0);
            let stopping = || {
                looks.set(looks.get() + 1);
                looks.get() >= stop_at
            };
            assert_eq!(rs.sort_checked(0, true, &stopping), Err(NoView::Cancelled), "stopped at look {stop_at}");
            assert_eq!(looks.get(), stop_at, "no look after the flag was seen");
        }
        // Asked before, or told by another thread meanwhile.
        let big = scrambled(400_000);
        let cancel = || true;
        let t = std::time::Instant::now();
        assert_eq!(build(&big, &sorted(0, false), None, &cancel), Err(NoView::Cancelled));
        assert_eq!(build(&big, &filtered("1"), None, &cancel), Err(NoView::Cancelled));
        assert!(t.elapsed() < std::time::Duration::from_secs(1), "{:?}", t.elapsed());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = || cancel.load(AtomicOrdering::Relaxed);
        let setter = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(5));
                cancel.store(true, AtomicOrdering::Relaxed);
            })
        };
        let huge = scrambled(2_000_000);
        let got = build(&huge, &sorted(0, false), None, &cancelled);
        setter.join().unwrap();
        let finished = got.as_ref().ok().and_then(View::order).map(<[u32]>::to_vec);
        assert!(got == Err(NoView::Cancelled) || finished == huge.sort(0, false).ok(), "a sort either finishes right or gives nothing");
        // Not set: the same as without a flag.
        let view = build(&rs, &filtered("10"), None, &never()).unwrap();
        assert_eq!(view.order(), Some(&rs.filter("10", None).unwrap()[..]));
    }

    #[test]
    fn filter_matches_any_cell_ignoring_case() {
        let mut rs = ResultSet::new(cols(2, ColumnKind::Text));
        let mut b = ChunkBuilder::new(2);
        for (a, c) in [("Alpha", 1), ("beta", 22), ("GAMMA", 3), ("Straße", 122)] {
            b.push_text(a);
            b.push_i64(c);
            b.end_row();
        }
        rs.push(b.take().unwrap());
        rs.set_state(ResultState::Complete);
        assert_eq!(rs.filter("al", None).unwrap(), vec![0]);
        assert_eq!(rs.filter("A", None).unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(rs.filter("22", None).unwrap(), vec![1, 3]);
        assert_eq!(rs.filter("STRASSE", None).unwrap(), Vec::<u32>::new());
        assert_eq!(rs.filter("STRAßE", None).unwrap(), vec![3]);
        assert_eq!(rs.filter("", Some(&[3, 1])).unwrap(), vec![3, 1]);
        assert_eq!(rs.filter("a", Some(&[2, 0])).unwrap(), vec![2, 0]);
    }

    /// An ASCII needle finds what lower-cases to it in a cell that is not ASCII, as a needle
    /// that is not ASCII does: `k` and KELVIN SIGN match the same rows.
    #[test]
    fn filter_means_one_thing_for_ascii_and_unicode_needles() {
        let mut rs = ResultSet::new(cols(1, ColumnKind::Text));
        let mut b = ChunkBuilder::new(1);
        for a in ["k", "\u{212A}", "\u{212A}a", "x"] {
            b.push_text(a);
            b.end_row();
        }
        rs.push(b.take().unwrap());
        rs.set_state(ResultState::Complete);
        assert_eq!(rs.filter("k", None).unwrap(), vec![0, 1, 2]);
        assert_eq!(rs.filter("K", None).unwrap(), vec![0, 1, 2]);
        assert_eq!(rs.filter("\u{212A}", None).unwrap(), vec![0, 1, 2]);
        assert_eq!(rs.filter("ka", None).unwrap(), vec![2]);
    }

    fn texts(values: &[&'static str]) -> ResultSet {
        let cells: Vec<Cell> = values.iter().copied().map(Cell::Text).collect();
        one_column(ColumnKind::Text, &cells, 2)
    }

    /// A view sorts, then filters what it sorted; asked for neither it shows the result as it
    /// is, also while it loads; and it says why it made none.
    #[test]
    fn a_view_sorts_then_filters() {
        let rs = texts(&["pear", "Apple", "banana", "apricot"]);
        let spec = ViewSpec { sort: Some((0, true)), filter: "p".into() };
        let view = build(&rs, &spec, None, &never()).unwrap();
        assert_eq!((view.spec(), view.order()), (&spec, Some(&[0, 3, 1][..])), "pear, apricot, Apple");
        assert_eq!(build(&rs, &sorted(0, false), None, &never()).unwrap().order(), Some(&[1, 3, 2, 0][..]));
        assert_eq!(build(&rs, &filtered("AN"), None, &never()).unwrap().order(), Some(&[2][..]));

        let mut loading = rs.clone();
        loading.set_state(ResultState::Paused);
        assert_eq!(build(&loading, &ViewSpec::default(), None, &never()), Ok(View::default()));
        assert_eq!(View::default().order(), None);
        assert_eq!(build(&loading, &filtered("p"), None, &never()), Err(NoView::Unsettled));
        assert_eq!(build(&rs, &sorted(1, false), None, &never()), Err(NoView::NoColumn));
    }

    /// Typed on from one filter to another, a view starts from the rows the earlier one matched,
    /// and with the same sort from its sorted order; it shows what a view made fresh shows. A
    /// filter that is not typed on (another text, or one typed back) and another sort start over.
    #[test]
    fn a_view_narrows_what_an_earlier_one_found() {
        let rs = texts(&["ab", "b", "abc", "c", "xabcx", "Ab"]);
        let fresh = |spec: &ViewSpec| build(&rs, spec, None, &never()).unwrap();
        let after = |earlier: &ViewSpec, spec: &ViewSpec| build(&rs, spec, Some(&fresh(earlier)), &never()).unwrap();
        let with = |sort, filter: &str| ViewSpec { sort, filter: filter.into() };
        for (earlier, spec) in [
            (with(None, "a"), with(None, "ab")),
            (with(None, "ab"), with(None, "ABC")),
            (with(None, "ab"), with(None, "b")),
            (with(None, "abc"), with(None, "")),
            (with(Some((0, false)), "a"), with(Some((0, false)), "abc")),
            (with(Some((0, false)), ""), with(Some((0, false)), "b")),
            (with(Some((0, false)), "ab"), with(Some((0, true)), "abc")),
            (with(Some((0, true)), "ab"), with(None, "abc")),
        ] {
            assert_eq!(after(&earlier, &spec), fresh(&spec), "{earlier:?}, then {spec:?}");
        }
        assert_eq!(after(&with(None, "ab"), &with(None, "b")).order(), Some(&[0, 1, 2, 4, 5][..]), "typed back: every b");

        // What it starts from shows with an earlier view of another result, which a caller never
        // passes: typed on, only the rows it matched are looked at, and the same sort is kept.
        let other = texts(&["zzz", "abc", "abc"]);
        let earlier = build(&other, &filtered("a"), None, &never()).unwrap();
        assert_eq!(earlier.order(), Some(&[1, 2][..]));
        assert_eq!(build(&rs, &filtered("ab"), Some(&earlier), &never()).unwrap().order(), Some(&[2][..]), "of rows 1 and 2");
        let earlier = build(&other, &sorted(0, false), None, &never()).unwrap();
        assert_eq!(earlier.order(), Some(&[1, 2, 0][..]));
        let spec = ViewSpec { sort: Some((0, false)), filter: "a".into() };
        assert_eq!(build(&rs, &spec, Some(&earlier), &never()).unwrap().order(), Some(&[2, 0][..]), "in the order kept");
        assert_eq!(fresh(&spec).order(), Some(&[5, 0, 2, 4][..]));
    }
}
