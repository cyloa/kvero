//! The Azure view's listings (PLAN-AZURE-VIEW section 5): the opt-in, one listing at a time per
//! cloud with the refreshes asked meanwhile waiting for it, each answer applied to the listing
//! as it comes, the connections built again, and the engine told at most once a second while
//! the parts arrive, and before any command that could name one of them.

use std::cell::Cell;
use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::config::Cloud;
use kvero_core::config::azure::{AzAccounts, Entry, ItemKind, Listing, PartAnswer, Stamp};
use kvero_core::driver::DbError;
use kvero_engine::{Command, ListScope};
use kvero_ui::widgets::Host;

use crate::connections::EditError;
use crate::sidebar::AzNode;

use super::AppState;

/// How often the engine is told of built connections while a listing's parts arrive.
const CONFIG_EVERY: Duration = Duration::from_secs(1);

/// The listings under way and those asked while one ran.
#[derive(Default)]
pub(super) struct AzureRuns {
    running: Vec<Running>,
    /// A refresh asked while its cloud's listing ran, which starts once it is over.
    queued: Vec<(Cloud, ListScope)>,
    /// When the engine was last told of the built connections while a listing ran.
    config_at: Option<Instant>,
    /// The built connections changed since the engine was last told: the next command goes
    /// after a `SetConfig` ([`AppState::send`]).
    pub(super) config_due: Cell<bool>,
    /// Why the last listing of each cloud could not run (`az` missing, an error of its own),
    /// for the view to say.
    pub(super) failed: Vec<(Cloud, String)>,
    /// How the tree groups and which kinds it shows (the header's menu, kept in the session).
    pub(super) show: crate::azure_tree::AzShow,
}

struct Running {
    list: u64,
    cloud: Cloud,
}

impl AzureRuns {
    /// Whether a listing of `cloud` runs.
    pub(super) fn running(&self, cloud: Cloud) -> bool {
        self.running.iter().any(|r| r.cloud == cloud)
    }

    /// Why the last listing of `cloud` could not run.
    pub(super) fn failed_of(&self, cloud: Cloud) -> Option<&str> {
        self.failed.iter().find(|(c, _)| *c == cloud).map(|(_, e)| e.as_str())
    }

    fn cloud_of(&self, list: u64) -> Option<Cloud> {
        self.running.iter().find(|r| r.list == list).map(|r| r.cloud)
    }
}

