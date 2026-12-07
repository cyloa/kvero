//! Finding font files on Windows, through DirectWrite: the system's own font collection, which
//! holds the fonts of `%WINDIR%\Fonts` and those installed for the user alone
//! (`%LOCALAPPDATA%\Microsoft\Windows\Fonts`), and its font fallback, which is the system's
//! own answer to "which face draws this character". DirectWrite reads them from the system's
//! font cache, so asking costs no scan of the font files.
//!
//! The UI faces are Segoe UI and Consolas, Windows' own UI and monospace faces since Vista.
//! Consolas comes before Cascadia Mono: Cascadia Mono (Windows 11) is one variable font, whose
//! bold is an instance of the regular face that the UI draws as its default instance, while
//! Consolas has a bold face of its own. Without them (Wine has neither) the first family in
//! the collection that draws Latin text, sorted by name, monospaced or not as asked, stands in.
//!
//! The factory is DirectWrite's shared one, which needs no COM apartment on the calling thread.
//! It and the collection are made once and kept for the process (see `with_fonts`), so a font
//! installed while the app runs is found after the next start.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_NONE, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_READING_DIRECTION, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT, DWriteCreateFactory, IDWriteFactory2,
    IDWriteFont, IDWriteFont1, IDWriteFontCollection, IDWriteFontFamily, IDWriteFontFile, IDWriteLocalFontFileLoader, IDWriteNumberSubstitution,
    IDWriteTextAnalysisSource, IDWriteTextAnalysisSource_Impl,
};
use windows::core::{BOOL, Interface, OutRef, PCWSTR, implement};

use super::{FontFace, UiFonts};

/// The families tried for the UI's sans and monospace faces, in turn.
const SANS: &[&str] = &["Segoe UI"];
const MONO: &[&str] = &["Consolas", "Cascadia Mono"];

/// A NUL-terminated UTF-16 copy of `s`, for the calls that take one.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// DirectWrite's shared factory and the system's font collection.
struct Fonts {
    factory: IDWriteFactory2,
    collection: IDWriteFontCollection,
}

// SAFETY: the shared factory and what it makes may be used from any thread (DirectWrite's
// shared factory is free-threaded); `with_fonts` lets one thread at a time use them.
unsafe impl Send for Fonts {}

/// Runs `f` with the process's factory and collection, made on first use and kept: the
/// collection is the costly part, and a fallback lookup comes per new character. A failure to
/// make them is kept too, so a DirectWrite that does not start is not asked again for every
/// character. One caller at a time: Windows' DirectWrite would take more, but Wine's crashes
/// when several threads ask at once (the UI tests do), and a lookup is too rare to gain from
/// running beside another.
fn with_fonts<T>(f: impl FnOnce(Option<&Fonts>) -> T) -> T {
    // `None` until the first call, then what it made.
    static FONTS: Mutex<Option<Option<Fonts>>> = Mutex::new(None);
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    f(fonts.get_or_insert_with(Fonts::new).as_ref())
}

impl Fonts {
    fn new() -> Option<Fonts> {
        // SAFETY: plain factory call; the shared factory is the process's, refcounted.
        let factory: IDWriteFactory2 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let mut collection = None;
        // SAFETY: collection is a valid out pointer for the call.
        unsafe { factory.GetSystemFontCollection(&mut collection, false) }.ok()?;
        Some(Fonts { factory, collection: collection? })
    }

