//! Lines in spans: widths that add up across faces and sizes, carets and clicks across span
//! boundaries, a bold word inside right-to-left text, the fast path, the kept runs and the
//! inks they are drawn in.

use super::{font_for, plain_mono, text};
use crate::canvas::{Canvas, Rect};
use crate::text::run::Glyph;
use crate::text::spans::valid;
use crate::text::{Face, Run, Span};

/// The caret of every character boundary of `s` in `run`.
fn caret_xs(run: &Run, s: &str) -> Vec<(usize, f32)> {
    s.char_indices().map(|(i, _)| i).chain([s.len()]).map(|i| (i, run.x_of(i, s.len()))).collect()
}

/// Every caret is where a click a little inside it lands: to its right in left-to-right
/// text, to its left in right-to-left text.
fn clicks_land_on_carets(run: &Run, s: &str) {
    for (i, x) in caret_xs(run, s) {
        let g = run.glyphs.iter().find(|g| g.start as usize <= i && i < g.end as usize);
        let rtl = g.map_or(run.is_rtl(), |g| g.rtl);
        let probe = if rtl { x - 0.5 } else { x + 0.5 };
        let at = run.index_at(probe, s.len());
        // Between a right-to-left and a left-to-right stretch two carets share an x: either
        // byte is a fair answer to a click there.
        let twin = caret_xs(run, s).iter().any(|&(j, xj)| j == at && (xj - x).abs() < 0.6);
        assert!(at == i || twin, "byte {i} at x {x}: a click at {probe} gave {at}");
    }
}

/// A run's styles name every glyph's face, so its size is the face's.
fn glyph_face(run: &Run, g: &Glyph) -> Face {
    run.styles[g.style as usize].face
}

/// A glyph is no larger for the style it names, so a grid's kept runs cost what they did.
#[test]
fn a_glyph_stays_small() {
    assert!(std::mem::size_of::<Glyph>() <= 40, "{} bytes", std::mem::size_of::<Glyph>());
}

/// A line in spans is as wide as its parts shaped alone, in bold, in a smaller face and in
/// another family; each glyph is in its span's face, at its size and weight.
#[test]
fn span_widths_add_up() {
    let Some(mut t) = text() else { return };
    let s = "select count from orders";
    let spans = [Span::new(7..12, Face::Bold, 1)];
    let mut run = Run::default();
    t.shape_spans(s, Face::Sans, &spans, &mut run);
    let parts = t.measure_part("select ", Face::Sans) + t.measure_part("count", Face::Bold) + t.measure_part(" from orders", Face::Sans);
    assert!((run.width() - parts).abs() <= 1.0, "{} against {parts}", run.width());
    for g in &run.glyphs {
        let bold = (7..12).contains(&(g.start as usize));
        assert_eq!(glyph_face(&run, g), if bold { Face::Bold } else { Face::Sans }, "byte {}", g.start);
        assert_eq!(g.weight, if bold { 700 } else { 400 }, "byte {}", g.start);
        assert_eq!(run.look_of(g).1, u8::from(bold));
    }
    if t.measure("count", Face::Bold) > t.measure("count", Face::Sans) {
        assert!(run.width() > t.measure(s, Face::Sans), "the bold word makes the line wider");
    } else {
        eprintln!("skipped in part: the sans family has no bold face here");
    }
    // A binary value: its hex in a small monospace, its size in small sans.
    let s = "0x0102FF 3 bytes";
    t.shape_spans(s, Face::MonoTiny, &[Span::new(8..16, Face::Small, 1)], &mut run);
    let parts = t.measure_part("0x0102FF", Face::MonoTiny) + t.measure_part(" 3 bytes", Face::Small);
    assert!((run.width() - parts).abs() <= 1.0, "{} against {parts}", run.width());
    let (tiny, small) = (t.px_of(Face::MonoTiny), t.px_of(Face::Small));
    assert!(run.glyphs.iter().all(|g| run.look_of(g).0 == if g.start < 8 { tiny } else { small }));
    // Without spans it is the line in one face.
    t.shape_spans(s, Face::Sans, &[], &mut run);
    assert!(!run.is_styled());
    assert_eq!(run.width(), t.measure(s, Face::Sans));
}

