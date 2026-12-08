//! Where a tab's text is kept besides the editor: the `.sql` file it was opened from or saved
//! to, and for an untitled tab what of it the history holds. Together they say whether closing
//! the tab could lose text ([`QueryTab::would_lose_text`]).

use std::path::{Path, PathBuf};

use crate::files::{FileFormat, Seen};

use super::QueryTab;

/// The `.sql` file a tab's text was opened from or saved to, as the tab last read or wrote it.
/// It is set whole each time ([`QueryTab::set_file`], [`QueryTab::set_file_modified`]).
pub(super) struct TabFile {
    path: PathBuf,
    /// How the file holds its text (a byte order mark, CRLF): saving writes it so again.
    format: FileFormat,
    /// The version of the file the tab last read or wrote, to tell whether someone else changed
    /// it since.
    seen: Seen,
    /// The editor's text version when the file was last read or written; `None` when the text
    /// has not been in the file since (a restored session with unsaved changes).
    saved_version: Option<u64>,
}

impl QueryTab {
    /// Whether closing the tab could lose text: it differs from its file, or it has no file and
    /// holds more than white space. Whether the history holds an untitled tab's text only the
    /// history file can say ([`QueryTab::history_holds_text`]): what the tab ran may have been
    /// pruned from it since, the text may have changed, or a run may have been only a part of
    /// it.
    pub fn would_lose_text(&self) -> bool {
        self.modified() || (self.file.is_none() && !self.editor.text().trim().is_empty())
    }

    /// What an untitled tab knows of its text from its own runs: the hashes the history file
    /// holds them by when they cover all of the text as it is now, else `None`. Only a hint: the
    /// file may have pruned them since.
    pub fn held_by_own_runs(&self) -> Option<Vec<u64>> {
        let held = self.file.is_none() && self.kept.holds(self.engine(), &self.editor.text(), self.editor.field().version());
        held.then(|| self.kept.runs())
    }

    /// The hashes the history file is asked about when an untitled tab closes
    /// ([`QueryTab::history_holds_text`]): of the editor's texts, and of the tab's own runs.
    pub fn wanted_hashes(&self) -> Vec<u64> {
        self.kept.wanted(&self.editor.text())
    }

    /// Whether an untitled tab's text is all in the history as it is now, counting `found`,
    /// the hashes of [`QueryTab::wanted_hashes`] the history file holds texts by, and
    /// `recorded`, the SQL of entries the file holds without such hashes. Of the tab's own runs
    /// only those count that the file still holds by `found`. The tab knows nothing of runs
    /// before the app was started again, or of text that came from the history itself.
    pub fn history_holds_text<'a>(&self, found: impl IntoIterator<Item = u64>, recorded: impl IntoIterator<Item = &'a str>) -> bool {
        if self.file.is_some() {
            return false;
        }
        let mut kept = self.kept.with_found(found);
        for sql in recorded {
            kept.add_text(self.engine(), sql);
        }
        kept.holds(self.engine(), &self.editor.text(), self.editor.field().version())
    }

    /// The text has changed since it was read from or written to its file.
    pub fn modified(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.saved_version != Some(self.editor.field().version()))
    }

    /// The `.sql` file the text was opened from or saved to.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    /// How the tab's file holds its text, which a save writes again (also to another file).
    pub fn file_format(&self) -> Option<&FileFormat> {
        self.file.as_ref().map(|f| &f.format)
    }

    /// The version of the tab's file the tab last read or wrote.
    pub fn file_seen(&self) -> Option<Seen> {
        self.file.as_ref().map(|f| f.seen)
    }

    /// The text is now what `file` holds, in `format`: the tab just read or wrote `seen`.
    pub fn set_file(&mut self, file: &Path, format: FileFormat, seen: Seen) {
        let version = self.editor.field().version();
        self.file = Some(TabFile { path: file.to_path_buf(), format, seen, saved_version: Some(version) });
    }

    /// The tab remembers `file`, which holds its text in `format`, but its text differs from it
    /// (restored unsaved changes); `seen` is the file as the tab last knew it.
    pub fn set_file_modified(&mut self, file: PathBuf, seen: Seen, format: FileFormat) {
        self.file = Some(TabFile { path: file, format, seen, saved_version: None });
    }

    /// Whether the tab's file changed on disk since the tab read or wrote it (or is gone): its
    /// stamp, or else its bytes ([`Seen::changed`]).
    pub fn file_changed_on_disk(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.seen.changed(&f.path))
    }
}
