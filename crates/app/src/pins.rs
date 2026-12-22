//! Local (PLAN section 9): pinning a result as a table in the scratch database, the pins as the
//! sidebar lists them (source, rows, age), and the form that names a pin.

use std::time::SystemTime;

use kvero_core::driver::{Engine, RunRange};
use kvero_core::query::first_table;
use kvero_engine::{PinInfo, PinStage, Watched};
use kvero_ui::widgets::ButtonKind;
use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{Host, Input, Ui};

use crate::fmt::{age, thousands};
use crate::panel::{ModalReply, form_overlay};

/// A pin's rows and age, the time range it was sent with, and its columns of exact text; the
/// sidebar shows where it came from on a line of its own.
pub fn describe(p: &PinInfo, now: SystemTime) -> String {
    let of = if p.watch.is_some() { "seen" } else { "rows" };
    let mut s = format!("{} {of} · {}", thousands(p.rows), age(p.pinned_at, now));
    if let Some(r) = &p.range {
        s.push_str(&format!(" · {}", r.label()));
    }
    if !p.exact_columns.is_empty() {
        s.push_str(&format!(" · exact text: {}", p.exact_columns.join(", ")));
    }
    s
}

/// Where a pin's rows came from, for its second line: its connection, and for a watch what it
/// looked at there.
pub fn source(p: &PinInfo) -> String {
    match &p.watch {
        Some(Watched { database, query: Some(q) }) => format!("watch: who ran query {q} of {database} on {}", p.connection_name),
        Some(Watched { database, query: None }) => format!("watch: who ran what in {database} on {}", p.connection_name),
        None => format!("from {}", p.connection_name),
    }
}

/// What the status bar says when a pin is in place. The time range it was sent with is said
/// (Azure Monitor Logs, PLAN-APPINSIGHTS section 3): a pin runs over the range its result ran
/// over, a refresh over the range as chosen made fixed anew. Columns of exact text are named,
/// because their values are not SQLite numbers: they compare and sort as numbers, but `typeof`
/// says text, and arithmetic on them goes through SQLite's rounded numbers.
pub fn pinned_note(name: &str, rows: u64, range: Option<&RunRange>, exact_columns: &[String]) -> String {
    let mut s = format!("Pinned {name}: {} rows in Local", thousands(rows));
    if let Some(r) = range {
        s.push_str(&format!(". Time range: {}", r.label()));
    }
    match exact_columns {
        [] => {}
        [one] => s.push_str(&format!(
            ". {one} has numbers too precise for SQLite's, so it holds them as exact text: it compares and sorts as numbers, arithmetic on it is rounded"
        )),
        many => s.push_str(&format!(
            ". {} have numbers too precise for SQLite's, so they hold them as exact text: they compare and sort as numbers, arithmetic on them is rounded",
            many.join(", ")
        )),
    }
    s
}

/// A pin (or the refresh of one) under way, as the engine last reported it. The sidebar shows it
/// in Local from the moment it is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinning {
    pub name: String,
    pub connection_name: String,
    pub stage: PinStage,
    /// The user asked to stop it and the engine has not said it ended yet.
    pub cancelling: bool,
}

/// How far a pin under way is, where a finished one has its rows and age.
pub fn describe_progress(p: &Pinning) -> String {
    match p.stage {
        _ if p.cancelling => "cancelling…".to_string(),
        PinStage::Connecting => "connecting…".to_string(),
        PinStage::Running => "running…".to_string(),
        PinStage::Rows(n) => format!("{} rows…", thousands(n)),
    }
}

/// Whether a pin may not take `name`: SQLite keeps every table name that starts with `sqlite_`
/// to itself, and Local those that start with `_kvero`, their case ignored as SQLite ignores it
/// in a name.
fn reserved(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("_kvero") || lower.starts_with("sqlite_")
}

/// A table name for a pin of `sql`: the first table it reads from ([`first_table`]), else
/// `result`, made unique among `taken`. A name the form would refuse as reserved
/// (`sqlite_master`) gets `pin_` before it.
pub fn suggest_name(dialect: Engine, sql: &str, taken: &[String]) -> String {
    let base: String =
        first_table(dialect, sql).unwrap_or_else(|| "result".to_string()).to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    let base = if base.is_empty() { "result".to_string() } else { base };
    let base = if reserved(&base) { format!("pin_{base}") } else { base };
    if !taken.iter().any(|t| t.eq_ignore_ascii_case(&base)) {
        return base;
    }
    (2..).map(|n| format!("{base}_{n}")).find(|n| !taken.iter().any(|t| t.eq_ignore_ascii_case(n))).expect("a free name")
}

/// What a button of the pin form asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinButton {
    Cancel,
    /// Pin, or run it again and pin.
    Pin,
}

/// The form that pins the current result.
pub struct PinForm {
    dialog: FormDialog<PinButton>,
    pub connection: String,
    pub sql: String,
    pub tab: u64,
    /// The result's time range (Azure Monitor Logs): the pin is sent with the same fixed one.
    pub range: Option<kvero_core::driver::RunRange>,
    name: usize,
    trim: usize,
}

