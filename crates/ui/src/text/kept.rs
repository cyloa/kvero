//! Interface text kept shaped: labels, names and messages drawn on every frame are shaped the
//! first time and kept by their text, and measuring and cutting go through the same runs.

use super::run::Run;
use super::{FACES, Face, SCRATCH_KEEP, Span, Text};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

/// Texts drawn or measured whole are kept shaped up to this length (labels, names, a server's
/// message); longer ones are shaped each time.
pub(super) const KEPT_TEXT: usize = 512;
/// The kept runs hold at most this many heap bytes; past it they start over.
const KEPT_BYTES: usize = 2 << 20;
/// What each kept run costs besides its glyphs and its text, roughly: the map's slot.
const KEPT_ENTRY: usize = 64;

/// Runs of short texts drawn or measured whole, by face and text: interface text (list rows,
/// tabs, the status bar) is drawn again on every frame, glide frames too, and is shaped once.
#[derive(Default)]
pub(super) struct Kept {
    runs: [HashMap<String, Run>; FACES],
    /// Lines in spans (a list row with its matches in bold), by a hash of their text, face and
    /// spans; each keeps those too, so two lines with one hash are told apart.
    styled: HashMap<u64, Styled>,
    hasher: RandomState,
    /// Names cut in the middle to a width (tab titles), by name, face and width.
    cuts: HashMap<(String, Face, i32), String>,
    /// Heap bytes the runs, the cuts and their texts hold, roughly.
    bytes: usize,
    /// `Text::generation` and the fallback files loaded when the runs were shaped: a face
    /// loaded since may draw a character that was a box.
    generation: u64,
    fallbacks: usize,
}

/// A kept line in spans, and what it was shaped from.
struct Styled {
    text: Box<str>,
    face: Face,
    spans: Box<[Span]>,
    run: Run,
}

impl Kept {
    /// Makes room for `bytes` more: past the limit everything kept starts over.
    fn room_for(&mut self, bytes: usize) {
        if self.bytes + bytes > KEPT_BYTES {
            self.runs.iter_mut().for_each(HashMap::clear);
            self.styled.clear();
            self.cuts.clear();
            self.bytes = 0;
        }
        self.bytes += bytes;
    }
}

impl Text {
    /// The advance width of `s` in pixels. A short text is shaped once and kept for the next
    /// time (see [`Text::with_run`]).
    pub fn measure(&mut self, s: &str, face: Face) -> f32 {
        self.with_run(s, face, |_, run| run.width)
    }

    /// The advance width of `s`, shaped now and not kept: for the many cuts of a text a search
    /// for where to break it tries, which would only crowd out the runs worth keeping.
    pub fn measure_part(&mut self, s: &str, face: Face) -> f32 {
        let mut run = std::mem::take(&mut self.measured);
        self.shape_into(s, face, &mut run);
        let w = run.width;
        if run.glyphs.capacity() > SCRATCH_KEEP {
            run = Run::default();
        }
        self.measured = run;
        w
    }

    /// Calls `f` with the run of `s` in `face`. A text of up to 512 bytes is shaped the first
    /// time and kept, so interface text drawn on every frame is not shaped on every frame; the
    /// kept runs start over past 2 MiB, at a new size and when a fallback face was loaded.
    /// Longer text is shaped each time.
    pub fn with_run<R>(&mut self, s: &str, face: Face, f: impl FnOnce(&mut Text, &Run) -> R) -> R {
        if s.len() > KEPT_TEXT {
            let run = self.shape(s, face);
            return f(self, &run);
        }
        let mut kept = self.take_kept();
        if !kept.runs[face as usize].contains_key(s) {
            let run = self.shape(s, face);
            kept.room_for(s.len() + run.heap_bytes() + KEPT_ENTRY);
            kept.runs[face as usize].insert(s.to_string(), run);
        }
        let out = f(self, &kept.runs[face as usize][s]);
        self.kept = kept;
        out
    }

    /// The kept runs, taken out to be used, started over when runs shaped before are stale: at
    /// a new size, or when a fallback face was loaded since, which may draw a character that
    /// was a box.
    fn take_kept(&mut self) -> Kept {
        let kept = std::mem::take(&mut self.kept);
        if kept.generation != self.generation || kept.fallbacks != self.fallback.files.len() {
            return Kept { generation: self.generation, fallbacks: self.fallback.files.len(), ..Kept::default() };
        }
        kept
    }

