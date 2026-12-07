//! Long lines with right-to-left text, bidi controls or no spaces (Thai), shaped in pieces:
//! put together, the pieces give the glyphs, carets and hits of the line shaped whole, also
//! after edits at and next to the cuts.

use super::{carets, check_pieces, text};
use crate::text::long_line::{PIECE, WORD};
use crate::text::run::Glyph;
use crate::text::{Face, Run, Text};

/// About 40 KB of `unit`, with `n` added to every repetition so that the pieces differ.
fn line(unit: &str) -> String {
    line_of(unit, 40 * 1024)
}

/// About `size` bytes of `unit`, numbered as [`line`] does.
fn line_of(unit: &str, size: usize) -> String {
    (0..size / unit.len() + 1).map(|n| unit.replace('#', &n.to_string())).collect()
}

/// The lines the tests shape, about `size` bytes each: Hebrew and Arabic paragraphs with
/// numbers, brackets and Latin words in them, English with Hebrew strings, English with
/// isolates and marks, and Thai without a single space.
fn lines(size: usize) -> Vec<(&'static str, String)> {
    vec![
        ("Hebrew", line_of("שלום עולם, זהו טקסט בעברית (מספר #) ו-SQL כאן. ", size)),
        ("Arabic", line_of("مرحبا بالعالم، هذا نص عربي (رقم ١٢٣ و#) مع select هنا. ", size)),
        ("English and Hebrew", line_of("select name, 'שלום עולם' as greeting, (id + #) from users where n = 'אבג 12'; ", size)),
        ("isolates and marks", line_of("key \u{2067}שם (#)\u{2069} = \u{200f}value [x\u{2066}abc\u{2069}] ", size)),
        ("Thai", line_of("ภาษาไทยเป็นภาษาที่ไม่มีการเว้นวรรคระหว่างคำ#", size)),
    ]
}

/// `s` shaped whole, as a short line is.
fn whole(t: &mut Text, s: &str) -> Run {
    let mut run = Run::default();
    t.shape_line_whole(s, Face::Mono, &mut run);
    run
}

/// The glyphs of a run in the order of the text: shaping puts those of a right-to-left line
/// from the right, and the order within a line is no matter to carets, hits or drawing.
fn in_text_order(r: &Run) -> Vec<Glyph> {
    let mut g = r.glyphs.clone();
    g.sort_by_key(|g| (g.start, g.end));
    g
}

/// What a glyph is, apart from where it is.
fn ident(g: &Glyph) -> (fontdb::ID, u16, u32, u32, bool) {
    (g.font, g.id, g.start, g.end, g.rtl)
}

/// Checks that `run` of `s` gives what `whole` (the same text shaped whole, or anew) gives: the
/// same glyphs at the same places, the same width, and the same carets and hits.
fn same_as(run: &Run, whole: &Run, s: &str, what: &str) {
    assert_eq!(run.rtl, whole.rtl, "{what}: direction");
    let (a, b) = (in_text_order(run), in_text_order(whole));
    if let Some(k) = (0..a.len().max(b.len())).find(|&k| a.get(k).map(ident) != b.get(k).map(ident)) {
        let near = |r: &[Glyph]| r[k.saturating_sub(2)..(k + 3).min(r.len())].iter().map(ident).collect::<Vec<_>>();
        let at = a.get(k).or(b.get(k)).map_or(0, |g| g.start as usize);
        let from = s[..at].char_indices().rev().nth(6).map_or(0, |(i, _)| i);
        let text: String = s[from..].chars().take(14).collect();
        let cuts = |r: &Run| r.pieces.as_ref().map(|p| p.list.iter().map(|q| q.start).filter(|&c| (c as usize).abs_diff(at) < 400).collect::<Vec<_>>());
        panic!(
            "{what}: glyph {k} of {}/{} differs, near {text:?} (cuts near it {:?} and {:?}):\n pieces {:?}\n whole  {:?}",
            a.len(),
            b.len(),
            cuts(run),
            cuts(whole),
            near(&a),
            near(&b)
        );
    }
    // A right-to-left line is laid out from its right end, the rounded sum of its words'
    // widths, which cosmic-text adds up in single precision: over 200,000 pixels that sum
    // drifts by some pixels, and so does where the line starts. Its glyphs are compared from
    // the right end.
    let (ra, rb) = if run.rtl { (run.width(), whole.width()) } else { (0.0, 0.0) };
    for (a, b) in a.iter().zip(&b) {
        let same = ((a.x - ra) - (b.x - rb)).abs() < 0.5 && (a.y - b.y).abs() < 0.01 && (a.w - b.w).abs() < 0.01;
        assert!(same, "{what}: glyph of byte {} at {} vs {}", a.start, a.x - ra, b.x - rb);
    }
    let drift = if run.rtl { whole.width() * 2e-4 } else { 0.0 };
    assert!((run.width() - whole.width()).abs() < 0.5 + drift, "{what}: width {} vs {}", run.width(), whole.width());
    for (k, ((i, a), (_, b))) in carets(run, s).into_iter().zip(carets(whole, s)).enumerate() {
        // The caret after the text is at 0 in both, its left end.
        let (ra, rb) = if i == s.len() { (0.0, 0.0) } else { (ra, rb) };
        assert!(((a - ra) - (b - rb)).abs() < 0.5, "{what}, byte {i}: caret {} in pieces, {} whole", a - ra, b - rb);
        // A hit looks through the glyphs from the left: in a line shaped whole, all of them.
        if k % 5 == 0 {
            assert_eq!(run.index_at(a + 0.25, s.len()), whole.index_at(b + 0.25, s.len()), "{what}: hit at byte {i}");
        }
    }
}

