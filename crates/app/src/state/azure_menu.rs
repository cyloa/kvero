//! The Azure view's menus (PLAN-AZURE-VIEW section 3): a row's, and the view header's. Their
//! settings (environment, MCP, hiding, the SSH host and the script before connecting) are
//! written at the row's own level of `[azure.<cloud>]` (section 8), where everything under it
//! inherits them; a host's table names the tenant the server is listed in. A setting with
//! choices opens a second menu at the same place, each choice checked as it is set there and
//! "Inherit" with what it comes to; its first item goes back.

use std::time::Instant;

use kvero_core::config::azure::{AzField, AzScope, AzSettings, AzValue, CloudConfig, ItemKind, Listing, ResourceKey, SubEntry, inherited, is_built};
use kvero_core::config::{Cloud, Env, McpAccess};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};

use super::AppState;
use super::menu::{MenuCmd, Scope, scoped};
use crate::azure_tree::{from_level, new_tenant};
use crate::connections::{EditError, mcp_says};
use crate::sidebar::{AzNode, AzRow, Row, Section};

/// Which setting a second menu chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AzChoice {
    Env,
    Mcp,
    Ssh,
    Before,
}

impl AzChoice {
    /// The key of a table it writes.
    fn field(self) -> AzField {
        match self {
            AzChoice::Env => AzField::Env,
            AzChoice::Mcp => AzField::Mcp,
            AzChoice::Ssh => AzField::Ssh,
            AzChoice::Before => AzField::Before,
        }
    }

    /// The second menu's title.
    fn title(self) -> &'static str {
        match self {
            AzChoice::Env => "Environment",
            AzChoice::Mcp => "MCP access",
            AzChoice::Ssh => "SSH host",
            AzChoice::Before => "Script before connecting",
        }
    }

    /// What holds where nothing sets it.
    fn unset(self) -> &'static str {
        match self {
            AzChoice::Env => "no environment",
            AzChoice::Mcp => "off",
            AzChoice::Ssh => "no SSH host: it connects directly",
            AzChoice::Before => "no script",
        }
    }
}

/// A menu item.
fn item(label: &str, hint: &str, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, hint), cmd)
}

/// A choice, checked when it is what is set.
fn checked(label: &str, on: bool, cmd: MenuCmd) -> Entry<MenuCmd> {
    checked_why(label, on, "", cmd)
}

/// A choice with a line under it saying what it comes to.
fn checked_why(label: &str, on: bool, why: &str, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, "").checked(on).why(why), cmd)
}

/// What MCP level `level` lets a client do at `scope`. Listed SQL databases sign in with Entra ID,
/// so every run on them asks ([`Connection::mcp_every_run_asks`]).
///
/// [`Connection::mcp_every_run_asks`]: kvero_core::config::Connection::mcp_every_run_asks
fn az_mcp_says(level: McpAccess, scope: &AzScope) -> String {
    match (level, scope) {
        (McpAccess::Run, AzScope::Server { .. } | AzScope::Database { .. }) => format!("{}, without grants", mcp_says(level)),
        (McpAccess::Run, AzScope::View | AzScope::Tenant(_) | AzScope::Subscription(_)) => format!("{}; no grants on SQL databases", mcp_says(level)),
        _ => mcp_says(level).to_string(),
    }
}

/// The table `scope` writes, as the file has it now.
fn settings_at<'c>(cfg: &'c CloudConfig, scope: &AzScope) -> Option<&'c AzSettings> {
    match scope {
        AzScope::View => Some(&cfg.view),
        AzScope::Tenant(t) => cfg.tenant(t),
        AzScope::Subscription(s) => cfg.subscription(s),
        AzScope::Target { id, .. } => cfg.resource(&ResourceKey::Target(id.to_ascii_lowercase())),
        // A host's table counts only for the tenant it names.
        AzScope::Server { host, tenant } => {
            cfg.resource(&ResourceKey::Server(host.to_ascii_lowercase())).filter(|s| s.tenant.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(tenant)))
        }
        AzScope::Database { host, database, tenant } => cfg
            .resource(&ResourceKey::Database(host.to_ascii_lowercase(), database.clone()))
            .filter(|s| s.tenant.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(tenant))),
    }
}