    /// The family named `name` in the system's collection, by any of its localized names.
    fn family(&self, name: &str) -> Option<IDWriteFontFamily> {
        let name = wide(name);
        let (mut index, mut exists) = (0u32, BOOL(0));
        // SAFETY: name is NUL-terminated and outlives the call; the out pointers are valid.
        unsafe { self.collection.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists) }.ok()?;
        // SAFETY: index comes from the collection itself.
        exists.as_bool().then(|| unsafe { self.collection.GetFontFamily(index) }.ok()).flatten()
    }

    /// The first family of the collection, by its English name, whose regular face draws Latin
    /// text and is monospaced if `mono`: for a system without the usual faces.
    fn any_family(&self, mono: bool) -> Option<IDWriteFontFamily> {
        // SAFETY: plain query.
        let count = unsafe { self.collection.GetFontFamilyCount() };
        let mut found: Vec<(String, IDWriteFontFamily)> = Vec::new();
        for i in 0..count {
            // SAFETY: i is below the collection's count.
            let Ok(family) = (unsafe { self.collection.GetFontFamily(i) }) else { continue };
            let Some(font) = regular(&family) else { continue };
            // SAFETY: plain queries on a font of the collection.
            let fits = unsafe {
                !font.IsSymbolFont().as_bool()
                    && font.HasCharacter(u32::from('A')).is_ok_and(|b| b.as_bool())
                    && font.cast::<IDWriteFont1>().is_ok_and(|f| f.IsMonospacedFont().as_bool() == mono)
            };
            if let (true, Some(name)) = (fits, family_name(&family)) {
                found.push((name, family));
            }
        }
        found.into_iter().min_by(|a, b| a.0.cmp(&b.0)).map(|(_, f)| f)
    }
}

