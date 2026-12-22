use super::kept::KEPT_TEXT;
use super::long_line::{PIECE, cuts_before, leads_of};
use super::*;
use crate::canvas::Canvas;
use std::path::Path;

/// The UI fonts installed here, as the app finds them; `None`, with a note, on a machine
/// without any. The tests bring no fonts of their own: those that need one skip without it.
fn text() -> Option<Text> {
    Text::for_test(14.0)
}

/// Whether a font installed here has `ch`, found through fontconfig and checked in the font
/// files themselves, apart from the fallback code under test.
fn font_for(ch: char) -> bool {
    let mut db = fontdb::Database::new();
    for face in fonts::fallback_for(ch) {
        db.load_font_source(fontdb::Source::File(face.path));
    }
    let ids: Vec<fontdb::ID> = db.faces().map(|f| f.id).collect();
    let mut fs = FontSystem::new_with_locale_and_db("en-US".into(), db);
    ids.into_iter().any(|id| fs.get_font(id, fontdb::Weight::NORMAL).is_some_and(|f| f.as_swash().charmap().map(ch) != 0))
}

/// The text system with a monospace face that has no ligatures or contextual forms, from
/// where distributions put it, for comparing the fast path with shaping; `None`, with a
/// note, where none of them is installed.
fn plain_mono() -> Option<Text> {
    const PLAIN_MONO: &[&str] = &[
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    ];
    let mono = PLAIN_MONO.iter().find(|p| Path::new(p).is_file()).map(|p| FontFace { path: p.into(), index: 0 });
    let t = mono.and_then(|mono| Text::with_fonts(&UiFonts { sans: fonts::ui_fonts().sans, mono: Some(mono), ..Default::default() }, 14.0));
    if t.is_none() {
        eprintln!("skipped: none of DejaVu Sans Mono, Liberation Mono or Noto Sans Mono is installed");
    }
    t
}

/// Only the two UI faces are in the database at start; a character missing from them is
/// asked for once, whether or not a font has it; a CJK character loads a face once, and
/// draws with it (where a CJK font is installed).
#[test]
fn fallback_faces_load_on_first_miss() {
    let Some(mut t) = text() else { return };
    let start = t.faces_loaded();
    assert!(start <= 4, "{start} faces at start");
    let pua = '\u{10fffd}';
    t.shape(&pua.to_string(), Face::Sans);
    t.shape(&pua.to_string(), Face::Sans);
    assert_eq!(t.fallback.lookups, 1);
    if !font_for('中') {
        eprintln!("skipped in part: no font for 中 is installed");
        return;
    }
    let before = t.faces_loaded();
    let run = t.shape("Löwe 中文", Face::Sans);
    assert!(run.glyphs.iter().all(|g| g.id != 0), "{run:?}");
    assert!(t.faces_loaded() > before);
    assert_eq!(t.fallback.lookups, 2, "one lookup for both characters");
    t.shape("中文字", Face::Sans);
    assert_eq!(t.fallback.lookups, 2, "the loaded face has the rest");
}

/// Paragraph separators in text with right-to-left script shape as one line (cosmic-text
/// asserts that a line's paragraphs share a direction), with every byte where it was.
#[test]
fn paragraph_separators_shape_as_one_line() {
    let Some(mut t) = text() else { return };
    let s = "x\u{2029}مرحبا";
    let run = t.shape(s, Face::Sans);
    assert!(run.glyphs.iter().all(|g| s.is_char_boundary(g.start as usize) && g.end as usize <= s.len()), "{run:?}");
    assert!(run.glyphs.iter().any(|g| g.start == 0) && run.glyphs.iter().any(|g| g.start as usize == s.find('م').unwrap()));
    assert!(t.measure("Order missing\u{85}ההזמנה חסרה", Face::Sans) > 0.0);
    for sep in ["\n", "\r", "\u{1c}", "\u{1d}", "\u{1e}", "\u{85}", "\u{2029}"] {
        let s = format!("Name{sep}שלום");
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
        for &i in &bounds {
            let x = run.x_of(i, s.len());
            assert!((0.0..=run.width() + 0.01).contains(&x), "{sep:?}: byte {i} at {x}");
            assert!(s.is_char_boundary(run.index_at(x, s.len())));
        }
    }
    // Drawn on the fast way and the cut way too.
    let mut buf = vec![0u32; 200 * 30];
    let mut c = Canvas::new(&mut buf, 200, 30);
    t.draw(&mut c, (0, 0), "Fehler\u{2029}خطأ في الاتصال\u{85}", Face::Sans, 0xffffff, 60);
    assert!(!t.fit_middle("orders\u{2029}الطلبات_archive_2024", Face::Sans, 80).is_empty());
}

