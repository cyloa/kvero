//! Browse… ([`crate::browse`]): which form the system's file dialog is open for, and what its
//! answer does there. The dialog is another program's window, so it can stay open for as long
//! as the user likes while this one goes on; one is open at a time. When its form closes, or no
//! longer has the field, the dialog goes too, and an answer that comes after that is dropped.
//!
//! The dialog itself is behind [`FilePicker`]: the window sets the system's, a test a script of
//! one, and without any the forms have no Browse….

use std::path::PathBuf;
use std::time::Instant;

use kvero_core::config::ConnField;
use kvero_platform::picker::{Answer, Request};
use kvero_ui::widgets::Host;

use crate::browse::{NOT_TYPED, typed};
use crate::files::{LISTED, PathPurpose};

use super::{AppState, Modal};

/// Files opened or saved that are remembered; more than are shown, as some will be gone.
const REMEMBERED: usize = 20;

/// The system's file dialog as the state asks for it.
pub trait FilePicker {
    /// Shows the dialog for `request`, without waiting for it: the answer comes back through
    /// [`AppState::file_picked`] with `id`. Takes the place of a dialog that still shows.
    fn open(&mut self, id: u64, request: Request) -> Result<(), String>;
    /// Closes the dialog, if it still shows: nobody waits for its answer any more.
    fn close(&mut self);
}

/// The system's file dialog, if there is one, and what it is open for.
#[derive(Default)]
pub(super) struct Picker {
    dialog: Option<Box<dyn FilePicker>>,
    open: Option<Picking>,
    last_id: u64,
    /// Where the file chosen last for a connection or a script lies.
    folder: Option<PathBuf>,
}

/// An open dialog: its number, and the field its answer goes to.
struct Picking {
    id: u64,
    /// The form's depth among the modals.
    at: usize,
    field: PickFor,
    /// The depth of the form that says that the dialog is open already.
    said: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickFor {
    Path,
    Export,
    Conn(ConnField),
    /// The SSH profile's key file.
    Key,
    /// The script's program.
    Program,
    /// The settings' Azure CLI.
    AzureCli,
}

impl PickFor {
    /// The field of `m` that takes a file, if it has one.
    fn of(m: &Modal) -> Option<PickFor> {
        match m {
            Modal::Path(_) => Some(PickFor::Path),
            Modal::Export(_) => Some(PickFor::Export),
            Modal::Conn(f) => f.file_field().map(PickFor::Conn),
            Modal::Ssh(_) => Some(PickFor::Key),
            Modal::Script(_) => Some(PickFor::Program),
            Modal::Settings(_) => Some(PickFor::AzureCli),
            _ => None,
        }
    }
}

impl Modal {
    /// Puts Browse… beside a field of this form's that takes a file.
    pub(super) fn offer_browse(&mut self) {
        match self {
            Modal::Path(p) => p.offer_browse(),
            Modal::Export(f) => f.offer_browse(),
            Modal::Conn(f) => f.offer_browse(),
            Modal::Ssh(f) => f.offer_browse(),
            Modal::Script(f) => f.offer_browse(),
            Modal::Settings(f) => f.offer_browse(),
            _ => {}
        }
    }

    /// Says `text` at the field that takes a file, an error or not; `None` takes it away.
    fn say_at_file(&mut self, text: Option<&str>, error: bool) {
        match self {
            Modal::Path(p) => p.say(text, error),
            Modal::Export(f) => f.say(text, error),
            Modal::Conn(f) => f.say_at_file(text, error),
            Modal::Ssh(f) => f.say_at_key(text, error),
            Modal::Script(f) => f.say_at_program(text, error),
            Modal::Settings(f) => f.say_at_cli(text, error),
            _ => {}
        }
    }
}

impl AppState {
    /// Gives the forms the system's file dialog: those opened from now on have Browse….
    pub fn set_picker(&mut self, dialog: Box<dyn FilePicker>) {
        self.picker.dialog = Some(dialog);
    }

    /// Whether the forms have Browse….
    pub(super) fn can_browse(&self) -> bool {
        self.picker.dialog.is_some()
    }