/// The name Azure gives the App Insights resource or workspace `id`, when it is listed.
fn listed_name<'l>(listing: Option<&'l Listing>, id: &str) -> Option<&'l str> {
    let entry = listing?.entries.iter().find(|e| e.item.target.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(id)))?;
    Some(&entry.item.name)
}

/// What a table of the file is called in a menu: a listed thing's name where the listing has it.
fn table_name(listing: Option<&Listing>, scope: &AzScope) -> String {
    match scope {
        AzScope::View => "the whole Azure account".to_string(),
        AzScope::Tenant(t) => listing.and_then(|l| l.tenant(t)).map_or_else(|| t.clone(), |x| x.label().to_string()),
        AzScope::Subscription(s) => listing.and_then(|l| l.subscription(s)).map_or_else(|| s.clone(), |x| x.sub.name.clone()),
        AzScope::Target { id, name } => {
            let name = listed_name(listing, id).unwrap_or(name);
            if name.is_empty() { id.clone() } else { name.to_string() }
        }
        AzScope::Server { host, .. } => host.split('.').next().unwrap_or(host).to_string(),
        AzScope::Database { host, database, .. } => format!("{}/{database}", host.split('.').next().unwrap_or(host)),
    }
}

impl AppState {
    /// The tables of `[azure.<cloud>]` and what is listed, for the menus.
    fn az_cloud(&self) -> (Option<&CloudConfig>, Option<&Listing>) {
        let cloud = Cloud::Global;
        (self.conns.file.azure(cloud), self.conns.azure(cloud).map(|a| &a.listing))
    }

    /// The level of `[azure.<cloud>]` a menu on `node` writes (`None`: the view's own table).
    /// On a managed instance's database, MCP is the instance's (section 10).
    fn az_scope(&self, node: Option<&AzNode>, field: AzField) -> Option<AzScope> {
        let Some(node) = node else { return Some(AzScope::View) };
        let listing = self.az_cloud().1?;
        let tenant_of = |sub: &str| listing.subscription(sub).map(|s| s.sub.tenant.to_ascii_lowercase());
        Some(match node {
            AzNode::Tenant(t) => AzScope::Tenant(t.clone()),
            AzNode::Subscription(s) => AzScope::Subscription(s.clone()),
            AzNode::Kind(..) | AzNode::Group(..) => return None,
            AzNode::Server(sub, host) => AzScope::Server { host: host.clone(), tenant: tenant_of(sub)? },
            AzNode::Resource(id) => {
                let b = self.conns.built(id)?;
                let item = &listing.entries.get(b.entry)?.item;
                let tenant = || tenant_of(&item.subscription);
                match item.kind {
                    ItemKind::App | ItemKind::Workspace => AzScope::Target { id: item.target.clone()?, name: item.name.clone() },
                    ItemKind::ManagedInstance | ItemKind::SqlServer => AzScope::Server { host: item.host.clone()?, tenant: tenant()? },
                    ItemKind::ManagedDatabase if field == AzField::Mcp => AzScope::Server { host: item.host.clone()?, tenant: tenant()? },
                    ItemKind::SqlDatabase | ItemKind::ManagedDatabase => {
                        AzScope::Database { host: item.host.clone()?, database: item.name.clone(), tenant: tenant()? }
                    }
                }
            }
        })
    }

    /// Whether `node` is SQL's or holds SQL: an SSH host and a script reach only SQL databases.
    fn az_takes_sql(&self, node: &AzNode) -> bool {
        match node {
            AzNode::Tenant(_) | AzNode::Subscription(_) | AzNode::Server(..) => true,
            AzNode::Kind(..) | AzNode::Group(..) => false,
            AzNode::Resource(id) => self.conns.built(id).is_some_and(|b| b.conn.engine == kvero_core::driver::Engine::Mssql),
        }
    }

