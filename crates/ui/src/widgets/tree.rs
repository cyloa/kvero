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
//! it. A right click, the Menu key or Shift+F10 asks for a context menu ([`TreeAction::Menu`]).
//!
//! A filter ([`Tree::set_filter`]) leaves the nodes some words find, under the nodes that hold
//! them. Its rows are opened and folded on their own: without it the tree is as it was, but
//! opened down to the row under the cursor, which stays there.

use super::list::{Look, RowPress, Rows};
use super::{Host, Input, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::metrics::{CHEVRON_BOX, GAP, ICON_SIZE, INDENT, MARK_GAP, PANE_PAD, ROW_MARGIN, SIDE_ROW};
use crate::text::Face;
use crate::window::{Key, MouseButton, NamedKey};
use std::borrow::Cow;
use std::time::Instant;

mod filter;

use filter::Filter;
pub use filter::Search;

/// Under this width a row gives its name the room: its padding and the indent of a level are
/// [`NARROW_PAD`], and it has no icon and no detail, which its tooltip tells.
const NARROW: f32 = 140.0;
const NARROW_PAD: f32 = 4.0;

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
    /// How a filter takes it.
    pub search: Search,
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
            search: Search::Name,
        }
    }

    /// With a warning before the label: something is wrong with what it says.
    pub fn warning(mut self) -> Node {
        self.warns = true;
        self.with_icon(Icon::Warning)
    }

    /// A filter takes it as `search` says.
    pub fn searched(mut self, search: Search) -> Node {
        self.search = search;
        self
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
        let node = Node::leaf(id, label, &detail).with_icon(icon).searched(Search::Skip);
        Node { children: Children::Loaded(children), expanded: true, heading: true, ..node }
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
    /// A right click, the Menu key or Shift+F10 on node `id`: a context menu at this point.
    Menu(u64, (i32, i32)),
}

/// A row on screen: a node, or the placeholder under one whose children are on their way. A
/// node row knows where its node is: `index` among the children of the node on row `parent`
/// (or among the roots), so drawing finds it without searching the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Node {
        id: u64,
        depth: usize,
        parent: Option<usize>,
        index: usize,
        /// The rows after it are under it: its own `expanded`, or as the filter has it.
        open: bool,
        /// How many of its children the filter leaves.
        kept: Option<usize>,
    },
    Note {
        depth: usize,
        text: String,
        error: bool,
        parent: usize,
    },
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

impl Mark {
    fn id(self) -> u64 {
        match self {
            Mark::Node(id) | Mark::Under(id) => id,
        }
    }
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
    /// The rows whose text the last draw had to cut, for their tooltip ([`Tree::cut_at`]).
    cut: Vec<usize>,
    filter: Filter,
}

