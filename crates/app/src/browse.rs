//! Browse…: the button beside every field that takes a file, which opens the system's own
//! dialog ([`kvero_platform::picker`]) to choose it with. Ctrl+O does the same, as it opens a
//! file outside the forms. The dialog starts at the file or folder the field names, and what is
//! chosen goes into the field as if it were typed.
//!
//! Here is what the forms share for it. Which dialog is open and for which form is the window's
//! to know (`state::picker`); where the system has no dialog no form has the button.

use std::path::{Path, PathBuf};

use kvero_core::driver::Language;
use kvero_platform::picker::FileType;
use kvero_ui::widgets::Input;
use kvero_ui::widgets::form::Form;
use kvero_ui::window::Key;

use crate::files::{complete, display, expand, is_plain_tab};

/// What the button says.
pub const BROWSE: &str = "Browse…";

/// The button's key and what it does, for the footer of a form with room for it.
pub fn browse_hint() -> (String, String) {
    ("Ctrl+O".into(), "browses".into())
}

/// Whether `input` is the key of [`BROWSE`]. Held down it is not: the Ctrl+O that opened the
/// prompt over the editor would go on to open the dialog too.
pub fn is_browse_key(input: &Input) -> bool {
    matches!(input, Input::Key(k) if matches!(&k.key, Key::Character(c) if c.eq_ignore_ascii_case("o"))
        && !k.repeat && k.mods.control_key() && !k.mods.shift_key() && !k.mods.alt_key())
}

/// The kinds of file a tab in `language` opens: its own first.
pub fn query_files(language: Language) -> Vec<FileType> {
    let (sql, kql) = (FileType::new("SQL files", &["sql"]), FileType::new("KQL files", &["kql", "csl"]));
    match language {
        Language::Sql => vec![sql, kql],
        Language::Kql => vec![kql, sql],
    }
}