/// Text drawn or measured whole is shaped once and kept; parts measured while searching for
/// a cut are not kept; the kept runs go with a new size and with `release_memory`.
#[test]
fn short_texts_are_shaped_once() {
    let Some(mut t) = text() else { return };
    let mut buf = vec![0u32; 200 * 30];
    let mut c = Canvas::new(&mut buf, 200, 30);
    for _ in 0..3 {
        t.draw(&mut c, (0, 0), "Connections", Face::Sans, 0xffffff, 200);
        t.measure("erp-prod", Face::Sans);
    }
    assert_eq!(t.runs_kept(), 2);
    assert_eq!(t.measure("erp-prod", Face::Sans), t.shape("erp-prod", Face::Sans).width());
    t.measure_part("erp-pr", Face::Sans);
    let cut = t.fit_middle("customer_orders_archive_2024_final", Face::Sans, 80).into_owned();
    assert_eq!(t.runs_kept(), 4, "the name and its cut, not the parts tried");
    let shapes = t.shapes();
    assert_eq!(t.fit_middle("customer_orders_archive_2024_final", Face::Sans, 80), cut);
    assert_eq!(t.shapes(), shapes, "cut once");
    t.draw(&mut c, (0, 0), &"x".repeat(KEPT_TEXT + 1), Face::Sans, 0xffffff, 200);
    assert_eq!(t.runs_kept(), 4, "long text is not kept");
    t.set_px(20.0);
    t.measure("erp-prod", Face::Sans);
    assert_eq!(t.runs_kept(), 1, "shaped again at the new size");
    t.draw(&mut c, (0, 0), "Connections", Face::Sans, 0xffffff, 200);
    assert!(t.glyphs_cached() > 0);
    t.release_memory();
    assert_eq!((t.runs_kept(), t.glyphs_cached()), (0, 0));
    assert!(t.measure("erp-prod", Face::Sans) > 0.0, "and built again when needed");
}

/// A long line of ASCII takes the fast path: one glyph per byte at the table's advances,
/// tabs at their stops, control characters as spaces, carets on their bytes. Shaping a long
/// text in full gives its scratch back after.
#[test]
fn long_ascii_lines_take_the_fast_path() {
    let Some(mut t) = text() else { return };
    t.measure_part(&"Zürich ".repeat(4000), Face::Sans);
    assert!(t.shape.is_none() && t.lines.capacity() == 0, "the scratch of 28 KB of text is given back");
    let s = format!("a\tb\u{7}{}", "'K00001',".repeat(1000));
    let mut run = Run::default();
    t.shape_line(&s, Face::Mono, &mut run);
    assert_eq!(run.glyphs.len(), s.len());
    let space = t.space_width(Face::Mono);
    assert!((run.x_of(2, s.len()) - 4.0 * space).abs() < 0.5, "b at the tab stop");
    assert!(run.glyphs.iter().all(|g| g.id != 0));
    let x = run.x_of(5000, s.len());
    assert_eq!(run.index_at(x + 0.5, s.len()), 5000);
    assert!(run.width() > run.x_of(s.len() - 1, s.len()));
}