impl PinForm {
    /// The form for pinning the result of `sql` on `connection_name`. Pinning runs `sql` again,
    /// so the form shows it; SQL that is not a plain read (`writes`, with what the safety question
    /// says of its statements without a `WHERE`) does again what it did, and the form says so,
    /// naming a production (`protected`) connection, before the button runs it: this is the
    /// question of that run.
    pub fn new(tab: u64, connection: String, connection_name: &str, sql: String, name: &str, writes: Option<Vec<String>>, protected: bool) -> PinForm {
        let read = writes.is_none();
        let mut f = Form::new();
        let n = f.add_text("Table name", name);
        let trim = f.add_checkbox("Trim trailing spaces", false);
        f.add_button("Cancel", ButtonKind::Normal, PinButton::Cancel);
        if read {
            f.add_button("Pin", ButtonKind::Primary, PinButton::Pin);
        } else {
            // No primary button: Enter in the name presses Cancel, never a run that writes.
            f.add_button(&format!("Run it again on {connection_name} and pin"), ButtonKind::Destructive, PinButton::Pin);
        }
        // What runs again, where, and what that does; then what the checkbox is for.
        let mut blocks = vec![
            Block::Text(format!(
                "This runs again on {connection_name} and its whole result goes into a Local table, where a Local tab can join it with others:"
            )),
            Block::Listing(crate::safety::sql_excerpt(&sql)),
        ];
        if let Some(no_where) = writes {
            let prod = if protected { format!("{connection_name} is a production connection, and this") } else { "This".to_string() };
            blocks.push(Block::Text(format!("{prod} does more than read: pinning does it again.")));
            blocks.extend(no_where.into_iter().map(|l| Block::Text(format!("{l}."))));
        }
        blocks.push(Block::Text("Trimming trailing spaces helps padded char keys, which SQLite compares byte by byte.".into()));
        let mut dialog = FormDialog::new("Pin the result into Local", "", f);
        dialog.subtitle = connection_name.to_string();
        dialog.body = Body::new(blocks);
        dialog.keys = if read { vec![("Enter".into(), "pins".into()), ("Esc".into(), "cancels".into())] } else { vec![("Esc".into(), "cancels".into())] };
        dialog.width = 560.0;
        PinForm { dialog, connection, sql, tab, range: None, name: n, trim }
    }

    /// Input; what the window does about it.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<PinButton> {
        ModalReply::of_form(self.dialog.handle(ui, host, input), PinButton::Cancel)
    }

    pub fn name(&self) -> String {
        self.dialog.form.value(self.name).trim().to_string()
    }

    /// Types `name` into the name field.
    pub fn set_name(&mut self, name: &str) {
        self.dialog.form.set_value(self.name, name);
    }

    /// The name field takes the keyboard, its text selected.
    pub fn focus_name(&mut self, host: &mut dyn Host) {
        self.dialog.form.focus_field(host, self.name);
    }

    /// The label of the field with the keyboard, if a field has it.
    pub fn focused_field(&self) -> Option<&str> {
        self.dialog.form.focused_field().map(|i| self.dialog.form.label(i))
    }

    /// What is said under the name: why it will not do.
    pub fn name_message(&self) -> Option<&str> {
        self.dialog.form.message(self.name)
    }

    /// Says under the name why it will not do.
    pub fn name_problem(&mut self, problem: &str) {
        self.dialog.form.set_message(self.name, Some(problem), true);
    }

    /// Gives the keyboard to the name a pin was refused for, to be typed again at once.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// What the form says under its title: what runs again, and on what.
    pub fn message(&self) -> String {
        self.dialog.body.plain()
    }

    pub fn trim(&self) -> bool {
        self.dialog.form.checked(self.trim)
    }

    /// Says why the name will not do, or `None`.
    pub fn check(&mut self) -> bool {
        let n = self.name();
        let problem = if n.is_empty() {
            Some("a name is needed")
        } else if reserved(&n) {
            Some("this name is reserved")
        } else {
            None
        };
        self.dialog.form.set_message(self.name, problem, true);
        problem.is_none()
    }
}