/// A tree whose top level was not asked for yet.
impl Default for Tree {
    fn default() -> Tree {
        Tree { top: Children::Unloaded, rows: Rows::default(), flat: Vec::new(), focused: false, cut: Vec::new(), filter: Filter::default() }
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

/// Node `n` waits for its children from now on, unless they are here or on their way: the
/// action that asks for them.
fn ask(n: &mut Node) -> Option<TreeAction> {
    if !matches!(n.children, Children::Unloaded | Children::Failed(_)) {
        return None;
    }
    n.children = Children::Loading;
    Some(TreeAction::Load(n.id))
}

/// Opens every node over `id`, so that it has a row in the whole tree.
fn unfold_over(nodes: &mut [Node], id: u64) {
    let mut path = Vec::new();
    if find(nodes, id, &mut path).is_none() {
        return;
    }
    path.pop();
    let mut level = nodes;
    for i in path {
        level[i].expanded = true;
        let Children::Loaded(kids) = &mut level[i].children else { unreachable!("a path goes down through loaded children") };
        level = kids;
    }
}

/// The rows of `nodes` and of what is under those that `opens` says are open.
fn flatten(nodes: &[Node], depth: usize, parent: Option<usize>, opens: &dyn Fn(&Node) -> bool, out: &mut Vec<Row>) {
    for (index, n) in nodes.iter().enumerate() {
        let me = out.len();
        let open = opens(n);
        out.push(Row::Node { id: n.id, depth, parent, index, open, kept: None });
        if open {
            flatten_under(n, depth, me, opens, out);
        }
    }
}

/// The rows under `n`, which is on row `me` at `depth`.
fn flatten_under(n: &Node, depth: usize, me: usize, opens: &dyn Fn(&Node) -> bool, out: &mut Vec<Row>) {
    match &n.children {
        Children::Loaded(kids) => flatten(kids, depth + 1, Some(me), opens, out),
        Children::Loading | Children::Unloaded => out.push(Row::Note { depth: depth + 1, text: "Loading…".into(), error: false, parent: me }),
        Children::Failed(why) => out.push(Row::Note { depth: depth + 1, text: why.clone(), error: true, parent: me }),
        Children::None => {}
    }
}

/// What a row says at its right: the node's detail, and for a heading the filter took some
/// nodes from, how many of how many are left.
fn detail_of(n: &Node, kept: Option<usize>) -> Cow<'_, str> {
    match (kept, &n.children) {
        (Some(k), Children::Loaded(kids)) if n.heading && k < kids.len() => format!("{k} of {}", kids.len()).into(),
        _ => n.detail.as_str().into(),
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

    /// The filter's text as typed; empty while there is none.
    pub fn filter(&self) -> &str {
        &self.filter.text
    }

    /// Whether the filter picks what shows; one of spaces alone does not.
    pub fn filtering(&self) -> bool {
        self.filter.on()
    }

    /// Whether the filter looked at a table, say, whose parts are not loaded: they were not
    /// searched.
    pub fn parts_unread(&self) -> bool {
        self.filtering() && self.filter.parts_unread
    }

    /// Filters by `text`, and puts the cursor on the best of what it finds. An empty one ends
    /// the filter: the cursor stays on its node, which the nodes over it open for; where the
    /// filter found nothing it goes back to where it was before.
    pub fn set_filter(&mut self, text: &str) {
        let (was, at) = (self.filtering(), self.mark());
        let before = if was { self.filter.before } else { at };
        self.filter = Filter::new(text, before);
        if self.filtering() {
            self.rows.scroll_top();
            self.change_top(|_| {});
        } else if was {
            self.end_filter(at);
            self.filter.text = text.to_string();
        }
    }

    /// The whole tree shows again, opened down to what `at` names if it is there, with the cursor
    /// on it.
    fn end_filter(&mut self, at: Option<Mark>) {
        let before = std::mem::take(&mut self.filter).before;
        // The row under a node that loads is gone with the filter: the node stands for it.
        let at = at.map(|m| Mark::Node(m.id())).filter(|m| self.node(m.id()).is_some());
        if let (Some(m), Children::Loaded(nodes)) = (at, &mut self.top) {
            unfold_over(nodes, m.id());
        }
        self.rows.cursor = None;
        self.change_top(|_| {});
        if let Some(i) = at.or(before).and_then(|m| self.row_of_mark(m)) {
            self.rows.put(i);
        }
    }

    /// Shows node `id` and puts the cursor on it, the nodes over it opened. A filter that hides
    /// it ends. Whether the node is here.
    pub fn show(&mut self, id: u64) -> bool {
        if self.node(id).is_none() {
            return false;
        }
        match self.row_of(id) {
            Some(i) => {
                self.filter.seek = false;
                self.rows.put(i);
            }
            None => self.end_filter(Some(Mark::Node(id))),
        }
        true
    }

    /// Scrolls so that what is under node `id` shows with it, as far as it fits, if the cursor is
    /// on that node still.
    pub fn show_under(&mut self, id: u64) {
        let depth = |r: &Row| match r {
            Row::Node { depth, .. } | Row::Note { depth, .. } => *depth,
        };
        if let Some(i) = self.row_of(id).filter(|_| self.selected() == Some(id)) {
            let under = self.flat[i + 1..].iter().take_while(|r| depth(r) > depth(&self.flat[i])).count();
            self.rows.put_with(i, under);
        }
    }

    /// The nodes the user opened or folded among what the filter found, for the caller to turn
    /// them again after it made them anew ([`Tree::expand`], [`Tree::collapse`]).
    pub fn take_turned(&mut self) -> Vec<(u64, bool)> {
        std::mem::take(&mut self.filter.turned).into_iter().collect()
    }

    /// The node on the first row.
    pub fn first(&self) -> Option<u64> {
        self.id_at(0)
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

    /// What the row at (x, y) says in full where the last draw had to cut it: a node's label and
    /// its detail, or why its children could not be loaded.
    pub fn cut_at(&self, x: f64, y: f64) -> Option<String> {
        let row = self.rows.row_at(x, y).filter(|i| self.cut.contains(i))?;
        match self.flat.get(row)? {
            Row::Node { kept, .. } => {
                let n = self.node_at(row)?;
                let detail = detail_of(n, *kept);
                Some(if detail.is_empty() { n.label.clone() } else { format!("{}\n{detail}", n.label) })
            }
            Row::Note { text, .. } => Some(text.clone()),
        }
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
    /// node went away), the cursor stays at the place it had, within the rows there are. A filter
    /// just typed has it on the best of what it finds.
    fn change_top<R>(&mut self, f: impl FnOnce(&mut Children) -> R) -> R {
        let mark = self.mark();
        let out = f(&mut self.top);
        self.flat.clear();
        let mut best = None;
        if let Children::Loaded(nodes) = &self.top {
            if self.filter.on() {
                best = self.filter.rows(nodes, &mut self.flat).filter(|_| self.filter.seek);
            } else {
                flatten(nodes, 0, None, &|n| n.expanded, &mut self.flat);
            }
        }
        if let Some(i) = mark.and_then(|m| self.row_of_mark(m)) {
            self.rows.cursor = Some(i);
        }
        self.rows.set_count(self.flat.len());
        if let Some(i) = best.and_then(|id| self.row_of(id)) {
            self.rows.put(i);
        }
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

    /// Expands node `id` as it shows; its children are asked for when not loaded yet (the
    /// returned action). While a filter shows what it found, it is open there only.
    pub fn expand(&mut self, id: u64) -> Option<TreeAction> {
        if !self.filtering() {
            return self.unfold(id);
        }
        if self.is_open(id) || !self.node(id)?.has_children() {
            return None;
        }
        self.filter.turned.insert(id, true);
        self.change(|nodes| ask(find_mut(nodes, id)?))
    }

    /// Expands node `id` in the whole tree, as [`Tree::expand`] without a filter, also while one
    /// shows something else.
    pub fn unfold(&mut self, id: u64) -> Option<TreeAction> {
        self.change(|nodes| {
            let n = find_mut(nodes, id)?;
            if !n.has_children() || n.expanded {
                return None;
            }
            n.expanded = true;
            ask(n)
        })
    }

    /// The caller loads the children of the nodes `ids` though nobody expanded them.
    pub fn set_loading(&mut self, ids: &[u64]) {
        self.change(|nodes| {
            for &id in ids {
                find_mut(nodes, id).and_then(ask);
            }
        });
    }

    /// Folds node `id` as it shows ([`Tree::expand`]).
    pub fn collapse(&mut self, id: u64) {
        let filtering = self.filtering();
        if filtering {
            self.filter.turned.insert(id, false);
        }
        self.change(|nodes| {
            if let Some(n) = find_mut(nodes, id).filter(|_| !filtering) {
                n.expanded = false;
            }
        });
    }

    /// Whether what is under node `id` shows.
    fn is_open(&self, id: u64) -> bool {
        self.flat.iter().any(|r| matches!(r, Row::Node { id: x, open: true, .. } if *x == id))
    }

    fn toggle(&mut self, id: u64) -> Reply<TreeAction> {
        if self.is_open(id) {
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

    /// Whether a row `w` wide is so narrow that all but its name has to give way ([`NARROW`]).
    fn narrow(ui: &Ui, w: i32) -> bool {
        w < ui.px(NARROW)
    }

    /// Where the chevron of a row `w` wide at `depth` starts: a pane's padding from its edge, an
    /// indent more a level.
    fn indent(ui: &Ui, w: i32, depth: usize) -> i32 {
        let (pad, step) = if Tree::narrow(ui, w) { (NARROW_PAD, NARROW_PAD) } else { (PANE_PAD, INDENT) };
        ui.px(pad) + depth as i32 * ui.px(step)
    }

    /// The chevron's box in row `r` at `depth`; a leaf keeps it empty.
    fn chevron_box(ui: &Ui, r: Rect, depth: usize) -> Rect {
        Rect::new(r.x + Tree::indent(ui, r.w, depth), r.y, ui.px(CHEVRON_BOX), r.h)
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let row_h = Tree::row_height(ui);
        self.rows.layout(ui, r, row_h, self.flat.len());
        let t = ui.theme;
        let look = Look { focused: self.focused, inset: ROW_MARGIN, gap: true, marked: None };
        let mut cut = Vec::new();
        self.rows.draw_with(c, ui, look, |c, ui, i, rr, lit| {
            let ink = lit.ink(t);
            match &self.flat[i] {
                Row::Node { id, depth, open, kept, .. } => {
                    let Some(n) = self.node_at(i).filter(|n| n.id == *id) else { return };
                    let detail = detail_of(n, *kept);
                    let cb = Tree::chevron_box(ui, rr, *depth);
                    if n.has_children() {
                        icons::draw(c, ui, Icon::Chevron(if *open { Dir::Down } else { Dir::Right }), cb, ink.faint);
                    }
                    let mut x = cb.right() + ui.px(MARK_GAP);
                    // Icons carry the shape, the text's colour: brighter on the cursor's row.
                    let mark = if lit.focused { ink.fg } else { ink.muted };
                    let narrow = Tree::narrow(ui, rr.w);
                    if let Some(icon) = n.icon.filter(|_| !narrow) {
                        icons::draw_in(c, ui, icon, rr, x, if n.warns { ink.error } else { mark });
                    }
                    if (n.icon.is_some() || n.icon_slot) && !narrow {
                        x += ui.px(ICON_SIZE + MARK_GAP);
                    }
                    let right = rr.right() - ui.px(if narrow { NARROW_PAD } else { PANE_PAD });
                    let (face, color) = if n.heading { (Face::Small, ink.muted) } else { (Face::Sans, ink.fg) };
                    // The name comes first: the detail gets what the name leaves, and a third of
                    // the row at least, so a long index name is not cut for its columns.
                    let room = right - x;
                    let label_w = ui.text.measure(&n.label, face).ceil() as i32;
                    let detail_w = if detail.is_empty() { 0 } else { ui.text.measure(&detail, Face::MonoTiny).ceil() as i32 };
                    let dw = if detail.is_empty() || narrow { 0 } else { detail_w.min((room - label_w - ui.px(GAP)).max(room / 3)) };
                    let gap = if dw > 0 { ui.px(GAP) } else { 0 };
                    if label_w > room - dw - gap || detail_w > dw {
                        cut.push(i);
                    }
                    ui.text.draw(c, (x, ui.text_y(rr, face)), &n.label, face, color, right - x - dw - gap);
                    if dw > 0 {
                        ui.text.draw(c, (right - dw, ui.text_y(rr, Face::MonoTiny)), &detail, Face::MonoTiny, ink.faint, dw);
                    }
                }
                Row::Note { depth, text, error, .. } => {
                    let x = Tree::chevron_box(ui, rr, *depth).right() + ui.px(MARK_GAP);
                    let room = rr.right() - x - ui.px(if Tree::narrow(ui, rr.w) { NARROW_PAD } else { PANE_PAD });
                    if ui.text.measure(text, Face::Small).ceil() as i32 > room {
                        cut.push(i);
                    }
                    ui.text.draw(c, (x, ui.text_y(rr, Face::Small)), text, Face::Small, if *error { ink.error } else { ink.muted }, room);
                }
            }
        });
        self.cut = cut;
    }

    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<TreeAction> {
        let now = ui.now;
        if matches!(input, Input::Key(_) | Input::Press { .. }) {
            self.filter.seek = false;
        }
        let cur = self.rows.cursor.and_then(|c| self.flat.get(c).cloned());
        if let Input::Key(k) = input {
            match (&k.key, &cur) {
                (Key::Named(NamedKey::ArrowRight), Some(Row::Node { id, open, .. })) => {
                    let id = *id;
                    let has = self.node(id).expect("shown").has_children();
                    if *open {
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
                    let (open, parent) = match row {
                        Row::Node { id, parent, open, .. } => (open.then_some(*id), *parent),
                        Row::Note { parent, .. } => (None, Some(*parent)),
                    };
                    if let Some(id) = open {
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
                (_, Some(Row::Node { id, depth, .. })) if k.asks_for_menu() => {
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
        let (x, y) = ((row.x + Tree::indent(&ui, row.w, 0) + 8) as f64, (row.y + row.h / 2) as f64);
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
        // As do the Menu key and Shift+F10; F10 alone does not.
        for (key, mods, asks) in [
            (NamedKey::ContextMenu, ModifiersState::empty(), true),
            (NamedKey::F10, ModifiersState::SHIFT, true),
            (NamedKey::F10, ModifiersState::empty(), false),
        ] {
            let r = tree.handle(&mut ui, &mut host, &Input::named(key, mods));
            assert_eq!(matches!(r, Reply::Action(TreeAction::Menu(30, _))), asks, "{key:?} {mods:?}: {r:?}");
        }
    }

    /// A row the tree has no room for is told in full: a node with its detail, and why its
    /// children could not be loaded. One that fits is not.
    #[test]
    fn a_cut_row_is_told_in_full() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut tree = Tree::new();
        let long = "customer_orders_archive_2024_with_all_their_lines";
        tree.set_roots(vec![Node::leaf(1, "orders", "table"), Node::leaf(2, long, "table"), Node::lazy(3, "erp", "")]);
        tree.expand(3);
        tree.set_failed(3, "permission denied for the schema this login does not own");
        let mut draw = |tree: &mut Tree, w: i32| {
            let mut buf = vec![0u32; 900 * 300];
            tree.draw(&mut Canvas::new(&mut buf, 900, 300), &mut ui, Rect::new(0, 0, w, 300));
            (0..4)
                .map(|i| {
                    let r = tree.rows.row_rect(i);
                    tree.cut_at(f64::from(r.x + 60), f64::from(r.y + r.h / 2))
                })
                .collect::<Vec<_>>()
        };
        let told = draw(&mut tree, 220);
        assert_eq!(told, [None, Some(format!("{long}\ntable")), None, Some("permission denied for the schema this login does not own".into())]);
        assert_eq!(draw(&mut tree, 900), [None, None, None, None], "wide enough, nothing is cut");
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
