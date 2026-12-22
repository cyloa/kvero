//! Colours. Reads `~/.config/kvero/colors.toml`, falling back to the active Omarchy theme
//! (`~/.local/state/omarchy/current/theme/colors.toml`, before Omarchy 4
//! `~/.config/omarchy/current/theme/colors.toml`), falling back to built-in defaults (Omarchy's
//! Catppuccin). Which files exist and when they change is
//! `kvero_platform::themewatch`.
//!
//! A theme gives only its inputs: the background, the foreground, the accent and six terminal
//! colours. Every colour the UI draws with is a token made from them by a rule (the design's
//! colour spec), so any Omarchy theme comes out with the same structure: surfaces a few
//! percent apart, text that keeps a contrast target on every surface it sits on, and status and
//! environment colours that read in both light and dark themes.
//!
//! The rules use four helpers. [`lerp`] mixes two colours per channel. [`ensure`] pushes a
//! colour towards white (dark themes) or black (light themes) until it reads on the surfaces
//! given. [`fade`] takes the foreground as far towards the background as a contrast target
//! allows. [`on`] picks the text colour for a filled shape.

/// A colour drawn on a coloured fill (an environment's block, the accent button): which one
/// to use for the fill, for its text, a quiet tint of it and text in it on a plain surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnvColors {
    /// The environment's own colour: the tab's top line, the rail, the sidebar dot, a solid
    /// block.
    pub env: u32,
    /// Text on a solid block of `env`.
    pub on: u32,
    /// A quiet block: the chrome tinted towards `env` (a chip, a quiet status block).
    pub tint: u32,
    /// `env` as text that reads on the surfaces and on `tint`.
    pub text: u32,
    /// The top line of an inactive tab: half way from the chrome to `env`.
    pub inactive: u32,
}

impl EnvColors {
    /// A solid block of the environment's colour, with its text.
    pub fn solid(&self) -> Swatch {
        Swatch { fill: self.env, fg: self.on }
    }

    /// The quiet tint, with the environment's colour as its text.
    pub fn tinted(&self) -> Swatch {
        Swatch { fill: self.tint, fg: self.text }
    }
}

/// A fill and the colour of what is drawn on it: a chip, a status block, the strip over a
/// safety question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swatch {
    pub fill: u32,
    pub fg: u32,
}

