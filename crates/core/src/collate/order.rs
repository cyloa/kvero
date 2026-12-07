//! Local's collations for values whose order lies in what they hold or in their type's
//! definition (PLAN section 9): enums in the order their values were declared, MySQL's sets by
//! their bits, PostgreSQL's addresses by family, network and mask, its arrays element by
//! element, its boxes by area, its ranges by their bounds, its composite values field by field
//! and its `jsonb` as `jsonb` orders; SQL Server's `uniqueidentifier` by its own byte order.
//!
//! A pinned column of such a type stays the text the server sent, and its collation carries in its name all it compares by: an enum's values,
//! the order of an array's elements or a composite's fields. So any connection to Local reads
//! the table without a side table of definitions: when SQLite meets a collation it does not
//! know, it asks the connection for it ([`Order::from_name`]), and the connection registers it
//! then. As with [`Collate`], a text that is not a value of the type comes after every one that
//! is, byte-wise.

use std::cmp::Ordering;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use self::array::PgArray;
use self::values::{Json, Range, box_area, compare_multiranges, compare_records, guid_key, parse_multirange, parse_record};
use super::{Collate, by_key, plain};
use crate::driver::{ColumnKind, TextRules};

pub use self::array::map_array_elements;

/// A collation that depends on its column's type, or a building block of one (the order of an
/// array's elements).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// Byte-wise, as SQLite's `BINARY`: the elements of an array whose type has no order of its
    /// own here (exact text, booleans as `f` and `t`, uuids, `bytea` in hex).
    Bytes,
    /// One of the fixed collations, for the elements of an array: numbers, dates and times,
    /// text by its server's rules.
    Collate(Collate),
    /// PostgreSQL's `inet` and `cidr`, as its `network_cmp` orders them: IPv4 before IPv6, then
    /// the bits both networks share, then the shorter mask first, then the whole address.
    Network,
    /// An enum: its values in the order they were declared, a text equal to one under the
    /// values' text rules taken as that value (MySQL compares a value with text by its
    /// collation).
    Enum(Arc<Labels>),
    /// A MySQL `SET`, by its number: each value is a bit, the first declared the lowest, as
    /// MySQL sorts sets.
    Set(Arc<Labels>),
    /// A PostgreSQL array in its text form (`{1,2,NULL}`, `{{"a b",c}}`, `[0:1]={1,2}`), as its
    /// `array_cmp` orders arrays: element by element in storage order, NULL after every value;
    /// then the one with fewer elements first; then fewer dimensions, smaller dimensions and
    /// smaller lower bounds. An array of boxes separates its elements by `;`.
    Array(Arc<Order>),
    /// SQL Server's `uniqueidentifier`, by its bytes in the order SQL Server sorts them: the
    /// last six first, the first four last.
    Guid,
    /// PostgreSQL's `box` (`(1,1),(0,0)`) by its area, as its `<`, `=` and `>` compare boxes.
    Box,
    /// A PostgreSQL range (`[1,5)`, `empty`) as its `range_cmp` orders them: an empty one
    /// first, then by the lower bound (an infinite one first; of equal values, an inclusive one
    /// first), then by the upper bound (an infinite one last; of equal values, an exclusive one
    /// first). The bounds compare by the element order.
    Range(Arc<Order>),
    /// A PostgreSQL multirange (`{[1,3),[5,7)}`): range by range, then fewer ranges first.
    Multirange(Arc<Order>),
    /// A PostgreSQL composite value (`(1,"a b",)`) as its `record_cmp` orders them: field by
    /// field, each by its order, NULL after every value.
    Record(Arc<Vec<Order>>),
    /// PostgreSQL's `jsonb`, as it orders values: an object after an array, an array after the
    /// scalars, and of those `null` first, then strings, numbers and booleans; arrays by their
    /// number of elements, objects by their number of pairs, then element by element or pair by
    /// pair in storage order (keys by length first). A scalar on its own sorts after an empty
    /// array and before every other.
    Jsonb,
}

impl Order {
    /// An enum of `values` in their declared order, matched under `rules`.
    pub fn enumeration(values: Vec<String>, rules: TextRules) -> Order {
        Order::Enum(Arc::new(Labels::new(values, rules)))
    }

    /// A MySQL set of `values` in their declared order, matched under `rules`.
    pub fn set(values: Vec<String>, rules: TextRules) -> Order {
        Order::Set(Arc::new(Labels::new(values, rules)))
    }

    /// An array whose elements compare by `element`.
    pub fn array(element: Order) -> Order {
        Order::Array(Arc::new(element))
    }

