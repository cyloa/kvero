//! A line as the field shows it, and the shaped lines it keeps. A password field shows `•` for
//! every character and the input method's preedit shows at the caret, so the text drawn is not
//! the line's: [`Shown`] maps bytes between the two. Lines are shaped by their shown text and
//! kept by it ([`RunCache`]), so a line that moves (an Enter above it) is not shaped again.

use super::{Preedit, TextField, buffer};
use crate::text::{Face, Run, Text};
use cosmic_text::Editor;
use std::borrow::Cow;
use std::collections::HashMap;

/// What a password field shows for each character.
pub const MASK: char = '•';

/// Lines longer than this hand their run on to the edited line (see `RunCache::before_edit`).
const HANDED_ON: usize = 4096;

/// The shaped lines a field keeps beyond those on screen take at most about this many bytes.
const RUN_BYTES: usize = 4 << 20;

/// Shaped lines, by the text they show, each with the frame it was last drawn in.
#[derive(Default)]
pub(super) struct RunCache {
    pub(super) map: HashMap<String, (Run, u64)>,
    pub(super) frame: u64,
    /// `Text::generation` the runs were shaped for.
    generation: u64,
    /// Lines shaped since the field was made, for tests and measurements.
    pub(super) shaped: u64,
    /// The run of a long line as it showed before an edit (see `TextField::forget_run`), with
    /// its text: the edited line is shaped from it, again only where it changed (see
    /// [`Text::reshape_line`]). Dropped after the next frame.
    pub(super) before_edit: Option<(String, Run)>,
}

pub(super) fn run_of<'a>(cache: &'a mut RunCache, text: &mut Text, face: Face, shown: &str) -> &'a Run {
    if cache.generation != text.generation() {
        cache.map.clear();
        cache.before_edit = None;
        cache.generation = text.generation();
    }
    let frame = cache.frame;
    if !cache.map.contains_key(shown) {
        let mut run = Run::default();
        match cache.before_edit.take_if(|_| shown.len() > HANDED_ON) {
            Some((old, before)) => {
                run = before;
                text.reshape_line(&old, shown, face, &mut run);
            }
            None => text.shape_line(shown, face, &mut run),
        }
        cache.shaped += 1;
        cache.map.insert(shown.to_string(), (run, frame));
    }
    let kept = cache.map.get_mut(shown).expect("inserted above");
    kept.1 = frame;
    &kept.0
}

/// A line as it is drawn: masked in a password field, with the preedit at the caret; and the
/// way between its bytes and the line's.
pub(super) struct Shown<'a> {
    pub(super) text: Cow<'a, str>,
    line: &'a str,
    /// Where the preedit sits in the line, and how many bytes it takes in `text`.
    pub(super) at: Option<usize>,
    pub(super) pre: usize,
    pub(super) mask: bool,
}

impl Shown<'_> {
    /// How many bytes `s` takes when shown.
    fn width(&self, s: &str) -> usize {
        if self.mask { s.chars().count() * MASK.len_utf8() } else { s.len() }
    }

    /// The shown byte for byte `i` of the line.
    pub(super) fn shown_at(&self, i: usize) -> usize {
        let i = i.min(self.line.len());
        match self.at {
            Some(a) if i > a => self.width(&self.line[..a]) + self.pre + self.width(&self.line[a..i]),
            _ => self.width(&self.line[..i]),
        }
    }

    /// The byte of the line for shown byte `d`; inside the preedit, the caret.
    pub(super) fn line_at(&self, d: usize) -> usize {
        let a = self.at.unwrap_or(self.line.len());
        let before = self.width(&self.line[..a]);
        if d <= before {
            self.back(&self.line[..a], d)
        } else if d < before + self.pre {
            a
        } else {
            a + self.back(&self.line[a..], d - before - self.pre)
        }
    }

    /// The byte of `s` whose shown offset is `d`.
    fn back(&self, s: &str, d: usize) -> usize {
        if self.mask {
            s.char_indices().nth(d / MASK.len_utf8()).map_or(s.len(), |(i, _)| i)
        } else {
            let mut i = d.min(s.len());
            while !s.is_char_boundary(i) {
                i -= 1;
            }
            i
        }
    }
}

pub(super) fn shown<'a>(ed: &'a Editor<'static>, preedit: Option<&'a Preedit>, caret: super::Pos, mask: bool, line: usize) -> Shown<'a> {
    let text = buffer(ed).lines.get(line).map_or("", |l| l.text());
    let pre = preedit.filter(|_| line == caret.line);
    let at = pre.map(|_| caret.index.min(text.len()));
    if !mask && pre.is_none() {
        return Shown { text: Cow::Borrowed(text), line: text, at: None, pre: 0, mask };
    }
    let masked = |s: &str| -> String { if mask { std::iter::repeat_n(MASK, s.chars().count()).collect() } else { s.to_string() } };
    let mut out = String::new();
    let mut pre_len = 0;
    match (pre, at) {
        (Some(p), Some(a)) => {
            out.push_str(&masked(&text[..a]));
            let shown_pre = masked(&p.text);
            pre_len = shown_pre.len();
            out.push_str(&shown_pre);
            out.push_str(&masked(&text[a..]));
        }
        _ => out = masked(text),
    }
    Shown { text: Cow::Owned(out), line: text, at, pre: pre_len, mask }
}

impl TextField {
    /// Drops the run of line `line` as it shows now, before an edit (or the input method's
    /// preedit) changes it: typing in a long line would otherwise leave a run behind per
    /// keystroke (tens of megabytes each for a line of 700 KB) until the cache is trimmed. The
    /// run of a long line is kept for the edited line to be shaped from, only where it changed.
    pub(super) fn forget_run(&mut self, line: usize) {
        let sh = shown(&self.ed, self.preedit.as_ref(), self.cursor, self.password, line);
        let Some((text, (run, _))) = self.runs.map.remove_entry(sh.text.as_ref()) else { return };
        // An edit over several lines joins them: the longest is the likeliest start.
        if text.len() > HANDED_ON && self.runs.before_edit.as_ref().is_none_or(|(t, _)| t.len() < text.len()) {
            self.runs.before_edit = Some((text, run));
        }
    }

    /// Keeps the shaped lines of a few screens, and past [`RUN_BYTES`] only those drawn in this
    /// frame: a run of a long line takes about 40 bytes per character.
    pub(super) fn trim_runs(&mut self) {
        let shown = (self.area().h / self.line_h.max(1)) as usize + 2;
        let cap = (4 * shown).max(256);
        let frame = self.runs.frame;
        if self.runs.map.len() > cap {
            self.runs.map.retain(|_, (_, f)| *f + 2 >= frame);
        }
        if self.run_bytes() > RUN_BYTES {
            self.runs.map.retain(|_, (_, f)| *f == frame);
        }
    }

    /// Heap bytes the shaped lines take, with their texts.
    pub(super) fn run_bytes(&self) -> usize {
        self.runs.map.iter().map(|(k, (r, _))| k.capacity() + r.heap_bytes()).sum()
    }

    /// Lines shaped since the field was made.
    pub fn lines_shaped(&self) -> u64 {
        self.runs.shaped
    }
}