/// A layer of a floating panel's shadow: the panel grown by `grow` and moved down by `down`
/// logical pixels, in black at `alpha` (of 255).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shadow {
    pub grow: u8,
    pub down: u8,
    pub alpha: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    // The inputs, as the theme file gives them.
    pub bg: u32,
    pub fg: u32,
    pub accent: u32,
    pub red: u32,
    pub green: u32,
    pub yellow: u32,
    pub blue: u32,
    pub magenta: u32,
    pub cyan: u32,
    /// Whether the background is light (its luminance is 0.18 or more): the one flag that picks
    /// a rule's light or dark percentages.
    pub light: bool,

    // Surfaces.
    /// The sidebar, the tab bar and the status bar.
    pub chrome: u32,
    /// The grid's header, the row-number column, the result strip, the bands over the results.
    pub alt: u32,
    /// Every other grid row: zebra stripes do the job of horizontal lines.
    pub zebra: u32,
    /// The editor's current line.
    pub curline: u32,
    /// A row or tab under the pointer.
    pub hover: u32,
    /// What floats: the switcher, menus, completion and dialogs.
    pub raised: u32,
    /// Inputs, selects, secondary buttons and keycaps.
    pub field: u32,
    /// Black at this alpha (of 255) behind a modal dialog, and only there.
    pub scrim_alpha: u32,
    /// The background at this alpha (of 255) over a result that is kept on screen while the
    /// next run has none yet: 55% of the background, so the old result shows at 45% and reads
    /// as out of date.
    pub stale_alpha: u32,

    // Lines.
    /// Between panes, under the tab bar, the rules inside an overlay.
    pub line: u32,
    /// An overlay's border, a field's border, the grid header's bottom, the row-number edge.
    pub line_strong: u32,
    /// Between grid columns.
    pub grid_line: u32,
    /// A scrollbar's thumb, and the thumb under the pointer or dragged.
    pub scroll: u32,
    pub scroll_hover: u32,

    // Text.
    /// Labels, the connection in a tab, status text, punctuation: at least 5.5:1 on every
    /// surface.
    pub fg_muted: u32,
    /// Types, counts, line numbers, NULL, hints, comments: at least 4.5:1 on every surface.
    pub fg_faint: u32,

    // Accent and selection.
    /// The accent as text (the letters a fuzzy match found): 4.5:1 on the surfaces and on `sel`.
    pub accent_text: u32,
    /// Text on the accent (the primary button).
    pub on_accent: u32,
    /// The selection in the pane with the keyboard.
    pub sel: u32,
    /// The selection in the other panes, and the active connection's row: neutral, never the
    /// accent.
    pub sel_blur: u32,
    /// The focused grid cell's fill, under a one-pixel accent ring.
    pub cell_focus: u32,

    // Status.
    /// Error text, a failed state's dot, the gutter bar and the squiggle.
    pub error: u32,
    /// Text and marks on an `error` fill (the × in the error icon).
    pub on_error: u32,
    /// The background of the editor line with the error.
    pub error_line: u32,
    /// The inline diagnostic chip and the error count badge.
    pub error_chip: u32,
    /// A failed test's box in the connection form, and its border.
    pub error_box: u32,
    pub error_border: u32,
    /// Paused or waiting (a dot in the status bar).
    pub warn: u32,
    /// Success (a dot).
    pub ok: u32,
    /// Binary values in the grid.
    pub binary: u32,

    // Syntax: each reads at 4.5:1 on the editor, its current line and the error line.
    pub kw: u32,
    pub string: u32,
    pub num: u32,
    /// Functions, operators and variables.
    pub func: u32,
    pub punct: u32,
    pub comment: u32,

    /// A floating panel's shadow, back to front: three layers of black, each smaller and
    /// darker than the one behind it.
    pub shadow: [Shadow; 3],

    // Environments: prod is red, staging yellow, dev green, Local cyan.
    pub prod: EnvColors,
    pub staging: EnvColors,
    pub dev: EnvColors,
    pub local: EnvColors,

    /// A chart's series colours, in the order series take them (see [`series_palette`]).
    pub series: [u32; SERIES_COLORS],

    /// The fills a row or a cell is lit with (`sel`, `sel_blur`, `hover`, `cell_focus`) and the
    /// text colours on each, worked out once: [`Theme::ink`] gives them.
    lit: [(u32, Ink); 4],
}

/// How many colours a chart's series take before they start over: as many as a chart draws
/// at once (see `widgets::chart`).
pub const SERIES_COLORS: usize = 20;

/// A colour in Oklab: lightness, then the green–red and blue–yellow axes. Hues and lightness
/// are even there, so colours spaced by hue at one lightness look equally light and apart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oklab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

/// `c` in Oklab.
pub fn oklab(c: u32) -> Oklab {
    let lin = |v: u32| {
        let v = v as f64 / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin((c >> 16) & 0xff), lin((c >> 8) & 0xff), lin(c & 0xff));
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    Oklab {
        l: 0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        a: 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        b: 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    }
}

/// The sRGB colour of `c`, if it is one: None outside what a screen shows.
pub fn from_oklab(c: Oklab) -> Option<u32> {
    let l = (c.l + 0.396_337_777_4 * c.a + 0.215_803_757_3 * c.b).powi(3);
    let m = (c.l - 0.105_561_345_8 * c.a - 0.063_854_172_8 * c.b).powi(3);
    let s = (c.l - 0.089_484_177_5 * c.a - 1.291_485_548 * c.b).powi(3);
    let rgb = [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s,
    ];
    let mut out = 0;
    for v in rgb {
        if !(-1e-4..=1.0 + 1e-4).contains(&v) {
            return None;
        }
        let v = v.clamp(0.0, 1.0);
        let e = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        out = out << 8 | (e * 255.0).round() as u32;
    }
    Some(out)
}

