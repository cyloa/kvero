//! The panels over the window (the switcher, the forms, the engine's questions, the
//! dialogs): their stack, their focus, and what their answers do. Each form reacts to its own
//! fields and hands on only its answer ([`ModalReply`]); what the answer does needs the window,
//! and is done here.

use std::ops::Deref;
use std::path::PathBuf;
use std::time::Instant;

use kvero_engine::{Answer, Command, PinRequest, PromptKind, TabId};
use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::key_sheet::{KeySheet, SheetAction};
use kvero_ui::widgets::palette::{Palette, PaletteAction};
use kvero_ui::widgets::tabs::{NameAction, NameEdit};
use kvero_ui::widgets::{ButtonKind, Host, Input, Overlay, Reply, Ui};
use kvero_ui::window::{Key, ModifiersState, MouseButton};

use crate::card::{Card, CardAction};
use crate::connections::{ConnForm, FormButton, ScriptButton, ScriptForm, SshButton, SshForm, TargetFinder};
use crate::export::{ExportButton, ExportForm, Plan};
use crate::files::{PathButton, PathPrompt};
use crate::history::HistoryView;
use crate::panel::ModalReply;
use crate::pins::PinForm;
use crate::prompts::PromptDialog;
use crate::results::ResultKey;
use crate::settings_form::{SettingsButton, SettingsForm};
use crate::tab::{ResultAt, RunText};
use crate::time_range::RangeForm;
use crate::upload::{Decided, PickOption, UploadButton, UploadForm, UploadPick};

use super::AppState;
use super::mcp;
use super::pins::AfterRefresh;
use super::transactions::AfterTx;

/// Closing a tab once its text is in its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseAfter {
    /// The user chose already to roll back the transaction the tab has open: it closes without
    /// asking about that again.
    pub given_up: bool,
}

/// What a confirmation dialog confirms.
#[derive(Clone, Debug)]
pub enum Confirm {
    /// SQL that is not a plain read, on a protected (prod) connection, or that holds a `DELETE`
    /// or `UPDATE` without a `WHERE`, on any.
    Run {
        tab: TabId,
        run: RunText,
    },
    DeleteConnection(String),
    /// What `connections.toml`, changed outside Kvero, would let an MCP client do. `state`: the
    /// file the question is about ([`crate::connections::Connections::opening_state`]).
    OpenToMcp {
        state: String,
    },
    DropPin(String),
    /// Closing a tab whose text differs from its file. `given_up`: the user chose already to roll
    /// back the transaction it has open, so that is not asked again.
    CloseTab {
        tab: TabId,
        given_up: bool,
    },
    /// Closing several tabs at once (the tab strip's menu), some of whose text is in no file
    /// and not in the history: `tabs` close, and `show` shows after, if it is still open. The
    /// text of `unsaved`, each with a file, is what the question is about, where all of it can
    /// be saved first.
    CloseTabs {
        tabs: Vec<TabId>,
        unsaved: Vec<TabId>,
        show: Option<TabId>,
    },
    /// Saving over a file that is there already; the tab closes after it with `close`.
    Overwrite {
        tab: TabId,
        path: PathBuf,
        close: Option<CloseAfter>,
    },
    /// Saving the picture of the chart of result `result` of tab `tab` over a file that is
    /// there already.
    PictureOverwrite {
        tab: TabId,
        result: ResultKey,
        format: crate::files::PictureFormat,
        path: PathBuf,
    },
    /// Sorting or filtering paused result `result` of tab `tab` (or showing its chart): load
    /// the rest first.
    LoadRest {
        tab: TabId,
        result: ResultKey,
    },
    /// Exporting into a file that is there already.
    ExportOverwrite(Box<Plan>),
    /// Ctrl+E while an export runs.
    CancelExport,
    /// An upload of a million rows or 100 MB, as its dialog decided.
    LargeUpload {
        upload: kvero_engine::UploadId,
        decided: Box<Decided>,
    },
    /// Looking up who runs a database's queries, which records people.
    Watch(Box<kvero_engine::WatchRequest>),
    /// Refreshing pins whose SQL does more than read: refreshing runs it again.
    RefreshPins {
        names: Vec<String>,
        then: Option<AfterRefresh>,
    },
    /// A transaction is open where a session is about to end: rolled back (the session ends,
    /// and the server rolls back), or committed first.
    Transaction(AfterTx),
    /// The value of y a chart's reference line is drawn at, for result `result` of tab `tab`:
    /// `typed` is what the dialog's field held when it was answered.
    ReferenceValue {
        tab: TabId,
        result: ResultKey,
        typed: String,
    },
}