/// A family's English name, else its first.
fn family_name(family: &IDWriteFontFamily) -> Option<String> {
    // SAFETY: plain queries; the buffer is as long as the string asked for and its NUL.
    unsafe {
        let names = family.GetFamilyNames().ok()?;
        let (mut index, mut exists) = (0u32, BOOL(0));
        let en = wide("en-us");
        names.FindLocaleName(PCWSTR(en.as_ptr()), &mut index, &mut exists).ok()?;
        let index = if exists.as_bool() { index } else { 0 };
        let len = names.GetStringLength(index).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        names.GetString(index, &mut buf).ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// The family's regular face, unless DirectWrite would make it up from another.
fn regular(family: &IDWriteFontFamily) -> Option<IDWriteFont> {
    matching(family, DWRITE_FONT_WEIGHT_NORMAL)
}

/// The family's face nearest `weight` (upright, normal width), unless it is simulated.
fn matching(family: &IDWriteFontFamily, weight: DWRITE_FONT_WEIGHT) -> Option<IDWriteFont> {
    // SAFETY: plain queries on a family of the collection.
    let font = unsafe { family.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL) }.ok()?;
    // SAFETY: plain query.
    (unsafe { font.GetSimulations() } == DWRITE_FONT_SIMULATIONS_NONE).then_some(font)
}

/// The family's bold face, when it has one of its own: not the regular face made bolder, nor
/// the regular face itself (a variable font's bold instance, which is drawn as its default).
fn bold(family: &IDWriteFontFamily, regular: &FontFace) -> Option<FontFace> {
    let font = matching(family, DWRITE_FONT_WEIGHT_BOLD)?;
    // SAFETY: plain query.
    if unsafe { font.GetWeight() }.0 < 600 {
        return None;
    }
    face_of(&font).filter(|f| f != regular)
}

/// The file and face index of `font`, when it is a local file.
fn face_of(font: &IDWriteFont) -> Option<FontFace> {
    // SAFETY: the file array is as long as the count asked for first; the reference key is
    // the file's own and valid while `file` lives, which outlives its use; the path buffer is
    // as long as the length asked for and its NUL.
    unsafe {
        let face = font.CreateFontFace().ok()?;
        let mut n = 0u32;
        face.GetFiles(&mut n, None).ok()?;
        if n == 0 {
            return None;
        }
        let mut files: Vec<Option<IDWriteFontFile>> = vec![None; n as usize];
        face.GetFiles(&mut n, Some(files.as_mut_ptr())).ok()?;
        let file = files.into_iter().next().flatten()?;
        let (mut key, mut size) = (std::ptr::null_mut(), 0u32);
        file.GetReferenceKey(&mut key, &mut size).ok()?;
        // A font that is not a local file (one downloaded on demand) has another loader.
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let len = loader.GetFilePathLengthFromKey(key, size).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        loader.GetFilePathFromKey(key, size, &mut buf).ok()?;
        let path = PathBuf::from(OsString::from_wide(&buf[..len]));
        path.is_file().then(|| FontFace { path, index: face.GetIndex() })
    }
}

/// The regular and bold face of `want` (a font file or a family), else of the first of
/// `defaults` there is, else of any family that fits.
fn resolve(fonts: Option<&Fonts>, want: Option<&str>, defaults: &[&str], mono: bool) -> (Option<FontFace>, Option<FontFace>) {
    // A font file named directly is taken as it is, without a bold face, as on Linux.
    if let Some(file) = want.filter(|w| Path::new(w).is_file()) {
        return (Some(FontFace { path: file.into(), index: 0 }), None);
    }
    let Some(fonts) = fonts else { return (None, None) };
    let named = want.into_iter().chain(defaults.iter().copied()).filter_map(|name| fonts.family(name));
    for family in named.chain(fonts.any_family(mono)) {
        if let Some(face) = regular(&family).and_then(|f| face_of(&f)) {
            let b = bold(&family, &face);
            return (Some(face), b);
        }
    }
    (None, None)
}

pub(super) fn ui_fonts(sans: Option<String>, mono: Option<String>) -> UiFonts {
    with_fonts(|fonts| {
        let (sans, sans_bold) = resolve(fonts, sans.as_deref(), SANS, false);
        let (mono, mono_bold) = resolve(fonts, mono.as_deref(), MONO, true);
        UiFonts { sans, mono, sans_bold, mono_bold }
    })
}

/// The text DirectWrite's fallback is asked about: one character, in US English.
#[implement(IDWriteTextAnalysisSource)]
struct Source {
    text: Vec<u16>,
    locale: Vec<u16>,
}

impl IDWriteTextAnalysisSource_Impl for Source_Impl {
    fn GetTextAtPosition(&self, pos: u32, text: *mut *mut u16, len: *mut u32) -> windows::core::Result<()> {
        let n = self.text.len() as u32;
        // SAFETY: DirectWrite passes valid out pointers; the text lives as long as the source,
        // which DirectWrite holds while it reads it.
        unsafe {
            if pos < n {
                *text = self.text.as_ptr().add(pos as usize).cast_mut();
                *len = n - pos;
            } else {
                *text = std::ptr::null_mut();
                *len = 0;
            }
        }
        Ok(())
    }

    fn GetTextBeforePosition(&self, pos: u32, text: *mut *mut u16, len: *mut u32) -> windows::core::Result<()> {
        let n = self.text.len() as u32;
        // SAFETY: as in GetTextAtPosition.
        unsafe {
            if pos > 0 && pos <= n {
                *text = self.text.as_ptr().cast_mut();
                *len = pos;
            } else {
                *text = std::ptr::null_mut();
                *len = 0;
            }
        }
        Ok(())
    }

    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    fn GetLocaleName(&self, pos: u32, len: *mut u32, locale: *mut *mut u16) -> windows::core::Result<()> {
        // SAFETY: as in GetTextAtPosition; the locale is NUL-terminated.
        unsafe {
            *len = (self.text.len() as u32).saturating_sub(pos);
            *locale = self.locale.as_ptr().cast_mut();
        }
        Ok(())
    }

    fn GetNumberSubstitution(&self, pos: u32, len: *mut u32, sub: OutRef<IDWriteNumberSubstitution>) -> windows::core::Result<()> {
        // SAFETY: as in GetTextAtPosition.
        unsafe { *len = (self.text.len() as u32).saturating_sub(pos) };
        sub.write(None)
    }
}

/// The face DirectWrite's system fallback picks for `ch`: one at most, and only when it has
/// the character (the fallback may name a face for the script that lacks this one).
pub(super) fn fallback_for(ch: char) -> Vec<FontFace> {
    with_fonts(|fonts| fonts.map_or_else(Vec::new, |fonts| fallback_in(fonts, ch)))
}

/// [`fallback_for`] with the factory and collection.
fn fallback_in(fonts: &Fonts, ch: char) -> Vec<FontFace> {
    let mut units = [0u16; 2];
    let text = ch.encode_utf16(&mut units).to_vec();
    let n = text.len() as u32;
    let source: IDWriteTextAnalysisSource = Source { text, locale: wide("en-us") }.into();
    let (mut mapped, mut font, mut scale) = (0u32, None::<IDWriteFont>, 1.0f32);
    // SAFETY: the source and out pointers are valid for the call; no base family means the
    // system's default one.
    let ok = unsafe {
        fonts.factory.GetSystemFontFallback().and_then(|fallback| {
            fallback.MapCharacters(
                &source,
                0,
                n,
                &fonts.collection,
                PCWSTR::null(),
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                &mut mapped,
                &mut font,
                &mut scale,
            )
        })
    };
    let Some(font) = font.filter(|_| ok.is_ok() && mapped > 0) else { return Vec::new() };
    // SAFETY: plain query.
    if !unsafe { font.HasCharacter(u32::from(ch)) }.is_ok_and(|b| b.as_bool()) {
        return Vec::new();
    }
    face_of(&font).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::ui_fonts;

    /// The system has a sans and a monospace face for the UI, each a font file (Segoe UI and
    /// Consolas on Windows; under Wine, which has neither, what it has: DejaVu where the
    /// container has it), the monospace one monospaced; a bold face is another face; a named
    /// family is found by name, and a file named directly is taken as it is.
    #[test]
    fn resolves_ui_fonts() {
        let ui = ui_fonts();
        eprintln!("{ui:?}");
        let (sans, mono) = (ui.sans.clone().expect("a sans face"), ui.mono.clone().expect("a monospace face"));
        assert!(sans.path.is_file() && mono.path.is_file(), "{ui:?}");
        for (regular, bold) in [(&sans, &ui.sans_bold), (&mono, &ui.mono_bold)] {
            if let Some(b) = bold {
                assert!(b.path.is_file() && b != regular, "{b:?}");
            }
        }
        // A monospaced family of the system, by name, and its regular face.
        let (segoe, name, face) = with_fonts(|fonts| {
            let fonts = fonts.expect("DirectWrite");
            let family = fonts.any_family(true).expect("a monospaced family");
            (fonts.family("Segoe UI").is_some(), family_name(&family).unwrap(), regular(&family).and_then(|f| face_of(&f)))
        });
        if segoe {
            assert!(sans.path.to_string_lossy().to_lowercase().contains("segoeui"), "{sans:?}");
        }
        // That family, asked for by name as the settings name it, is that face again.
        let named = super::super::ui_fonts_named(Some(&name), None);
        if std::env::var_os("KVERO_FONT").is_none() {
            assert_eq!(named.sans, face, "{name}");
        }
        let direct = with_fonts(|fonts| resolve(fonts, sans.path.to_str(), &[], false));
        assert_eq!(direct, (Some(FontFace { path: sans.path.clone(), index: 0 }), None));
    }

    /// The fallback names a face that has the character, or none; a character no font has
    /// gets none. Which faces exist is the system's: tests bring no fonts of their own.
    #[test]
    fn fallback_has_the_character() {
        for ch in ['A', 'ж', '中', '😀'] {
            let faces = fallback_for(ch);
            assert!(faces.len() <= 1 && faces.iter().all(|f| f.path.is_file()), "{ch}: {faces:?}");
            eprintln!("{ch}: {faces:?}");
        }
        assert_eq!(fallback_for('\u{10fffd}'), []);
    }
}
