//! The application's keys (PLAN section 5, "Keys"): what a key press means before any widget
//! sees it. Keys that are not here go to the focused widget (the editor, the grid, the sidebar),
//! which handles editing, undo and moving itself. Popups and dialogs take their keys before
//! this map is asked.

use kvero_ui::widgets::KeyInput;
use kvero_ui::window::{Key, ModifiersState, NamedKey};

use crate::sidebar::View;

/// Where the keyboard focus is in the main window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Results,
    Sidebar,
    /// The cell viewer beside the results (a click into it).
    Viewer,
    /// The find bar over the editor (Ctrl+F).
    Find,
}

impl Focus {
    /// F6 order: editor, results, sidebar. The viewer counts as the results, the find bar as
    /// the editor.
    pub fn next(self, back: bool) -> Focus {
        let me = match self {
            Focus::Viewer => Focus::Results,
            Focus::Find => Focus::Editor,
            f => f,
        };
        match (me, back) {
            (Focus::Editor, false) | (Focus::Sidebar, true) => Focus::Results,
            (Focus::Results, false) | (Focus::Editor, true) => Focus::Sidebar,
            (Focus::Sidebar, false) | (Focus::Results, true) => Focus::Editor,
            (Focus::Viewer | Focus::Find, _) => unreachable!("mapped above"),
        }
    }
}

/// What a key asks the application to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// F1: every action, found by typing what it does, and with nothing typed the list of the
    /// keys.
    Commands,
    /// Shift+F1: every key at a glance, to read.
    Keys,
    /// Ctrl+,: the settings, as most programs have it.
    Settings,
    /// Ctrl+P / Ctrl+K: the connection switcher.
    Switcher,
    /// Ctrl+Enter: the selection, or the statement under the cursor.
    RunCurrent,
    /// Ctrl+Shift+Enter: the whole editor.
    RunAll,
    /// Esc: cancel the running query (popups closed themselves before).
    Escape,
    NewTab,
    CloseTab,
    /// Ctrl+Shift+T: the tab closed last, open again.
    ReopenTab,
    /// F2 outside the sidebar (where F2 edits the row): the name of the tab that shows, typed
    /// in place.
    RenameTab,
    /// Shift+F10 or the Menu key in the results: the menu of the tab that shows. In the sidebar
    /// they open the row's.
    TabMenu,
    /// Shift+F10 or the Menu key in the editor: its menu at the caret, whose last item leads to
    /// the tab's.
    EditorMenu,
    /// Ctrl+Shift+O: a tab found by typing its name, connection or file.
    FindTab,
    NextTab,
    PrevTab,
    /// Ctrl+Shift+PageUp / PageDown: the active tab one place left or right in the strip.
    MoveTab {
        right: bool,
    },
    /// Ctrl+1…8 the tab by number, Ctrl+9 the last one.
    Tab(usize),
    LastTab,
    /// Ctrl+Space: completion.
    Completion,
    /// Ctrl+R / Ctrl+Shift+R: history search, this connection's or every one's.
    History {
        all: bool,
    },
    /// Ctrl+O: open a `.sql` or `.kql` file.
    OpenFile,
    /// Ctrl+S: save the tab to its file; Ctrl+Shift+S (`as_new`) asks for a path first.
    SaveFile {
        as_new: bool,
    },
    /// F6 / Shift+F6.
    Focus {
        back: bool,
    },
    /// F3: the cell viewer, on or off.
    CellViewer,
    /// F4: the result that shows as a chart, or as its grid again.
    Chart,
    /// Shift+F4: the chart's kind menu (what fits, stacking, log y, More… for the rest).
    ChartMenu,
    /// Ctrl+F: find in the editor; in the results their filter.
    Find,
    /// F5: refresh the schema.
    RefreshSchema,
    /// Ctrl+E: export the result.
    Export,
    /// Ctrl+Shift+P: pin the result into Local.
    Pin,
    /// Ctrl+Shift+L: upload (PLAN-UPLOAD): from a Local tab its result to a server, into a server
    /// tab a pin or a Local tab's result. Not Ctrl+Shift+U, which IBus takes for Unicode input,
    /// nor Ctrl+Shift+E, its emoji picker.
    Upload,
    /// Ctrl+N: the form of a new connection.
    NewConnection,
    /// Ctrl+D in the connection list.
    DuplicateConnection,
    FontBigger,
    FontSmaller,
    FontReset,
    /// Ctrl+C in the results: the selection as TSV (Ctrl+Shift+C with the column names).
    Copy {
        headers: bool,
    },
    /// Ctrl+Shift+A: the card of the first request an MCP client waits on (PLAN-MCP section 6).
    McpRequests,
    /// Ctrl+Shift+D: the list of time ranges (dates) of a tab on Azure Monitor Logs
    /// (PLAN-APPINSIGHTS section 3). Not Ctrl+Shift+T, which reopens a closed tab as browsers do.
    TimeRange,
    /// Ctrl+Shift+Q: the ready queries over SQL Server's Query Store (PLAN-QUERY-STORE.md
    /// section 3).
    QueryStore,
    /// Ctrl+B: the sidebar folded away, or back (PLAN-AZURE-VIEW section 3), as in VS Code.
    ToggleSidebar,
    /// Ctrl+Shift+B: the Connections view; Ctrl+Shift+M: the Azure view ("Monitor"), each
    /// with the keyboard in the sidebar. Not VS Code's Ctrl+Shift+E, which IBus takes for its
    /// emoji picker.
    ShowView(View),
}