    /// The settings of a row's menu on `node`, opened at `at`. A resource saved as a profile has
    /// the profile's, not the view's.
    pub(super) fn azure_settings_entries(&self, node: &AzNode, at: (i32, i32)) -> Vec<Entry<MenuCmd>> {
        if matches!(node, AzNode::Kind(..) | AzNode::Group(..)) || matches!(node, AzNode::Resource(id) if !is_built(id)) {
            return Vec::new();
        }
        let choose = |label: &str, choice: AzChoice| item(label, "", MenuCmd::AzureChoose { node: Some(node.clone()), choice, at });
        let mut v = vec![choose("Environment ▸", AzChoice::Env), choose("MCP ▸", AzChoice::Mcp)];
        if self.az_takes_sql(node) && !matches!(node, AzNode::Tenant(_)) {
            v.push(choose("Go through SSH host ▸", AzChoice::Ssh));
            v.push(choose("Script before connecting ▸", AzChoice::Before));
        }
        if let Some(scope) = self.az_scope(Some(node), AzField::Hide) {
            let name = table_name(self.az_cloud().1, &scope);
            let what = format!("Hid {name}: the menu at the top right of the view shows it again");
            v.push(item("Hide", "", MenuCmd::AzureSet { scope, field: AzField::Hide, value: Some(AzValue::Bool(true)), what }));
        }
        v
    }

    /// The view header's menu: Refresh, the account's settings, what is hidden, and how to sign
    /// in.
    pub(super) fn azure_header_menu(&self, at: (i32, i32)) -> Vec<Entry<MenuCmd>> {
        let choose = |label: &str, choice: AzChoice| item(label, "", MenuCmd::AzureChoose { node: None, choice, at });
        let mut v = vec![
            if self.azure.running(Cloud::Global) { item("Stop listing", "", MenuCmd::StopAzure) } else { item("Refresh", "", MenuCmd::RefreshAzure(None)) },
            Entry::Separator,
            choose("MCP for the whole account ▸", AzChoice::Mcp),
            choose("Environment for everything listed ▸", AzChoice::Env),
        ];
        let (cfg, listing) = self.az_cloud();
        if let Some(cfg) = cfg {
            // Each with the name its table has in the file, for what is no longer listed.
            let hidden: Vec<(AzScope, Option<String>)> = cfg
                .tenants
                .iter()
                .filter(|(_, s)| s.hide == Some(true))
                .map(|(t, _)| AzScope::Tenant(t.clone()))
                .chain(cfg.subscriptions.iter().filter(|(_, s)| s.hide == Some(true)).map(|(s, _)| AzScope::Subscription(s.clone())))
                .map(|scope| (scope, None))
                // A host's table without its tenant applies to nothing, and hides nothing.
                .chain(cfg.resources.iter().filter(|(_, s)| s.hide == Some(true)).filter_map(|(k, s)| {
                    let scope = match k {
                        // With the name Azure gives it: one the user chose is kept when the
                        // table would be left with nothing else.
                        ResourceKey::Target(id) => AzScope::Target { id: id.clone(), name: listed_name(listing, id).unwrap_or_default().to_string() },
                        ResourceKey::Server(host) => AzScope::Server { host: host.clone(), tenant: s.tenant.clone()? },
                        ResourceKey::Database(host, database) => {
                            AzScope::Database { host: host.clone(), database: database.clone(), tenant: s.tenant.clone()? }
                        }
                    };
                    let named = matches!(&scope, AzScope::Target { name, .. } if name.is_empty());
                    Some((scope, s.name.clone().filter(|_| named)))
                }))
                .collect();
            if !hidden.is_empty() {
                v.push(Entry::Separator);
                v.push(Entry::Title("Hidden".into()));
                for (scope, named) in hidden {
                    let name = named.unwrap_or_else(|| table_name(listing, &scope));
                    v.push(item(
                        &format!("Show {name}"),
                        "",
                        MenuCmd::AzureSet { scope, field: AzField::Hide, value: None, what: format!("Shows {name} again") },
                    ));
                }
            }
        }
        // How the tree groups and what it shows.
        let show = self.azure.show;
        v.push(Entry::Separator);
        v.push(checked("Group by kind", !show.by_group, MenuCmd::AzureShow(crate::azure_tree::AzShow { by_group: false, ..show })));
        v.push(checked("Group by resource group", show.by_group, MenuCmd::AzureShow(crate::azure_tree::AzShow { by_group: true, ..show })));
        v.push(Entry::Title("Show".into()));
        v.push(checked("App Insights", show.apps, MenuCmd::AzureShow(crate::azure_tree::AzShow { apps: !show.apps, ..show })));
        v.push(checked("SQL", show.sql, MenuCmd::AzureShow(crate::azure_tree::AzShow { sql: !show.sql, ..show })));
        v.push(checked("Log Analytics workspaces", show.workspaces, MenuCmd::AzureShow(crate::azure_tree::AzShow { workspaces: !show.workspaces, ..show })));
        v.push(Entry::Separator);
        let when = "Run it in a terminal to sign in, and again after you were given a new subscription";
        v.push(Entry::Item(MenuItem::new("Copy `az login`", "").why(when), MenuCmd::AzureSignIn));
        v
    }

