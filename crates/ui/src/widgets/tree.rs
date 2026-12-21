//! A tree with lazily loaded children: databases, schemas, tables, columns. The caller gives the
//! top nodes, or where they are while it has none ([`Tree::set_top`]); a node whose children are
//! not loaded yet asks for them when it is first expanded ([`TreeAction::Load`]) and shows a
//! "Loading…" row until the caller hands them over with [`Tree::set_children`] (or a failure
//! with [`Tree::set_failed`]).
//!
//! Keys: Up, Down, Page Up, Page Down, Home, End move; Right expands (or goes to the first
//! child), Left collapses (or goes to the parent); Enter activates. A click on the chevron
//! toggles, a click on a row selects it, a double click toggles a branch and activates a leaf.
//! A branch made with [`Node::activating`] (a table, whose children are its columns) is
//! activated by Enter and a double click like a leaf; the chevron and the arrows still toggle
//! it. A right click or the menu key asks for a context menu ([`TreeAction::Menu`]).

use super::list::{Look, RowPress, Rows};
use super::{Host, Input, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::metrics::{CHEVRON_BOX, GAP, ICON_SIZE, INDENT, MARK_GAP, PANE_PAD, ROW_MARGIN, SIDE_ROW};
use crate::text::Face;
use crate::window::{Key, MouseButton, NamedKey};
use std::time::Instant;

/// A node's children, as far as they are known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Children {
    /// A leaf.
    None,
    /// Not asked for yet.
    Unloaded,
    /// Asked for; not here yet.
    Loading,
    Loaded(Vec<Node>),
    /// Asking failed: the reason shows as a row.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// The caller's id for the node; unique in the tree.
    pub id: u64,
    pub label: String,
    /// Shown dim at the right (a column's type, a table's row count).
    pub detail: String,
    pub children: Children,
    pub expanded: bool,
    /// Enter and a double click activate it even though it has children.
    pub activates: bool,
    /// The icon before the label, in the label's colour.
    pub icon: Option<Icon>,
    /// Room for an icon is kept when there is none, so labels beside siblings with one line up
    /// (a column that is not a key).
    pub icon_slot: bool,
    /// A heading that groups its children (Tables, Views): its label quieter and smaller, its
    /// detail a count.
    pub heading: bool,
    /// Something is wrong with what it says: its icon in the error colour.
    pub warns: bool,
}

impl Node {
    pub fn leaf(id: u64, label: &str, detail: &str) -> Node {
        Node {
            id,
            label: label.into(),
            detail: detail.into(),
            children: Children::None,
            expanded: false,
            activates: false,
            icon: None,
            icon_slot: false,
            heading: false,
            warns: false,
        }
    }

    /// With a warning before the label: something is wrong with what it says.
    pub fn warning(mut self) -> Node {
        self.warns = true;
        self.with_icon(Icon::Warning)
    }

    /// With `icon` before the label.
    pub fn with_icon(mut self, icon: Icon) -> Node {
        self.icon = Some(icon);
        self
    }

    /// With room for an icon kept before the label, and `icon` in it if there is one.
    pub fn with_icon_slot(mut self, icon: Option<Icon>) -> Node {
        self.icon = icon;
        self.icon_slot = true;
        self
    }

    /// A heading over `children`, shown open: a kind of object and how many there are.
    pub fn heading(id: u64, label: &str, icon: Icon, children: Vec<Node>) -> Node {
        let detail = children.len().to_string();
        Node { children: Children::Loaded(children), expanded: true, heading: true, ..Node::leaf(id, label, &detail).with_icon(icon) }
    }

    /// Enter and a double click activate the node rather than toggle it.
    pub fn activating(mut self) -> Node {
        self.activates = true;
        self
    }

    /// A node whose children are loaded when it is first expanded.
    pub fn lazy(id: u64, label: &str, detail: &str) -> Node {
        Node { children: Children::Unloaded, ..Node::leaf(id, label, detail) }
    }

