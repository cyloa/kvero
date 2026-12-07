//! PostgreSQL's arrays read from their text, as `array_out` writes them, and compared as its
//! `array_cmp` compares them.

use std::borrow::Cow;
use std::cmp::Ordering;

use super::Order;

/// A PostgreSQL array read from its text: the elements in storage order (the last index
/// fastest), NULL as None, the length of each dimension and its lower bound.
#[derive(Debug, PartialEq)]
pub(super) struct PgArray<'a> {
    pub(super) items: Vec<Option<Cow<'a, str>>>,
    pub(super) dims: Vec<usize>,
    pub(super) lower: Vec<i64>,
}

impl<'a> PgArray<'a> {
    /// Reads an array as `array_out` writes it, and as `array_in` reads it where a literal is
    /// written alike: `{}`, `{1,2}`, `{{1,2},{3,4}}`, elements quoted (`"a,b"`, `"NULL"`) with
    /// `\` escaping, unquoted `NULL` for a NULL element, spaces around elements ignored, and the
    /// bounds before an `=` where a lower bound is not 1 (`[0:1]={1,2}`). Every sub-array of a
    /// level must have the same length, as PostgreSQL's arrays are rectangular. `delimiter`
    /// separates the elements: `,`, or `;` for PostgreSQL's `box`, whose text holds commas.
    pub(super) fn parse(s: &'a str, delimiter: u8) -> Option<PgArray<'a>> {
        let t = s.trim();
        let (bounds, body) = match t.strip_prefix('[') {
            Some(_) => {
                let (b, rest) = t.split_once('=')?;
                (Some(b.trim()), rest.trim_start())
            }
            None => (None, t),
        };
        let mut p = ArrayReader { s: body, at: 0, delimiter, items: Vec::new(), dims: Vec::new(), depth: None };
        p.level(0)?;
        p.skip_spaces();
        if p.at != body.len() || p.dims.len() != p.depth.unwrap_or(0) {
            return None;
        }
        let dims = p.dims;
        let lower = match bounds {
            None => vec![1; dims.len()],
            // An empty array has no bounds to write: `[1:0]={}` is no value.
            Some(_) if dims.is_empty() => return None,
            Some(b) => read_bounds(b, &dims)?,
        };
        Some(PgArray { items: p.items, dims, lower })
    }

    /// PostgreSQL's `array_cmp`, the elements compared by `element`.
    pub(super) fn compare(&self, other: &PgArray<'_>, element: &Order) -> Ordering {
        for (x, y) in self.items.iter().zip(&other.items) {
            let o = match (x, y) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(x), Some(y)) => element.compare(x, y),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        self.items
            .len()
            .cmp(&other.items.len())
            .then_with(|| self.dims.len().cmp(&other.dims.len()))
            .then_with(|| self.dims.cmp(&other.dims))
            .then_with(|| self.lower.cmp(&other.lower))
    }
}

/// The lower bounds of `[lo:hi][lo:hi]…`, each dimension's length as `dims` has it.
fn read_bounds(b: &str, dims: &[usize]) -> Option<Vec<i64>> {
    let mut lower = Vec::new();
    let mut rest = b;
    while let Some(r) = rest.strip_prefix('[') {
        let (inner, r) = r.split_once(']')?;
        let (lo, hi) = match inner.split_once(':') {
            Some((lo, hi)) => (lo.trim().parse::<i64>().ok()?, hi.trim().parse::<i64>().ok()?),
            None => (1, inner.trim().parse::<i64>().ok()?),
        };
        let len = usize::try_from(hi.checked_sub(lo)?.checked_add(1)?).ok()?;
        if dims.get(lower.len()) != Some(&len) {
            return None;
        }
        lower.push(lo);
        rest = r.trim_start();
    }
    (rest.is_empty() && lower.len() == dims.len()).then_some(lower)
}

/// PostgreSQL's `MAXDIM`: no array it writes has more dimensions. A text nested deeper is no
/// array, and reading stops there instead of recursing as deep as the text goes.
const MAX_DIMENSIONS: usize = 6;

struct ArrayReader<'a> {
    s: &'a str,
    at: usize,
    delimiter: u8,
    items: Vec<Option<Cow<'a, str>>>,
    dims: Vec<usize>,
    /// The level the elements are at, once one is read: every element must be at that one.
    depth: Option<usize>,
}