/// Where the dialog starts for a field that holds `text`, a relative path in it counting from
/// `base`: the folder it names, or the nearest one above it that is there, and the file's name.
pub fn starts_at(text: &str, base: &Path) -> (PathBuf, String) {
    let text = text.trim();
    let path = base.join(expand(text));
    let (folder, name) = if text.is_empty() || text.ends_with(std::path::is_separator) || path.is_dir() {
        (path.as_path(), String::new())
    } else {
        (path.parent().unwrap_or(&path), path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    };
    let folder = folder.ancestors().find(|f| f.is_dir()).unwrap_or(base);
    (folder.to_path_buf(), name)
}

/// [`starts_at`] for a field of a connection or a script that holds `text`: a relative path in
/// it counts from the folder the app was started in, as it does once it is used. An empty field
/// starts in `folder`.
pub fn starts_at_saved(text: &str, folder: &Path) -> (PathBuf, String) {
    if text.trim().is_empty() { starts_at("", folder) } else { starts_at(text, &std::env::current_dir().unwrap_or_default()) }
}

/// `path` as a field can hold it and the file or profile it goes into can keep it; `None` when
/// no text reads back as that path (a name that is not valid Unicode, or one with a space at
/// its end, which a typed path loses).
pub fn typed(path: &Path) -> Option<String> {
    let text = display(path);
    (expand(text.trim()) == path && !text.contains(char::is_control)).then_some(text)
}

/// Said at a field when [`typed`] has no text for the file chosen.
pub const NOT_TYPED: &str = "This file's name cannot be kept here. Rename the file, or choose another one";

/// The file the system's dialog put into a path field, for as long as the field holds it.
#[derive(Clone, Debug)]
pub struct Chosen {
    /// As the field shows it.
    text: String,
    /// The file itself, whose name need not be text.
    path: PathBuf,
    /// The file was there when it was chosen: a dialog for saving asked whether to replace it.
    there: bool,
}

impl Chosen {
    pub fn new(path: PathBuf) -> Chosen {
        Chosen { text: display(&path), there: path.exists(), path }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The file, while the field holds `text`, which nobody changed since.
    pub fn path(&self, text: &str) -> Option<&Path> {
        (text == self.text).then_some(&self.path)
    }

    /// Whether the user already said, in the dialog, that `path` may be replaced: it is the
    /// file chosen there, was there then, and the field, which holds `text`, still names it.
    pub fn may_replace(&self, text: &str, path: &Path) -> bool {
        self.there && self.path(text) == Some(path)
    }
}

/// Tab in the path field `field` of a form whose fields Tab goes through: completes what is
/// being typed from its folder's entries, as far as they agree. False when Tab is to go on to
/// the next field: with nothing to add, and in a field that is only passed (its text is
/// selected, or the caret is inside it).
pub fn complete_typed<B: Copy>(form: &mut Form<B>, field: Option<usize>, input: &Input) -> bool {
    let Some(i) = field.filter(|f| is_plain_tab(input) && form.focused_field() == Some(*f)) else { return false };
    let text = form.value(i);
    let f = form.field_input(i);
    if text.trim().is_empty() || f.selected_text().is_some() || f.cursor() != f.end() || f.preedit().is_some() {
        return false;
    }
    // Relative to where the app was started, as the engine reads such a path.
    let (done, _) = complete(&text, &std::env::current_dir().unwrap_or_default());
    if done == text {
        return false;
    }
    type_into(form, i, &done);
    true
}

/// Puts `text` into field `i`, the caret at its end, as typing it does.
pub fn type_into<B: Copy>(form: &mut Form<B>, i: usize, text: &str) {
    form.set_value(i, text);
    let f = form.field_input(i);
    let end = f.end();
    f.set_cursor(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_starts_at_what_the_field_names() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir(d.join("queries")).unwrap();
        let at = |text: &str| starts_at(text, d);
        let q = d.join("queries");
        assert_eq!(at("queries/new.sql"), (q.clone(), "new.sql".into()));
        assert_eq!(at("queries/"), (q.clone(), String::new()));
        assert_eq!(at("queries"), (q.clone(), String::new()), "a folder without its slash");
        assert_eq!(at(&format!(" {}/new.sql ", q.display())), (q.clone(), "new.sql".into()));
        assert_eq!(at(""), (d.to_path_buf(), String::new()));
        assert_eq!(at("new.sql"), (d.to_path_buf(), "new.sql".into()));
        assert_eq!(at("queries/no/such/new.sql"), (q, "new.sql".into()), "the nearest folder that is there");
        assert_eq!(at("~/"), (kvero_platform::paths::expand_tilde("~"), String::new()));
    }

    /// What a field gets reads back as the file chosen, or it gets nothing.
    #[test]
    fn a_chosen_file_reads_back_as_itself() {
        let home = kvero_platform::paths::expand_tilde("~");
        assert_eq!(typed(&home.join("shop.sqlite")).as_deref(), Some("~/shop.sqlite"));
        let plain = std::env::temp_dir().join("Umsätze 2026 (1).sqlite");
        assert_eq!(typed(&plain).map(|t| expand(&t)), Some(plain));
        assert_eq!(typed(&std::env::temp_dir().join("shop.sqlite ")), None);
        assert_eq!(typed(&std::env::temp_dir().join("shop\n.sqlite")), None);
    }

    /// A file may be replaced without another question only while the field still names the one
    /// the dialog asked about.
    #[test]
    fn only_the_file_chosen_may_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.sql"), dir.path().join("new"));
        std::fs::write(&old, "").unwrap();
        let c = Chosen::new(old.clone());
        assert!(c.may_replace(c.text(), &old));
        assert!(!c.may_replace("typed.sql", &old) && c.path("typed.sql").is_none());
        let c = Chosen::new(new.clone());
        std::fs::write(&new, "").unwrap();
        assert!(!c.may_replace(c.text(), &new), "it came after it was chosen");
        assert!(!c.may_replace(c.text(), &dir.path().join("new.sql")), "with an extension it is another file");
    }
}
