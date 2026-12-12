//! The starter queries of a tab on Azure Monitor Logs: while its editor is empty they are
//! listed in the editor's room, over the keys the empty editor shows before anything ran, each
//! with its key (Alt+1 …); a click on one or its key puts its text into the editor, without
//! running it. With text in the editor the same keys, and the editor's menu (a right click),
//! put one in as a block of its own ([`insertion`]). Which starters a tab offers is core's
//! (`kql::offered_starters`), what choosing one does `state::starters`', and this module how the
//! list looks, where its lines are, and where a starter goes into a text.

use kvero_core::kql;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::ROW_RADIUS;
use kvero_ui::text::Face;
use kvero_ui::widgets::{KeyInput, Ui, keycap, keycap_width};
use kvero_ui::window::Key;

/// What the list says over its lines.
pub const TITLE: &str = "Start from a query:";

/// The most starters the keys reach: Alt+1 to Alt+9.
const MAX_KEYS: usize = 9;

/// Logical sizes: the room under the title, around a line's text inside its lit box, how much
/// taller than its keycap or text a line is, and the room after the last line.
const TITLE_GAP: f32 = 14.0;
const LINE_PAD_X: f32 = 6.0;
const KEY_PAD: f32 = 4.0;
const ROW_PAD: f32 = 10.0;
const AFTER: f32 = 22.0;

/// The key that puts in starter `i` (from 0) of the list, as its line and the editor's menu
/// show it.
pub fn key_label(i: usize) -> String {
    format!("Alt+{}", i + 1)
}

/// The starter `key` asks for, from 0: Alt with a digit from 1 to 9, with or without Shift
/// (which some layouts need for digits), as the layout types the digit.
pub fn key_index(key: &KeyInput) -> Option<usize> {
    let m = key.mods;
    if !m.alt_key() || m.control_key() || m.super_key() {
        return None;
    }
    let Key::Character(c) = &key.key else { return None };
    let d = c.as_str().parse::<usize>().ok().filter(|d| (1..=MAX_KEYS).contains(d))?;
    Some(d - 1)
}

/// Where the columns of the list are, as the keys of the empty editor have them: the keycaps
/// end at `keys_right`, the text starts at `text_x`.
#[derive(Clone, Copy, Debug)]
pub struct Columns {
    pub keys_right: i32,
    pub text_x: i32,
}

/// The list as the last frame drew it: where each of its lines is, and which is under the
/// pointer.
#[derive(Default)]
pub struct StarterList {
    rows: Vec<Rect>,
    hover: Option<usize>,
}

impl StarterList {
    /// Starts a frame: the lines of the last are forgotten, so a list no longer drawn takes no
    /// click.
    pub fn begin(&mut self) {
        self.rows.clear();
    }

    /// The line under (x, y), by its place in the list.
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        self.rows.iter().position(|r| r.contains(x, y))
    }

    /// Where the last frame drew each line that shows.
    pub fn rows(&self) -> &[Rect] {
        &self.rows
    }

    /// The pointer moved to (x, y): the line under it is lit. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Draws the list in `editor` from `top`: the title, then a line per starter of `starters`
    /// with its key at the right of the keys' column and its title after it, the line under the
    /// pointer lit. Lines that do not fit the editor are left out. The y under the list, for
    /// what is drawn after it; `top` when there is no starter.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, editor: Rect, top: i32, cols: Columns, starters: &[&kql::Starter]) -> i32 {
        if starters.is_empty() {
            self.hover = None;
            return top;
        }
        let t = ui.theme;
        let was = c.narrow_clip(editor);
        let mut y = top;
        let right = editor.right() - ui.px(LINE_PAD_X);
        ui.text.draw(c, (cols.text_x, y), TITLE, Face::Bold, t.fg, right - cols.text_x);
        y += ui.line_h(Face::Bold) + ui.px(TITLE_GAP);
        let row_h = (ui.line_h(Face::MonoTiny) + ui.px(KEY_PAD)).max(ui.line_h(Face::Small)) + ui.px(ROW_PAD);
        for (i, s) in starters.iter().enumerate() {
            let key = key_label(i);
            let kx = cols.keys_right - keycap_width(ui, &key);
            let text_w = ui.text.measure(s.title, Face::Small).ceil() as i32;
            let pad = ui.px(LINE_PAD_X);
            let line = Rect::new(kx - pad, y, (cols.text_x + text_w + pad).min(right) - (kx - pad), row_h - ui.px(ROW_PAD) + ui.px(KEY_PAD));
            if line.bottom() > editor.bottom() {
                break;
            }
            if self.hover == Some(i) {
                c.round_rect(line, ROW_RADIUS * ui.scale, t.hover);
            }
            if i < MAX_KEYS {
                keycap(c, ui, line, kx, &key);
            }
            ui.text.draw(c, (cols.text_x, ui.text_y(line, Face::Small)), s.title, Face::Small, t.fg, right - cols.text_x);
            self.rows.push(line);
            y += row_h;
        }
        c.set_clip(was);
        y + ui.px(AFTER)
    }
}