/// The action for `k` with the focus at `focus`, if the key is one of the application's.
pub fn action(k: &KeyInput, focus: Focus) -> Option<Action> {
    let m = k.mods;
    let (ctrl, shift, alt) = (m.control_key(), m.shift_key(), m.alt_key());
    if alt || m.super_key() {
        return None;
    }
    match &k.key {
        // In the connection list Ctrl+Enter opens the connection in a new tab: running the
        // editor's statement from there would run what nobody looks at.
        Key::Named(NamedKey::Enter) if ctrl && focus == Focus::Sidebar => None,
        Key::Named(NamedKey::Enter) if ctrl && shift => Some(Action::RunAll),
        Key::Named(NamedKey::Enter) if ctrl => Some(Action::RunCurrent),
        Key::Named(NamedKey::Escape) if !ctrl && !shift => Some(Action::Escape),
        Key::Named(NamedKey::Tab) if ctrl => Some(if shift { Action::PrevTab } else { Action::NextTab }),
        Key::Named(NamedKey::PageUp) if ctrl && shift => Some(Action::MoveTab { right: false }),
        Key::Named(NamedKey::PageDown) if ctrl && shift => Some(Action::MoveTab { right: true }),
        Key::Named(NamedKey::Space) if ctrl && !shift && focus == Focus::Editor => Some(Action::Completion),
        Key::Named(NamedKey::F6) if !ctrl => Some(Action::Focus { back: shift }),
        Key::Named(NamedKey::F2) if !ctrl && !shift && focus != Focus::Sidebar => Some(Action::RenameTab),
        Key::Named(NamedKey::F1) if !ctrl => Some(if shift { Action::Keys } else { Action::Commands }),
        Key::Named(NamedKey::F10 | NamedKey::ContextMenu) if k.asks_for_menu() && !ctrl => match focus {
            Focus::Sidebar => None,
            Focus::Editor => Some(Action::EditorMenu),
            Focus::Results | Focus::Viewer | Focus::Find => Some(Action::TabMenu),
        },
        Key::Named(NamedKey::F3) if !ctrl && !shift => Some(Action::CellViewer),
        Key::Named(NamedKey::F4) if !ctrl => Some(if shift { Action::ChartMenu } else { Action::Chart }),
        Key::Named(NamedKey::F5) if !ctrl && !shift => Some(Action::RefreshSchema),
        Key::Character(s) if ctrl => {
            let s = s.to_lowercase();
            match s.as_str() {
                "p" if shift => Some(Action::Pin),
                "l" if shift => Some(Action::Upload),
                "a" if shift => Some(Action::McpRequests),
                "p" | "k" => Some(Action::Switcher),
                "t" if shift => Some(Action::ReopenTab),
                "d" if shift => Some(Action::TimeRange),
                "q" if shift => Some(Action::QueryStore),
                "b" if shift => Some(Action::ShowView(View::Connections)),
                "m" if shift => Some(Action::ShowView(View::Azure)),
                "b" => Some(Action::ToggleSidebar),
                "t" => Some(Action::NewTab),
                "w" if !shift => Some(Action::CloseTab),
                "r" => Some(Action::History { all: shift }),
                "o" if shift => Some(Action::FindTab),
                "o" => Some(Action::OpenFile),
                "s" => Some(Action::SaveFile { as_new: shift }),
                "e" if !shift => Some(Action::Export),
                "f" if !shift && matches!(focus, Focus::Editor | Focus::Find | Focus::Results) => Some(Action::Find),
                "n" if !shift => Some(Action::NewConnection),
                "d" if !shift && focus == Focus::Sidebar => Some(Action::DuplicateConnection),
                "c" if focus == Focus::Results => Some(Action::Copy { headers: shift }),
                "=" | "+" => Some(Action::FontBigger),
                "-" | "_" => Some(Action::FontSmaller),
                "0" if !shift => Some(Action::FontReset),
                "," if !shift => Some(Action::Settings),
                "9" if !shift => Some(Action::LastTab),
                d if !shift && d.len() == 1 && ("1"..="8").contains(&d) => Some(Action::Tab(d.parse::<usize>().unwrap_or(1) - 1)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The key press that `text` names, as the menus and the palette of actions write their keys
/// ("Ctrl+Shift+P", "Space"); none for what is no one key ("Drag").
pub fn key_named(text: &str) -> Option<KeyInput> {
    let mut mods = ModifiersState::empty();
    let mut rest = text;
    for (name, m) in [("Ctrl+", ModifiersState::CONTROL), ("Shift+", ModifiersState::SHIFT), ("Alt+", ModifiersState::ALT)] {
        if let Some(after) = rest.strip_prefix(name) {
            mods |= m;
            rest = after;
        }
    }
    let key = match rest {
        "Enter" => Key::Named(NamedKey::Enter),
        "Esc" => Key::Named(NamedKey::Escape),
        "Space" => Key::Named(NamedKey::Space),
        "Tab" => Key::Named(NamedKey::Tab),
        "Left" => Key::Named(NamedKey::ArrowLeft),
        "Home" => Key::Named(NamedKey::Home),
        "End" => Key::Named(NamedKey::End),
        "PageUp" => Key::Named(NamedKey::PageUp),
        "PageDown" => Key::Named(NamedKey::PageDown),
        "Delete" => Key::Named(NamedKey::Delete),
        "F1" => Key::Named(NamedKey::F1),
        "F2" => Key::Named(NamedKey::F2),
        "F3" => Key::Named(NamedKey::F3),
        "F4" => Key::Named(NamedKey::F4),
        "F5" => Key::Named(NamedKey::F5),
        "F6" => Key::Named(NamedKey::F6),
        "F10" => Key::Named(NamedKey::F10),
        one if one.chars().count() == 1 => Key::Character(one.to_lowercase().into()),
        _ => return None,
    };
    Some(KeyInput { key, text: None, mods, repeat: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_ui::widgets::Input;
    use kvero_ui::window::ModifiersState as M;

    fn key(input: Input) -> KeyInput {
        match input {
            Input::Key(k) => k,
            _ => unreachable!(),
        }
    }

    /// The table of PLAN section 5, key by key.
    #[test]
    fn the_plan_table() {
        let ctrl = M::CONTROL;
        let cs = M::CONTROL | M::SHIFT;
        let e = Focus::Editor;
        let cases: Vec<(Input, Focus, Option<Action>)> = vec![
            (Input::chord("p", ctrl), e, Some(Action::Switcher)),
            (Input::chord("k", ctrl), e, Some(Action::Switcher)),
            (Input::named(NamedKey::Enter, ctrl), e, Some(Action::RunCurrent)),
            (Input::named(NamedKey::Enter, cs), e, Some(Action::RunAll)),
            // The connection list has Ctrl+Enter for itself (open in a new tab).
            (Input::named(NamedKey::Enter, ctrl), Focus::Sidebar, None),
            (Input::named(NamedKey::Enter, cs), Focus::Sidebar, None),
            (Input::named(NamedKey::Escape, M::empty()), e, Some(Action::Escape)),
            (Input::chord("t", ctrl), e, Some(Action::NewTab)),
            (Input::chord("w", ctrl), e, Some(Action::CloseTab)),
            (Input::named(NamedKey::Tab, ctrl), e, Some(Action::NextTab)),
            (Input::named(NamedKey::Tab, cs), e, Some(Action::PrevTab)),
            (Input::chord("1", ctrl), e, Some(Action::Tab(0))),
            (Input::chord("8", ctrl), e, Some(Action::Tab(7))),
            (Input::chord("9", ctrl), e, Some(Action::LastTab)),
            (Input::named(NamedKey::Space, ctrl), e, Some(Action::Completion)),
            (Input::chord("r", ctrl), e, Some(Action::History { all: false })),
            (Input::chord("R", cs), e, Some(Action::History { all: true })),
            (Input::named(NamedKey::F6, M::empty()), e, Some(Action::Focus { back: false })),
            (Input::named(NamedKey::F6, M::SHIFT), e, Some(Action::Focus { back: true })),
            (Input::named(NamedKey::F2, M::empty()), e, Some(Action::RenameTab)),
            (Input::named(NamedKey::F2, M::empty()), Focus::Results, Some(Action::RenameTab)),
            (Input::named(NamedKey::F1, M::empty()), e, Some(Action::Commands)),
            (Input::named(NamedKey::F1, M::empty()), Focus::Sidebar, Some(Action::Commands)),
            (Input::named(NamedKey::F1, M::empty()), Focus::Viewer, Some(Action::Commands)),
            (Input::named(NamedKey::F1, M::empty()), Focus::Find, Some(Action::Commands)),
            (Input::named(NamedKey::F1, M::SHIFT), e, Some(Action::Keys)),
            (Input::named(NamedKey::F1, M::SHIFT), Focus::Sidebar, Some(Action::Keys)),
            (Input::named(NamedKey::F1, ctrl), e, None),
            (Input::chord(",", ctrl), e, Some(Action::Settings)),
            (Input::chord(",", ctrl), Focus::Sidebar, Some(Action::Settings)),
            (Input::named(NamedKey::F10, M::SHIFT), e, Some(Action::EditorMenu)),
            (Input::named(NamedKey::ContextMenu, M::empty()), e, Some(Action::EditorMenu)),
            (Input::named(NamedKey::F10, M::SHIFT), Focus::Results, Some(Action::TabMenu)),
            (Input::named(NamedKey::ContextMenu, M::empty()), Focus::Results, Some(Action::TabMenu)),
            (Input::named(NamedKey::ContextMenu, M::empty()), Focus::Sidebar, None),
            (Input::named(NamedKey::F10, M::SHIFT), Focus::Sidebar, None),
            (Input::named(NamedKey::F10, M::empty()), e, None),
            (Input::chord("O", cs), e, Some(Action::FindTab)),
            (Input::chord("o", ctrl), e, Some(Action::OpenFile)),
            (Input::named(NamedKey::F2, M::empty()), Focus::Sidebar, None),
            (Input::named(NamedKey::F3, M::empty()), Focus::Results, Some(Action::CellViewer)),
            (Input::named(NamedKey::F4, M::empty()), Focus::Results, Some(Action::Chart)),
            (Input::named(NamedKey::F4, M::empty()), e, Some(Action::Chart)),
            (Input::named(NamedKey::F4, M::SHIFT), Focus::Results, Some(Action::ChartMenu)),
            (Input::named(NamedKey::F4, M::CONTROL), Focus::Results, None),
            (Input::named(NamedKey::F5, M::empty()), Focus::Sidebar, Some(Action::RefreshSchema)),
            (Input::chord("e", ctrl), e, Some(Action::Export)),
            (Input::chord("o", ctrl), e, Some(Action::OpenFile)),
            (Input::chord("s", ctrl), e, Some(Action::SaveFile { as_new: false })),
            (Input::chord("S", cs), e, Some(Action::SaveFile { as_new: true })),
            (Input::chord("P", cs), e, Some(Action::Pin)),
            (Input::chord("L", cs), e, Some(Action::Upload)),
            (Input::chord("L", cs), Focus::Results, Some(Action::Upload)),
            (Input::chord("l", ctrl), e, None),
            (Input::chord("T", cs), e, Some(Action::ReopenTab)),
            (Input::chord("T", cs), Focus::Sidebar, Some(Action::ReopenTab)),
            (Input::named(NamedKey::PageUp, cs), e, Some(Action::MoveTab { right: false })),
            (Input::named(NamedKey::PageDown, cs), Focus::Results, Some(Action::MoveTab { right: true })),
            // Without Shift, PageUp and PageDown are the focused widget's.
            (Input::named(NamedKey::PageUp, ctrl), e, None),
            (Input::chord("D", cs), e, Some(Action::TimeRange)),
            (Input::chord("D", cs), Focus::Results, Some(Action::TimeRange)),
            (Input::chord("D", cs), Focus::Sidebar, Some(Action::TimeRange)),
            (Input::chord("Q", cs), e, Some(Action::QueryStore)),
            (Input::chord("Q", cs), Focus::Sidebar, Some(Action::QueryStore)),
            (Input::chord("q", ctrl), e, None),
            (Input::chord("b", ctrl), e, Some(Action::ToggleSidebar)),
            (Input::chord("b", ctrl), Focus::Sidebar, Some(Action::ToggleSidebar)),
            (Input::chord("B", cs), Focus::Results, Some(Action::ShowView(View::Connections))),
            (Input::chord("M", cs), e, Some(Action::ShowView(View::Azure))),
            (Input::chord("m", ctrl), e, None),
            (Input::chord("n", ctrl), Focus::Sidebar, Some(Action::NewConnection)),
            (Input::chord("d", ctrl), Focus::Sidebar, Some(Action::DuplicateConnection)),
            // A new connection can be asked for from anywhere; Ctrl+D belongs to the connection
            // list only.
            (Input::chord("n", ctrl), e, Some(Action::NewConnection)),
            (Input::chord("n", ctrl), Focus::Results, Some(Action::NewConnection)),
            (Input::chord("n", ctrl), Focus::Find, Some(Action::NewConnection)),
            (Input::chord("N", cs), e, None),
            (Input::chord("d", ctrl), e, None),
            // Undo is the focused field's.
            (Input::chord("z", ctrl), e, None),
            (Input::chord("Z", cs), e, None),
            (Input::chord("=", ctrl), e, Some(Action::FontBigger)),
            (Input::chord("+", cs), e, Some(Action::FontBigger)),
            (Input::chord("-", ctrl), e, Some(Action::FontSmaller)),
            (Input::chord("0", ctrl), e, Some(Action::FontReset)),
            // Ctrl+C copies grid cells only in the results; in the editor the field copies text.
            (Input::chord("c", ctrl), Focus::Results, Some(Action::Copy { headers: false })),
            (Input::chord("C", cs), Focus::Results, Some(Action::Copy { headers: true })),
            (Input::chord("c", ctrl), e, None),
            (Input::chord("c", ctrl), Focus::Viewer, None),
            (Input::chord("f", ctrl), e, Some(Action::Find)),
            (Input::chord("f", ctrl), Focus::Find, Some(Action::Find)),
            (Input::chord("f", ctrl), Focus::Results, Some(Action::Find)),
            (Input::chord("f", ctrl), Focus::Viewer, None),
            (Input::named(NamedKey::F3, M::empty()), Focus::Viewer, Some(Action::CellViewer)),
            (Input::typed("a"), e, None),
            (Input::named(NamedKey::Enter, M::empty()), e, None),
        ];
        for (input, focus, want) in cases {
            let k = key(input.clone());
            assert_eq!(action(&k, focus), want, "{input:?} in {focus:?}");
        }
    }

    #[test]
    fn f6_cycles() {
        let mut f = Focus::Editor;
        let mut seen = Vec::new();
        for _ in 0..3 {
            f = f.next(false);
            seen.push(f);
        }
        assert_eq!(seen, [Focus::Results, Focus::Sidebar, Focus::Editor]);
        assert_eq!(Focus::Editor.next(true), Focus::Sidebar);
        assert_eq!(Focus::Viewer.next(false), Focus::Sidebar);
        assert_eq!(Focus::Find.next(false), Focus::Results);
    }
}
