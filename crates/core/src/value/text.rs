//! A cell's text: exact, as copy and export write it ([`write_plain`]), and on one line, as the
//! grid shows it ([`write_display`]).

use std::fmt::Write as _;

use super::Cell;

/// Floats as a person reads them: shortest exact digits, an exponent only for very large or small
/// magnitudes, and the spellings PostgreSQL uses for the special values.
pub fn write_f64(v: f64, out: &mut String) {
    if v.is_nan() {
        out.push_str("NaN");
    } else if v.is_infinite() {
        out.push_str(if v > 0.0 { "Infinity" } else { "-Infinity" });
    } else if v == 0.0 || (1e-5..1e16).contains(&v.abs()) {
        let _ = write!(out, "{v}");
    } else {
        let _ = write!(out, "{v:e}");
    }
}

/// The cell's exact text, as copied or exported: NULL writes nothing, bytes are `0x…` hex.
pub fn write_plain(cell: Cell<'_>, out: &mut String) {
    match cell {
        Cell::Null => {}
        Cell::Int(v) => {
            let _ = write!(out, "{v}");
        }
        Cell::Float(v) => write_f64(v, out),
        Cell::Bool(v) => out.push_str(if v { "true" } else { "false" }),
        Cell::Text(v) => out.push_str(v),
        Cell::Bytes(v) => {
            write_hex(v, out, usize::MAX);
        }
    }
}

fn write_hex(v: &[u8], out: &mut String, max_bytes: usize) -> bool {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push_str("0x");
    let fit = (max_bytes.saturating_sub(2) / 2).min(v.len());
    for b in &v[..fit] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    if fit < v.len() {
        out.push('…');
        true
    } else {
        false
    }
}

/// The cell's one-line grid text, appended to `out`: `NULL` for NULL (the grid dims it, see
/// [`Cell::is_null`]), a line break as `⏎`, tabs as a space, bytes as `0x…` hex. Text is cut at a
/// character boundary once it passes `max_bytes` and then ends with `…`; returns whether it was
/// cut. Nobody reads a megabyte in a cell, and shaping one would cost a frame.
pub fn write_display(cell: Cell<'_>, out: &mut String, max_bytes: usize) -> bool {
    match cell {
        Cell::Null => {
            out.push_str("NULL");
            false
        }
        Cell::Text(s) => {
            let start = out.len();
            let mut chars = s.char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                if out.len() - start + c.len_utf8() > max_bytes {
                    out.push('…');
                    return true;
                }
                match c {
                    '\r' if matches!(chars.peek(), Some((_, '\n'))) => {}
                    '\n' | '\r' => out.push('⏎'),
                    '\t' => out.push(' '),
                    c if c.is_control() => out.push('\u{FFFD}'),
                    _ => out.push_str(&s[i..i + c.len_utf8()]),
                }
            }
            false
        }
        Cell::Bytes(b) => write_hex(b, out, max_bytes),
        other => {
            write_plain(other, out);
            false
        }
    }
}
