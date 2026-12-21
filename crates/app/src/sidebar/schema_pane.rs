//! The schema pane under the sidebar's list: a section header that folds the pane, and under it
//! the tree of the active tab's connection, or why there is none yet. With the keys in the
//! pane, a folded pane's header takes them; a tree that is not loaded takes Enter to load it.

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{LINE_GAP, PANE_PAD, ROW_MARGIN, ROW_RADIUS};
use kvero_ui::text::Face;
use kvero_ui::widgets::dialog::wrap;
use kvero_ui::widgets::tree::{Children, Tree, TreeAction};
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};
use kvero_ui::window::{Key, NamedKey};

use super::paint::{Header, Level, NOTE_INDENT, header};
use super::{SideAction, Sidebar, section_h};

/// The schema pane's key among the folded headers.
const SCHEMA_KEY: &str = "schema";

/// The note that stands in for the tree, in logical pixels: the room over its first line, and
/// how far past its lines its band reaches (above and under) while the pane has the keys.
const NOTE_TOP: f32 = 6.0;
const NOTE_BAND_PAD: f32 = 4.0;

/// The schema pane's content, lent to the sidebar for a frame or an input. Until the tree's top
/// level is here, the pane says where it is.
pub struct SchemaPane<'a> {
    pub tree: &'a mut Tree,
    /// The connection's name.
    pub title: &'a str,
}

impl SchemaPane<'_> {
    /// The top level is here: the tree takes the input.
    pub(super) fn ready(&self) -> bool {
        matches!(self.tree.top(), Children::Loaded(_))
    }

    /// Not asked for yet, or asking failed: Enter or a click asks.
    fn loads(&self) -> bool {
        matches!(self.tree.top(), Children::Unloaded | Children::Failed(_))
    }
}

impl Sidebar {
    /// The schema pane's header as of the last draw.
    pub fn schema_header(&self) -> Rect {
        self.schema_head
    }

    pub fn schema_folded(&self) -> bool {
        self.folded.contains(SCHEMA_KEY)
    }

    /// Whether (x, y) is over the schema tree as last drawn (never while the pane is shut).
    pub fn over_tree(&self, x: f64, y: f64) -> bool {
        self.tree_rect.contains(x, y)
    }

    /// Folds the schema pane shut or opens it. A shut pane has no tree to hold the keys: they
    /// stay on its header.
    fn fold_schema(&mut self, shut: bool) {
        if shut {
            self.folded.insert(SCHEMA_KEY.to_string());
        } else {
            self.folded.remove(SCHEMA_KEY);
        }
    }

    pub(super) fn tree_reply(r: Reply<TreeAction>) -> Reply<SideAction> {
        match r {
            Reply::Action(a) => Reply::Action(SideAction::Tree(a)),
            other => other.forget(),
        }
    }

    /// Moves the keys to the tree, onto its first node if none is under the cursor.
    pub(super) fn focus_tree(&mut self, schema: Option<&mut SchemaPane>, now: std::time::Instant) {
        self.tree_focused = true;
        if let Some(s) = schema
            && s.tree.selected().is_none()
            && let Some(first) = s.tree.roots().first().map(|n| n.id)
        {
            s.tree.select(first, now);
        }
    }

    /// A key while the pane has the keys. Up goes back to the list from a folded pane's header,
    /// a tree that is not here, or the tree's first node; Enter and Right open a folded pane,
    /// Enter loads a tree that is not here, and the rest goes to the tree.
    pub(super) fn pane_key(&mut self, ui: &mut Ui, host: &mut dyn Host, k: &KeyInput, input: &Input, schema: Option<SchemaPane>) -> Reply<SideAction> {
        let up = k.key == Key::Named(NamedKey::ArrowUp);
        if self.schema_folded() {
            return match k.key {
                Key::Named(NamedKey::Enter | NamedKey::ArrowRight) => {
                    self.fold_schema(false);
                    Reply::Action(SideAction::Folded)
                }
                _ if up => {
                    self.tree_focused = false;
                    Reply::Redraw
                }
                _ => Reply::Ignored,
            };
        }
        let Some(s) = schema else { return Reply::Ignored };
        let selected = s.tree.selected();
        if up && (!s.ready() || selected.is_none() || selected == s.tree.roots().first().map(|n| n.id)) {
            self.tree_focused = false;
            return Reply::Redraw;
        }
        match k.key {
            _ if s.ready() => Sidebar::tree_reply(s.tree.handle(ui, host, input)),
            Key::Named(NamedKey::Enter) if s.loads() => Reply::Action(SideAction::LoadSchema),
            _ => Reply::Ignored,
        }
    }

