//! The tags of an XML text, read without a parser of XML: enough for SQL Server's showplan,
//! which is machine-written, has no mixed content and keeps everything that matters in
//! attributes. Text between tags, comments, declarations and processing instructions are
//! skipped.

/// One XML tag: its name, its attributes, and whether it closes an element or is one that is
/// empty (`<a/>`).
pub(super) struct Tag<'a> {
    pub name: &'a str,
    pub attrs: Vec<(&'a str, String)>,
    pub closing: bool,
    pub empty: bool,
}

impl Tag<'_> {
    /// The value of attribute `key`, with its entities read.
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
    }

    /// Attribute `key` as a number.
    pub fn number(&self, key: &str) -> Option<f64> {
        self.attr(key).and_then(|v| v.trim().parse().ok()).filter(|n: &f64| n.is_finite())
    }

    /// Attribute `key` as a count: SQL Server writes counts as whole numbers.
    pub fn count(&self, key: &str) -> Option<u64> {
        self.attr(key).and_then(|v| v.trim().parse().ok())
    }

    /// Whether attribute `key` says yes ([`says_yes`]).
    pub fn yes(&self, key: &str) -> bool {
        self.attr(key).is_some_and(says_yes)
    }
}

/// Whether an attribute's value says yes: `1` or `true`, as showplan writes either.
pub(super) fn says_yes(value: &str) -> bool {
    matches!(value, "1" | "true")
}

/// The tags of `xml`, in order.
pub(super) fn tags(xml: &str) -> Vec<Tag<'_>> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        if rest.starts_with("!--") {
            rest = rest.find("-->").map_or("", |e| &rest[e + 3..]);
            continue;
        }
        if rest.starts_with('?') || rest.starts_with('!') {
            rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
            continue;
        }
        let closing = rest.starts_with('/');
        let body_start = usize::from(closing);
        // The tag ends at the first `>` outside a quoted attribute value.
        let (mut end, mut quote) = (None, None);
        for (i, c) in rest.char_indices().skip(body_start) {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, '>') => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let body = &rest[body_start..end];
        rest = &rest[end + 1..];
        let empty = body.ends_with('/');
        let body = body.trim_end_matches('/');
        let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
        let name = &body[..name_end];
        let mut attrs = Vec::new();
        let mut a = &body[name_end..];
        while let Some(eq) = a.find('=') {
            let key = a[..eq].trim();
            let after = a[eq + 1..].trim_start();
            let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
            let Some(close) = after[1..].find(q) else { break };
            attrs.push((key, unescape(&after[1..1 + close])));
            a = &after[close + 2..];
        }
        out.push(Tag { name, attrs, closing, empty });
    }
    out
}

/// The most bytes before the `;` of an entity, its `&` among them: the longest that names a
/// character, `&#x10FFFF;`, has nine.
const ENTITY: usize = 10;

/// An attribute's value with its entities read: the five named ones, and characters by number
/// (`&#xA;`, `&#13;`), which showplan writes for line breaks in a statement's text.
fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // An entity is short, so its `;` is near: a value may hold many `&` and no `;` at all.
        let entity = rest.bytes().take(ENTITY + 1).position(|b| b == b';').map(|semi| (&rest[1..semi], semi));
        let read = entity.and_then(|(name, semi)| {
            let c = match name {
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)
                }
            };
            c.map(|c| (c, semi))
        });
        match read {
            Some((c, semi)) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            // Not an entity: the `&` as written.
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_attributes_and_entities() {
        let xml = "<?xml version=\"1.0\"?><!-- a > b --><a x=\"1 &gt; 0\" y='q\"&amp;&#xA;&#13;&bogus; &'><b/></a>";
        let t = tags(xml);
        let names: Vec<(&str, bool, bool)> = t.iter().map(|t| (t.name, t.closing, t.empty)).collect();
        assert_eq!(names, [("a", false, false), ("b", false, true), ("a", true, false)]);
        assert_eq!(t[0].attr("x"), Some("1 > 0"));
        assert_eq!(t[0].attr("y"), Some("q\"&\n\r&bogus; &"));
        assert_eq!(t[0].attr("z"), None);
    }

    #[test]
    fn numbers_counts_and_flags() {
        let t = tags(r#"<r a="1e+006" b="4.81618" c="12" d="1" e="true" f="0" g="NaN"/>"#);
        assert_eq!(t[0].number("a"), Some(1_000_000.0));
        assert_eq!(t[0].number("b"), Some(4.81618));
        assert_eq!(t[0].count("c"), Some(12));
        assert_eq!(t[0].count("b"), None);
        assert!(t[0].yes("d") && t[0].yes("e") && !t[0].yes("f") && !t[0].yes("x"));
        assert_eq!(t[0].number("g"), None, "not a number is no number");
    }

    /// A text cut off inside a tag ends the tags there, without a panic.
    #[test]
    fn a_cut_text_ends_the_tags() {
        assert_eq!(tags("<a><b x=\"1").len(), 1);
        assert_eq!(tags("<a><!-- open").len(), 1);
    }
}