/// Seconds since the epoch, as the listing stamps its answers.
fn stamp(t: SystemTime) -> Stamp {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl AppState {
    /// "Use the Azure CLI": sets up the view of `cloud` in `connections.toml` and lists at once.
    pub(super) fn use_azure_cli(&mut self, host: &mut dyn Host, cloud: Cloud, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            return self.note(e, true, now);
        }
        match self.conns.edit(|f| f.enable_azure(cloud)) {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => {
                let text: Vec<String> = problems.iter().map(ToString::to_string).collect();
                return self.note(format!("connections.toml: {}", text.join("; ")), true, now);
            }
            Err(EditError::Unsaved(e)) => return self.note(e, true, now),
        }
        self.config_changed(host, now);
        self.list_azure(cloud, ListScope::All);
    }

    /// Lists `scope` of `cloud`, or once the listing that runs is over. A listing of
    /// everything takes the place of the parts asked before it.
    pub(super) fn list_azure(&mut self, cloud: Cloud, scope: ListScope) {
        if self.conns.azure(cloud).is_none() {
            return;
        }
        if self.azure.running(cloud) {
            let q = &mut self.azure.queued;
            if q.iter().any(|(c, s)| *c == cloud && *s == ListScope::All) {
                return;
            }
            if scope == ListScope::All {
                q.retain(|(c, _)| *c != cloud);
            }
            if !q.iter().any(|(c, s)| *c == cloud && *s == scope) {
                q.push((cloud, scope));
            }
            return;
        }
        let list = self.new_id();
        self.azure.running.push(Running { list, cloud });
        self.azure.failed.retain(|(c, _)| *c != cloud);
        self.send(Command::ListAzure { list, cloud, scope });
        // The view says that it lists.
        self.rebuild_sidebar();
    }

    /// The Azure view was shown (its icon, its key, the sidebar coming back on it): a cloud
    /// whose listing is older than its `refresh_after`, or was never had, is listed in the
    /// background. Not while one runs, and never with `refresh_after = 0`, which lists by hand
    /// only.
    pub(super) fn azure_shown(&mut self) {
        let now = stamp(self.wall());
        let due: Vec<Cloud> = self
            .conns
            .file
            .azure_clouds()
            .iter()
            .filter(|cfg| !self.azure.running(cfg.cloud))
            .filter_map(|cfg| {
                let after = cfg.refresh_after()?.as_secs();
                let listing = &self.conns.azure(cfg.cloud)?.listing;
                listing.oldest(None).is_none_or(|at| now.saturating_sub(at) >= after).then_some(cfg.cloud)
            })
            .collect();
        for cloud in due {
            self.list_azure(cloud, ListScope::All);
        }
    }

    /// Refresh by hand on the view's header or a row of its tree: everything, `az account
    /// list` included, or the subscriptions of a tenant, of a subscription or of the server's
    /// subscription. It runs whatever the cache's age.
    pub(super) fn refresh_azure(&mut self, node: Option<&AzNode>) {
        let cloud = Cloud::Global;
        let Some(scope) = self.azure_scope(cloud, node) else { return };
        self.list_azure(cloud, scope);
    }

    /// What refreshing `node` lists: everything for none, a server alone where the listing has
    /// its own row, else its subscriptions as the listing has them.
    fn azure_scope(&self, cloud: Cloud, node: Option<&AzNode>) -> Option<ListScope> {
        let Some(node) = node else { return Some(ListScope::All) };
        let listing = &self.conns.azure(cloud)?.listing;
        if let AzNode::Server(s, host) = node
            && let Some(sub) = listing.subscription(s).filter(|s| s.listed)
            && let Some(e) = server_entry(listing, s, host)
        {
            return Some(ListScope::Server { subscription: sub.sub.clone(), server: e.item.arm_id.clone() });
        }
        let subs: Vec<_> = match node {
            AzNode::Tenant(t) => listing.subscriptions.iter().filter(|s| s.listed && s.sub.tenant.eq_ignore_ascii_case(t)).map(|s| s.sub.clone()).collect(),
            AzNode::Subscription(s) | AzNode::Kind(s, _) | AzNode::Group(s, _) | AzNode::Server(s, _) => {
                listing.subscription(s).filter(|s| s.listed).map(|s| s.sub.clone()).into_iter().collect()
            }
            AzNode::Resource(id) => {
                let b = self.conns.listed(id)?;
                let item = &listing.entries.get(b.entry)?.item;
                listing.subscription(&item.subscription).filter(|s| s.listed).map(|s| s.sub.clone()).into_iter().collect()
            }
        };
        // A subscription `az` no longer lists, or a signed-out one: only a listing of
        // everything can say more.
        if subs.is_empty() { Some(ListScope::All) } else { Some(ListScope::Subscriptions(subs)) }
    }

    /// A header of the tree was opened: a subscription's part older than `refresh_after` is
    /// asked again, that part alone, and a server's rows older than that, that server alone.
    /// Not while a listing runs.
    pub(super) fn azure_opened(&mut self, node: &AzNode) {
        let cloud = Cloud::Global;
        let (AzNode::Subscription(sub) | AzNode::Server(sub, _)) = node else { return };
        if self.azure.running(cloud) {
            return;
        }
        let Some(after) = self.conns.file.azure(cloud).and_then(|c| c.refresh_after()) else { return };
        let Some(a) = self.conns.azure(cloud) else { return };
        let Some(s) = a.listing.subscription(sub).filter(|s| s.listed) else { return };
        let now = stamp(self.wall());
        // A server is as old as its own row, or its subscription's part when that is younger.
        let server_seen = match node {
            AzNode::Server(_, host) => server_entry(&a.listing, sub, host).map(|e| e.seen),
            _ => None,
        };
        let at = match (a.listing.oldest(Some(&s.sub.id)), server_seen) {
            (Some(p), Some(e)) => Some(p.max(e)),
            (p, e) => p.or(e),
        };
        if at.is_none_or(|at| now.saturating_sub(at) >= after.as_secs()) {
            let Some(scope) = self.azure_scope(cloud, Some(node)) else { return };
            self.list_azure(cloud, scope);
        }
    }

    /// The ids a tab, a closed one that can be reopened, or a pin uses: their connections stay
    /// built when a profile names their resource, and what is gone stays until they no longer
    /// use it.
    fn used_ids(&self) -> HashSet<String> {
        let mut used: HashSet<String> = HashSet::new();
        for t in self.tabs.iter() {
            used.insert(t.connection().id.clone());
            if let Some(p) = t.pending_profile() {
                used.insert(p.id.clone());
            }
        }
        used.extend(self.tabs.closed_connections().map(str::to_string));
        used.extend(self.pins.list().iter().map(|p| p.connection.clone()));
        used
    }

    /// Builds the listed connections again, from the listings and the file as they are now.
    pub(super) fn rebuild_azure(&mut self) {
        let used = self.used_ids();
        self.conns.build_azure(&|id| used.contains(id));
    }

    /// What `az account list` gave for listing `list`.
    pub(super) fn azure_listed(&mut self, host: &mut dyn Host, list: u64, result: &Result<AzAccounts, DbError>, now: Instant) -> bool {
        let Some(cloud) = self.azure.cloud_of(list) else { return false };
        match result {
            Ok(a) => {
                self.conns.azure_accounts(cloud, a.clone(), stamp(self.wall()));
                self.azure_changed(host, now, false);
            }
            Err(e) => {
                self.azure.failed.retain(|(c, _)| *c != cloud);
                // Without the stage an error names before its message: the view says what it was doing.
                self.azure.failed.push((cloud, crate::azure_tree::sentence(&e.message)));
                self.rebuild_sidebar();
            }
        }
        true
    }

    /// A part of listing `list` answered.
    pub(super) fn azure_part(&mut self, host: &mut dyn Host, list: u64, part: &PartAnswer, now: Instant) -> bool {
        let Some(cloud) = self.azure.cloud_of(list) else { return false };
        self.conns.azure_part(cloud, part.clone(), stamp(self.wall()));
        self.azure_changed(host, now, false);
        true
    }

    /// Listing `list` is over: what is gone for good is dropped, the listing is kept for the
    /// next start, the engine and the tabs follow, and a refresh that waited starts.
    pub(super) fn azure_list_done(&mut self, host: &mut dyn Host, list: u64, now: Instant) -> bool {
        let Some(cloud) = self.azure.cloud_of(list) else { return false };
        self.azure.running.retain(|r| r.list != list);
        let used = self.used_ids();
        if let Err(e) = self.conns.azure_done(cloud, stamp(self.wall()), &|id| used.contains(id)) {
            self.note(format!("the Azure view's list could not be kept: {e}"), true, now);
        }
        self.azure_changed(host, now, true);
        if let Some(at) = self.azure.queued.iter().position(|(c, _)| *c == cloud) {
            let (cloud, scope) = self.azure.queued.remove(at);
            self.list_azure(cloud, scope);
        }
        true
    }

    /// Stop on the view's header: the listing that runs is given up and what waited for it is
    /// dropped. What answered so far is kept, as at a listing's end.
    pub(super) fn stop_azure(&mut self, host: &mut dyn Host, now: Instant) {
        let cloud = Cloud::Global;
        let Some(list) = self.azure.running.iter().find(|r| r.cloud == cloud).map(|r| r.list) else { return };
        self.azure.queued.retain(|(c, _)| *c != cloud);
        self.send(Command::CancelListAzure { list });
        self.note("Stopped listing: what came so far is kept", false, now);
        // The engine says nothing more of a listing that was given up.
        self.azure_list_done(host, list, now);
    }

    /// The listing changed: the connections are built again, and the engine and the tabs
    /// follow now if `settled` or a second has passed since they last did; else the next
    /// command, the next part or the listing's end takes them along.
    fn azure_changed(&mut self, host: &mut dyn Host, now: Instant, settled: bool) {
        let due = self.azure.config_at.is_none_or(|at| now.duration_since(at) >= CONFIG_EVERY);
        if settled || due {
            self.azure.config_at = (!settled).then_some(now);
            self.config_changed(host, now);
        } else {
            self.rebuild_azure();
            self.mcp_end_outdated();
            self.mcp_tell_returned();
            self.azure.config_due.set(true);
            self.rebuild_sidebar();
        }
    }
}

/// The listing's own row of the server or managed instance at `host` in `sub`.
pub(super) fn server_entry<'l>(listing: &'l Listing, sub: &str, host: &str) -> Option<&'l Entry> {
    listing.entries.iter().find(|e| {
        matches!(e.item.kind, ItemKind::SqlServer | ItemKind::ManagedInstance)
            && e.item.subscription.eq_ignore_ascii_case(sub)
            && e.item.host.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(host))
    })
}