/// The least contrast a series colour keeps with the background: WCAG's for graphics, so a
/// line two pixels wide reads.
pub const SERIES_CONTRAST: f64 = 3.0;

/// A chart's series colours on `bg`, spread from `accent`. The first ten take the ten hues 36°
/// apart from the accent's, each series 108° (three of those steps) round from the one before:
/// successive series are far apart in hue, and the first three, which most charts have, a third
/// of the circle from each other (blue, red and yellow-green from a blue accent) rather than
/// three neighbours on it. Every other one is lighter and darker, so neighbours (which touch in
/// a stack and cross in a line chart) differ in lightness too, and so do any two hues 36° apart.
/// Measured in Oklab ×100 on Mocha, Latte, Tokyo Night, white and grey, from accents all round
/// the circle: neighbours and the first three stay at least 21 apart, and at least 4 under
/// simulated protanopia and deuteranopia. Taking the hues in turn, 36° apart, keeps neighbours
/// 10 apart for those who tell red from green badly, but the first three under 3 and only 15
/// for everyone else. The lightness is set for the background (light on a dark theme, dark on
/// a light one), the chroma as high as the screen shows up to 0.15. The second ten sit between
/// the first ten's hues, light and dark the other way round. On a dark theme the darker slots
/// whose hue is between orange and yellow are lifted ([`amber_lift`]), which would otherwise
/// read as brown and olive. A colour that does not reach [`SERIES_CONTRAST`] on the background
/// is taken further from it until it does.
pub fn series_palette(bg: u32, accent: u32, light: bool) -> [u32; SERIES_COLORS] {
    let a = oklab(accent);
    // A grey accent has no hue of its own: blue then.
    let start = if a.a.hypot(a.b) < 0.02 { 250.0 } else { a.b.atan2(a.a).to_degrees() };
    let (lighter, darker) = if light { (0.64, 0.48) } else { (0.69, 0.54) };
    let away = if light { -0.01 } else { 0.01 };
    std::array::from_fn(|i| {
        let (ring, slot) = (i / 10, i % 10);
        let degrees = start + 108.0 * slot as f64 + ring as f64 * 18.0;
        let hue = degrees.to_radians();
        let mut l = match ((slot + ring) % 2 == 0, light) {
            (true, _) => lighter,
            (false, true) => darker,
            (false, false) => darker + amber_lift(degrees),
        };
        let mut best = None;
        for _ in 0..40 {
            // The most chroma up to 0.15 the screen shows at this hue and lightness.
            let color = (0..=30).rev().find_map(|k| from_oklab(Oklab { l, a: 0.005 * k as f64 * hue.cos(), b: 0.005 * k as f64 * hue.sin() }));
            if let Some(c) = color {
                best = Some(c);
                if contrast(c, bg) >= SERIES_CONTRAST {
                    break;
                }
            }
            l = (l + away).clamp(0.0, 1.0);
        }
        best.unwrap_or(if light { BLACK } else { WHITE })
    })
}

/// How much lighter a darker series colour of Oklab hue `degrees` is taken on a dark theme: at
/// most 0.10 at about 78°, between amber and yellow, falling to nothing at 40° (orange) and 115°
/// (yellow-green). At the darker lightness those hues are brown and olive; lifted, they read as
/// amber and gold. The rise is gentle so that the colours beside a lifted one keep their
/// distance, measured in Oklab ×100 on Mocha, Tokyo Night and grey from accents all round the
/// circle: at least 20, and at least 11 under simulated protanopia and deuteranopia, where the
/// same lift over the whole range would bring an amber within 7 of the green beside it.
fn amber_lift(degrees: f64) -> f64 {
    const FROM: f64 = 40.0;
    const TO: f64 = 115.0;
    let h = degrees.rem_euclid(360.0);
    if h <= FROM || h >= TO { 0.0 } else { 0.10 * (std::f64::consts::PI * (h - FROM) / (TO - FROM)).sin() }
}

