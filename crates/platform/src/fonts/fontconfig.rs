//! Finding font files through fontconfig, on Linux and the other Unixes. `fc-match` is asked,
//! so nothing links against fontconfig and nothing scans the system's
//! fonts; without it, the UI faces come from where distributions put DejaVu, Noto or Liberation.

use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use super::{CANDIDATES, FontFace, UiFonts};

/// Tried in turn when fontconfig is missing or names nothing usable.
const FALLBACK_SANS: &[&str] = &[
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu/DejaVuSans.ttf",
];

const FALLBACK_MONO: &[&str] = &[
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
];

/// The faces for the sans and monospace patterns (a fontconfig pattern or a font file; `None`
/// for `sans-serif` and `monospace`), each with its bold face. All four are asked for at once,
/// so start-up waits for one `fc-match` rather than four in a row.
pub(super) fn ui_fonts(sans: Option<String>, mono: Option<String>) -> UiFonts {
    let (sans, mono) = (sans.unwrap_or_else(|| "sans-serif".into()), mono.unwrap_or_else(|| "monospace".into()));
    let lookup = |pattern: String, fallback: &'static [&'static str], bold: bool| {
        thread::Builder::new().stack_size(64 * 1024).spawn(move || if bold { resolve_bold(&pattern) } else { resolve(&pattern, fallback) })
    };
    let (mono_t, sans_bold_t, mono_bold_t) = (lookup(mono.clone(), FALLBACK_MONO, false), lookup(sans.clone(), &[], true), lookup(mono, &[], true));
    let sans = resolve(&sans, FALLBACK_SANS);
    let join = |t: std::io::Result<thread::JoinHandle<Option<FontFace>>>| t.ok().and_then(|t| t.join().ok()).flatten();
    let (mono, sans_bold, mono_bold) = (join(mono_t), join(sans_bold_t), join(mono_bold_t));
    UiFonts { sans, mono, sans_bold, mono_bold }
}

/// The bold face of the family `pattern` names, when fontconfig finds one that is really bold:
/// fontconfig answers a family without one with its regular face, which is left out. A font
/// file named directly has no bold face here.
fn resolve_bold(pattern: &str) -> Option<FontFace> {
    if Path::new(pattern).is_file() {
        return None;
    }
    let line = fc_match_text(&["-f", "%{file}|%{index}|%{weight}\n", &format!("{pattern}:bold")]);
    let (face, weight) = line.lines().next()?.rsplit_once('|')?;
    // fontconfig's weights: 80 is regular, 200 bold; 180 and up reads as bold.
    let weight: f32 = weight.trim().trim_start_matches('[').split([' ', ']']).next()?.parse().ok()?;
    if weight < 180.0 {
        return None;
    }
    faces_in(face).into_iter().next()
}

/// A font file named directly, else fontconfig's match for `pattern`, else the first of
/// `fallback` that exists.
fn resolve(pattern: &str, fallback: &[&str]) -> Option<FontFace> {
    if Path::new(pattern).is_file() {
        return Some(FontFace { path: pattern.into(), index: 0 });
    }
    let matched = fc_match(&["-f", "%{file}|%{index}\n", pattern]).into_iter().next();
    matched.or_else(|| fallback.iter().find(|p| Path::new(p).is_file()).map(|p| FontFace { path: p.into(), index: 0 }))
}

/// The faces fontconfig ranks best for `ch`, best first, at most [`CANDIDATES`]. Empty when
/// fontconfig is missing or knows none. Each call runs `fc-match` (about 10 ms).
pub(super) fn fallback_for(ch: char) -> Vec<FontFace> {
    let pattern = format!(":charset={:x}", ch as u32);
    fc_match(&["-s", "-f", "%{file}|%{index}\n", &pattern])
}

/// Runs `fc-match` with `args` and reads its "file|index" lines.
fn fc_match(args: &[&str]) -> Vec<FontFace> {
    faces_in(&fc_match_text(args))
}

/// What `fc-match` with `args` prints; empty when it is missing or fails.
fn fc_match_text(args: &[&str]) -> String {
    let out = Command::new("fc-match").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    match out {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

/// The first [`CANDIDATES`] faces in `fc-match`'s lines of "file|index", of files that exist.
fn faces_in(text: &str) -> Vec<FontFace> {
    let mut found: Vec<FontFace> = Vec::new();
    for (file, index) in text.lines().filter_map(|l| l.rsplit_once('|')) {
        // The face in the file: the bits above it name a variable font's instance, which
        // fontconfig lists apart (`1 << 16` and up) but a face is loaded without, drawn as its
        // default one. Each face once.
        let face = FontFace { path: file.into(), index: index.trim().parse::<u32>().unwrap_or(0) & 0xFFFF };
        if !file.is_empty() && !found.contains(&face) {
            found.push(face);
        }
        if found.len() == CANDIDATES {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::{fallback_for, ui_fonts, ui_fonts_named};

    /// A variable font's named instances (`n << 16` over the face) are its face, once.
    #[test]
    fn fontconfig_instances_are_their_face() {
        let lines = "/a.ttf|65536\n/a.ttf|131072\n/a.ttf|0\n/c.ttc|65538\n/d.ttf|0\n/e.ttf|0\n/f.ttf|0\n";
        let face = |p: &str, index| FontFace { path: p.into(), index };
        assert_eq!(faces_in(lines), [face("/a.ttf", 0), face("/c.ttc", 2), face("/d.ttf", 0), face("/e.ttf", 0)]);
        assert_eq!(faces_in("garbage\n|0\n"), []);
    }

    /// On this machine fontconfig names an existing sans and monospace face, and a face for a
    /// CJK character.
    #[test]
    fn resolves_ui_fonts_and_a_fallback() {
        let fonts = ui_fonts();
        let sans = fonts.sans.expect("a sans font");
        let mono = fonts.mono.expect("a monospace font");
        assert!(sans.path.is_file() && mono.path.is_file(), "{sans:?} {mono:?}");
        // A bold face, where the family has one, is another file or face than the regular one.
        for (regular, bold) in [(&sans, &fonts.sans_bold), (&mono, &fonts.mono_bold)] {
            if let Some(b) = bold {
                assert!(b.path.is_file() && b != regular, "{b:?}");
            }
        }
        // A fallback only where the system has a font for 中: tests bring no fonts of their own.
        let cjk = fallback_for('中');
        assert!(cjk.len() <= CANDIDATES && cjk.iter().all(|f| f.path.is_file()), "{cjk:?}");
        if cjk.is_empty() {
            eprintln!("no font for 中 on this system: the fallback lookup is not checked");
        }
        // A font file named directly is taken as it is.
        let direct = resolve(sans.path.to_str().unwrap(), &[]).unwrap();
        assert_eq!(direct, FontFace { path: sans.path.clone(), index: 0 });
        // A family from the settings is used when no environment variable names one.
        if std::env::var_os("KVERO_MONO_FONT").is_none() {
            let named = ui_fonts_named(None, sans.path.to_str());
            assert_eq!(named.mono, Some(direct));
        }
    }
}