    pub fn branch(id: u64, label: &str, children: Vec<Node>) -> Node {
        Node { children: Children::Loaded(children), ..Node::leaf(id, label, "") }
    }

    /// Whether it shows a chevron: children loaded or still to come (an empty branch is a leaf).
    fn has_children(&self) -> bool {
        match &self.children {
            Children::None => false,
            Children::Loaded(v) => !v.is_empty(),
            Children::Unloaded | Children::Loading | Children::Failed(_) => true,
        }
    }
}

/// What the tree tells its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeAction {
    /// Node `id` was expanded and its children are wanted: answer with `set_children`.
    Load(u64),
    /// The cursor moved to node `id`.
    Select(u64),
    /// Enter or a double click on leaf `id` (or on an activating branch).
    Activate(u64),
    /// A right click or the menu key on node `id`: a context menu at this point.
    Menu(u64, (i32, i32)),
}

/// A row on screen: a node, or the placeholder under one whose children are on their way. A
/// node row knows where its node is: `index` among the children of the node on row `parent`
/// (or among the roots), so drawing finds it without searching the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Node { id: u64, depth: usize, parent: Option<usize>, index: usize },
    Note { depth: usize, text: String, error: bool, parent: usize },
}

/// What the cursor is on, named by node rather than by row, so that it can be found again
/// after the rows change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// The row of this node.
    Node(u64),
    /// The row under this node that stands for its children while they load or after loading
    /// them failed.
    Under(u64),
}

#[derive(Debug)]
pub struct Tree {
    /// The top level as a node's children are: its nodes once they are here, else whether they
    /// were asked for or could not be loaded. Without nodes the tree shows no rows; the caller
    /// says what the state means.
    top: Children,
    rows: Rows,
    flat: Vec<Row>,
    focused: bool,
}

/// A tree whose top level was not asked for yet.
impl Default for Tree {
    fn default() -> Tree {
        Tree { top: Children::Unloaded, rows: Rows::default(), flat: Vec::new(), focused: false }
    }
}

/// Node `id` among `nodes` and their loaded children, and its path: its index among `nodes`,
/// then among the children of each node on the way down, pushed onto `path`. This is the
/// tree's one search; [`find_mut`] goes down the path it leaves.
fn find<'a>(nodes: &'a [Node], id: u64, path: &mut Vec<usize>) -> Option<&'a Node> {
    for (i, n) in nodes.iter().enumerate() {
        path.push(i);
        if n.id == id {
            return Some(n);
        }
        if let Children::Loaded(kids) = &n.children
            && let Some(f) = find(kids, id, path)
        {
            return Some(f);
        }
        path.pop();
    }
    None
}

/// Node `id`, to change: [`find`] finds its path, and this follows it down.
fn find_mut(nodes: &mut [Node], id: u64) -> Option<&mut Node> {
    let mut path = Vec::new();
    find(nodes, id, &mut path)?;
    let (&last, down) = path.split_last()?;
    let mut level = nodes;
    for &i in down {
        let Children::Loaded(kids) = &mut level[i].children else { unreachable!("a path goes down through loaded children") };
        level = kids;
    }
    level.get_mut(last)
}

fn flatten(nodes: &[Node], depth: usize, parent: Option<usize>, out: &mut Vec<Row>) {
    for (index, n) in nodes.iter().enumerate() {
        let me = out.len();
        out.push(Row::Node { id: n.id, depth, parent, index });
        if !n.expanded {
            continue;
        }
        match &n.children {
            Children::Loaded(kids) => flatten(kids, depth + 1, Some(me), out),
            Children::Loading | Children::Unloaded => out.push(Row::Note { depth: depth + 1, text: "Loading…".into(), error: false, parent: me }),
            Children::Failed(why) => out.push(Row::Note { depth: depth + 1, text: why.clone(), error: true, parent: me }),
            Children::None => {}
        }
    }
}

impl Tree {
    pub fn new() -> Tree {
        Tree::default()
    }

    pub fn set_focused(&mut self, _host: &mut dyn Host, focused: bool) {
        self.focused = focused;
    }

