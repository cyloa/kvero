//! Editable lines, as the text field shapes them: tabs to their stops, control characters as
//! spaces, and long lines in pieces, so that an edit shapes again only the piece it touched.
//! Where a long line may be cut is in `cuts`.

mod cuts;
mod words;

use super::run::{Glyph, Piece, Pieces, Run, glyph_range};
use super::{Face, SCRATCH_KEEP, TAB_COLS, Text};
#[cfg(test)]
pub(super) use cuts::cuts_before;
use cuts::{LineBidi, REACH, reaches, same_levels, turns_bidi};
pub(super) use words::Lead;
pub(super) use words::WORD;
use words::Words;

/// The lead of each of `starts` (bytes of `s`, in order), gone along from the start of the
/// line: what the pieces that start there must have kept, for tests.
#[cfg(test)]
pub(super) fn leads_of(s: &str, starts: impl Iterator<Item = usize>) -> Vec<Lead> {
    let bidi = LineBidi::of(s);
    let mut words = Words::from(s, bidi.levels.as_deref(), 0, Lead::None);
    starts.map(|b| words.lead(b)).collect()
}

/// A line of editable text longer than this that is all ASCII takes the fast path of grid
/// cells: shaped in full it costs about 0.15 ms a kilobyte, on every keystroke. Other long lines
/// are shaped in pieces (see [`Text::shape_line`]).
const LONG_LINE: usize = 4096;
/// The pieces a long line is shaped in are about this long: an edit shapes again the piece it
/// falls in, and a neighbour where it moves a cut, rather than the whole line.
pub(super) const PIECE: usize = 1024;

impl Text {
    /// Shapes one line of editable text into `run`: tabs advance to the next multiple of
    /// [`TAB_COLS`] spaces and other control characters show as a space, while every glyph
    /// keeps the byte range it covers in `s`, so carets and clicks map back to it.
    ///
    /// A line longer than a few kilobytes that is all ASCII (a pasted list of keys) takes the
    /// fast path of grid cells instead, without kerning or ligatures, which such a line does not
    /// miss: shaped in full it would cost a tenth of a second per keystroke at 700 KB.
    ///
    /// Any other long line is shaped in pieces of about a kilobyte, so that
    /// [`Text::reshape_line`] can shape again only the pieces an edit touched. The pieces are
    /// cut where shaping joins no glyphs anyway (see `cuts::cut_before`): at spaces and
    /// punctuation, between CJK characters, and in a long stretch without either (Thai) between
    /// grapheme clusters that shaping is seen not to join. A line with Hebrew, Arabic or bidi
    /// controls is resolved by bidi once, whole, and cut only where each piece resolved alone
    /// gets the levels the line gives it and no reordered run reaches across the cut: the
    /// pieces then follow each other left to right, or right to left in a right-to-left
    /// paragraph, and look as the line shaped whole. Inside a word every piece starts with a
    /// character of the script the word was given before it, if any (see `words`), as the
    /// shaper shapes a word in the script of its first letter.
    pub fn shape_line(&mut self, s: &str, face: Face, run: &mut Run) {
        if s.len() > LONG_LINE && s.is_ascii() {
            Text::reset(run, self.px[face as usize]);
            self.shape_ascii(s, face, run);
            self.grow_tabs(s, face, run);
        } else if s.len() > LONG_LINE {
            Text::reset(run, self.px[face as usize]);
            let bidi = LineBidi::of(s);
            let cuts =
                self.plan_pieces(s, &bidi, &Words::from(s, bidi.levels.as_deref(), 0, Lead::None), s.len(), face).unwrap_or_else(|| vec![(0, Lead::None)]);
            let mut glyphs = std::mem::take(&mut run.glyphs);
            let mut list = Vec::new();
            run.width = self.shape_pieces(s, &cuts, s.len(), 0.0, face, bidi.rtl(), &mut glyphs, &mut list);
            if bidi.rtl() {
                let adv = advances(&list, run.width);
                run.width = place_rtl(&mut list, &mut glyphs, &adv);
            }
            // Grown a piece at a time, it may hold up to twice what it needs.
            glyphs.shrink_to_fit();
            run.glyphs = glyphs;
            run.rtl = bidi.rtl();
            run.pieces = Some(Box::new(Pieces { list, len: s.len(), face, generation: self.generation, rtl: bidi.rtl(), levels: bidi.levels }));
        } else {
            self.shape_line_whole(s, face, run);
        }
    }

