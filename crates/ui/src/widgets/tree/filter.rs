//! The filter over a [`Tree`](super::Tree): the nodes a few typed words find, and the rows that
//! show them under the nodes that hold them.
//!
//! Each word is to be in a node's name or in the name of one over it, and at least one of them
//! in its own, so that `sales orders` finds the table `orders` of the schema `sales` and not
//! every table of that schema. A word with a dot is read across the names: `sales.ord` is the
//! start of that table's whole name, and `sales.` is everything right under `sales`. Case does
//! not count.

use std::collections::HashMap;

use super::{Children, Mark, Node, Row, flatten_under};

/// How a filter takes a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    /// By its name; what is found under it shows, and without any it is folded with all of it.
    Name,
    /// By its name, and folded then: what is under it are its parts, as a table's columns are,
    /// which all show once it is opened. Parts show by themselves only where the node itself is
    /// not found.
    Whole,
    /// Not at all: a heading, or a line that only says something. It is no part of the names
    /// under it either.
    Skip,
}

#[derive(Debug, Default)]
pub(super) struct Filter {
    /// As typed.
    pub text: String,
    /// Its words in lower case; none while it filters nothing.
    words: Vec<String>,
    /// The nodes the user opened (`true`) or folded among what is found. They are no more once
    /// the text changes, and the whole tree's own stay as they are.
    pub turned: HashMap<u64, bool>,
    /// Where the cursor was in the whole tree.
    pub before: Option<Mark>,
    /// The cursor goes to the best of what is found, also as more of the tree arrives, until a
    /// key or a press moves it.
    pub seek: bool,
    /// A node whose parts are not loaded was looked at: they were not searched.
    pub parts_unread: bool,
}

/// How good a find is, the greatest the best: how the words are in its name, then what it is (a
/// table before what holds tables, and that before a table's parts). The first of equals is the
/// best of them, so that the rows are read from the top.
type Rank = (u32, u8);

/// What is left of a list of nodes.
#[derive(Default)]
struct Kept {
    nodes: usize,
    /// The nodes found, those further down among them.
    found: usize,
    best: Option<(Rank, u64)>,
}

/// One pass over the tree, with what it writes names into.
struct Pass<'a> {
    filter: &'a Filter,
    /// The names over the nodes at hand, each with a dot after it, in lower case.
    path: String,
    own: String,
    whole: String,
    parts_unread: bool,
}

impl Filter {
    /// The filter `text` from the place `before` of the cursor on, which goes to the best find.
    pub fn new(text: &str, before: Option<Mark>) -> Filter {
        let words = text.split_whitespace().map(str::to_lowercase).collect();
        Filter { text: text.to_string(), words, before, seek: true, ..Filter::default() }
    }

    /// Whether it picks nodes: one of spaces alone does not.
    pub fn on(&self) -> bool {
        !self.words.is_empty()
    }

    /// The rows of what it finds among `nodes`, onto `out`; the best of them.
    pub fn rows(&mut self, nodes: &[Node], out: &mut Vec<Row>) -> Option<u64> {
        let mut pass = Pass { filter: self, path: String::new(), own: String::new(), whole: String::new(), parts_unread: false };
        let kept = pass.keep(nodes, 0, None, false, out);
        self.parts_unread = pass.parts_unread;
        kept.best.map(|(_, id)| id)
    }

    /// How well the words find the node `own` under `path` (both in lower case); `None` if they
    /// do not. `whole` is room to join the two in.
    fn finds(&self, path: &str, own: &str, whole: &mut String) -> Option<u32> {
        let mut score = 0;
        for w in &self.words {
            if let Some(s) = score_in(own, w) {
                score += s;
            } else if let Some((_, name)) = w.rsplit_once('.')
                && spans(path, own, w, whole)
            {
                score += score_in(own, name).unwrap_or(1);
            } else if !path.contains(w.as_str()) {
                return None;
            }
        }
        (score > 0).then_some(score)
    }
}

