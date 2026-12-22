//! The connection form: a new profile or one being edited, engine first, the port prefilled,
//! an SSH profile or `~/.ssh/config` alias, the MCP level with its own fields, and the lines of
//! a staged "Test" under it. Azure Monitor Logs has no server to name: its form asks for the
//! target and its ID instead (PLAN-APPINSIGHTS section 8).

use kvero_core::config::{
    AzureTargetKind, Cloud, ConnField, Connection, ConnectionsFile, DEFAULT_WAIT, DbAuth, Env, MAX_WAIT, McpAccess, Problem, Reach, TlsMode, generate_id,
};
use kvero_core::driver::{Engine, TimeRange};
use kvero_platform::picker::{FileType, Purpose, Request};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::widgets::form::{Choice, Form, FormAction};
use kvero_ui::widgets::form_dialog::{FormDialog, Step};
use kvero_ui::widgets::{ButtonKind, Host, Input, Overlay, Reply, Ui};

use super::prod_word::prod_word;
use super::{TestView, cap, show_problems};
use crate::browse::{BROWSE, complete_typed, is_browse_key, starts_at_saved, type_into};
use crate::colors::env_colors;
use crate::panel::ModalReply;

/// The form's width, logical: wider than other panels, for its fields in two columns.
const WIDTH: f32 = 640.0;

/// The environments as the form offers them.
const ENVS: [(Option<Env>, &str); 4] = [(None, "None"), (Some(Env::Dev), "dev"), (Some(Env::Staging), "staging"), (Some(Env::Prod), "prod: confirm writes")];

/// The hint in the host field. The host is seen from the SSH host only behind one; with SQL
/// Server's `instances` it says how to name one, SSH or not.
fn host_hint(instances: bool, behind_ssh: bool) -> &'static str {
    match (instances, behind_ssh) {
        (true, _) => "host or host\\INSTANCE",
        (false, true) => "as seen from the SSH host",
        (false, false) => "a name or an IP address",
    }
}

/// The MCP levels as the form offers them (PLAN-MCP section 9), in the order of [`McpAccess::ALL`].
const MCP_LABELS: [&str; 3] = ["off: not shown to MCP clients", "schema: describe, check and propose", "run: also explain and run, each approved here"];

/// What an MCP level lets a client do, as the form says it after the level's name.
pub fn mcp_says(level: McpAccess) -> &'static str {
    let label = McpAccess::ALL.into_iter().zip(MCP_LABELS).find(|(a, _)| *a == level).map_or("", |(_, l)| l);
    label.split_once(": ").map_or(label, |(_, says)| says)
}

/// A server's logins as the form offers them, in the order of [`DbAuth::ALL`]: the "Login"
/// choice has those of the engine ([`Engine::logins`]), and only an engine with more than one,
/// which is SQL Server.
const LOGINS: [(DbAuth, &str); 4] = [
    (DbAuth::Sql, "SQL login: user and password"),
    (DbAuth::Windows, "Windows: the user signed in to Windows"),
    (DbAuth::EntraCli, "Entra ID: the account signed in to the Azure CLI (az login)"),
    (DbAuth::EntraToken, "Entra ID: a token you paste"),
];

/// Said under an empty database field for an Entra ID login (PLAN-ENTRA section 5): without a
/// database the login goes to `master`, where such an account mostly has no login.
pub const ENTRA_DATABASE_NOTE: &str = "Most Entra ID accounts exist only in their database: give it here";

/// Said under the TLS choice for an Entra ID login, which offers `verify` alone.
const ENTRA_TLS_NOTE: &str = "Always checked for an Entra ID login: its token opens every database the account can reach";

/// What the schemas field holds for a profile that hides every schema (`mcp_schemas = []`).
const NO_SCHEMAS: &str = "none";

/// Azure Monitor Logs signs in through the Azure CLI only (PLAN-APPINSIGHTS section 4): its
/// choice says so, with nothing else to choose.
const AZURE_LOGINS: [(DbAuth, &str); 1] = [(DbAuth::EntraCli, "Entra ID (Azure CLI)")];

/// The targets as the form offers them. The ID field's label and hint follow the one chosen,
/// and the ID typed goes into the profile's `app_id` or `workspace` by it. The form keeps it
/// apart from the ID, so a target chosen before its ID is typed stays chosen when the form is
/// laid out again. A profile that names none gets an App Insights resource, whose tables the
/// portal's App Insights queries are written for ([`AzureTargetKind::of`]).
const TARGETS: [(AzureTargetKind, &str); 2] = [(AzureTargetKind::App, "App Insights resource"), (AzureTargetKind::Workspace, "Log Analytics workspace")];

/// The Azure clouds as the form offers them, in the order of [`Cloud::ALL`].
const CLOUDS: [(Cloud, &str); 2] = [(Cloud::Global, Cloud::Global.label()), (Cloud::China, Cloud::China.label())];

/// The ID field's label, as Azure's portal names the ID.
fn id_label(target: AzureTargetKind) -> &'static str {
    match target {
        AzureTargetKind::App => "Application ID",
        AzureTargetKind::Workspace => "Workspace ID",
    }
}

/// Where the ID is found: the hint under its field, and what a missing ID is told.
fn id_where(target: AzureTargetKind) -> &'static str {
    match target {
        AzureTargetKind::App => {
            "on the App Insights resource's \"API Access\" page, or from: az monitor app-insights component show --app <name> -g <group> --query appId"
        }
        AzureTargetKind::Workspace => "on the workspace's \"Overview\" page, as \"Workspace ID\"",
    }
}

/// Said under the MCP choice `run` for a SQL Server login with Entra ID.
const MCP_ENTRA_NOTE: &str = "An Entra ID login may be able to write through a group, which Kvero cannot check: every MCP run asks you, \
    and there are no grants. A SQL login that can only read can have them.";

/// Said under the MCP choice when a connection is first opened to the client.
pub const MCP_SETUP_NOTE: &str = "An MCP client needs the setup of `kvero mcp --print-config` once; \
    `kvero mcp --check-sandbox`, run by the client, checks that its sandbox keeps other ways to the data closed.";

/// What the SSH choice of the form stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshChoice {
    Direct,
    Profile(String),
    /// A `~/.ssh/config` alias with no profile yet: saving makes one of the same name.
    Alias(String),
}

/// The fields of the form as built for an engine: the choices by their typed handles, the
/// other fields of the profile by the field each shows.
#[derive(Clone, Debug)]
struct Fields {
    /// The text, number and checkbox fields, and the choices a problem is shown at (the SSH
    /// profile, the login, the time range), by the profile's field each shows, as `layout` adds
    /// them. Only what the form shows is here: a login without a user, an MCP level that is off,
    /// an engine without a server have fewer. The host field shows the SQL Server instance too,
    /// and the ID field of Azure Monitor Logs whichever of `app_id` and `workspace` the target
    /// takes, so each of those is here twice.
    shown: Vec<(ConnField, usize)>,
    engine: Choice<Engine>,
    env: Choice<Option<Env>>,
    ssh: Option<Choice<SshChoice>>,
    /// SQL Server's logins, or Azure Monitor Logs' one.
    auth: Option<Choice<DbAuth>>,
    tls: Option<Choice<TlsMode>>,
    /// Azure Monitor Logs: what it queries, in which cloud, and the time range new tabs start
    /// with.
    target: Option<Choice<AzureTargetKind>>,
    cloud: Option<Choice<Cloud>>,
    timespan: Option<Choice<TimeRange>>,
    /// The script before connecting: only a server's, as nothing of ours goes over the network
    /// before an API's requests or a file.
    before: Option<Choice<Option<String>>>,
    mcp: Choice<McpAccess>,
    /// What a test logs in with, which is no field of the profile: the password typed, which
    /// saving keeps, or a pasted Entra ID token, which is never stored.
    password: Option<usize>,
    token: Option<usize>,
}

impl Fields {
    /// The form's field that shows `field` of the profile, if the form has one.
    fn at(&self, field: ConnField) -> Option<usize> {
        self.shown.iter().find(|(f, _)| *f == field).map(|&(_, i)| i)
    }
}

/// What was typed into the form's secret fields, kept when it is laid out again: each goes back
/// into its own field only, so a pasted token never becomes a password that saving would keep.
#[derive(Default)]
struct Typed {
    password: Option<String>,
    token: Option<String>,
}

/// What a button of the connection form asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormButton {
    Test,
    /// Azure Monitor Logs: the list of the targets the Azure CLI's account can read, beside the
    /// ID field.
    Find,
    Ssh,
    /// The script form, for the script chosen before connecting or a new one.
    Script,
    /// The system's file dialog, for the file the form asks for.
    Browse,
    Cancel,
    Save,
}

/// The connection form: a new profile, or one being edited.
pub struct ConnForm {
    dialog: FormDialog<FormButton>,
    /// The profile as last read from the form; its id is fixed when the form opens, so a test
    /// and the saved profile share it (and with it the password typed).
    pub draft: Connection,
    /// The id of the profile being edited, `None` for a new one.
    pub editing: Option<String>,
    fields: Fields,
    pub ssh_choices: Vec<SshChoice>,
    /// The scripts the "Before connecting" choice offers.
    pub scripts: Vec<String>,
    pub test: Option<TestView>,
    /// The MCP level the profile had when the form opened: opening it to the client says what
    /// else is needed.
    mcp_before: McpAccess,
    /// Why the engine refused MCP runs on this connection, if it did.
    mcp_problem: Option<String>,
    /// The subscription `az` is asked by, with the account and tenant it came with: it goes with
    /// them only ([`ConnForm::read`]).
    subscription: Subscription,
    /// The Azure Monitor Logs target chosen, also while no ID is typed for it.
    target: AzureTargetKind,
    /// What the answer of "Find…" said under the ID field (nothing found, or why not), while
    /// it is there: typing an ID takes it away.
    find_said: Option<String>,
    /// The environment is the user's word, "None" too, given here or when the connection was
    /// saved: the form leaves it alone. Otherwise it follows the name, group and host.
    env_theirs: bool,
    /// A field that takes a file has Browse… beside it.
    browse: bool,
}