    /// Browse… of the form on top: opens the system's dialog for its field.
    pub(super) fn browse(&mut self) {
        let Some(at) = self.modals.len().checked_sub(1) else { return };
        let Some(field) = self.modals.last().and_then(PickFor::of) else { return };
        if let Some(open) = &mut self.picker.open {
            open.said = Some(at);
            if let Some(m) = self.modals.last_mut() {
                m.say_at_file(Some("The file dialog is open already, perhaps behind this window"), false);
            }
            return;
        }
        if !self.can_browse() {
            if let Some(m) = self.modals.last_mut() {
                m.say_at_file(Some(NO_DIALOG), false);
            }
            return;
        }
        let folder = self.picker.folder.clone().unwrap_or_else(|| self.base_dir.clone());
        let request = match self.modals.last() {
            Some(Modal::Path(p)) => Some(p.request(&self.base_dir)),
            Some(Modal::Export(f)) => Some(f.request(&self.base_dir)),
            Some(Modal::Conn(f)) => f.file_request(&folder),
            // The keys lie beside `~/.ssh/config`.
            Some(Modal::Ssh(f)) => Some(f.key_request(self.conns.ssh_config.as_deref().and_then(|c| c.parent()).unwrap_or(&folder))),
            Some(Modal::Script(f)) => Some(f.program_request(&folder)),
            Some(Modal::Settings(f)) => Some(f.cli_request(&folder)),
            _ => None,
        };
        let Some(request) = request else { return };
        let id = self.picker.last_id + 1;
        self.picker.last_id = id;
        let Some(dialog) = &mut self.picker.dialog else { return };
        match dialog.open(id, request) {
            Ok(()) => self.picker.open = Some(Picking { id, at, field, said: None }),
            Err(why) => {
                if let Some(m) = self.modals.last_mut() {
                    m.say_at_file(Some(&why), true);
                }
            }
        }
    }

    /// The answer of dialog `id`. Whether there is anything to draw.
    pub fn file_picked(&mut self, host: &mut dyn Host, id: u64, answer: Answer, now: Instant) -> bool {
        self.turn(host, |s, host| s.picked(host, id, answer, now))
    }

    fn picked(&mut self, host: &mut dyn Host, id: u64, answer: Answer, now: Instant) -> bool {
        // An answer for a form that is gone, on its way as the dialog was closed.
        let Some(p) = self.picker.open.take_if(|p| p.id == id) else { return false };
        if let Some(m) = p.said.and_then(|at| self.modals.get_mut(at)) {
            m.say_at_file(None, false);
        }
        let on_top = p.at + 1 == self.modals.len();
        let Some(m) = self.modals.get_mut(p.at) else { return false };
        let path = match answer {
            Answer::Chosen(path) => path,
            Answer::Cancelled => return p.said.is_some(),
            Answer::NoDialog => {
                // Not asked for again: the forms opened from now on have no Browse….
                self.picker.dialog = None;
                m.say_at_file(Some(NO_DIALOG), false);
                return true;
            }
            Answer::Failed(why) => {
                m.say_at_file(Some(&why), true);
                return true;
            }
        };
        match m {
            Modal::Path(p) => {
                p.choose(host, path);
                // The dialog's own button said Open or Save. With a question on top (the typed
                // path was being saved meanwhile) the field alone takes it.
                if on_top {
                    self.path_chosen(host, now);
                }
            }
            Modal::Export(f) => f.choose(host, path),
            m => {
                let Some(text) = typed(&path) else {
                    m.say_at_file(Some(NOT_TYPED), true);
                    return true;
                };
                match m {
                    Modal::Conn(f) => f.choose_file(host, &text),
                    Modal::Ssh(f) => f.choose_key(host, &text),
                    Modal::Script(f) => f.choose_program(host, &text),
                    Modal::Settings(f) => f.choose_cli(host, &text),
                    _ => {}
                }
                if p.field != PickFor::Key {
                    self.picker.folder = path.parent().map(PathBuf::from);
                }
            }
        }
        true
    }

    /// Closes the dialog once its form is gone or no longer has the field: closed any way, or
    /// (a connection's) for another engine.
    pub(super) fn sync_picker(&mut self) {
        let Some(open) = &self.picker.open else { return };
        if self.modals.get(open.at).and_then(PickFor::of) != Some(open.field) {
            self.close_picker();
        }
    }

    /// Closes the dialog, if one is open.
    pub(super) fn close_picker(&mut self) {
        if self.picker.open.take().is_some()
            && let Some(d) = &mut self.picker.dialog
        {
            d.close();
        }
    }

    // The files opened or saved last ------------------------------------------------------------

    /// `path` was opened or saved: the first of the files the next Open lists.
    pub(super) fn used_file(&mut self, path: &std::path::Path) {
        if self.recent_files.first().is_some_and(|p| p == path) {
            return;
        }
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(REMEMBERED);
        self.touched();
    }

    /// The files opened or saved last that are still there, as many as Open lists.
    pub(super) fn recent_files_there(&self) -> Vec<PathBuf> {
        self.recent_files.iter().filter(|p| p.is_file()).take(LISTED).cloned().collect()
    }

    /// A file of those the Open prompt lists: opened as if its path were typed.
    pub(super) fn recent_chosen(&mut self, host: &mut dyn Host, i: usize, now: Instant) {
        let Some(Modal::Path(p)) = self.modals.last_mut() else { return };
        if p.purpose != PathPurpose::Open {
            return;
        }
        let Some(path) = p.recent(i).map(PathBuf::from) else { return };
        p.choose(host, path);
        self.path_chosen(host, now);
    }
}

/// Said at the field when the system turns out to have no dialog.
const NO_DIALOG: &str = "This system has no file dialog. Type the path";