/// B40: a long line with control characters and nowhere to cut it is shaped as one piece, the
/// whole line; the scratch that grew to hold it is given back after, as for a short line.
#[test]
fn a_long_piece_with_controls_gives_its_scratch_back() {
    let Some(mut t) = text() else { return };
    let s = "é\u{1}".repeat(10_000);
    let mut run = Run::default();
    t.shape_line(&s, Face::Sans, &mut run);
    assert_eq!(run.pieces.as_ref().map(|p| p.list.len()), Some(1), "one piece, the whole line");
    assert!(t.scratch.capacity() <= SCRATCH_KEEP, "{} bytes of scratch kept", t.scratch.capacity());
}

/// Where `run` (of `s`) puts the caret before every character boundary, for comparing runs.
pub(super) fn carets(run: &Run, s: &str) -> Vec<(usize, f32)> {
    s.char_indices().map(|(i, _)| i).chain([s.len()]).map(|i| (i, run.x_of(i, s.len()))).collect()
}

/// Checks that the pieces of `run` (of `s`) follow each other: each starts at a cut, on the
/// x where the one before ends on the line (left of it in a right-to-left paragraph), and
/// holds the glyphs of its own bytes and the lead of its start (see `long_line::words`).
pub(super) fn check_pieces(run: &Run, s: &str) {
    let p = run.pieces.as_ref().expect("shaped in pieces");
    let leftmost = if p.rtl { p.list[p.list.len() - 1] } else { p.list[0] };
    assert_eq!((p.len, p.list[0].start, p.list[0].glyph), (s.len(), 0, 0));
    // Right to left the line starts where rounding the advances left it, as shaped whole.
    assert!(p.rtl || leftmost.x.abs() < 0.5, "the leftmost piece starts at {}", leftmost.x);
    for (k, w) in p.list.windows(2).enumerate() {
        let (l, r) = if p.rtl { (w[1], w[0]) } else { (w[0], w[1]) };
        assert!(w[0].start < w[1].start && w[0].glyph <= w[1].glyph && l.x <= r.x, "pieces {k}: {w:?}");
        assert!(cuts_before(s, w[1].start as usize), "piece {} starts at no cut, at byte {}", k + 1, w[1].start);
    }
    for k in 0..p.list.len() {
        let bytes = p.list[k].start..p.list.get(k + 1).map_or(s.len() as u32, |q| q.start);
        let glyphs = &run.glyphs[p.glyphs(k, k + 1, run.glyphs.len())];
        assert!(glyphs.iter().all(|g| bytes.contains(&g.start) && g.end <= bytes.end), "piece {k}: glyphs outside {bytes:?}");
    }
    // Each piece keeps the scripts its word has before it, also after edits earlier in the word.
    let kept: Vec<_> = p.list.iter().map(|q| q.lead).collect();
    assert_eq!(kept, leads_of(s, p.list.iter().map(|q| q.start as usize)), "the pieces' leads");
}

/// A long line that is not ASCII is shaped in pieces cut at spaces, between punctuation and
/// a letter, or between CJK characters, never inside a grapheme; put together they give the
/// glyphs, carets and width of the line shaped whole, in a face without ligatures. (Lines
/// with right-to-left text are in `tests::bidi_pieces`.)
#[test]
fn long_lines_are_shaped_in_pieces() {
    let Some(mut t) = plain_mono() else { return };
    let item = |i: usize| format!("{{\"id\":{i},\"name\":\"Zürich Cafe\u{301} 東京都中央区銀座{i}\",\"flag\":\"🇩🇪\"}}");
    // A long hex string has no good cut: it is cut between its digits.
    let hex = "0123456789abcdef".repeat(800);
    let s = format!("{},\"blob\":\"{hex}\"", (0..400).map(item).collect::<Vec<_>>().join(","));
    let mut run = Run::default();
    t.shape_line(&s, Face::Mono, &mut run);
    check_pieces(&run, &s);
    let at = s.find(&hex).unwrap();
    let in_hex = run.pieces.as_ref().unwrap().list.iter().filter(|p| (at..at + hex.len()).contains(&(p.start as usize))).count();
    assert!(in_hex >= hex.len() / (4 * PIECE), "{in_hex} cuts in {} bytes of hex", hex.len());
    assert!(run.pieces.as_ref().unwrap().list.len() > s.len() / (2 * PIECE), "{} pieces", run.pieces.as_ref().unwrap().list.len());
    let whole = t.shape(&s, Face::Mono);
    assert!(whole.pieces.is_none());
    let spans = |r: &Run| r.glyphs.iter().map(|g| (g.start, g.end)).collect::<Vec<_>>();
    assert_eq!(spans(&run), spans(&whole));
    assert!((run.width() - whole.width()).abs() < 0.5, "{} vs {}", run.width(), whole.width());
    for ((i, a), (_, b)) in carets(&run, &s).into_iter().zip(carets(&whole, &s)) {
        assert!((a - b).abs() < 0.5, "byte {i}: {a} in pieces, {b} whole");
        assert_eq!(run.index_at(a + 0.25, s.len()), whole.index_at(a + 0.25, s.len()), "byte {i}");
    }
}

