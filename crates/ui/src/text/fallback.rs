//! Fallback faces: a character none of the loaded faces has is looked up through fontconfig
//! the first time it is shaped, and the first candidate face that has it is loaded.

use super::Text;
use kvero_platform::fonts::{self, FontFace};
use std::collections::HashMap;

/// Fallback faces loaded at most; past that, characters no face has are drawn as the main
/// face's "missing" box.
const MAX_FALLBACK_FILES: usize = 8;
/// fontconfig is asked at most this often per process.
const MAX_LOOKUPS: usize = 64;
/// Characters whose lookup is remembered at most.
const MAX_CHARS: usize = 4096;

/// Characters looked up through fontconfig, and the font files that came of it.
#[derive(Default)]
pub(super) struct Fallback {
    /// Whether a face was found for the character, so each is asked for once.
    chars: HashMap<char, bool>,
    pub(super) files: Vec<FontFace>,
    /// The faces loaded from `files`.
    faces: Vec<fontdb::ID>,
    pub(super) lookups: usize,
}

impl Text {
    /// Looks `ch` up through fontconfig the first time it is missing, and loads the first
    /// candidate face that has it. Whether a face was added.
    pub(super) fn find_fallback(&mut self, ch: char) -> bool {
        if ch.is_control() || ch.is_whitespace() || self.fallback.chars.contains_key(&ch) {
            return false;
        }
        // A face loaded for an earlier character may have this one too (a CJK face has
        // thousands): shaping again finds it without asking fontconfig.
        let faces = std::mem::take(&mut self.fallback.faces);
        let loaded = faces.iter().any(|&id| self.has_char(id, ch));
        self.fallback.faces = faces;
        if loaded {
            return true;
        }
        if self.fallback.files.len() >= MAX_FALLBACK_FILES || self.fallback.lookups >= MAX_LOOKUPS {
            return false;
        }
        self.fallback.lookups += 1;
        let mut found = false;
        for cand in fonts::fallback_for(ch) {
            if self.fallback.files.contains(&cand) {
                continue;
            }
            let ids = self.fs.db_mut().load_font_source(fontdb::Source::File(cand.path.clone()));
            let has = ids.iter().any(|&id| self.has_char(id, ch));
            if has {
                self.fallback.files.push(cand);
                self.fallback.faces.extend(ids);
                found = true;
                break;
            }
            for id in ids {
                self.fs.db_mut().remove_face(id);
            }
        }
        if self.fallback.chars.len() < MAX_CHARS {
            self.fallback.chars.insert(ch, found);
        }
        found
    }

    fn has_char(&mut self, id: fontdb::ID, ch: char) -> bool {
        self.fs.get_font(id, fontdb::Weight::NORMAL).is_some_and(|f| f.as_swash().charmap().map(ch) != 0)
    }
}