    /// Back from a second menu to the one of `node` (`None`: the view header's) at `at`, on the
    /// item that opened it.
    pub(super) fn azure_back(&mut self, node: Option<AzNode>, choice: AzChoice, at: (i32, i32)) {
        let row = node.map_or(Row::Section(Section::Azure), |node| Row::Az(AzRow { node, depth: 0 }));
        self.side_menu(row, at);
        if let Some(menu) = &mut self.menu {
            let from = |e: &Entry<_>| matches!(e, Entry::Item(_, (_, MenuCmd::AzureChoose { choice: c, .. })) if *c == choice);
            menu.set_hovered(menu.entries().iter().position(from));
        }
    }

    /// The listed subscription `node` is or is in.
    fn az_subscription(&self, node: &AzNode) -> Option<&SubEntry> {
        let listing = self.az_cloud().1?;
        match node {
            AzNode::Tenant(_) => None,
            AzNode::Subscription(s) | AzNode::Kind(s, _) | AzNode::Group(s, _) | AzNode::Server(s, _) => listing.subscription(s),
            AzNode::Resource(id) => listing.subscription(&listing.entries.get(self.conns.built(id)?.entry)?.item.subscription),
        }
    }

    /// What `choice` is at `scope`, the level of `node`, while it is not set there: the value
    /// and where it comes from, or what holds where nothing sets it.
    fn az_inherits(&self, node: Option<&AzNode>, scope: &AzScope, choice: AzChoice) -> String {
        let (Some(node), (Some(cfg), Some(listing))) = (node, self.az_cloud()) else {
            let closer = if choice == AzChoice::Mcp { ", but where it is set closer" } else { "" };
            return format!("{}{closer}", choice.unset());
        };
        let sub = self.az_subscription(node);
        if let Some((value, level)) = inherited(cfg, scope, sub, choice.field()) {
            let value = match &value {
                AzValue::Env(e) => e.key(),
                AzValue::Mcp(m) => m.key(),
                AzValue::Text(t) => t,
                // No menu offers a field of another kind.
                _ => "",
            };
            return format!("{value}, {}", from_level(listing, &level));
        }
        let tenant = match scope {
            AzScope::Tenant(t) => Some(t.as_str()),
            _ => sub.map(|s| s.sub.tenant.as_str()),
        };
        if choice == AzChoice::Mcp && tenant.is_some_and(|t| new_tenant(Some(cfg), t)) {
            return "off: its tenant came after MCP was set for the whole account".to_string();
        }
        choice.unset().to_string()
    }