/// Random edits to a long line, reshaped from the run before each: the pieces stay well
/// formed, carets and the width stay those of the edited line shaped anew, and each edit
/// shapes a few kilobytes at most, Hebrew typed into it and deleted again too. Tabs keep to
/// their stops however the text before them moves.
#[test]
fn reshaped_lines_match_shaping_anew() {
    let Some(mut t) = text() else { return };
    let mut s = (0..300).map(|i| format!("[\"ä{i}\",\t\"東京{i}\", {{\"k\": \"e\u{301}\"}}], ")).collect::<String>();
    let mut run = Run::default();
    t.shape_line(&s, Face::Mono, &mut run);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let bits = ["a", " ", ",", "\"", "ü", "東", "\t", "\u{301}", "👍🏽", ", \"x\": ", "{}", "ש"];
    let mut fresh = Run::default();
    for step in 0..300 {
        let old = s.clone();
        let mut at = (next(s.len())..).find(|&i| s.is_char_boundary(i)).unwrap();
        // Often right at a cut, or just before one, where an accent or a deleted space
        // undoes it.
        if let Some(p) = run.pieces.as_ref().filter(|_| next(3) == 0) {
            let cut = p.list[next(p.list.len())].start as usize;
            at = if next(2) == 0 { cut } else { s[..cut].char_indices().next_back().map_or(0, |(i, _)| i) };
        }
        if next(3) == 0 {
            let end = (at + 1 + next(40)..).find(|&i| i >= s.len() || s.is_char_boundary(i)).unwrap().min(s.len());
            s.replace_range(at..end, "");
        } else {
            s.insert_str(at, bits[next(bits.len())]);
        }
        if s.contains('ש') && next(2) == 0 {
            s = s.replace('ש', "");
        }
        let before = t.shaped_bytes();
        t.reshape_line(&old, &s, Face::Mono, &mut run);
        let shaped = t.shaped_bytes() - before;
        check_pieces(&run, &s);
        // Taking all the Hebrew out at once changes the line in many places. With Hebrew in
        // it, a cut near the edit is checked a little further around (`cuts::REACH`).
        let bound = if old.contains('ש') && !s.contains('ש') {
            u64::MAX
        } else if s.contains('ש') {
            6 * PIECE as u64 + 512
        } else {
            4 * PIECE as u64 + 64
        };
        assert!(shaped <= bound, "step {step}: {shaped} bytes shaped for one edit");
        // Shaping anew is what takes the time: compared every few edits.
        if step % 10 != 9 {
            continue;
        }
        t.shape_line(&s, Face::Mono, &mut fresh);
        assert!((run.width() - fresh.width()).abs() < 1.0, "step {step}: width {} vs {}", run.width(), fresh.width());
        for ((i, a), (_, b)) in carets(&run, &s).into_iter().zip(carets(&fresh, &s)).step_by(7) {
            assert!((a - b).abs() < 1.0, "step {step}, byte {i}: {a} reshaped, {b} anew");
        }
    }
}

