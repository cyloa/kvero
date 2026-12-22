//! `.sql` and `.kql` files: the path prompt, opening a file into a tab and saving a tab to its
//! file.

use std::path::{Path, PathBuf};
use std::time::Instant;

use kvero_engine::TabId;
use kvero_ui::widgets::textfield::Pos;
use kvero_ui::widgets::{ButtonKind, Host};

use crate::files::{PathPrompt, PathPurpose};
use crate::keymap::Focus;
use crate::tab::QueryTab;

use super::modal::{CloseAfter, confirmation};
use super::{AppState, Confirm, Modal};

impl AppState {
    pub(super) fn open_file_prompt(&mut self, host: &mut dyn Host) {
        let start = format!("{}/", crate::files::display(&self.base_dir).trim_end_matches('/'));
        let language = self.tabs.active().engine().language();
        let mut p = PathPrompt::new(PathPurpose::Open, &start, language);
        p.offer_recent(self.recent_files_there());
        self.open_path_prompt(host, p);
    }

    pub(super) fn open_path_prompt(&mut self, host: &mut dyn Host, p: PathPrompt) {
        self.push_modal(host, Modal::Path(Box::new(p)));
        if let Some(Modal::Path(p)) = self.modals.last_mut() {
            p.focus_field(host);
        }
    }

    /// Ctrl+S: to the tab's file, or through the prompt when it has none (or `as_new`).
    pub(super) fn save_file(&mut self, host: &mut dyn Host, as_new: bool, now: Instant) {
        let t = self.tabs.active();
        let tab = t.id();
        match (t.file(), as_new) {
            (Some(f), false) => {
                let f = f.to_path_buf();
                if t.file_changed_on_disk() {
                    return self.ask_changed_on_disk(host, tab, f, None);
                }
                // Said in the status bar, whether it worked or not.
                let _ = self.write_file(tab, &f, now);
            }
            (file, _) => {
                let start = match file {
                    Some(f) => crate::files::display(f),
                    None => format!("{}/", crate::files::display(&self.base_dir).trim_end_matches('/')),
                };
                let language = t.engine().language();
                self.open_path_prompt(host, PathPrompt::new(PathPurpose::Save(tab), &start, language));
            }
        }
    }

    /// The tab's file changed on disk since the tab read or wrote it (a `git pull`, another
    /// editor): saving would replace that, so it is asked first. With `close` the tab closes
    /// once the file is replaced; Cancel keeps it open.
    fn ask_changed_on_disk(&mut self, host: &mut dyn Host, tab: TabId, path: PathBuf, close: Option<CloseAfter>) {
        let name = crate::files::display(&path);
        let what = if path.exists() { "changed on disk since this tab read or saved it" } else { "is no longer there" };
        let dialog = confirmation(
            &format!("Replace {name}?"),
            &format!("{name} {what}. Saving puts this tab's text in its place, and what is in the file now is lost."),
            "Replace",
            ButtonKind::Destructive,
        );
        self.ask(host, dialog, Confirm::Overwrite { tab, path, close });
    }

    /// "Save and close": writes tab `tab` to its file, then closes it. A file that changed on
    /// disk since the tab read or saved it is asked about first.
    pub(super) fn save_and_close(&mut self, host: &mut dyn Host, tab: TabId, after: CloseAfter, now: Instant) {
        let Some(t) = self.tabs.get(tab) else { return };
        let Some(path) = t.file().map(Path::to_path_buf) else { return };
        if t.file_changed_on_disk() {
            return self.ask_changed_on_disk(host, tab, path, Some(after));
        }
        self.write_and_close(host, tab, &path, after, now);
    }

    /// Writes tab `tab` to `path` and closes it, asking about a transaction a run opened while the
    /// question was up, but not about one the user gave up before it. What cannot be written stays in its tab, which shows, while the status bar
    /// says what went wrong.
    pub(super) fn write_and_close(&mut self, host: &mut dyn Host, tab: TabId, path: &Path, after: CloseAfter, now: Instant) {
        match self.write_file(tab, path, now) {
            Ok(()) if after.given_up => self.close_tab(host, tab),
            Ok(()) => self.request_close(host, tab, now),
            Err(_) => self.show_editor(host, tab),
        }
    }

    /// "Save and close" for several tabs: writes `unsaved` to their files, then closes `tabs`.
    /// One whose file changed on disk, or cannot be written, stays open with its text, and the
    /// status bar says why: one question about several files would not tell which it replaces.
    pub(super) fn save_and_close_tabs(&mut self, host: &mut dyn Host, mut tabs: Vec<TabId>, unsaved: &[TabId], show: Option<TabId>, now: Instant) {
        let (mut kept, mut why) = (Vec::new(), Vec::new());
        for &id in unsaved {
            let Some(t) = self.tabs.get(id) else { continue };
            let Some(path) = t.file().map(Path::to_path_buf) else { continue };
            let problem = if t.file_changed_on_disk() {
                let what = if path.exists() { "its file changed on disk since this tab read or saved it" } else { "its file is no longer there" };
                Some(what.to_string())
            } else {
                self.write_file(id, &path, now).err()
            };
            if let Some(p) = problem {
                why.push(format!("Kept {} open, not saved: {p}", self.tab_label(id).unwrap_or_default()));
                kept.push(id);
            }
        }
        tabs.retain(|id| !kept.contains(id));
        self.close_tabs_now(host, &tabs, kept.first().copied().or(show), why, now);
    }