/// A profile's subscription with its cloud, account and tenant, as the form opened on them.
struct Subscription {
    id: Option<String>,
    cloud: Cloud,
    account: Option<String>,
    tenant: Option<String>,
}

impl Subscription {
    fn of(c: &Connection) -> Subscription {
        Subscription { id: c.subscription.clone(), cloud: c.cloud, account: c.account.clone(), tenant: c.tenant.clone() }
    }

    /// The subscription, as long as `c` is still for its cloud, account and tenant.
    fn for_profile(&self, c: &Connection) -> Option<String> {
        let word = |s: &Option<String>| s.as_deref().unwrap_or_default().trim().to_ascii_lowercase();
        self.id.clone().filter(|_| self.cloud == c.cloud && word(&self.account) == word(&c.account) && word(&self.tenant) == word(&c.tenant))
    }
}

impl ConnForm {
    /// The form for `c` (`editing` names it when it exists). `file` gives the SSH profiles,
    /// `aliases` the `~/.ssh/config` hosts without one.
    pub fn new(mut c: Connection, editing: Option<String>, file: &ConnectionsFile, aliases: &[String]) -> ConnForm {
        if c.id.is_empty() {
            let ids: Vec<&str> = file.connections().iter().map(|c| c.id.as_str()).collect();
            c.id = generate_id(&ids);
        }
        // An instance without a port asks the SQL Server Browser: its port field stays empty.
        if c.port.is_none() && c.instance().is_none() {
            c.port = c.engine.default_port();
        }
        let mut ssh_choices = ssh_choices(file, aliases);
        if let Some(s) = &c.ssh
            && !ssh_choices.iter().any(|x| matches!(x, SshChoice::Profile(n) | SshChoice::Alias(n) if n == s))
        {
            ssh_choices.push(SshChoice::Profile(s.clone()));
        }
        let scripts = script_names(file, c.before.as_deref());
        let title = if editing.is_some() { "Edit connection" } else { "New connection" };
        let mcp_before = c.mcp;
        let target = AzureTargetKind::of(&c);
        let (form, fields) = Self::layout(&c, editing.is_some(), &ssh_choices, &scripts, Typed::default(), target);
        let mut dialog = FormDialog::new(title, "", form);
        dialog.width = WIDTH;
        if editing.is_some() {
            dialog.subtitle = c.name.clone();
        }
        let subscription = Subscription::of(&c);
        // What was saved without an environment stays so.
        let env_theirs = editing.is_some() || c.env.is_some();
        let mut f = ConnForm {
            dialog,
            draft: c,
            editing,
            fields,
            ssh_choices,
            scripts,
            test: None,
            mcp_before,
            mcp_problem: None,
            subscription,
            target,
            find_said: None,
            env_theirs,
            browse: false,
        };
        f.notes_follow();
        f
    }

    fn ssh_label(c: &SshChoice) -> String {
        match c {
            SshChoice::Direct => "None: connect directly".to_string(),
            SshChoice::Profile(n) => n.clone(),
            SshChoice::Alias(a) => format!("{a}  (from ~/.ssh/config)"),
        }
    }

    /// The form for `c`'s engine and MCP level, with what was typed into the password field and
    /// pasted into the token field kept in each where there is one (never one in the other): three
    /// groups in two columns, in the order Tab goes. What the connection is (engine,
    /// environment, name, group); where the server is (host and port on one line, database,
    /// login, TLS), or the file of a SQLite database; how it is reached and who else sees it
    /// (SSH with its profile button beside it, MCP, read only). Azure Monitor Logs has its
    /// target in place of a server, `target` chosen, and a fourth group, "Advanced", last.
    fn layout(
        c: &Connection,
        editing: bool,
        ssh_choices: &[SshChoice],
        scripts: &[String],
        typed: Typed,
        target: AzureTargetKind,
    ) -> (Form<FormButton>, Fields) {
        let mut form = Form::new();
        let mut shown = Vec::new();
        form.set_columns(2);
        form.group("Connection");
        let engines: Vec<(Engine, &str)> = Engine::ALL.iter().map(|e| (*e, e.label())).collect();
        let engine = form.add_enum("Engine", &engines, &c.engine);
        let env = form.add_enum("Environment", &ENVS, &c.env);
        let name = form.add_text("Name", &c.name);
        form.set_placeholder(name, "ACME ERP prod");
        let group = form.add_text("Group", c.group.as_deref().unwrap_or(""));
        form.set_placeholder(group, "optional");
        shown.extend([(ConnField::Name, name), (ConnField::Group, group)]);

        let reach = c.engine.reach();
        let https = matches!(reach, Reach::Https { .. });
        let (mut auth, mut password, mut token, mut tls, mut target_choice, mut cloud, mut timespan) = (None, None, None, None, None, None, None);
        match reach {
            Reach::Https { .. } => {
                form.group("Target");
                target_choice = Some(form.add_enum("Target", &TARGETS, &target));
                let a = form.add_enum("Sign-in", &AZURE_LOGINS, &DbAuth::EntraCli);
                shown.push((ConnField::Auth, a.field()));
                auth = Some(a);
                let id = form.add_text(id_label(target), target.id(c).unwrap_or(""));
                form.set_placeholder(id, "a GUID, like 1b2c3d4e-5f60-4a7b-8c9d-0e1f2a3b4c5d");
                form.wide(id);
                // The targets the Azure CLI's account can read, to pick from instead of typing.
                form.add_side_button(id, "Find…", FormButton::Find);
                shown.extend([(ConnField::AppId, id), (ConnField::Workspace, id)]);
                let ranges = time_ranges(c);
                let options: Vec<(TimeRange, &str)> = ranges.iter().map(|(r, l)| (*r, l.as_str())).collect();
                let t = form.add_enum("Time range of new tabs", &options, &c.timespan());
                shown.push((ConnField::Timespan, t.field()));
                timespan = Some(t);
                let w = form.add_number("Server timeout in seconds", Some(i64::from(c.wait.unwrap_or(DEFAULT_WAIT))));
                form.set_placeholder(w, &format!("{DEFAULT_WAIT}; at most {MAX_WAIT}"));
                shown.push((ConnField::Wait, w));
            }
            Reach::File => {
                form.group("Server");
                let d = form.add_text("File", c.database.as_deref().unwrap_or(""));
                form.set_placeholder(d, "~/data/shop.sqlite");
                form.wide(d);
                shown.push((ConnField::Database, d));
            }
            Reach::Server { instances, outdated_tls, logins } => {
                form.group("Server");
                // A SQL Server instance is written into the host as in a connection string.
                let mut host = c.host.clone().unwrap_or_default();
                if let Some(i) = c.instance() {
                    host = format!("{host}\\{i}");
                }
                let h = form.add_text("Host and port", &host);
                form.set_placeholder(h, host_hint(instances, c.ssh.is_some()));
                let default = if c.instance().is_some() { None } else { c.engine.default_port() };
                let p = form.add_number("Port", c.port.or(default).map(i64::from));
                if instances {
                    // Empty for an instance: the SQL Server Browser gives its port.
                    form.set_placeholder(p, "auto");
                }
                form.beside(p, 72.0);
                let d = form.add_text("Database", c.database.as_deref().unwrap_or(""));
                shown.extend([(ConnField::Host, h), (ConnField::Instance, h), (ConnField::Port, p), (ConnField::Database, d)]);
                if logins.len() > 1 {
                    let offered: Vec<(DbAuth, &str)> = LOGINS.into_iter().filter(|(l, _)| logins.contains(l)).collect();
                    let a = form.add_enum("Login", &offered, &c.auth());
                    shown.push((ConnField::Auth, a.field()));
                    auth = Some(a);
                }
                let entra = c.auth().is_entra();
                if c.auth() == DbAuth::EntraCli {
                    Self::add_account_and_tenant(&mut form, c, &mut shown);
                } else if c.auth() == DbAuth::EntraToken {
                    let t = form.add_password("Token");
                    form.set_placeholder(t, "for Test; never stored");
                    if let Some(pasted) = &typed.token {
                        form.set_value(t, pasted);
                    }
                    token = Some(t);
                } else if c.uses_password() {
                    // A Windows login has neither: Windows signs it.
                    let u = form.add_text("User", c.user.as_deref().unwrap_or(""));
                    shown.push((ConnField::User, u));
                    let pw = form.add_password("Password");
                    form.set_placeholder(pw, if editing { "unchanged" } else { "asked when connecting" });
                    if let Some(typed) = &typed.password {
                        form.set_value(pw, typed);
                    }
                    password = Some(pw);
                }
                // An Entra ID login offers `verify` alone.
                let modes: Vec<(TlsMode, &str)> = TlsMode::ALL.iter().filter(|t| !entra || **t == TlsMode::Verify).map(|t| (*t, t.key())).collect();
                let mode = if entra { TlsMode::Verify } else { c.tls() };
                tls = Some(form.add_enum("TLS", &modes, &mode));
                // Only where this build has outdated TLS; elsewhere the profile's value is kept.
                if outdated_tls && !entra && kvero_engine::LEGACY_TLS {
                    let i = form.add_checkbox("Allow outdated TLS (TLS 1.0 and 1.1, old ciphers) for a server that knows nothing newer", c.tls_legacy);
                    form.wide(i);
                    shown.push((ConnField::TlsLegacy, i));
                }
            }
        }

        form.group("Access");
        let ssh = c.engine.uses(ConnField::Ssh).then(|| {
            let labels: Vec<String> = ssh_choices.iter().map(Self::ssh_label).collect();
            let options: Vec<(SshChoice, &str)> = ssh_choices.iter().cloned().zip(labels.iter().map(String::as_str)).collect();
            let chosen = match &c.ssh {
                None => SshChoice::Direct,
                Some(s) => {
                    ssh_choices.iter().find(|x| matches!(x, SshChoice::Profile(n) | SshChoice::Alias(n) if n == s)).cloned().unwrap_or(SshChoice::Direct)
                }
            };
            let choice = form.add_enum("SSH", &options, &chosen);
            form.add_side_button(choice.field(), "SSH profile…", FormButton::Ssh);
            shown.push((ConnField::Ssh, choice.field()));
            choice
        });
        let before = c.engine.uses(ConnField::Before).then(|| {
            let choice = add_script_choice(&mut form, scripts, &c.before);
            form.add_side_button(choice.field(), "Script…", FormButton::Script);
            choice
        });
        let levels: Vec<(McpAccess, &str)> = McpAccess::ALL.into_iter().zip(MCP_LABELS).collect();
        let mcp = form.add_enum("MCP", &levels, &c.mcp);
        // The query APIs only read: a read-only session would change nothing there.
        if c.engine.uses(ConnField::ReadOnly) {
            shown.push((ConnField::ReadOnly, form.add_checkbox("Read only", c.read_only)));
        }
        if c.mcp != McpAccess::Off {
            // Azure Monitor Logs' table groups take the schema level (PLAN-APPINSIGHTS section 6).
            let label = match c.engine {
                Engine::Mysql => "MCP databases",
                Engine::AzureLogs => "MCP groups",
                _ => "MCP schemas",
            };
            // An empty list hides every schema; an empty field means all of them.
            let listed = match &c.mcp_schemas {
                None => String::new(),
                Some(l) if l.is_empty() => NO_SCHEMAS.to_string(),
                Some(l) => l.join(", "),
            };
            let schemas = form.add_text(label, &listed);
            // A workspace's groups depend on its metadata (often one, named after it).
            let like = if https { "all; or only these groups, as the tree names them; or none" } else { "all; or only these, like dbo, sales; or none" };
            form.set_placeholder(schemas, like);
            form.wide(schemas);
            shown.push((ConnField::McpSchemas, schemas));
            // A table of Azure Monitor Logs has no code around it to show.
            if c.engine.uses(ConnField::McpDetails) {
                let details = form.add_checkbox("MCP clients see defaults, checks, comments and view bodies", c.mcp_details);
                form.wide(details);
                shown.push((ConnField::McpDetails, details));
            }
            let counts = form.add_checkbox("MCP clients get row counts of their runs", c.mcp_counts);
            form.wide(counts);
            shown.push((ConnField::McpCounts, counts));
        }

        // What few change: the Azure cloud, whom `az` signs in as and for which tenant, and the
        // API host and its CA, which only tests set, so they show only once the profile has them.
        if https {
            form.group("Advanced");
            let choice = form.add_enum("Azure cloud", &CLOUDS, &c.cloud);
            shown.push((ConnField::Cloud, choice.field()));
            cloud = Some(choice);
            Self::add_account_and_tenant(&mut form, c, &mut shown);
            if let Some(e) = &c.endpoint {
                shown.push((ConnField::Endpoint, form.add_text("API endpoint", e)));
            }
            if let Some(ca) = &c.tls_ca {
                shown.push((ConnField::TlsCa, form.add_text("CA certificates", ca)));
            }
        }
        // Test is set apart from the answers, at the footer's left.
        form.add_button_left("Test", ButtonKind::Normal, FormButton::Test);
        form.add_button("Cancel", ButtonKind::Normal, FormButton::Cancel);
        form.add_button("Save", ButtonKind::Primary, FormButton::Save);
        let fields = Fields { shown, engine, env, ssh, auth, tls, target: target_choice, cloud, timespan, before, mcp, password, token };
        (form, fields)
    }

