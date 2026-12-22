//! Text: one stack for everything on screen. `cosmic-text` shapes (harfrust), orders bidi runs
//! and picks fallback faces; swash rasterizes into one shared glyph cache; the canvas blends.
//!
//! The font database holds only the faces `kvero_platform::fonts` resolved for the UI (sans and
//! monospace), so start-up scans no font folder. A character none of the loaded faces has is
//! looked up through fontconfig the first time it is shaped, its face added, and the text
//! shaped again.
//!
//! Shaping gives a [`Run`]: positioned glyphs that own nothing borrowed, so a caller (the grid)
//! can keep runs for what it shows and only shape what scrolls into view. Runs are valid while
//! [`Text::generation`] stays the same.
//!
//! A line may also be made of spans in faces and inks of their own (a match in bold, a value's
//! size in a smaller face), shaped together as one line: see [`Span`].
//!
//! The parts: shaping and the ASCII fast path are here; `run` (a shaped line), `spans` (a line
//! in more than one face), `fallback` (faces found for missing characters), `long_line`
//! (editable lines, long ones in pieces), `kept` (interface text shaped once), `draw`
//! (rasterizing and cutting) and `wrap` (breaking a text into lines that fit).

mod draw;
mod fallback;
mod kept;
mod long_line;
mod run;
mod spans;
mod wrap;

pub use run::Run;
pub use spans::Span;
pub use wrap::wrap;

use cosmic_text::{
    Attrs, AttrsList, CacheKeyFlags, Ellipsize, Family, FontSystem, Hinting, LayoutLine, Metrics, ShapeBuffer, ShapeLine, Shaping, SwashCache, Wrap,
};
use fallback::Fallback;
use kept::Kept;
use kvero_platform::fonts::{self, FontFace, UiFonts};
use run::Glyph;

use crate::metrics;

/// Which of the UI's faces a text is set in: a family, a size and a weight, as [`FACE_TABLE`]
/// has them. The sizes follow three settings: the UI's (`Sans`, the body text), the editor's
/// (`Mono`) and the grid's (`Grid`). The others are steps of the UI's size, the type scale in
/// `metrics`: at the design's 13 px body one step down is 12, two steps 11, and the large size
/// 15 (see [`Text::set_sizes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    /// Body text: sidebar items, tabs, buttons, fields.
    Sans,
    /// The editor's monospace.
    Mono,
    /// The results grid's cells, in the sans family.
    Grid,
    /// Body text in bold: the active connection, a group's title.
    Bold,
    /// Secondary text, a step down: labels, the status bar, the result tabs, a pane's scope.
    Small,
    /// Secondary text in bold: a grid column's name, the active result tab.
    SmallBold,
    /// Two steps down: a hint, an environment chip, a quiet label beside secondary text.
    Tiny,
    /// A section header or a status block, two steps down in bold and in capitals: the text is
    /// shaped in capitals (see [`Text::shape_into`]), so callers pass it as written.
    Caps,
    /// The large size: the switcher's query.
    Large,
    /// A dialog's title: the large size in bold.
    Title,
    /// Monospace a step under the body: history SQL, an error's excerpt, a test's output.
    MonoSmall,
    /// Monospace two steps under: types, engines, counts, row numbers, keycaps, timings.
    MonoTiny,
    /// The editor's monospace in bold: the first word of a compiler-style message.
    MonoBold,
}

/// Which setting a face's size follows.
#[derive(Clone, Copy)]
enum Size {
    /// The UI's body size.
    Body,
    /// A step of the UI's size: the type scale's size for it at the body's (`metrics`).
    Step(f32),
    Editor,
    Grid,
}

/// How a face is set: in the monospace family or not, bold or not, and its size.
#[derive(Clone, Copy)]
struct FaceSpec {
    mono: bool,
    bold: bool,
    size: Size,
}