/// What a confirmation's button answers. Each confirmation has Cancel and one button that goes
/// ahead; the transaction question has two, Roll back and Commit, and so has the one about
/// changes not saved, which can be saved first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Cancel,
    Go,
    Save,
    RollBack,
    Commit,
}

/// A confirmation: Cancel, and `go` (of the look `kind`), which goes ahead: the destructive
/// button of a Delete, Drop or Replace, the primary one of a large upload. Cancel has the
/// focus first, so a stray Enter does nothing; Tab goes to `go`.
pub fn confirmation(title: &str, message: &str, go: &str, kind: ButtonKind) -> FormDialog<Choice> {
    confirmation_of(title, message, &[("Cancel", ButtonKind::Normal, Choice::Cancel), (go, kind, Choice::Go)], 0)
}

/// A confirmation whose message is `paragraphs`, each a block of its own.
pub fn confirmation_paragraphs(title: &str, paragraphs: Vec<String>, go: &str, kind: ButtonKind) -> FormDialog<Choice> {
    let mut dialog = confirmation(title, "", go, kind);
    dialog.body = Body::new(paragraphs.into_iter().map(Block::Text).collect());
    dialog
}

/// The question about closing with changes that are in no file yet, each of `paragraphs` a block
/// of its own: Cancel, "Close without saving", and "Save and close", which has the focus first
/// as it loses nothing. Ctrl+S answers it too ([`saves`]).
pub fn unsaved_question(title: &str, paragraphs: Vec<String>) -> FormDialog<Choice> {
    let buttons = [
        ("Cancel", ButtonKind::Normal, Choice::Cancel),
        ("Close without saving", ButtonKind::Destructive, Choice::Go),
        ("Save and close", ButtonKind::Primary, Choice::Save),
    ];
    let mut dialog = confirmation_of(title, "", &buttons, buttons.len() - 1);
    dialog.body = Body::new(paragraphs.into_iter().map(Block::Text).collect());
    dialog
}

/// Whether `input` is Ctrl+S in a question that offers to save: it answers that, as it saves in
/// the editor. Held down it answers nothing, as the press may have been the editor's.
fn saves(dialog: &FormDialog<Choice>, input: &Input) -> bool {
    let Input::Key(k) = input else { return false };
    let offered = (0..).map_while(|i| dialog.form.button(i)).any(|c| c == Choice::Save);
    offered && !k.repeat && k.mods == ModifiersState::CONTROL && matches!(&k.key, Key::Character(c) if c.eq_ignore_ascii_case("s"))
}

/// A confirmation of `buttons`, each with what it answers, the focus first on button `focus`.
pub fn confirmation_of(title: &str, message: &str, buttons: &[(&str, ButtonKind, Choice)], focus: usize) -> FormDialog<Choice> {
    let mut form = Form::new();
    for &(label, kind, choice) in buttons {
        form.add_button(label, kind, choice);
    }
    form.focus_button(focus);
    FormDialog::message(title, Body::text(message), form)
}

/// A panel over the window, taking all input while it shows. They stack: an engine question
/// can come while the connection form tests.
pub enum Modal {
    Switcher {
        palette: Box<Palette>,
        /// The connection each item stands for; the last item, a new connection, has none.
        ids: Vec<String>,
    },
    Conn(Box<ConnForm>),
    Ssh(Box<SshForm>),
    /// A script before connecting, opened from the connection or SSH profile form.
    Script(Box<ScriptForm>),
    Prompt(Box<PromptDialog>),
    Pin(Box<PinForm>),
    Confirm {
        dialog: Box<FormDialog<Choice>>,
        what: Confirm,
    },
    /// A write on production, or a `DELETE` or `UPDATE` without a `WHERE` anywhere, asked as the
    /// request card asks.
    Safety {
        card: Box<Card<Choice>>,
        what: Confirm,
    },
    /// A notice that only closes (a changed host key).
    Info(Box<FormDialog<()>>),
    History(Box<HistoryView>),
    Path(Box<PathPrompt>),
    Export(Box<ExportForm>),
    /// A request of an MCP client's waiting for the user (PLAN-MCP section 6).
    Card(Box<mcp::RequestCard>),
    /// The two times of a custom time range (Azure Monitor Logs).
    Range(Box<RangeForm>),
    /// The other end of an upload, picked (PLAN-UPLOAD section 2).
    UploadPick(Box<UploadPick>),
    /// The upload dialog, open until the upload ended or was cancelled.
    Upload(Box<UploadForm>),
    /// The name of tab `tab` typed in place, over the tab.
    Rename {
        tab: TabId,
        edit: Box<NameEdit>,
    },
    /// A tab found by typing (Ctrl+Shift+O).
    TabFinder(Box<super::tab_menu::TabFinder>),
    /// The ready queries over a SQL Server database's Query Store (Ctrl+Shift+Q).
    StoreList(Box<super::query_store::StoreList>),
    /// The Azure Monitor Logs connections, one of which a query of a Query Store is looked for
    /// on.
    LogsList(Box<super::query_store::LogsList>),
    /// Every action with its key, found by typing (F1).
    Commands(Box<super::commands::CommandList>),
    /// Every key at a glance (Shift+F1).
    Keys(Box<KeySheet>),
    /// The settings (Ctrl+,).
    Settings(Box<SettingsForm>),
    /// The Azure Monitor Logs targets the account can read, over the connection form that
    /// opened it ("Find…").
    FindTarget(Box<TargetFinder>),
}

