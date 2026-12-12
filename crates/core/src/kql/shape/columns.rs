//! The columns of a query at a point of its pipes, and how an operator puts them together:
//! KQL's rules for the names of new columns, of a `join`'s right side and of a `union`.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// A column of a query's result at some point of its pipes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// Its type as KQL names it (`string`, `long`, `datetime` …), where it is known.
    pub ty: Option<String>,
    /// The table it comes from unchanged, for the popup's note.
    pub table: Option<String>,
}

impl Column {
    pub fn new(name: impl Into<String>, ty: Option<&str>) -> Column {
        Column { name: name.into(), ty: ty.map(str::to_string), table: None }
    }

    pub(in crate::kql) fn is_dynamic(&self) -> bool {
        self.ty.as_deref().is_none_or(|t| t == "dynamic")
    }
}

/// The columns at some point of a query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub columns: Vec<Column>,
    /// Whether these are all the columns and none else: false after a source or an operator
    /// this module cannot see into.
    pub exact: bool,
}

impl From<Columns> for Shape {
    fn from(c: Columns) -> Shape {
        Shape { columns: c.list, exact: c.exact }
    }
}

/// The columns at a point of the pipes while a query is followed: a [`Shape`] that also knows
/// where each name is, once it is asked. Finding a column by its name, and adding one in place
/// as `extend` does, then costs the same however many columns there are; building them anew
/// for every operator made a long pipeline cost the square of its length. The index is made
/// when a name is first looked up: the thousands of columns of a `union *` mostly pass on to
/// the cursor without one.
#[derive(Clone, Debug, Default)]
pub(in crate::kql) struct Columns {
    pub(super) list: Vec<Column>,
    /// The position of the first column of each name.
    pub(super) at: OnceCell<HashMap<String, usize>>,
    pub(in crate::kql) exact: bool,
}

impl Columns {
    pub(super) fn new(list: Vec<Column>, exact: bool) -> Columns {
        Columns { list, at: OnceCell::new(), exact }
    }

    pub(super) fn exact(list: Vec<Column>) -> Columns {
        Columns::new(list, true)
    }

    /// Columns this module cannot know: none, not exact.
    pub(super) fn unknown() -> Columns {
        Columns::default()
    }

    fn index(&self) -> &HashMap<String, usize> {
        self.at.get_or_init(|| {
            let mut at = HashMap::with_capacity(self.list.len());
            for (i, c) in self.list.iter().enumerate() {
                at.entry(c.name.clone()).or_insert(i);
            }
            at
        })
    }

    /// The position of the first column named `name`.
    pub(super) fn position(&self, name: &str) -> Option<usize> {
        self.index().get(name).copied()
    }

    pub(in crate::kql) fn get(&self, name: &str) -> Option<&Column> {
        self.position(name).map(|i| &self.list[i])
    }

    /// The same columns, no longer exact.
    pub(super) fn inexact(mut self) -> Columns {
        self.exact = false;
        self
    }

    /// Whether no two columns have the same name.
    pub(super) fn unique(&self) -> bool {
        self.index().len() == self.list.len()
    }

    pub(in crate::kql) fn into_list(self) -> Vec<Column> {
        self.list
    }

    /// Adds `c` after the others.
    pub(super) fn push(&mut self, c: Column) {
        if let Some(at) = self.at.get_mut() {
            at.entry(c.name.clone()).or_insert(self.list.len());
        }
        self.list.push(c);
    }

    /// Gives the first column named `old` the name `new`, in place.
    pub(super) fn rename(&mut self, old: &str, new: &str) {
        let Some(i) = self.position(old) else { return };
        let unique = self.unique();
        self.list[i].name = new.to_string();
        if let Some(at) = self.at.get_mut().filter(|_| unique) {
            at.remove(old);
            let first = at.entry(new.to_string()).or_insert(i);
            *first = (*first).min(i);
        } else {
            // Another column of the old name may come first now.
            self.at = OnceCell::new();
        }
    }
}

/// The columns of `left`, then those of `right`, each name after its first given a number
/// (`Name1`), as a `join` names a right-side column the left side has too. The numbers skip
/// names already there, so `[c, c, c1]` becomes `[c, c2, c1]`. The columns are moved, not
/// copied: a join of two `union *` has thousands.
pub(super) fn unique(left: Vec<Column>, right: Vec<Column>) -> Vec<Column> {
    let mut columns = left;
    columns.extend(right);
    let renamed: Vec<(usize, String)> = {
        let mut names = UniqueNames::default();
        let mut again = Vec::new();
        for (i, c) in columns.iter().enumerate() {
            if names.0.contains_key(c.name.as_str()) {
                again.push(i);
            } else {
                names.0.insert(Cow::Borrowed(c.name.as_str()), 0);
            }
        }
        again.into_iter().map(|i| (i, names.take(Cow::Borrowed(columns[i].name.as_str())))).collect()
    };
    for (i, name) in renamed {
        columns[i].name = name;
    }
    columns
}

/// Whether two shapes have the same columns: a function's kept columns are found by the
/// tables it was called with.
pub(super) fn same(a: &Columns, b: &Columns) -> bool {
    a.exact == b.exact && a.list == b.list
}

/// One of the tables a `union` unites: columns the query made, or a table's as the catalog
/// shares them, which a `union *` reads without copying them.
pub(super) enum Leg {
    Own(Columns),
    Table(String, Arc<[Column]>),
}

impl Leg {
    pub(super) fn exact(&self) -> bool {
        match self {
            Leg::Own(c) => c.exact,
            Leg::Table(..) => true,
        }
    }

