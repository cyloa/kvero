//! Reading and writing the fields of one table of `connections.toml`: typed values, with
//! problems that name the profile and the field, and writes that leave every value that did not
//! change as the user wrote it. `settings.toml` is read and written the same way, one section at
//! a time.

use std::marker::PhantomData;
use std::ops::RangeInclusive;

use toml_edit::{Item, TableLike, Value};

use crate::driver::{Engine, TimeRange};

use super::model::{ConnField, Connection, Keyword, MAX_SCRIPT_TIMEOUT, Script, ScriptField, ScriptWhen, SshAuth, SshField, SshProfile, SshVia, valid_id};
use super::{Field, Problem, Severity, Subject};

/// Reads typed fields of one table, collecting problems that name the subject and the field.
/// `F` is the kind of table's fields ([`ConnField`], [`SshField`], a setting's key), so one
/// reader can't be asked for another kind's. Each field is named once, where it is read: a key
/// of the table that no read asked for is unknown ([`Fields::unknown`]).
pub(super) struct Fields<'a, F> {
    table: &'a dyn TableLike,
    subject: Subject,
    /// A value that is wrong leaves its field at the default, with a warning, instead of leaving
    /// the entry out: a setting has a default, while a profile half right could reach the wrong
    /// server.
    keeps_defaults: bool,
    problems: Vec<Problem>,
    /// A field was unusable, so the entry is skipped.
    broken: bool,
    /// The fields asked for so far.
    asked: Vec<Field>,
    kind: PhantomData<F>,
}