    /// Replaces the top nodes; the cursor stays on its node if it is still there (see
    /// [`Tree::change_top`]).
    pub fn set_roots(&mut self, roots: Vec<Node>) {
        self.set_top(Children::Loaded(roots));
    }

    /// Replaces the top level: its nodes ([`Children::Loaded`]), or where they are while there
    /// are none ([`Children::Unloaded`], [`Children::Loading`], [`Children::Failed`]).
    pub fn set_top(&mut self, top: Children) {
        self.change_top(|t| *t = top);
    }

    /// The top level as far as it is known.
    pub fn top(&self) -> &Children {
        &self.top
    }

    /// The top nodes; none while they are not loaded.
    pub fn roots(&self) -> &[Node] {
        match &self.top {
            Children::Loaded(nodes) => nodes,
            _ => &[],
        }
    }

    /// Updates root details without rebuilding the tree or disturbing its selection: details
    /// are not part of the rows, so this is the one change that need not go through
    /// [`Tree::change`].
    pub fn update_root_details(&mut self, mut update: impl FnMut(u64, &mut String)) {
        if let Children::Loaded(nodes) = &mut self.top {
            for node in nodes {
                update(node.id, &mut node.detail);
            }
        }
    }

    pub fn node(&self, id: u64) -> Option<&Node> {
        find(self.roots(), id, &mut Vec::new())
    }

    /// The node on row `row`, found through the rows above it: a step per level, where
    /// [`Tree::node`] searches every loaded node.
    fn node_at(&self, row: usize) -> Option<&Node> {
        let Some(Row::Node { parent, index, .. }) = self.flat.get(row) else { return None };
        match parent {
            None => self.roots().get(*index),
            Some(p) => match &self.node_at(*p)?.children {
                Children::Loaded(kids) => kids.get(*index),
                _ => None,
            },
        }
    }

    /// The children of `id` arrived.
    pub fn set_children(&mut self, id: u64, kids: Vec<Node>) {
        self.change(|nodes| {
            if let Some(n) = find_mut(nodes, id) {
                n.children = Children::Loaded(kids);
            }
        });
    }

    /// Loading the children of `id` failed for `why`; expanding it again asks again.
    pub fn set_failed(&mut self, id: u64, why: &str) {
        self.change(|nodes| {
            if let Some(n) = find_mut(nodes, id) {
                n.children = Children::Failed(why.into());
            }
        });
    }

    /// Whether there are no nodes.
    pub fn is_empty(&self) -> bool {
        self.roots().is_empty()
    }

    /// The node under the cursor.
    pub fn selected(&self) -> Option<u64> {
        self.id_at(self.rows.cursor?)
    }

    /// The node drawn at (x, y) as of the last draw, for what the caller says about it on
    /// hover; `None` off the rows and on a note.
    pub fn node_id_at(&self, x: f64, y: f64) -> Option<u64> {
        self.id_at(self.rows.row_at(x, y)?)
    }

    /// The node on row `row`; `None` for a note.
    fn id_at(&self, row: usize) -> Option<u64> {
        match self.flat.get(row)? {
            Row::Node { id, .. } => Some(*id),
            Row::Note { .. } => None,
        }
    }

    /// The row of node `id`, if it shows.
    fn row_of(&self, id: u64) -> Option<usize> {
        self.flat.iter().position(|r| matches!(r, Row::Node { id: x, .. } if *x == id))
    }

    /// Puts the cursor on node `id` if it shows.
    pub fn select(&mut self, id: u64, now: Instant) {
        if let Some(i) = self.row_of(id) {
            self.rows.move_to(i as isize, now);
        }
    }

    /// The rows on screen in order, as (depth, label): for tests.
    pub fn shown(&self) -> Vec<(usize, String)> {
        self.flat
            .iter()
            .enumerate()
            .map(|(i, r)| match r {
                Row::Node { depth, .. } => (*depth, self.node_at(i).map_or(String::new(), |n| n.label.clone())),
                Row::Note { depth, text, .. } => (*depth, text.clone()),
            })
            .collect()
    }