    /// Writes tab `tab`'s text to `path` (whole, or not at all); the tab remembers the file. An
    /// error is a notice, and returned for the file prompt to show too.
    pub(super) fn write_file(&mut self, tab: TabId, path: &Path, now: Instant) -> Result<(), String> {
        let Some(t) = self.tabs.get_mut(tab) else { return Err("The tab is closed".to_string()) };
        // In the format the tab's file had: a new file of the tab's text gets it too. The tab
        // keeps the format of what was written (with mixed line breaks, its lines) for the next.
        let format = t.file_format().cloned().unwrap_or_default();
        match crate::files::write_atomically(path, &t.editor.text(), &format) {
            Ok((written, seen)) => {
                t.set_file(path, written, seen);
                if let Some(d) = path.parent() {
                    self.base_dir = d.to_path_buf();
                }
                self.used_file(path);
                self.touched();
                self.note(format!("Saved {}", crate::files::display(path)), false, now);
                Ok(())
            }
            Err(e) => {
                let why = format!("{}: {e}", crate::files::display(path));
                self.note(why.clone(), true, now);
                Err(why)
            }
        }
    }

    /// Reads `path` into a tab: the one that has it open already, the active one when it is
    /// empty and has no name of its own, else a new one on the active tab's connection.
    fn open_file(&mut self, host: &mut dyn Host, path: &Path, now: Instant) -> Result<(), String> {
        if let Some(tab) = self.tabs.iter().find(|t| t.file() == Some(path)).map(QueryTab::id) {
            self.used_file(path);
            self.show_editor(host, tab);
            return Ok(());
        }
        let (text, format, seen) = crate::files::read_sql(path).map_err(|e| format!("{}: {e}", crate::files::display(path)))?;
        // Never an MCP tab: it runs the client's requests only, and is not kept in the session.
        // Nor a Query Store page, whose editor does not show.
        let t = self.tabs.active();
        let reuse = t.file().is_none() && t.editor.text().trim().is_empty() && t.name().is_none() && !t.busy() && !t.is_mcp() && t.page().is_none();
        if !reuse {
            self.new_tab(host);
        }
        let t = self.tabs.active_mut();
        t.editor.set_text(&text);
        // A file opens at its start, not where pasting the text left the caret.
        t.editor.field_mut().set_cursor(Pos::new(0, 0));
        t.editor.field_mut().scroll_to(0, 0);
        t.set_file(path, format, seen);
        if let Some(d) = path.parent() {
            self.base_dir = d.to_path_buf();
        }
        self.used_file(path);
        self.touched();
        self.set_focus(host, Focus::Editor);
        self.note(format!("Opened {}", crate::files::display(path)), false, now);
        Ok(())
    }

    /// The path prompt's button: open or save.
    pub(super) fn path_chosen(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(Modal::Path(p)) = self.modals.last_mut() else { return };
        let Some(path) = p.path(&self.base_dir) else {
            p.problem("A file name is needed");
            return;
        };
        // The system's dialog asked about replacing the file chosen there.
        let agreed = p.may_replace(&path);
        match p.purpose {
            PathPurpose::Open => {
                if path.is_dir() {
                    p.problem("That is a folder: Tab lists what is in it");
                    return;
                }
                match self.open_file(host, &path, now) {
                    Ok(()) => {
                        self.pop_modal(host);
                    }
                    Err(e) => {
                        if let Some(Modal::Path(p)) = self.modals.last_mut() {
                            p.problem(&e);
                        }
                    }
                }
            }
            PathPurpose::Picture(tab, result, format) => {
                if path.is_dir() {
                    p.problem("That is a folder: a file name is needed");
                    return;
                }
                if path.exists() && !agreed {
                    let name = crate::files::display(&path);
                    let dialog = confirmation(
                        &format!("Replace {name}?"),
                        "The file is there already; saving puts the chart's picture in its place.",
                        "Replace",
                        ButtonKind::Destructive,
                    );
                    self.ask(host, dialog, Confirm::PictureOverwrite { tab, result, format, path });
                    return;
                }
                match self.write_picture(tab, result, format, &path, now) {
                    Ok(()) => {
                        self.pop_modal(host);
                    }
                    Err(why) => {
                        if let Some(Modal::Path(p)) = self.modals.last_mut() {
                            p.problem(&why);
                        }
                    }
                }
            }
            PathPurpose::Save(tab) => {
                let own = self.tabs.get(tab).and_then(QueryTab::file) == Some(path.as_path());
                if path.exists() && !own && !agreed {
                    let name = crate::files::display(&path);
                    let dialog = confirmation(
                        &format!("Replace {name}?"),
                        "The file is there already; saving puts this tab's text in its place.",
                        "Replace",
                        ButtonKind::Destructive,
                    );
                    self.ask(host, dialog, Confirm::Overwrite { tab, path, close: None });
                    return;
                }
                if own && self.tabs.get(tab).is_some_and(QueryTab::file_changed_on_disk) {
                    return self.ask_changed_on_disk(host, tab, path, None);
                }
                match self.write_file(tab, &path, now) {
                    Ok(()) => {
                        self.pop_modal(host);
                    }
                    Err(why) => {
                        if let Some(Modal::Path(p)) = self.modals.last_mut() {
                            p.problem(&why);
                        }
                    }
                }
            }
        }
    }
}