    /// What opens the Log Analytics workspace a workspace-based App Insights resource `id`
    /// writes to, when the listing has it: the profile that names it, or its listed connection.
    pub(super) fn azure_workspace_of(&self, id: &str) -> Option<String> {
        let a = self.conns.azure(Cloud::Global)?;
        let b = self.conns.listed(id)?;
        let ws = a.listing.entries.get(b.entry)?.item.workspace.as_deref()?;
        let entry = a.listing.entries.iter().position(|e| e.item.kind == ItemKind::Workspace && e.item.arm_id.eq_ignore_ascii_case(ws))?;
        let c = a.built.of_entry(entry).filter(|c| !c.hidden)?;
        let profile = c.saved_as.as_deref().filter(|p| self.conns.find(p).is_some());
        profile.or(c.built.then_some(c.conn.id.as_str())).map(str::to_string)
    }

    /// The second menu of `choice` on `node` (`None`: the view's own), at `at`.
    pub(super) fn azure_choices(&mut self, node: Option<AzNode>, choice: AzChoice, at: (i32, i32)) {
        let field = choice.field();
        let Some(scope) = self.az_scope(node.as_ref(), field) else { return };
        let (cfg, listing) = self.az_cloud();
        let set = cfg.and_then(|c| settings_at(c, &scope));
        let name = table_name(listing, &scope);
        let cmd = |value: Option<AzValue>, what: String| MenuCmd::AzureSet { scope: scope.clone(), field, value, what };
        // Over the whole account there is nothing to inherit from.
        let (inherit, unset) = if scope == AzScope::View { ("Not set", "not set") } else { ("Inherit", "inherited") };
        let inherits = self.az_inherits(node.as_ref(), &scope, choice);
        // A managed instance's databases share the instance's MCP access.
        let shared = matches!((&node, &scope), (Some(AzNode::Resource(id)), AzScope::Server { .. })
            if self.conns.built(id).is_some_and(|b| b.conn.database.is_some()));
        let about = match &scope {
            AzScope::View => "The whole Azure account".to_string(),
            _ if shared => format!("The whole instance {name}: its databases share it"),
            AzScope::Tenant(_) | AzScope::Subscription(_) | AzScope::Server { .. } if matches!(choice, AzChoice::Ssh | AzChoice::Before) => {
                format!("The SQL databases of {name}")
            }
            _ => name.clone(),
        };
        let mut v: Vec<Entry<MenuCmd>> = vec![
            item("◂ Back", "Esc", MenuCmd::AzureBack { node: node.clone(), choice, at }),
            Entry::Separator,
            Entry::Title(choice.title().to_string()),
            Entry::About(about),
        ];
        match choice {
            AzChoice::Env => {
                let now = set.and_then(|s| s.env);
                v.push(checked_why(inherit, now.is_none(), &inherits, cmd(None, format!("Environment of {name}: {unset}"))));
                for e in [Env::Dev, Env::Staging, Env::Prod] {
                    v.push(checked(e.key(), now == Some(e), cmd(Some(AzValue::Env(e)), format!("Environment of {name}: {}", e.key()))));
                }
            }
            AzChoice::Mcp => {
                let now = set.and_then(|s| s.mcp);
                v.push(checked_why(inherit, now.is_none(), &inherits, cmd(None, format!("MCP for {name}: {unset}"))));
                for a in McpAccess::ALL {
                    v.push(checked_why(a.key(), now == Some(a), &az_mcp_says(a, &scope), cmd(Some(AzValue::Mcp(a)), format!("MCP for {name}: {}", a.key()))));
                }
            }
            AzChoice::Ssh => {
                let now = set.and_then(|s| s.ssh.clone());
                v.push(checked_why(inherit, now.is_none(), &inherits, cmd(None, format!("SSH host for {name}: {unset}"))));
                for p in self.conns.file.ssh_profiles() {
                    v.push(checked(
                        &p.name,
                        now.as_deref() == Some(p.name.as_str()),
                        cmd(Some(AzValue::Text(p.name.clone())), format!("{name} goes through {}", p.name)),
                    ));
                }
                if self.conns.file.ssh_profiles().is_empty() {
                    v.push(Entry::Item(MenuItem::new("No SSH profiles in connections.toml", "").disabled(), MenuCmd::AzureSignIn));
                }
            }
            AzChoice::Before => {
                let now = set.and_then(|s| s.before.clone());
                v.push(checked_why(inherit, now.is_none(), &inherits, cmd(None, format!("Script for {name}: {unset}"))));
                for s in self.conns.file.scripts() {
                    v.push(checked(
                        &s.name,
                        now.as_deref() == Some(s.name.as_str()),
                        cmd(Some(AzValue::Text(s.name.clone())), format!("{} runs before connecting to {name}", s.name)),
                    ));
                }
                if self.conns.file.scripts().is_empty() {
                    v.push(Entry::Item(MenuItem::new("No scripts in connections.toml", "").disabled(), MenuCmd::AzureSignIn));
                }
            }
        }
        self.menu = Some(Menu::new(scoped(v, |_| Scope::Window), at));
    }