/// Carets and clicks go across span boundaries as within a span: carets rise left to right,
/// the caret at a boundary is where the first part ends, and a click lands on its caret.
#[test]
fn hits_cross_span_boundaries() {
    let Some(mut t) = text() else { return };
    let s = "Grüße aus Zürich, 東京";
    let spans = [Span::new(0..7, Face::Bold, 1), Span::new(11..19, Face::Large, 0), Span::new(19..20, Face::Mono, 2)];
    let mut run = Run::default();
    t.shape_spans(s, Face::Sans, &spans, &mut run);
    let xs = caret_xs(&run, s);
    assert!(xs.windows(2).all(|w| w[1].1 > w[0].1), "{xs:?}");
    let head = t.measure_part("Grüße", Face::Bold);
    assert!((run.x_of(7, s.len()) - head).abs() <= 1.0, "{} against {head}", run.x_of(7, s.len()));
    clicks_land_on_carets(&run, s);
    assert_eq!(run.index_at(-3.0, s.len()), 0);
    assert_eq!(run.index_at(run.width() + 3.0, s.len()), s.len());
    // The clusters are in text order with their advances, for wrapping.
    let clusters = run.clusters();
    assert!(clusters.windows(2).all(|w| w[0].0 < w[1].0));
    assert!((clusters.iter().map(|c| c.1).sum::<f32>() - run.width()).abs() < 0.01);
}

/// A bold word inside Hebrew: the line stays right to left, the bold word is bold, sits
/// between its neighbours as the text orders them, and carets and clicks map to its bytes. In
/// a left-to-right line the bold Hebrew word runs right to left inside it.
#[test]
fn a_bold_span_inside_right_to_left_text() {
    let Some(mut t) = text() else { return };
    if !font_for('ש') {
        eprintln!("skipped: no font for Hebrew is installed");
        return;
    }
    let s = "שלום עולם טוב";
    let word = s.find("עולם").expect("in the line");
    let bold = word..word + "עולם".len();
    let mut run = Run::default();
    t.shape_spans(s, Face::Sans, &[Span::new(bold.clone(), Face::Bold, 1)], &mut run);
    assert!(run.is_rtl());
    for g in &run.glyphs {
        assert!(g.rtl, "byte {}", g.start);
        assert_eq!(glyph_face(&run, g) == Face::Bold, bold.contains(&(g.start as usize)), "byte {}", g.start);
    }
    // Right to left: the text's start is at the right end, and carets fall leftwards.
    let xs = caret_xs(&run, s);
    assert!(xs.windows(2).all(|w| w[1].1 < w[0].1), "{xs:?}");
    assert!((run.x_of(0, s.len()) - run.width()).abs() < 0.5);
    // The bold word lies between the words before and after it.
    let (right, left) = (run.x_of(bold.start, s.len()), run.x_of(bold.end, s.len()));
    assert!(left < right && right < run.x_of(word - 1, s.len()) + 0.01 && left > run.x_of(s.len(), s.len()));
    let parts = t.measure_part("שלום ", Face::Sans) + t.measure_part("עולם", Face::Bold) + t.measure_part(" טוב", Face::Sans);
    assert!((run.width() - parts).abs() <= 1.0, "{} against {parts}", run.width());
    clicks_land_on_carets(&run, s);

    // In a left-to-right line, the bold Hebrew word reads right to left: its start is at its
    // right edge.
    let s = "say עולם now";
    let word = s.find("עולם").expect("in the line");
    let bold = word..word + "עולם".len();
    t.shape_spans(s, Face::Sans, &[Span::new(bold.clone(), Face::Bold, 1)], &mut run);
    assert!(!run.is_rtl());
    assert!(run.glyphs.iter().filter(|g| bold.contains(&(g.start as usize))).all(|g| g.rtl && glyph_face(&run, g) == Face::Bold));
    let inside: Vec<f32> = s[bold.clone()].char_indices().map(|(i, _)| run.x_of(word + i, s.len())).collect();
    assert!(inside.windows(2).all(|w| w[1] < w[0]), "{inside:?}");
    assert!(run.x_of(word, s.len()) > run.x_of(word - 1, s.len()));
    clicks_land_on_carets(&run, s);
}

/// A grid cell in spans takes the fast path when it is ASCII, with each span's glyphs and
/// advances: the same glyphs and widths as shaping in a monospace face without kerning.
#[test]
fn cell_spans_take_the_fast_path() {
    let Some(mut t) = plain_mono() else { return };
    let s = "0x0102FF 3 bytes";
    let spans = [Span::new(8..16, Face::MonoTiny, 1)];
    let mut full = Run::default();
    t.shape_spans(s, Face::Mono, &spans, &mut full);
    let shapes = t.shapes();
    let mut fast = Run::default();
    t.shape_cell_spans(s, Face::Mono, &spans, &mut fast);
    assert!(t.shapes() - shapes <= 2 * 95, "only the faces' tables were shaped");
    let shapes = t.shapes();
    t.shape_cell_spans(s, Face::Mono, &spans, &mut fast);
    assert_eq!(t.shapes(), shapes, "the fast path shapes nothing");
    let ids = |r: &Run| r.glyphs.iter().map(|g| (g.id, g.style, g.start)).collect::<Vec<_>>();
    assert_eq!(ids(&full), ids(&fast));
    assert!((full.width() - fast.width()).abs() < 1.0, "{} {}", full.width(), fast.width());
    assert_eq!(full.styles, fast.styles);
    // Not ASCII: shaped in full, with its spans.
    t.shape_cell_spans("a⏎b", Face::Mono, &[Span::new(1..4, Face::Mono, 1)], &mut fast);
    assert_eq!(fast.glyphs.iter().map(|g| fast.look_of(g).1).collect::<Vec<_>>(), [0, 1, 0]);
}