impl Modal {
    /// The modal as the window focuses, draws and animates it.
    pub fn overlay(&mut self) -> &mut dyn Overlay {
        match self {
            Modal::Switcher { palette, .. } => palette.as_mut(),
            Modal::Conn(f) => f.as_mut(),
            Modal::Ssh(f) => f.as_mut(),
            Modal::Script(f) => f.as_mut(),
            Modal::Prompt(p) => p.as_mut(),
            Modal::Pin(p) => p.as_mut(),
            Modal::Confirm { dialog, .. } => dialog.as_mut(),
            Modal::Safety { card, .. } => card.as_mut(),
            Modal::Info(dialog) => dialog.as_mut(),
            Modal::History(h) => &mut h.palette,
            Modal::Path(p) => p.as_mut(),
            Modal::Export(f) => f.as_mut(),
            Modal::Card(c) => &mut c.card,
            Modal::Range(f) => f.as_mut(),
            Modal::UploadPick(p) => p.palette.as_mut(),
            Modal::Upload(f) => f.as_mut(),
            Modal::Rename { edit, .. } => edit.as_mut(),
            Modal::TabFinder(f) => f.palette.as_mut(),
            Modal::StoreList(l) => l.palette.as_mut(),
            Modal::LogsList(l) => l.palette.as_mut(),
            Modal::Commands(l) => l.palette.as_mut(),
            Modal::Keys(s) => s.as_mut(),
            Modal::Settings(f) => f.as_mut(),
            Modal::FindTarget(f) => f.palette.as_mut(),
        }
    }

    /// Tells it whether it has the keyboard.
    pub(super) fn set_focused(&mut self, host: &mut dyn Host, on: bool) {
        self.overlay().set_focused(host, on);
    }

    /// Whether it glides: the palettes and the sheet of the keys do.
    pub fn animating(&self) -> bool {
        match self {
            Modal::Switcher { palette, .. } => palette.animating(),
            Modal::History(h) => h.palette.animating(),
            Modal::UploadPick(p) => p.palette.animating(),
            Modal::TabFinder(f) => f.palette.animating(),
            Modal::StoreList(l) => l.palette.animating(),
            Modal::LogsList(l) => l.palette.animating(),
            Modal::Commands(l) => l.palette.animating(),
            Modal::Keys(s) => s.animating(),
            Modal::FindTarget(f) => f.palette.animating(),
            _ => false,
        }
    }

    /// A card (an MCP request, the safety question) waits again from now to `at`: the window
    /// came back to the front, and a key meant for another window must not answer it.
    fn arm(&mut self, at: Instant) {
        match self {
            Modal::Card(c) => c.card.arm(at),
            Modal::Safety { card, .. } => card.arm(at),
            Modal::Confirm { dialog, what: Confirm::OpenToMcp { .. } } => dialog.form.arm(at),
            _ => {}
        }
    }

    /// When a card becomes armed, for a frame then; `None` for other modals and once it is.
    fn arming_at(&self, now: Instant) -> Option<Instant> {
        match self {
            Modal::Card(c) => c.card.arming_at(now),
            Modal::Safety { card, .. } => card.arming_at(now),
            Modal::Confirm { dialog, .. } => dialog.form.arming_at(now),
            _ => None,
        }
    }