/// Clusters come in text order, at character boundaries, with their advances, a letter with
/// its mark as one, for cutting without shaping again. Their sum is about the run's width
/// (glyph positions and hinted advances round apart, and joined letters overlap).
#[test]
fn clusters_come_in_text_order() {
    let Some(mut t) = text() else { return };
    for s in ["SHA256:p2QAMXNIC1TJYWeIOttrVc98", "cafe\u{301}s", "مرحبا بالعالم"] {
        let run = t.shape(s, Face::Sans);
        let cl = run.clusters();
        assert!(cl.windows(2).all(|w| w[0].0 < w[1].0) && cl.iter().all(|c| s.is_char_boundary(c.0)), "{s}: {cl:?}");
        let sum: f32 = cl.iter().map(|c| c.1).sum();
        assert!((sum - run.width()).abs() <= run.width() * 0.1 + 1.0, "{s}: {sum} vs {}", run.width());
    }
    assert_eq!(t.shape("cafe\u{301}s", Face::Sans).clusters().len(), 5);
}

/// Cut text, ellipsis included, stays within `max_w`, however narrow, and draws nothing
/// outside it.
#[test]
fn cut_text_stays_within_max_w() {
    let Some(mut t) = text() else { return };
    for s in ["Downloads and more", "مرحبا بالعالم والكون"] {
        let run = t.shape(s, Face::Sans);
        for max_w in 1..(run.width() as i32 + 4) {
            let mut buf = vec![0u32; 300 * 30];
            let mut c = Canvas::new(&mut buf, 300, 30);
            // A glyph's ink may reach past its advance: callers clip to the box.
            c.set_clip(crate::canvas::Rect::new(10, 0, max_w, 30));
            let drawn = t.draw_run(&mut c, &run, Face::Sans, (10, 4), 0xffffff, max_w);
            assert!(drawn <= max_w, "{s} max_w {max_w}: drew {drawn}");
            for (i, &p) in buf.iter().enumerate() {
                assert!(p == 0 || (i % 300) < 10 + max_w as usize, "{s} max_w {max_w}: pixel at x {}", i % 300);
            }
        }
    }
}

/// The fast path gives the same glyphs as shaping for text without kerning pairs, and
/// widths within a pixel or two for text with them, in a face without ligatures (which the
/// fast path leaves out by design).
#[test]
fn ascii_fast_path_matches_shaping() {
    let Some(mut t) = plain_mono() else { return };
    let s = "12345.678 select_id";
    let full = t.shape(s, Face::Mono);
    let mut fast = Run::default();
    t.shape_cell(s, Face::Mono, &mut fast);
    assert_eq!(full.glyphs.iter().map(|g| g.id).collect::<Vec<_>>(), fast.glyphs.iter().map(|g| g.id).collect::<Vec<_>>());
    assert!((full.width() - fast.width()).abs() < 1.0, "{} {}", full.width(), fast.width());
    // Not ASCII: shaped in full.
    t.shape_cell("Zürich", Face::Sans, &mut fast);
    assert_eq!(fast.glyphs.len(), 6);
    assert!(t.ascii[Face::Sans as usize].is_none(), "no table built for it");
}

/// A name cut in the middle keeps its start and its end, and fits.
#[test]
fn names_are_cut_in_the_middle() {
    let Some(mut t) = text() else { return };
    let name = "customer_orders_archive_2024_final";
    assert_eq!(t.fit_middle(name, Face::Sans, 10_000), name);
    let full = t.measure(name, Face::Sans) as i32;
    for max_w in [full / 2, full / 3, 60] {
        let cut = t.fit_middle(name, Face::Sans, max_w).into_owned();
        assert!(t.measure(&cut, Face::Sans) <= max_w as f32 + 0.01, "{max_w}: {cut}");
        assert!(cut.starts_with("cu") && cut.ends_with("al") && cut.contains('…'), "{max_w}: {cut}");
    }
    assert_eq!(t.fit_middle(name, Face::Sans, 1), "");
}