impl<'a, F: Copy + Into<Field>> Fields<'a, F> {
    /// A reader for an entry that a wrong value leaves out ([`Fields::error`]).
    pub(super) fn new(table: &'a dyn TableLike, subject: Subject) -> Fields<'a, F> {
        Fields { table, subject, keeps_defaults: false, problems: Vec::new(), broken: false, asked: Vec::new(), kind: PhantomData }
    }

    /// A reader for a section of settings: a wrong value keeps the field's default, with a
    /// warning that says which.
    pub(super) fn keeping_defaults(table: &'a dyn TableLike, subject: Subject) -> Fields<'a, F> {
        Fields { keeps_defaults: true, ..Fields::new(table, subject) }
    }

    /// What the problems are about.
    pub(super) fn subject(&self) -> &Subject {
        &self.subject
    }

    /// The field's value; asking makes the field a known one.
    fn get(&mut self, field: F) -> Option<&'a Item> {
        let field = field.into();
        let item = self.table.get(field.key());
        self.asked.push(field);
        item
    }

    /// A field is unusable, so the entry is left out.
    pub(super) fn error(&mut self, field: F, message: impl Into<String>) {
        self.broken = true;
        self.problems.push(Problem::at(&self.subject, field, message, Severity::Skipped));
    }

    /// A field's value is wrong: the entry is left out ([`Fields::error`]), or, for a reader that
    /// keeps defaults, the field keeps its own, which the warning names when there is one.
    fn wrong(&mut self, field: F, message: String, default: Option<String>) {
        if !self.keeps_defaults {
            return self.error(field, message);
        }
        let message = match default {
            Some(d) => format!("{message}; using {d}"),
            None => message,
        };
        self.problems.push(Problem::at(&self.subject, field, message, Severity::Warning));
    }

    /// Whether a field was unusable so far.
    pub(super) fn broken(&self) -> bool {
        self.broken
    }

    /// A string, trimmed; a blank one is missing.
    pub(super) fn string(&mut self, field: F) -> Option<String> {
        let item = self.get(field)?;
        match item.as_str() {
            Some(s) if s.trim().is_empty() => None,
            Some(s) => Some(s.trim().to_string()),
            None => {
                self.wrong(field, format!("expected a string, found {}", item.type_name()), None);
                None
            }
        }
    }

    pub(super) fn port(&mut self, field: F) -> Option<u16> {
        let item = self.get(field)?;
        let message = match item.as_integer() {
            Some(n) if (1..=65535).contains(&n) => return Some(n as u16),
            Some(n) => format!("{n} is not a port (1 to 65535)"),
            None => format!("expected a number, found {}", item.type_name()),
        };
        self.wrong(field, message, None);
        None
    }

    /// A whole number of seconds from 1 to `max`.
    pub(super) fn seconds(&mut self, field: F, max: u16) -> Option<u16> {
        let item = self.get(field)?;
        let message = match item.as_integer() {
            Some(n) if (1..=i64::from(max)).contains(&n) => return Some(n as u16),
            Some(n) => format!("{n} is outside 1 to {max} seconds"),
            None => format!("expected a whole number of seconds, found {}", item.type_name()),
        };
        self.wrong(field, message, None);
        None
    }

    /// A time range as [`TimeRange::parse`] reads it: `query`, an ISO 8601 duration, or two
    /// times.
    pub(super) fn time_range(&mut self, field: F) -> Option<TimeRange> {
        let text = self.string(field)?;
        let range = TimeRange::parse(&text);
        if range.is_none() {
            self.wrong(field, "not a time range: a duration such as P1D, PT30M or PT1H30M, or \"query\"".to_string(), None);
        }
        range
    }

    /// A number in `range`, an integer or a float; `default` when it is missing or wrong.
    pub(super) fn number(&mut self, field: F, range: RangeInclusive<f64>, default: f64) -> f64 {
        let Some(item) = self.get(field) else { return default };
        let message = match item.as_float().or_else(|| item.as_integer().map(|i| i as f64)) {
            Some(v) if range.contains(&v) => return v,
            Some(v) => format!("{v} is outside {} to {}", range.start(), range.end()),
            None => format!("expected a number, found {}", item.type_name()),
        };
        self.wrong(field, message, Some(default.to_string()));
        default
    }

    /// `true` or `false`.
    pub(super) fn bool(&mut self, field: F) -> Option<bool> {
        self.read_bool(field, None)
    }

    /// The field's value, `default` when it is missing.
    pub(super) fn bool_or(&mut self, field: F, default: bool) -> bool {
        self.read_bool(field, Some(default)).unwrap_or(default)
    }

    /// `true` or `false`; `default` is the one a reader that keeps defaults says it uses for
    /// another value.
    fn read_bool(&mut self, field: F, default: Option<bool>) -> Option<bool> {
        let item = self.get(field)?;
        let value = item.as_bool();
        if value.is_none() {
            self.wrong(field, format!("expected true or false, found {}", item.type_name()), default.map(|d| d.to_string()));
        }
        value
    }

    /// An array of strings; blank entries are dropped.
    pub(super) fn strings(&mut self, field: F) -> Option<Vec<String>> {
        let item = self.get(field)?;
        let Some(arr) = item.as_array() else {
            self.wrong(field, format!("expected a list of strings, found {}", item.type_name()), None);
            return None;
        };
        let mut out = Vec::new();
        for v in arr.iter() {
            match v.as_str() {
                Some(s) if s.trim().is_empty() => {}
                Some(s) => out.push(s.trim().to_string()),
                None => {
                    self.wrong(field, format!("expected a list of strings, found a {}", v.type_name()), None);
                    return None;
                }
            }
        }
        Some(out)
    }

    /// An array of strings each kept exactly as written, spaces and empty ones too: a program's
    /// arguments, where `" x"` is not `"x"`.
    pub(super) fn exact_strings(&mut self, field: F) -> Option<Vec<String>> {
        let item = self.get(field)?;
        let Some(arr) = item.as_array() else {
            self.wrong(field, format!("expected a list of strings, found {}", item.type_name()), None);
            return None;
        };
        let mut out = Vec::new();
        for v in arr.iter() {
            match v.as_str() {
                Some(s) => out.push(s.to_string()),
                None => {
                    self.wrong(field, format!("expected a list of strings, found a {}", v.type_name()), None);
                    return None;
                }
            }
        }
        Some(out)
    }

    /// One of the words `K` takes; another word is an error that lists them.
    pub(super) fn keyword<K: Keyword>(&mut self, field: F) -> Option<K> {
        let word = self.string(field)?;
        self.parse_keyword(field, &word)
    }

    /// One of the words `K` takes, which must be there: missing, it is an error that lists them.
    pub(super) fn required_keyword<K: Keyword>(&mut self, field: F) -> Option<K> {
        match self.string(field) {
            Some(word) => self.parse_keyword(field, &word),
            None => {
                self.error(field, format!("missing; one of {}", one_of::<K>()));
                None
            }
        }
    }

    fn parse_keyword<K: Keyword>(&mut self, field: F, word: &str) -> Option<K> {
        let parsed = K::parse(word);
        if parsed.is_none() {
            self.wrong(field, format!("not one of {}", one_of::<K>()), None);
        }
        parsed
    }

    /// A warning for each key of the table that no read asked for so far: it is ignored, and
    /// left in the file. Settings call such a key a setting, profiles a field.
    pub(super) fn unknown(&self) -> Vec<Problem> {
        let message = match self.subject {
            Subject::Settings(_) => "unknown setting, ignored",
            _ => "unknown field, ignored",
        };
        let asked = |key: &str| self.asked.iter().any(|f| f.key() == key);
        self.table.iter().filter(|(k, _)| !asked(k)).map(|(k, _)| Problem::at(&self.subject, Field::Other(k.to_string()), message, Severity::Warning)).collect()
    }

    /// Warns about each key of the table that no read asked for ([`Fields::unknown`]).
    pub(super) fn warn_unknown(&mut self) {
        let unknown = self.unknown();
        self.problems.extend(unknown);
    }

    /// The entry read, unless a field was unusable, and the problems found.
    pub(super) fn finish<T>(self, entry: T) -> (Option<T>, Vec<Problem>) {
        (if self.broken { None } else { Some(entry) }, self.problems)
    }
}

/// The words `K` takes, as a message lists them.
fn one_of<K: Keyword>() -> String {
    K::all().map(K::key).collect::<Vec<_>>().join(", ")
}

/// A value the writer puts into a table.
pub(super) trait Put {
    fn value(&self) -> Value;
    /// Whether `old`, as the table holds it, already says this value. It is then left as the
    /// user wrote it.
    fn written_as(&self, old: &Value) -> bool;
}

impl Put for String {
    fn value(&self) -> Value {
        Value::from(self.as_str())
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_str() == Some(self.as_str())
    }
}

impl Put for u16 {
    fn value(&self) -> Value {
        Value::from(i64::from(*self))
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_integer() == Some(i64::from(*self))
    }
}

impl Put for u32 {
    fn value(&self) -> Value {
        Value::from(i64::from(*self))
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_integer() == Some(i64::from(*self))
    }
}

impl Put for u64 {
    fn value(&self) -> Value {
        Value::from(i64::try_from(*self).unwrap_or(i64::MAX))
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_integer().is_some_and(|n| u64::try_from(n) == Ok(*self))
    }
}

/// A font size: a whole one is written without a fraction, any other with the digits it was
/// typed with (`10.1`, not the closest `f64` to the `f32`).
impl Put for f32 {
    fn value(&self) -> Value {
        match self.to_string().parse::<f64>() {
            Ok(v) if v.fract() == 0.0 => Value::from(v as i64),
            Ok(v) => Value::from(v),
            Err(_) => Value::from(f64::from(*self)),
        }
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_float().or_else(|| old.as_integer().map(|n| n as f64)).is_some_and(|v| v as f32 == *self)
    }
}

/// A time range as its key (`P1D`), which keeps the user's spelling (`p1d`, `PT24H`) while it
/// means the same.
impl Put for TimeRange {
    fn value(&self) -> Value {
        Value::from(self.key())
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_str().and_then(TimeRange::parse) == Some(*self)
    }
}

impl Put for bool {
    fn value(&self) -> Value {
        Value::from(*self)
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_bool() == Some(*self)
    }
}

/// A list of strings, which reads as the same list when it differs only in blank entries.
impl Put for Vec<String> {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(String::as_str).collect())
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_array().is_some_and(|a| {
            let read: Vec<&str> = a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).collect();
            read == self.iter().map(String::as_str).collect::<Vec<_>>()
        })
    }
}