struct Base {
    bg: u32,
    fg: u32,
    accent: u32,
    red: u32,
    green: u32,
    cyan: u32,
    yellow: u32,
    blue: u32,
    magenta: u32,
}

/// Reads a `colors.toml`'s colours over `base`: the terminal palette by name, as Omarchy 4
/// writes it (`red`, `green`, …), or by number (`color1`–`color6`), as earlier ones did. What it
/// could not use of the file, by line: a colour that is none, and a line that is no entry. The
/// names Kvero has no use for are not told, since a terminal's palette has many of them.
fn parse(src: &str, base: &mut Base) -> Vec<String> {
    let mut problems = Vec::new();
    for (n, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', '[']) {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            problems.push(format!("line {}: not a color's name and its value", n + 1));
            continue;
        };
        let key = key.trim();
        let slot = match key {
            "background" => &mut base.bg,
            "foreground" => &mut base.fg,
            "accent" => &mut base.accent,
            "color1" | "red" => &mut base.red,
            "color2" | "green" => &mut base.green,
            "color3" | "yellow" => &mut base.yellow,
            "color4" | "blue" => &mut base.blue,
            "color5" | "magenta" => &mut base.magenta,
            "color6" | "cyan" => &mut base.cyan,
            _ => continue,
        };
        match rgb(val) {
            Some(c) => *slot = c,
            None => problems.push(format!("line {}, \"{key}\": must be a color as \"#89b4fa\"", n + 1)),
        }
    }
    problems
}