form_overlay!(PinForm);

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn names_and_ages() {
        let taken = vec!["orders".to_string()];
        assert_eq!(suggest_name(Engine::Mssql, "SELECT * FROM dbo.Orders WHERE x = 1", &[]), "orders");
        assert_eq!(suggest_name(Engine::Mssql, "SELECT * FROM [dbo].[Orders]", &taken), "orders_2");
        assert_eq!(suggest_name(Engine::Postgres, "SELECT 1", &[]), "result");
        assert_eq!(suggest_name(Engine::Postgres, "select * from \"Kunden Liste\"", &[]), "kunden_liste");
        // The outermost FROM, not one in a CTE or a subquery.
        let cte = "WITH recent AS (SELECT * FROM orders WHERE day > 3) SELECT r.*, (SELECT max(x) FROM limits) FROM recent r";
        assert_eq!(suggest_name(Engine::Postgres, cte, &[]), "recent");
        assert_eq!(suggest_name(Engine::Mssql, "SELECT * FROM (SELECT * FROM dbo.Inner) AS x", &[]), "result");
        let mut p = Pinning { name: "orders".into(), connection_name: "ACME".into(), stage: PinStage::Rows(1_234_567), cancelling: false };
        assert_eq!(describe_progress(&p), "1,234,567 rows…");
        p.cancelling = true;
        assert_eq!(describe_progress(&p), "cancelling…");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(age(t, t + Duration::from_secs(5)), "just now");
        assert_eq!(age(t, t + Duration::from_secs(150)), "2 min");
        assert_eq!(age(t, t + Duration::from_secs(7300)), "2 h");
        assert_eq!(age(t, t + Duration::from_secs(200_000)), "2 d");
    }

    /// A KQL query's pin is named for the table it starts from, made a plain name.
    #[test]
    fn a_kql_pin_is_named_for_its_table() {
        assert_eq!(suggest_name(Engine::AzureLogs, "['My Logs_CL'] | take 5", &[]), "my_logs_cl");
        assert_eq!(suggest_name(Engine::AzureLogs, "print 1", &[]), "result");
    }

    /// SQLite keeps every name that starts with `sqlite_` to itself and Local keeps those that
    /// start with `_kvero`, their case ignored as SQLite ignores it in a name: the form refuses
    /// them in any case, and never suggests one.
    #[test]
    fn reserved_names_in_any_case() {
        let mut form = PinForm::new(1, "a".into(), "A", "SELECT 1".into(), "orders", None, false);
        assert!(form.check());
        for name in ["sqlite_x", "SQLITE_master", "Sqlite_Stat1", "_kvero_x", "_KVERO_pin_tmp_1"] {
            form.set_name(name);
            assert!(!form.check(), "{name}");
            assert_eq!(form.name_message(), Some("this name is reserved"), "{name}");
        }
        for (sql, taken) in [
            ("SELECT * FROM sqlite_master", vec![]),
            ("SELECT * FROM \"SQLITE_Stat1\"", vec![]),
            ("SELECT * FROM _kvero_x", vec![]),
            ("SELECT * FROM sqlite_master", vec!["pin_sqlite_master".to_string()]),
        ] {
            let name = suggest_name(Engine::Sqlite, sql, &taken);
            form.set_name(&name);
            assert!(form.check(), "{sql}: {name}");
            assert!(!taken.contains(&name), "{sql}: {name}");
        }
        assert_eq!(suggest_name(Engine::Sqlite, "SELECT * FROM sqlite_master", &[]), "pin_sqlite_master");
        assert_eq!(suggest_name(Engine::Sqlite, "SELECT * FROM sqlitex", &[]), "sqlitex");
    }

    /// Columns of exact text are told, when the pin is done and in its line in Local, and so is
    /// the time range it was sent with: the two times, or "set in query".
    #[test]
    fn exact_columns_are_told() {
        assert_eq!(pinned_note("orders", 1200, None, &[]), "Pinned orders: 1,200 rows in Local");
        let note = pinned_note("orders", 3, None, &["total".into()]);
        assert!(note.starts_with("Pinned orders: 3 rows in Local. total has numbers too precise for SQLite's"), "{note}");
        let note = pinned_note("orders", 3, None, &["total".into(), "fee".into()]);
        assert!(note.contains(". total, fee have numbers"), "{note}");
        let sent = kvero_core::driver::AbsoluteRange::parse("2026-12-03T08:00:00Z/2026-12-03T09:00:30Z");
        let range = RunRange { chosen: kvero_core::driver::TimeRange::parse("PT1H").unwrap(), sent };
        let note = pinned_note("requests", 3, Some(&range), &["total".into()]);
        assert!(note.starts_with("Pinned requests: 3 rows in Local. Time range: 2026-12-03 08:00:00 – 2026-12-03 09:00:30 UTC. total has"), "{note}");
        let t = SystemTime::UNIX_EPOCH;
        let mut p = PinInfo {
            name: "orders".into(),
            connection: "a".into(),
            connection_name: "A".into(),
            sql: String::new(),
            rows: 3,
            pinned_at: t,
            trim_trailing_spaces: false,
            exact_columns: Vec::new(),
            range: None,
            columns: Vec::new(),
            watch: None,
        };
        assert_eq!(describe(&p, t), "3 rows · just now");
        p.exact_columns = vec!["total".into()];
        assert_eq!(describe(&p, t), "3 rows · just now · exact text: total");
        p.range = Some(range);
        assert_eq!(describe(&p, t), "3 rows · just now · 2026-12-03 08:00:00 – 2026-12-03 09:00:30 UTC · exact text: total");
        p.range = Some(RunRange { chosen: kvero_core::driver::TimeRange::Query, sent: None });
        assert_eq!(describe(&p, t), "3 rows · just now · set in query · exact text: total");
    }
}