    /// The account and tenant fields of a login through the Azure CLI, both optional.
    fn add_account_and_tenant(form: &mut Form<FormButton>, c: &Connection, shown: &mut Vec<(ConnField, usize)>) {
        let a = form.add_text("Account", c.account.as_deref().unwrap_or(""));
        form.set_placeholder(a, "optional: whom az must be signed in as");
        let t = form.add_text("Tenant", c.tenant.as_deref().unwrap_or(""));
        form.set_placeholder(t, "optional: a domain or GUID; else az's default");
        shown.extend([(ConnField::Account, a), (ConnField::Tenant, t)]);
    }

    /// Lays the form out again for the draft's engine and MCP level. A password typed into the
    /// form so far stays: it is in no profile, so laying the form out again would lose it.
    fn build(&mut self) {
        let typed = Typed { password: self.password(), token: self.token() };
        let (form, fields) = Self::layout(&self.draft, self.editing.is_some(), &self.ssh_choices, &self.scripts, typed, self.target);
        self.dialog.form = form;
        self.fields = fields;
        self.add_browse();
        self.find_said = None;
        self.notes_follow();
    }

    /// The notes under the TLS and MCP choices and the ID field, the environment the form sets
    /// itself, and the test's lines, as the form is now.
    fn notes_follow(&mut self) {
        self.env_follows();
        self.tls_note();
        self.database_note();
        self.id_note();
        self.mcp_note();
        self.update_notes();
    }

