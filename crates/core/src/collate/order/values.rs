//! The values [`Order`] reads from their text beyond enums, addresses and arrays: SQL Server's
//! `uniqueidentifier`, and PostgreSQL's `box`, ranges, multiranges, composite values and
//! `jsonb`, each as its server orders it.

use std::borrow::Cow;
use std::cmp::Ordering;

use super::Order;
use crate::collate::Collate;

// ---------------------------------------------------------------------------------------------
// SQL Server

/// The bytes of a `uniqueidentifier` in the order SQL Server sorts by: its last six bytes first,
/// then bytes 8 and 9, then 7 and 6, 5 and 4, and 3 to 0, counted as the text writes them
/// (`00000000-0000-0000-0000-000000000001` sorts after `01000000-…-000000000000`). Read from the
/// text with or without braces, in either case.
pub(super) fn guid_key(s: &str) -> Option<[u8; 16]> {
    const ORDER: [usize; 16] = [10, 11, 12, 13, 14, 15, 8, 9, 7, 6, 5, 4, 3, 2, 1, 0];
    let t = s.trim();
    let t = t.strip_prefix('{').and_then(|r| r.strip_suffix('}')).unwrap_or(t);
    let b = t.as_bytes();
    if b.len() != 36 || [8, 13, 18, 23].iter().any(|&i| b[i] != b'-') {
        return None;
    }
    let hex: Vec<u8> = b.iter().copied().filter(|&c| c != b'-').collect();
    let digit = |c: u8| char::from(c).to_digit(16).map(|d| d as u8);
    let bytes: Vec<u8> = hex.chunks(2).map(|p| Some(digit(p[0])? << 4 | digit(*p.get(1)?)?)).collect::<Option<_>>()?;
    let bytes: [u8; 16] = bytes.try_into().ok()?;
    Some(ORDER.map(|i| bytes[i]))
}

// ---------------------------------------------------------------------------------------------
// PostgreSQL's box

/// A float that orders totally, for areas.
pub(super) struct Area(f64);

