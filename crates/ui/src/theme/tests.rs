use super::*;

/// An earlier Omarchy's, by number.
const NUMBERED: &str = r##"accent = "#7aa2f7"
cursor = "#c0caf5"
foreground = "#a9b1d6"
background = "#1a1b26"
selection_foreground = "#c0caf5"
selection_background = "#7aa2f7"

color0 = "#32344a"
color1 = "#f7768e"
color2 = "#9ece6a"
color3 = "#e0af68"
color4 = "#7aa2f7"
color5 = "#ad8ee6"
color6 = "#449dab"
color7 = "#787c99"
color9 = "#ff7a93"
"##;

/// Background, foreground, accent, then red, green, yellow, blue, magenta and cyan.
fn parsed(src: &str) -> [u32; 9] {
    let mut b = Base { bg: 0, fg: 0, accent: 0, red: 0, green: 0, cyan: 0, yellow: 0, blue: 0, magenta: 0 };
    parse(src, &mut b);
    [b.bg, b.fg, b.accent, b.red, b.green, b.yellow, b.blue, b.magenta, b.cyan]
}

/// The palette comes by name or by number, and a light theme is light.
#[test]
fn palettes_by_name_or_number() {
    assert_eq!(parsed(LATTE), [0xeff1f5, 0x4c4f69, 0x1e66f5, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299]);
    assert_eq!(parsed(NUMBERED), [0x1a1b26, 0xa9b1d6, 0x7aa2f7, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xad8ee6, 0x449dab]);
    // A bright variant or a shade is not the colour itself.
    let brighter = LATTE.replace("bright_red = \"#d20f39\"", "bright_red = \"#ff0000\"");
    assert_eq!(parsed(&brighter)[3], 0xd20f39);
    let t = Theme::of(LATTE);
    assert!(t.light);
    assert_eq!((t.bg, t.fg, t.accent, t.red, t.green, t.cyan), (0xeff1f5, 0x4c4f69, 0x1e66f5, 0xd20f39, 0x40a02b, 0x179299));
    let t = Theme::of(NUMBERED);
    assert!(!t.light);
    assert_eq!((t.red, t.green, t.cyan), (0xf7768e, 0x9ece6a, 0x449dab));
    // Nothing given, the built-in dark one.
    assert!(!Theme::default().light);
}

/// Every token, by name, in Mocha (the built-in theme) and Latte.
fn tokens(t: &Theme) -> Vec<(&'static str, u32)> {
    vec![
        ("bg", t.bg),
        ("chrome", t.chrome),
        ("alt", t.alt),
        ("zebra", t.zebra),
        ("curline", t.curline),
        ("hover", t.hover),
        ("raised", t.raised),
        ("field", t.field),
        ("line", t.line),
        ("line_strong", t.line_strong),
        ("grid_line", t.grid_line),
        ("scroll", t.scroll),
        ("scroll_hover", t.scroll_hover),
        ("fg", t.fg),
        ("fg_muted", t.fg_muted),
        ("fg_faint", t.fg_faint),
        ("accent", t.accent),
        ("accent_text", t.accent_text),
        ("on_accent", t.on_accent),
        ("sel", t.sel),
        ("sel_blur", t.sel_blur),
        ("cell_focus", t.cell_focus),
        ("error", t.error),
        ("error_line", t.error_line),
        ("error_chip", t.error_chip),
        ("error_box", t.error_box),
        ("error_border", t.error_border),
        ("warn", t.warn),
        ("ok", t.ok),
        ("binary", t.binary),
        ("kw", t.kw),
        ("str", t.string),
        ("num", t.num),
        ("fn", t.func),
        ("punct", t.punct),
        ("comment", t.comment),
        ("prod", t.prod.env),
        ("prod on", t.prod.on),
        ("prod tint", t.prod.tint),
        ("prod text", t.prod.text),
        ("staging", t.staging.env),
        ("staging on", t.staging.on),
        ("staging tint", t.staging.tint),
        ("staging text", t.staging.text),
        ("dev", t.dev.env),
        ("dev on", t.dev.on),
        ("dev tint", t.dev.tint),
        ("dev text", t.dev.text),
        ("local", t.local.env),
        ("local on", t.local.on),
        ("local tint", t.local.tint),
        ("local text", t.local.text),
    ]
}