/// Every face and how it is set, in the order of [`Face`]: the one place a face is described.
const FACE_TABLE: &[(Face, FaceSpec)] = {
    use metrics::{LARGE_TEXT, SMALL_TEXT, TINY_TEXT};
    const fn spec(mono: bool, bold: bool, size: Size) -> FaceSpec {
        FaceSpec { mono, bold, size }
    }
    &[
        (Face::Sans, spec(false, false, Size::Body)),
        (Face::Mono, spec(true, false, Size::Editor)),
        (Face::Grid, spec(false, false, Size::Grid)),
        (Face::Bold, spec(false, true, Size::Body)),
        (Face::Small, spec(false, false, Size::Step(SMALL_TEXT))),
        (Face::SmallBold, spec(false, true, Size::Step(SMALL_TEXT))),
        (Face::Tiny, spec(false, false, Size::Step(TINY_TEXT))),
        (Face::Caps, spec(false, true, Size::Step(TINY_TEXT))),
        (Face::Large, spec(false, false, Size::Step(LARGE_TEXT))),
        (Face::Title, spec(false, true, Size::Step(LARGE_TEXT))),
        (Face::MonoSmall, spec(true, false, Size::Step(SMALL_TEXT))),
        (Face::MonoTiny, spec(true, false, Size::Step(TINY_TEXT))),
        (Face::MonoBold, spec(true, true, Size::Editor)),
    ]
};

/// The number of faces.
const FACES: usize = FACE_TABLE.len();
const ALL_FACES: [Face; FACES] = {
    let mut all = [Face::Sans; FACES];
    let mut i = 0;
    while i < FACES {
        all[i] = FACE_TABLE[i].0;
        i += 1;
    }
    all
};

// The table is in the order of the enum, so a face's index is its row, and it ends with the
// last face.
const _: () = {
    assert!(FACES == Face::MonoBold as usize + 1, "FACE_TABLE has every face");
    let mut i = 0;
    while i < FACES {
        assert!(FACE_TABLE[i].0 as usize == i, "FACE_TABLE is in the order of Face");
        i += 1;
    }
};

impl Face {
    fn spec(self) -> FaceSpec {
        FACE_TABLE[self as usize].1
    }

    /// Whether the face is set in the monospace family.
    pub fn is_mono(self) -> bool {
        self.spec().mono
    }

    /// Whether the face is bold.
    pub fn is_bold(self) -> bool {
        self.spec().bold
    }

    /// The face's bold sibling, at its size and in its family: itself when it is bold already
    /// or has none.
    pub fn bold(self) -> Face {
        match self {
            Face::Sans => Face::Bold,
            Face::Small => Face::SmallBold,
            Face::Large => Face::Title,
            Face::Mono => Face::MonoBold,
            f => f,
        }
    }

    /// The face's size from the UI's, the editor's and the grid's em sizes.
    fn size(self, ui: f32, editor: f32, grid: f32) -> f32 {
        match self.spec().size {
            Size::Body => ui,
            Size::Step(step) => ui * step / metrics::BODY_TEXT,
            Size::Editor => editor,
            Size::Grid => grid,
        }
    }
}

/// A face's vertical metrics at the current size, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    /// From the top of the line box to the baseline.
    pub ascent: i32,
    /// The line box: ascent plus descent, rounded up.
    pub height: i32,
}

/// Tab stops are this many spaces apart wherever a line is shaped as text to edit or read: in
/// the text field and the editor, in wrapped text and in the text view.
pub const TAB_COLS: usize = 4;

/// Shaping scratch grown past this for a long text is given back after it, so a pasted
/// megabyte does not keep tens of megabytes of buffers.
const SCRATCH_KEEP: usize = 16 * 1024;

/// The printable ASCII glyphs of a face with their advances, for the fast path that skips
/// shaping (see [`Text::shape_cell`]).
struct AsciiTable {
    glyphs: [(fontdb::ID, u16, f32); 95],
}

/// The text system: fonts, shaping, the glyph cache and drawing.
pub struct Text {
    fs: FontSystem,
    swash: SwashCache,
    /// The family name of each face in the database.
    families: [String; FACES],
    /// The em sizes of the UI, the editor and the grid, which the faces' sizes follow.
    sizes: [f32; 3],
    metrics: [LineMetrics; FACES],
    /// The em size of each face.
    px: [f32; FACES],
    fallback: Fallback,
    /// "…" in each face, shaped once per size.
    ellipsis: [Option<Run>; FACES],
    ascii: [Option<Box<AsciiTable>>; FACES],
    /// Bumped when runs shaped before become invalid (a new size).
    generation: u64,
    /// Coverage lift applied to every rasterized glyph once: thin strokes stay readable on dark
    /// backgrounds.
    gamma: [u8; 256],
    // Scratch reused between calls to shape; the line is built on first use.
    shape: Option<ShapeLine>,
    shape_buffer: ShapeBuffer,
    lines: Vec<LayoutLine>,
    /// Characters the last shaping found no face for.
    missing: Vec<char>,
    measured: Run,
    /// Scratch for one piece of a long line.
    piece: Run,
    /// Scratch for `shape_line`.
    scratch: String,
    /// Scratch for `shape_full`: the text with its paragraph separators replaced.
    safe: String,
    /// Scratch for shaping in spans: each span's entry in the run's styles.
    span_styles: Vec<u8>,
    kept: Kept,
    /// Texts shaped in full since the text system was made, for tests and measurements.
    shapes: u64,
    /// The bytes of those texts, for tests and measurements: what shaping costs grows with it.
    shaped_bytes: u64,
    /// The width cosmic-text gave the last text it shaped, before rounding: a right-to-left
    /// line is laid out from its right end, the rounded sum of its parts' (see `long_line`).
    line_w: f32,
}