    /// A click on the pane's header turns the pane over; the second of a double click is no
    /// second turn.
    pub(super) fn head_press(&mut self, clicks: u8) -> Reply<SideAction> {
        if clicks > 1 {
            return Reply::Handled;
        }
        self.fold_schema(!self.schema_folded());
        self.tree_focused = !self.schema_folded();
        Reply::Action(SideAction::Folded)
    }

    /// A press in the tree's part gives it the keys; on a tree that is not here, it loads.
    pub(super) fn tree_press(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, schema: Option<SchemaPane>) -> Reply<SideAction> {
        self.tree_focused = true;
        match schema {
            Some(s) if s.ready() => match s.tree.handle(ui, host, input) {
                Reply::Ignored => Reply::Redraw,
                r => Sidebar::tree_reply(r),
            },
            Some(s) if s.loads() => Reply::Action(SideAction::LoadSchema),
            _ => Reply::Redraw,
        }
    }

    /// The pane in `pane`: a header under a rule, then the tree or why it is empty.
    pub(super) fn draw_pane(&mut self, c: &mut Canvas, ui: &mut Ui, pane: Rect, schema: Option<SchemaPane>) {
        let t = ui.theme;
        c.narrow_clip(pane);
        c.fill(pane, t.bg);
        let head = Rect::new(pane.x, pane.y, pane.w, section_h(ui));
        self.schema_head = head;
        let folded = self.schema_folded();
        let head_lit = folded && self.focused && self.tree_focused;
        if head_lit {
            c.round_rect(head.inset(ui.px(ROW_MARGIN), 1), ROW_RADIUS * ui.scale, t.sel);
        } else if head.contains(self.pointer.0, self.pointer.1) {
            c.round_rect(head.inset(ui.px(ROW_MARGIN), 1), ROW_RADIUS * ui.scale, t.hover);
        }
        header(
            c,
            ui,
            head,
            Header {
                label: "Schema",
                folded,
                count: None,
                ink: if head_lit { t.fg } else { t.fg_muted },
                level: Level::Section { rule: true },
                icon: None,
                shared: 0,
            },
        );
        let tree_r = Rect::new(pane.x, head.bottom(), pane.w, (pane.bottom() - head.bottom()).max(0));
        self.tree_rect = if folded { Rect::default() } else { tree_r };
        let Some(s) = schema.filter(|_| !folded) else { return };
        let lit = self.focused && self.tree_focused;
        // The note's lines start where the sidebar's hints do, and keep a pane's padding at the
        // right.
        let width = tree_r.w - ui.px(NOTE_INDENT + PANE_PAD);
        let note = |c: &mut Canvas, ui: &mut Ui, lines: &[(String, u32)]| {
            let lh = ui.line_h(Face::Tiny) + ui.px(LINE_GAP);
            let mut y = tree_r.y + ui.px(NOTE_TOP);
            if lit {
                let band = Rect::new(
                    tree_r.x + ui.px(ROW_MARGIN),
                    tree_r.y + ui.px(NOTE_TOP - NOTE_BAND_PAD),
                    tree_r.w - ui.px(2.0 * ROW_MARGIN),
                    lines.len() as i32 * lh + ui.px(2.0 * NOTE_BAND_PAD),
                );
                c.round_rect(band, ROW_RADIUS * ui.scale, t.sel);
            }
            for (l, color) in lines {
                ui.text.draw(c, (tree_r.x + ui.px(NOTE_INDENT), y), l, Face::Tiny, *color, width);
                y += lh;
            }
        };
        match s.tree.top() {
            Children::Loaded(nodes) if nodes.is_empty() => note(c, ui, &[("Nothing here yet".to_string(), t.fg_faint)]),
            // The tree is told whether it has the keys as the focus moves (`AppState::reconcile_focus`).
            Children::Loaded(_) => s.tree.draw(c, ui, tree_r),
            Children::Unloaded | Children::None => {
                let lines: Vec<(String, u32)> =
                    wrap(ui.text, "Not loaded yet: a click or F5 loads it", Face::Tiny, width).into_iter().map(|l| (l, t.fg_faint)).collect();
                note(c, ui, &lines);
            }
            Children::Loading => note(c, ui, &[("Loading…".to_string(), t.fg_muted)]),
            Children::Failed(e) => {
                let mut lines: Vec<(String, u32)> = wrap(ui.text, e, Face::Tiny, width).into_iter().map(|l| (l, t.error)).collect();
                lines.push(("F5 tries again".to_string(), t.fg_faint));
                note(c, ui, &lines);
            }
        }
    }
}