    /// [`Text::shape_line`] for a line shaped whole, however long: the short ones, and what
    /// tests hold a line shaped in pieces against.
    pub(super) fn shape_line_whole(&mut self, s: &str, face: Face, run: &mut Run) {
        if !s.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return self.shape_into(s, face, run);
        } else {
            self.shape_controls_as_spaces(s, face, run);
        }
        self.grow_tabs(s, face, run);
    }

    /// Grows each tab in `run` (of `s`, shaped whole) from a space's width to the next tab stop,
    /// in a left-to-right line.
    pub(super) fn grow_tabs(&mut self, s: &str, face: Face, run: &mut Run) {
        if !s.contains('\t') || run.rtl {
            return;
        }
        // Each tab grows from a space's width to the next tab stop; what follows moves along.
        let stop = self.tab_stop(face);
        let mut shift = 0.0;
        for g in &mut run.glyphs {
            g.x += shift;
            shift += to_tab_stop(s, g, stop);
        }
        run.width += shift;
    }

    /// Shapes `s`, which holds control characters, into `run` with each shown as a space. The
    /// text keeps its length, so byte ranges hold: the controls are all single bytes. The
    /// scratch grown for a long text (a long line's one piece, when nothing in it may be cut) is
    /// given back after, so it does not keep the size of that line.
    fn shape_controls_as_spaces(&mut self, s: &str, face: Face, run: &mut Run) {
        let mut shown = std::mem::take(&mut self.scratch);
        shown.clear();
        shown.extend(s.chars().map(|c| if c.is_ascii_control() { ' ' } else { c }));
        self.shape_into(&shown, face, run);
        if shown.capacity() > SCRATCH_KEEP {
            shown = String::new();
        }
        self.scratch = shown;
    }

    /// The width between two tab stops.
    fn tab_stop(&mut self, face: Face) -> f32 {
        (self.space_width(face) * TAB_COLS as f32).max(1.0)
    }

    /// Shapes the pieces of a long line `s` that start at `cuts` (the last one ending at `to`),
    /// one after the other from x `x` on. Their glyphs go onto `out` with byte ranges in `s`
    /// and, left to right, tabs grown to their stops, as the line shaped whole has them; the
    /// pieces go onto `list`, their glyph indices into `out`. Returns the x where they end.
    ///
    /// In a right-to-left paragraph each piece is put with its left end at the pen, in the
    /// order of the text, which is not yet where it goes: [`place_rtl`] puts the pieces from
    /// the right.
    #[allow(clippy::too_many_arguments)]
    fn shape_pieces(&mut self, s: &str, cuts: &[(usize, Lead)], to: usize, x: f32, face: Face, rtl: bool, out: &mut Vec<Glyph>, list: &mut Vec<Piece>) -> f32 {
        let stop = self.tab_stop(face);
        let mut piece = std::mem::take(&mut self.piece);
        let mut pen = x;
        for (k, &(at, lead)) in cuts.iter().enumerate() {
            let end = cuts.get(k + 1).map_or(to, |c| c.0);
            let part = &s[at..end];
            if part.bytes().any(|b| b < 0x20 || b == 0x7f) {
                self.shape_controls_as_spaces(part, face, &mut piece);
            } else {
                self.shape_into(part, face, &mut piece);
            }
            list.push(Piece { start: at as u32, glyph: out.len() as u32, x: pen, w: self.line_w, lead });
            // cosmic-text lays a right-to-left line out leftwards from its rounded width, so its
            // left end is that less the advances.
            let advance: f32 = piece.glyphs.iter().map(|g| g.w).sum();
            let left = if rtl { self.line_w.round() - advance } else { 0.0 };
            let mut shift = 0.0;
            out.extend(piece.glyphs.iter().map(|g| {
                let mut g = *g;
                g.start += at as u32;
                g.end += at as u32;
                g.x += pen + shift - left;
                if !rtl {
                    shift += to_tab_stop(s, &mut g, stop);
                }
                g
            }));
            pen += if rtl { advance } else { piece.width + shift };
        }
        if piece.glyphs.capacity() > SCRATCH_KEEP {
            piece = Run::default();
        }
        self.piece = piece;
        pen
    }

    /// [`Text::shape_line`] into a new run in place of `run`: shaped from nothing, the old run's
    /// room would be grown by doubling.
    fn shape_line_anew(&mut self, s: &str, face: Face, run: &mut Run) {
        *run = Run::default();
        self.shape_line(s, face, run);
    }

    /// Shapes `s`, the edited text of a line that was `old`, into `run`, which holds what
    /// [`Text::shape_line`] (or this) gave for `old`. A line shaped in pieces keeps the pieces the
    /// edit left alone, moved along, and shapes again only those it touched, so typing in a line
    /// of 200 KB shapes a kilobyte or two per key. A line with right-to-left text in it is
    /// resolved by bidi again, whole, and the pieces whose levels the edit changed (as a bracket
    /// typed far from its pair can) are shaped again too. Anything else is shaped as
    /// `shape_line` does, as is a line whose paragraph changed direction.
    pub fn reshape_line(&mut self, old: &str, s: &str, face: Face, run: &mut Run) {
        let fits = |p: &Pieces| p.len == old.len() && p.face == face && p.generation == self.generation;
        let pieces = run.pieces.take().filter(|p| fits(p) && s.len() > LONG_LINE && !s.is_ascii());
        let Some(pieces) = pieces else { return self.shape_line_anew(s, face, run) };
        // What changed: the bytes between the start and the end the two have in common.
        let mut same_start = old.bytes().zip(s.bytes()).take_while(|(a, b)| a == b).count();
        while !s.is_char_boundary(same_start) {
            same_start -= 1;
        }
        let most = old.len().min(s.len()) - same_start;
        let mut same_end = old.bytes().rev().zip(s.bytes().rev()).take_while(|(a, b)| a == b).count().min(most);
        while !s.is_char_boundary(s.len() - same_end) {
            same_end -= 1;
        }
        let (old_end, new_end) = (old.len() - same_end, s.len() - same_end);
        // A line that had no right-to-left text and got none needs no bidi.
        let plain = pieces.levels.is_none() && !s[same_start..new_end].chars().any(turns_bidi);
        let bidi = if plain { LineBidi::plain(s) } else { LineBidi::of(s) };
        if bidi.rtl() != pieces.rtl {
            return self.shape_line_anew(s, face, run);
        }
        let Pieces { mut list, levels: old_levels, rtl, .. } = *pieces;
        let n = list.len();
        let moved = |p: &Piece| p.start as usize - old_end + new_end;
        let mut i = list.partition_point(|p| p.start as usize <= same_start).saturating_sub(1);
        let mut j = list.partition_point(|p| (p.start as usize) < old_end).max(i + 1);
        // The pieces whose levels the edit changed, before and after it, are shaped again too.
        if old_levels.is_some() || bidi.levels.is_some() {
            let (was, now) = (old_levels.as_deref(), bidi.levels.as_deref());
            let end_of = |k: usize| list.get(k + 1).map_or(old.len(), |p| p.start as usize);
            let changed = |k: usize, shift: bool| {
                let r = list[k].start as usize..end_of(k);
                let m = if shift { r.start - old_end + new_end..r.end - old_end + new_end } else { r.clone() };
                !same_levels(was.map(|l| &l[r]), now.map(|l| &l[m]))
            };
            if let Some(k) = (0..i).find(|&k| changed(k, false)) {
                i = k;
            }
            if let Some(k) = (j..n).rev().find(|&k| changed(k, true)) {
                j = k + 1;
            }
        }
        // From the piece the change starts in to the one after the piece it ends in, wider
        // while a cut at either end no longer holds (the edit changed what is next to it), or
        // the cut beyond it is so near the edit that it might not either. The cuts between are
        // made again; those outside have the same text and levels around them.
        let (to, cuts, leads) = loop {
            // Piece i's lead, gone along from the piece before it, whose start and lead the
            // edit, after both, left as they were.
            let words = loop {
                if i == 0 {
                    break Words::from(s, bidi.levels.as_deref(), 0, Lead::None);
                }
                let before = list[i - 1].start as usize;
                if !(before + REACH > same_start && reaches(s, &bidi, before)) {
                    let mut words = Words::from(s, bidi.levels.as_deref(), before, list[i - 1].lead);
                    if self.cut_holds(s, &bidi, &words, list[i].start as usize, face).is_some() {
                        words.lead(list[i].start as usize);
                        break words;
                    }
                }
                i -= 1;
            };
            let from = list[i].start as usize;
            while j < n
                && (list.get(j + 1).is_some_and(|p| moved(p) < new_end + REACH && reaches(s, &bidi, moved(p)))
                    || self.cut_holds(s, &bidi, &words, moved(&list[j]), face).is_none())
            {
                j += 1;
            }
            // A sliver that deleting left is shaped with the piece after it, so pieces do not
            // dwindle.
            if j < n && moved(&list[j]) - from < PIECE / 2 {
                j += 1;
            }
            let to = list.get(j).map_or(s.len(), moved);
            if to <= from && i > 0 {
                i -= 1;
                continue;
            }
            // The cuts after the part keep their place, but the edit may have changed the scripts
            // of the word one starts in however far on, in a word without spaces (a letter of
            // another script typed at its start). Their leads are gone along again until one is
            // as it was past where the edit reaches, which is a long word's length on (see
            // `words::WORD`): a cut whose lead changed, or the lead of the cut before it, or one
            // made only because its word was long, is checked again, and goes with the part
            // when it no longer holds.
            let (mut along, mut leads, mut changed, mut broken) = (words.clone(), Vec::new(), false, None);
            for (k, piece) in list.iter().enumerate().skip(j) {
                let at = moved(piece);
                let before = along.clone();
                let lead = along.lead(at);
                let near = at < new_end + WORD + REACH;
                if !changed && lead == piece.lead && !near {
                    break;
                }
                let again = changed || lead != piece.lead || (near && !lead.carries(s, at));
                if k > j && again && self.cut_holds(s, &bidi, &before, at, face).is_none() {
                    broken = Some(k);
                    break;
                }
                changed = lead != piece.lead;
                leads.push(lead);
            }
            if let Some(k) = broken {
                j = k + 1;
                continue;
            }
            match self.plan_pieces(s, &bidi, &words, to, face) {
                Some(cuts) => break (to, cuts, leads),
                // The part does not resolve alone as in the line: a wider one does, the whole
                // line at the latest.
                None => {
                    i = i.saturating_sub(1);
                    j = (j + 1).min(n);
                }
            }
        };
        for (k, lead) in leads.into_iter().enumerate() {
            list[j + k].lead = lead;
        }
        let old_glyphs = run.glyphs.len();
        let g = glyph_range(&list, i, j, old_glyphs);
        let (g0, g1) = (g.start, g.end);
        // Right to left, what each piece advances, from where it and the one right of it start,
        // so that all can be put from the right again after.
        let mut adv = if rtl { advances_placed(&list, run.width) } else { Vec::new() };
        let mut glyphs = Vec::new();
        let mut fresh = Vec::new();
        let left = if rtl { 0.0 } else { list[i].x };
        let x = self.shape_pieces(s, &cuts, to, left, face, rtl, &mut glyphs, &mut fresh);
        if rtl {
            adv.splice(i..j, advances(&fresh, x));
        }
        let right = list.get(j).map_or(run.width, |p| p.x);
        let added = glyphs.len();
        fresh.iter_mut().for_each(|p| p.glyph += g0 as u32);
        let fresh_n = fresh.len();
        // Room for a little more typing, rather than twice the line as growing by doubling.
        let need = old_glyphs - (g1 - g0) + added;
        if need > run.glyphs.capacity() {
            run.glyphs.reserve_exact(need - run.glyphs.len() + need / 16);
        }
        run.glyphs.splice(g0..g1, glyphs);
        list.splice(i..j, fresh);
        // The pieces after the edit move along by the bytes and glyphs it added.
        let glyph_shift = added as i64 - (g1 - g0) as i64;
        let byte_shift = new_end as i64 - old_end as i64;
        let after = i + fresh_n..list.len();
        for p in &mut list[after.clone()] {
            p.start = (p.start as i64 + byte_shift) as u32;
            p.glyph = (p.glyph as i64 + glyph_shift) as u32;
        }
        let total = run.glyphs.len();
        for k in after.clone() {
            for g in &mut run.glyphs[glyph_range(&list, k, k + 1, total)] {
                g.start = (g.start as i64 + byte_shift) as u32;
                g.end = (g.end as i64 + byte_shift) as u32;
            }
        }
        if rtl {
            run.width = place_rtl(&mut list, &mut run.glyphs, &adv);
        } else {
            // And right along the line by how much wider the edited part became; a tab among
            // them grows or shrinks to its stop, which moves what is right of it.
            let stop = self.tab_stop(face);
            let mut dx = x - right;
            for k in after {
                list[k].x += dx;
                for g in &mut run.glyphs[glyph_range(&list, k, k + 1, total)] {
                    g.x += dx;
                    dx += to_tab_stop(s, g, stop);
                }
            }
            run.width += dx;
        }
        run.pieces = Some(Box::new(Pieces { list, len: s.len(), face, generation: self.generation, rtl, levels: bidi.levels }));
    }
}