impl Text {
    /// The UI fonts fontconfig names (see `kvero_platform::fonts::ui_fonts`) at `px` pixels per
    /// em. `None` when no font file could be found or read at all.
    pub fn new(px: f32) -> Option<Text> {
        Text::with_fonts(&fonts::ui_fonts(), px)
    }

    /// The faces in `fonts`, the sans one standing in for a missing monospace one and the other
    /// way round.
    pub fn with_fonts(fonts: &UiFonts, px: f32) -> Option<Text> {
        let mut db = fontdb::Database::new();
        let mut family = |face: &Option<FontFace>| -> Option<String> {
            let face = face.as_ref()?;
            let ids = db.load_font_source(fontdb::Source::File(face.path.clone()));
            let id = ids.iter().copied().find(|&id| db.face_source(id).is_some_and(|(_, i)| i == face.index)).or(ids.first().copied())?;
            Some(db.face(id)?.families.first()?.0.clone())
        };
        let sans = family(&fonts.sans);
        let mono = family(&fonts.mono);
        // The bold faces join their families: a bold text asks its family for weight 700. A
        // family without one draws its regular face instead.
        family(&fonts.sans_bold);
        family(&fonts.mono_bold);
        let (sans, mono) = match (sans, mono) {
            (Some(s), Some(m)) => (s, m),
            (Some(s), None) => (s.clone(), s),
            (None, Some(m)) => (m.clone(), m),
            (None, None) => return None,
        };
        db.set_sans_serif_family(sans.clone());
        db.set_monospace_family(mono.clone());
        let fs = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut gamma = [0u8; 256];
        for (i, g) in gamma.iter_mut().enumerate() {
            *g = ((i as f32 / 255.0).powf(0.8) * 255.0 + 0.5) as u8;
        }
        let mut t = Text {
            fs,
            swash: SwashCache::new(),
            families: ALL_FACES.map(|f| if f.is_mono() { mono.clone() } else { sans.clone() }),
            sizes: [px; 3],
            metrics: [LineMetrics::default(); FACES],
            px: [px; FACES],
            fallback: Fallback::default(),
            ellipsis: Default::default(),
            ascii: Default::default(),
            generation: 0,
            gamma,
            shape: None,
            shape_buffer: ShapeBuffer::default(),
            lines: Vec::new(),
            missing: Vec::new(),
            measured: Run::default(),
            piece: Run::default(),
            scratch: String::new(),
            safe: String::new(),
            span_styles: Vec::new(),
            kept: Kept::default(),
            shapes: 0,
            shaped_bytes: 0,
            line_w: 0.0,
        };
        t.set_px(px);
        Some(t)
    }

    /// Takes the faces in `fonts` in place of its own, at the sizes it has: runs shaped before
    /// are invalid (see [`Text::generation`]). False, with nothing changed, when no font file of
    /// `fonts` could be read.
    pub fn set_fonts(&mut self, fonts: &UiFonts) -> bool {
        let Some(mut new) = Text::with_fonts(fonts, self.sizes[0]) else { return false };
        new.set_sizes(self.sizes);
        new.generation = self.generation + 1;
        *self = new;
        true
    }

    /// The family `face` is drawn in, as its font file names it.
    pub fn family(&self, face: Face) -> &str {
        &self.families[face as usize]
    }

    /// Sets the em size of the UI, the editor and the grid alike, in physical pixels. Runs
    /// shaped before are invalid after a change (see [`Text::generation`]).
    pub fn set_px(&mut self, px: f32) {
        self.set_sizes([px; 3]);
    }