    /// Input; what the window does about it. Changes that only change the form (another engine
    /// or MCP level lays it out again, the SSH and TLS choices set the notes) are done here.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<FormButton> {
        let file = self.file_field().and_then(|f| self.fields.at(f));
        if self.browse && file.is_some() && is_browse_key(input) && !self.dialog.form.choice_open() {
            return ModalReply::Act(FormButton::Browse);
        }
        if complete_typed(&mut self.dialog.form, file, input) {
            self.changed(host, file.unwrap_or_default());
            return ModalReply::Redraw(true);
        }
        let reply = self.dialog.handle(ui, host, input);
        // "None" picked again from its list is a choice too, though nothing changed.
        if self.dialog.form.take_picked() == Some(self.fields.env.field()) {
            self.env_chosen();
        }
        match reply {
            Reply::Action(FormAction::Changed(i)) => {
                self.changed(host, i);
                ModalReply::Redraw(true)
            }
            r => ModalReply::of_form(r, FormButton::Cancel),
        }
    }

    /// The field that takes a file, if the form shows one: a SQLite database, or the CA
    /// certificates of an API's test server. Both are files of this computer.
    pub fn file_field(&self) -> Option<ConnField> {
        let database = (self.draft.engine.reach() == Reach::File).then_some(ConnField::Database);
        [database, Some(ConnField::TlsCa)].into_iter().flatten().find(|f| self.fields.at(*f).is_some())
    }

    /// Puts Browse… beside the field that takes a file, now and as the form is laid out again:
    /// this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.add_browse();
    }

    fn add_browse(&mut self) {
        if let Some(i) = self.file_field().filter(|_| self.browse).and_then(|f| self.fields.at(f)) {
            self.dialog.form.add_side_button(i, BROWSE, FormButton::Browse);
            // A path and the button share the row.
            self.dialog.form.wide(i);
        }
    }

    /// The system's dialog for the form's file, starting in `folder` when its field is empty.
    pub fn file_request(&self, folder: &std::path::Path) -> Option<Request> {
        let field = self.file_field()?;
        let (folder, name) = starts_at_saved(&self.dialog.form.value(self.fields.at(field)?), folder);
        let (title, types) = match field {
            ConnField::TlsCa => ("Choose the CA certificates", FileType::new("Certificates", &["pem", "crt", "cer"])),
            _ => ("Choose a SQLite file", FileType::new("SQLite databases", &["sqlite", "sqlite3", "db", "db3", "s3db"])),
        };
        Some(Request { purpose: Purpose::Open, title: title.into(), folder: Some(folder), name, types: vec![types], owner: None })
    }

    /// Puts the file chosen into its field, as if `path` were typed.
    pub fn choose_file(&mut self, host: &mut dyn Host, path: &str) {
        let Some(i) = self.file_field().and_then(|f| self.fields.at(f)) else { return };
        self.dialog.form.focus_field(host, i);
        type_into(&mut self.dialog.form, i, path);
        self.dialog.form.set_message(i, None, false);
        self.changed(host, i);
    }

    /// Says `text` under the field that takes a file, an error or not; `None` takes it away.
    pub fn say_at_file(&mut self, text: Option<&str>, error: bool) {
        if let Some(i) = self.file_field().and_then(|f| self.fields.at(f)) {
            self.dialog.form.set_message(i, text, error);
        }
    }

    /// Field `i` changed: what follows from it.
    fn changed(&mut self, host: &mut dyn Host, i: usize) {
        let fl = &self.fields;
        let is = |c: Option<usize>| c == Some(i);
        let names = [ConnField::Name, ConnField::Group, ConnField::Host].into_iter().any(|f| is(fl.at(f)));
        let lays_out = [
            Some(fl.engine.field()),
            Some(fl.mcp.field()),
            fl.auth.as_ref().map(Choice::field),
            fl.target.as_ref().map(Choice::field),
            fl.cloud.as_ref().map(Choice::field),
        ];
        if lays_out.contains(&Some(i)) {
            self.relayout();
            // Each of these choices comes before the fields it brings or takes, so it keeps its
            // place.
            self.refocus(host, i);
        } else if is(fl.ssh.as_ref().map(Choice::field)) {
            self.ssh_changed();
        } else if is(fl.tls.as_ref().map(Choice::field)) {
            self.tls_note();
        } else if is(fl.at(ConnField::Host)) {
            self.host_changed();
        } else if is(fl.at(ConnField::Database)) {
            self.database_note();
        } else if is(fl.at(ConnField::AppId)) {
            self.id_note();
        } else if i == fl.env.field() {
            self.env_chosen();
        }
        if names {
            self.env_follows();
        }
    }

    /// Sets the environment to prod while the name, group or host has a word for it
    /// ([`prod_word`]), saying why under the choice, and back once none has. Only as long as the
    /// user chose none: everything that protects production hangs on it.
    fn env_follows(&mut self) {
        if self.env_theirs {
            return;
        }
        let (fl, f) = (&self.fields, &mut self.dialog.form);
        let said = [(ConnField::Name, "name"), (ConnField::Group, "group"), (ConnField::Host, "host")]
            .into_iter()
            .find_map(|(field, what)| Some(format!("Set because the {what} says \"{}\"", prod_word(&f.value(fl.at(field)?))?)));
        f.set(&fl.env, &said.as_ref().map(|_| Env::Prod));
        f.set_message(fl.env.field(), said.as_deref(), false);
    }

    /// The user chose the environment: it is theirs from now on.
    fn env_chosen(&mut self) {
        self.env_theirs = true;
        self.dialog.form.set_message(self.fields.env.field(), None, false);
    }

    /// The form opened on a copy of a connection, which is given its name now. It keeps the
    /// environment it copied; without one, a name, group or host that now comes to say
    /// production sets it as in a new connection. One that said so already was saved without it.
    pub fn is_copy(&mut self) {
        let says = [ConnField::Name, ConnField::Group, ConnField::Host]
            .into_iter()
            .filter_map(|f| self.fields.at(f))
            .any(|i| prod_word(&self.dialog.form.value(i)).is_some());
        if self.draft.env.is_none() && !says {
            self.env_theirs = false;
        }
    }

    /// A choice that decides which fields the form has changed: the engine, SQL Server's login,
    /// the target or cloud of Azure Monitor Logs, or the MCP level. The form is read and laid out
    /// again for it, keeping what each field held (a password typed too), so that what the choice
    /// takes away comes back with it. Another engine takes the port along: one that was the old
    /// engine's default (or empty) becomes the new one's, but for a SQL Server instance, whose
    /// port the SQL Server Browser gives. Another engine, target or cloud drops a test's steps,
    /// which were of the one before.
    fn relayout(&mut self) {
        let (engine, target, cloud) = (self.draft.engine, self.target, self.draft.cloud);
        let mut c = self.read();
        if c.engine != engine && (c.port.is_none() || c.port == engine.default_port()) {
            c.port = if c.instance().is_some() { None } else { c.engine.default_port() };
        }
        if c.engine != engine || self.target != target || c.cloud != cloud {
            self.test = None;
        }
        self.draft = c;
        self.build();
    }

    /// Typing `host\INSTANCE` empties a port field that holds the default port: the default
    /// instance has that one, and a named instance's port is the SQL Server Browser's to give.
    fn host_changed(&mut self) {
        let (Some(h), Some(p)) = (self.fields.at(ConnField::Host), self.fields.at(ConnField::Port)) else { return };
        let f = &mut self.dialog.form;
        let default = self.draft.engine.default_port().map(i64::from);
        if self.draft.engine.uses(ConnField::Instance) && f.value(h).contains('\\') && f.number(p) == default {
            f.set_value(p, "");
        }
    }

    /// The form was laid out again while it had the keyboard: field `i` has it again.
    fn refocus(&mut self, host: &mut dyn Host, i: usize) {
        self.dialog.set_focused(host, true);
        self.dialog.form.focus_field(host, i);
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.form.focused_button()
    }

    /// The name field takes the keyboard with its text selected (as Duplicate opens it).
    pub fn focus_name(&mut self, host: &mut dyn Host) {
        if let Some(i) = self.fields.at(ConnField::Name) {
            self.dialog.form.focus_field(host, i);
        }
    }

    /// The label of the field with the keyboard, if a field has it.
    pub fn focused_field(&self) -> Option<&str> {
        self.dialog.form.focused_field().map(|i| self.dialog.form.label(i))
    }

    /// The host and port fields' text as shown.
    pub fn host_and_port(&self) -> Option<(String, String)> {
        let f = &self.dialog.form;
        Some((f.value(self.fields.at(ConnField::Host)?), f.value(self.fields.at(ConnField::Port)?)))
    }

    /// The labels of the fields shown, in the order Tab goes through them.
    pub fn labels(&self) -> Vec<&str> {
        self.dialog.form.labels()
    }

    /// What the field labelled `label` holds as shown (a choice's option, a box's "true" or
    /// "false") and the message under it; `None` when the form shows no such field.
    pub fn field(&self, label: &str) -> Option<(String, Option<&str>)> {
        let f = &self.dialog.form;
        let i = f.find(label)?;
        Some((f.value(i), f.message(i)))
    }

    /// The hint in the empty text field labelled `label`, for tests.
    pub fn hint(&mut self, label: &str) -> Option<String> {
        let f = &mut self.dialog.form;
        let i = f.find(label)?;
        Some(f.field_input(i).placeholder().to_string())
    }

    /// What the form says under its title: a problem that fits no field, or why it was not saved.
    pub fn message(&self) -> &str {
        &self.dialog.message
    }

    pub fn set_message(&mut self, message: String) {
        self.dialog.message = message;
    }

    /// The panel the form is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<FormButton> {
        &self.dialog
    }

    /// The steps of the test as the form shows them over its footer.
    pub fn steps(&self) -> &[Step] {
        &self.dialog.steps
    }

    /// Types `name` into the name field.
    pub fn set_name(&mut self, name: &str) {
        if let Some(i) = self.fields.at(ConnField::Name) {
            self.dialog.form.set_value(i, name);
        }
    }

    /// Types `password` into the password field, if the engine has one.
    pub fn set_password(&mut self, password: &str) {
        if let Some(i) = self.fields.password {
            self.dialog.form.set_value(i, password);
        }
    }

    /// Says under the MCP choice why MCP runs on this connection are refused (a SQL
    /// Server login that can write, or that nothing shows to only read).
    pub fn mcp_problem(&mut self, why: &str) {
        self.mcp_problem = Some(why.to_string());
        self.mcp_note();
    }

    /// The note under the MCP choice: why the engine refused the login; else that every run on it
    /// asks ([`Connection::mcp_every_run_asks`]), and what is left to set up.
    fn mcp_note(&mut self) {
        let i = self.fields.mcp.field();
        if let Some(why) = self.mcp_problem.as_deref().filter(|_| self.draft.mcp == McpAccess::Run) {
            let why = format!("MCP runs are refused here: {why}");
            return self.dialog.form.set_message(i, Some(&why), true);
        }
        let asks = (self.draft.mcp == McpAccess::Run && self.draft.mcp_every_run_asks()).then_some(MCP_ENTRA_NOTE);
        let setup = (self.draft.mcp != McpAccess::Off && self.mcp_before == McpAccess::Off).then_some(MCP_SETUP_NOTE);
        let notes: Vec<&str> = asks.into_iter().chain(setup).collect();
        self.dialog.form.set_message(i, (!notes.is_empty()).then(|| notes.join(" ")).as_deref(), false);
    }

    /// The SSH choice changed. The host field's hint follows it, and the TLS choice shows the mode
    /// in effect: for a profile that names none, the default for the new SSH choice
    /// ([`Connection::default_tls`]), so a profile saved without touching TLS keeps no `tls` line.
    fn ssh_changed(&mut self) {
        let c = self.read();
        if let Some(tls) = &self.fields.tls {
            self.dialog.form.set(tls, &c.tls());
        }
        if let Some(h) = self.fields.at(ConnField::Host) {
            self.dialog.form.set_placeholder(h, host_hint(c.engine.uses(ConnField::Instance), c.ssh.is_some()));
        }
        self.tls_note();
    }

    /// Says under an empty database field that an Entra ID login most likely needs one. Only
    /// this hint is put there or taken away: a problem Save showed at the field stays.
    fn database_note(&mut self) {
        let Some(i) = self.fields.at(ConnField::Database) else { return };
        let empty = self.dialog.form.value(i).trim().is_empty();
        let wanted = empty && self.draft.engine == Engine::Mssql && self.draft.auth().is_entra();
        let shown = self.dialog.form.message(i);
        if wanted && shown.is_none() {
            self.dialog.form.set_message(i, Some(ENTRA_DATABASE_NOTE), false);
        } else if !wanted && shown == Some(ENTRA_DATABASE_NOTE) {
            self.dialog.form.set_message(i, None, false);
        }
    }

    /// Says under an empty ID field of an Azure Monitor Logs profile where the ID is found; once
    /// there is one, the form is shorter without it. As with the database's hint, only this hint
    /// is put there or taken away: a problem Save showed at the field stays.
    fn id_note(&mut self) {
        let Some(i) = self.fields.at(ConnField::AppId) else { return };
        let hint = cap(id_where(self.target));
        let empty = self.dialog.form.value(i).trim().is_empty();
        let shown = self.dialog.form.message(i);
        if !empty && shown.is_some() && shown == self.find_said.as_deref() {
            self.find_said = None;
            self.dialog.form.set_message(i, None, false);
        } else if empty && shown.is_none() {
            self.dialog.form.set_message(i, Some(&hint), false);
        } else if !empty && shown == Some(hint.as_str()) {
            self.dialog.form.set_message(i, None, false);
        }
    }

    /// Says `message` under the ID field: what "Find…" found when it found nothing to choose
    /// from, or (`error`) why it could not list anything. Typing an ID takes it away.
    pub fn find_said(&mut self, message: &str, error: bool) {
        let Some(i) = self.fields.at(ConnField::AppId) else { return };
        self.dialog.form.set_message(i, Some(message), error);
        self.find_said = Some(message.to_string());
    }

    /// What "Find…" goes by is fine to go: the cloud, the account and tenant, the SSH profile,
    /// the endpoint and CA file. What is wrong there is shown at its field, as Save shows it;
    /// the rest of the profile (the ID it is to find, the name, the wait) need not be right yet.
    pub fn validate_find(&mut self, file: &ConnectionsFile) -> bool {
        const USED: [ConnField; 6] = [ConnField::Cloud, ConnField::Account, ConnField::Tenant, ConnField::Ssh, ConnField::Endpoint, ConnField::TlsCa];
        let c = self.profile();
        let alias = matches!(self.ssh_choice(), SshChoice::Alias(_));
        // What the last "Find…" said goes with the other messages.
        self.find_said = None;
        let problems: Vec<Problem> = file
            .validate_connection(&c)
            .into_iter()
            .filter(|p| p.conn_field().is_some_and(|f| USED.contains(&f)) && !(alias && p.conn_field() == Some(ConnField::Ssh)))
            .collect();
        !self.show_problems_of(&problems, false)
    }

    /// Fills in the target chosen from the list of "Find…": its kind, its ID, and its name when
    /// the form has none yet. A test's steps go when the target is another, as they were of the
    /// one before. The ID field takes the keyboard.
    pub fn fill_target(&mut self, host: &mut dyn Host, kind: AzureTargetKind, id: &str, name: &str) {
        let mut c = self.read();
        if self.target != kind || kind.id(&c).map(str::trim) != Some(id) {
            self.test = None;
        }
        self.target = kind;
        (c.app_id, c.workspace) = match kind {
            AzureTargetKind::App => (Some(id.to_string()), None),
            AzureTargetKind::Workspace => (None, Some(id.to_string())),
        };
        if c.name.trim().is_empty() {
            c.name = name.to_string();
        }
        self.draft = c;
        self.build();
        if let Some(i) = self.fields.at(ConnField::AppId) {
            self.refocus(host, i);
        }
    }

    /// Says under the TLS choice what a mode without a certificate check leaves open.
    fn tls_note(&mut self) {
        let Some(choice) = &self.fields.tls else { return };
        if self.draft.auth().is_entra() {
            let i = choice.field();
            return self.dialog.form.set_message(i, Some(ENTRA_TLS_NOTE), false);
        }
        let tls = self.dialog.form.get(choice);
        let direct = matches!(self.ssh_choice(), SshChoice::Direct);
        let note = match tls {
            TlsMode::Prefer | TlsMode::Require if direct => Some("The certificate is not checked: anyone in the network path can take the login"),
            TlsMode::Prefer | TlsMode::Require => Some("The certificate is not checked: the tunnel protects the way to the SSH host only"),
            TlsMode::Off if direct => Some("No TLS: the login and the data go over the network in the clear"),
            _ => None,
        };
        let i = choice.field();
        self.dialog.form.set_message(i, note, false);
    }

    /// Ticks "Allow outdated TLS", as the user allowed it with "save" during the form's test:
    /// saving the form keeps it.
    pub fn allow_legacy_tls(&mut self) {
        if let Some(i) = self.fields.at(ConnField::TlsLegacy) {
            self.dialog.form.set_checked(i, true);
        }
        self.draft.tls_legacy = true;
    }

    /// The SSH choice made in the form.
    pub fn ssh_choice(&self) -> SshChoice {
        self.fields.ssh.as_ref().map_or(SshChoice::Direct, |c| self.dialog.form.get(c))
    }

    /// The script chosen before connecting, if any.
    pub fn script_choice(&self) -> Option<String> {
        self.fields.before.as_ref().and_then(|c| self.dialog.form.get(c))
    }

    /// The password typed, if any. Saving keeps it.
    pub fn password(&self) -> Option<String> {
        self.fields.password.map(|i| self.dialog.form.value(i)).filter(|p| !p.is_empty())
    }

    /// The Entra ID token pasted, if any. Only a test takes it; saving does not keep it.
    pub fn token(&self) -> Option<String> {
        self.fields.token.map(|i| self.dialog.form.value(i).trim().to_string()).filter(|t| !t.is_empty())
    }

    /// What a test logs in with besides the profile: the password typed, or the token pasted.
    pub fn test_secret(&self) -> Option<String> {
        self.password().or_else(|| self.token())
    }

    /// Reads the form into the draft and returns it. Only the fields the form shows are read:
    /// what it does not show for the engine it is laid out for (another engine's fields, the
    /// user of a Windows login) stays in the draft as it was, so choosing that engine or login
    /// again finds it ([`ConnForm::profile`] leaves it out). The fields are read as of the
    /// engine they were laid out for, and the engine chosen is taken last: a change of engine
    /// reads the form it leaves as that form meant it.
    pub fn read(&mut self) -> Connection {
        if let Some(t) = &self.fields.target {
            self.target = self.dialog.form.get(t);
        }
        let (f, fl, target) = (&self.dialog.form, &self.fields, self.target);
        // The TLS choice shows the draft's mode in effect. A profile that names none names one
        // only once the choice shows another: the user chose it.
        let shown = self.draft.tls();
        let mut c = self.draft.clone();
        for &(field, i) in &fl.shown {
            let text = || Some(f.value(i).trim().to_string()).filter(|s| !s.is_empty());
            match field {
                ConnField::Name => c.name = text().unwrap_or_default(),
                ConnField::Group => c.group = text(),
                ConnField::Database => c.database = text(),
                ConnField::User => c.user = text(),
                ConnField::Account => c.account = text(),
                ConnField::Tenant => c.tenant = text(),
                ConnField::Endpoint => c.endpoint = text(),
                ConnField::TlsCa => c.tls_ca = text(),
                ConnField::Host => {
                    c.host = text();
                    // SQL Server's form writes an instance into the host, as a connection string
                    // does.
                    if c.engine.uses(ConnField::Instance) {
                        c.instance = None;
                        if let Some((h, i)) = c.host.as_deref().and_then(|h| h.split_once('\\')) {
                            let (h, i) = (h.trim().to_string(), i.trim().to_string());
                            c.host = (!h.is_empty()).then_some(h);
                            c.instance = (!i.is_empty()).then_some(i);
                        }
                    }
                }
                ConnField::Port => c.port = f.number(i).and_then(|n| u16::try_from(n).ok()).filter(|&p| p > 0),
                // The ID goes under the target chosen; the other is left out.
                ConnField::AppId => {
                    (c.app_id, c.workspace) = match target {
                        AzureTargetKind::App => (text(), None),
                        AzureTargetKind::Workspace => (None, text()),
                    }
                }
                ConnField::Wait => {
                    // The default is left out unless the profile named it. A number that is no
                    // timeout is kept, so the form still shows it when laid out again, and saving
                    // says why not.
                    let typed = f.value(i).trim().parse::<u16>().ok();
                    c.wait = typed.filter(|&w| c.wait.is_some() || w != DEFAULT_WAIT);
                }
                ConnField::McpSchemas => {
                    let text = f.value(i);
                    let list: Vec<String> = text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                    c.mcp_schemas = if text.trim().eq_ignore_ascii_case(NO_SCHEMAS) { Some(Vec::new()) } else { (!list.is_empty()).then_some(list) };
                }
                ConnField::McpDetails => c.mcp_details = f.checked(i),
                ConnField::McpCounts => c.mcp_counts = f.checked(i),
                ConnField::ReadOnly => c.read_only = f.checked(i),
                ConnField::TlsLegacy => c.tls_legacy = f.checked(i),
                // Read with the host field or the ID's, or by their choices below.
                _ => {}
            }
        }
        c.env = f.get(&fl.env);
        c.mcp = f.get(&fl.mcp);
        if let Some(ssh) = &fl.ssh {
            c.ssh = match f.get(ssh) {
                SshChoice::Direct => None,
                SshChoice::Profile(n) | SshChoice::Alias(n) => Some(n),
            };
        }
        // Azure Monitor Logs' sign-in offers the Azure CLI alone, which says nothing: the login
        // SQL Server had stays for going back to it.
        if let Some(auth) = fl.auth.as_ref().filter(|_| c.engine.logins().len() > 1) {
            c.auth = f.get(auth);
        }
        if let Some(tls) = &fl.tls {
            if c.auth().is_entra() {
                // Always `verify`, which is the default of these logins: a mode that checks
                // nothing, from before, is dropped rather than written.
                if c.tls.is_some_and(|t| t != TlsMode::Verify) {
                    c.tls = None;
                }
            } else {
                let chosen = f.get(tls);
                if c.tls.is_some() || chosen != shown {
                    c.tls = Some(chosen);
                }
            }
        }
        if let Some(b) = &fl.before {
            c.before = f.get(b);
        }
        if let Some(cloud) = &fl.cloud {
            c.cloud = f.get(cloud);
        }
        // The form has no field for the subscription, which `az` is asked by before the tenant
        // and account: with another of these typed, or another cloud chosen, it would still
        // bring the old ones' token.
        c.subscription = self.subscription.for_profile(&c);
        if let Some(ts) = &fl.timespan {
            // As with TLS: a profile that names no range names one only once another is chosen.
            let chosen = f.get(ts);
            if c.timespan.is_some() || chosen != c.timespan() {
                c.timespan = Some(chosen);
            }
        }
        c.engine = f.get(&fl.engine);
        self.draft = c.clone();
        c
    }

    /// The profile as the form gives it: the draft without what its engine has no use for
    /// ([`Connection::without_unused`]), which the draft keeps while the form is open, so that
    /// the file keeps no value the form hid. What validation checks, a test connects with and
    /// Save writes.
    pub fn profile(&mut self) -> Connection {
        let mut c = self.read();
        c.without_unused();
        c
    }

    /// The profile to save: the default port is left out of the file, but for an instance,
    /// where no port means asking the SQL Server Browser.
    pub fn to_save(&mut self) -> Connection {
        let mut c = self.profile();
        if c.port == c.engine.default_port() && c.instance.is_none() {
            c.port = None;
        }
        c
    }

    /// Shows `problems` at their fields and returns whether any stops saving. Every field shown
    /// for the profile loses what an earlier check said there.
    pub fn show_problems(&mut self, problems: &[Problem]) -> bool {
        self.show_problems_of(problems, true)
    }

    /// [`ConnForm::show_problems`], with the check of the wait (Azure Monitor Logs) only where
    /// `wait` says: "Find…" does not use it.
    fn show_problems_of(&mut self, problems: &[Problem], wait: bool) -> bool {
        let fl = &self.fields;
        let cleared: Vec<usize> = fl.shown.iter().map(|&(_, i)| i).collect();
        let at = |p: &Problem| p.conn_field().and_then(|field| fl.at(field));
        // A missing ID is told where it is found, as the hint under the field said: the file's
        // words for it (`app_id`, `workspace`) are not the form's.
        let missing = fl.at(ConnField::AppId).is_some_and(|i| self.dialog.form.value(i).trim().is_empty());
        let target = self.target;
        let problems: Vec<Problem> = problems
            .iter()
            .cloned()
            .map(|mut p| {
                if missing && matches!(p.conn_field(), Some(ConnField::AppId | ConnField::Workspace)) {
                    p.message = format!("missing; {}", id_where(target));
                }
                p
            })
            .collect();
        let mut stops = show_problems(&mut self.dialog, "", &cleared, fl.at(ConnField::Port), &problems, at);
        if let Some(i) = fl.at(ConnField::Wait).filter(|_| wait)
            && let Some(m) = wait_problem(&self.dialog.form, i)
        {
            self.dialog.form.set_message(i, Some(&m), true);
            stops = true;
        }
        // The hints go where no problem is shown.
        self.database_note();
        self.id_note();
        stops
    }

    /// Gives the keyboard to the first field a save or a test was refused for: in a form scrolled
    /// away from it, it comes into view.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// Validates the profile against `file` and shows what is wrong; whether it can be saved.
    /// A `~/.ssh/config` alias without a profile yet is fine: saving makes one.
    pub fn validate(&mut self, file: &ConnectionsFile) -> bool {
        let c = self.profile();
        let alias = matches!(self.ssh_choice(), SshChoice::Alias(_));
        let problems: Vec<Problem> = file.validate_connection(&c).into_iter().filter(|p| !(alias && p.conn_field() == Some(ConnField::Ssh))).collect();
        !self.show_problems(&problems)
    }

    /// The SSH profiles changed (the SSH form saved one): the choice is offered again, with
    /// `select` chosen when given.
    pub fn set_ssh_profiles(&mut self, file: &ConnectionsFile, aliases: &[String], select: Option<String>) {
        let mut c = self.read();
        if let Some(s) = select {
            c.ssh = Some(s);
        }
        self.draft = c;
        self.ssh_choices = ssh_choices(file, aliases);
        self.build();
    }

    /// The scripts of `file` to choose from, `select` chosen (the one the script form saved).
    pub fn set_scripts(&mut self, file: &ConnectionsFile, select: Option<String>) {
        let mut c = self.read();
        if let Some(s) = select {
            c.before = Some(s);
        }
        self.scripts = script_names(file, c.before.as_deref());
        self.draft = c;
        self.build();
    }

    /// The test's steps above the footer, as the test is now.
    pub fn update_notes(&mut self) {
        self.dialog.steps = self.test.as_ref().map(TestView::steps).unwrap_or_default();
    }
}

