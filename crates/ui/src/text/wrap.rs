//! Breaking text into lines that fit a width, as byte ranges of the text: a caller tells a
//! place in a line from a place in the text (a selection, a click) by the range alone, and
//! never searches the lines back in the text. Dialogs, the request card, the app's messages
//! and its cell viewer all wrap through here.

use super::run::Run;
use super::{Face, Text};
use std::ops::Range;

/// `s` broken into lines no wider than `max_w` pixels in `face`, as byte ranges of `s` in
/// order: at line breaks; else at the spaces after the last word that fits; else, in a word
/// longer than a line, before the first character that does not fit, with a character a line
/// at least. The spaces a line breaks at belong to no line, nor do the line breaks or the
/// spaces a paragraph ends with; the spaces it starts with stay on its first line, as its
/// indent. An empty paragraph is an empty line.
///
/// Each paragraph is shaped once, as the text field shapes a line (tabs at their stops), and
/// its lines are cut by the advances of its characters. A line that comes near the width is
/// shaped alone too, and gives up characters at its end while it comes out wider (kerning at a
/// cut, or a long paragraph measured without it): every line fits when drawn.
pub fn wrap(text: &mut Text, s: &str, face: Face, max_w: i32) -> Vec<Range<usize>> {
    let max = max_w as f32 + 0.01;
    let mut out = Vec::new();
    let (mut run, mut alone) = (Run::default(), Run::default());
    let mut base = 0;
    for p in s.split('\n') {
        text.shape_line(p, face, &mut run);
        let para = Para { text: p, face, clusters: run.clusters(), max };
        let mut start = 0;
        loop {
            let (end, next, w) = para.line_from(start);
            let fitted = para.fit(text, &mut alone, start..end, w);
            out.push(base + start..base + fitted);
            // Cut short, the rest of its last word starts the next line.
            let next = if fitted < end { fitted } else { next };
            if next >= p.len() {
                break;
            }
            start = next;
        }
        base += p.len() + 1;
    }
    out
}

/// A paragraph being wrapped: its text and face, its clusters as shaped whole (in text order,
/// with their advances), and the width its lines fit.
struct Para<'a> {
    text: &'a str,
    face: Face,
    clusters: Vec<(usize, f32)>,
    max: f32,
}

impl Para<'_> {
    /// The line that starts at byte `start`: where it ends, where the next line starts, and its
    /// width.
    fn line_from(&self, start: usize) -> (usize, usize, f32) {
        let (clusters, bytes) = (&self.clusters, self.text.as_bytes());
        let mut k = clusters.partition_point(|c| c.0 < start);
        let mut x = 0.0f32;
        // The last place the line may break: where its last word ends, where the next one
        // starts, and the width up to the end.
        let mut brk: Option<(usize, usize, f32)> = None;
        while k < clusters.len() {
            let (b, w) = clusters[k];
            if bytes[b] == b' ' {
                // Spaces hang past the line's end: it may break before them and go on after.
                let word_end = x;
                let mut j = k;
                while j < clusters.len() && bytes[clusters[j].0] == b' ' {
                    x += clusters[j].1;
                    j += 1;
                }
                // Spaces at the line's start are the paragraph's indent: no place to break.
                let indent = b <= start;
                if j == clusters.len() {
                    // The paragraph ends in spaces: they end the line too.
                    return if indent { (bytes.len(), bytes.len(), x) } else { (b, bytes.len(), word_end) };
                }
                if !indent {
                    brk = Some((b, clusters[j].0, word_end));
                }
                k = j;
                continue;
            }
            if x + w > self.max && b > start {
                return brk.unwrap_or((b, b, x));
            }
            x += w;
            k += 1;
        }
        (bytes.len(), bytes.len(), x)
    }

    /// Where line `range` ends so that it fits shaped alone: its end, or short of it. `w` is
    /// its width by its characters' advances in the paragraph; only a line that close to the
    /// width is shaped again (into `alone`). A character a line at least.
    fn fit(&self, text: &mut Text, alone: &mut Run, range: Range<usize>, w: f32) -> usize {
        // Kerning and rounding move a line's width by a pixel or two at most.
        let slack = text.px_of(self.face) / 8.0;
        let (start, mut end) = (range.start, range.end);
        if w <= self.max - slack {
            return end;
        }
        loop {
            text.shape_line(&self.text[start..end], self.face, alone);
            if alone.width() <= self.max {
                return end;
            }
            let k = self.clusters.partition_point(|c| c.0 < end);
            match k.checked_sub(1).map(|k| self.clusters[k].0) {
                Some(before) if before > start => end = before,
                _ => return end,
            }
        }
    }
}
