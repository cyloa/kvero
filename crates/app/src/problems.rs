//! What is wrong in the files a person edits by hand (`connections.toml`, `settings.toml`,
//! `colors.toml`), in the words the window and the terminal show it with: each line names the
//! file. The lines hold where a problem is and what is wrong there, not the value that stands
//! there, which could be a password in the wrong place: a name that is not in the file is repeated
//! only where it reads as a name.

use std::fmt::Display;

/// The problems of one file, as it was last read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileProblems {
    /// The file's name, which every line begins with.
    pub file: &'static str,
    pub lines: Vec<String>,
    /// The file could not be read at all: one line says why.
    pub unreadable: bool,
}

impl FileProblems {
    /// A file that was read, with what `problems` found in it (nothing, if all is well).
    pub fn found<P: Display>(file: &'static str, problems: impl IntoIterator<Item = P>) -> FileProblems {
        FileProblems { file, lines: problems.into_iter().map(|p| format!("{file}: {p}")).collect(), unreadable: false }
    }

    /// A file that cannot be read, for the reason `why`. `instead` is what Kvero uses in its
    /// place, if it uses anything.
    pub fn unreadable(file: &'static str, why: impl Display, instead: Option<&str>) -> FileProblems {
        let instead = instead.map(|i| format!("; {i}")).unwrap_or_default();
        FileProblems { file, lines: vec![format!("{file} cannot be read: {why}{instead}")], unreadable: true }
    }

    /// Says them on stderr, for who starts Kvero from a terminal.
    pub fn print(&self) {
        for l in &self.lines {
            eprintln!("kvero: {l}");
        }
    }
}