    /// A range whose bounds compare by `element`.
    pub fn range(element: Order) -> Order {
        Order::Range(Arc::new(element))
    }

    /// A multirange whose ranges' bounds compare by `element`.
    pub fn multirange(element: Order) -> Order {
        Order::Multirange(Arc::new(element))
    }

    /// A composite value whose fields compare by `fields`, in their order.
    pub fn record(fields: Vec<Order>) -> Order {
        Order::Record(Arc::new(fields))
    }

    /// The order of the elements of an array of `kind` whose text the server compares by
    /// `rules`: numbers as numbers, dates, times and intervals as what they mean, text by its
    /// rules, anything else byte-wise.
    pub fn element(kind: ColumnKind, rules: TextRules) -> Order {
        match kind {
            ColumnKind::Integer | ColumnKind::Float | ColumnKind::Decimal => Order::Collate(Collate::Decimal),
            _ => Collate::of(kind, rules).map_or(Order::Bytes, Order::Collate),
        }
    }

    /// The word a pinned column of this order is declared with before `TEXT`, so its type says
    /// what it is (`ENUM TEXT`); None for the orders that are only an array's elements'. None of
    /// them holds `INT`, which would give the column integer affinity.
    pub fn type_word(&self) -> Option<&'static str> {
        match self {
            Order::Network => Some("INET"),
            Order::Enum(_) => Some("ENUM"),
            // `SET` is a keyword of SQLite's.
            Order::Set(_) => Some("BITSET"),
            Order::Array(_) => Some("ARRAY"),
            Order::Guid => Some("GUID"),
            Order::Box => Some("BOX"),
            Order::Range(_) => Some("RANGE"),
            Order::Multirange(_) => Some("MULTIRANGE"),
            Order::Record(_) => Some("RECORD"),
            Order::Jsonb => Some("JSONB"),
            Order::Bytes | Order::Collate(_) => None,
        }
    }

    /// The collation's name, which holds all it compares by: `inet`, `guid`, `box`,
    /// `jsonb`; `enum_` and `set_` with the rules their values match under (`x` for exactly,
    /// else the text collation's name without its underscores, `ciaipad`) and each value in hex,
    /// in their declared order (`enum_x_736164_6f6b`); `array_`, `range_` and `multirange_` and
    /// the order of their elements (`array_decimal`, `array_binary`, `range_date`,
    /// `array_enum_x_…`); `record` and, for each field, `_`, the length of its order's name and
    /// that name (`record_7_decimal_6_binary`). Hex keeps the name a plain identifier whatever
    /// the values hold, and SQLite's names ignore case, as hex does.
    pub fn name(&self) -> String {
        match self {
            Order::Bytes => "binary".into(),
            Order::Collate(c) => c.name(),
            Order::Network => "inet".into(),
            Order::Enum(l) => format!("enum_{}", l.encoded()),
            Order::Set(l) => format!("set_{}", l.encoded()),
            Order::Array(e) => format!("array_{}", e.name()),
            Order::Guid => "guid".into(),
            Order::Box => "box".into(),
            Order::Range(e) => format!("range_{}", e.name()),
            Order::Multirange(e) => format!("multirange_{}", e.name()),
            Order::Record(fields) => {
                let mut out = "record".to_string();
                for f in fields.iter() {
                    let name = f.name();
                    out.push_str(&format!("_{}_{name}", name.len()));
                }
                out
            }
            Order::Jsonb => "jsonb".into(),
        }
    }

    /// The order a collation's name ([`Order::name`]) stands for, in any case; None for a name
    /// that is none of these, or that holds more than [`NAME_DEPTH`] orders within orders (a
    /// name typed into a query can be any length, and reading it must not overflow the stack).
    pub fn from_name(name: &str) -> Option<Order> {
        Order::from_lower_name(&name.to_ascii_lowercase(), NAME_DEPTH)
    }

    /// [`Order::from_name`] of a lower-cased name, with `depth` levels of orders left.
    fn from_lower_name(lower: &str, depth: usize) -> Option<Order> {
        let depth = depth.checked_sub(1)?;
        match lower {
            "binary" => return Some(Order::Bytes),
            "inet" => return Some(Order::Network),
            "guid" => return Some(Order::Guid),
            "box" => return Some(Order::Box),
            "jsonb" => return Some(Order::Jsonb),
            _ => {}
        }
        if let Some(rest) = lower.strip_prefix("array_") {
            return Order::from_lower_name(rest, depth).map(Order::array);
        }
        if let Some(rest) = lower.strip_prefix("range_") {
            return Order::from_lower_name(rest, depth).map(Order::range);
        }
        if let Some(rest) = lower.strip_prefix("multirange_") {
            return Order::from_lower_name(rest, depth).map(Order::multirange);
        }
        if let Some(rest) = lower.strip_prefix("record") {
            return record_fields(rest, depth).map(Order::record);
        }
        if let Some(rest) = lower.strip_prefix("enum_") {
            return Labels::decode(rest).map(|l| Order::Enum(Arc::new(l)));
        }
        if let Some(rest) = lower.strip_prefix("set_") {
            return Labels::decode(rest).map(|l| Order::Set(Arc::new(l)));
        }
        Collate::all().into_iter().find(|c| c.name() == lower).map(Order::Collate)
    }

    /// Compares two texts. The order is total, as SQLite needs: texts that are not values of
    /// the type come after those that are, byte-wise.
    pub fn compare(&self, a: &str, b: &str) -> Ordering {
        match self {
            Order::Bytes => a.cmp(b),
            Order::Collate(c) => c.compare(a, b),
            Order::Network => by_key(a, b, Inet::parse),
            Order::Enum(l) => by_key(a, b, |s| l.position(s)),
            Order::Set(l) => by_key(a, b, |s| l.bits(s)),
            Order::Array(e) => {
                let delimiter = if **e == Order::Box { b';' } else { b',' };
                by_parse(a, b, |s| PgArray::parse(s, delimiter), |x, y| x.compare(y, e))
            }
            Order::Guid => by_key(a, b, guid_key),
            Order::Box => by_key(a, b, box_area),
            Order::Range(e) => by_parse(a, b, Range::parse, |x, y| x.compare(y, e)),
            Order::Multirange(e) => by_parse(a, b, parse_multirange, |x, y| compare_multiranges(x, y, e)),
            Order::Record(fields) => {
                let read = |s| parse_record(s).filter(|f| f.len() == fields.len());
                by_parse(a, b, read, |x, y| compare_records(x, y, fields))
            }
            Order::Jsonb => by_parse(a, b, Json::parse, |x, y| x.compare(y)),
        }
    }
}

