//! The cell viewer's pretty-printers: JSON and XML re-indented when they parse, and bytes as a
//! hex dump. Text in, text out, nothing drawn: the pane ([`super::CellViewer`]) shows what they
//! give. As they write, they note the colour of each part of the text: an editor [`Class`], so
//! a value is coloured as code is.
//!
//! A pretty-printed value can be far longer than the value itself, so the formatters keep only
//! the start the pane shows ([`Capped`]); one nested more than [`MAX_DEPTH`] levels is shown as
//! written, since its indentation alone would grow with the square of the depth. They read the
//! value a byte at a time and copy what they keep a stretch at a time: 32 MB of JSON formats in
//! about a tenth of a second.
//!
//! Formatting XML leaves alone whitespace that may be part of its text: an element marked
//! `xml:space="preserve"`, and one with text next to its child elements, is shown as written.

use std::ops::Range;

use kvero_core::driver::{Column, ColumnKind};
use kvero_core::showplan::{self, Plan};
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::Class;

use super::Body;
use crate::fmt::size;

/// Stretches of a text in a colour of their own, by byte, in order; the rest is in the text
/// colour. The offsets take 32 bits, as the viewer shows less than 4 GB: a value of millions of
/// lines has as many stretches as bytes of punctuation, numbers and strings.
pub type Paints = Vec<(Range<u32>, Paint)>;

/// The colour of a stretch: a syntax class, as code is coloured, or the theme's warning colour
/// (a plan's warnings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    Code(Class),
    Warning,
}

impl From<Class> for Paint {
    fn from(c: Class) -> Paint {
        Paint::Code(c)
    }
}

impl Paint {
    /// Its colour in `t`; `None` for the text colour.
    pub fn color(self, t: &Theme) -> Option<u32> {
        match self {
            Paint::Code(c) => c.color(t),
            Paint::Warning => Some(t.warn),
        }
    }
}

/// Levels of nesting pretty-printed at most. Each level indents its lines by two more spaces,
/// so deeper values would format into text that is mostly blanks, and far longer than the value.
pub const MAX_DEPTH: usize = 100;

/// JSON or XML pretty-printed when the column or the value looks like it and it parses, cut at
/// `cap` bytes, with its colours; with `plans`, SQL Server's plan XML as its plan
/// ([`super::plan`]); else the text as it is. The note says when the formatting was
/// cut, or why a value that parses is not pretty-printed.
pub(super) fn text(col: &Column, t: &str, cap: usize, plans: bool) -> (String, Paints, Body, Option<String>) {
    let trimmed = t.trim();
    let json_like =
        col.kind == ColumnKind::Json || ((trimmed.starts_with('{') && trimmed.ends_with('}')) || (trimmed.starts_with('[') && trimmed.ends_with(']')));
    let xml_like = col.type_name.to_ascii_lowercase().contains("xml") || (trimmed.starts_with('<') && trimmed.ends_with('>'));
    // SQL Server's plan as its steps, where it has any.
    if plans
        && xml_like
        && showplan::is_showplan(trimmed)
        && let Some(p) = Plan::read(trimmed).filter(|p| p.statements.iter().any(|s| !s.steps.is_empty()))
    {
        let f = super::plan::plan(&p, cap);
        let cut = (f.text.len() < f.len).then(|| format!("Showing the first {} of the plan's {}", size(f.text.len()), size(f.len)));
        return (f.text, f.paints, Body::Plan, cut);
    }
    let mut done = Err(Unformatted::Invalid);
    if json_like {
        done = pretty_json(trimmed, cap).map(|f| (f, Body::Json));
    }
    if xml_like && done == Err(Unformatted::Invalid) {
        done = pretty_xml(trimmed, cap).map(|f| (f, Body::Xml));
    }
    match done {
        Ok((f, body)) => {
            let cut = (f.text.len() < f.len).then(|| format!("Showing the first {} of {} pretty-printed", size(f.text.len()), size(f.len)));
            (f.text, f.paints, body, cut)
        }
        Err(Unformatted::TooDeep) => (t.to_string(), Vec::new(), Body::Plain, Some(format!("Not pretty-printed: nested more than {MAX_DEPTH} levels deep"))),
        Err(Unformatted::Invalid) => (t.to_string(), Vec::new(), Body::Plain, None),
    }
}