/// Each line is cut into many pieces (Thai between grapheme clusters) and looks as the line
/// shaped whole: glyphs, positions, carets and hits.
#[test]
fn bidi_and_thai_lines_are_shaped_in_pieces_as_whole() {
    let Some(mut t) = text() else { return };
    for (what, s) in lines(40 * 1024) {
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        check_pieces(&run, &s);
        assert!(run.pieces_len() > s.len() / (4 * PIECE), "{what}: {} pieces in {} bytes", run.pieces_len(), s.len());
        let whole = whole(&mut t, &s);
        same_as(&run, &whole, &s, what);
    }
}

/// A right-to-left paragraph lays its pieces out from the right: the first byte's caret is at
/// the right end, the last one's at the left.
#[test]
fn right_to_left_pieces_start_at_the_right() {
    let Some(mut t) = text() else { return };
    let s = line("שלום עולם #. ");
    let mut run = Run::default();
    t.shape_line(&s, Face::Mono, &mut run);
    assert!(run.is_rtl() && run.pieces_len() > 10);
    assert!((run.x_of(0, s.len()) - run.width()).abs() < 0.5);
    assert!(run.x_of(s.len(), s.len()) < 0.5);
    assert_eq!(run.index_at(run.width() - 0.25, s.len()), 0);
    assert_eq!(run.index_at(0.25, s.len()), s.len());
}

/// Random edits, many of them at a cut or a character before one, reshaped from the run
/// before each: the pieces stay well formed and give what shaping the edited line anew gives,
/// and every few edits what shaping it whole gives. An edit of letters, spaces or digits
/// shapes a few kilobytes; a bracket, an isolate or a mark may change levels far from it, and
/// what they changed is shaped again.
#[test]
fn edits_to_bidi_and_thai_lines_match_shaping_anew() {
    let Some(mut t) = text() else { return };
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let local = ["ש", "م", " ", "x", "7", "٣", "ม", "ี", ", ", "שלום ", "بال", "\u{301}"];
    let far = ["(", ")", "[", "\u{2067}", "\u{2069}", "\u{200f}", "\u{202b}", "\u{202c}"];
    for (what, mut s) in lines(12 * 1024) {
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        let mut fresh = Run::default();
        for step in 0..40 {
            let old = s.clone();
            let mut at = (next(s.len())..).find(|&i| s.is_char_boundary(i)).unwrap();
            if let Some(p) = run.pieces.as_ref().filter(|_| next(2) == 0) {
                let cut = p.list[next(p.list.len())].start as usize;
                at = if next(2) == 0 { cut } else { s[..cut].char_indices().next_back().map_or(0, |(i, _)| i) };
            }
            let bit = if next(5) == 0 { far[next(far.len())] } else { local[next(local.len())] };
            if next(3) == 0 {
                let end = (at + 1 + next(12)..).find(|&i| i >= s.len() || s.is_char_boundary(i)).unwrap().min(s.len());
                s.replace_range(at..end, "");
            } else {
                s.insert_str(at, bit);
            }
            let (before, was_rtl) = (t.shaped_bytes(), run.is_rtl());
            t.reshape_line(&old, &s, Face::Mono, &mut run);
            let shaped = t.shaped_bytes() - before;
            check_pieces(&run, &s);
            // A paragraph that changed direction is shaped anew, and one with a bracket, an isolate
            // or a mark may change levels far away. Thai in a right-to-left paragraph (a Hebrew
            // letter typed at its start) is all at another level than the paragraph: nowhere to cut.
            let wide = run.is_rtl() != was_rtl || run.pieces_len() <= 2 || [&old, &s].iter().any(|x| x.chars().any(|c| far.iter().any(|f| f.starts_with(c))));
            assert!(wide || shaped <= 6 * PIECE as u64 + 512, "{what}, step {step}: {shaped} bytes shaped for one edit");
            t.shape_line(&s, Face::Mono, &mut fresh);
            same_as(&run, &fresh, &s, &format!("{what}, step {step}, reshaped against anew"));
            if step == 39 {
                let whole = whole(&mut t, &s);
                same_as(&run, &whole, &s, &format!("{what}, step {step}, reshaped against whole"));
            }
        }
    }
}