    /// Its columns, each with the table it comes from unchanged.
    pub(super) fn columns(&self) -> Vec<(&Column, Option<&str>)> {
        match self {
            Leg::Own(c) => c.list.iter().map(|c| (c, c.table.as_deref())).collect(),
            Leg::Table(name, cols) => cols.iter().map(|c| (c, c.table.as_deref().or(Some(name.as_str())))).collect(),
        }
    }
}

/// The columns of several tables as `union` makes them, each with the table it comes from: one
/// per name and type, in the order they first come; a name that comes with two types gives a
/// column for each, named after its type (`x_string`, `x_long`). A type not known matches any.
pub(super) fn unify(columns: Vec<(&Column, Option<&str>)>) -> Vec<Column> {
    // Each name's columns, gathered in one pass: a `union *` brings thousands of names, nearly
    // all with one type, so only a second type takes room of its own.
    struct Name<'c> {
        first: &'c Column,
        table: Option<&'c str>,
        one_table: bool,
        ty: Option<&'c str>,
        more: Vec<&'c str>,
    }
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut names: Vec<Name> = Vec::new();
    for (c, table) in columns {
        let ty = c.ty.as_deref();
        let Some(&i) = at.get(c.name.as_str()) else {
            at.insert(c.name.as_str(), names.len());
            names.push(Name { first: c, table, one_table: true, ty, more: Vec::new() });
            continue;
        };
        let n = &mut names[i];
        n.one_table &= n.table == table;
        match (n.ty, ty) {
            (_, None) => {}
            (None, Some(_)) => n.ty = ty,
            (Some(a), Some(b)) if a != b && !n.more.contains(&b) => n.more.push(b),
            _ => {}
        }
    }
    let mut taken = UniqueNames::default();
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        let c = n.first;
        if n.more.is_empty() {
            let name = taken.take(Cow::Borrowed(c.name.as_str()));
            out.push(Column { name, ty: n.ty.map(str::to_string), table: n.table.filter(|_| n.one_table).map(str::to_string) });
        } else {
            for t in n.ty.into_iter().chain(n.more) {
                let name = taken.take(Cow::Owned(format!("{}_{t}", c.name)));
                out.push(Column { name, ty: Some(t.to_string()), table: None });
            }
        }
    }
    out
}

/// The names given so far, each with the last number put after it to make another name
/// unique. Names of columns that live as long are borrowed, not copied.
#[derive(Default)]
struct UniqueNames<'a>(HashMap<Cow<'a, str>, u32>);

impl<'a> UniqueNames<'a> {
    /// `name` if it is free, else `name1`, `name2` … whichever is free first; taken from now on.
    fn take(&mut self, name: Cow<'a, str>) -> String {
        let Some(&last) = self.0.get(name.as_ref()) else {
            let given = name.to_string();
            self.0.insert(name, 0);
            return given;
        };
        let mut n = last + 1;
        loop {
            let candidate = format!("{name}{n}");
            if !self.0.contains_key(candidate.as_str()) {
                self.0.insert(name, n);
                self.0.insert(Cow::Owned(candidate.clone()), 0);
                return candidate;
            }
            n += 1;
        }
    }
}

/// Builds the columns an operator gives, one by one, with KQL's rules for names: a column that
/// replaces another takes its place; any other gets a number when its name is taken; a name
/// the query assigns twice is its error, and the second is left out. Its columns' names are
/// all different, and those are the names taken.
#[derive(Default)]
pub(super) struct Builder {
    pub(super) cols: Columns,
    /// The last number put after a name to make another unique (`Name1`), for the names that
    /// were given one.
    numbered: HashMap<String, u32>,
    declared: HashSet<String>,
}

impl Builder {
    /// A builder that starts with `input`'s columns, as `extend` keeps them: in place, unless
    /// two of them have one name, and then the second gets a number.
    pub(super) fn with(input: Columns) -> Builder {
        if input.unique() {
            return Builder { cols: input, ..Builder::default() };
        }
        let mut b = Builder::default();
        for c in input.list {
            b.add(c, false);
        }
        b
    }

    pub(super) fn position(&self, name: &str) -> Option<usize> {
        self.cols.position(name)
    }

    /// `name` if it is free, else `name1`, `name2` … whichever is free first.
    fn free(&mut self, name: &str) -> String {
        if self.position(name).is_none() {
            return name.to_string();
        }
        let mut n = self.numbered.get(name).copied().unwrap_or(0) + 1;
        loop {
            let candidate = format!("{name}{n}");
            if self.position(&candidate).is_none() {
                self.numbered.insert(name.to_string(), n);
                return candidate;
            }
            n += 1;
        }
    }

    /// Adds `c`: in place of the column of its name if `replace`, else after the others with
    /// a number if its name is taken.
    pub(super) fn add(&mut self, c: Column, replace: bool) {
        if replace && let Some(i) = self.position(&c.name) {
            self.cols.list[i] = c;
            return;
        }
        let name = self.free(&c.name);
        self.cols.push(Column { name, ..c });
    }

    /// Adds a column whose name the query gave (or a column it named alone).
    pub(super) fn declare(&mut self, c: Column, replace: bool) {
        if self.declared.contains(&c.name) {
            return;
        }
        if replace && let Some(i) = self.position(&c.name) {
            self.declared.insert(c.name.clone());
            self.cols.list[i] = c;
            return;
        }
        let name = self.free(&c.name);
        self.declared.insert(name.clone());
        self.cols.push(Column { name, ..c });
    }

    pub(super) fn finish(self, exact: bool) -> Columns {
        Columns { exact, ..self.cols }
    }
}