/// Pretty-printed text: its start, up to the cap it was made for, and the colours of that start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// The bytes all of it takes: more than `text` holds when it was cut.
    pub len: usize,
    pub paints: Paints,
}

/// Why a value is not pretty-printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unformatted {
    /// It is not JSON (or XML).
    Invalid,
    /// It parses, but nests deeper than [`MAX_DEPTH`].
    TooDeep,
}

/// Where a formatter writes: it keeps the first `cap` bytes and only counts the rest, so a
/// small value that formats into far more text than the pane shows costs no more than the cap.
/// The colours it is told are kept for the bytes it keeps.
pub(super) struct Capped {
    text: String,
    cap: usize,
    /// The bytes written so far, kept or not.
    len: usize,
    paints: Paints,
}

impl Capped {
    pub(super) fn new(cap: usize, hint: usize) -> Capped {
        Capped { text: String::with_capacity(hint.min(cap)), cap, len: 0, paints: Vec::new() }
    }

    /// Bytes `r` of what is written are in `class`, as far as they are kept; one stretch with
    /// the one before when they touch and are in the same class.
    pub(super) fn paint(&mut self, r: Range<usize>, class: impl Into<Paint>) {
        let class = class.into();
        let end = r.end.min(self.text.len());
        if r.start >= end {
            return;
        }
        let (start, end) = (r.start as u32, end as u32);
        match self.paints.last_mut() {
            Some((last, c)) if *c == class && last.end == start => last.end = end,
            _ => self.paints.push((start..end, class)),
        }
    }

    /// What was written from byte `from` on is in `class`.
    pub(super) fn paint_from(&mut self, from: usize, class: impl Into<Paint>) {
        self.paint(from..self.len, class);
    }

    /// Writes `src[r]` with the colours of `colors` (stretches of `src`, in order) that lie in
    /// it. `next` is the first stretch not passed yet: the stretches are written in the order of
    /// `src`, so each is looked at once.
    fn push_colored(&mut self, src: &str, r: Range<usize>, colors: &Paints, next: &mut usize) {
        let at = self.len;
        self.push_str(&src[r.clone()]);
        while let Some((c, class)) = colors.get(*next) {
            let (start, end) = (c.start as usize, c.end as usize);
            if start >= r.start && end > r.end {
                break;
            }
            if start >= r.start {
                self.paint(at + start - r.start..at + end - r.start, *class);
            }
            *next += 1;
        }
    }

    /// The bytes written so far, kept or not: where the next one goes.
    pub(super) fn written(&self) -> usize {
        self.len
    }

    pub(super) fn push_str(&mut self, s: &str) {
        // Once something did not fit, nothing after it is kept either.
        if self.len == self.text.len() {
            let mut fit = s.len().min(self.cap - self.text.len());
            while !s.is_char_boundary(fit) {
                fit -= 1;
            }
            self.text.push_str(&s[..fit]);
        }
        self.len = self.len.saturating_add(s.len());
    }

    /// A line break and the indentation of `depth` levels, two spaces each.
    fn newline(&mut self, depth: usize) {
        let n = 1 + 2 * depth;
        if self.len == self.text.len() {
            let fit = n.min(self.cap - self.text.len());
            if fit > 0 {
                self.text.push('\n');
                self.text.extend(std::iter::repeat_n(' ', fit - 1));
            }
        }
        self.len = self.len.saturating_add(n);
    }

    /// Keeps nothing more: for a value that will not be shown formatted but has to be read to
    /// its end to know whether it parses.
    fn stop(&mut self) {
        self.cap = self.text.len();
    }

    pub(super) fn done(self) -> Formatted {
        Formatted { text: self.text, len: self.len, paints: self.paints }
    }
}