impl Overlay for ConnForm {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.dialog.set_focused(host, focused);
    }

    /// Draws the form, the environments' choice with each one's colour (the theme's, which
    /// may have changed since the form opened).
    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        let dots = ENVS.iter().map(|(e, _)| e.map(|e| env_colors(ui.theme, e).env)).collect();
        self.dialog.form.set_dots(self.fields.env.field(), dots);
        self.dialog.draw(c, ui, window);
    }
}

/// The names of `file`'s scripts, and `named` too if the file has no script of that name: the
/// form shows what the profile names, and saving says what is wrong with it.
pub(super) fn script_names(file: &ConnectionsFile, named: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> = file.scripts().iter().map(|s| s.name.clone()).collect();
    if let Some(n) = named
        && !names.iter().any(|s| s == n)
    {
        names.push(n.to_string());
    }
    names
}

/// The "Before connecting" choice of the connection and SSH profile forms: none, or one of
/// `scripts`, `chosen` chosen.
pub(super) fn add_script_choice<B: Copy>(form: &mut Form<B>, scripts: &[String], chosen: &Option<String>) -> Choice<Option<String>> {
    let values: Vec<Option<String>> = std::iter::once(None).chain(scripts.iter().cloned().map(Some)).collect();
    let labels: Vec<&str> = std::iter::once("None").chain(scripts.iter().map(String::as_str)).collect();
    let options: Vec<(Option<String>, &str)> = values.into_iter().zip(labels).collect();
    form.add_enum("Before connecting", &options, chosen)
}