impl PartialEq for Area {
    fn eq(&self, other: &Area) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Area {}

impl PartialOrd for Area {
    fn partial_cmp(&self, other: &Area) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Area {
    fn cmp(&self, other: &Area) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// The area of a `box` as PostgreSQL writes it (`(1,1),(0,0)`), which its `<`, `=` and `>`
/// compare (`box_lt`, `box_eq`); also as its input reads one (`1,1,0,0`, `((1,1),(0,0))`).
/// PostgreSQL takes areas within 1e-6 of each other for equal, which no total order can; Local
/// compares them exactly.
pub(super) fn box_area(s: &str) -> Option<Area> {
    let t = s.trim();
    let opens = t.bytes().filter(|&b| b == b'(').count();
    if opens != t.bytes().filter(|&b| b == b')').count() || opens > 3 {
        return None;
    }
    let flat: String = t.chars().filter(|&c| c != '(' && c != ')').collect();
    let n: Vec<f64> = flat.split(',').map(|p| p.trim().parse::<f64>().ok()).collect::<Option<_>>()?;
    let [x1, y1, x2, y2] = n[..] else { return None };
    let area = (x1 - x2).abs() * (y1 - y2).abs();
    (!area.is_nan()).then_some(Area(area))
}

// ---------------------------------------------------------------------------------------------
// Ranges and composite values

/// A text read a character at a time, as `range_in` and `record_in` read theirs.
struct Reader<'a> {
    s: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<char> {
        self.s[self.at..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self.s[self.at..].get(..word.len()).is_some_and(|w| w.eq_ignore_ascii_case(word));
        if found {
            self.at += word.len();
        }
        found
    }

    /// One bound of a range or field of a record, up to one of `ends` outside quotes: `"` quotes,
    /// a doubled `""` inside quotes is a quote, `\` takes the next character as it is. None
    /// (no value: an infinite bound, a NULL field) when there is nothing at all, not even
    /// quotes. Spaces around a text without quotes or escapes are cut, as the input functions
    /// of numbers and dates do; with them, the text is taken as it is.
    fn item(&mut self, ends: &[char]) -> Option<Option<Cow<'a, str>>> {
        let from = self.at;
        let (mut quoted, mut plain) = (false, true);
        loop {
            match self.peek()? {
                c if !quoted && ends.contains(&c) => break,
                '"' if quoted && self.s[self.at + 1..].starts_with('"') => {
                    plain = false;
                    self.at += 2;
                }
                '"' => {
                    (quoted, plain) = (!quoted, false);
                    self.at += 1;
                }
                '\\' => {
                    plain = false;
                    self.at += 1;
                    self.bump()?;
                }
                _ => {
                    self.bump();
                }
            }
        }
        let raw = &self.s[from..self.at];
        if raw.is_empty() {
            return Some(None);
        }
        if plain {
            let t = raw.trim_matches(|c: char| c.is_ascii_whitespace());
            return Some(Some(Cow::Borrowed(t)));
        }
        let mut out = String::with_capacity(raw.len());
        let (mut chars, mut quoted) = (raw.chars().peekable(), false);
        while let Some(c) = chars.next() {
            match c {
                '"' if quoted && chars.peek() == Some(&'"') => {
                    chars.next();
                    out.push('"');
                }
                '"' => quoted = !quoted,
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
        Some(Some(Cow::Owned(out)))
    }

    /// A range: `empty`, or `[` or `(`, the lower bound, `,`, the upper bound, `]` or `)`.
    fn range(&mut self) -> Option<Range<'a>> {
        self.skip_spaces();
        if self.eat("empty") {
            return Some(Range::Empty);
        }
        let lower_inclusive = match self.bump()? {
            '[' => true,
            '(' => false,
            _ => return None,
        };
        let lower = self.item(&[','])?;
        self.bump();
        let upper = self.item(&[']', ')'])?;
        let upper_inclusive = self.bump()? == ']';
        Some(Range::Bounds { lower: Bound { value: lower, inclusive: lower_inclusive }, upper: Bound { value: upper, inclusive: upper_inclusive } })
    }

    fn done(&mut self) -> bool {
        self.skip_spaces();
        self.at == self.s.len()
    }
}

/// One end of a range: its value, None where it is infinite, and whether it is in the range.
#[derive(Debug, PartialEq)]
pub(super) struct Bound<'a> {
    value: Option<Cow<'a, str>>,
    inclusive: bool,
}

/// A PostgreSQL range as `range_out` writes it: `empty`, `[1,5)`, `(,5)`,
/// `["2024-01-01 00:00:00","2024-02-01 00:00:00")`.
#[derive(Debug, PartialEq)]
pub(super) enum Range<'a> {
    Empty,
    Bounds { lower: Bound<'a>, upper: Bound<'a> },
}

impl<'a> Range<'a> {
    pub(super) fn parse(s: &'a str) -> Option<Range<'a>> {
        let mut r = Reader { s, at: 0 };
        let range = r.range()?;
        r.done().then_some(range)
    }

    /// PostgreSQL's `range_cmp`: an empty range before every other, then the lower bounds, then
    /// the upper ones, each by `element`.
    pub(super) fn compare(&self, other: &Range<'_>, element: &Order) -> Ordering {
        match (self, other) {
            (Range::Empty, Range::Empty) => Ordering::Equal,
            (Range::Empty, _) => Ordering::Less,
            (_, Range::Empty) => Ordering::Greater,
            (Range::Bounds { lower: l1, upper: u1 }, Range::Bounds { lower: l2, upper: u2 }) => {
                compare_bounds(l1, l2, true, element).then_with(|| compare_bounds(u1, u2, false, element))
            }
        }
    }
}

/// PostgreSQL's `range_cmp_bounds` for two lower or two upper bounds: an infinite lower bound
/// first and an infinite upper one last; of equal values, an inclusive lower bound before an
/// exclusive one, and an exclusive upper bound before an inclusive one.
fn compare_bounds(a: &Bound<'_>, b: &Bound<'_>, lower: bool, element: &Order) -> Ordering {
    let below = if lower { Ordering::Less } else { Ordering::Greater };
    match (&a.value, &b.value) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => below,
        (Some(_), None) => below.reverse(),
        (Some(x), Some(y)) => element.compare(x, y).then(match (a.inclusive, b.inclusive) {
            (true, false) => below,
            (false, true) => below.reverse(),
            _ => Ordering::Equal,
        }),
    }
}

/// A PostgreSQL multirange as `multirange_out` writes it (`{[1,3),[5,7)}`, `{}`), as its
/// `multirange_cmp` orders them: range by range, then the one with fewer ranges first.
pub(super) fn compare_multiranges(a: &[Range<'_>], b: &[Range<'_>], element: &Order) -> Ordering {
    a.iter().zip(b).map(|(x, y)| x.compare(y, element)).find(|o| o.is_ne()).unwrap_or_else(|| a.len().cmp(&b.len()))
}

/// The ranges of a multirange's text.
pub(super) fn parse_multirange(s: &str) -> Option<Vec<Range<'_>>> {
    let mut r = Reader { s, at: 0 };
    r.skip_spaces();
    if r.bump()? != '{' {
        return None;
    }
    let mut ranges = Vec::new();
    r.skip_spaces();
    if r.peek()? == '}' {
        r.bump();
        return r.done().then_some(ranges);
    }
    loop {
        ranges.push(r.range()?);
        r.skip_spaces();
        match r.bump()? {
            ',' => {}
            '}' => break,
            _ => return None,
        }
    }
    r.done().then_some(ranges)
}