/// JSON re-indented by two spaces, its first `cap` bytes; [`Unformatted::Invalid`] when it is
/// not JSON (brackets that do not match, a string that does not end, text between values that
/// is no JSON value).
pub fn pretty_json(s: &str, cap: usize) -> Result<Formatted, Unformatted> {
    use Unformatted::Invalid;
    let b = s.as_bytes();
    let mut out = Capped::new(cap, s.len() + s.len() / 4);
    let mut stack: Vec<u8> = Vec::new();
    let mut deep = false;
    // Whether a value has been written since the last `,`, `:` or opening bracket.
    let mut have_value = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'"' => {
                if have_value {
                    return Err(Invalid);
                }
                // To the first quote no backslash escapes, on the same line.
                let mut end = i + 1;
                loop {
                    end += b[end..].iter().position(|&d| matches!(d, b'"' | b'\\' | b'\n')).ok_or(Invalid)?;
                    match b[end] {
                        b'"' => break,
                        b'\\' => end = (end + 2).min(b.len()),
                        _ => return Err(Invalid),
                    }
                }
                end += 1;
                let at = out.len;
                out.push_str(&s[i..end]);
                // A key loses this when its colon comes.
                out.paint_from(at, Class::String);
                have_value = true;
                i = end;
            }
            b'{' | b'[' => {
                if have_value {
                    return Err(Invalid);
                }
                let close = if c == b'{' { b'}' } else { b']' };
                // An empty object or array stays on its line.
                let next = after_space(s, i + 1);
                let at = out.len;
                if b.get(next) == Some(&close) {
                    out.push_str(if c == b'{' { "{}" } else { "[]" });
                    out.paint_from(at, Class::Punctuation);
                    have_value = true;
                    i = next + 1;
                    continue;
                }
                out.push_str(&s[i..i + 1]);
                out.paint_from(at, Class::Punctuation);
                stack.push(close);
                if stack.len() > MAX_DEPTH {
                    // It will be shown as written, if it turns out to be JSON.
                    deep = true;
                    out.stop();
                }
                out.newline(stack.len());
                have_value = false;
                i = next;
            }
            b'}' | b']' => {
                if stack.pop() != Some(c) || !have_value {
                    return Err(Invalid);
                }
                out.newline(stack.len());
                let at = out.len;
                out.push_str(&s[i..i + 1]);
                out.paint_from(at, Class::Punctuation);
                have_value = true;
                i += 1;
            }
            b',' => {
                if stack.is_empty() || !have_value {
                    return Err(Invalid);
                }
                let at = out.len;
                out.push_str(",");
                out.paint_from(at, Class::Punctuation);
                out.newline(stack.len());
                have_value = false;
                i += 1;
            }
            b':' => {
                if stack.last() != Some(&b'}') || !have_value {
                    return Err(Invalid);
                }
                // The string just written is a key, which keeps the text colour.
                let at = out.len;
                if out.paints.last().is_some_and(|(r, class)| *class == Paint::Code(Class::String) && r.end as usize == at) {
                    out.paints.pop();
                }
                out.push_str(": ");
                out.paint(at..at + 1, Class::Punctuation);
                have_value = false;
                i += 1;
            }
            c if c == b'-' || c.is_ascii_alphanumeric() => {
                // A number, true, false or null.
                if have_value {
                    return Err(Invalid);
                }
                let end = i + 1 + b[i + 1..].iter().position(|&d| !(d.is_ascii_alphanumeric() || matches!(d, b'.' | b'+' | b'-'))).unwrap_or(b.len() - i - 1);
                let word = &s[i..end];
                let literal = matches!(word, "true" | "false" | "null");
                if !literal && word.parse::<f64>().is_err() {
                    return Err(Invalid);
                }
                let at = out.len;
                out.push_str(word);
                if literal {
                    out.paint_from(at, Class::Keyword);
                } else if word.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
                    // As far as it is digits, signs, points and exponents: the check above
                    // also lets `-inf` through, which is no JSON number.
                    let n = word.find(|c: char| !matches!(c, '-' | '+' | '.' | 'e' | 'E' | '0'..='9')).unwrap_or(word.len());
                    out.paint(at..at + n, Class::Number);
                }
                have_value = true;
                i = end;
            }
            // Space between values, or no JSON.
            _ => match after_space(s, i) {
                next if next > i => i = next,
                _ => return Err(Invalid),
            },
        }
    }
    if !(stack.is_empty() && have_value && s.starts_with(['{', '['])) {
        return Err(Invalid);
    }
    if deep {
        return Err(Unformatted::TooDeep);
    }
    Ok(out.done())
}