    /// Whether a card was drawn waiting and is armed now, so it is to be drawn again.
    fn armed_since_drawn(&self, now: Instant) -> bool {
        match self {
            Modal::Card(c) => c.card.armed_since_drawn(now),
            Modal::Safety { card, .. } => card.armed_since_drawn(now),
            Modal::Confirm { dialog, .. } => dialog.form.armed_since_drawn(now),
            _ => false,
        }
    }
}

/// The modals over the window, the one on top last: it takes all input and has the keyboard.
/// What changes the stack goes through its methods, which tell a modal as it takes or loses the
/// keyboard by coming to or leaving the top, and the cards' arming is asked of all of them at
/// once. The modals are read through the slice it derefs to, and changed in place through
/// [`Modals::last_mut`], [`Modals::get_mut`] and [`Modals::iter_mut`]; the slice itself is not
/// handed out to change, so no modal takes another's place but through [`Modals::replace`].
#[derive(Default)]
pub struct Modals(Vec<Modal>);

impl Deref for Modals {
    type Target = [Modal];

    fn deref(&self) -> &[Modal] {
        &self.0
    }
}

impl<'a> IntoIterator for &'a Modals {
    type Item = &'a Modal;
    type IntoIter = std::slice::Iter<'a, Modal>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut Modals {
    type Item = &'a mut Modal;
    type IntoIter = std::slice::IterMut<'a, Modal>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

impl Modals {
    /// The top modal, to change in place.
    pub(super) fn last_mut(&mut self) -> Option<&mut Modal> {
        self.0.last_mut()
    }

    /// The modal at depth `at`, to change in place.
    pub(super) fn get_mut(&mut self, at: usize) -> Option<&mut Modal> {
        self.0.get_mut(at)
    }

    /// Each modal from the bottom up, to change in place.
    pub(super) fn iter_mut(&mut self) -> std::slice::IterMut<'_, Modal> {
        self.0.iter_mut()
    }

    /// Puts `m` on top. It is told it has the keyboard as the focus is moved to it
    /// ([`AppState::push_modal`]).
    fn push(&mut self, m: Modal) {
        self.0.push(m);
    }

    /// Takes the top modal off, telling it it lost the keyboard.
    fn pop(&mut self, host: &mut dyn Host) -> Option<Modal> {
        let mut m = self.0.pop()?;
        m.set_focused(host, false);
        Some(m)
    }

    /// Takes the modal at depth `at` off: from under the top, which keeps the keyboard, or the
    /// top one, as [`Modals::pop`].
    fn remove(&mut self, host: &mut dyn Host, at: usize) -> Option<Modal> {
        if at + 1 == self.0.len() {
            return self.pop(host);
        }
        (at < self.0.len()).then(|| self.0.remove(at))
    }

    /// Puts `m` in place of the modal at depth `at` (the request card made again for the queue
    /// as it is now). On top, it has the keyboard as the one it replaces had.
    pub(super) fn replace(&mut self, host: &mut dyn Host, at: usize, mut m: Modal) {
        if at + 1 == self.0.len() {
            m.set_focused(host, true);
        }
        self.0[at] = m;
    }

    /// The window came back to the front at `now`: the open cards wait a moment again.
    pub(super) fn arm_cards(&mut self, now: Instant) {
        for m in &mut self.0 {
            m.arm(now + mcp::ARM_DELAY);
        }
    }

    /// When an open card becomes armed, for a frame then.
    pub(super) fn card_deadline(&self, now: Instant) -> Option<Instant> {
        self.0.iter().filter_map(|m| m.arming_at(now)).min()
    }

    /// Whether an open card was drawn waiting and is armed now: its buttons are to be drawn
    /// as acting.
    pub(super) fn cards_armed_since_drawn(&self, now: Instant) -> bool {
        self.0.iter().any(|m| m.armed_since_drawn(now))
    }
}

/// What the window does once a modal answered.
enum Then {
    Redraw(bool),
    Close,
    Switch {
        id: String,
        alt: bool,
    },
    /// The switcher's last item.
    NewConnection,
    Conn(FormButton),
    Ssh(SshButton),
    Script(ScriptButton),
    Answer(Answer),
    PinGo,
    /// What was confirmed, and with which answer besides Cancel.
    Confirmed(Confirm, Choice),
    /// What a confirmation that was cancelled asked about.
    NotConfirmed(Confirm),
    History {
        chosen: crate::history::Chosen,
        new_tab: bool,
    },
    Path(PathButton),
    Export(ExportButton),
    RangeGo,
    Card(CardAction<mcp::CardCmd>),
    UploadPicked(PickOption),
    Upload(UploadButton),
    /// A tab's name, typed in place.
    Renamed(TabId, String),
    /// A tab found by typing, to show.
    GoToTab(TabId),
    /// A line of the list over a Query Store.
    StoreLine(usize),
    /// A line of the connections to look for a query on.
    LogsLine(usize),
    /// A line of the palette of actions.
    Command(usize),
    /// The palette of actions and the sheet of the keys, one in the other's place.
    SwapKeyLists,
    Settings(SettingsButton),
    /// An Azure Monitor Logs target chosen from the list of "Find…", for the form under it.
    TargetChosen(Box<kvero_engine::AzureResource>),
}