/// How many orders within orders a collation's name may hold, the outermost counted: far more
/// than the PostgreSQL driver makes (it follows types over types 8 deep), few enough that
/// reading, comparing and dropping one stays well within any thread's stack.
const NAME_DEPTH: usize = 32;

/// Values read by `parse` and compared by `cmp`, texts that are none after, byte-wise: as
/// [`by_key`], for values that borrow from their text.
fn by_parse<'s, T>(a: &'s str, b: &'s str, parse: impl Fn(&'s str) -> Option<T>, cmp: impl Fn(&T, &T) -> Ordering) -> Ordering {
    match (parse(a), parse(b)) {
        (Some(x), Some(y)) => cmp(&x, &y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// The fields of a `record` collation's name after `record`: `_`, the length of a field's
/// order's name, `_`, that name, for each field.
fn record_fields(mut rest: &str, depth: usize) -> Option<Vec<Order>> {
    let mut fields = Vec::new();
    while !rest.is_empty() {
        let r = rest.strip_prefix('_')?;
        let (len, r) = r.split_once('_')?;
        let len: usize = len.parse().ok()?;
        let name = r.get(..len)?;
        fields.push(Order::from_lower_name(name, depth)?);
        rest = &r[len..];
    }
    Some(fields)
}

// ---------------------------------------------------------------------------------------------
// Enums and sets

/// The values of an enum or set in the order they were declared, and the text rules a text is
/// matched against them under.
#[derive(Debug)]
pub struct Labels {
    values: Vec<String>,
    rules: TextRules,
    /// The positions of `values` in the order of `rules`, the first declared first among equal
    /// ones, to find a value by binary search.
    sorted: Vec<usize>,
}

impl PartialEq for Labels {
    fn eq(&self, other: &Labels) -> bool {
        self.values == other.values && self.rules == other.rules
    }
}

impl Eq for Labels {}

impl Labels {
    /// Keeps the rules as they apply ([`plain`]): a part of them that does not apply (Unicode's
    /// alphabet under `utf8mb4_0900_as_cs`, which ignores neither case nor accents) changes no
    /// comparison, and the collation's name, which names only the parts that apply, reads back
    /// to the same labels.
    pub fn new(values: Vec<String>, rules: TextRules) -> Labels {
        let rules = plain(rules);
        let text = Collate::Text(rules);
        let mut sorted: Vec<usize> = (0..values.len()).collect();
        sorted.sort_by(|&x, &y| text.compare(&values[x], &values[y]).then(x.cmp(&y)));
        Labels { values, rules, sorted }
    }

    /// The declared position of the value `s` is, under the rules.
    fn position(&self, s: &str) -> Option<usize> {
        let text = Collate::Text(self.rules);
        let at = self.sorted.partition_point(|&i| text.compare(&self.values[i], s) == Ordering::Less);
        let i = *self.sorted.get(at)?;
        (text.compare(&self.values[i], s) == Ordering::Equal).then_some(i)
    }

    /// The number of a set's text, its members separated by commas (MySQL writes them in their
    /// declared order): the bit of each member, the first declared the lowest. The empty text is
    /// the empty set.
    fn bits(&self, s: &str) -> Option<u128> {
        if s.is_empty() {
            return Some(0);
        }
        s.split(',').try_fold(0u128, |bits, member| {
            let i = self.position(member)?;
            (i < 128).then(|| bits | 1 << i)
        })
    }

    /// The part of the collation's name after `enum_` or `set_`. The rules are plain, so `x`
    /// stands for every rules value that compares exactly.
    fn encoded(&self) -> String {
        let mut out = if self.rules == TextRules::EXACT { "x".to_string() } else { Collate::Text(self.rules).name().replace('_', "") };
        for v in &self.values {
            out.push('_');
            for b in v.bytes() {
                out.push_str(&format!("{b:02x}"));
            }
        }
        out
    }

    /// What [`Labels::encoded`] wrote, lower-cased.
    fn decode(s: &str) -> Option<Labels> {
        let mut parts = s.split('_');
        let rules = match parts.next()? {
            "x" => TextRules::EXACT,
            token => Collate::all().into_iter().find_map(|c| match c {
                Collate::Text(r) if c.name().replace('_', "") == token => Some(r),
                _ => None,
            })?,
        };
        let values = parts.map(unhex).collect::<Option<Vec<String>>>()?;
        Some(Labels::new(values, rules))
    }
}

/// The text whose UTF-8 bytes `hex` spells, two lower-case digits each.
fn unhex(hex: &str) -> Option<String> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

// ---------------------------------------------------------------------------------------------
// Addresses

/// An `inet` or `cidr` as PostgreSQL writes it: an IPv4 or IPv6 address, then optionally `/`
/// and the mask's length (an `inet` without one is a single host, all bits).
#[derive(Debug, PartialEq, Eq)]
struct Inet {
    v6: bool,
    /// The address's bits from the left: an IPv4 address in the top 32.
    addr: u128,
    bits: u32,
}

impl Inet {
    fn parse(s: &str) -> Option<Inet> {
        let t = s.trim();
        let (address, mask) = match t.split_once('/') {
            Some((a, m)) if !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) => (a, Some(m.parse::<u32>().ok()?)),
            Some(_) => return None,
            None => (t, None),
        };
        let (v6, addr, max) = match address.parse::<Ipv4Addr>() {
            Ok(v4) => (false, u128::from(u32::from(v4)) << 96, 32),
            Err(_) => (true, u128::from(address.parse::<Ipv6Addr>().ok()?), 128),
        };
        let bits = mask.unwrap_or(max);
        (bits <= max).then_some(Inet { v6, addr, bits })
    }

    /// The first `n` bits of the address.
    fn prefix(&self, n: u32) -> u128 {
        if n == 0 { 0 } else { self.addr >> (128 - n) }
    }
}

/// PostgreSQL's `network_cmp`: the family, then the bits of the shorter mask, then the mask's
/// length, then the whole address. So `10.0.0.1/8` comes before `10.0.0.0/16` (the same first 8
/// bits, the shorter mask), and `10.0.0.0/8` before `10.0.0.1/8` (the address decides).
impl Ord for Inet {
    fn cmp(&self, other: &Inet) -> Ordering {
        let n = self.bits.min(other.bits);
        self.v6
            .cmp(&other.v6)
            .then_with(|| self.prefix(n).cmp(&other.prefix(n)))
            .then_with(|| self.bits.cmp(&other.bits))
            .then_with(|| self.addr.cmp(&other.addr))
    }
}

impl PartialOrd for Inet {
    fn partial_cmp(&self, other: &Inet) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// PostgreSQL's arrays, and the values read from their text beyond those above.
mod array;
mod values;

#[cfg(test)]
mod tests;