    /// Changes the nodes with `f` (see [`Tree::change_top`]); without top nodes there are none
    /// to change.
    fn change<R>(&mut self, f: impl FnOnce(&mut Vec<Node>) -> R) -> R {
        self.change_top(|top| match top {
            Children::Loaded(nodes) => f(nodes),
            _ => f(&mut Vec::new()),
        })
    }

    /// Changes the top level with `f` and lays out the rows again. Every change to the nodes goes
    /// through here, so the cursor follows one rule: it stays on the row it was on, found again
    /// by its node ([`Mark`]). The row under a node is its note until the children come, then
    /// the first of them, or the node itself when it has none. Where that row is gone (its
    /// node went away), the cursor stays at the place it had, within the rows there are.
    fn change_top<R>(&mut self, f: impl FnOnce(&mut Children) -> R) -> R {
        let mark = self.mark();
        let out = f(&mut self.top);
        self.flat.clear();
        if let Children::Loaded(nodes) = &self.top {
            flatten(nodes, 0, None, &mut self.flat);
        }
        if let Some(i) = mark.and_then(|m| self.row_of_mark(m)) {
            self.rows.cursor = Some(i);
        }
        self.rows.set_count(self.flat.len());
        out
    }

    /// What the cursor is on.
    fn mark(&self) -> Option<Mark> {
        match self.flat.get(self.rows.cursor?)? {
            Row::Node { id, .. } => Some(Mark::Node(*id)),
            Row::Note { parent, .. } => self.id_at(*parent).map(Mark::Under),
        }
    }

    /// The row `mark` names in the rows as they are now.
    fn row_of_mark(&self, mark: Mark) -> Option<usize> {
        match mark {
            Mark::Node(id) => self.row_of(id),
            Mark::Under(id) => {
                let p = self.row_of(id)?;
                let under = match self.flat.get(p + 1) {
                    Some(Row::Node { parent, .. }) => *parent == Some(p),
                    Some(Row::Note { parent, .. }) => *parent == p,
                    None => false,
                };
                Some(if under { p + 1 } else { p })
            }
        }
    }

    /// Expands node `id`; its children are asked for when not loaded yet (the returned action).
    pub fn expand(&mut self, id: u64) -> Option<TreeAction> {
        self.change(|nodes| {
            let n = find_mut(nodes, id)?;
            if !n.has_children() || n.expanded {
                return None;
            }
            n.expanded = true;
            let load = matches!(n.children, Children::Unloaded | Children::Failed(_));
            if load {
                n.children = Children::Loading;
            }
            load.then_some(TreeAction::Load(id))
        })
    }

    pub fn collapse(&mut self, id: u64) {
        self.change(|nodes| {
            if let Some(n) = find_mut(nodes, id) {
                n.expanded = false;
            }
        });
    }

    fn toggle(&mut self, id: u64) -> Reply<TreeAction> {
        if self.node(id).is_some_and(|n| n.expanded) {
            self.collapse(id);
            Reply::Redraw
        } else {
            self.expand(id).map_or(Reply::Redraw, Reply::Action)
        }
    }

    /// A row: 24 at the default font, as the sidebar's.
    pub fn row_height(ui: &Ui) -> i32 {
        SIDE_ROW.height(ui)
    }

    /// Where the chevron of a row at `depth` starts: a pane's padding from its edge, an indent
    /// more a level.
    fn indent(ui: &Ui, depth: usize) -> i32 {
        ui.px(PANE_PAD) + depth as i32 * ui.px(INDENT)
    }