/// Where a starter goes into the editor's text, and what goes in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Insertion {
    /// The byte of the text it goes in at.
    pub at: usize,
    /// The starter, with the line breaks that make it a block of its own.
    pub text: String,
    /// Where the caret goes, in the text after it went in: at the end of the starter, so the
    /// run keys run it.
    pub caret: usize,
}

/// Where `block` (a starter) goes into `text` with the caret at byte `caret`: as a block of its
/// own, with a blank line between it and what comes before and after it. A caret inside a
/// query (or at its end) puts it after that query, which it would otherwise split; elsewhere it
/// goes at the caret. Into an empty text it goes as it is.
pub fn insertion(text: &str, caret: usize, block: &str) -> Insertion {
    let caret = caret.min(text.len());
    let at = kql::blocks(text).into_iter().find(|b| b.start < caret && caret <= b.end).map_or(caret, |b| b.end);
    let (before, after) = text.split_at(at);
    // The line breaks already in the white space either side count towards the blank line.
    let breaks = |space: &str| space.bytes().filter(|&b| b == b'\n').count();
    let head = if before.trim().is_empty() { 0 } else { 2usize.saturating_sub(breaks(&before[before.trim_end().len()..])) };
    let tail = if after.trim().is_empty() { 0 } else { 2usize.saturating_sub(breaks(&after[..after.len() - after.trim_start().len()])) };
    let mut out = "\n".repeat(head);
    out.push_str(block);
    let caret = at + out.len();
    out.push_str(&"\n".repeat(tail));
    Insertion { at, text: out, caret }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_ui::widgets::Input;
    use kvero_ui::window::{ModifiersState as M, NamedKey};

    const S: &str = "traces\n| take 5";

    /// The text after `ins` went into `text`, with the caret shown as `|`.
    fn applied(text: &str, caret: usize) -> String {
        let ins = insertion(text, caret, S);
        let mut out = text.to_string();
        out.insert_str(ins.at, &ins.text);
        out.insert(ins.caret, '|');
        out
    }

    #[test]
    fn a_starter_goes_in_as_a_block_of_its_own() {
        // Empty: as it is.
        assert_eq!(applied("", 0), "traces\n| take 5|");
        // In a query, or at its end: after it, a blank line between.
        let q = "requests\n| where success == \"False\"";
        assert_eq!(applied(q, 3), format!("{q}\n\ntraces\n| take 5|"));
        assert_eq!(applied(q, q.len()), format!("{q}\n\ntraces\n| take 5|"));
        // On the blank line between two queries: there, a blank line either side.
        let two = "a\n\n\n\nb";
        assert_eq!(applied(two, 3), "a\n\ntraces\n| take 5|\n\nb");
        // Before the first query: before it.
        assert_eq!(applied("b | take 1", 0), "traces\n| take 5|\n\nb | take 1");
        // After a line break at the end: one more for the blank line.
        assert_eq!(applied("a\n", 2), "a\n\ntraces\n| take 5|");
        // Only white space around: nothing added.
        assert_eq!(applied("\n\n", 1), "\ntraces\n| take 5|\n");
        // A blank line inside a multi-line string is part of its query.
        let ml = "print x = ```a\n\nb```";
        assert_eq!(applied(ml, 15), format!("{ml}\n\ntraces\n| take 5|"));
    }

    /// Every starter, put into a text of two queries anywhere, leaves those two whole and
    /// makes one block more.
    #[test]
    fn a_starter_never_splits_a_query() {
        let text = "requests\n| take 1\n\n// two\ntraces\n| where message has 'x'";
        for kind in [kvero_core::config::AzureTargetKind::App, kvero_core::config::AzureTargetKind::Workspace] {
            for s in kql::starters(kind) {
                for caret in 0..=text.len() {
                    let ins = insertion(text, caret, s.text);
                    let mut out = text.to_string();
                    out.insert_str(ins.at, &ins.text);
                    let blocks: Vec<&str> = kql::blocks(&out).into_iter().map(|b| &out[b]).collect();
                    assert_eq!(blocks.len(), 3, "{out:?}");
                    assert!(blocks.contains(&s.text) && blocks.contains(&"requests\n| take 1") && blocks.contains(&"// two\ntraces\n| where message has 'x'"));
                    assert!(out[..ins.caret].ends_with(s.text), "the caret ends the starter: {out:?}");
                }
            }
        }
    }

    #[test]
    fn the_keys_of_the_starters() {
        let key = |s: &str, m: M| match Input::chord(s, m) {
            Input::Key(k) => key_index(&k),
            _ => unreachable!(),
        };
        assert_eq!(key("1", M::ALT), Some(0));
        assert_eq!(key("7", M::ALT), Some(6));
        assert_eq!(key("9", M::ALT | M::SHIFT), Some(8));
        assert_eq!(key("0", M::ALT), None);
        assert_eq!(key("1", M::CONTROL | M::ALT), None, "AltGr on Windows");
        assert_eq!(key("1", M::CONTROL), None, "the tabs' keys");
        assert_eq!(key("1", M::empty()), None);
        assert_eq!(key("a", M::ALT), None);
        match Input::named(NamedKey::Enter, M::ALT) {
            Input::Key(k) => assert_eq!(key_index(&k), None),
            _ => unreachable!(),
        }
        assert_eq!(key_label(0), "Alt+1");
    }
}