/// Checks that a line of `s` shaped in pieces and shaped whole agree; for the cases below.
fn agrees(t: &mut Text, s: &str, what: &str) -> usize {
    let mut run = Run::default();
    t.shape_line(s, Face::Mono, &mut run);
    check_pieces(&run, s);
    let whole = whole(t, s);
    same_as(&run, &whole, s, what);
    run.pieces_len()
}

/// Places where cutting would change what bidi makes of the line are not cut: a bracket pair
/// spanning the line around text of the other direction, an isolate left open, an embedding
/// open over the whole line, numbers after Arabic letters across a would-be cut.
#[test]
fn cuts_that_would_change_bidi_are_not_made() {
    let Some(mut t) = text() else { return };
    // English paragraph, a bracket opened between Hebrew words and closed at the end.
    let s = format!("abc שלום ({}) def", line("עולם טוב # "));
    agrees(&mut t, &s, "bracket around Hebrew");
    // An isolate opened near the start and never closed: nothing after it is at level 0.
    let s = format!("abc \u{2067}{}", line("שלום abc # "));
    agrees(&mut t, &s, "open isolate");
    // An embedding over the whole line.
    let s = format!("\u{202b}{}", line("abc שלום # "));
    agrees(&mut t, &s, "open embedding");
    // European digits that follow Arabic letters are Arabic numbers there.
    let s = line("رقم 1+2 و 3-4 ");
    agrees(&mut t, &s, "numbers after Arabic");
    // A line in pieces with a tab in a right-to-left paragraph: tabs show as a space there.
    let s = line("שלום\tעולם # ");
    agrees(&mut t, &s, "tabs right to left");
    let s = line("abc\tשלום\tx # ");
    assert!(agrees(&mut t, &s, "tabs left to right") > 10);
}

/// A right-to-left line that starts with a number or with Latin in an isolate (which leaves
/// the paragraph right to left), whose first run is not at the paragraph's level (cosmic-text
/// 0.19 dropped it, see `tests::bidi_lines`): shaped in pieces as whole, with its start at the
/// right end, and the same after typing before it.
#[test]
fn right_to_left_lines_that_start_with_a_number_are_shaped_in_pieces_as_whole() {
    let Some(mut t) = text() else { return };
    for (what, head) in [("number", "26 "), ("isolated Latin", "\u{2066}abc def\u{2069} "), ("Arabic number", "123 ")] {
        let body = if what == "Arabic number" { line("مرحبا بالعالم # ") } else { line("שלום עולם # ") };
        let s = format!("{head}{body}");
        let n = agrees(&mut t, &s, what);
        assert!(n > 10, "{what}: {n} pieces");
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        let first = head.char_indices().find(|&(_, c)| c.is_alphanumeric()).map_or(0, |(i, _)| i) as u32;
        assert!(run.glyphs.iter().any(|g| g.start == first), "{what}: the head is drawn");
        assert!(run.is_rtl() && run.x_of(0, s.len()) > run.width() - 200.0, "{what}: the first byte's caret at {}", run.x_of(0, s.len()));
        let typed = format!("7{s}");
        t.reshape_line(&s, &typed, Face::Mono, &mut run);
        check_pieces(&run, &typed);
        same_as(&run, &whole(&mut t, &typed), &typed, &format!("{what}, typed before"));
    }
}

/// Some kilobytes of SQL with spaces, cut at its spaces, so that a word after it shorter than
/// [`WORD`] is in a line long enough to be shaped in pieces.
fn sql_before() -> String {
    line_of("select name from t # ", 6 * 1024)
}

