//! Finding font files: the UI's sans and monospace faces at start, and a face for a character
//! the loaded ones lack when it first shows up. Only file paths and face indices come back;
//! reading and drawing the fonts is the UI's business, and nothing here loads every font of
//! the system into it.
//!
//! The system's own font lookup answers, in one module per system: `fontconfig.rs` asks
//! `fc-match` on Linux and the other Unixes, `windows.rs` asks DirectWrite.

use std::path::PathBuf;

#[cfg(not(windows))]
mod fontconfig;
#[cfg(not(windows))]
use fontconfig as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

/// One face in a font file: collections (`.ttc`) hold several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFace {
    pub path: PathBuf,
    pub index: u32,
}

/// The faces the UI starts with: the sans and monospace faces, and their bold faces (headers,
/// the active connection, a compiler error's first word). A family without a bold face of its
/// own has `None` there, and its regular face is drawn instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiFonts {
    pub sans: Option<FontFace>,
    pub mono: Option<FontFace>,
    pub sans_bold: Option<FontFace>,
    pub mono_bold: Option<FontFace>,
}

/// The most faces returned for a character.
pub const CANDIDATES: usize = 4;

/// The UI's sans face (`KVERO_FONT`: a font file or a family, else the system's UI face) and
/// monospace face (`KVERO_MONO_FONT`, else the system's monospace face), each with its bold
/// face. On Linux the families are fontconfig patterns, `sans-serif` and `monospace` without
/// one; on Windows family names, Segoe UI and Consolas without one.
pub fn ui_fonts() -> UiFonts {
    ui_fonts_named(None, None)
}

/// As [`ui_fonts`], with the families the settings name (a family or a font file) in place of
/// the system's. The environment variables still come first: they are for trying a font
/// without editing the settings.
pub fn ui_fonts_named(sans: Option<&str>, mono: Option<&str>) -> UiFonts {
    let want = |var: &str, setting: Option<&str>| {
        std::env::var(var).ok().filter(|s| !s.is_empty()).or_else(|| setting.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
    };
    sys::ui_fonts(want("KVERO_FONT", sans), want("KVERO_MONO_FONT", mono))
}

/// The faces the system ranks best for `ch`, best first, at most [`CANDIDATES`]. Empty when it
/// knows none. Each call asks the system (`fc-match` takes about 10 ms): callers ask once per
/// character and remember the answer.
pub fn fallback_for(ch: char) -> Vec<FontFace> {
    sys::fallback_for(ch)
}
