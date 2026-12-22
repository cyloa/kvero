//! The system's file dialog, played by the test: it records what the app asks for and shows
//! nothing. A rig has none until [`Rig::file_dialogs`], as the window alone sets the real one
//! (`gui.rs`), so no test can open a dialog on the desktop.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use kvero::connections::{ConnForm, FormButton, ScriptButton, ScriptForm, SshButton, SshForm};
use kvero::export::{ExportButton, ExportForm};
use kvero::files::{PathButton, PathPrompt};
use kvero::settings_form::{SettingsButton, SettingsForm};
use kvero::state::FilePicker;
use kvero_platform::picker::{Answer, Request};
use kvero_ui::canvas::Rect;
use kvero_ui::window::MouseButton;

use super::{ModalKind, Rig};

/// What the app did with the dialogs, shared with the test.
#[derive(Clone, Default)]
pub struct FileDialogs(Rc<RefCell<Asked>>);

#[derive(Default)]
struct Asked {
    requests: Vec<(u64, Request)>,
    /// The number of the dialog that shows.
    open: Option<u64>,
    /// Why the next one cannot be opened.
    refuse: Option<String>,
}

impl FilePicker for FileDialogs {
    fn open(&mut self, id: u64, request: Request) -> Result<(), String> {
        let mut a = self.0.borrow_mut();
        if let Some(why) = a.refuse.take() {
            return Err(why);
        }
        assert_eq!(a.open, None, "one dialog at a time");
        a.requests.push((id, request));
        a.open = Some(id);
        Ok(())
    }

    fn close(&mut self) {
        self.0.borrow_mut().open = None;
    }
}

impl FileDialogs {
    /// What the last dialog was asked for.
    pub fn last(&self) -> Request {
        self.0.borrow().requests.last().expect("a dialog was asked for").1.clone()
    }

    /// How many were asked for.
    pub fn count(&self) -> usize {
        self.0.borrow().requests.len()
    }

    /// The number of the one that shows.
    pub fn showing(&self) -> Option<u64> {
        self.0.borrow().open
    }

    /// The next one cannot be opened, for `why`.
    pub fn refuse(&self, why: &str) {
        self.0.borrow_mut().refuse = Some(why.into());
    }

    fn answered(&self) -> u64 {
        self.0.borrow_mut().open.take().expect("a dialog shows")
    }
}

impl Rig {
    /// Gives the app a system file dialog, which the test plays.
    pub fn file_dialogs(&mut self) -> FileDialogs {
        let d = FileDialogs::default();
        self.app.set_picker(Box::new(d.clone()));
        d
    }

    /// The dialog that shows is answered.
    pub fn answer_dialog(&mut self, d: &FileDialogs, answer: Answer) {
        self.answer_dialog_number(d.answered(), answer);
    }

    /// The user chooses `path` in the dialog that shows.
    pub fn choose_file(&mut self, d: &FileDialogs, path: impl Into<PathBuf>) {
        self.answer_dialog(d, Answer::Chosen(path.into()));
    }

    /// Dialog `id` is answered, whether it still shows or not.
    pub fn answer_dialog_number(&mut self, id: u64, answer: Answer) {
        let now = self.now();
        self.app.file_picked(&mut self.host, id, answer, now);
        self.draw();
    }

    /// Clicks Browse… of the form on top.
    pub fn click_browse<K: Browses>(&mut self) {
        let r = self.modal::<K>().browse_rect().expect("the form has Browse…");
        self.click(r.x + r.w / 2, r.y + r.h / 2, MouseButton::Left);
    }
}

/// A form with a field that takes a file.
pub trait Browses: ModalKind {
    /// Where Browse… was drawn, if the form has it.
    fn browse_rect(&self) -> Option<Rect>;
}

macro_rules! browses {
    ($($form:ty: $button:expr,)*) => {$(
        impl Browses for $form {
            fn browse_rect(&self) -> Option<Rect> {
                self.dialog().form.side_rect($button)
            }
        }
    )*};
}

browses! {
    PathPrompt: PathButton::Browse,
    ExportForm: ExportButton::Browse,
    ConnForm: FormButton::Browse,
    SshForm: SshButton::Browse,
    ScriptForm: ScriptButton::Browse,
    SettingsForm: SettingsButton::Browse,
}