/// Carets and clicks map to bytes both ways, left to right and right to left; tabs reach
/// their stops.
#[test]
fn carets_and_hits_map_to_bytes() {
    let Some(mut t) = text() else { return };
    let s = "Grüße 東京";
    let run = t.shape(s, Face::Sans);
    let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
    let xs: Vec<f32> = bounds.iter().map(|&i| run.x_of(i, s.len())).collect();
    assert!(xs.windows(2).all(|w| w[1] > w[0]), "{xs:?}");
    assert_eq!(xs[0], 0.0);
    assert!((xs[xs.len() - 1] - run.width()).abs() < 0.01);
    for (&i, &x) in bounds.iter().zip(&xs) {
        assert_eq!(run.index_at(x + 0.5, s.len()), i, "byte {i}");
    }
    assert_eq!(run.index_at(-5.0, s.len()), 0);
    assert_eq!(run.index_at(run.width() + 5.0, s.len()), s.len());
    // Arabic runs right to left: its start is at the right.
    let a = "مرحبا";
    let run = t.shape(a, Face::Sans);
    assert!(run.is_rtl());
    assert!((run.x_of(0, a.len()) - run.width()).abs() < 0.5, "{} of {}", run.x_of(0, a.len()), run.width());
    assert!(run.x_of(a.len(), a.len()) < 0.5);
    assert_eq!(run.index_at(run.width() - 0.5, a.len()), 0);
    assert_eq!(run.index_at(0.5, a.len()), a.len());
    // A tab reaches the next stop of four spaces; the caret after it is there.
    let mut tabbed = Run::default();
    t.shape_line("ab\tc", Face::Mono, &mut tabbed);
    let space = t.space_width(Face::Mono);
    assert!((tabbed.x_of(3, 4) - 4.0 * space).abs() < 0.5);
    assert!((tabbed.width() - 5.0 * space).abs() < 0.5);
}

/// Other fonts while the window is open: the sizes stay, runs shaped before are told to be
/// invalid, and fonts that cannot be read change nothing.
#[test]
fn other_fonts_keep_the_sizes() {
    let Some(mut t) = text() else { return };
    t.set_sizes([20.0, 15.0, 12.0]);
    let (g, sizes, sans) = (t.generation(), [Face::Sans, Face::Mono].map(|f| t.px_of(f)), t.family(Face::Sans).to_string());
    assert!(!t.set_fonts(&UiFonts::default()), "no file to read");
    assert_eq!((t.generation(), t.family(Face::Sans)), (g, sans.as_str()));
    let fonts = kvero_platform::fonts::ui_fonts();
    // The monospace face for both, which is another family than the sans one.
    assert!(t.set_fonts(&UiFonts { sans: fonts.mono.clone(), sans_bold: fonts.mono_bold.clone(), ..fonts }));
    assert!(t.generation() > g);
    assert_eq!([Face::Sans, Face::Mono].map(|f| t.px_of(f)), sizes);
    assert_eq!(t.family(Face::Sans), t.family(Face::Mono));
}

/// A new size invalidates runs and gives taller lines.
#[test]
fn size_changes_bump_the_generation() {
    let Some(mut t) = text() else { return };
    let (g, m) = (t.generation(), t.metrics(Face::Sans));
    assert!(m.height >= 14 && m.ascent > 0 && m.ascent < m.height, "{m:?}");
    t.set_px(14.0);
    assert_eq!(t.generation(), g);
    t.set_px(28.0);
    assert!(t.generation() > g && t.metrics(Face::Sans).height > m.height);
    // Each face its own size: the grid is set in the sans family at its size.
    t.set_sizes([14.0, 20.0, 10.0]);
    assert_eq!((t.px(), t.px_of(Face::Mono), t.px_of(Face::Grid)), (14.0, 20.0, 10.0));
    assert!(t.metrics(Face::Mono).height > t.metrics(Face::Sans).height);
    assert!(t.metrics(Face::Grid).height < t.metrics(Face::Sans).height);
    assert!(t.measure("orders", Face::Grid) < t.measure("orders", Face::Sans));
}

mod bidi_lines;
mod bidi_pieces;
mod spans;