/// The problem of a timeout field's text, if it is no timeout: from a second to [`MAX_WAIT`],
/// the longest Azure Monitor works on a query. Empty is the default.
fn wait_problem(form: &Form<FormButton>, i: usize) -> Option<String> {
    let v = form.value(i);
    match v.trim() {
        "" => None,
        v if v.parse::<u32>().is_ok_and(|n| (1..=u32::from(MAX_WAIT)).contains(&n)) => None,
        _ => Some(format!("a number of seconds from 1 to {MAX_WAIT}")),
    }
}

/// The time ranges the form offers new tabs of an Azure Monitor Logs profile: the presets,
/// "set in query", and the profile's own when it is none of those (a duration or two times
/// written into the file), so that opening the form changes nothing.
fn time_ranges(c: &Connection) -> Vec<(TimeRange, String)> {
    let mut ranges = TimeRange::PRESETS.to_vec();
    ranges.push(TimeRange::Query);
    if !ranges.contains(&c.timespan()) {
        ranges.push(c.timespan());
    }
    ranges.into_iter().map(|r| (r, cap(&r.label()))).collect()
}

/// What the SSH choice offers: a direct connection, the profiles, and the `~/.ssh/config`
/// aliases that have none.
fn ssh_choices(file: &ConnectionsFile, aliases: &[String]) -> Vec<SshChoice> {
    let mut choices = vec![SshChoice::Direct];
    choices.extend(file.ssh_profiles().iter().map(|p| SshChoice::Profile(p.name.clone())));
    for a in aliases {
        if file.ssh_profile(a).is_none() {
            choices.push(SshChoice::Alias(a.clone()));
        }
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::file;

    /// Opening a connection to MCP lays the form out again: the password typed before stays,
    /// and a profile that hides every schema keeps doing so through the form.
    #[test]
    fn the_mcp_fields_come_and_go_without_losing_anything() {
        let f = file();
        let mut c = Connection::new(Engine::Postgres);
        c.mcp_schemas = Some(Vec::new());
        let mut form = ConnForm::new(c, None, &f, &[]);
        assert!(form.fields.at(ConnField::McpSchemas).is_none(), "off: no MCP fields");
        form.dialog.form.set_value(form.fields.password.unwrap(), "hunter2");
        form.dialog.form.set_choice(form.fields.mcp.field(), 1);
        form.relayout();
        assert_eq!(form.password().as_deref(), Some("hunter2"));
        assert_eq!(form.dialog.form.message(form.fields.mcp.field()), Some(MCP_SETUP_NOTE));
        let schemas = form.fields.at(ConnField::McpSchemas).unwrap();
        assert_eq!(form.dialog.form.value(schemas), "none");
        assert_eq!(form.read().mcp_schemas, Some(Vec::new()), "still hiding every schema");
        form.dialog.form.set_value(schemas, "crm, sales ,");
        assert_eq!(form.read().mcp_schemas, Some(vec!["crm".to_string(), "sales".to_string()]));
        form.dialog.form.set_value(schemas, " ");
        assert_eq!(form.read().mcp_schemas, None, "empty: all of them");
        assert_eq!(form.read().mcp, McpAccess::Schema);
    }

    /// Engine first, the port follows the engine unless it was changed, the SSH choice holds
    /// profiles and aliases, and SQLite has no host fields.
    #[test]
    fn form_follows_the_engine() {
        let f = file();
        let mut form = ConnForm::new(Connection::new(Engine::Postgres), None, &f, &["bastion".to_string(), "acme-jump".to_string()]);
        assert_eq!(form.fields.engine.field(), 0, "engine first");
        assert!(!form.draft.id.is_empty(), "an id from the start");
        assert_eq!(form.dialog.form.number(form.fields.at(ConnField::Port).unwrap()), Some(5432));
        assert_eq!(form.ssh_choices, [SshChoice::Direct, SshChoice::Profile("acme-jump".into()), SshChoice::Alias("bastion".into())]);
        form.dialog.form.set_choice(form.fields.engine.field(), 1);
        form.relayout();
        assert_eq!(form.dialog.form.number(form.fields.at(ConnField::Port).unwrap()), Some(1433));
        // A port of one's own stays.
        form.dialog.form.set_value(form.fields.at(ConnField::Port).unwrap(), "14335");
        form.dialog.form.set_choice(form.fields.engine.field(), 2);
        form.relayout();
        assert_eq!(form.dialog.form.number(form.fields.at(ConnField::Port).unwrap()), Some(14335));
        form.dialog.form.set_choice(form.fields.engine.field(), 3);
        form.relayout();
        assert!(form.fields.at(ConnField::Host).is_none() && form.fields.ssh.is_none());
        assert_eq!(form.dialog.form.button(0), Some(FormButton::Test), "Test first, set apart at the left");
        assert_eq!(form.dialog.form.button(1), Some(FormButton::Cancel), "the SSH profile button is beside the SSH choice, which SQLite has not");
        // Validation from core, at the fields.
        assert!(!form.validate(&f));
    }

    /// SQL Server's form has a login choice under the database; the Windows login takes the
    /// user and password fields away and saves `auth = "windows"` with the user as it was, and
    /// the SQL login brings them back holding it. Other engines have no choice, and a profile
    /// moved to one leaves the Windows login behind.
    #[test]
    fn the_windows_login_takes_no_user_or_password() {
        let mut f = file();
        let mut c = f.connection("k3f9q2").unwrap().clone();
        c.user = Some("report".into());
        let mut form = ConnForm::new(c.clone(), Some(c.id.clone()), &f, &[]);
        let auth = form.fields.auth.as_ref().unwrap().field();
        assert_eq!(Some(auth), form.fields.at(ConnField::Database).map(|d| d + 1), "under the database");
        assert_eq!(form.dialog.form.choice(auth), 0, "a SQL login");
        assert!(form.fields.at(ConnField::User).is_some() && form.fields.password.is_some());

        form.dialog.form.set_choice(auth, 1);
        form.relayout();
        assert!(form.fields.at(ConnField::User).is_none() && form.fields.password.is_none());
        assert_eq!(form.password(), None);
        let saved = form.to_save();
        assert_eq!((saved.auth, saved.user.as_deref()), (DbAuth::Windows, Some("report")));
        f.update_connection(saved).unwrap();
        assert!(f.to_toml().contains("auth = \"windows\""), "{}", f.to_toml());

        let auth = form.fields.auth.as_ref().unwrap().field();
        form.dialog.form.set_choice(auth, 0);
        form.relayout();
        assert_eq!(form.dialog.form.value(form.fields.at(ConnField::User).unwrap()), "report");
        form.dialog.form.set_choice(auth, 1);
        form.relayout();

        form.dialog.form.set_choice(form.fields.engine.field(), 0);
        form.relayout();
        assert!(form.fields.auth.is_none() && form.fields.at(ConnField::User).is_some());
        assert_eq!(form.to_save().auth, DbAuth::Sql);
    }

    /// The Entra ID logins (PLAN-ENTRA section 6). Through the Azure CLI: no user or password,
    /// an account and a tenant instead, both optional and saved; TLS offers `verify` alone and
    /// says why, and "Allow outdated TLS" is gone; an empty database gets the hint. A pasted
    /// token: a token field whose value goes with a test but is no password, so saving keeps
    /// nothing of it. Back to a SQL login, the user is there again.
    #[test]
    fn the_entra_logins_bring_their_own_fields() {
        let mut f = file();
        let mut c = f.connection("k3f9q2").unwrap().clone();
        c.user = Some("report".into());
        c.database = None;
        // Azure's name, which an Entra ID login needs (the sample's host is an IP address).
        c.host = Some("erp.database.windows.net".into());
        let mut form = ConnForm::new(c.clone(), Some(c.id.clone()), &f, &[]);
        let auth = form.fields.auth.as_ref().unwrap().field();
        let database = form.fields.at(ConnField::Database).unwrap();
        assert_eq!(form.fields.at(ConnField::TlsLegacy).is_some(), kvero_engine::LEGACY_TLS, "only where this build has it");

        form.dialog.form.set_choice(auth, 2);
        form.relayout();
        assert!(form.fields.at(ConnField::User).is_none() && form.fields.password.is_none() && form.fields.token.is_none());
        assert!(form.fields.at(ConnField::TlsLegacy).is_none(), "no outdated TLS for a token");
        let tls = form.fields.tls.as_ref().unwrap().field();
        assert_eq!((form.dialog.form.choice(tls), form.dialog.form.message(tls)), (0, Some(ENTRA_TLS_NOTE)), "verify alone, behind SSH too");
        assert_eq!(form.dialog.form.message(database), Some(ENTRA_DATABASE_NOTE));
        form.dialog.form.set_value(database, "shop");
        form.database_note();
        assert_eq!(form.dialog.form.message(database), None, "a database given: no hint");
        // A problem shown at the field is not the hint's to take away or cover.
        form.dialog.form.set_message(database, Some("a problem Save found"), true);
        form.dialog.form.set_value(database, "");
        form.database_note();
        assert_eq!(form.dialog.form.message(database), Some("a problem Save found"));
        form.show_problems(&[]);
        assert_eq!(form.dialog.form.message(database), Some(ENTRA_DATABASE_NOTE), "the hint again once no problem is there");
        form.dialog.form.set_value(database, "shop");
        form.database_note();
        form.dialog.form.set_value(form.fields.at(ConnField::Account).unwrap(), " ann@contoso.com ");
        form.dialog.form.set_value(form.fields.at(ConnField::Tenant).unwrap(), "contoso.onmicrosoft.com");
        let saved = form.to_save();
        assert_eq!(
            (saved.auth, saved.account.as_deref(), saved.tenant.as_deref()),
            (DbAuth::EntraCli, Some("ann@contoso.com"), Some("contoso.onmicrosoft.com"))
        );
        assert_eq!((saved.tls, saved.tls()), (None, TlsMode::Verify));
        assert!(form.validate(&f), "{}", form.message());
        // An IP address instead of the server's name is not saved.
        let host = form.fields.at(ConnField::Host).unwrap();
        let name = form.dialog.form.value(host).to_string();
        form.dialog.form.set_value(host, "10.0.4.12");
        assert!(!form.validate(&f));
        assert_eq!(form.dialog.form.message(host), Some(kvero_core::config::ENTRA_NEEDS_A_NAME));
        form.dialog.form.set_value(host, &name);
        assert!(form.validate(&f), "{}", form.message());
        f.update_connection(saved).unwrap();
        let written = f.to_toml();
        assert!(written.contains("auth = \"entra-cli\"\ntenant = \"contoso.onmicrosoft.com\"\naccount = \"ann@contoso.com\""), "{written}");

        let auth = form.fields.auth.as_ref().unwrap().field();
        form.dialog.form.set_choice(auth, 3);
        form.relayout();
        let token = form.fields.token.unwrap();
        assert!(form.fields.at(ConnField::Account).is_none() && form.fields.password.is_none());
        form.dialog.form.set_value(token, "eyJ0eXAi.pasted.x");
        assert_eq!((form.password(), form.test_secret().as_deref()), (None, Some("eyJ0eXAi.pasted.x")), "a test takes it, saving does not");
        form.relayout();
        assert_eq!(form.token().as_deref(), Some("eyJ0eXAi.pasted.x"), "kept through laying the form out again");
        assert_eq!(form.to_save().auth, DbAuth::EntraToken);

        let auth = form.fields.auth.as_ref().unwrap().field();
        form.dialog.form.set_choice(auth, 0);
        form.relayout();
        assert_eq!(form.dialog.form.value(form.fields.at(ConnField::User).unwrap()), "report");
        assert_eq!(form.password(), None, "the token does not become a password");
        assert_eq!(form.to_save().account.as_deref(), Some("ann@contoso.com"), "kept for going back");

        form.dialog.form.set_choice(form.fields.engine.field(), 0);
        form.relayout();
        let other = form.to_save();
        assert_eq!((other.engine, other.account, other.tenant), (Engine::Postgres, None, None), "only SQL Server has them");
    }

    /// `run` for a SQL Server login with Entra ID says that every run asks, as long as both are
    /// chosen, beside what is left to set up; an Azure Monitor Logs resource, which only reads, does
    /// not. That the engine refused the login counts for more.
    #[test]
    fn an_entra_login_says_that_every_mcp_run_asks() {
        let mut c = Connection::new(Engine::Mssql);
        c.auth = DbAuth::EntraCli;
        let mut form = ConnForm::new(c.clone(), None, &file(), &[]);
        let note = |form: &ConnForm| form.dialog.form.message(form.fields.mcp.field()).map(str::to_string);
        let both = format!("{MCP_ENTRA_NOTE} {MCP_SETUP_NOTE}");
        for (level, says) in [(2, both.as_str()), (1, MCP_SETUP_NOTE), (2, both.as_str())] {
            form.dialog.form.set_choice(form.fields.mcp.field(), level);
            form.relayout();
            assert_eq!(note(&form).as_deref(), Some(says));
        }
        let auth = form.fields.auth.as_ref().unwrap().field();
        form.dialog.form.set_choice(auth, 0);
        form.relayout();
        assert_eq!((form.to_save().auth, note(&form).as_deref()), (DbAuth::Sql, Some(MCP_SETUP_NOTE)));

        c.mcp = McpAccess::Run;
        let mut open = ConnForm::new(c, None, &file(), &[]);
        assert_eq!(note(&open).as_deref(), Some(MCP_ENTRA_NOTE), "set up before");
        open.mcp_problem("it can write");
        assert_eq!(note(&open).as_deref(), Some("MCP runs are refused here: it can write"));
        let mut logs = Connection::new(Engine::AzureLogs);
        logs.mcp = McpAccess::Run;
        assert_eq!(note(&ConnForm::new(logs, None, &file(), &[])), None);
    }

    /// A listed resource saved as a profile names the subscription `az` is asked by, which the
    /// form does not show: typing another tenant or account takes it out, as it would still
    /// decide the token; typing the old one again brings it back.
    #[test]
    fn a_subscription_goes_with_its_tenant_and_account() {
        let (tenant, sub) = ("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222");
        let mut c = Connection::new(Engine::AzureLogs);
        c.name = "shop-ai".into();
        c.app_id = Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
        (c.tenant, c.account, c.subscription) = (Some(tenant.into()), Some("ann@contoso.com".into()), Some(sub.into()));
        let mut form = ConnForm::new(c, None, &file(), &[]);
        assert_eq!(form.to_save().subscription.as_deref(), Some(sub), "untouched, it stays");
        for (field, was, other) in [(ConnField::Tenant, tenant, "fabrikam.com"), (ConnField::Account, "ann@contoso.com", "bob@fabrikam.com")] {
            let i = form.fields.at(field).unwrap();
            for changed in [other, ""] {
                form.dialog.form.set_value(i, changed);
                // Laid out again, the form still knows it.
                form.relayout();
                assert_eq!(form.to_save().subscription, None, "{field:?} = {changed:?}");
            }
            form.dialog.form.set_value(i, &was.to_uppercase());
            assert_eq!(form.to_save().subscription.as_deref(), Some(sub));
            form.dialog.form.set_value(i, was);
        }
        let cloud = form.fields.cloud.as_ref().unwrap().field();
        form.dialog.form.set_choice(cloud, 1);
        form.relayout();
        let other = form.to_save();
        assert_eq!((other.cloud, other.subscription), (CLOUDS[1].0, None), "another cloud has other subscriptions");
        let cloud = form.fields.cloud.as_ref().unwrap().field();
        form.dialog.form.set_choice(cloud, 0);
        assert_eq!(form.to_save().subscription.as_deref(), Some(sub));
    }

    /// Azure Monitor Logs, chosen as the engine of a form filled in for PostgreSQL: the server's
    /// fields go, from the form and from the profile; the target, its ID with the hint where it
    /// is found, the Azure CLI's sign-in, the time range and the timeout come, and the cloud,
    /// account and tenant under "Advanced". The ID typed stays when the target changes, and goes
    /// into the profile under the target chosen. Back to PostgreSQL, nothing of it is left.
    #[test]
    fn azure_monitor_logs_asks_for_a_target_instead_of_a_server() {
        let f = file();
        let mut form = ConnForm::new(Connection::new(Engine::Postgres), None, &f, &[]);
        form.dialog.form.set_value(form.fields.at(ConnField::Host).unwrap(), "db.shop");
        form.dialog.form.set_value(form.fields.at(ConnField::Database).unwrap(), "shop");
        form.dialog.form.set_value(form.fields.at(ConnField::User).unwrap(), "report");
        form.dialog.form.set_choice(form.fields.engine.field(), 4);
        form.relayout();
        assert_eq!(form.draft.engine, Engine::AzureLogs);
        assert_eq!(
            form.labels(),
            [
                "Engine", "Environment", "Name", "Group", "Target", "Sign-in", "Application ID", "Time range of new tabs", "Server timeout in seconds", "SSH",
                "MCP", "Azure cloud", "Account", "Tenant"
            ]
        );
        assert_eq!(form.field("Azure cloud").unwrap().0, "Global Azure");
        let id = form.fields.at(ConnField::AppId).unwrap();
        assert_eq!(form.dialog.form.message(id), Some(cap(id_where(AzureTargetKind::App)).as_str()));
        assert_eq!(form.field("Time range of new tabs").unwrap().0, "Last 24 hours");
        assert_eq!(form.field("Server timeout in seconds").unwrap().0, "180");
        form.dialog.form.set_value(id, " bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb ");
        let c = form.to_save();
        assert_eq!((c.host, c.port, c.database, c.user, c.tls), (None, None, None, None, None));
        assert_eq!((c.auth, c.app_id.as_deref(), c.workspace), (DbAuth::EntraCli, Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"), None));
        assert_eq!((c.timespan, c.wait), (None, None), "the defaults are not written");

        // The ID was a workspace's: the target follows, the ID stays.
        form.dialog.form.set_choice(form.fields.target.as_ref().unwrap().field(), 1);
        form.relayout();
        let id = form.fields.at(ConnField::AppId).unwrap();
        assert_eq!(form.dialog.form.label(id), "Workspace ID");
        assert_eq!(form.dialog.form.value(id), "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
        assert_eq!(form.dialog.form.message(id), None, "an ID is there: no hint");
        form.dialog.form.set_value(id, "");
        form.id_note();
        assert_eq!(form.dialog.form.message(id), Some(cap(id_where(AzureTargetKind::Workspace)).as_str()), "the workspace's");
        form.dialog.form.set_value(id, "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb");
        form.id_note();
        let c = form.to_save();
        assert_eq!((c.app_id, c.workspace.as_deref()), (None, Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb")));
        form.dialog.form.set_value(form.fields.at(ConnField::Tenant).unwrap(), "contoso.onmicrosoft.com");
        assert_eq!(form.to_save().tenant.as_deref(), Some("contoso.onmicrosoft.com"));

        form.dialog.form.set_choice(form.fields.engine.field(), 0);
        form.relayout();
        let c = form.to_save();
        assert_eq!((c.app_id, c.workspace, c.tenant, c.auth), (None, None, None, DbAuth::Sql));
        assert!(form.fields.at(ConnField::Host).is_some() && form.fields.target.is_none());
    }

    /// Another engine chosen, and then the first one again, leaves the profile as it was, for
    /// every pair of engines: the form keeps what the other engine has no use for (a server's
    /// fields through Azure Monitor Logs, its target, time range and timeout through a server,
    /// SQL Server's instance and logins through the others, the SSH host, host, port and user
    /// through SQLite) until it is saved. Only what is saved and checked leaves it out.
    #[test]
    fn another_engine_and_back_keeps_everything() {
        let f = file();
        let base = |engine: Engine| Connection { id: "c1".into(), name: "Shop".into(), group: Some("ACME".into()), ..Connection::new(engine) };
        let server = |engine: Engine| Connection {
            ssh: Some("acme-jump".into()),
            host: Some("db.shop".into()),
            port: Some(6432),
            database: Some("shop".into()),
            user: Some("report".into()),
            read_only: true,
            tls: Some(TlsMode::Require),
            mcp: McpAccess::Schema,
            mcp_schemas: Some(vec!["sales".into()]),
            mcp_details: true,
            ..base(engine)
        };
        let profiles = [
            server(Engine::Postgres),
            server(Engine::Mysql),
            // An instance whose port the SQL Server Browser gives, a Windows login, outdated TLS.
            Connection { instance: Some("SQL2019".into()), port: None, auth: DbAuth::Windows, tls_legacy: true, ssh: None, ..server(Engine::Mssql) },
            Connection {
                auth: DbAuth::EntraCli,
                account: Some("ann@contoso.com".into()),
                tenant: Some("contoso.onmicrosoft.com".into()),
                tls: None,
                ..server(Engine::Mssql)
            },
            Connection { database: Some("~/data/shop.sqlite".into()), read_only: true, ..base(Engine::Sqlite) },
            Connection {
                app_id: Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into()),
                timespan: TimeRange::parse("PT4H"),
                wait: Some(300),
                tenant: Some("contoso.onmicrosoft.com".into()),
                endpoint: Some("https://127.0.0.1:8443".into()),
                tls_ca: Some("/tmp/ca.pem".into()),
                ..base(Engine::AzureLogs)
            },
        ];
        let choose = |form: &mut ConnForm, e: Engine| {
            form.dialog.form.set(&form.fields.engine, &e);
            form.relayout();
        };
        for p in &profiles {
            let saved = ConnForm::new(p.clone(), Some(p.id.clone()), &f, &[]).to_save();
            assert!(f.validate_connection(&saved).is_empty(), "{:?}: {:?}", p.engine, f.validate_connection(&saved));
            for other in Engine::ALL.into_iter().filter(|e| *e != p.engine) {
                let mut form = ConnForm::new(p.clone(), Some(p.id.clone()), &f, &[]);
                form.dialog.form.set_value(form.fields.at(ConnField::Name).unwrap(), "Shop typed");
                choose(&mut form, other);
                // While on `other`, saving leaves out what `other` hid (such as `read_only` and
                // `mcp_details` on Azure Monitor Logs), while SQLite keeps and shows `read_only`.
                let mid = form.to_save();
                if other == Engine::AzureLogs {
                    assert!(!mid.read_only && !mid.mcp_details, "{:?} -> AzureLogs keeps hidden flags", p.engine);
                } else if other == Engine::Sqlite {
                    assert!(form.fields.at(ConnField::ReadOnly).is_some(), "SQLite shows Read only");
                }
                choose(&mut form, p.engine);
                let after = form.to_save();
                assert_eq!(after, Connection { name: "Shop typed".into(), ..saved.clone() }, "{:?} to {other:?} and back", p.engine);
                assert!(form.validate(&f), "{:?} to {other:?} and back: {}", p.engine, form.message());
            }
        }
    }

    /// A target chosen before its ID is typed stays chosen when the form is laid out again (the
    /// profile cannot say it yet), and a missing ID is told where it is found.
    #[test]
    fn an_azure_target_is_kept_without_its_id() {
        let f = file();
        let mut form = ConnForm::new(Connection::new(Engine::AzureLogs), None, &f, &[]);
        form.set_name("Shop telemetry");
        form.dialog.form.set_choice(form.fields.target.as_ref().unwrap().field(), 1);
        form.relayout();
        form.dialog.form.set_choice(form.fields.mcp.field(), 1);
        form.relayout();
        assert_eq!(form.target, AzureTargetKind::Workspace);
        // The tools take it as any other engine: the setup note, its groups and row counts, and
        // no code around its tables to show.
        assert_eq!(form.field("MCP").unwrap().1, Some(MCP_SETUP_NOTE));
        assert!(form.field("MCP groups").is_some() && form.fields.at(ConnField::McpCounts).is_some());
        assert!(form.fields.at(ConnField::McpDetails).is_none());
        assert!(!form.validate(&f));
        let id = form.fields.at(ConnField::AppId).unwrap();
        assert_eq!(form.dialog.form.message(id), Some("missing; on the workspace's \"Overview\" page, as \"Workspace ID\""));
    }

    /// TLS left at its default follows the SSH choice, so a new profile behind SSH is saved
    /// without a `tls` line; one chosen by hand stays. Modes that check nothing say so.
    #[test]
    fn tls_follows_the_ssh_choice_until_chosen() {
        let f = file();
        let mut form = ConnForm::new(Connection::new(Engine::Postgres), None, &f, &[]);
        let (ssh, tls) = (form.fields.ssh.as_ref().unwrap().field(), form.fields.tls.as_ref().unwrap().field());
        let at = |m: TlsMode| TlsMode::ALL.iter().position(|t| *t == m).unwrap();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Verify), "verify without SSH");
        form.dialog.form.set_choice(ssh, 1);
        form.ssh_changed();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Prefer));
        let saved = form.to_save();
        assert_eq!(saved.tls(), saved.default_tls());
        assert_eq!(saved.tls, None, "names no mode");
        assert!(form.dialog.form.message(tls).is_some_and(|m| m.contains("SSH host only")));
        // Back to a direct connection: verify again.
        form.dialog.form.set_choice(ssh, 0);
        form.ssh_changed();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Verify));
        assert!(form.dialog.form.message(tls).is_none());
        // Chosen by hand, it stays whatever SSH is chosen.
        form.dialog.form.set_choice(tls, at(TlsMode::Require));
        form.tls_note();
        assert!(form.dialog.form.message(tls).is_some_and(|m| m.contains("network path")));
        form.dialog.form.set_choice(ssh, 1);
        form.ssh_changed();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Require));
    }

    /// An existing profile whose file names no TLS mode is saved through the form, SSH taken
    /// away, without a `tls` line; choosing the mode it shows by hand changes nothing, choosing
    /// another one is written.
    #[test]
    fn an_edited_profile_naming_no_tls_mode_names_none() {
        let mut f = file();
        let c = f.connection("k3f9q2").unwrap().clone();
        let mut form = ConnForm::new(c.clone(), Some(c.id.clone()), &f, &[]);
        let (ssh, tls) = (form.fields.ssh.as_ref().unwrap().field(), form.fields.tls.as_ref().unwrap().field());
        let at = |m: TlsMode| TlsMode::ALL.iter().position(|t| *t == m).unwrap();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Prefer), "behind SSH");
        form.dialog.form.set_choice(ssh, 0);
        form.ssh_changed();
        assert_eq!(form.dialog.form.choice(tls), at(TlsMode::Verify));
        let saved = form.to_save();
        assert_eq!((saved.ssh.as_deref(), saved.tls), (None, None));
        f.update_connection(saved).unwrap();
        assert!(!f.to_toml().contains("tls"), "{}", f.to_toml());

        form.dialog.form.set_choice(tls, at(TlsMode::Verify));
        assert_eq!(form.to_save().tls, None, "the mode it showed");
        form.dialog.form.set_choice(tls, at(TlsMode::Prefer));
        form.tls_note();
        assert_eq!(form.to_save().tls, Some(TlsMode::Prefer));
        f.update_connection(form.to_save()).unwrap();
        assert!(f.to_toml().contains("tls = \"prefer\""), "{}", f.to_toml());
    }
}