    /// The chevron's box in row `r` at `depth`; a leaf keeps it empty.
    fn chevron_box(ui: &Ui, r: Rect, depth: usize) -> Rect {
        Rect::new(r.x + Tree::indent(ui, depth), r.y, ui.px(CHEVRON_BOX), r.h)
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let row_h = Tree::row_height(ui);
        self.rows.layout(ui, r, row_h, self.flat.len());
        let t = ui.theme;
        let look = Look { focused: self.focused, inset: ROW_MARGIN, gap: true, marked: None };
        self.rows.draw_with(c, ui, look, |c, ui, i, rr, lit| {
            match &self.flat[i] {
                Row::Node { id, depth, .. } => {
                    let Some(n) = self.node_at(i).filter(|n| n.id == *id) else { return };
                    let cb = Tree::chevron_box(ui, rr, *depth);
                    if n.has_children() {
                        icons::draw(c, ui, Icon::Chevron(if n.expanded { Dir::Down } else { Dir::Right }), cb, t.fg_faint);
                    }
                    let mut x = cb.right() + ui.px(MARK_GAP);
                    // Icons carry the shape, the text's colour: brighter on the cursor's row.
                    let ink = if lit.focused { t.fg } else { t.fg_muted };
                    if let Some(icon) = n.icon {
                        icons::draw_in(c, ui, icon, rr, x, if n.warns { t.error } else { ink });
                    }
                    if n.icon.is_some() || n.icon_slot {
                        x += ui.px(ICON_SIZE + MARK_GAP);
                    }
                    let right = rr.right() - ui.px(PANE_PAD);
                    let (face, color) = if n.heading { (Face::Small, t.fg_muted) } else { (Face::Sans, t.fg) };
                    // The name comes first: the detail gets what the name leaves, and a third of
                    // the row at least, so a long index name is not cut for its columns.
                    let room = right - x;
                    let dw = if n.detail.is_empty() {
                        0
                    } else {
                        let label_w = ui.text.measure(&n.label, face).ceil() as i32;
                        let gap = ui.px(GAP);
                        (ui.text.measure(&n.detail, Face::MonoTiny).ceil() as i32).min((room - label_w - gap).max(room / 3))
                    };
                    let gap = if dw > 0 { ui.px(GAP) } else { 0 };
                    ui.text.draw(c, (x, ui.text_y(rr, face)), &n.label, face, color, right - x - dw - gap);
                    if dw > 0 {
                        ui.text.draw(c, (right - dw, ui.text_y(rr, Face::MonoTiny)), &n.detail, Face::MonoTiny, t.fg_faint, dw);
                    }
                }
                Row::Note { depth, text, error, .. } => {
                    let x = Tree::chevron_box(ui, rr, *depth).right() + ui.px(MARK_GAP);
                    ui.text.draw(
                        c,
                        (x, ui.text_y(rr, Face::Small)),
                        text,
                        Face::Small,
                        if *error { t.error } else { t.fg_muted },
                        rr.right() - x - ui.px(PANE_PAD),
                    );
                }
            }
        });
    }

    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<TreeAction> {
        let now = ui.now;
        let cur = self.rows.cursor.and_then(|c| self.flat.get(c).cloned());
        if let Input::Key(k) = input {
            match (&k.key, &cur) {
                (Key::Named(NamedKey::ArrowRight), Some(Row::Node { id, .. })) => {
                    let id = *id;
                    let n = self.node(id).expect("shown");
                    let has = n.has_children();
                    if n.expanded {
                        // Into the first child, if there is one to go to.
                        let next = self.rows.cursor.expect("on a row") + 1;
                        if matches!(self.flat.get(next), Some(Row::Node { parent: Some(p), .. }) if Some(*p) == self.rows.cursor) {
                            self.rows.move_to(next as isize, now);
                            return Reply::Action(TreeAction::Select(self.selected().expect("a node")));
                        }
                        return Reply::Handled;
                    }
                    return self.expand(id).map_or(Reply::changed(has), Reply::Action);
                }
                (Key::Named(NamedKey::ArrowLeft), Some(row)) => {
                    let (id, parent) = match row {
                        Row::Node { id, parent, .. } => (Some(*id), *parent),
                        Row::Note { parent, .. } => (None, Some(*parent)),
                    };
                    if let Some(id) = id.filter(|&id| self.node(id).is_some_and(|n| n.expanded)) {
                        self.collapse(id);
                        return Reply::Redraw;
                    }
                    if let Some(p) = parent {
                        self.rows.move_to(p as isize, now);
                        return Reply::Action(TreeAction::Select(self.selected().expect("a node")));
                    }
                    return Reply::Handled;
                }
                (Key::Named(NamedKey::Enter), Some(Row::Node { id, .. })) => {
                    let id = *id;
                    let toggles = self.node(id).is_some_and(|n| n.has_children() && !n.activates);
                    return if toggles { self.toggle(id) } else { Reply::Action(TreeAction::Activate(id)) };
                }
                (Key::Named(NamedKey::ContextMenu), Some(Row::Node { id, depth, .. })) => {
                    let rr = self.rows.row_rect(self.rows.cursor.expect("on a row"));
                    let x = Tree::chevron_box(ui, rr, *depth).right() + ui.px(16.0);
                    return Reply::Action(TreeAction::Menu(*id, (x, rr.bottom())));
                }
                _ => {}
            }
        }
        // A right click selects the row and asks for its menu.
        if let Input::Press { x, y, button: MouseButton::Right, .. } = input {
            return match self.rows.row_at(*x, *y).map(|i| (i, self.flat.get(i).cloned())) {
                Some((i, Some(Row::Node { id, .. }))) => {
                    self.rows.cursor = Some(i);
                    Reply::Action(TreeAction::Menu(id, (*x as i32, *y as i32)))
                }
                Some(_) => Reply::Handled,
                None => Reply::Ignored,
            };
        }
        // A press on a chevron toggles; a double click on a row toggles or activates.
        if let Input::Press { x, y, button, clicks, .. } = input {
            let press = self.rows.press(ui, *x, *y, *button, *clicks);
            if let RowPress::Row(i, n) = press
                && let Some(Row::Node { id, depth, .. }) = self.flat.get(i).cloned()
            {
                let on_chevron = Tree::chevron_box(ui, self.rows.row_rect(i), depth).contains(*x, *y);
                let branch = self.node(id).is_some_and(Node::has_children);
                let activates = self.node(id).is_some_and(|n| n.activates);
                if branch && (on_chevron || (n >= 2 && !activates)) {
                    return match self.toggle(id) {
                        Reply::Action(a) => Reply::Action(a),
                        _ => Reply::Action(TreeAction::Select(id)),
                    };
                }
                return Reply::Action(if n >= 2 { TreeAction::Activate(id) } else { TreeAction::Select(id) });
            }
            return match press {
                RowPress::Missed => Reply::Ignored,
                _ => Reply::Redraw,
            };
        }
        match self.rows.handle(ui, input) {
            None => Reply::Ignored,
            Some(Reply::Action(super::list::ListAction::Select(i))) => match self.flat.get(i) {
                Some(Row::Node { id, .. }) => Reply::Action(TreeAction::Select(*id)),
                _ => Reply::Redraw,
            },
            Some(Reply::Action(super::list::ListAction::Activate(_))) => Reply::Handled,
            Some(r) => r.forget(),
        }
    }