impl<'a> ArrayReader<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    /// One `{…}` at nesting `level`: its length is that dimension's, the same for every
    /// sub-array of the level. Only the outermost may be empty (`{}`). Level 0 is the first
    /// dimension, so none is read beyond [`MAX_DIMENSIONS`].
    fn level(&mut self, level: usize) -> Option<()> {
        if level >= MAX_DIMENSIONS {
            return None;
        }
        self.skip_spaces();
        if self.peek()? != b'{' {
            return None;
        }
        self.at += 1;
        self.skip_spaces();
        let mut n = 0;
        if self.peek()? == b'}' {
            self.at += 1;
            return (level == 0 && self.depth.is_none()).then_some(());
        }
        loop {
            self.skip_spaces();
            if self.peek()? == b'{' {
                self.level(level + 1)?;
            } else {
                if *self.depth.get_or_insert(level + 1) != level + 1 {
                    return None;
                }
                let item = self.element()?;
                self.items.push(item);
            }
            n += 1;
            self.skip_spaces();
            match self.peek()? {
                d if d == self.delimiter => self.at += 1,
                b'}' => {
                    self.at += 1;
                    break;
                }
                _ => return None,
            }
        }
        if self.depth.is_some_and(|d| d <= level) {
            return None;
        }
        // An inner level ends first, so the levels' lengths are kept by level, 0 while unknown.
        if self.dims.len() <= level {
            self.dims.resize(level + 1, 0);
        }
        match self.dims[level] {
            0 => self.dims[level] = n,
            d if d != n => return None,
            _ => {}
        }
        Some(())
    }

    /// One element: quoted, with `\` escaping, or unquoted up to the next delimiter or `}`, its
    /// spaces around cut; an unquoted `NULL` (in any case) is a NULL element.
    fn element(&mut self) -> Option<Option<Cow<'a, str>>> {
        let quoted = self.peek()? == b'"';
        if quoted {
            self.at += 1;
        }
        let from = self.at;
        let mut escaped = false;
        loop {
            match self.peek()? {
                b'"' if quoted => break,
                b'}' | b'{' if !quoted => break,
                d if d == self.delimiter && !quoted => break,
                b'\\' => {
                    escaped = true;
                    self.at += 1;
                    self.peek()?;
                    // A multi-byte character after the backslash is taken whole below.
                    self.at += self.s[self.at..].chars().next()?.len_utf8();
                }
                _ => self.at += self.s[self.at..].chars().next()?.len_utf8(),
            }
        }
        let raw = &self.s[from..self.at];
        if quoted {
            self.at += 1;
        } else if self.peek() == Some(b'{') {
            return None;
        }
        let raw = if quoted { raw } else { raw.trim_matches(|c: char| c.is_ascii_whitespace()) };
        if !quoted && raw.is_empty() {
            return None;
        }
        if !quoted && !escaped && raw.eq_ignore_ascii_case("NULL") {
            return Some(None);
        }
        if !escaped {
            return Some(Some(Cow::Borrowed(raw)));
        }
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            out.push(if c == '\\' { chars.next()? } else { c });
        }
        Some(Some(Cow::Owned(out)))
    }
}

/// `text`, a PostgreSQL array of `,`-separated elements, with each element that is not NULL
/// replaced by what `f` makes of it, written back as `array_out` would write it: the bounds
/// where a lower one is not 1, the nesting, `NULL`, and each element quoted with `\` escaping
/// where it would not read back alone. None when `text` is no array or `f` gives None for an
/// element: the driver keeps the server's text then. The driver writes `money[]` so, its
/// elements as plain numbers (`{$1,234.50}` is `{1234.50}`), as it writes `money` itself.
pub fn map_array_elements(text: &str, mut f: impl FnMut(&str) -> Option<String>) -> Option<String> {
    let a = PgArray::parse(text, b',')?;
    let mut items = Vec::with_capacity(a.items.len());
    for item in &a.items {
        items.push(match item {
            None => None,
            Some(s) => Some(f(s)?),
        });
    }
    let mut out = String::with_capacity(text.len());
    if a.lower.iter().any(|&l| l != 1) {
        for (lo, len) in a.lower.iter().zip(&a.dims) {
            out.push_str(&format!("[{lo}:{}]", lo + *len as i64 - 1));
        }
        out.push('=');
    }
    if a.dims.is_empty() {
        out.push_str("{}");
        return Some(out);
    }
    write_level(&mut out, &a.dims, &mut items.iter());
    Some(out)
}

/// One level of [`map_array_elements`]'s array: its `dims[0]` sub-arrays or elements.
fn write_level<'i>(out: &mut String, dims: &[usize], items: &mut impl Iterator<Item = &'i Option<String>>) {
    out.push('{');
    for i in 0..dims[0] {
        if i > 0 {
            out.push(',');
        }
        if dims.len() > 1 {
            write_level(out, &dims[1..], items);
            continue;
        }
        match items.next() {
            Some(Some(s)) => write_element(out, s),
            _ => out.push_str("NULL"),
        }
    }
    out.push('}');
}

/// An element as `array_out` writes it: quoted where it is empty, is `NULL` in any case, or holds
/// a space, a quote, a backslash, a brace or a comma.
fn write_element(out: &mut String, s: &str) {
    let plain = !s.is_empty() && !s.eq_ignore_ascii_case("NULL") && !s.bytes().any(|b| b.is_ascii_whitespace() || b"\"\\{},".contains(&b));
    if plain {
        return out.push_str(s);
    }
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
}