impl<A> ModalReply<A> {
    /// What the window does: closing and redrawing as said, an answer as `f` makes it.
    fn then(self, f: impl FnOnce(A) -> Then) -> Then {
        match self {
            ModalReply::Redraw(r) => Then::Redraw(r),
            ModalReply::Close => Then::Close,
            ModalReply::Act(a) => f(a),
        }
    }
}

impl AppState {
    /// Shows `m` over the window and what was over it; it takes the keyboard.
    pub(super) fn push_modal(&mut self, host: &mut dyn Host, mut m: Modal) {
        self.menu = None;
        if self.can_browse() {
            m.offer_browse();
        }
        self.modals.push(m);
        self.focus_new_modal(host);
    }

    /// Takes the top modal off; the keyboard goes back to what is under it.
    pub(super) fn pop_modal(&mut self, host: &mut dyn Host) -> Option<Modal> {
        let m = self.modals.pop(host)?;
        self.reconcile_focus(host);
        Some(m)
    }

    /// Takes the modal at depth `at` off, wherever it is (a card whose queue emptied, an upload
    /// dialog whose upload ended, under another modal or on top); from the top, the keyboard
    /// goes back to what is under it.
    pub(super) fn remove_modal(&mut self, host: &mut dyn Host, at: usize) -> Option<Modal> {
        let top = at + 1 == self.modals.len();
        let m = self.modals.remove(host, at);
        if top {
            self.reconcile_focus(host);
        }
        m
    }