/// How well `w` is in `name`: it is the name, its start, the start of a word in it, or anywhere.
fn score_in(name: &str, w: &str) -> Option<u32> {
    if w.is_empty() {
        return None;
    }
    let at = name.find(w)?;
    Some(if at == 0 {
        if name.len() == w.len() { 8 } else { 4 }
    } else {
        let starts = |i: usize| name[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        if name.match_indices(w).any(|(i, _)| starts(i)) { 2 } else { 1 }
    })
}

/// Whether `w` is in `path` and `own` read as one name, reaching into `own` or up to it.
fn spans(path: &str, own: &str, w: &str, whole: &mut String) -> bool {
    whole.clear();
    whole.push_str(path);
    whole.push_str(own);
    let mut from = path.len().saturating_sub(w.len());
    while !whole.is_char_boundary(from) {
        from += 1;
    }
    whole[from..].contains(w)
}

/// `name` in lower case, after what `out` holds.
fn push_lower(out: &mut String, name: &str) {
    if name.is_ascii() {
        let from = out.len();
        out.push_str(name);
        out[from..].make_ascii_lowercase();
    } else {
        out.extend(name.chars().flat_map(char::to_lowercase));
    }
}

impl Pass<'_> {
    /// Adds the rows of what is found among `nodes` and under them. A node's row is written
    /// first, as the rows under it name it, and taken back when nothing comes of it.
    fn keep(&mut self, nodes: &[Node], depth: usize, parent: Option<usize>, parts: bool, out: &mut Vec<Row>) -> Kept {
        let mut kept = Kept::default();
        for (index, n) in nodes.iter().enumerate() {
            let me = out.len();
            let score = if n.search == Search::Skip {
                None
            } else {
                self.own.clear();
                push_lower(&mut self.own, &n.label);
                self.filter.finds(&self.path, &self.own, &mut self.whole)
            };
            out.push(Row::Node { id: n.id, depth, parent, index, open: false, kept: None });
            let whole = n.search == Search::Whole;
            let mut inside = Kept::default();
            match &n.children {
                Children::Loaded(kids) if !kids.is_empty() && !(whole && score.is_some()) => {
                    let over = self.path.len();
                    if n.search != Search::Skip {
                        push_lower(&mut self.path, &n.label);
                        self.path.push('.');
                    }
                    inside = self.keep(kids, depth + 1, Some(me), parts || whole, out);
                    self.path.truncate(over);
                }
                Children::Loaded(_) | Children::None => {}
                _ => self.parts_unread |= whole,
            }
            if score.is_none() && inside.found == 0 {
                out.truncate(me);
                continue;
            }
            // Open over what was found under it; one that was found alone opens to all it holds.
            let narrowed = inside.found > 0;
            let is_open = self.filter.turned.get(&n.id).copied().unwrap_or(narrowed);
            if !(narrowed && is_open) {
                out.truncate(me + 1);
            }
            if is_open && !narrowed {
                let turned = &self.filter.turned;
                let opens = |k: &Node| turned.get(&k.id).copied().unwrap_or(k.search == Search::Skip && k.expanded);
                flatten_under(n, depth, me, &opens, out);
            }
            if let Row::Node { open, kept, .. } = &mut out[me] {
                (*open, *kept) = (is_open, narrowed.then_some(inside.nodes));
            }
            let own = score.map(|s| {
                let what = if parts {
                    0
                } else if n.has_children() && !whole {
                    1
                } else {
                    2
                };
                ((s, what), n.id)
            });
            kept.nodes += 1;
            kept.found += inside.found + usize::from(own.is_some());
            for b in [own, inside.best].into_iter().flatten() {
                if kept.best.is_none_or(|k| b.0 > k.0) {
                    kept.best = Some(b);
                }
            }
        }
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Tree, TreeAction, detail_of};
    use super::*;
    use crate::icons::Icon;
    use std::time::Instant;

    fn table(id: u64, name: &str, columns: &[&str]) -> Node {
        let n = Node::lazy(id, name, "").searched(Search::Whole);
        if columns.is_empty() {
            return n;
        }
        let kids = columns.iter().enumerate().map(|(i, c)| Node::leaf(id * 10 + i as u64, c, "int")).collect();
        Node { children: Children::Loaded(kids), ..n }
    }

    fn schema(id: u64, name: &str, tables: Vec<Node>) -> Node {
        Node { children: Children::Loaded(vec![Node::heading(id + 1, "Tables", Icon::Table, tables)]), ..Node::lazy(id, name, "schema") }
    }

    /// Two schemas, folded; the columns of `Orders` are loaded.
    fn tree() -> Tree {
        let mut tree = Tree::new();
        let sales = vec![table(11, "leads", &[]), table(12, "Orders", &["id", "order_date"]), table(13, "old_orders", &[])];
        tree.set_roots(vec![schema(100, "sales", sales), schema(200, "stock", vec![table(21, "Großhändler", &[]), table(22, "orders_in", &[])])]);
        tree
    }

    /// The rows with what they say at their right.
    fn rows(tree: &Tree) -> Vec<String> {
        let of = |(i, r): (usize, &Row)| match r {
            Row::Node { depth, kept, .. } => {
                let n = tree.node_at(i).expect("a row's node");
                format!("{}{} {}", "  ".repeat(*depth), n.label, detail_of(n, *kept)).trim_end().to_string()
            }
            Row::Note { text, .. } => text.clone(),
        };
        tree.flat.iter().enumerate().map(of).collect()
    }

    fn selected(tree: &Tree) -> &str {
        tree.selected().and_then(|id| tree.node(id)).map_or("", |n| &n.label)
    }

    /// What is found shows under what holds it, a heading saying how many of how many are left;
    /// the cursor is on the best: the whole name before its start, that before the start of a
    /// word in it, and that before any other place.
    #[test]
    fn hits_under_what_holds_them() {
        let mut tree = tree();
        tree.set_filter("orders");
        let hits = ["sales schema", "  Tables 2 of 3", "    Orders", "    old_orders", "stock schema", "  Tables 1 of 2", "    orders_in"];
        assert_eq!((rows(&tree), selected(&tree)), (hits.map(String::from).to_vec(), "Orders"));
        for (text, best) in
            [("orders_", "orders_in"), ("ORD ol", "old_orders"), ("rders_i", "orders_in"), ("eads", "leads"), ("grosshä", ""), ("GROßHÄ", "Großhändler")]
        {
            tree.set_filter(text);
            assert_eq!(selected(&tree), best, "{text}");
        }
        // Spaces alone pick nothing, and stay in the text for what is typed after them.
        tree.set_filter(" ");
        assert_eq!((tree.filter(), tree.filtering(), rows(&tree).len()), (" ", false, 5));
    }

    /// A word with a dot reads across the names, headings left out; a name with a dot in itself
    /// is found by it as well.
    #[test]
    fn a_dot_joins_the_names() {
        let mut tree = tree();
        let mut found = |text: &str| {
            tree.set_filter(text);
            tree.shown().into_iter().filter(|(depth, _)| *depth == 2).map(|(_, l)| l).collect::<Vec<_>>()
        };
        assert_eq!(found("sales.ord"), ["Orders"]);
        assert_eq!(found("ales.o"), ["Orders", "old_orders"]);
        assert_eq!(found("stock."), ["Großhändler", "orders_in"]);
        assert_eq!(found("sales.orders.id"), ["Orders"], "over its column");
        assert_eq!(found("tables.orders"), [""; 0]);
        let mut dotted = Tree::new();
        dotted.set_roots(vec![schema(1, "dbo", vec![table(3, "v1.orders", &[])])]);
        dotted.set_filter("1.ord");
        assert_eq!(selected(&dotted), "v1.orders");
    }

    /// The parts of what is found stay folded in it and all show once it is opened; they show by
    /// themselves where it is not found. Parts that are not loaded were not searched.
    #[test]
    fn parts_show_with_their_whole_or_by_themselves() {
        let mut tree = tree();
        tree.set_filter("order");
        assert!(!rows(&tree).iter().any(|r| r.contains("order_date")) && tree.parts_unread());
        assert_eq!(tree.expand(12), None, "they are here");
        assert_eq!(rows(&tree)[2..5], ["    Orders", "      id int", "      order_date int"]);
        tree.set_filter("date");
        assert_eq!(rows(&tree), ["sales schema", "  Tables 1 of 3", "    Orders", "      order_date int"]);
        assert_eq!(selected(&tree), "order_date");
        // One that is not loaded is asked for as without a filter.
        tree.set_filter("leads");
        assert_eq!(tree.expand(11), Some(TreeAction::Load(11)));
        tree.set_children(11, vec![Node::leaf(110, "id", "int")]);
        assert_eq!(rows(&tree)[2..], ["    leads", "      id int"]);
        // Those of another table it looked at are not, though it is not among the finds.
        assert!(tree.parts_unread());
        tree.expand(13);
        tree.set_children(13, vec![Node::leaf(130, "id", "int")]);
        tree.set_filter("sales.leads");
        assert!(tree.parts_unread(), "nor are those of `stock`");
    }

    /// What is opened and folded among the finds is so there only. The end of the filter leaves
    /// the cursor on its row and opens what is over it; where nothing was found the cursor goes
    /// back to where it was.
    #[test]
    fn the_whole_tree_comes_back_as_it_was() {
        let mut tree = tree();
        tree.select(200, Instant::now());
        tree.set_filter("orders");
        tree.collapse(100);
        assert_eq!(rows(&tree)[..2], ["sales schema", "stock schema"]);
        tree.set_filter("nothing like it");
        assert!(tree.shown().is_empty() && tree.selected().is_none());
        tree.set_filter("");
        assert_eq!((rows(&tree), selected(&tree)), (vec!["sales schema".to_string(), "stock schema".into()], "stock"));
        tree.set_filter("orders_in");
        tree.set_filter("");
        let open = ["sales schema", "stock schema", "  Tables 2", "    Großhändler", "    orders_in"];
        assert_eq!((rows(&tree), selected(&tree)), (open.map(String::from).to_vec(), "orders_in"));
    }

    /// The cursor stays on the best find as more of the tree arrives, until it was moved.
    #[test]
    fn the_cursor_follows_the_best_until_moved() {
        let mut tree = Tree::new();
        tree.set_roots(vec![Node::lazy(100, "a", "schema"), Node::lazy(200, "b", "schema")]);
        tree.set_loading(&[100, 200]);
        tree.set_filter("orders");
        tree.set_children(100, vec![table(1, "old_orders", &[])]);
        assert_eq!(selected(&tree), "old_orders");
        tree.set_children(200, vec![table(2, "orders", &[])]);
        assert_eq!(selected(&tree), "orders");
        tree.select(1, Instant::now());
        tree.filter.seek = false;
        tree.set_children(200, vec![table(2, "orders", &[]), table(3, "orders_in", &[])]);
        assert_eq!(selected(&tree), "old_orders");
    }

    /// A node shown from elsewhere is under the cursor: a filter that hides it ends, one that has
    /// it stays, and one that is not in the tree changes nothing.
    #[test]
    fn a_node_is_shown() {
        let mut tree = tree();
        assert!(tree.show(22));
        assert_eq!((selected(&tree), tree.shown().len()), ("orders_in", 5));
        tree.set_filter("orders");
        assert!(tree.show(13));
        assert_eq!((selected(&tree), tree.filter()), ("old_orders", "orders"));
        assert!(!tree.show(999));
        assert_eq!((selected(&tree), tree.filter()), ("old_orders", "orders"));
        assert!(tree.show(11));
        assert_eq!((selected(&tree), tree.filter()), ("leads", ""));
    }
}