    /// Writes one setting of the Azure view and builds its connections again. MCP set on the
    /// whole account holds for the tenants of the subscriptions listed now (`mcp_tenants`,
    /// section 10): a tenant that comes later starts off. So does one whose name alone is known
    /// (`az` names every tenant the account can reach, also those without a subscription): the
    /// tree never showed it.
    pub(super) fn set_azure_setting(&mut self, host: &mut dyn Host, scope: AzScope, field: AzField, value: Option<AzValue>, what: &str, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            return self.note(e, true, now);
        }
        let cloud = Cloud::Global;
        let opened = matches!(value, Some(AzValue::Mcp(a)) if a != McpAccess::Off);
        let mut tenants: Vec<String> = Vec::new();
        for s in self.az_cloud().1.map(|l| l.subscriptions.as_slice()).unwrap_or_default().iter().filter(|s| s.listed) {
            let tenant = s.sub.tenant.to_ascii_lowercase();
            if !tenants.contains(&tenant) {
                tenants.push(tenant);
            }
        }
        let view_mcp = scope == AzScope::View && field == AzField::Mcp;
        // `off` holds for every tenant, also one that comes later.
        let list = opened.then_some(AzValue::List(tenants));
        let written = self.conns.edit(|f| -> Result<(), Vec<kvero_core::config::Problem>> {
            f.set_azure(cloud, &scope, field, value.clone())?;
            if view_mcp {
                f.set_azure(cloud, &AzScope::View, AzField::McpTenants, list.clone())?;
            }
            Ok(())
        });
        match written {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => {
                let text: Vec<String> = problems.iter().map(ToString::to_string).collect();
                return self.note(format!("connections.toml: {}", text.join("; ")), true, now);
            }
            Err(EditError::Unsaved(e)) => return self.note(e, true, now),
        }
        self.conns.agree_to_azure(cloud, &scope, field, value);
        if view_mcp {
            self.conns.agree_to_azure(cloud, &AzScope::View, AzField::McpTenants, list);
        }
        self.config_changed(host, now);
        let mut note = what.to_string();
        if opened {
            note.push_str(". ");
            note.push_str(crate::connections::MCP_SETUP_NOTE);
        }
        self.note(note, false, now);
    }

    /// "Save as connection…" (PLAN-AZURE-VIEW section 9): the connection form, filled from the
    /// listed connection with the settings in effect (MCP as far as it is open now), for a
    /// profile with an id of its own. Nothing moves: the tabs on the listed one stay on it.
    pub(super) fn save_azure_as(&mut self, host: &mut dyn Host, id: &str, now: Instant) {
        self.check_config(host, now);
        let Some(b) = self.conns.built(id) else { return };
        let mut c = b.conn.clone();
        c.id = String::new();
        let (aliases, _) = self.conns.ssh_aliases();
        let form = crate::connections::ConnForm::new(c, None, &self.conns.file, &aliases);
        self.push_modal(host, super::Modal::Conn(Box::new(form)));
    }

    /// "Copy `az login`", in the header's menu and under the message that nobody is signed in.
    pub(super) fn azure_sign_in(&mut self, host: &mut dyn Host, now: Instant) {
        self.copy_and_note(host, "az login", "Copied `az login`: run it in a terminal, then Refresh", now);
    }
}