    pub fn animating(&self) -> bool {
        self.rows.animating()
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        self.rows.animate(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::widgets::MemoryHost;
    use crate::window::ModifiersState;

    /// The top level has a state of its own until its nodes are here: a new tree's is not asked
    /// for, and while it loads or after it failed there are no rows, so the cursor is on none.
    #[test]
    fn the_top_level_is_known_as_far_as_it_is() {
        let mut tree = Tree::new();
        assert_eq!(tree.top(), &Children::Unloaded);
        tree.set_top(Children::Loading);
        assert!(tree.roots().is_empty() && tree.shown().is_empty());
        tree.set_roots(vec![Node::lazy(1, "erp", "database")]);
        tree.select(1, Instant::now());
        assert_eq!((tree.roots().len(), tree.selected()), (1, Some(1)));
        tree.set_top(Children::Failed("refused".into()));
        assert_eq!(tree.top(), &Children::Failed("refused".into()));
        assert!(tree.shown().is_empty());
        assert_eq!(tree.selected(), None);
        assert_eq!(tree.expand(1), None, "no node to expand");
    }

    /// Expanding a lazy node asks for its children once and shows "Loading…" until they come;
    /// arrows walk, expand and collapse; a failure shows and is asked again.
    #[test]
    fn lazy_children_and_keys() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut tree = Tree::new();
        tree.set_roots(vec![Node::lazy(1, "erp", "database"), Node::lazy(2, "shop", "database")]);
        let mut buf = vec![0u32; 300 * 300];
        let mut c = Canvas::new(&mut buf, 300, 300);
        let r = Rect::new(0, 0, 300, 300);
        tree.draw(&mut c, &mut ui, r);
        let mut key = |tree: &mut Tree, ui: &mut Ui, k| tree.handle(ui, &mut host, &Input::named(k, ModifiersState::empty()));
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowDown), Reply::Action(TreeAction::Select(1)));
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowRight), Reply::Action(TreeAction::Load(1)));
        assert_eq!(tree.shown(), [(0, "erp".into()), (1, "Loading…".into()), (0, "shop".into())]);
        // Collapsed and expanded again while loading: not asked twice.
        key(&mut tree, &mut ui, NamedKey::ArrowLeft);
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowRight), Reply::Redraw);
        tree.set_children(1, vec![Node::lazy(10, "dbo", "schema"), Node::lazy(11, "sales", "schema")]);
        assert_eq!(tree.shown(), [(0, "erp".into()), (1, "dbo".into()), (1, "sales".into()), (0, "shop".into())]);
        // Each row finds its node by its place, as a search by id would.
        tree.expand(11);
        tree.set_children(11, vec![Node::leaf(110, "invoices", "table"), Node::leaf(111, "lines", "table")]);
        for (i, row) in tree.flat.iter().enumerate() {
            if let Row::Node { id, .. } = row {
                assert_eq!(tree.node_at(i).map(|n| n.id), Some(*id), "row {i}");
            }
        }
        tree.collapse(11);
        assert_eq!(tree.selected(), Some(1), "the cursor stays on its node");
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowRight), Reply::Action(TreeAction::Select(10)), "into the first child");
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowLeft), Reply::Action(TreeAction::Select(1)), "back to the parent");
        key(&mut tree, &mut ui, NamedKey::ArrowLeft);
        assert_eq!(tree.shown().len(), 2);
        // A failure shows as a row; expanding again asks again.
        tree.select(2, ui.now);
        assert_eq!(key(&mut tree, &mut ui, NamedKey::Enter), Reply::Action(TreeAction::Load(2)));
        tree.set_failed(2, "permission denied");
        assert_eq!(tree.shown()[2], (1, "permission denied".into()));
        key(&mut tree, &mut ui, NamedKey::ArrowLeft);
        assert_eq!(key(&mut tree, &mut ui, NamedKey::ArrowRight), Reply::Action(TreeAction::Load(2)));
        // A click on a chevron toggles; a double click on a leaf activates it.
        tree.set_children(2, vec![Node::leaf(20, "orders", "table")]);
        tree.draw(&mut c, &mut ui, r);
        let row = tree.rows.row_rect(0);
        let (x, y) = ((row.x + Tree::indent(&ui, 0) + 8) as f64, (row.y + row.h / 2) as f64);
        tree.handle(&mut ui, &mut host, &Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
        assert_eq!(tree.shown()[1], (1, "dbo".into()));
        let leaf = tree.shown().iter().position(|(_, l)| l == "orders").unwrap();
        let row = tree.rows.row_rect(leaf);
        let (x, y) = ((row.x + 120) as f64, (row.y + row.h / 2) as f64);
        let r2 = tree.handle(&mut ui, &mut host, &Input::Press { x, y, button: MouseButton::Left, clicks: 2, mods: ModifiersState::empty() });
        assert_eq!(r2, Reply::Action(TreeAction::Activate(20)));
        // The node under the pointer, for its tooltip; none past the rows.
        assert_eq!((tree.node_id_at(x, y), tree.node_id_at(x, 299.0)), (Some(20), None));
        // An activating branch: Enter and a double click activate, Right still expands; a right
        // click asks for the menu.
        tree.set_roots(vec![Node::lazy(30, "orders", "table").activating()]);
        tree.draw(&mut c, &mut ui, r);
        tree.select(30, ui.now);
        let enter = tree.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::empty()));
        assert_eq!(enter, Reply::Action(TreeAction::Activate(30)));
        let right = tree.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowRight, ModifiersState::empty()));
        assert_eq!(right, Reply::Action(TreeAction::Load(30)));
        let row = tree.rows.row_rect(0);
        let (x, y) = ((row.x + 120) as f64, (row.y + row.h / 2) as f64);
        let r3 = tree.handle(&mut ui, &mut host, &Input::Press { x, y, button: MouseButton::Left, clicks: 2, mods: ModifiersState::empty() });
        assert_eq!(r3, Reply::Action(TreeAction::Activate(30)));
        let r4 = tree.handle(&mut ui, &mut host, &Input::Press { x, y, button: MouseButton::Right, clicks: 1, mods: ModifiersState::empty() });
        assert_eq!(r4, Reply::Action(TreeAction::Menu(30, (x as i32, y as i32))));
    }

    /// The cursor on the "Loading…" row under a node stays on that row while rows above it come
    /// and go, moves to the first child when the children arrive, and to the node itself when
    /// it turns out to have none. Two loads are often under way at once (F5 opens again what
    /// was open), and the one above may answer first.
    #[test]
    fn the_cursor_on_a_loading_row_stays_under_its_node() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut tree = Tree::new();
        tree.set_roots(vec![Node::lazy(1, "erp", "database"), Node::lazy(2, "shop", "database"), Node::lazy(3, "hr", "database"), Node::leaf(4, "ops", "")]);
        let mut buf = vec![0u32; 300 * 300];
        let mut c = Canvas::new(&mut buf, 300, 300);
        tree.draw(&mut c, &mut ui, Rect::new(0, 0, 300, 300));
        let mut key = |tree: &mut Tree, ui: &mut Ui, k| tree.handle(ui, &mut host, &Input::named(k, ModifiersState::empty()));
        assert_eq!(tree.expand(1), Some(TreeAction::Load(1)));
        assert_eq!(tree.expand(2), Some(TreeAction::Load(2)));
        tree.select(2, ui.now);
        key(&mut tree, &mut ui, NamedKey::ArrowDown);
        assert_eq!((tree.rows.cursor, tree.selected()), (Some(3), None), "on shop's Loading… row");
        // erp's children come first: the rows above move, the cursor stays under shop.
        tree.set_children(1, vec![Node::leaf(10, "dbo", "schema"), Node::leaf(11, "sales", "schema")]);
        assert_eq!(tree.shown()[4], (1, "Loading…".into()));
        assert_eq!((tree.rows.cursor, tree.selected()), (Some(4), None), "still on shop's Loading… row");
        tree.collapse(1);
        assert_eq!((tree.rows.cursor, tree.selected()), (Some(2), None), "still on shop's Loading… row");
        // shop's children replace the row: the cursor is on the first of them.
        tree.set_children(2, vec![Node::leaf(20, "orders", "table"), Node::leaf(21, "lines", "table")]);
        assert_eq!(tree.selected(), Some(20));
        // A failure replaces the row the same way.
        tree.expand(3);
        tree.select(3, ui.now);
        key(&mut tree, &mut ui, NamedKey::ArrowDown);
        tree.set_failed(3, "permission denied");
        assert_eq!((tree.rows.cursor, tree.selected()), (Some(5), None), "on hr's failure");
        // Expanded again and found empty: the cursor goes up to hr, which is now a leaf.
        tree.collapse(3);
        tree.expand(3);
        tree.select(3, ui.now);
        key(&mut tree, &mut ui, NamedKey::ArrowDown);
        tree.set_children(3, Vec::new());
        assert_eq!(tree.selected(), Some(3), "on hr");
    }
}