/// The fields of a composite value as `record_out` writes it (`(1,"a b",)`): NULL where a field
/// is empty and unquoted.
pub(super) fn parse_record(s: &str) -> Option<Vec<Option<Cow<'_, str>>>> {
    let mut r = Reader { s, at: 0 };
    r.skip_spaces();
    if r.bump()? != '(' {
        return None;
    }
    let mut fields = Vec::new();
    loop {
        fields.push(r.item(&[',', ')'])?);
        if r.bump()? == ')' {
            break;
        }
    }
    r.done().then_some(fields)
}

/// PostgreSQL's `record_cmp`: field by field, each by its order, a NULL after every value.
pub(super) fn compare_records(a: &[Option<Cow<'_, str>>], b: &[Option<Cow<'_, str>>], fields: &[Order]) -> Ordering {
    for ((x, y), order) in a.iter().zip(b).zip(fields) {
        let o = match (x, y) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => order.compare(x, y),
        };
        if o.is_ne() {
            return o;
        }
    }
    Ordering::Equal
}

// ---------------------------------------------------------------------------------------------
// jsonb

/// A JSON value read from its text, numbers kept as written so they compare exactly.
#[derive(Debug, PartialEq)]
pub(super) enum Json<'a> {
    Null,
    Bool(bool),
    Number(&'a str),
    String(Cow<'a, str>),
    Array(Vec<Json<'a>>),
    /// The pairs in the order `jsonb` stores them: shorter keys first, then by their bytes, each
    /// key once (the last one written wins).
    Object(Vec<(Cow<'a, str>, Json<'a>)>),
}

impl<'a> Json<'a> {
    pub(super) fn parse(s: &'a str) -> Option<Json<'a>> {
        let mut r = JsonReader { s, at: 0, depth: 0 };
        let v = r.value()?;
        r.skip_spaces();
        (r.at == s.len()).then_some(v)
    }

    /// The order of the types where two differ, as `jsonb` ranks them: null, string, number,
    /// boolean, then arrays, then objects.
    fn rank(&self) -> u8 {
        match self {
            Json::Null => 0,
            Json::String(_) => 1,
            Json::Number(_) => 2,
            Json::Bool(_) => 3,
            Json::Array(_) => 4,
            Json::Object(_) => 5,
        }
    }

    /// PostgreSQL's `compareJsonbContainers` for two whole values. A scalar on its own is stored
    /// as an array of one marked as a scalar: it sorts before an array of one element and after
    /// an empty one, as the count of elements decides first, then the mark.
    pub(super) fn compare(&self, other: &Json<'_>) -> Ordering {
        match (self, other) {
            (Json::Object(_), Json::Object(_)) => self.compare_inner(other),
            (Json::Object(_), _) => Ordering::Greater,
            (_, Json::Object(_)) => Ordering::Less,
            _ => {
                let (a, raw_a) = items_of(self);
                let (b, raw_b) = items_of(other);
                let mut first = Ordering::Equal;
                if raw_a != raw_b {
                    first = if raw_a { Ordering::Less } else { Ordering::Greater };
                }
                if a.len() != b.len() {
                    first = a.len().cmp(&b.len());
                }
                first.then_with(|| compare_all(a, b))
            }
        }
    }

    /// Two values inside an array or object: by type where they differ, arrays by their number
    /// of elements and then element by element, objects by their number of pairs and then key,
    /// value, key, value in storage order, strings by their bytes (as the database's collation
    /// `C` orders them), numbers as numbers, `false` before `true`.
    fn compare_inner(&self, other: &Json<'_>) -> Ordering {
        match (self, other) {
            (Json::Array(a), Json::Array(b)) => a.len().cmp(&b.len()).then_with(|| compare_all(a, b)),
            (Json::Object(a), Json::Object(b)) => a.len().cmp(&b.len()).then_with(|| {
                a.iter()
                    .zip(b)
                    .map(|((ka, va), (kb, vb))| ka.as_bytes().cmp(kb.as_bytes()).then_with(|| va.compare_inner(vb)))
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal)
            }),
            (Json::String(a), Json::String(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Json::Number(a), Json::Number(b)) => Collate::Decimal.compare(a, b),
            (Json::Bool(a), Json::Bool(b)) => a.cmp(b),
            (Json::Null, Json::Null) => Ordering::Equal,
            (a, b) => a.rank().cmp(&b.rank()),
        }
    }
}

/// The elements of a whole value seen as an array, and whether it is a scalar on its own.
fn items_of<'j, 'a>(j: &'j Json<'a>) -> (&'j [Json<'a>], bool) {
    match j {
        Json::Array(v) => (v, false),
        scalar => (std::slice::from_ref(scalar), true),
    }
}

/// Elements pair by pair, the first that differs deciding.
fn compare_all(a: &[Json<'_>], b: &[Json<'_>]) -> Ordering {
    a.iter().zip(b).map(|(x, y)| x.compare_inner(y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

/// How deep arrays and objects may nest, as PostgreSQL's own limit is the stack's.
const JSON_DEPTH: u32 = 512;

struct JsonReader<'a> {
    s: &'a str,
    at: usize,
    depth: u32,
}

impl<'a> JsonReader<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn word(&mut self, w: &str, v: Json<'a>) -> Option<Json<'a>> {
        self.s[self.at..].starts_with(w).then(|| {
            self.at += w.len();
            v
        })
    }

    fn value(&mut self) -> Option<Json<'a>> {
        self.skip_spaces();
        match self.peek()? {
            b'{' => self.nested(Self::object),
            b'[' => self.nested(Self::array),
            b'"' => self.string().map(Json::String),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'n' => self.word("null", Json::Null),
            _ => self.number(),
        }
    }

    fn nested(&mut self, f: fn(&mut Self) -> Option<Json<'a>>) -> Option<Json<'a>> {
        self.depth += 1;
        if self.depth > JSON_DEPTH {
            return None;
        }
        let v = f(self);
        self.depth -= 1;
        v
    }

    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`, as JSON writes a number.
    fn number(&mut self) -> Option<Json<'a>> {
        let from = self.at;
        let digits = |r: &mut Self| {
            let start = r.at;
            while r.peek().is_some_and(|b| b.is_ascii_digit()) {
                r.at += 1;
            }
            r.at - start
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        let first = self.peek();
        let n = digits(self);
        if n == 0 || (first == Some(b'0') && n > 1) {
            return None;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if digits(self) == 0 {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return None;
            }
        }
        Some(Json::Number(&self.s[from..self.at]))
    }

    fn string(&mut self) -> Option<Cow<'a, str>> {
        self.at += 1;
        let from = self.at;
        let mut out: Option<String> = None;
        loop {
            let c = self.s[self.at..].chars().next()?;
            match c {
                '"' => break,
                '\\' => {
                    let o = out.get_or_insert_with(|| self.s[from..self.at].to_string());
                    self.at += 1;
                    let e = self.peek()?;
                    self.at += 1;
                    o.push(match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape()?,
                        _ => return None,
                    });
                }
                c if (c as u32) < 0x20 => return None,
                c => {
                    self.at += c.len_utf8();
                    if let Some(o) = out.as_mut() {
                        o.push(c);
                    }
                }
            }
        }
        let s = match out {
            Some(o) => Cow::Owned(o),
            None => Cow::Borrowed(&self.s[from..self.at]),
        };
        self.at += 1;
        Some(s)
    }

    /// The four hex digits after `\u`, and a second escape after a high surrogate.
    fn unicode_escape(&mut self) -> Option<char> {
        let hex4 = |r: &mut Self| {
            let h = r.s.get(r.at..r.at + 4)?;
            r.at += 4;
            u32::from_str_radix(h, 16).ok()
        };
        let hi = hex4(self)?;
        if (0xd800..0xdc00).contains(&hi) {
            if !self.s[self.at..].starts_with("\\u") {
                return None;
            }
            self.at += 2;
            let lo = hex4(self)?;
            if !(0xdc00..0xe000).contains(&lo) {
                return None;
            }
            return char::from_u32(0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00));
        }
        char::from_u32(hi)
    }

    fn array(&mut self) -> Option<Json<'a>> {
        self.at += 1;
        let mut items = Vec::new();
        self.skip_spaces();
        if self.peek()? == b']' {
            self.at += 1;
            return Some(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_spaces();
            match self.peek()? {
                b',' => self.at += 1,
                b']' => {
                    self.at += 1;
                    return Some(Json::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self) -> Option<Json<'a>> {
        self.at += 1;
        let mut pairs = Vec::new();
        self.skip_spaces();
        if self.peek()? == b'}' {
            self.at += 1;
        } else {
            loop {
                self.skip_spaces();
                if self.peek()? != b'"' {
                    return None;
                }
                let key = self.string()?;
                self.skip_spaces();
                if self.peek()? != b':' {
                    return None;
                }
                self.at += 1;
                pairs.push((key, self.value()?));
                self.skip_spaces();
                match self.peek()? {
                    b',' => self.at += 1,
                    b'}' => {
                        self.at += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        // Storage order, the last of equal keys kept: reversed, a stable sort keeps the last
        // written first among equal keys, and `dedup_by` keeps the first.
        pairs.reverse();
        pairs.sort_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.as_bytes().cmp(b.as_bytes())));
        pairs.dedup_by(|(a, _), (b, _)| a == b);
        Some(Json::Object(pairs))
    }
}