/// The design's colour spec, as its swatches show it: Mocha, then Latte.
const SPEC: &[(&str, u32, u32)] = &[
    ("bg", 0x1e1e2e, 0xeff1f5),
    ("chrome", 0x181825, 0xe7e9ec),
    ("alt", 0x252536, 0xe8ebef),
    ("zebra", 0x222232, 0xeceef2),
    ("curline", 0x242435, 0xe9ebf0),
    ("hover", 0x28293a, 0xe5e7ed),
    ("raised", 0x28293a, 0xfbfcfc),
    ("field", 0x1a1a27, 0xeff1f5),
    ("line", 0x303042, 0xdfe1e7),
    ("line_strong", 0x414356, 0xced1d9),
    ("grid_line", 0x2a2b3c, 0xe4e6eb),
    ("scroll", 0x4a4c60, 0xc6c8d2),
    ("scroll_hover", 0x64687d, 0xaeb0bd),
    ("fg", 0xcdd6f4, 0x4c4f69),
    ("fg_muted", 0x9aa1bb, 0x575a73),
    ("fg_faint", 0x8a90a9, 0x64677e),
    ("accent", 0x89b4fa, 0x1e66f5),
    ("accent_text", 0x90b8fa, 0x1954c9),
    ("on_accent", 0x1e1e2e, 0xf4f5f8),
    ("sel", 0x3c4867, 0xc9d8f5),
    ("sel_blur", 0x303042, 0xdfe1e7),
    ("cell_focus", 0x2f364f, 0xdae3f5),
    ("error", 0xf38ba8, 0xc50e36),
    ("error_line", 0x312839, 0xecdde4),
    ("error_chip", 0x402f42, 0xeacdd7),
    ("error_box", 0x3c3345, 0xf7e4e8),
    ("error_border", 0x6f4b60, 0xeda9b8),
    ("warn", 0xf9e2af, 0x8f5b13),
    ("ok", 0xa6e3a1, 0x2f7620),
    ("binary", 0xf5c2e7, 0x91497e),
    ("kw", 0x89b4fa, 0x1a5ad8),
    ("str", 0xa6e3a1, 0x2d701e),
    ("num", 0xf9e2af, 0x8a5812),
    ("fn", 0x94e2d5, 0x116f74),
    ("punct", 0x9aa1bb, 0x575a73),
    ("comment", 0x8a90a9, 0x64677e),
    ("prod", 0xf38ba8, 0xd20f39),
    ("prod on", 0x1e1e2e, 0xeff1f5),
    ("prod tint", 0x442f3f, 0xe3bdc8),
    ("prod text", 0xf38ba8, 0xa40c2c),
    ("staging", 0xf9e2af, 0xdf8e1d),
    ("staging on", 0x1e1e2e, 0x343647),
    ("staging tint", 0x454041, 0xe5d7c3),
    ("staging text", 0xf9e2af, 0x815211),
    ("dev", 0xa6e3a1, 0x40a02b),
    ("dev on", 0x1e1e2e, 0x212222),
    ("dev tint", 0x34413e, 0xc6dac5),
    ("dev text", 0xa6e3a1, 0x29661c),
    ("local", 0x94e2d5, 0x179299),
    ("local on", 0x1e1e2e, 0x1d1d1d),
    ("local tint", 0x314048, 0xbdd8db),
    ("local text", 0x94e2d5, 0x106368),
];