/// A list of strings that must stay exactly as written ([`Fields::exact_strings`]): a program's
/// arguments.
pub(super) struct Exact<'a>(pub(super) &'a [String]);

impl Put for Exact<'_> {
    fn value(&self) -> Value {
        Value::Array(self.0.iter().map(String::as_str).collect())
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_array().is_some_and(|a| a.len() == self.0.len() && a.iter().zip(self.0).all(|(v, s)| v.as_str() == Some(s.as_str())))
    }
}

/// A keyword keeps the user's spelling (`postgresql`, `verify-full`) while it means the same.
impl<K: Keyword> Put for K {
    fn value(&self) -> Value {
        Value::from(self.key())
    }
    fn written_as(&self, old: &Value) -> bool {
        old.as_str().and_then(K::parse) == Some(*self)
    }
}

/// Sets `field` to `v`, or removes it for `None`. A value the table already says is left alone,
/// and a changed one keeps the old value's spacing and trailing comment.
pub(super) fn put<V: Put>(t: &mut dyn TableLike, field: impl Into<Field>, v: Option<&V>) {
    let field = field.into();
    let key = field.key();
    let Some(v) = v else {
        t.remove(key);
        return;
    };
    let Some(item) = t.get_mut(key) else {
        t.insert(key, Item::Value(v.value()));
        return;
    };
    let mut new = v.value();
    if let Some(old) = item.as_value() {
        if v.written_as(old) {
            return;
        }
        *new.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(new);
}

/// Writes `v` unless it is `default` and the table does not name the field: a default the user
/// never wrote stays unwritten, and one they wrote stays.
pub(super) fn put_unless_default<V: Put + PartialEq>(t: &mut dyn TableLike, field: impl Into<Field>, v: &V, default: &V) {
    let field = field.into();
    if v != default || t.contains_key(field.key()) {
        put(t, field, Some(v));
    }
}

pub(super) fn read_ssh(name: &str, table: &dyn TableLike) -> (Option<SshProfile>, Vec<Problem>) {
    let mut f = Fields::new(table, Subject::Ssh(name.to_string()));
    let host = f.string(SshField::Host);
    if host.is_none() && !f.broken() {
        f.error(SshField::Host, "missing; give a host name or an alias from ~/.ssh/config");
    }
    let profile = SshProfile {
        name: name.to_string(),
        host: host.unwrap_or_default(),
        user: f.string(SshField::User),
        port: f.port(SshField::Port),
        auth: f.keyword(SshField::Auth).unwrap_or_default(),
        key: f.string(SshField::Key),
        jump: f.string(SshField::Jump),
        via: f.keyword(SshField::Via).unwrap_or_default(),
        before: f.string(SshField::Before),
    };
    f.warn_unknown();
    f.finish(profile)
}

/// What is wrong with `run`, a script's program and arguments, if anything: there is no
/// program to start.
pub(super) fn run_problem(run: &[String]) -> Option<&'static str> {
    match run.first() {
        Some(program) if !program.trim().is_empty() => None,
        _ => Some("missing; the program and its arguments, such as [\"~/bin/allow-me\", \"--rule\", \"kvero\"]"),
    }
}