/// A Thai word without spaces that starts with a letter of another script, right before the
/// Thai: shaped whole, harfrust shapes that word, Thai and all, in the script of its first
/// letter, which gives the tone marks other glyphs than Thai does. Pieces that started in Thai
/// further on drew Thai's (B102). A word up to [`WORD`] long is now cut only where its script
/// is that of the piece, so this one is not cut at all, and looks as whole, also after typing
/// the letter before a Thai word that was cut. A digit or quote has no script of its own, and
/// a space ends the word: that Thai is still cut.
#[test]
fn thai_after_a_letter_of_another_script_is_shaped_as_whole() {
    let Some(mut t) = text() else { return };
    let (sql, thai) = (sql_before(), line_of("ภาษาไทย#ที่ไม่มี", WORD - 512));
    for head in ["x", "ab", "N'", "\u{94d}", "1", "'", "x "] {
        let s = format!("{sql}{head}{thai}");
        agrees(&mut t, &s, &format!("{head:?} before Thai"));
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        let in_thai = run.pieces.as_ref().unwrap().list.iter().filter(|p| p.start as usize > sql.len() + head.len()).count();
        let cut = matches!(head, "1" | "'" | "x ");
        assert!(if cut { in_thai >= 2 } else { in_thai == 0 }, "{head:?} before Thai: {in_thai} cuts in the Thai");
        let plain = format!("{sql}{thai}");
        t.shape_line(&plain, Face::Mono, &mut run);
        t.reshape_line(&plain, &s, Face::Mono, &mut run);
        check_pieces(&run, &s);
        same_as(&run, &whole(&mut t, &s), &s, &format!("{head:?} typed before Thai"));
    }
}

/// Deleting the space between a Latin word and a Thai one joins them, so the Thai far after
/// the edit takes the Latin word's script; typing it again splits them, and the Thai is cut
/// again. Each time the line reshaped gives what it gives shaped whole.
#[test]
fn joining_and_splitting_words_changes_their_script_far_from_the_edit() {
    let Some(mut t) = text() else { return };
    let sql = sql_before();
    let spaced = format!("{sql}x {}", line_of("ภาษาไทย#ที่ไม่มี", WORD - 512));
    let joined = format!("{sql}x{}", &spaced[sql.len() + 2..]);
    let mut run = Run::default();
    t.shape_line(&spaced, Face::Mono, &mut run);
    let cut = run.pieces_len();
    for (old, s, what) in [(&spaced, &joined, "space deleted"), (&joined, &spaced, "space typed again")] {
        t.reshape_line(old, s, Face::Mono, &mut run);
        check_pieces(&run, s);
        same_as(&run, &whole(&mut t, s), s, what);
        if what == "space deleted" {
            assert!(run.pieces_len() < cut, "the Thai is no longer cut");
        }
    }
    assert_eq!(run.pieces_len(), cut, "cut again as before");
}

/// A word longer than [`WORD`] with letters of two scripts and no sure start (minified JSON
/// with Thai or Hebrew and Arabic values) is cut anyway past that: shaped whole on every key
/// it would cost seconds. Its pieces stay near [`PIECE`] long, and typing in its middle shapes
/// a few kilobytes a key.
#[test]
fn long_words_of_mixed_scripts_are_cut_past_a_bound() {
    let Some(mut t) = text() else { return };
    let json = |values: [&str; 2], size: usize| -> String {
        let mut s = String::from("{");
        for n in 0.. {
            if s.len() >= size {
                break;
            }
            s.push_str(&format!("\"k{n}\":\"{}\",", values[n % 2]));
        }
        s
    };
    for (what, mut s) in [("Thai", json(["ภาษาไทย", "ที่ไม่มี"], 224 * 1024)), ("Hebrew and Arabic", json(["שלום", "مرحبا"], 64 * 1024))]
    {
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        check_pieces(&run, &s);
        let p = &run.pieces.as_ref().unwrap().list;
        let longest = (0..p.len()).map(|k| p.get(k + 1).map_or(s.len(), |q| q.start as usize) - p[k].start as usize).max().unwrap();
        assert!(longest <= WORD + 2 * PIECE, "{what}: a piece of {longest} bytes");
        let mut at = (s.len() / 2..).find(|&i| s.is_char_boundary(i)).unwrap();
        for _ in 0..5 {
            let old = s.clone();
            s.insert(at, 'ม');
            at += "ม".len();
            let before = t.shaped_bytes();
            t.reshape_line(&old, &s, Face::Mono, &mut run);
            let shaped = t.shaped_bytes() - before;
            assert!(shaped <= (WORD + 6 * PIECE) as u64, "{what}: {shaped} bytes shaped for one key");
            check_pieces(&run, &s);
        }
    }
}

