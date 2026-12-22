//! The modal on top, asked for by what it holds: [`ModalKind`] says which of `Modal`'s variants
//! holds which, so the tests never match them; and its buttons, found by their names.

use kvero::card::Card;
use kvero::connections::{ConnForm, ScriptForm, SshForm, TargetFinder};
use kvero::export::ExportForm;
use kvero::files::PathPrompt;
use kvero::history::HistoryView;
use kvero::pins::PinForm;
use kvero::prompts::PromptDialog;
use kvero::settings_form::SettingsForm;
use kvero::state::mcp::RequestCard;
use kvero::state::{Choice, CommandList, Confirm, LogsList, Modal, StoreList, TabFinder};
use kvero::time_range::RangeForm;
use kvero::upload::{UploadForm, UploadPick};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::key_sheet::KeySheet;
use kvero_ui::widgets::palette::Palette;
use kvero_ui::widgets::tabs::NameEdit;
use kvero_ui::window::NamedKey;

use super::{NONE, Rig};

impl Rig {
    /// Whether no modal shows.
    pub fn no_modal(&self) -> bool {
        self.app.modals().is_empty()
    }

    /// What the modal on top holds, if it is a `K`.
    pub fn top<K: ModalKind>(&self) -> Option<&K> {
        self.app.modals().last().and_then(K::of)
    }

    /// As [`Rig::top`], to change what the modal holds as typing into it would.
    pub fn top_mut<K: ModalKind>(&mut self) -> Option<&mut K> {
        self.app.top_modal_mut().and_then(K::of_mut)
    }

    /// What the modal on top holds; the test fails unless it is a `K`.
    pub fn modal<K: ModalKind>(&self) -> &K {
        self.top::<K>().unwrap_or_else(|| panic!("{}", self.not_on_top::<K>()))
    }

    /// As [`Rig::modal`], to change what the modal holds.
    pub fn modal_mut<K: ModalKind>(&mut self) -> &mut K {
        if self.top::<K>().is_none() {
            panic!("{}", self.not_on_top::<K>());
        }
        self.top_mut::<K>().unwrap()
    }

    /// The dialog of the confirmation on top.
    pub fn confirm_dialog(&self) -> &FormDialog<Choice> {
        match self.app.modals().last() {
            Some(Modal::Confirm { dialog, .. }) => dialog,
            _ => panic!("{}", self.not_on_top::<Confirm>()),
        }
    }

    /// The card of the safety question on top (a write on production).
    pub fn safety_card(&self) -> &Card<Choice> {
        match self.app.modals().last() {
            Some(Modal::Safety { card, .. }) => card,
            _ => panic!("{}", self.not_on_top::<Confirm>()),
        }
    }

    /// Answers the confirmation on top with its button `label`, as a user would: Tab to it (a
    /// confirmation starts on Cancel), then Enter.
    pub fn confirm_with(&mut self, label: &str) {
        for _ in 0..10 {
            if self.confirm_dialog().focused_button() == Some(label) {
                return self.key(NamedKey::Enter, NONE);
            }
            self.key(NamedKey::Tab, NONE);
        }
        panic!("Tab never reaches {label} in the confirmation");
    }

    fn not_on_top<K>(&self) -> String {
        let shown = self.app.modals().last().map_or("no modal", kind_name);
        format!("expected a {} on top, not {shown}; notice {:?}", std::any::type_name::<K>(), self.app.notice())
    }

    /// Tabs through the modal on top to its button `label`, as a user would: found by its
    /// name, so a Tab stop added on the way does not make it another button.
    pub fn tab_to<K: ModalKind + Buttons>(&mut self, label: &str) {
        for _ in 0..30 {
            if self.modal::<K>().focused_button() == Some(label) {
                return;
            }
            self.key(NamedKey::Tab, NONE);
        }
        panic!("Tab never reaches {label} in the {}", std::any::type_name::<K>());
    }
}

/// What a modal holds, so a test asks for the modal on top by its type: the switcher's
/// palette, a form, a question, what a confirmation or a safety question confirms, an
/// information dialog.
pub trait ModalKind {
    fn of(m: &Modal) -> Option<&Self>;
    fn of_mut(m: &mut Modal) -> Option<&mut Self>;
}

macro_rules! modal_kinds {
    ($($kind:ty: $variant:pat => $held:ident,)*) => {$(
        impl ModalKind for $kind {
            fn of(m: &Modal) -> Option<&Self> {
                match m {
                    $variant => Some($held),
                    _ => None,
                }
            }

            fn of_mut(m: &mut Modal) -> Option<&mut Self> {
                match m {
                    $variant => Some($held),
                    _ => None,
                }
            }
        }
    )*};
}