/// The rules give the spec's colours on Mocha and Latte, every one of them.
#[test]
fn the_rules_give_the_spec() {
    let (mocha, latte) = (Theme::default(), Theme::of(LATTE));
    let (m, l) = (tokens(&mocha), tokens(&latte));
    let mut wrong = Vec::new();
    for &(name, want_m, want_l) in SPEC {
        let got_m = m.iter().find(|(n, _)| *n == name).map(|&(_, c)| c).expect(name);
        let got_l = l.iter().find(|(n, _)| *n == name).map(|&(_, c)| c).expect(name);
        if got_m != want_m {
            wrong.push(format!("{name} (Mocha): #{got_m:06x}, the spec #{want_m:06x}"));
        }
        if got_l != want_l {
            wrong.push(format!("{name} (Latte): #{got_l:06x}, the spec #{want_l:06x}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(m.len(), SPEC.len(), "every token is in the spec");
}

/// The rules on `Theme` for a fill under the pointer, the selection on another surface and
/// the MCP strip's tint mix through `lerp`, as the tokens do, on Mocha and Latte. The
/// selection on the background is the `sel` token itself.
#[test]
fn the_mixing_rules_mix_as_the_tokens_do() {
    let (m, l) = (Theme::default(), Theme::of(LATTE));
    let got =
        |t: &Theme| [t.hover_of(t.accent), t.hover_of(t.prod.env), t.lift_on(t.chrome), t.sel_on(t.bg), t.sel_on(t.raised), t.sel_on(t.alt), t.accent_tint()];
    assert_eq!(got(&m), [0x97bdfb, 0xf499b2, 0x2e2f3e, m.sel, 0x435070, 0x414d6d, 0x262b3f]);
    assert_eq!(got(&l), [0x1a5ad8, 0xb90d32, 0xd4d7dc, l.sel, 0xd3e1fb, 0xc4d3f0, 0xcfd9ed]);
}

/// On any theme, the text tokens keep their contrast targets on every surface: here on Mocha,
/// Latte and an earlier Omarchy's Tokyo Night.
#[test]
fn text_reads_on_every_surface() {
    for t in [Theme::default(), Theme::of(LATTE), Theme::of(NUMBERED)] {
        for s in [t.bg, t.chrome, t.alt, t.raised] {
            assert!(contrast(t.fg_muted, s) >= 5.5, "muted #{:06x} on #{s:06x}", t.fg_muted);
            assert!(contrast(t.fg_faint, s) >= 4.5, "faint #{:06x} on #{s:06x}", t.fg_faint);
            assert!(contrast(t.error, s) >= 4.5, "error #{:06x} on #{s:06x}", t.error);
        }
        assert!(contrast(t.fg, t.chrome) > contrast(t.fg_muted, t.chrome));
        assert!(contrast(t.fg_muted, t.chrome) >= contrast(t.fg_faint, t.chrome));
        for e in [t.prod, t.staging, t.dev, t.local] {
            assert!(contrast(e.on, e.env) >= 4.5, "on #{:06x} on #{:06x}", e.on, e.env);
            assert!(contrast(e.text, e.tint) >= 4.5, "text #{:06x} on #{:06x}", e.text, e.tint);
        }
        assert!(contrast(t.on_accent, t.accent) >= 4.5);
    }
    assert!((contrast(0x000000, 0xffffff) - 21.0).abs() < 0.01);
}

/// Themes nobody designed for reading: a background in the middle of the greys, an accent as
/// bright as the text or as dark as the background, text hardly apart from its background.
const ODD: [&str; 6] = [
    "background = \"#777777\"\nforeground = \"#c8c8c8\"\naccent = \"#808080\"\n",
    "background = \"#101010\"\nforeground = \"#c0c0c0\"\naccent = \"#ffff00\"\nred = \"#800000\"\n",
    "background = \"#000000\"\nforeground = \"#ffffff\"\naccent = \"#ffffff\"\n",
    "background = \"#ffffff\"\nforeground = \"#555555\"\naccent = \"#000000\"\nred = \"#ff9999\"\n",
    "background = \"#fdf6e3\"\nforeground = \"#93a1a1\"\naccent = \"#b58900\"\nred = \"#dc322f\"\n",
    "background = \"#002b36\"\nforeground = \"#586e75\"\naccent = \"#268bd2\"\nred = \"#dc322f\"\n",
];

/// Text on a row that is lit, by the selection with or without the keyboard, the pointer or the
/// grid's cursor, has 4.5:1 on any theme, the quiet and the red as well; so has any other fill a
/// row is given. On a row that is not lit it is the panes' own, no brighter than before.
#[test]
fn text_reads_on_a_lit_row() {
    let designed = [Theme::default(), Theme::of(LATTE), Theme::of(NUMBERED)];
    for t in designed.iter().cloned().chain(ODD.map(Theme::of)) {
        for fill in [t.sel, t.sel_blur, t.hover, t.cell_focus, t.sel_on(t.raised), t.accent, 0x808080] {
            let i = t.ink(Some(fill));
            for (name, c) in
                [("fg", i.fg), ("muted", i.muted), ("faint", i.faint), ("error", i.error), ("warn", i.warn), ("accent", i.accent), ("binary", i.binary)]
            {
                assert!(contrast(c, fill) >= 4.5, "{name} #{c:06x} on #{fill:06x}: {:.2}", contrast(c, fill));
            }
        }
        let i = t.ink(None);
        assert_eq!((i.fg, i.muted, i.faint, i.error, i.warn), (t.fg, t.fg_muted, t.fg_faint, t.error, t.warn));
    }
    // The steps from loud to quiet stay in their order on the selection, and apart where the
    // theme leaves room between them: the third one's own text has 4.8:1 there.
    for (k, t) in designed.into_iter().enumerate() {
        let i = t.ink(Some(t.sel));
        let [fg, muted, faint] = [i.fg, i.muted, i.faint].map(|c| contrast(c, t.sel));
        assert!(fg >= muted && muted > faint, "{fg:.2} {muted:.2} {faint:.2}");
        assert!(fg > muted || k == 2, "{fg:.2} {muted:.2} {faint:.2}");
        assert!(contrast(t.fg_faint, t.sel) < 4.5, "the panes' own is why there are others");
    }
}

/// What is wrong in a `colors.toml` is told by its line, without the value; a comment after a
/// colour is none of it, and names Kvero has no use for are not told.
#[test]
fn problems_of_a_colours_file() {
    let read = |src: &str| {
        let (t, p) = Theme::read(src);
        (t.accent, p)
    };
    assert_eq!(read("accent = \"#112233\" # the brand's\ncursor = \"none\"\n[colors]\n\n# mine\n"), (0x112233, Vec::new()));
    assert_eq!(read("accent='#112233'"), (0x112233, Vec::new()));
    let plain = Theme::default().accent;
    for bad in ["\"blue\"", "\"#12345\"", "\"#+12345\"", "\"#112233\" x", "", "\"\""] {
        let (accent, p) = read(&format!("red = \"#aa0000\"\naccent = {bad}\n"));
        assert_eq!((accent, p), (plain, vec!["line 2, \"accent\": must be a color as \"#89b4fa\"".to_string()]), "{bad}");
    }
    assert_eq!(read("accent \"#112233\"").1, ["line 1: not a color's name and its value"]);
}

/// The first file there is gives the theme. Kvero's own, the first of them, tells its problems,
/// and that it cannot be read, in which case the next one is taken; the system's say nothing.
#[test]
fn the_first_colours_file_there_is() {
    let dir = std::env::temp_dir().join(format!("kvero-theme-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files = [dir.join("ours.toml"), dir.join("theirs.toml")];
    let load = || {
        let l = Theme::from_files(&files);
        (l.theme.bg, l.unreadable.is_some(), l.problems.len())
    };
    let built_in = Theme::default().bg;
    assert_eq!(load(), (built_in, false, 0), "no file is no problem");
    std::fs::write(&files[1], "background = \"#222222\"\naccent = 1\n").unwrap();
    assert_eq!(load(), (0x222222, false, 0));
    std::fs::create_dir(&files[0]).unwrap();
    assert_eq!(load(), (0x222222, true, 0));
    std::fs::remove_dir(&files[0]).unwrap();
    std::fs::write(&files[0], "background = \"#111111\"\naccent = 1\n").unwrap();
    assert_eq!(load(), (0x111111, false, 1));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The title bar the system draws takes the tab bar's surface under it, the foreground for its
/// text and the pane lines for the border, and is light or dark with the theme.
#[test]
fn the_window_frame_is_the_chrome() {
    for t in [Theme::of(""), Theme::of(LATTE)] {
        let f = t.window_frame();
        assert_eq!((f.title_bar, f.title, f.border, f.light), (t.chrome, t.fg, t.line, t.light));
    }
    assert!(!Theme::of("").window_frame().light && Theme::of(LATTE).window_frame().light);
}

/// The series colours: the first takes the accent's hue, successive ones are far apart in hue,
/// all twenty differ, and each keeps its contrast with the background, on Mocha, Latte, Tokyo
/// Night and a grey accent.
#[test]
fn series_colours_read_on_the_background() {
    let grey = "background = \"#202020\"\naccent = \"#808080\"";
    for t in [Theme::default(), Theme::of(LATTE), Theme::of(NUMBERED), Theme::of(grey)] {
        let s = t.series;
        for &c in &s {
            assert!(contrast(c, t.bg) >= SERIES_CONTRAST, "#{c:06x} on #{:06x}", t.bg);
        }
        let mut distinct = s.to_vec();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), SERIES_COLORS, "{s:06x?}");
        let hue = |c: u32| {
            let o = oklab(c);
            o.b.atan2(o.a).to_degrees()
        };
        let apart = |a: u32, b: u32| {
            let d = (hue(a) - hue(b)).rem_euclid(360.0);
            d.min(360.0 - d)
        };
        if t.accent != 0x808080 {
            assert!(apart(s[0], t.accent) < 6.0, "#{:06x} for the accent #{:06x}", s[0], t.accent);
        }
        for w in s.windows(2) {
            assert!(apart(w[0], w[1]) > 60.0, "#{:06x} next to #{:06x}", w[0], w[1]);
        }
        // Neighbours within each ten, and the first three, stay apart in Oklab ×100.
        let distance = |a: u32, b: u32| {
            let (a, b) = (oklab(a), oklab(b));
            100.0 * ((a.l - b.l).powi(2) + (a.a - b.a).powi(2) + (a.b - b.b).powi(2)).sqrt()
        };
        for (i, j) in (0..SERIES_COLORS - 1).filter(|i| i % 10 != 9).map(|i| (i, i + 1)).chain([(0, 2)]) {
            assert!(distance(s[i], s[j]) >= 20.0, "#{:06x} and #{:06x}", s[i], s[j]);
        }
        // On a dark theme the darker slots between amber and yellow are lifted, so they read as
        // amber and gold rather than brown and olive.
        if !t.light {
            for (i, &c) in s.iter().enumerate().filter(|(i, _)| (i % 10 + i / 10) % 2 == 1) {
                if (60.0..=95.0).contains(&hue(c).rem_euclid(360.0)) {
                    assert!(oklab(c).l >= 0.6, "#{c:06x}, series {i}, is too dark");
                }
            }
        }
        eprintln!("{}: {}", if t.light { "light" } else { "dark" }, s.iter().map(|c| format!("#{c:06x}")).collect::<Vec<_>>().join(","));
    }
    // Oklab there and back gives the colour again.
    for c in [0x000000, 0xffffff, 0x1e66f5, 0xd20f39, 0x40a02b, 0x7f7f7f] {
        assert_eq!(from_oklab(oklab(c)), Some(c));
    }
    assert_eq!(from_oklab(Oklab { l: 0.9, a: 0.3, b: 0.0 }), None, "past what a screen shows");
}