pub(super) fn read_script(name: &str, table: &dyn TableLike) -> (Option<Script>, Vec<Problem>) {
    let mut f = Fields::new(table, Subject::Script(name.to_string()));
    let run = f.exact_strings(ScriptField::Run);
    if !f.broken()
        && let Some(why) = run_problem(run.as_deref().unwrap_or_default())
    {
        f.error(ScriptField::Run, why);
    }
    let script = Script {
        name: name.to_string(),
        run: run.unwrap_or_default(),
        timeout: f.seconds(ScriptField::Timeout, MAX_SCRIPT_TIMEOUT),
        when: f.keyword(ScriptField::When).unwrap_or_default(),
    };
    f.warn_unknown();
    f.finish(script)
}

/// Writes `s` into its table, changing only what differs from what the table says. Every field
/// is taken apart here, so one the writer misses does not compile; the name is the table's own.
pub(super) fn write_script(t: &mut dyn TableLike, s: &Script) {
    let Script { name: _, run, timeout, when } = s;
    put(t, ScriptField::Run, Some(&Exact(run)));
    put(t, ScriptField::Timeout, timeout.as_ref());
    put_unless_default(t, ScriptField::When, when, &ScriptWhen::First);
}

/// Reads the `index`th connection table; `index` names an entry that has neither name nor id.
/// The id, the name and the engine are read first, each with checks of its own; the engine
/// gives every other field what it has while the table does not name it
/// ([`Connection::read_rest`]).
pub(super) fn read_connection(index: usize, table: &dyn TableLike) -> (Option<Connection>, Vec<Problem>) {
    let label = table
        .get(ConnField::Name.key())
        .and_then(Item::as_str)
        .or_else(|| table.get(ConnField::Id.key()).and_then(Item::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{}", index + 1));
    let mut f = Fields::new(table, Subject::Connection(label));
    let id = f.string(ConnField::Id).unwrap_or_default();
    if !id.is_empty() && !valid_id(&id) {
        f.error(ConnField::Id, "may only hold letters, digits, '-' and '_'");
    }
    let name = f.string(ConnField::Name);
    if name.is_none() && !f.broken() {
        f.error(ConnField::Name, "missing");
    }
    let engine: Engine = f.required_keyword(ConnField::Engine).unwrap_or(Engine::Postgres);
    let mut conn = Connection { id, name: name.unwrap_or_default(), ..Connection::new(engine) };
    conn.read_rest(&mut f);
    f.warn_unknown();
    f.finish(conn)
}

/// Writes `p` into its table, changing only what differs from what the table says. Every field
/// is taken apart here, as in [`write_script`]; the name is the table's own.
pub(super) fn write_ssh(t: &mut dyn TableLike, p: &SshProfile) {
    let SshProfile { name: _, host, user, port, auth, key, jump, via, before } = p;
    put(t, SshField::Host, Some(host));
    put(t, SshField::User, user.as_ref());
    put(t, SshField::Port, port.as_ref());
    put_unless_default(t, SshField::Auth, auth, &SshAuth::Agent);
    put(t, SshField::Key, key.as_ref());
    put(t, SshField::Jump, jump.as_ref());
    put_unless_default(t, SshField::Via, via, &SshVia::Builtin);
    put(t, SshField::Before, before.as_ref());
}