modal_kinds! {
    Palette: Modal::Switcher { palette: x, .. } => x,
    ConnForm: Modal::Conn(x) => x,
    SshForm: Modal::Ssh(x) => x,
    ScriptForm: Modal::Script(x) => x,
    PromptDialog: Modal::Prompt(x) => x,
    PinForm: Modal::Pin(x) => x,
    Confirm: Modal::Confirm { what: x, .. } | Modal::Safety { what: x, .. } => x,
    FormDialog<()>: Modal::Info(x) => x,
    HistoryView: Modal::History(x) => x,
    PathPrompt: Modal::Path(x) => x,
    ExportForm: Modal::Export(x) => x,
    RequestCard: Modal::Card(x) => x,
    RangeForm: Modal::Range(x) => x,
    UploadPick: Modal::UploadPick(x) => x,
    UploadForm: Modal::Upload(x) => x,
    NameEdit: Modal::Rename { edit: x, .. } => x,
    TabFinder: Modal::TabFinder(x) => x,
    StoreList: Modal::StoreList(x) => x,
    LogsList: Modal::LogsList(x) => x,
    CommandList: Modal::Commands(x) => x,
    KeySheet: Modal::Keys(x) => x,
    SettingsForm: Modal::Settings(x) => x,
    TargetFinder: Modal::FindTarget(x) => x,
}

/// A modal whose buttons take the focus in turn, so [`Rig::tab_to`] can find one by its name.
pub trait Buttons {
    /// The label of the button with the focus, if a button has it.
    fn focused_button(&self) -> Option<&str>;
}

impl Buttons for ConnForm {
    fn focused_button(&self) -> Option<&str> {
        ConnForm::focused_button(self)
    }
}

impl Buttons for SshForm {
    fn focused_button(&self) -> Option<&str> {
        SshForm::focused_button(self)
    }
}

impl Buttons for ScriptForm {
    fn focused_button(&self) -> Option<&str> {
        ScriptForm::focused_button(self)
    }
}

impl Buttons for PathPrompt {
    fn focused_button(&self) -> Option<&str> {
        self.dialog().form.focused_button()
    }
}

impl Buttons for ExportForm {
    fn focused_button(&self) -> Option<&str> {
        self.dialog().form.focused_button()
    }
}

impl Buttons for PromptDialog {
    fn focused_button(&self) -> Option<&str> {
        PromptDialog::focused_button(self)
    }
}

impl Buttons for RangeForm {
    fn focused_button(&self) -> Option<&str> {
        RangeForm::focused_button(self)
    }
}

impl Buttons for SettingsForm {
    fn focused_button(&self) -> Option<&str> {
        self.dialog().form.focused_button()
    }
}

impl Buttons for UploadForm {
    fn focused_button(&self) -> Option<&str> {
        UploadForm::focused_button(self)
    }
}

impl Buttons for RequestCard {
    fn focused_button(&self) -> Option<&str> {
        self.card.focused_button()
    }
}

/// The modal's name, for a failure's message.
fn kind_name(m: &Modal) -> &'static str {
    match m {
        Modal::Switcher { .. } => "the switcher",
        Modal::Conn(_) => "the connection form",
        Modal::Ssh(_) => "the SSH form",
        Modal::Script(_) => "the script form",
        Modal::Prompt(_) => "an engine question",
        Modal::Pin(_) => "the pin form",
        Modal::Confirm { .. } => "a confirmation",
        Modal::Safety { .. } => "a safety question",
        Modal::Info(_) => "an information dialog",
        Modal::History(_) => "the history",
        Modal::Path(_) => "the path prompt",
        Modal::Export(_) => "the export form",
        Modal::Card(_) => "an MCP request card",
        Modal::Range(_) => "the custom time range form",
        Modal::UploadPick(_) => "the upload's picker",
        Modal::Upload(_) => "the upload dialog",
        Modal::Rename { .. } => "a tab's name typed in place",
        Modal::TabFinder(_) => "the tab finder",
        Modal::StoreList(_) => "the list over a Query Store",
        Modal::LogsList(_) => "the connections to look for a query on",
        Modal::Commands(_) => "the palette of actions",
        Modal::Keys(_) => "the sheet of the keys",
        Modal::Settings(_) => "the settings",
        Modal::FindTarget(_) => "the list of Azure Monitor Logs targets",
    }
}

/// What the modal on top of the rig's app holds, if it is a `K`: for a closure given the rig.
pub fn top<K: ModalKind>(r: &Rig) -> Option<&K> {
    r.top::<K>()
}