/// A short line in spans is shaped once and kept, told apart from the same text with other
/// spans or none, and measured from the kept run.
#[test]
fn lines_in_spans_are_kept() {
    let Some(mut t) = text() else { return };
    let s = "customer_orders";
    let spans = [Span::new(0..3, Face::Bold, 1)];
    let w = t.measure_spans(s, Face::Sans, &spans);
    let shapes = t.shapes();
    assert_eq!(t.measure_spans(s, Face::Sans, &spans), w);
    assert_eq!(t.shapes(), shapes, "kept");
    t.measure_spans(s, Face::Sans, &[Span::new(0..4, Face::Bold, 1)]);
    assert_eq!(t.shapes(), shapes + 1, "other spans, another run");
    assert_eq!(t.measure_spans(s, Face::Sans, &[]), t.measure(s, Face::Sans));
}

/// Spans out of order, overlapping, empty or off a character boundary are not taken.
#[test]
fn spans_must_be_in_order() {
    let s = "Zürich";
    assert!(valid(s, &[Span::new(0..1, Face::Bold, 0), Span::new(1..4, Face::Bold, 1)]));
    assert!(!valid(s, &[Span::new(1..4, Face::Bold, 0), Span::new(0..1, Face::Bold, 1)]));
    assert!(!valid(s, &[Span::new(0..3, Face::Bold, 0), Span::new(2..4, Face::Bold, 1)]));
    assert!(!valid(s, &[Span::new(2..2, Face::Bold, 0)]));
    assert!(!valid(s, &[Span::new(0..2, Face::Bold, 0)]), "ü is two bytes");
    assert!(!valid(s, &[Span::new(0..9, Face::Bold, 0)]));
}

/// Each span is drawn in its ink, and the rest of the line in the first; drawn with one colour
/// (fewer inks than it names) every glyph takes it. A cut line draws its ellipsis in the first
/// ink and stays within its width.
#[test]
fn spans_are_drawn_in_their_inks() {
    let Some(mut t) = text() else { return };
    let (red, green) = (0xff0000, 0x00ff00);
    let s = "plain BOLD";
    let mut run = Run::default();
    t.shape_spans(s, Face::Sans, &[Span::new(6..10, Face::Bold, 1)], &mut run);
    let split = run.x_of(6, s.len()).round() as usize + 10;
    let (w, h) = (200usize, 30usize);
    let mut buf = vec![0u32; w * h];
    let mut c = Canvas::new(&mut buf, w as i32, h as i32);
    t.draw_run_inks(&mut c, &run, Face::Sans, (10, 4), &[red, green], 190);
    let colors = |buf: &[u32], xs: std::ops::Range<usize>| {
        let mut seen = std::collections::BTreeSet::new();
        for (i, &p) in buf.iter().enumerate() {
            let (r, g) = ((p >> 16) & 0xff, (p >> 8) & 0xff);
            if (r > 0 || g > 0) && xs.contains(&(i % w)) {
                // The most of a channel tells which ink blended here.
                seen.insert(if r > g { "red" } else { "green" });
            }
        }
        seen
    };
    assert_eq!(colors(&buf, 0..split - 1), ["red"].into());
    assert_eq!(colors(&buf, split + 1..w), ["green"].into());
    // One colour for all.
    buf.fill(0);
    let mut c = Canvas::new(&mut buf, w as i32, h as i32);
    t.draw_run(&mut c, &run, Face::Sans, (10, 4), red, 190);
    assert_eq!(colors(&buf, 0..w), ["red"].into());
    // Cut: within the width, the ellipsis in the first ink after the plain text.
    buf.fill(0);
    let mut c = Canvas::new(&mut buf, w as i32, h as i32);
    c.set_clip(Rect::new(10, 0, 50, h as i32));
    let drawn = t.draw_run_inks(&mut c, &run, Face::Sans, (10, 4), &[red, green], 50);
    assert!(drawn <= 50);
    assert!(buf.iter().enumerate().all(|(i, &p)| p == 0 || (10..60).contains(&(i % w))));
}