/// Long lines of many more kinds, each shaped in pieces as whole: emoji sequences, combining
/// marks, Devanagari and Hangul without spaces, CJK punctuation and kana, zero width spaces,
/// Syriac, Thai with Latin and digits in its words, paragraph separators, Arabic quoted in
/// English, brackets in a right-to-left paragraph.
#[test]
fn lines_of_many_kinds_are_shaped_in_pieces_as_whole() {
    let Some(mut t) = text() else { return };
    let kinds = [
        ("emoji sequences", "a👩\u{200d}👩\u{200d}👧b👍🏽c🇩🇪d1\u{fe0f}\u{20e3}e #, "),
        ("combining marks", "cafe\u{301}\u{302}.x\u{301}#,a\u{308}"),
        ("Devanagari without spaces", "क्षत्रियहिन्दीभाषा#"),
        ("Thai with Latin and digits", "ภาษา12ไทย#ab"),
        ("Thai after Latin", "abcภาษาไทย#ที่ไม่มี "),
        ("CJK punctuation and kana", "東京都、中央区。銀座#「東京」とうきょう"),
        ("Hangul", "\u{1100}\u{1161}\u{11a8}한국어#"),
        ("zero width spaces", "abc\u{200b}def#\u{200b}"),
        ("paragraph separators", "abc\u{2029}שלום #\u{85} "),
        ("Syriac", "ܫܠܡܐ ܥܠܡܐ # "),
        ("Arabic quoted in English", "select 'مرحبا' as x, # "),
        ("brackets right to left", "שלום (abc #) [x] "),
    ];
    for (what, unit) in kinds {
        agrees(&mut t, &line_of(unit, 9 * 1024), what);
    }
}

/// Random edits to lines where the word a cut falls in decides the script of the piece after
/// it: letters of other scripts, marks, spaces and digits typed at, next to and before the
/// cuts, and at the start of the line, reshaped from the run before each, give what shaping
/// the line anew gives, and at the end what shaping it whole gives.
#[test]
fn edits_that_change_a_words_script_match_shaping_anew() {
    let Some(mut t) = text() else { return };
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let bits = ["a", "x", " ", "1", "ิ", "เ", "ภ", "\u{94d}", "क", "東", "'", "(", "\u{301}"];
    for (what, unit) in [("Thai", "ภาษาไทย#ที่ไม่มี"), ("Devanagari", "क्षत्रियहिन्दीभाषा#"), ("CJK", "東京都、中央区。銀座#「東京」")]
    {
        let mut s = line_of(unit, 8 * 1024);
        let mut run = Run::default();
        t.shape_line(&s, Face::Mono, &mut run);
        let mut fresh = Run::default();
        for step in 0..30 {
            let old = s.clone();
            let mut at = (next(s.len())..).find(|&i| s.is_char_boundary(i)).unwrap();
            if let Some(p) = run.pieces.as_ref().filter(|_| next(3) != 0) {
                let cut = p.list[next(p.list.len())].start as usize;
                at = match next(3) {
                    0 => cut,
                    1 => s[..cut].char_indices().next_back().map_or(0, |(i, _)| i),
                    _ => s[cut..].char_indices().nth(1).map_or(s.len(), |(i, _)| cut + i),
                };
            }
            if next(6) == 0 {
                at = 0;
            }
            let bit = bits[next(bits.len())];
            if next(4) == 0 {
                let end = (at + 1 + next(8)..).find(|&i| i >= s.len() || s.is_char_boundary(i)).unwrap().min(s.len());
                s.replace_range(at..end, "");
            } else {
                s.insert_str(at, bit);
            }
            t.reshape_line(&old, &s, Face::Mono, &mut run);
            if run.pieces.is_some() {
                check_pieces(&run, &s);
            }
            t.shape_line(&s, Face::Mono, &mut fresh);
            same_as(&run, &fresh, &s, &format!("{what}, step {step}, {bit:?} at {at}"));
        }
        same_as(&run, &whole(&mut t, &s), &s, &format!("{what}, after the edits, against whole"));
    }
}