    /// The advance width of the line `s` in `face` with `spans` (see [`Text::shape_spans`]),
    /// kept as [`Text::with_spans_run`] keeps it.
    pub fn measure_spans(&mut self, s: &str, face: Face, spans: &[Span]) -> f32 {
        self.with_spans_run(s, face, spans, |_, run| run.width)
    }

    /// [`Text::with_run`] for a line in spans: calls `f` with the run of `s` in `face` with
    /// `spans` (see [`Text::shape_spans`]). A short line is shaped the first time and kept with
    /// the other kept runs; without spans it is [`Text::with_run`].
    pub fn with_spans_run<R>(&mut self, s: &str, face: Face, spans: &[Span], f: impl FnOnce(&mut Text, &Run) -> R) -> R {
        if spans.is_empty() {
            return self.with_run(s, face, f);
        }
        if s.len() > KEPT_TEXT {
            let mut run = Run::default();
            self.shape_spans(s, face, spans, &mut run);
            return f(self, &run);
        }
        let mut kept = self.take_kept();
        let key = kept.hasher.hash_one((s, face, spans));
        let hit = kept.styled.get(&key).is_some_and(|k| *k.text == *s && k.face == face && *k.spans == *spans);
        if !hit {
            let mut run = Run::default();
            self.shape_spans(s, face, spans, &mut run);
            kept.room_for(s.len() + std::mem::size_of_val(spans) + run.heap_bytes() + KEPT_ENTRY);
            kept.styled.insert(key, Styled { text: s.into(), face, spans: spans.into(), run });
        }
        let out = f(self, &kept.styled[&key].run);
        self.kept = kept;
        out
    }

    /// How many runs and cut names are kept (see [`Text::with_run`]), for tests and
    /// measurements.
    pub fn runs_kept(&self) -> usize {
        self.kept.runs.iter().map(HashMap::len).sum::<usize>() + self.kept.styled.len() + self.kept.cuts.len()
    }

    /// `s` cut in the middle to fit `max_w`, so a name keeps its end too ("…_2024_final").
    /// The end gets up to two fifths of the room. Unchanged when it fits; empty when not even
    /// the ellipsis does. A short name's cut is kept with the kept runs: tab titles are cut on
    /// every frame.
    pub fn fit_middle<'a>(&mut self, s: &'a str, face: Face, max_w: i32) -> Cow<'a, str> {
        let max = max_w as f32 + 0.01;
        // Measured first: that also starts the kept runs and cuts over when they are stale.
        if self.measure(s, face) <= max {
            return s.into();
        }
        let key = (s.to_string(), face, max_w);
        if let Some(cut) = self.kept.cuts.get(&key) {
            return cut.clone().into();
        }
        let cut = self.cut_middle(s, face, max);
        if s.len() <= KEPT_TEXT {
            self.kept.room_for(s.len() + cut.len() + KEPT_ENTRY);
            self.kept.cuts.insert(key, cut.clone());
        }
        cut.into()
    }

    /// The search behind [`Text::fit_middle`], for a name wider than `max`.
    fn cut_middle(&mut self, s: &str, face: Face, max: f32) -> String {
        let ell = self.ellipsis(face);
        let avail = max - ell.width;
        if avail <= 0.0 {
            return String::new();
        }
        let ell_text = if ell.glyphs.len() == 1 { "…" } else { "..." };
        let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
        // The longest end that fits its share.
        let share = avail * 2.0 / 5.0;
        let tail = bounds.partition_point(|&i| self.measure_part(&s[i..], face) > share).min(bounds.len() - 1);
        let tail_w = self.measure_part(&s[bounds[tail]..], face);
        let mut head = bounds[..=tail].partition_point(|&i| self.measure_part(&s[..i], face) + tail_w <= avail).saturating_sub(1);
        // Shaping across the cut can add a pixel; then one char less.
        loop {
            let cut = format!("{}{}{}", s[..bounds[head]].trim_end(), ell_text, &s[bounds[tail]..]);
            if self.measure_part(&cut, face) <= max || head == 0 {
                return cut;
            }
            head -= 1;
        }
    }
}