    /// Sets the em sizes of the UI's body text, the editor and the grid, in physical pixels;
    /// every other face follows the UI's ([`Face`]).
    pub fn set_sizes(&mut self, sizes: [f32; 3]) {
        if sizes == self.sizes && self.metrics[0].height > 0 {
            return;
        }
        let [ui, editor, grid] = sizes;
        self.sizes = sizes;
        self.px = ALL_FACES.map(|f| f.size(ui, editor, grid));
        self.generation += 1;
        self.ellipsis = Default::default();
        self.ascii = Default::default();
        self.swash.image_cache.clear();
        for face in ALL_FACES {
            self.metrics[face as usize] = self.face_metrics(face);
        }
    }

    /// The sans face's em size.
    pub fn px(&self) -> f32 {
        self.px[0]
    }

    /// The em size of `face`.
    pub fn px_of(&self, face: Face) -> f32 {
        self.px[face as usize]
    }

    /// Changes whenever runs shaped earlier must be shaped again.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn metrics(&self, face: Face) -> LineMetrics {
        self.metrics[face as usize]
    }

    /// How many font faces are loaded, fallbacks included.
    pub fn faces_loaded(&self) -> usize {
        self.fs.db().len()
    }

    /// Rasterized glyphs held.
    pub fn glyphs_cached(&self) -> usize {
        self.swash.image_cache.len()
    }

    /// Texts shaped in full (not on the fast path, not kept) since the text system was made,
    /// for tests and measurements.
    pub fn shapes(&self) -> u64 {
        self.shapes
    }

    /// How many bytes of text those shapes held, for tests and measurements.
    pub fn shaped_bytes(&self) -> u64 {
        self.shaped_bytes
    }

    /// The face's ascent and height from its own metrics: rows keep one height whatever
    /// fallback faces a value needs.
    fn face_metrics(&mut self, face: Face) -> LineMetrics {
        let families = [Family::Name(&self.families[face as usize])];
        let weight = Text::weight(face);
        let query = fontdb::Query { families: &families, weight, ..Default::default() };
        let id = self.fs.db().query(&query);
        let Some(font) = id.and_then(|id| self.fs.get_font(id, weight)) else {
            let px = self.px[face as usize];
            return LineMetrics { ascent: px.round() as i32, height: (px * 1.25).ceil() as i32 };
        };
        let px = self.px[face as usize];
        let m = font.metrics();
        let upem = f32::from(m.units_per_em.max(1));
        let ascent = m.ascent / upem * px;
        let descent = -m.descent / upem * px;
        LineMetrics { ascent: ascent.round() as i32, height: (ascent.round() + descent).ceil() as i32 }
    }

    /// The weight `face` asks its family for.
    fn weight(face: Face) -> fontdb::Weight {
        if face.is_bold() { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL }
    }

    /// Shapes `s` (one line: line breaks must be gone, see
    /// [`one_line`](crate::widgets::grid::one_line)) into a new run.
    pub fn shape(&mut self, s: &str, face: Face) -> Run {
        let mut run = Run::default();
        self.shape_into(s, face, &mut run);
        run
    }

    /// Shapes `s` for a grid cell into `run`: plain printable ASCII takes glyphs and advances
    /// from a table, skipping harfrust (no kerning or ligatures, which data does not miss);
    /// anything else is shaped in full, as is [`Face::Caps`] text, which is shaped in capitals.
    /// Spike A found shaping every cell too slow for a page step at 1440p (see
    /// `docs/dev/measurements.md`).
    pub fn shape_cell(&mut self, s: &str, face: Face, run: &mut Run) {
        if face != Face::Caps && !s.is_empty() && s.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            Text::reset(run, self.px[face as usize]);
            self.shape_ascii(s, face, run);
        } else {
            self.shape_into(s, face, run);
        }
    }

    fn reset(run: &mut Run, px: f32) {
        run.glyphs.clear();
        run.width = 0.0;
        run.rtl = false;
        run.px = px;
        run.pieces = None;
        run.styles.clear();
    }

    /// Shapes `s` into `run`, reusing its allocation. Labels are drawn and measured through
    /// here ([`Text::draw`], [`Text::measure`] and the cuts), so this is where [`Face::Caps`]
    /// text is put in capitals; the byte offsets of its run are those of the capitals, which
    /// nobody edits.
    pub fn shape_into(&mut self, s: &str, face: Face, run: &mut Run) {
        Text::reset(run, self.px[face as usize]);
        if s.is_empty() {
            return;
        }
        let caps;
        let s = if face == Face::Caps {
            caps = s.to_uppercase();
            caps.as_str()
        } else {
            s
        };
        self.shape_falling_back(s, face, &[], run);
    }

    /// Shapes `s` with `spans` (each with its entry in `span_styles`) into `run`, whose styles
    /// are set. Characters no loaded face has: fontconfig is asked for each once, and when that
    /// brought a new face the text is shaped again.
    fn shape_falling_back(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        self.shape_full(s, face, spans, run);
        let mut added = false;
        let missing = std::mem::take(&mut self.missing);
        for &ch in &missing {
            added |= self.find_fallback(ch);
        }
        self.missing = missing;
        if added {
            self.shape_full(s, face, spans, run);
        }
    }

    /// Shapes with cosmic-text: harfrust, bidi and fallback across the loaded faces.
    fn shape_full(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        // A paragraph separator starts a new bidi paragraph, and cosmic-text panics on a line
        // whose paragraphs differ in direction ("x\u{2029}مرحبا"). Each is shaped as a
        // character of the same length that is not one, so byte offsets, and with them carets,
        // stay those of `s`.
        let mut safe = std::mem::take(&mut self.safe);
        let s = if s.chars().any(separates_paragraphs) {
            safe.clear();
            safe.extend(s.chars().map(|c| match c {
                '\u{85}' => '\u{a0}',
                '\u{2029}' => '\u{2028}',
                c if separates_paragraphs(c) => ' ',
                c => c,
            }));
            safe.as_str()
        } else {
            s
        };
        self.shape_safe(s, face, spans, run);
        if s.len() > SCRATCH_KEEP {
            // The buffers a long text grew: given back rather than kept for short ones.
            self.shape = None;
            self.lines = Vec::new();
            self.shape_buffer = ShapeBuffer::default();
            safe = String::new();
        }
        self.safe = safe;
    }

    /// Shapes `s`, which holds no paragraph separator, with cosmic-text. Each of `spans` is
    /// set in its face, at its size, and its glyphs carry its entry in `span_styles` (as the
    /// attributes' metadata, which every glyph cosmic-text makes, a fallback's too, takes from
    /// the byte it starts at); the rest of the line is the run's first style.
    fn shape_safe(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        self.shapes += 1;
        self.shaped_bytes += s.len() as u64;
        let attrs = Attrs::new().family(Family::Name(&self.families[face as usize])).weight(Text::weight(face));
        let mut list = AttrsList::new(&attrs);
        for (sp, &style) in spans.iter().zip(&self.span_styles) {
            let px = self.px[sp.face as usize];
            let mut attrs = Attrs::new().family(Family::Name(&self.families[sp.face as usize])).weight(Text::weight(sp.face)).metadata(style as usize);
            // Only a size of its own is given: the rest of the line is laid out at the face's.
            if px != self.px[face as usize] {
                attrs = attrs.metrics(Metrics::new(px, px));
            }
            list.add_span(sp.range.clone(), &attrs);
        }
        let shape = match &mut self.shape {
            Some(line) => {
                line.build(&mut self.fs, s, &list, Shaping::Advanced, 4);
                line
            }
            None => self.shape.insert(ShapeLine::new(&mut self.fs, s, &list, Shaping::Advanced, 4)),
        };
        self.lines.clear();
        shape.layout_to_buffer(
            &mut self.shape_buffer,
            self.px[face as usize],
            None,
            Wrap::None,
            Ellipsize::None,
            None,
            &mut self.lines,
            None,
            Hinting::Enabled,
        );
        run.glyphs.clear();
        run.rtl = shape.rtl;
        self.missing.clear();
        self.line_w = 0.0;
        let Some(line) = self.lines.first() else { return };
        self.line_w = line.w;
        // With hinting the advances are whole pixels but the line's width is their unrounded
        // sum: the glyphs say where the run really ends.
        run.width = line.glyphs.iter().map(|g| g.x + g.w).fold(0.0, f32::max);
        let missing = line.glyphs.iter().filter(|g| g.glyph_id == 0).filter_map(|g| s.get(g.start..g.end)?.chars().next());
        self.missing.extend(missing);
        run.glyphs.extend(line.glyphs.iter().map(|g| Glyph {
            font: g.font_id,
            id: g.glyph_id,
            x: g.x + g.font_size * g.x_offset,
            y: g.y - g.font_size * g.y_offset,
            w: g.w,
            weight: g.font_weight.0,
            flags: g.cache_key_flags,
            start: g.start as u32,
            end: g.end as u32,
            rtl: g.level.is_rtl(),
            style: g.metadata as u8,
        }));
    }

    /// The fast path: glyphs and advances from the face's table, no shaping. `s` is ASCII;
    /// control characters show as a space.
    fn shape_ascii(&mut self, s: &str, face: Face, run: &mut Run) {
        if self.ascii[face as usize].is_none() {
            let table = self.ascii_table(face);
            self.ascii[face as usize] = Some(Box::new(table));
        }
        let table = self.ascii[face as usize].as_deref().expect("built above");
        let mut x = 0.0;
        // Exactly: a run kept from an earlier text may be a little short, and would double.
        run.glyphs.reserve_exact(s.len());
        for (i, b) in s.bytes().enumerate() {
            let shown = if (0x20..0x7f).contains(&b) { b } else { b' ' };
            let (font, id, adv) = table.glyphs[(shown - 0x20) as usize];
            let (start, end) = (i as u32, i as u32 + 1);
            run.glyphs.push(Glyph {
                font,
                id,
                x,
                y: 0.0,
                w: adv,
                weight: Text::weight(face).0,
                flags: CacheKeyFlags::empty(),
                start,
                end,
                rtl: false,
                style: 0,
            });
            x += adv;
        }
        run.width = x;
    }

    /// The table of `face` for the fast path, built the first time.
    fn ascii_of(&mut self, face: Face) -> &AsciiTable {
        if self.ascii[face as usize].is_none() {
            let table = self.ascii_table(face);
            self.ascii[face as usize] = Some(Box::new(table));
        }
        self.ascii[face as usize].as_deref().expect("built above")
    }

    fn ascii_table(&mut self, face: Face) -> AsciiTable {
        let mut glyphs = [(fontdb::ID::dummy(), 0u16, 0.0f32); 95];
        let mut one = Run::default();
        let mut buf = [0u8; 1];
        for (i, slot) in glyphs.iter_mut().enumerate() {
            buf[0] = 0x20 + i as u8;
            self.shape_full(std::str::from_utf8(&buf).unwrap_or(" "), face, &[], &mut one);
            if let Some(g) = one.glyphs.first() {
                *slot = (g.font, g.id, one.width);
            }
        }
        AsciiTable { glyphs }
    }

    /// The advance of a space in `face`.
    pub fn space_width(&mut self, face: Face) -> f32 {
        if self.ascii[face as usize].is_none() {
            let table = self.ascii_table(face);
            self.ascii[face as usize] = Some(Box::new(table));
        }
        self.ascii[face as usize].as_ref().map_or(self.px[face as usize] / 3.0, |t| t.glyphs[0].2)
    }

    /// Drops every rasterized glyph and gives their memory back, for a window left idle.
    pub fn clear_glyphs(&mut self) {
        self.swash.image_cache = Default::default();
    }

    /// Gives back what is built again when needed: the rasterized glyphs, the kept runs and the
    /// shaping scratch. For a window left idle (see `window::App::release_memory`).
    pub fn release_memory(&mut self) {
        self.clear_glyphs();
        self.kept = Kept::default();
        self.shape = None;
        self.shape_buffer = ShapeBuffer::default();
        self.lines = Vec::new();
        self.missing = Vec::new();
        self.measured = Run::default();
        self.piece = Run::default();
        self.scratch = String::new();
        self.safe = String::new();
        self.span_styles = Vec::new();
    }
}

/// The characters of bidi class B (paragraph separator): each ends a bidi paragraph.
fn separates_paragraphs(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2029}')
}

#[cfg(any(test, feature = "testing"))]
impl Text {
    /// The UI fonts installed here at `px` pixels per em, for the tests that measure or draw
    /// text, here and in the crates above (their `testing` dev-dependency). The tests bring no
    /// fonts of their own: on a machine without any this is `None`, with a note, and the test
    /// skips (`let Some(text) = Text::for_test(14.0) else { return };`).
    pub fn for_test(px: f32) -> Option<Text> {
        let t = Text::new(px);
        if t.is_none() {
            eprintln!("skipped: no sans or monospace font is installed");
        }
        t
    }
}

#[cfg(test)]
mod tests;
