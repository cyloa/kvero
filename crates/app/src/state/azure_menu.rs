//! The Azure view's menus (PLAN-AZURE-VIEW section 3): a row's, and the view header's. Their
//! settings (environment, MCP, hiding, the SSH host and the script before connecting) are
//! written at the row's own level of `[azure.<cloud>]` (section 8), where everything under it
//! inherits them; a host's table names the tenant the server is listed in. A setting with
//! choices opens a second menu at the same place, each choice checked as it is set there.

use std::time::Instant;

use kvero_core::config::azure::{AzField, AzScope, AzSettings, AzValue, CloudConfig, ItemKind, Listing, ResourceKey, is_built};
use kvero_core::config::{Cloud, Env, McpAccess};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};

use super::AppState;
use super::menu::{MenuCmd, Scope, scoped};
use crate::connections::EditError;
use crate::sidebar::AzNode;

/// Which setting a second menu chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AzChoice {
    Env,
    Mcp,
    Ssh,
    Before,
}

/// A menu item.
fn item(label: &str, hint: &str, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, hint), cmd)
}

/// A choice, checked when it is what is set.
fn checked(label: &str, on: bool, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, "").checked(on), cmd)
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
            item("Refresh", "", MenuCmd::RefreshAzure(None)),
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
        v.push(item("How to sign in", "", MenuCmd::AzureSignIn));
        v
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
        let field = match choice {
            AzChoice::Env => AzField::Env,
            AzChoice::Mcp => AzField::Mcp,
            AzChoice::Ssh => AzField::Ssh,
            AzChoice::Before => AzField::Before,
        };
        let Some(scope) = self.az_scope(node.as_ref(), field) else { return };
        let (cfg, listing) = self.az_cloud();
        let set = cfg.and_then(|c| settings_at(c, &scope));
        let name = table_name(listing, &scope);
        let cmd = |value: Option<AzValue>, what: String| MenuCmd::AzureSet { scope: scope.clone(), field, value, what };
        // Over the whole account there is nothing to inherit from.
        let (inherit, unset) = if scope == AzScope::View { ("Not set", "not set") } else { ("Inherit", "inherited") };
        let mut v: Vec<Entry<MenuCmd>> = Vec::new();
        match choice {
            AzChoice::Env => {
                v.push(Entry::Title(format!("Environment of {name}")));
                let now = set.and_then(|s| s.env);
                v.push(checked(inherit, now.is_none(), cmd(None, format!("Environment of {name}: {unset}"))));
                for e in [Env::Dev, Env::Staging, Env::Prod] {
                    v.push(checked(e.key(), now == Some(e), cmd(Some(AzValue::Env(e)), format!("Environment of {name}: {}", e.key()))));
                }
            }
            AzChoice::Mcp => {
                // A managed instance's databases share the instance's access: the menu says so.
                let shared = matches!((&node, &scope), (Some(AzNode::Resource(_)), AzScope::Server { .. }))
                    && node
                        .as_ref()
                        .and_then(|n| match n {
                            AzNode::Resource(id) => self.conns.built(id),
                            _ => None,
                        })
                        .is_some_and(|b| b.conn.database.is_some());
                v.push(Entry::Title(if shared { format!("MCP for the whole instance {name}: its databases share it") } else { format!("MCP for {name}") }));
                let now = set.and_then(|s| s.mcp);
                v.push(checked(inherit, now.is_none(), cmd(None, format!("MCP for {name}: {unset}"))));
                for a in McpAccess::ALL {
                    v.push(checked(a.key(), now == Some(a), cmd(Some(AzValue::Mcp(a)), format!("MCP for {name}: {}", a.key()))));
                }
            }
            AzChoice::Ssh => {
                v.push(Entry::Title(format!("SSH host for the SQL databases of {name}")));
                let now = set.and_then(|s| s.ssh.clone());
                v.push(checked(inherit, now.is_none(), cmd(None, format!("SSH host for {name}: {unset}"))));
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
                v.push(Entry::Title(format!("Script before connecting to the SQL databases of {name}")));
                let now = set.and_then(|s| s.before.clone());
                v.push(checked(inherit, now.is_none(), cmd(None, format!("Script for {name}: {unset}"))));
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
        let written = self.conns.edit(|f| -> Result<(), Vec<kvero_core::config::Problem>> {
            f.set_azure(cloud, &scope, field, value.clone())?;
            if view_mcp {
                // `off` holds for every tenant, also one that comes later.
                let list = opened.then(|| AzValue::List(tenants.clone()));
                f.set_azure(cloud, &AzScope::View, AzField::McpTenants, list)?;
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

    /// "How to sign in": the view lists what `az` knew at its last sign-in.
    pub(super) fn azure_sign_in(&mut self, host: &mut dyn Host, now: Instant) {
        let what = "Copied `az login`: run it in a terminal, then Refresh. The view lists what the Azure CLI knew at its last sign-in, \
so a subscription granted since needs `az login` again. A new resource shows within about a minute of its creation";
        self.copy_and_note(host, "az login", what, now);
    }
}