/// What each of `list` advances when they were put one after the other, left to right, by
/// [`Text::shape_pieces`], the last ending at `end`.
fn advances(list: &[Piece], end: f32) -> Vec<f32> {
    (0..list.len()).map(|k| list.get(k + 1).map_or(end, |p| p.x) - list[k].x).collect()
}

/// What each of `list` advances, put from the right by [`place_rtl`] in a run `width` wide.
fn advances_placed(list: &[Piece], width: f32) -> Vec<f32> {
    (0..list.len()).map(|k| if k == 0 { width } else { list[k - 1].x } - list[k].x).collect()
}

/// Puts the pieces of a right-to-left line, which advance `adv` each, from the right as
/// cosmic-text lays such a line out whole: the first piece ends at the rounded sum of their
/// widths before rounding, and each one after it ends where the one before starts. Moves
/// their glyphs along; returns the width of the line.
fn place_rtl(list: &mut [Piece], glyphs: &mut [Glyph], adv: &[f32]) -> f32 {
    let width = list.iter().map(|p| p.w).sum::<f32>().round();
    let total = glyphs.len();
    let mut right = width;
    for k in 0..list.len() {
        let x = right - adv[k];
        let dx = x - list[k].x;
        if dx != 0.0 {
            for g in &mut glyphs[glyph_range(list, k, k + 1, total)] {
                g.x += dx;
            }
        }
        list[k].x = x;
        right = x;
    }
    width
}

/// Grows or shrinks the glyph of a tab in `s` to end at the next tab stop, `stop` apart, and
/// returns what its width changed by, which moves the glyphs after it. Other glyphs stay.
fn to_tab_stop(s: &str, g: &mut Glyph, stop: f32) -> f32 {
    if s.as_bytes().get(g.start as usize) != Some(&b'\t') || g.end != g.start + 1 {
        return 0.0;
    }
    let w = ((g.x / stop).floor() + 1.0) * stop - g.x;
    let grow = w - g.w;
    g.w = w;
    grow
}