    pub(super) fn modal_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let base = self.base_dir.clone();
        let Some(top) = self.modals.last_mut() else { return false };
        let then = match top {
            Modal::Switcher { palette, ids } => match palette.handle(&mut ui, host, input) {
                // The last item is none of the connections: it asks for a new one.
                Reply::Action(PaletteAction::Chosen { index, alt }) => ids.get(index).map_or(Then::NewConnection, |id| Then::Switch { id: id.clone(), alt }),
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::TabFinder(f) => match f.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => f.tab(index).map_or(Then::Close, Then::GoToTab),
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::StoreList(l) => match l.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => Then::StoreLine(index),
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::LogsList(l) => match l.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => Then::LogsLine(index),
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            m if super::key_sheet::is_other_key(m, input) => Then::SwapKeyLists,
            // Its key again closes it.
            Modal::Keys(_) if matches!(input, Input::Key(k) if super::key_sheet::is_the_key(k)) => Then::Close,
            Modal::Keys(s) => match s.handle(&mut ui, host, input) {
                Reply::Action(SheetAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::Settings(f) => f.handle(&mut ui, host, input).then(Then::Settings),
            Modal::Commands(_) if matches!(input, Input::Key(k) if super::commands::is_the_key(k)) => Then::Close,
            Modal::Commands(l) => match l.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => Then::Command(index),
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::FindTarget(f) => match f.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => f.chosen(index).map_or(Then::Close, |r| Then::TargetChosen(Box::new(r.clone()))),
                // Esc goes back to the form as it was; what the engine still does for the list
                // is dropped with it ([`AppState::sync_find`]).
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::Conn(f) => f.handle(&mut ui, host, input).then(Then::Conn),
            Modal::Ssh(f) => f.handle(&mut ui, host, input).then(Then::Ssh),
            Modal::Script(f) => f.handle(&mut ui, host, input).then(Then::Script),
            Modal::Prompt(p) => p.handle(&mut ui, host, input).then(Then::Answer),
            Modal::Pin(p) => p.handle(&mut ui, host, input).then(|_| Then::PinGo),
            Modal::Confirm { dialog, what } if saves(dialog, input) => Then::Confirmed(what.clone(), Choice::Save),
            Modal::Confirm { dialog, what } => match dialog.handle(&mut ui, host, input) {
                // A question that arms may come up as the window gets the focus: the click that
                // brought it to the front does not close it unread.
                Reply::Action(FormAction::Cancel) if !dialog.form.armed(now) => Then::Redraw(false),
                Reply::Action(FormAction::Pressed(Choice::Cancel) | FormAction::Cancel) => Then::NotConfirmed(what.clone()),
                Reply::Action(FormAction::Pressed(c)) => {
                    // A question that asks for a value takes what its field holds.
                    let what = match what.clone() {
                        Confirm::ReferenceValue { tab, result, .. } => Confirm::ReferenceValue { tab, result, typed: dialog.form.value(0) },
                        other => other,
                    };
                    Then::Confirmed(what, c)
                }
                r => Then::Redraw(r.redraw()),
            },
            // A click outside cancels the question, as it cancels every confirmation.
            Modal::Safety { card, what } => match input {
                Input::Press { x, y, button: MouseButton::Left, .. } if !card.rect().contains(*x, *y) => Then::NotConfirmed(what.clone()),
                _ => match card.handle(&mut ui, host, input) {
                    Reply::Action(CardAction::Pressed(Choice::Cancel) | CardAction::Close) => Then::NotConfirmed(what.clone()),
                    Reply::Action(CardAction::Pressed(c)) => Then::Confirmed(what.clone(), c),
                    r => Then::Redraw(r.redraw()),
                },
            },
            Modal::Info(dialog) => match dialog.handle(&mut ui, host, input) {
                Reply::Action(_) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            Modal::History(h) => match h.palette.handle(&mut ui, host, input) {
                // The statement is read whole from the file as it is chosen.
                Reply::Action(PaletteAction::Chosen { index, alt }) => match h.chosen(index) {
                    Some(chosen) => Then::History { chosen, new_tab: alt },
                    None => Then::Close,
                },
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => {
                    // A changed query is looked for past the lines too.
                    h.ask();
                    Then::Redraw(r.redraw())
                }
            },
            Modal::Export(f) => f.handle(&mut ui, host, input, &base).then(Then::Export),
            Modal::Path(p) => p.handle(&mut ui, host, input, &base).then(Then::Path),
            Modal::Card(c) => match c.card.handle(&mut ui, host, input) {
                Reply::Action(a) => Then::Card(a),
                r => Then::Redraw(r.redraw()),
            },
            Modal::Range(f) => f.handle(&mut ui, host, input).then(|_| Then::RangeGo),
            Modal::UploadPick(p) => match p.palette.handle(&mut ui, host, input) {
                Reply::Action(PaletteAction::Chosen { index, .. }) => match p.options.get(index) {
                    Some(o) => Then::UploadPicked(o.clone()),
                    None => Then::Close,
                },
                Reply::Action(PaletteAction::Closed) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
            // Esc and Cancel stop the upload, which the window tells the engine.
            Modal::Upload(f) => f.handle(&mut ui, host, input).then(Then::Upload),
            Modal::Rename { tab, edit } => match edit.handle(&mut ui, host, input) {
                Reply::Action(NameAction::Done(name)) => Then::Renamed(*tab, name),
                Reply::Action(NameAction::Cancel) => Then::Close,
                r => Then::Redraw(r.redraw()),
            },
        };
        match then {
            Then::Redraw(r) => return r,
            Then::Close => {
                self.pop_modal(host);
            }
            Then::Switch { id, alt } => {
                self.pop_modal(host);
                self.open_connection(host, &id, alt);
            }
            Then::NewConnection => {
                self.pop_modal(host);
                self.new_connection(host, None, now);
            }
            Then::GoToTab(tab) => {
                self.pop_modal(host);
                self.activate(host, tab);
            }
            Then::StoreLine(index) => self.store_line_chosen(host, index, now),
            Then::LogsLine(index) => self.logs_line_chosen(host, index, now),
            Then::Command(index) => self.command_chosen(host, index, now),
            Then::SwapKeyLists => self.swap_key_lists(host),
            Then::Settings(b) => self.settings_button(host, b, now),
            Then::TargetChosen(r) => {
                self.pop_modal(host);
                self.target_chosen(host, &r);
            }
            Then::Conn(b) => self.conn_button(host, b, now),
            Then::Ssh(b) => self.ssh_button(host, b, now),
            Then::Script(ScriptButton::Browse) => self.browse(),
            Then::Script(ScriptButton::Save | ScriptButton::Cancel) => self.save_script(host, now),
            Then::Answer(answer) => {
                // The engine keeps what is answered with "Remember", database passwords and SSH
                // secrets alike, under the connection or SSH profile its question names.
                if let Some(Modal::Prompt(p)) = self.pop_modal(host) {
                    // Outdated TLS allowed with "save" is the profile's to keep, which the UI
                    // writes; the engine goes on either way.
                    if let (PromptKind::LegacyTls { connection, .. }, Answer::Allow { remember: true }) = (&p.kind, &answer) {
                        self.keep_legacy_tls(host, connection.as_deref(), now);
                    }
                    self.send(Command::Answer { prompt: p.prompt, answer });
                }
            }
            Then::PinGo => self.pin_chosen(host),
            Then::Confirmed(what, choice) => self.confirmed(host, what, choice, now),
            Then::NotConfirmed(what) => {
                self.pop_modal(host);
                if let Confirm::OpenToMcp { .. } = what {
                    self.opening_declined(now);
                }
                // Not loading the rest: the sort or filter that waited is given up, its own
                // result's only. A result gone stale gave up what waited as it went.
                if let Confirm::LoadRest { tab, result } = what
                    && let Ok(ResultAt::Live(i)) = self.result_of(tab, result)
                    && let Some(r) = self.tabs.get_mut(tab).and_then(|t| t.result_mut(i))
                {
                    r.give_up_waiting();
                }
            }
            Then::History { chosen, new_tab } => {
                self.pop_modal(host);
                self.history_chosen(host, &chosen.sql, &chosen.connection, chosen.range, new_tab, now);
            }
            Then::Path(PathButton::Browse) => self.browse(),
            Then::Path(PathButton::Recent(i)) => self.recent_chosen(host, i, now),
            Then::Path(PathButton::Go | PathButton::Cancel) => self.path_chosen(host, now),
            Then::Export(ExportButton::Browse) => self.browse(),
            Then::Export(ExportButton::Export | ExportButton::Cancel) => self.export_chosen(host, now),
            Then::RangeGo => self.custom_range_chosen(host),
            Then::Card(a) => self.card_action(host, a, now),
            Then::UploadPicked(o) => {
                self.pop_modal(host);
                self.upload_picked(host, o, now);
            }
            Then::Upload(b) => self.upload_button(host, b, now),
            Then::Renamed(tab, name) => {
                self.pop_modal(host);
                self.renamed(tab, &name);
                // A press off the field also does what it does there: another tab shows, the
                // caret goes where the editor was clicked.
                if matches!(input, Input::Press { .. }) && self.modals.is_empty() {
                    self.pointer_input(host, input, now);
                }
            }
        }
        true
    }

    /// The pin form's Pin button: the pin is asked of the engine, unless its name will not do.
    fn pin_chosen(&mut self, host: &mut dyn Host) {
        let Some(Modal::Pin(p)) = self.modals.last_mut() else { return };
        if !p.check() {
            return p.focus_problem(host);
        }
        // A pin of that name still under way (pinned or refreshed): the engine would refuse
        // the second one under the same name. Names are the same table in any case, as in
        // SQLite. Only what the engine reported as begun and not ended counts: a pin a refresh
        // skipped or never reached, and a refused one, end without a PinDone.
        let name = p.name();
        if self.pins.name_under_way(&name) {
            p.name_problem("a pin of this name is still being made: wait for it, or stop it in the list first");
            return p.focus_problem(host);
        }
        if self.pins.is_watch(&name) {
            p.name_problem("a watch keeps what it saw under this name: choose another one");
            return p.focus_problem(host);
        }
        let pin = PinRequest { name: p.name(), connection: p.connection.clone(), sql: p.sql.clone(), trim_trailing_spaces: p.trim(), range: p.range };
        let tab = p.tab;
        self.pop_modal(host);
        self.send(Command::Pin { pin, tab: Some(tab) });
    }

    /// Asks `dialog` before doing `what`.
    pub(super) fn ask(&mut self, host: &mut dyn Host, dialog: FormDialog<Choice>, what: Confirm) {
        self.push_modal(host, Modal::Confirm { dialog: Box::new(dialog), what });
    }

    /// A confirmation's answer other than Cancel.
    fn confirmed(&mut self, host: &mut dyn Host, what: Confirm, choice: Choice, now: Instant) {
        self.pop_modal(host);
        match what {
            Confirm::Transaction(then) => self.transaction_chosen(host, then, choice == Choice::Commit, now),
            Confirm::RefreshPins { names, then } => self.send_refresh(names, then),
            Confirm::Watch(what) => self.start_watch(*what, now),
            Confirm::Run { tab, run } => {
                self.send_run(tab, run);
            }
            Confirm::DeleteConnection(id) => self.delete_connection(host, &id, now),
            Confirm::OpenToMcp { .. } => self.opening_allowed(host, now),
            Confirm::DropPin(name) => self.send(Command::DropPin { name }),
            Confirm::CloseTab { tab, given_up } if choice == Choice::Save => self.save_and_close(host, tab, CloseAfter { given_up }, now),
            Confirm::CloseTab { tab, .. } => self.close_tab(host, tab),
            Confirm::CloseTabs { tabs, unsaved, show } if choice == Choice::Save => self.save_and_close_tabs(host, tabs, &unsaved, show, now),
            Confirm::CloseTabs { tabs, show, .. } => self.close_tabs_now(host, &tabs, show, Vec::new(), now),
            Confirm::Overwrite { tab, path, close: Some(after) } => self.write_and_close(host, tab, &path, after, now),
            Confirm::Overwrite { tab, path, close: None } => {
                if self.write_file(tab, &path, now).is_ok() && matches!(self.modals.last(), Some(Modal::Path(_))) {
                    self.pop_modal(host);
                }
            }
            Confirm::PictureOverwrite { tab, result, format, path } => {
                if self.write_picture(tab, result, format, &path, now).is_ok() && matches!(self.modals.last(), Some(Modal::Path(_))) {
                    self.pop_modal(host);
                }
            }
            Confirm::LoadRest { tab, result } => self.load_rest_of(tab, result, now),
            Confirm::ExportOverwrite(plan) => self.start_export(host, *plan, now),
            Confirm::CancelExport => self.cancel_export(now),
            Confirm::LargeUpload { upload, decided } => self.send_upload(upload, *decided),
            Confirm::ReferenceValue { tab, result, typed } => self.reference_value_typed(tab, result, &typed, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kvero_ui::widgets::MemoryHost;

    use super::*;

    fn info() -> Modal {
        Modal::Info(Box::new(FormDialog::message("Host key changed", Body::text("…"), Form::new())))
    }

    fn safety(now: Instant) -> Modal {
        Modal::Safety { card: Box::new(Card::new("Run on prod?", now)), what: Confirm::CancelExport }
    }

    fn kinds(m: &Modals) -> Vec<&'static str> {
        m.iter()
            .map(|m| match m {
                Modal::Info(_) => "info",
                Modal::Safety { .. } => "safety",
                Modal::Confirm { .. } => "confirm",
                _ => "other",
            })
            .collect()
    }

    /// A modal comes off wherever it is in the stack: from under the top, the others keep their
    /// order; from the top, as a pop. A place past the top takes nothing off.
    #[test]
    fn a_modal_comes_off_from_anywhere_in_the_stack() {
        let (mut host, now) = (MemoryHost::default(), Instant::now());
        let mut m = Modals::default();
        m.push(info());
        m.push(safety(now));
        m.push(Modal::Confirm { dialog: Box::new(confirmation("Drop?", "…", "Drop", ButtonKind::Destructive)), what: Confirm::CancelExport });
        assert!(matches!(m.remove(&mut host, 0), Some(Modal::Info(_))));
        assert_eq!(kinds(&m), ["safety", "confirm"]);
        assert!(m.remove(&mut host, 5).is_none());
        assert!(matches!(m.remove(&mut host, 1), Some(Modal::Confirm { .. })));
        assert_eq!(kinds(&m), ["safety"]);
        m.replace(&mut host, 0, info());
        assert_eq!(kinds(&m), ["info"]);
        assert!(m.pop(&mut host).is_some() && m.is_empty());
    }

    /// The cards among the modals become armed at their own times, and the window's deadline is
    /// the first of them; coming back to the front makes every card wait again. Other modals
    /// have no arming.
    #[test]
    fn the_cards_wait_again_when_the_window_comes_back() {
        let now = Instant::now();
        let mut m = Modals::default();
        m.push(info());
        m.push(safety(now));
        assert_eq!(m.card_deadline(now), None, "armed as it was made");
        let later = safety(now);
        let Modal::Safety { mut card, what } = later else { unreachable!() };
        card.arm(now + Duration::from_secs(5));
        m.push(Modal::Safety { card, what });
        assert_eq!(m.card_deadline(now), Some(now + Duration::from_secs(5)));
        let back = now + Duration::from_secs(1);
        m.arm_cards(back);
        assert_eq!(m.card_deadline(back), Some(back + mcp::ARM_DELAY));
        assert_eq!(m.card_deadline(back + mcp::ARM_DELAY), None);
        assert!(!m.cards_armed_since_drawn(back + mcp::ARM_DELAY), "never drawn waiting");
    }
}
