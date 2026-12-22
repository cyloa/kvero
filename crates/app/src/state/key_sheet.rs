//! Every key at a glance (Shift+F1, and the keyboard in the activity bar): the lines of the
//! palette of actions that have a key ([`super::commands::lines`]), in a sheet that is there to
//! be read ([`KeySheet`]). What the palette has a key for is in it without being said again
//! here, so the two cannot come to differ; a test holds what is said here to what the palette
//! lists.
//!
//! Three things differ, as the sheet is about the keys and not about what can be done now: the
//! keys of a Query Store page are in it whatever tab shows, and so are those of the starter
//! queries, as one line; and the keys that work alike in every list and form, which are no
//! actions, have a group.

use kvero_ui::widgets::key_sheet::{KeySheet, SheetGroup, SheetRow};
use kvero_ui::widgets::{Host, Input, KeyInput};
use kvero_ui::window::{Key, ModifiersState, NamedKey};

use super::commands::{EDITOR, THIS_LIST, lines, page_lines};
use super::{AppState, Modal};

/// Lines of the palette with the keys the sheet shows for them, where one key does not say it:
/// a second one does the same, or the line is about the palette itself.
const KEYS: [(&str, &[&str]); 5] = [
    ("Switch the connection…", &["Ctrl+P", "Ctrl+K"]),
    ("Redo", &["Ctrl+Shift+Z", "Ctrl+Y"]),
    ("Open the editor's menu", &["Shift+F10", "Menu"]),
    ("Open the tab's menu", &["Shift+F10", "Menu"]),
    ("Go to a table or a view", &["F1"]),
];

/// What the palette calls "this list", as the sheet has to call it.
const THE_PALETTE: &str = "Search all actions";

/// The keys of the find bar and of every list and form: they are the widgets' own.
const EVERYWHERE: (&str, [(&str, &str, &str); 7]) = (
    "Find bar, lists and forms",
    [
        ("Next match in the find bar", "Enter", "search"),
        ("Previous match in the find bar", "Shift+Enter", "search previous"),
        ("Open the selected item in a new tab", "Ctrl+Enter", "switcher history connection"),
        ("Complete a file path", "Tab", "file folder"),
        ("Browse for a file", "Ctrl+O", "path dialog choose"),
        ("Press a form's main button", "Ctrl+Enter", "save ok connect"),
        ("Close a list or a form", "Esc", "cancel dismiss"),
    ],
);

/// The sheet's groups for what `s` shows.
fn groups(s: &AppState) -> Vec<SheetGroup> {
    let mut lines = lines(s);
    // On a page its keys are first; elsewhere, after all the others.
    let mut out: Vec<SheetGroup> = Vec::new();
    if s.tabs.active().page().is_none() {
        lines.extend(page_lines());
    }
    for l in lines.iter().filter(|l| l.has_key() && !l.is_starter()) {
        let keys = KEYS.iter().find(|(text, _)| *text == l.text).map(|(_, keys)| keys.iter().map(|k| k.to_string()).collect());
        let text = if l.text == THIS_LIST { THE_PALETTE } else { l.text.trim_end_matches('…') };
        let row = SheetRow { text: text.into(), keys: keys.unwrap_or_else(|| vec![l.key.clone()]), also: l.also.into() };
        match out.iter_mut().find(|g| g.title == l.group) {
            Some(g) => g.rows.push(row),
            None => out.push(SheetGroup { title: l.group.into(), rows: vec![row] }),
        }
    }
    let (title, rows) = EVERYWHERE;
    let rows = rows.into_iter().filter(|(_, key, _)| *key != "Ctrl+O" || s.can_browse());
    let rows = rows.map(|(text, key, also)| SheetRow { text: text.into(), keys: vec![key.into()], also: also.into() }).collect();
    let everywhere = SheetGroup { title: title.into(), rows };
    if let Some(i) = out.iter().position(|g| g.title == EDITOR) {
        // How many there are differs by what the tab is on.
        out[i].rows.push(SheetRow {
            text: "Insert a starter query (Azure Monitor Logs)".into(),
            keys: vec!["Alt+1 …".into()],
            also: "template example sample snippet kql".into(),
        });
        out.insert(i + 1, everywhere);
    }
    out
}

/// Whether `k` is the key that opens the sheet, and closes it.
pub(super) fn is_the_key(k: &KeyInput) -> bool {
    k.key == Key::Named(NamedKey::F1) && k.mods == ModifiersState::SHIFT
}

/// Which of the two lists of the keys `input` asks for while the other shows: the palette's key
/// over the sheet and the sheet's over the palette put the one in the other's place.
pub(super) fn is_other_key(top: &Modal, input: &Input) -> bool {
    let Input::Key(k) = input else { return false };
    match top {
        Modal::Commands(_) => is_the_key(k),
        Modal::Keys(_) => super::commands::is_the_key(k),
        _ => false,
    }
}

impl AppState {
    /// Shift+F1: every key at a glance, over the window.
    pub(super) fn open_key_sheet(&mut self, host: &mut dyn Host) {
        let mut sheet = KeySheet::new("Keyboard shortcuts", groups(self), "Find a shortcut…");
        sheet.set_footer(&[("Esc", "close"), ("F1", "search all actions")]);
        self.push_modal(host, Modal::Keys(Box::new(sheet)));
    }

    /// The palette in the place of the sheet, or the sheet in the palette's.
    pub(super) fn swap_key_lists(&mut self, host: &mut dyn Host) {
        match self.pop_modal(host) {
            Some(Modal::Keys(_)) => self.open_commands(host),
            Some(Modal::Commands(_)) => self.open_key_sheet(host),
            _ => {}
        }
    }
}