/// Where the white space at byte `i` of `s` ends (`i` when there is none): ASCII's a byte at a
/// time, and what else Unicode counts as white space.
fn after_space(s: &str, mut i: usize) -> usize {
    let b = s.as_bytes();
    while let Some(&c) = b.get(i) {
        if c.is_ascii_whitespace() || c == 0x0b {
            i += 1;
        } else if let Some(ch) = s[i..].chars().next().filter(|ch| !ch.is_ascii() && ch.is_whitespace()) {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

/// XML re-indented by two spaces, an element holding only text on one line, its first `cap`
/// bytes; [`Unformatted::Invalid`] when the tags do not nest.
///
/// Where whitespace may be part of the text the XML stays as written, since a line break put
/// there would change the text: in an element marked `xml:space="preserve"`, with all it holds
/// (a child that sets `xml:space="default"` too, as its lines would sit among text whose layout
/// counts), and in an element, or a value, that has text next to elements, comments or CDATA.
pub fn pretty_xml(s: &str, cap: usize) -> Result<Formatted, Unformatted> {
    use Unformatted::Invalid;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Open,
        Close,
        Single,
        Text,
    }
    struct Tok {
        kind: Kind,
        /// Where it is in the value.
        at: Range<usize>,
        /// For an opening tag, the index of its closing tag.
        close: usize,
    }
    // The colours of `tag` at byte `at` of the value: `<` with the `/`, `?` or `!` after it,
    // the name, and up to the first `>` outside quotes the quoted values, `=`, `/` and `?`, and
    // that `>`. A comment or CDATA is read as a tag too.
    fn tag_colors(tag: &str, at: usize, out: &mut Paints) {
        let b = tag.as_bytes();
        let at = at as u32;
        let mut i = 1;
        while i < b.len() && matches!(b[i], b'/' | b'?' | b'!') {
            i += 1;
        }
        out.push((at..at + i as u32, Class::Punctuation.into()));
        let name = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'>' | b'/') {
            i += 1;
        }
        if i > name {
            out.push((at + name as u32..at + i as u32, Class::Keyword.into()));
        }
        while i < b.len() && b[i] != b'>' {
            if b[i] == b'"' || b[i] == b'\'' {
                let (q, start) = (b[i], i);
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.push((at + start as u32..at + i as u32, Class::String.into()));
            } else {
                if matches!(b[i], b'/' | b'?' | b'=') {
                    out.push((at + i as u32..at + i as u32 + 1, Class::Punctuation.into()));
                }
                i += 1;
            }
        }
        if i < b.len() {
            out.push((at + i as u32..at + i as u32 + 1, Class::Punctuation.into()));
        }
    }
    // The tag's name, what follows `<` or `</` up to space, `/` or `>`, and what comes after it.
    fn name(tag: &str) -> (&str, &str) {
        let t = tag.trim_start_matches('<').trim_start_matches('/');
        t.split_at(t.find(|c: char| c.is_whitespace() || c == '/' || c == '>').unwrap_or(t.len()))
    }
    // The value of the attribute `want` in an opening tag.
    fn attr<'a>(tag: &'a str, want: &str) -> Option<&'a str> {
        let (_, mut rest) = name(tag);
        loop {
            rest = rest.trim_start();
            let end = rest.find(|c: char| c == '=' || c.is_whitespace() || c == '/' || c == '>')?;
            let key = &rest[..end];
            rest = rest[end..].trim_start().strip_prefix('=')?.trim_start();
            let quote = rest.chars().next().filter(|&c| c == '"' || c == '\'')?;
            let len = rest[1..].find(quote)?;
            if key == want {
                return Some(&rest[1..1 + len]);
            }
            rest = &rest[len + 2..];
        }
    }
    let mut toks: Vec<Tok> = Vec::new();
    // The tags' colours, by byte of the value, in order. The value is shown, so it fits 32 bits.
    let mut colors: Paints = Vec::new();
    let mut at = 0;
    while at < s.len() {
        let rest = &s[at..];
        let (kind, len) = if let Some(r) = rest.strip_prefix("<!--") {
            (Kind::Single, r.find("-->").ok_or(Invalid)? + 4 + 3)
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            (Kind::Single, r.find("]]>").ok_or(Invalid)? + 9 + 3)
        } else if rest.starts_with('<') {
            // The tag ends at the first `>` outside quotes, all of them ASCII.
            let (mut quote, mut end) = (None, None);
            for (i, &c) in rest.as_bytes().iter().enumerate().skip(1) {
                match (quote, c) {
                    (None, b'"' | b'\'') => quote = Some(c),
                    (Some(q), c) if c == q => quote = None,
                    (None, b'>') => {
                        end = Some(i + 1);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end.ok_or(Invalid)?;
            let tag = &rest[..end];
            let kind = if tag.starts_with("</") {
                Kind::Close
            } else if tag.ends_with("/>") || tag.starts_with("<?") || tag.starts_with("<!") {
                Kind::Single
            } else {
                Kind::Open
            };
            (kind, end)
        } else {
            (Kind::Text, rest.find('<').unwrap_or(rest.len()))
        };
        if kind != Kind::Text {
            tag_colors(&rest[..len], at, &mut colors);
        }
        // Whitespace alone between tags is layout, which formatting replaces.
        if kind != Kind::Text || !rest[..len].trim().is_empty() {
            toks.push(Tok { kind, at: at..at + len, close: 0 });
        }
        at += len;
    }
    // Each opening tag learns where its element ends; tags that do not nest are no XML.
    let mut open: Vec<usize> = Vec::new();
    for i in 0..toks.len() {
        match toks[i].kind {
            Kind::Open => open.push(i),
            Kind::Close => {
                let o = open.pop().ok_or(Invalid)?;
                if name(&s[toks[o].at.clone()]).0 != name(&s[toks[i].at.clone()]).0 {
                    return Err(Invalid);
                }
                toks[o].close = i;
            }
            _ => {}
        }
    }
    if !open.is_empty() || toks.is_empty() {
        return Err(Invalid);
    }
    // Whether the tokens from `from` up to `to`, an element's content or the whole value, have
    // text next to anything else.
    let mixed = |from: usize, to: usize| {
        let (mut text, mut other) = (false, false);
        let mut k = from;
        while k < to {
            match toks[k].kind {
                Kind::Text => text = true,
                Kind::Open => {
                    other = true;
                    k = toks[k].close;
                }
                _ => other = true,
            }
            k += 1;
        }
        text && other
    };
    let src = |k: usize| &s[toks[k].at.clone()];
    // Token `k` without the whitespace at its ends.
    let trimmed = |k: usize| {
        let t = src(k);
        let start = toks[k].at.start + t.len() - t.trim_start().len();
        start..start + t.trim().len()
    };
    let mut out = Capped::new(cap, s.len() + s.len() / 4);
    if mixed(0, toks.len()) {
        out.push_colored(s, 0..s.len(), &colors, &mut 0);
        return Ok(out.done());
    }
    // The first colour not written yet.
    let mut next = 0;
    // Bytes `r` of the value with their colours on a line at `depth`; the first line starts the
    // text.
    let line = |out: &mut Capped, next: &mut usize, depth: usize, r: Range<usize>| {
        if out.len > 0 {
            out.newline(depth);
        }
        out.push_colored(s, r, &colors, next);
    };
    let mut depth = 0;
    let mut i = 0;
    while i < toks.len() {
        match toks[i].kind {
            Kind::Open => {
                let close = toks[i].close;
                if attr(src(i), "xml:space").is_some_and(|v| v.trim() == "preserve") || mixed(i + 1, close) {
                    line(&mut out, &mut next, depth, toks[i].at.start..toks[close].at.end);
                    i = close + 1;
                    continue;
                }
                // `<a>text</a>` on one line.
                if close == i + 2 && toks[i + 1].kind == Kind::Text {
                    line(&mut out, &mut next, depth, toks[i].at.clone());
                    out.push_str(src(i + 1).trim());
                    out.push_colored(s, toks[close].at.clone(), &colors, &mut next);
                    i = close + 1;
                    continue;
                }
                line(&mut out, &mut next, depth, toks[i].at.clone());
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Unformatted::TooDeep);
                }
            }
            Kind::Close => {
                depth -= 1;
                line(&mut out, &mut next, depth, toks[i].at.clone());
            }
            Kind::Single => line(&mut out, &mut next, depth, toks[i].at.clone()),
            Kind::Text => line(&mut out, &mut next, depth, trimmed(i)),
        }
        i += 1;
    }
    Ok(out.done())
}