/// The colour a line's value writes, `#rrggbb` in quotes, with or without a comment after it.
fn rgb(val: &str) -> Option<u32> {
    let val = val.trim();
    let quoted = val.strip_prefix(['"', '\'']).and_then(|v| v.split_once(['"', '\''])).map(|(v, rest)| (v, rest.trim_start()));
    let hex = match quoted {
        Some((v, rest)) if rest.is_empty() || rest.starts_with('#') => v,
        Some(_) => return None,
        None => val,
    };
    let hex = hex.trim_start_matches('#');
    let digits = hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    digits.then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

/// A theme as read from the colours files, and what was wrong in Kvero's own.
pub struct Loaded {
    pub theme: Theme,
    /// Why Kvero's own file cannot be read, when there is one that cannot.
    pub unreadable: Option<String>,
    /// What could not be used of Kvero's own file, each by its line.
    pub problems: Vec<String>,
}

const WHITE: u32 = 0xffffff;
const BLACK: u32 = 0x000000;

/// `a` mixed `t` of the way to `b`: per channel `a + (b - a) * t` in sRGB, rounded half to even.
/// No gamma: three integer lerps, so the rules give the same colours wherever they run.
pub fn lerp(a: u32, b: u32, t: f64) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xff) as f64, ((b >> shift) & 0xff) as f64);
        ((x + (y - x) * t).round_ties_even().clamp(0.0, 255.0) as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// How far the selection is taken from the background towards the accent.
fn sel_share(light: bool) -> f64 {
    if light { 0.18 } else { 0.28 }
}

/// The relative luminance of a colour as WCAG defines it, for contrast ratios.
pub fn luminance(c: u32) -> f64 {
    let lin = |v: u32| {
        let v = v as f64 / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin((c >> 16) & 0xff) + 0.7152 * lin((c >> 8) & 0xff) + 0.0722 * lin(c & 0xff)
}

/// The WCAG contrast ratio of two colours, from 1 (the same) to 21 (black on white).
pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Whether `c` has `ratio` contrast on every one of `on`.
fn reads(c: u32, on: &[u32], ratio: f64) -> bool {
    on.iter().all(|&s| contrast(c, s) >= ratio)
}

/// `c` mixed towards `to` in steps of 2% until it has `ratio` contrast on every one of `on`;
/// `to` itself when no step gets there.
fn push(c: u32, to: u32, on: &[u32], ratio: f64) -> u32 {
    (0..=50).map(|i| lerp(c, to, i as f64 / 50.0)).find(|&x| reads(x, on, ratio)).unwrap_or(to)
}

/// `c` made readable on `on` at `ratio`: mixed towards white on a dark theme and black on a
/// light one, as little as it takes.
fn ensure(c: u32, light: bool, on: &[u32], ratio: f64) -> u32 {
    push(c, if light { BLACK } else { WHITE }, on, ratio)
}

/// `fg` taken as far towards `bg` as `t_max` (in steps of 1%) while it keeps `ratio` contrast
/// on every one of `on`: the quietest shade of the text that still reads.
fn fade(fg: u32, bg: u32, t_max: f64, on: &[u32], ratio: f64) -> u32 {
    let steps = (t_max * 100.0).round() as i32;
    (0..=steps).rev().map(|i| lerp(fg, bg, i as f64 / 100.0)).find(|&x| reads(x, on, ratio)).unwrap_or(fg)
}

/// The text colour for a fill of `c`: the background or the foreground, whichever stands out
/// more; when even that is under 4.5:1, it is taken towards white or black (whichever stands
/// out more from `c`) until it reads.
fn on(c: u32, bg: u32, fg: u32) -> u32 {
    let best = if contrast(bg, c) >= contrast(fg, c) { bg } else { fg };
    if contrast(best, c) >= 4.5 {
        return best;
    }
    let to = if contrast(WHITE, c) >= contrast(BLACK, c) { WHITE } else { BLACK };
    push(best, to, &[c], 4.5)
}

/// The text colours of one row of a list, loudest first. The panes' own are picked for the
/// surfaces, and are too faint on a row lit by the selection, which is nearer to the text: a lit
/// row takes its own ([`Theme::ink`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ink {
    /// The row's name.
    pub fg: u32,
    /// What stands beside it: at least 5:1, between the name and what is faint, or as `fg` where
    /// that reads no better.
    pub muted: u32,
    /// A type, a key, a note: at least 4.5:1, as those below.
    pub faint: u32,
    pub error: u32,
    pub warn: u32,
    /// The letters a search found.
    pub accent: u32,
    /// Binary values in the grid.
    pub binary: u32,
}

impl Ink {
    /// `rest`, the colours beside the row, each as little changed as it takes to read on `fill`:
    /// the quieter ones towards the text, so they stay shades of it.
    fn on(fill: u32, rest: Ink) -> Ink {
        // One of the two always has 4.5:1, whatever the fill is.
        let away = if contrast(WHITE, fill) >= contrast(BLACK, fill) { WHITE } else { BLACK };
        let fg = push(rest.fg, away, &[fill], 4.5);
        Ink {
            fg,
            muted: push(rest.muted, fg, &[fill], 5.0),
            faint: push(rest.faint, fg, &[fill], 4.5),
            error: push(rest.error, away, &[fill], 4.5),
            warn: push(rest.warn, away, &[fill], 4.5),
            accent: push(rest.accent, away, &[fill], 4.5),
            binary: push(rest.binary, away, &[fill], 4.5),
        }
    }
}

impl Default for Theme {
    /// The built-in dark theme.
    fn default() -> Theme {
        Theme::of("")
    }
}

impl Theme {
    /// The colours of the frame the system draws around the window: the title bar as the tab bar
    /// under it (the chrome), so the two read as one surface, its text in the foreground, and the
    /// border as the lines between panes.
    pub fn window_frame(&self) -> crate::window::Frame {
        crate::window::Frame { title_bar: self.chrome, title: self.fg, border: self.line, light: self.light }
    }

    /// The theme of the first colours file there is (see `kvero_platform::themewatch`).
    pub fn load() -> Theme {
        Theme::from_files(&kvero_platform::themewatch::theme_files()).theme
    }

    /// The theme of the first of `files` that can be read, the built-in one without any. The
    /// first is Kvero's own, which the user writes: what is wrong in it is told. The others are
    /// the system's.
    pub fn from_files(files: &[std::path::PathBuf]) -> Loaded {
        let mut unreadable = None;
        for (i, p) in files.iter().enumerate() {
            match std::fs::read_to_string(p) {
                Ok(src) => {
                    let (theme, problems) = Theme::read(&src);
                    return Loaded { theme, unreadable, problems: if i == 0 { problems } else { Vec::new() } };
                }
                Err(e) if i == 0 && e.kind() != std::io::ErrorKind::NotFound => unreadable = Some(e.to_string()),
                Err(_) => {}
            }
        }
        Loaded { theme: Theme::of(""), unreadable, problems: Vec::new() }
    }

    /// The theme a `colors.toml` holding `src` gives: what it leaves out is the built-in one's.
    pub fn of(src: &str) -> Theme {
        Theme::read(src).0
    }

    /// [`Theme::of`], and what could not be used of `src`.
    fn read(src: &str) -> (Theme, Vec<String>) {
        // Omarchy's Catppuccin (Mocha).
        let mut base = Base {
            bg: 0x1e1e2e,
            fg: 0xcdd6f4,
            accent: 0x89b4fa,
            red: 0xf38ba8,
            green: 0xa6e3a1,
            cyan: 0x94e2d5,
            yellow: 0xf9e2af,
            blue: 0x89b4fa,
            magenta: 0xf5c2e7,
        };
        let problems = parse(src, &mut base);
        (Theme::from_inputs(base), problems)
    }

    /// A filled button under the pointer: its fill lifted 12% towards white on a dark theme and
    /// towards black on a light one.
    pub fn hover_of(&self, fill: u32) -> u32 {
        lerp(fill, if self.light { BLACK } else { WHITE }, 0.12)
    }

    /// A small button set into a row (the sidebar's) under the pointer: the row's `surface`
    /// taken 12% towards the text.
    pub fn lift_on(&self, surface: u32) -> u32 {
        lerp(surface, self.fg, 0.12)
    }

    /// The text colours of a row on `under`, the fill it is lit with; those of the panes for a
    /// row that is not lit.
    pub fn ink(&self, under: Option<u32>) -> Ink {
        let rest =
            Ink { fg: self.fg, muted: self.fg_muted, faint: self.fg_faint, error: self.error, warn: self.warn, accent: self.accent_text, binary: self.binary };
        match under {
            None => rest,
            Some(fill) => self.lit.iter().find(|(f, _)| *f == fill).map_or_else(|| Ink::on(fill, rest), |(_, ink)| *ink),
        }
    }

    /// The selection on `surface`: the accent mixed into it as far as `sel` is into the
    /// background, so on the background it is `sel`.
    pub fn sel_on(&self, surface: u32) -> u32 {
        lerp(surface, self.accent, sel_share(self.light))
    }

    /// The chrome tinted with the accent: the strip over an MCP tab's editor.
    pub fn accent_tint(&self) -> u32 {
        lerp(self.chrome, self.accent, 0.12)
    }

    fn from_inputs(base: Base) -> Theme {
        let Base { bg, fg, accent, red, green, cyan, yellow, blue, magenta } = base;
        let light = luminance(bg) >= 0.18;
        let dl = |dark: f64, light_t: f64| if light { light_t } else { dark };

        // Surfaces.
        let chrome = lerp(bg, BLACK, dl(0.20, 0.035));
        let alt = lerp(bg, fg, 0.04);
        let zebra = lerp(bg, fg, 0.02);
        let curline = lerp(bg, fg, 0.035);
        let hover = lerp(bg, fg, 0.06);
        let raised = if light { lerp(bg, WHITE, 0.75) } else { lerp(bg, fg, 0.06) };
        let field = if light { bg } else { lerp(bg, BLACK, 0.15) };
        let surfaces = [bg, chrome, alt, raised];

        // Text.
        let fg_muted = fade(fg, bg, 0.30, &surfaces, 5.5);
        let fg_faint = fade(fg, bg, 0.45, &surfaces, 4.5);

        // Accent and selection.
        let sel = lerp(bg, accent, sel_share(light));
        let accent_text = ensure(accent, light, &[bg, chrome, alt, raised, sel], 4.5);
        let on_accent = on(accent, bg, fg);
        let cell_focus = lerp(bg, accent, dl(0.16, 0.10));

        // Status. Error text also marks the line number on the error's own line.
        let error_line = lerp(bg, red, 0.09);
        let error = ensure(red, light, &[bg, chrome, alt, raised, error_line], 4.5);

        // Syntax, on the editor's three backgrounds.
        let code = [bg, curline, error_line];
        let env = |c: u32| {
            let tint = lerp(chrome, c, 0.20);
            EnvColors { env: c, on: on(c, bg, fg), tint, text: ensure(c, light, &[bg, chrome, alt, raised, tint], 4.5), inactive: lerp(chrome, c, 0.5) }
        };
        let sel_blur = lerp(bg, fg, 0.10);
        let warn = ensure(yellow, light, &surfaces, 4.5);
        let binary = ensure(magenta, light, &[bg, zebra, cell_focus], 4.5);
        let rest = Ink { fg, muted: fg_muted, faint: fg_faint, error, warn, accent: accent_text, binary };
        Theme {
            lit: [sel, sel_blur, hover, cell_focus].map(|fill| (fill, Ink::on(fill, rest))),
            bg,
            fg,
            accent,
            red,
            green,
            yellow,
            blue,
            magenta,
            cyan,
            light,
            chrome,
            alt,
            zebra,
            curline,
            hover,
            raised,
            field,
            scrim_alpha: if light { 46 } else { 115 },
            stale_alpha: 140,
            line: lerp(bg, fg, 0.10),
            line_strong: lerp(bg, fg, 0.20),
            grid_line: lerp(bg, fg, 0.07),
            scroll: lerp(bg, fg, 0.25),
            scroll_hover: lerp(bg, fg, 0.40),
            fg_muted,
            fg_faint,
            accent_text,
            on_accent,
            sel,
            sel_blur,
            cell_focus,
            error,
            on_error: on(error, bg, fg),
            error_line,
            error_chip: lerp(bg, red, 0.16),
            error_box: lerp(raised, red, 0.10),
            error_border: lerp(raised, red, 0.35),
            warn,
            ok: ensure(green, light, &surfaces, 4.5),
            binary,
            kw: ensure(blue, light, &code, 4.5),
            string: ensure(green, light, &code, 4.5),
            num: ensure(yellow, light, &code, 4.5),
            func: ensure(cyan, light, &code, 4.5),
            punct: fg_muted,
            comment: fg_faint,
            shadow: {
                let [back, middle, front] = if light { [10, 15, 26] } else { [26, 41, 77] };
                [Shadow { grow: 12, down: 10, alpha: back }, Shadow { grow: 4, down: 4, alpha: middle }, Shadow { grow: 1, down: 1, alpha: front }]
            },
            prod: env(red),
            staging: env(yellow),
            dev: env(green),
            local: env(cyan),
            series: series_palette(bg, accent, light),
        }
    }
}

/// Omarchy 4's `colors.toml`, as its Catppuccin Latte has it: a light theme, for snapshots and
/// tests.
pub const LATTE: &str = r##"mode = "light"

accent = "#1e66f5"
selection = "#ccd0da"
muted = "#acb0be"

background = "#eff1f5"
dark_background = "#e3e4e8"
darker_background = "#d7d8dc"
lighter_background = "#dce0e8"

foreground = "#4c4f69"
dark_foreground = "#9ca0b0"
light_foreground = "#5c5f77"
bright_foreground = "#4c4f69"

red = "#d20f39"
yellow = "#df8e1d"
orange = "#d84e2b"
green = "#40a02b"
cyan = "#179299"
blue = "#1e66f5"
magenta = "#ea76cb"
brown = "#6c2715"

bright_red = "#d20f39"
bright_yellow = "#df8e1d"
bright_green = "#40a02b"
bright_cyan = "#179299"
bright_blue = "#1e66f5"
bright_magenta = "#ea76cb"
"##;

#[cfg(test)]
mod tests;