/// Bytes as a hex dump: offset, 16 bytes in hex in two groups of 8, and the printable ASCII.
pub fn hex_dump(b: &[u8]) -> String {
    hex_dump_by(b, 16)
}

/// The characters a hex dump line of `per_row` bytes takes.
pub fn hex_line_chars(per_row: usize) -> usize {
    10 + per_row * 3 + usize::from(per_row == 16) + 2 + per_row
}

/// A hex dump with `per_row` bytes a line (16 split into two groups of 8, or fewer for a narrow
/// pane).
pub fn hex_dump_by(b: &[u8], per_row: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let per_row = per_row.max(1);
    let mut out = String::with_capacity(b.len() / per_row * hex_line_chars(per_row) + 80);
    for (i, row) in b.chunks(per_row).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:08x}  ", i * per_row));
        for k in 0..per_row {
            match row.get(k) {
                Some(&v) => {
                    out.push(HEX[(v >> 4) as usize] as char);
                    out.push(HEX[(v & 15) as usize] as char);
                    out.push(' ');
                }
                None => out.push_str("   "),
            }
            if k == 7 && per_row == 16 {
                out.push(' ');
            }
        }
        out.push(' ');
        out.push('|');
        out.extend(row.iter().map(|&v| if (0x20..0x7f).contains(&v) { v as char } else { '.' }));
        out.push('|');
    }
    if b.is_empty() {
        out.push_str("(no bytes)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::{CellViewer, Format, shown};
    use kvero_core::value::Cell;

    /// What the tests show whole, and format up to: 256 KB.
    const SHOW: usize = 256 * 1024;

    fn col(kind: ColumnKind, ty: &str) -> Column {
        Column::new("v", ty, kind)
    }

    #[test]
    fn json_is_pretty_printed_when_it_is_json() {
        let p = pretty_json(r#"{"a":1,"b":[true,null,"x,\"y"],"c":{},"d":[ ]}"#, SHOW).unwrap().text;
        assert_eq!(p, "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null,\n    \"x,\\\"y\"\n  ],\n  \"c\": {},\n  \"d\": []\n}");
        assert_eq!(pretty_json("[1, -2.5e3]", SHOW).unwrap().text, "[\n  1,\n  -2.5e3\n]");
        for bad in ["{\"a\":1", "{\"a\" 1}", "[1,]", "{\"a\":nope}", "[1 2]", "{]", "\"just a string\""] {
            assert_eq!(pretty_json(bad, SHOW), Err(Unformatted::Invalid), "{bad}");
        }
        // Strings to their unescaped quote, whatever they hold; any white space between values.
        let p = pretty_json("{\"a\":\"é\\\"ü\\\\\",\"b\":[\u{a0}1\u{2003}],\"c\":\"x\\\ny\"}", SHOW).unwrap().text;
        assert_eq!(p, "{\n  \"a\": \"é\\\"ü\\\\\",\n  \"b\": [\n    1\n  ],\n  \"c\": \"x\\\ny\"\n}");
        for bad in ["[\"x\\", "[\"x\\\"]", "[\"a\nb\"]", "[1é]", "[é]", "[1]x"] {
            assert_eq!(pretty_json(bad, SHOW), Err(Unformatted::Invalid), "{bad:?}");
        }
        let s = shown(&col(ColumnKind::Json, "jsonb"), Cell::Text(r#"{"k": "v"}"#), SHOW);
        assert_eq!((s.format(), s.text.as_str()), (Format::Json, "{\n  \"k\": \"v\"\n}"));
        assert_eq!((s.kind, s.note), (Some("JSON"), "pretty-printed"));
        // Text that only looks like JSON stays as it is.
        let s = shown(&col(ColumnKind::Text, "text"), Cell::Text("[not json]"), SHOW);
        assert_eq!((s.format(), s.text.as_str()), (Format::Plain, "[not json]"));
    }

    #[test]
    fn xml_is_pretty_printed_when_it_nests() {
        let x = r#"<?xml version="1.0"?><order id="7" note="a>b"><line qty="2">Tea</line><line/><!-- x --><empty></empty></order>"#;
        let p = pretty_xml(x, SHOW).unwrap().text;
        assert_eq!(
            p,
            "<?xml version=\"1.0\"?>\n<order id=\"7\" note=\"a>b\">\n  <line qty=\"2\">Tea</line>\n  <line/>\n  <!-- x -->\n  <empty>\n  </empty>\n</order>"
        );
        assert_eq!(pretty_xml("<a><b></a></b>", SHOW), Err(Unformatted::Invalid));
        assert_eq!(pretty_xml("<a>", SHOW), Err(Unformatted::Invalid));
        let s = shown(&col(ColumnKind::Other, "xml"), Cell::Text("<a><b>1</b></a>"), SHOW);
        assert_eq!(s.format(), Format::Xml);
    }

    /// A cell can hold anything, and a panic while it is shown ends the app. So every text of a
    /// few odd pieces is shown, as each kind of column and cut at a few places: a second `<`
    /// before a name of several bytes a character (`<<é>`) once was read from inside that
    /// character.
    #[test]
    fn odd_values_are_shown_without_a_panic() {
        let p = pretty_xml("<<é></é>", SHOW).unwrap();
        assert_eq!(p.text, "<<é>\n</é>");
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let xml = [
            "<", "<", ">", ">", "/", "</", "/>", "é", "a", "\u{1f600}", "\u{a0}", " ", "\n", "=", "\"", "'", "&", "&#x41;", "&é", ";", "?", "!", "<!--", "-->",
            "<![CDATA[", "]]>", "xml:space=\"preserve\"", "x='é'", "<é>", "</é>", "<a>", "</a>", "<ShowPlanXML>", "<StmtSimple>", "<RelOp PhysicalOp='é'>",
        ];
        let json = ["{", "}", "[", "]", "\"", "\"é\"", "\\", "é", "\u{2003}", " ", "\n", ",", ":", "1", "-", "e", "true", "null", "\"a\":"];
        let columns = [col(ColumnKind::Text, "text"), col(ColumnKind::Json, "json"), col(ColumnKind::Other, "xml")];
        for round in 0..60_000 {
            let pieces: &[&str] = if round % 3 == 0 { &json } else { &xml };
            let mut t: String = (0..next(9)).map(|_| pieces[next(pieces.len())]).collect();
            // Most of them as an element, which is formatted only where the tags nest.
            if round % 3 == 1 {
                let name = ["<é", "<a", "<é a='é'"][next(3)];
                t = format!("<{name}>{t}{}", if name == "<a" { "</a>" } else { "</é>" });
            } else if round % 30 == 2 {
                t = format!("<ShowPlanXML>{t}");
            }
            for c in &columns {
                let cap = [0, 1, 5, 12, SHOW][next(5)];
                let (shown, paints, ..) = text(c, &t, cap, next(2) == 0);
                for (r, _) in &paints {
                    assert!(shown.get(r.start as usize..r.end as usize).is_some(), "{t:?} up to {cap}: {r:?} in {shown:?}");
                }
            }
        }
    }

    /// Each level of nesting indents its lines by two more spaces, so a few kilobytes of deeply
    /// nested brackets would format into megabytes, mostly blanks. Past the depth limit the
    /// value is shown as written, and a note says why.
    #[test]
    fn deeply_nested_values_are_shown_as_written() {
        let json = format!("{}0{}", "[".repeat(2000), "]".repeat(2000));
        let xml = format!("{}0{}", "<a>".repeat(2000), "</a>".repeat(2000));
        for (c, v) in [(col(ColumnKind::Json, "json"), &json), (col(ColumnKind::Other, "xml"), &xml)] {
            let s = shown(&c, Cell::Text(v), SHOW);
            // The text is the value, so it is what Ctrl+C copies.
            assert_eq!((s.format(), &s.text, s.full.as_ref()), (Format::Plain, v, None));
            assert_eq!(s.cut.as_deref(), Some("Not pretty-printed: nested more than 100 levels deep"));
            assert_eq!((s.kind, s.note), (None, ""), "not said to be pretty-printed");
        }
        // Up to the limit it is formatted.
        let at_limit = format!("{}0{}", "[".repeat(100), "]".repeat(100));
        let s = shown(&col(ColumnKind::Json, "json"), Cell::Text(&at_limit), SHOW);
        assert_eq!((s.format(), s.cut.as_deref(), s.text.len()), (Format::Json, None, 2 * 100 * 100 + 4 * 100 + 1));
        let past = format!("[{at_limit}]");
        assert_eq!(shown(&col(ColumnKind::Json, "json"), Cell::Text(&past), SHOW).format(), Format::Plain);
    }

    /// Formatting makes text longer than the value; past twice the size a value is shown up to,
    /// the pane shows the start of it and says how long all of it is, as it does for a long
    /// value. Ctrl+C still copies the value.
    #[test]
    fn pretty_printing_is_cut_at_the_cap() {
        let (n, m) = (100_000, 60_000);
        let json = format!("[[{}]]", vec!["0"; n].join(","));
        let pretty_json = format!("[\n  [\n    {}\n  ]\n]", vec!["0"; n].join(",\n    "));
        let xml = format!("<r><s>{}</s></r>", "<x/>".repeat(m));
        let pretty_xml = format!("<r>\n  <s>\n    {}\n  </s>\n</r>", vec!["<x/>"; m].join("\n    "));
        for (c, v, pretty, format) in
            [(col(ColumnKind::Json, "json"), &json, &pretty_json, Format::Json), (col(ColumnKind::Other, "xml"), &xml, &pretty_xml, Format::Xml)]
        {
            assert!(v.len() < SHOW && pretty.len() > 2 * SHOW);
            let s = shown(&c, Cell::Text(v), SHOW);
            assert_eq!((s.format(), s.text.as_str(), s.full.as_ref()), (format, &pretty[..2 * SHOW], Some(v)));
            assert_eq!(s.cut, Some(format!("Showing the first 512.0 KB of {} pretty-printed", size(pretty.len()))));
            // Up to twice the size it is shown whole.
            let s = shown(&c, Cell::Text(v), pretty.len() / 2 + 1);
            assert_eq!((s.text.as_str(), s.cut.as_deref()), (pretty.as_str(), None));
        }
    }

    /// Whitespace that `xml:space="preserve"` marks as part of the text stays as written in the
    /// element and all it holds, in the pane and in a copied selection.
    #[test]
    fn xml_keeps_whitespace_marked_for_preservation() {
        let xml_col = col(ColumnKind::Other, "xml");
        let x = r#"<value xml:space="preserve">  a  </value>"#;
        let s = shown(&xml_col, Cell::Text(x), SHOW);
        assert_eq!((s.format(), s.text.as_str(), s.cut.as_deref()), (Format::Xml, x, None));
        let mut v = CellViewer::new();
        v.show(None, Some(s));
        assert_eq!(v.copy_text().as_deref(), Some(x), "without a selection the value");
        v.select_all();
        assert_eq!(v.copy_text().as_deref(), Some(x), "the selection");
        // Around such an element the markup is formatted, and inside it nothing moves, even in
        // a child that resets the attribute. Elsewhere text is trimmed as before, and the
        // attribute only counts as an attribute, not inside another one's value.
        let x = concat!(
            "<doc>",
            "<p xml:space = 'preserve'>\n <b> b </b>\n<c xml:space=\"default\"> <d/> </c></p>",
            "<q>  c  </q>",
            "<r note='xml:space=\"preserve\"'> d </r>",
            "</doc>"
        );
        let want = concat!(
            "<doc>\n",
            "  <p xml:space = 'preserve'>\n <b> b </b>\n<c xml:space=\"default\"> <d/> </c></p>\n",
            "  <q>c</q>\n",
            "  <r note='xml:space=\"preserve\"'>d</r>\n",
            "</doc>"
        );
        assert_eq!(shown(&xml_col, Cell::Text(x), SHOW).text, want);
    }

    /// Text next to elements is left as written: breaking lines between them would put
    /// whitespace into the text, or take it out.
    #[test]
    fn xml_leaves_text_next_to_elements_as_written() {
        let xml_col = col(ColumnKind::Other, "xml");
        let x = "<doc><p>Hello <b>world</b>! See <list><i>1</i><i>2</i></list></p><q><x>1</x></q></doc>";
        let want = "<doc>\n  <p>Hello <b>world</b>! See <list><i>1</i><i>2</i></list></p>\n  <q>\n    <x>1</x>\n  </q>\n</doc>";
        assert_eq!(shown(&xml_col, Cell::Text(x), SHOW).text, want);
        // A fragment with text beside its elements.
        let x = "Hello <b>world</b>!";
        assert_eq!(shown(&xml_col, Cell::Text(x), SHOW).text, x);
    }
}
