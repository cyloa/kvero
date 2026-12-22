//! The Azure view's opt-in and listings (PLAN-AZURE-VIEW sections 3 and 5), on a recorder: the
//! test plays the engine's answers. The button writes `[azure.global]` and lists at once; the
//! answers build connections the engine gets, a `SetConfig` goes ahead of the next command, the
//! listing is kept in the state folder and read back before the first `SetConfig`, and a
//! restored tab finds its listed resource.

use super::*;
use std::time::{Duration, SystemTime};

use kvero::sidebar::{AzKind, AzNode, Button, View};
use kvero_core::config::Cloud;
use kvero_core::config::azure::{AccountKind, AzAccount, AzAccounts, AzItem, AzSubscription, AzTenant, ItemKind, PartAnswer, Query};

pub(super) const TENANT: &str = "11111111-1111-4111-8111-111111111111";
pub(super) const SUB: &str = "22222222-2222-4222-8222-222222222222";
pub(super) const APP: &str = "6d1c0000-0000-4000-8000-000000000000";
/// The id of the App Insights resource `APP` in global Azure, as core's tests pin it.
pub(super) const APP_CONN: &str = "az:14mv0h5mojbla82x";

/// The listing under way, as the app numbered it.
pub(super) fn listing(r: &Rig) -> u64 {
    r.rec
        .0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::ListAzure { list, cloud: Cloud::Global, .. } => Some(*list),
            _ => None,
        })
        .expect("a listing was asked")
}

/// The connections the app last told the engine of, by id.
fn configured(r: &Rig) -> Vec<String> {
    r.rec
        .0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::SetConfig { connections, .. } => Some(connections.iter().map(|c| c.id.clone()).collect()),
            _ => None,
        })
        .expect("a SetConfig was sent")
}

/// The kinds of the commands sent, in order.
fn kinds(r: &Rig) -> Vec<String> {
    r.rec.0.lock().unwrap().iter().map(|c| format!("{c:?}").split([' ', '{', '(']).next().unwrap_or_default().to_string()).collect()
}

pub(super) fn accounts() -> AzAccounts {
    AzAccounts {
        subscriptions: vec![AzSubscription {
            id: SUB.into(),
            name: "Contoso Prod".into(),
            tenant: TENANT.into(),
            home_tenant: TENANT.into(),
            account: AzAccount { name: "ann@contoso.com".into(), kind: AccountKind::User },
            default: true,
        }],
        tenants: vec![AzTenant { id: TENANT.into(), name: Some("Contoso".into()), domain: None }],
    }
}

/// The Monitor part of `SUB`, complete, with the App Insights resource `shop-ai` in it.
fn part() -> PartAnswer {
    let mut app = AzItem::new(ItemKind::App);
    app.arm_id = format!("/subscriptions/{SUB}/resourceGroups/shop/providers/microsoft.insights/components/shop-ai");
    app.name = "shop-ai".into();
    app.resource_group = "shop".into();
    app.subscription = SUB.into();
    app.location = "westeurope".into();
    app.target = Some(APP.into());
    PartAnswer {
        tenant: TENANT.into(),
        query: Query::Monitor,
        asked: vec![SUB.into()],
        named: vec![SUB.into()],
        items: vec![app],
        cut: false,
        error: None,
        problems: Vec::new(),
        tenants: Vec::new(),
        server: None,
    }
}

/// Plays a whole listing of `accounts()` and `part()` for the listing the app asked last.
pub(super) fn answer(r: &mut Rig) {
    let list = listing(r);
    r.event(Event::AzureListed { list, result: Ok(accounts()) });
    r.event(Event::AzurePartListed { list, part: Box::new(part()) });
    r.event(Event::AzureListDone { list });
}

pub(super) const SET_UP: &str = "[azure.global]\n";

/// Before the opt-in the view says what it does, runs nothing, and offers the button; a click
/// on it writes `[azure.global]` into `connections.toml` and lists everything at once.
#[test]
fn the_button_sets_the_view_up_and_lists() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(r.sidebar().view(), View::Azure);
    assert!(r.sidebar().rows.contains(&Row::Button(Button::UseAzureCli)));
    assert!(commands(&r.rec, "ListAzure").is_empty(), "nothing runs before the opt-in");
    let b = r.sidebar().row_rect(&Row::Button(Button::UseAzureCli)).unwrap();
    r.click(b.x + 30, b.y + b.h / 2, MouseButton::Left);
    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    assert!(text.contains("[azure.global]"), "{text}");
    assert_eq!(commands(&r.rec, "ListAzure"), [format!("ListAzure {{ list: {}, cloud: Global, scope: All }}", listing(&r))]);
    assert!(!r.sidebar().rows.contains(&Row::Button(Button::UseAzureCli)), "set up, the button goes");
}

/// The answers build the resource's connection, which the engine gets once the listing is
/// over; the app finds it by its id, and it is closed to MCP as nothing opened it.
#[test]
fn a_listing_builds_connections_for_the_engine() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{SET_UP}", sqlite("a1", "Orders"))).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    // Shown for the first time with nothing listed yet: the view lists.
    let _ = listing(&r);
    answer(&mut r);
    assert_eq!(configured(&r), ["a1", APP_CONN]);
    let c = r.conns().get(APP_CONN).expect("the listed resource's connection");
    assert_eq!((c.name.as_str(), c.app_id.as_deref(), c.subscription.as_deref()), ("shop-ai", Some(APP), Some(SUB)));
    assert_eq!(c.mcp, kvero_core::config::McpAccess::Off);
    assert!(r.conns().profiles().iter().all(|p| p.id == "a1"), "the profiles stay the file's");
}

/// Parts that come within a second of the last `SetConfig` leave one due, which goes ahead of
/// the next command the app sends.
#[test]
fn a_set_config_goes_ahead_of_the_next_command() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let list = listing(&r);
    r.event(Event::AzureListed { list, result: Ok(accounts()) });
    let before = configured(&r);
    r.event(Event::AzurePartListed { list, part: Box::new(part()) });
    assert_eq!(configured(&r), before, "within the second: not yet");
    let sent = kinds(&r).len();
    r.switch_to("shop-ai");
    let after = &kinds(&r)[sent..];
    assert_eq!(after.first().map(String::as_str), Some("SetConfig"), "{after:?}");
    assert!(configured(&r).contains(&APP_CONN.to_string()));
    assert_eq!(r.tab().connection().id, APP_CONN);
}

/// The listing is kept in the state folder, private to the user, and read back at the next
/// start before the first `SetConfig`: the restored tab on the listed resource keeps it.
#[test]
fn the_listing_is_kept_and_a_restored_tab_finds_its_resource() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    answer(&mut r);
    let cache = r.dir.path().join("state").join("azure").join("global.json");
    let text = std::fs::read_to_string(&cache).expect("the listing is kept");
    assert!(text.contains("shop-ai") && !text.contains("accessToken"));
    assert_eq!(kvero_platform::paths::is_private(&cache), Some(true));
    r.switch_to("shop-ai");
    assert_eq!(r.tab().connection().id, APP_CONN);
    r.save_session();

    let next = r.next_run();
    let first = next
        .rec
        .0
        .lock()
        .unwrap()
        .iter()
        .find_map(|c| match c {
            Command::SetConfig { connections, .. } => Some(connections.iter().map(|c| c.id.clone()).collect::<Vec<_>>()),
            _ => None,
        })
        .unwrap();
    assert_eq!(first, [APP_CONN], "the cache before the first SetConfig");
    assert_eq!(next.tab().connection().id, APP_CONN, "the restored tab keeps its resource");
    assert!(commands(&next.rec, "ListAzure").is_empty(), "nothing lists at start");
}

/// A listing asked while one runs waits for it; `az` that cannot run says why in the view.
#[test]
fn one_listing_runs_at_a_time() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let first = listing(&r);
    // The view shown again while it runs asks nothing more.
    r.chord("b", M::CONTROL | M::SHIFT);
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(commands(&r.rec, "ListAzure").len(), 1);
    r.event(Event::AzureListed { list: first, result: Err(kvero_core::driver::DbError::new(kvero_core::driver::Stage::Token, "az: not found")) });
    r.event(Event::AzureListDone { list: first });
    assert!(r.conns().all().is_empty());
}

// ---------------------------------------------------------------------------------------------
// The tree

pub(super) const T2: &str = "33333333-3333-4333-8333-333333333333";
pub(super) const SUB2: &str = "44444444-4444-4444-8444-444444444444";

pub(super) fn subscription(id: &str, name: &str, tenant: &str) -> AzSubscription {
    AzSubscription {
        id: id.into(),
        name: name.into(),
        tenant: tenant.into(),
        home_tenant: tenant.into(),
        account: AzAccount { name: "ann@contoso.com".into(), kind: AccountKind::User },
        default: false,
    }
}

fn item(kind: ItemKind, sub: &str, name: &str) -> AzItem {
    let mut i = AzItem::new(kind);
    i.arm_id = format!("/subscriptions/{sub}/resourceGroups/shop/providers/x/{name}");
    i.name = name.into();
    i.resource_group = "shop".into();
    i.subscription = sub.into();
    i.location = "westeurope".into();
    i
}

pub(super) fn server(sub: &str, name: &str) -> AzItem {
    let mut i = item(ItemKind::SqlServer, sub, name);
    i.server = Some(name.into());
    i.host = Some(format!("{name}.database.windows.net"));
    i
}

pub(super) fn database(sub: &str, server: &str, name: &str) -> AzItem {
    let mut i = item(ItemKind::SqlDatabase, sub, name);
    i.arm_id = format!("{}/databases/{name}", item(ItemKind::SqlServer, sub, server).arm_id);
    i.server = Some(server.into());
    i.host = Some(format!("{server}.database.windows.net"));
    i
}

pub(super) fn app(sub: &str, name: &str, id: &str) -> AzItem {
    let mut i = item(ItemKind::App, sub, name);
    i.target = Some(id.into());
    i
}

pub(super) fn answered(tenant: &str, query: Query, sub: &str, items: Vec<AzItem>) -> PartAnswer {
    PartAnswer {
        tenant: tenant.into(),
        query,
        asked: vec![sub.into()],
        named: vec![sub.into()],
        items,
        cut: false,
        error: None,
        problems: Vec::new(),
        tenants: Vec::new(),
        server: None,
    }
}

/// Two tenants: Contoso with `SUB` (an App Insights resource, a server with two databases),
/// Fabrikam with `SUB2` (an App Insights resource).
pub(super) fn two_tenants(r: &mut Rig) {
    let list = listing(r);
    let accounts = AzAccounts {
        subscriptions: vec![subscription(SUB, "Contoso Prod", TENANT), subscription(SUB2, "Fabrikam Dev", T2)],
        tenants: vec![
            AzTenant { id: TENANT.into(), name: Some("Contoso".into()), domain: None },
            AzTenant { id: T2.into(), name: Some("Fabrikam".into()), domain: None },
        ],
    };
    r.event(Event::AzureListed { list, result: Ok(accounts) });
    for part in [
        answered(TENANT, Query::Monitor, SUB, vec![app(SUB, "shop-ai", APP)]),
        answered(TENANT, Query::Sql, SUB, vec![server(SUB, "shop-sql"), database(SUB, "shop-sql", "orders"), database(SUB, "shop-sql", "billing")]),
        answered(T2, Query::Monitor, SUB2, vec![app(SUB2, "fab-ai", "7e2d0000-0000-4000-8000-000000000000")]),
        answered(T2, Query::Sql, SUB2, vec![]),
    ] {
        r.event(Event::AzurePartListed { list, part: Box::new(part) });
    }
    r.event(Event::AzureListDone { list });
}

pub(super) fn node(r: &Rig, n: &AzNode) -> Option<Row> {
    upper(r).into_iter().find(|row| matches!(row, Row::Az(a) if a.node == *n))
}

pub(super) fn upper(r: &Rig) -> Vec<Row> {
    r.sidebar().rows.iter().take_while(|row| **row != Row::ThisTab).cloned().collect()
}

/// The nodes of the tree as shown, with their depth.
pub(super) fn tree(r: &Rig) -> Vec<(AzNode, u8)> {
    upper(r)
        .into_iter()
        .filter_map(|row| match row {
            Row::Az(a) => Some((a.node, a.depth)),
            _ => None,
        })
        .collect()
}

/// A click on the Refresh of the view's header.
pub(super) fn refresh(r: &mut Rig) {
    let [button, _] = r.sidebar().header_buttons();
    r.click(button.x + button.w / 2, button.y + button.h / 2, MouseButton::Left);
}

pub(super) fn click_row(r: &mut Rig, row: &Row) {
    let rr = r.sidebar().row_rect(row).unwrap_or_else(|| panic!("{row:?} is shown"));
    r.click(rr.x + 40, rr.y + rr.h / 2, MouseButton::Left);
}

pub(super) fn open(r: &mut Rig, n: &AzNode) {
    let row = node(r, n).unwrap_or_else(|| panic!("{n:?} is shown"));
    click_row(r, &row);
}

pub(super) fn db_id(r: &Rig, name: &str) -> String {
    r.conns().all().iter().find(|c| c.name == name).map(|c| c.id.clone()).unwrap_or_else(|| panic!("{name} is built"))
}

/// The tree starts folded: two tenants at the top, then what a click opens, level by level;
/// the session keeps what was opened, and the next start shows it so.
#[test]
fn the_tree_starts_folded_and_opens_level_by_level() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let t1 = AzNode::Tenant(TENANT.into());
    assert_eq!(tree(&r), [(t1.clone(), 1), (AzNode::Tenant(T2.into()), 1)]);
    assert_eq!(r.sidebar().azure_look(&t1).map(|l| (l.label.as_str(), l.count)), Some(("Contoso", Some(3))));
    open(&mut r, &t1);
    let sub = AzNode::Subscription(SUB.into());
    assert_eq!(tree(&r)[1], (sub.clone(), 2));
    open(&mut r, &sub);
    let kinds: Vec<AzNode> = tree(&r).into_iter().filter(|(_, d)| *d == 3).map(|(n, _)| n).collect();
    assert_eq!(kinds, [AzNode::Kind(SUB.into(), AzKind::Apps), AzNode::Kind(SUB.into(), AzKind::SqlServers)]);
    open(&mut r, &AzNode::Kind(SUB.into(), AzKind::SqlServers));
    let host = AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into());
    open(&mut r, &host);
    let dbs: Vec<AzNode> = tree(&r).into_iter().filter(|(_, d)| *d == 5).map(|(n, _)| n).collect();
    assert_eq!(dbs, [AzNode::Resource(db_id(&r, "shop-sql/billing")), AzNode::Resource(db_id(&r, "shop-sql/orders"))], "by name");
    r.save_session();
    let mut next = r.next_run();
    next.chord("m", M::CONTROL | M::SHIFT);
    assert!(tree(&next).iter().any(|(n, _)| *n == AzNode::Resource(db_id(&next, "shop-sql/orders"))), "opened as it was left");
}

/// Enter on a database opens a tab on its connection, as on a connection row; a double click
/// opens one more.
#[test]
fn a_resource_row_opens_as_a_connection_row() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
        open(&mut r, &n);
    }
    let row = node(&r, &AzNode::Resource(APP_CONN.into())).expect("shop-ai shows");
    r.sidebar_select(row);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, APP_CONN);
    assert_eq!(r.tabs().len(), 1, "opened in the tab that shows");
}

/// Typing in the view filters: what matches shows with the rows above it, opened; Esc empties
/// the filter and the tree is folded as it was.
#[test]
fn the_filter_shows_matches_with_their_rows_above() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    r.type_text("orders");
    assert_eq!(r.sidebar().filter(), "orders");
    let shown: Vec<AzNode> = tree(&r).into_iter().map(|(n, _)| n).collect();
    let orders = AzNode::Resource(db_id(&r, "shop-sql/orders"));
    assert!(shown.contains(&orders), "{shown:?}");
    assert!(shown.contains(&AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into())));
    assert!(!shown.contains(&AzNode::Resource(db_id(&r, "shop-sql/billing"))));
    assert!(!shown.contains(&AzNode::Tenant(T2.into())), "Fabrikam holds no match");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.sidebar().filter(), "");
    assert_eq!(tree(&r).len(), 2, "folded again");
}

/// A complete answer without a resource leaves it greyed, saying since when; one failed part
/// marks its subscription with why, and removes nothing.
#[test]
fn gone_and_failed_parts_are_shown_and_remove_nothing() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    // Refresh by hand: Contoso's Monitor part has lost shop-ai, its SQL part fails.
    refresh(&mut r);
    let list = listing(&r);
    r.event(Event::AzureListed { list, result: Ok(AzAccounts { subscriptions: vec![subscription(SUB, "Contoso Prod", TENANT)], tenants: Vec::new() }) });
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Monitor, SUB, vec![])) });
    let mut failed = answered(TENANT, Query::Sql, SUB, vec![]);
    failed.named.clear();
    failed.error = Some("Azure Resource Graph refused (403 AuthorizationFailed). Azure said: No.".into());
    r.event(Event::AzurePartListed { list, part: Box::new(failed) });
    r.event(Event::AzureListDone { list });
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
        open(&mut r, &n);
    }
    assert!(r.sidebar().azure_look(&AzNode::Subscription(SUB2.into())).is_none_or(|l| l.greyed), "not in the Azure CLI: greyed");
    let gone = r.sidebar().azure_look(&AzNode::Resource(APP_CONN.into())).expect("shop-ai is kept");
    assert!(gone.greyed);
    assert!(gone.tip.as_deref().is_some_and(|t| t.starts_with("shop-ai\nNot listed since")), "{:?}", gone.tip);
    let sub = r.sidebar().azure_look(&AzNode::Subscription(SUB.into())).unwrap();
    assert!(sub.warn);
    // Signing in again gives no rights: nothing says to.
    assert!(sub.tip.as_deref().is_some_and(|t| t.starts_with("Contoso Prod\n") && t.contains("403") && !t.contains("az login")), "{:?}", sub.tip);
    assert_eq!(sub.sign_in, None);
    assert!(r.conns().get(&db_id(&r, "shop-sql/orders")).is_some(), "the databases stay built");
    assert!(configured(&r).contains(&APP_CONN.to_string()), "a gone resource's connection still reaches the engine");
}

/// The header's Refresh lists everything whatever the cache's age; Refresh on a
/// subscription's menu lists that subscription alone, and on a server's that server alone,
/// whose answer leaves the subscription's other rows as they were.
#[test]
fn refresh_by_hand_lists_its_scope() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let before = commands(&r.rec, "ListAzure").len();
    refresh(&mut r);
    let asked = commands(&r.rec, "ListAzure");
    assert_eq!(asked.len(), before + 1);
    assert!(asked.last().unwrap().ends_with("scope: All }"), "{asked:?}");
    r.event(Event::AzureListDone { list: listing(&r) });
    open(&mut r, &AzNode::Tenant(T2.into()));
    let row = node(&r, &AzNode::Subscription(SUB2.into())).unwrap();
    let rr = r.sidebar().row_rect(&row).unwrap();
    r.click(rr.x + 40, rr.y + rr.h / 2, MouseButton::Right);
    r.menu_pick("Refresh");
    let last = commands(&r.rec, "ListAzure").pop().unwrap();
    assert!(last.contains("Subscriptions(") && last.contains(SUB2) && !last.contains(SUB), "{last}");
    r.event(Event::AzureListDone { list: listing(&r) });

    let shop = AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into());
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::SqlServers)] {
        open(&mut r, &n);
    }
    let row = node(&r, &shop).unwrap();
    let rr = r.sidebar().row_rect(&row).unwrap();
    r.click(rr.x + 40, rr.y + rr.h / 2, MouseButton::Right);
    r.menu_pick("Refresh");
    let last = commands(&r.rec, "ListAzure").pop().unwrap();
    let id = server(SUB, "shop-sql").arm_id;
    assert!(last.contains("Server {") && last.contains(&format!("server: {id:?}")), "{last}");
    // The server answers without billing: billing is gone, the App Insights resource is not.
    let list = listing(&r);
    let mut a = answered(TENANT, Query::Sql, SUB, vec![server(SUB, "shop-sql"), database(SUB, "shop-sql", "orders")]);
    a.server = Some(id);
    r.event(Event::AzurePartListed { list, part: Box::new(a) });
    r.event(Event::AzureListDone { list });
    let state = |r: &Rig, name: &str| r.conns().built(&db_id(r, name)).map(|c| c.state.clone()).unwrap();
    assert!(matches!(state(&r, "shop-sql/billing"), kvero_core::config::azure::EntryState::Gone(_)));
    assert_eq!(state(&r, "shop-sql/orders"), kvero_core::config::azure::EntryState::Live);
    assert_eq!(state(&r, "shop-ai"), kvero_core::config::azure::EntryState::Live);
}

/// Shown again with a fresh listing, the view asks nothing; with one older than
/// `refresh_after`, it lists everything; a stale subscription opened lists that one alone;
/// `refresh_after = 0` lists by hand only.
#[test]
fn the_view_refreshes_lazily() {
    let Some(mut r) = Rig::builder().connections("[azure.global]\nrefresh_after = 30\n").scripted() else { return };
    let start = SystemTime::now();
    r.fix_wall_clock(start);
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let n = commands(&r.rec, "ListAzure").len();
    r.chord("b", M::CONTROL | M::SHIFT);
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(commands(&r.rec, "ListAzure").len(), n, "fresh: nothing");
    r.fix_wall_clock(start + Duration::from_secs(31 * 60));
    open(&mut r, &AzNode::Tenant(TENANT.into()));
    open(&mut r, &AzNode::Subscription(SUB.into()));
    let last = commands(&r.rec, "ListAzure").pop().unwrap();
    assert!(last.contains("Subscriptions(") && last.contains(SUB), "a stale subscription opened: {last}");
    r.event(Event::AzureListDone { list: listing(&r) });
    r.chord("b", M::CONTROL | M::SHIFT);
    r.chord("m", M::CONTROL | M::SHIFT);
    assert!(commands(&r.rec, "ListAzure").pop().unwrap().ends_with("scope: All }"), "stale: everything");

    let Some(mut r) = Rig::builder().connections("[azure.global]\nrefresh_after = 0\n").scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert!(commands(&r.rec, "ListAzure").is_empty(), "by hand only");
}

/// A start with the listing in the cache and no listing since: the App Insights resource it
/// holds opens from the switcher, and a run on it reaches the fake server as an `azure-logs`
/// connection on the resource's Application ID, with the token of the `az` set up.
#[test]
fn a_listed_resource_runs_from_the_cache() {
    use super::azure_logs::{fake_az, recorded};
    use kvero_core::config::azure::Listing;
    let fake = kvero_testkit::FakeHttps::start(|req| recorded(if req.method == "GET" { "meta-la-cut.json" } else { "q-data.json" }));
    let az_dir = tempfile::tempdir().unwrap();
    let dir = std::sync::Arc::new(tempfile::tempdir().unwrap());
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let mut l = Listing::new(Cloud::Global);
    l.apply_accounts(accounts(), now);
    l.apply(part(), now);
    let cache = dir.path().join("state").join("azure");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("global.json"), l.encode()).unwrap();
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().folder(dir).connections(SET_UP).settings(settings).start() else { return };
    r.reach_azure_at(&fake);
    r.switch_to("shop-ai");
    assert_eq!(r.tab().connection().id, APP_CONN);
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | summarize count() by Name");
    assert_eq!(r.tab().current_result().map(|res| res.set.rows()), Some(5));
    let paths: Vec<String> = fake.requests().iter().map(|q| q.path.clone()).collect();
    assert!(paths.iter().any(|p| p.contains(&format!("/apps/{APP}/"))), "{paths:?}");
}

/// A managed instance `name` of `sub` with a public endpoint or without, and a database of it.
fn instance(sub: &str, name: &str, public: bool) -> AzItem {
    let mut i = item(ItemKind::ManagedInstance, sub, name);
    i.server = Some(name.into());
    i.host = Some(format!("{name}.abc123def456.database.windows.net"));
    i.public = Some(public);
    i
}

fn instance_db(sub: &str, instance: &str, name: &str) -> AzItem {
    let mut i = item(ItemKind::ManagedDatabase, sub, name);
    i.arm_id = format!("{}/databases/{name}", item(ItemKind::ManagedInstance, sub, instance).arm_id);
    i.server = Some(instance.into());
    i.host = Some(format!("{instance}.abc123def456.database.windows.net"));
    i
}

/// PLAN-AZURE-VIEW section 6: a delegated subscription, a server without public access holding
/// a paused database, and a managed instance; the marks and what their tooltips say.
pub(super) fn sql_tree(r: &mut Rig) {
    let list = listing(r);
    let mut sub = subscription(SUB, "Contoso Prod", TENANT);
    sub.home_tenant = T2.into();
    let tenants = vec![
        AzTenant { id: TENANT.into(), name: Some("Contoso".into()), domain: None },
        AzTenant { id: T2.into(), name: Some("Fabrikam".into()), domain: None },
    ];
    r.event(Event::AzureListed { list, result: Ok(AzAccounts { subscriptions: vec![sub], tenants }) });
    let mut closed = server(SUB, "shop-sql");
    closed.public = Some(false);
    let mut paused = database(SUB, "shop-sql", "orders");
    (paused.public, paused.status) = (Some(false), Some("Paused".into()));
    let items = vec![closed, paused, instance(SUB, "shop-mi", true), instance_db(SUB, "shop-mi", "stock")];
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Sql, SUB, items)) });
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Monitor, SUB, vec![])) });
    r.event(Event::AzureListDone { list });
    for n in [
        AzNode::Subscription(SUB.into()),
        AzNode::Kind(SUB.into(), AzKind::SqlServers),
        AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into()),
        AzNode::Kind(SUB.into(), AzKind::ManagedInstances),
    ] {
        open(r, &n);
    }
}

#[test]
fn sql_rows_carry_what_the_listing_tells_before_a_connect() {
    use kvero::sidebar::AzMark;
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    sql_tree(&mut r);
    let look = |r: &Rig, n: AzNode| r.sidebar().azure_look(&n).cloned().unwrap_or_else(|| panic!("{n:?} is shown"));
    let sub = look(&r, AzNode::Subscription(SUB.into()));
    assert_eq!(sub.marks, [AzMark::Delegated]);
    let tip = sub.tip.unwrap();
    assert!(
        tip.contains("Delegated to this tenant") && tip.contains("Fabrikam") && tip.contains("az account set --subscription <one of ann@contoso.com's>"),
        "{tip}"
    );

    let server = look(&r, AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into()));
    assert_eq!(server.marks, [AzMark::Private, AzMark::Delegated]);
    assert!(server.tip.unwrap().starts_with("shop-sql.database.windows.net\nNo public access"), "its host, then the marks' lines in order");
    let orders = look(&r, AzNode::Resource(db_id(&r, "shop-sql/orders")));
    assert_eq!(orders.marks, [AzMark::Paused, AzMark::Private, AzMark::Delegated]);
    assert!(orders.tip.unwrap().starts_with("orders\non shop-sql.database.windows.net\nPaused when it was listed: the first connect wakes it"));

    // The instance has its public endpoint: no lock. Its database is delegated as well.
    let mi = look(&r, AzNode::Server(SUB.into(), "shop-mi.abc123def456.database.windows.net".into()));
    assert_eq!(mi.marks, [AzMark::Delegated]);
    let mi_conn = mi.conn.expect("the instance's row opens it");
    assert_eq!(
        (mi_conn.host.as_deref(), mi_conn.port, mi_conn.database.as_deref()),
        (Some("shop-mi.public.abc123def456.database.windows.net"), Some(3342), None)
    );
    // A delegated subscription's databases ask by their own tenant, with the account checked.
    assert_eq!((mi_conn.tenant.as_deref(), mi_conn.subscription.as_deref(), mi_conn.account.as_deref()), (Some(T2), None, Some("ann@contoso.com")));
}

/// A managed instance's row folds on a click, as a header, and opens the whole instance on
/// Enter and on a double click, as a connection row does.
#[test]
fn a_managed_instance_row_opens_the_instance() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    sql_tree(&mut r);
    let mi = AzNode::Server(SUB.into(), "shop-mi.abc123def456.database.windows.net".into());
    let id = db_id(&r, "shop-mi");
    open(&mut r, &mi);
    assert!(tree(&r).iter().any(|(n, _)| *n == AzNode::Resource(db_id(&r, "shop-mi/stock"))), "a click opened it as a header");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, id, "Enter opened the instance here");
    assert!(tree(&r).iter().any(|(n, _)| *n == AzNode::Resource(db_id(&r, "shop-mi/stock"))), "and did not fold it");
    let row = node(&r, &mi).unwrap();
    let tabs = r.tabs().len();
    let rr = r.sidebar().row_rect(&row).unwrap();
    r.double_click(rr.x + 40, rr.y + rr.h / 2, NONE);
    assert_eq!((r.tabs().len(), r.tab().connection().id.clone()), (tabs + 1, id.clone()), "a double click opens it in a new tab");
}

/// PLAN-AZURE-VIEW section 7: a script set on a subscription reaches its SQL databases only, and
/// the engine is told where it was set, which the user's word that it may run is kept by.
#[test]
fn a_script_set_on_a_subscription_is_sent_with_where_it_was_set() {
    let file = format!("{SET_UP}\n[script.fw]\nrun = [\"true\"]\n\n[azure.global.subscription.{SUB}]\nbefore = \"fw\"\n");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let scopes = r
        .rec
        .0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::SetConfig { script_scopes, .. } => Some(script_scopes.clone()),
            _ => None,
        })
        .unwrap();
    let mut ids: Vec<String> = scopes.iter().map(|(id, _)| id.clone()).collect();
    ids.sort();
    let mut dbs = vec![db_id(&r, "shop-sql/orders"), db_id(&r, "shop-sql/billing")];
    dbs.sort();
    assert_eq!(ids, dbs, "the databases, not the App Insights resource");
    assert_eq!(scopes[0].1.key, format!("azure:global:{SUB}"));
    assert_eq!(scopes[0].1.label, "the SQL databases of the subscription Contoso Prod");
}

/// Opens the menu of `n`'s row.
fn row_menu(r: &mut Rig, n: &AzNode) {
    let row = node(r, n).unwrap_or_else(|| panic!("{n:?} is shown"));
    let rr = r.sidebar().row_rect(&row).unwrap();
    r.click(rr.x + 40, rr.y + rr.h / 2, MouseButton::Right);
}

/// PLAN-AZURE-VIEW sections 8 and 10: the menus write the settings at the row's level, which
/// the rows under it inherit and their tooltips say where from; MCP on the whole account holds
/// for the tenants listed then; a server's SSH host is written with the tenant it is listed in;
/// what is hidden leaves the tree and comes back from the header's menu.
#[test]
fn the_menus_set_what_the_rows_under_them_inherit() {
    let file = format!("[ssh.jump]\nhost = \"jump.example\"\n\n{SET_UP}");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let sub = AzNode::Subscription(SUB.into());
    let server = AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into());
    for n in [AzNode::Tenant(TENANT.into()), sub.clone(), AzNode::Kind(SUB.into(), AzKind::SqlServers), server.clone()] {
        open(&mut r, &n);
    }
    row_menu(&mut r, &sub);
    r.menu_pick("Environment ▸");
    assert!(r.menu_entries().iter().any(|e| e.label == "Inherit" && e.checked == Some(true)), "{:?}", r.menu_entries());
    r.menu_pick("dev");
    let path = connections_path(r.dir.path());
    let text = || std::fs::read_to_string(&path).unwrap();
    assert!(text().contains(&format!("[azure.global.subscription.{SUB}]\nenv = \"dev\"\n")), "{}", text());
    let orders = r.conns().find(&db_id(&r, "shop-sql/orders")).cloned().unwrap();
    assert_eq!(orders.env, Some(kvero_core::config::Env::Dev));

    // The whole account opened to MCP: for the two tenants listed, written as such.
    let header = r.sidebar().row_rect(&Row::Section(kvero::sidebar::Section::Azure)).unwrap();
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("MCP for the whole account ▸");
    r.menu_pick("schema");
    let t = text();
    assert!(t.contains("[azure.global]\nmcp = \"schema\"\nmcp_tenants = [") && t.contains(TENANT) && t.contains(T2), "{t}");
    let orders = node(&r, &AzNode::Resource(db_id(&r, "shop-sql/orders"))).unwrap();
    let Row::Az(a) = orders else { unreachable!() };
    let tip = r.sidebar().azure_look(&a.node).unwrap().tip.clone().unwrap();
    assert!(tip.contains("MCP: schema, from the whole account") && tip.contains("Environment: dev, from Contoso Prod"), "{tip}");

    // A server's SSH host, with its tenant.
    row_menu(&mut r, &server);
    r.menu_pick("Go through SSH host ▸");
    r.menu_pick("jump");
    assert!(text().contains(&format!("[azure.global.resource.\"shop-sql.database.windows.net\"]\ntenant = \"{TENANT}\"\nssh = \"jump\"\n")), "{}", text());
    assert_eq!(r.conns().find(&db_id(&r, "shop-sql/billing")).and_then(|c| c.ssh.clone()).as_deref(), Some("jump"));

    // Hidden, and shown again from the header.
    row_menu(&mut r, &sub);
    r.menu_pick("Hide");
    assert!(node(&r, &sub).is_none(), "hidden");
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("Show Contoso Prod");
    assert!(node(&r, &sub).is_some(), "shown again");
    assert!(!text().contains("hide"), "{}", text());
}

/// PLAN-AZURE-VIEW section 9: "Save as connection…" opens the form filled from the listed
/// resource, for a profile with an id of its own; once saved, the resource shows once, as that
/// profile, whose row opens it, and its listed connection is closed to MCP and no longer built.
#[test]
fn a_resource_saved_as_a_connection_shows_as_the_profile() {
    let file = format!("{SET_UP}mcp = \"run\"\n");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
        open(&mut r, &n);
    }
    let listed = db_id(&r, "shop-ai");
    assert!(r.conns().built(&listed).unwrap().open_to_mcp);
    // The switcher offers it, matched by where the view shows it as a profile is by its group.
    let offered = |r: &Rig| {
        let (items, ids) = r.conns().switcher_items(&Theme::default());
        items.into_iter().zip(ids).filter(|(i, _)| i.text == "shop-ai").map(|(i, id)| (id, i.extra)).collect::<Vec<_>>()
    };
    let before = offered(&r);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].0, listed);
    assert!(before[0].1.starts_with("Contoso Contoso Prod shop "), "tenant, subscription, resource group: {before:?}");
    row_menu(&mut r, &AzNode::Resource(listed.clone()));
    r.menu_pick("Save as connection…");
    let draft = r.modal::<ConnForm>().draft.clone();
    assert_eq!((draft.name.as_str(), draft.app_id.as_deref(), draft.tenant.as_deref()), ("shop-ai", Some(APP), Some(TENANT)));
    assert_eq!(draft.mcp, kvero_core::config::McpAccess::Run, "the MCP level in effect");
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "saved; notice {:?}", r.notice());
    let profile = r.conns().profiles().iter().find(|c| c.name == "shop-ai").cloned().expect("the profile");
    assert!(!kvero_core::config::azure::is_built(&profile.id), "an id of its own");

    let b = r.conns().built(&listed).unwrap();
    assert_eq!((b.saved_as.as_deref(), b.open_to_mcp, b.built), (Some(profile.id.as_str()), false, false));
    assert_eq!(offered(&r).into_iter().map(|(id, _)| id).collect::<Vec<_>>(), std::slice::from_ref(&profile.id), "offered once, as the profile");
    let row = node(&r, &AzNode::Resource(profile.id.clone())).expect("the row is the profile's");
    assert!(node(&r, &AzNode::Resource(listed)).is_none(), "shown once");
    let Row::Az(a) = &row else { unreachable!() };
    let look = r.sidebar().azure_look(&a.node).cloned().unwrap();
    assert!(look.tip.unwrap().starts_with("shop-ai\nSaved as the connection shop-ai"));
    click_row(&mut r, &row);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, profile.id, "the row opens the profile");
}

/// A Log Analytics workspace `name` of `sub` with its Workspace ID, and an App Insights resource
/// that writes to it.
pub(super) fn workspace(sub: &str, name: &str, id: &str) -> AzItem {
    let mut i = item(ItemKind::Workspace, sub, name);
    i.target = Some(id.into());
    i
}

/// PLAN-AZURE-VIEW section 3: the header's menu groups the tree by resource group, each group
/// with every kind in it, and shows workspaces once the kinds filter takes them; the session
/// keeps both. An App Insights resource whose workspace is listed opens it from its menu.
#[test]
fn the_tree_groups_by_resource_group_and_shows_workspaces_when_asked() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let list = listing(&r);
    r.event(Event::AzureListed { list, result: Ok(accounts()) });
    let ws = workspace(SUB, "shop-logs", "8e3f0000-0000-4000-8000-000000000000");
    let mut ai = app(SUB, "shop-ai", APP);
    ai.workspace = Some(ws.arm_id.clone());
    let mut crm = app(SUB, "crm-ai", "9f4a0000-0000-4000-8000-000000000000");
    crm.resource_group = "crm".into();
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Monitor, SUB, vec![ai, ws, crm])) });
    r.event(Event::AzurePartListed {
        list,
        part: Box::new(answered(TENANT, Query::Sql, SUB, vec![server(SUB, "shop-sql"), database(SUB, "shop-sql", "orders")])),
    });
    r.event(Event::AzureListDone { list });
    open(&mut r, &AzNode::Subscription(SUB.into()));
    let kinds = |r: &Rig| tree(r).into_iter().filter_map(|(n, _)| if let AzNode::Kind(_, k) = n { Some(k) } else { None }).collect::<Vec<_>>();
    assert_eq!(kinds(&r), [AzKind::Apps, AzKind::SqlServers], "no workspaces by default");

    let header = r.sidebar().row_rect(&Row::Section(kvero::sidebar::Section::Azure)).unwrap();
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("Log Analytics workspaces");
    assert_eq!(kinds(&r), [AzKind::Apps, AzKind::SqlServers, AzKind::Workspaces]);

    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("Group by resource group");
    let groups: Vec<AzNode> = tree(&r).into_iter().map(|(n, _)| n).filter(|n| matches!(n, AzNode::Group(..))).collect();
    assert_eq!(groups, [AzNode::Group(SUB.into(), "crm".into()), AzNode::Group(SUB.into(), "shop".into())]);
    open(&mut r, &AzNode::Group(SUB.into(), "shop".into()));
    let ai_id = db_id(&r, "shop-ai");
    let ws_id = db_id(&r, "shop-logs");
    let under: Vec<AzNode> = tree(&r).into_iter().map(|(n, _)| n).collect();
    for n in [AzNode::Resource(ai_id.clone()), AzNode::Resource(ws_id.clone()), AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into())] {
        assert!(under.contains(&n), "{n:?} under its group: {under:?}");
    }
    assert!(!under.contains(&AzNode::Resource(db_id(&r, "crm-ai"))), "another group, folded");

    row_menu(&mut r, &AzNode::Resource(ai_id));
    r.menu_pick("Open its workspace");
    assert_eq!(r.tab().connection().id, ws_id);

    r.save_session();
    let text = std::fs::read_to_string(r.dir.path().join("state").join("session")).unwrap_or_default();
    assert!(text.contains("azure-show group apps sql workspaces"), "{text}");
}

/// How many listings the app asked so far.
fn listings(r: &Rig) -> usize {
    commands(&r.rec, "ListAzure").len()
}

/// The menu's entries on row `n`, by label.
fn offered(r: &mut Rig, n: &AzNode) -> Vec<String> {
    row_menu(r, n);
    r.menu_entries().into_iter().map(|i| i.label).collect()
}

/// `az` names every tenant the account reaches, also one without a subscription, which the tree
/// does not show: MCP for the whole account does not hold for it, so what is granted there later
/// starts closed.
#[test]
fn mcp_for_the_whole_account_is_for_the_tenants_the_tree_shows() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let list = listing(&r);
    let mut a = accounts();
    a.tenants.push(AzTenant { id: T2.into(), name: Some("Fabrikam".into()), domain: None });
    r.event(Event::AzureListed { list, result: Ok(a) });
    r.event(Event::AzurePartListed { list, part: Box::new(part()) });
    r.event(Event::AzureListDone { list });
    let header = r.sidebar().row_rect(&Row::Section(kvero::sidebar::Section::Azure)).unwrap();
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("MCP for the whole account ▸");
    r.menu_pick("run");
    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    assert!(text.contains(&format!("mcp_tenants = [\"{TENANT}\"]")), "{text}");
    refresh(&mut r);
    two_tenants(&mut r);
    assert!(r.conns().built(APP_CONN).unwrap().open_to_mcp);
    let later = db_id(&r, "fab-ai");
    assert!(!r.conns().built(&later).unwrap().open_to_mcp);
}

/// A managed instance a profile names opens as that profile, and its row says so; its
/// databases are still the view's.
#[test]
fn an_instance_a_profile_names_opens_as_the_profile() {
    let file = format!(
        "{}{SET_UP}[[connection]]\nid = \"mi\"\nname = \"My instance\"\nengine = \"mssql\"\nauth = \"entra-cli\"\n\
host = \"shop-mi.public.abc123def456.database.windows.net\"\nport = 3342\n",
        sqlite("a1", "Orders")
    );
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    sql_tree(&mut r);
    assert_eq!(r.tab().connection().id, "a1");
    let n = AzNode::Server(SUB.into(), "shop-mi.abc123def456.database.windows.net".into());
    let look = r.sidebar().azure_look(&n).cloned().unwrap();
    assert!(look.marks.contains(&kvero::sidebar::AzMark::Saved), "{:?}", look.marks);
    assert!(look.tip.as_deref().is_some_and(|t| t.contains("Saved as the connection My instance")), "{:?}", look.tip);
    row_menu(&mut r, &n);
    r.menu_pick("Open");
    assert_eq!(r.tab().connection().id, "mi");
}

/// "Save as connection…" on shop-ai, saved as it is: the profile's id.
fn save_shop_ai(r: &mut Rig) -> String {
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
        open(r, &n);
    }
    row_menu(r, &AzNode::Resource(APP_CONN.into()));
    r.menu_pick("Save as connection…");
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Enter, NONE);
    r.conns().profiles().iter().find(|c| c.name == "shop-ai").map(|c| c.id.clone()).expect("saved")
}

/// A saved resource's menu offers what works on it: the profile's form in place of the view's
/// settings, its IDs, and Refresh, which lists its subscription.
#[test]
fn a_saved_rows_menu_is_the_profiles() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let row = AzNode::Resource(save_shop_ai(&mut r));
    let labels = offered(&mut r, &row);
    assert_eq!(labels, ["Open", "Open in a new tab", "Refresh", "Copy ID", "Copy resource ID", "Edit the connection…"]);
    let before = listings(&r);
    r.menu_pick("Refresh");
    let asked = commands(&r.rec, "ListAzure");
    assert!(asked.len() == before + 1 && asked[before].contains("Subscriptions(") && asked[before].contains(SUB), "{asked:?}");
    row_menu(&mut r, &row);
    r.menu_pick("Edit the connection…");
    assert_eq!(r.modal::<ConnForm>().field("Name").map(|f| f.0).as_deref(), Some("shop-ai"));
}

/// Plays a listing of `SUB` with 80 servers of a database each, and opens their heading.
fn many_servers(r: &mut Rig) {
    let items = (0..80).flat_map(|i| [server(SUB, &format!("srv{i:02}")), database(SUB, &format!("srv{i:02}"), "db")]).collect();
    one_subscription(r, vec![], items);
    for n in [AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::SqlServers)] {
        open(r, &n);
    }
    // Opening the subscription listed it again: over, so that a listing shows as one asked now.
    let running = listing(r);
    r.event(Event::AzureListDone { list: running });
    r.draw();
}

/// Whether all of `row` is in the part of the list it is drawn in, and that part in the window.
fn in_sight(r: &Rig, row: &Row) -> bool {
    let (rr, view) = (r.sidebar().row_rect(row).unwrap(), r.sidebar().row_view(row).unwrap());
    rr.h > 0 && rr.y >= view.y && rr.bottom() <= view.bottom()
}

/// A long tree scrolls by itself: the header with its buttons, the filter and the tab's header
/// stay where they are, the history keeps room, and what is typed into the filter shows.
#[test]
fn the_tree_scrolls_between_headers_that_stay() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    many_servers(&mut r);
    let stay = [Row::Section(kvero::sidebar::Section::Azure), Row::AzFilter, Row::ThisTab];
    let before: Vec<_> = stay.iter().map(|row| r.sidebar().row_rect(row).unwrap()).collect();
    assert!(stay.iter().all(|row| in_sight(&r, row)), "{before:?}");
    let buttons = r.sidebar().header_buttons();
    let first = node(&r, &AzNode::Subscription(SUB.into())).unwrap();
    assert!(in_sight(&r, &first));

    // Over the headers the wheel moves nothing, over the tree the tree.
    for at in &before {
        r.send(Input::PointerMove { x: f64::from(at.x + 60), y: f64::from(at.y + at.h / 2) });
        r.send(Input::WheelLines { x: 0.0, y: -30.0, mods: NONE });
    }
    r.pass(Duration::from_millis(1000));
    r.wake(r.now());
    r.draw();
    assert_eq!(stay.iter().map(|row| r.sidebar().row_rect(row).unwrap()).collect::<Vec<_>>(), before);
    let rr = r.sidebar().row_rect(&first).unwrap();
    r.send(Input::PointerMove { x: f64::from(rr.x + 60), y: f64::from(rr.y + 60) });
    r.send(Input::WheelLines { x: 0.0, y: -30.0, mods: NONE });
    r.pass(Duration::from_millis(1000));
    r.wake(r.now());
    r.draw();
    assert!(!in_sight(&r, &first), "the tree scrolled");
    assert_eq!(stay.iter().map(|row| r.sidebar().row_rect(row).unwrap()).collect::<Vec<_>>(), before);
    assert_eq!(r.sidebar().header_buttons(), buttons);
    let asked = listings(&r);
    refresh(&mut r);
    assert_eq!(listings(&r), asked + 1, "Refresh where it was");

    // End goes to the last row of the history's part, Home to the header, each in sight.
    r.focus(Focus::Sidebar);
    r.key(NamedKey::End, NONE);
    let last = r.sidebar().selected().cloned().unwrap();
    r.key(NamedKey::Home, NONE);
    assert_eq!(r.sidebar().selected(), Some(&stay[0]), "from {last:?}");
    // Down goes over from the header into the tree, past the filter, and the tree follows.
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.sidebar().selected(), Some(&first));
    r.pass(Duration::from_millis(1000));
    r.wake(r.now());
    r.draw();
    assert!(in_sight(&r, &first));
}

/// What the filter finds gets the cursor: Enter opens the best match, whatever headers are
/// over it and whatever else has the letters in order (srv07 for "srv70"). Esc leaves the cursor on it, in sight, where it has a row without the filter.
#[test]
fn enter_opens_what_the_filter_found() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    r.type_text("orders");
    let orders = db_id(&r, "shop-sql/orders");
    assert_eq!(r.sidebar().selected(), node(&r, &AzNode::Resource(orders.clone())).as_ref());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, orders);

    // In a long tree the match is far down without the filter: Esc shows it there.
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    many_servers(&mut r);
    open(&mut r, &AzNode::Server(SUB.into(), "srv01.database.windows.net".into()));
    let running = listing(&r);
    r.event(Event::AzureListDone { list: running });
    r.focus(Focus::Sidebar);
    r.type_text("srv70");
    let found = r.sidebar().selected().cloned().unwrap();
    assert_eq!(Some(&found), node(&r, &AzNode::Resource(db_id(&r, "srv70/db"))).as_ref());
    // The server itself stays, the cursor on it, as its databases are folded again.
    r.key(NamedKey::ArrowUp, NONE);
    let row = node(&r, &AzNode::Server(SUB.into(), "srv70.database.windows.net".into())).unwrap();
    assert_eq!(r.sidebar().selected(), Some(&row));
    r.key(NamedKey::Escape, NONE);
    assert_eq!((r.sidebar().filter(), r.sidebar().selected()), ("", Some(&row)));
    assert!(in_sight(&r, &row), "{:?}", r.sidebar().row_rect(&row));
}

/// A filter that takes nothing says so; its button empties it, and Ctrl+V puts the first line
/// of the clipboard in.
#[test]
fn the_filter_says_that_nothing_matches_and_is_emptied_and_pasted_into() {
    use kvero::sidebar::Message;
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    assert!(r.sidebar().clear_button().is_empty(), "nothing to empty");
    r.type_text("zzz");
    assert_eq!(upper(&r)[1..], [Row::AzFilter, Row::Message(Message::NoMatch)]);
    assert_eq!(r.sidebar().selected(), Some(&Row::Section(kvero::sidebar::Section::Azure)), "not on the history under it");
    let b = r.sidebar().clear_button();
    assert_eq!(r.rest_on(b.x + b.w / 2, b.y + b.h / 2).as_deref(), Some("Empty the filter (Esc)"));
    r.click(b.x + b.w / 2, b.y + b.h / 2, MouseButton::Left);
    assert_eq!((r.sidebar().filter(), tree(&r).len()), ("", 2));
    r.host.clipboard = Some("  billing\nnot this".into());
    r.chord("v", M::CONTROL);
    assert_eq!(r.sidebar().filter(), "billing");
    assert_eq!(r.sidebar().selected(), node(&r, &AzNode::Resource(db_id(&r, "shop-sql/billing"))).as_ref());
}

/// The first time the view shows the cursor is on what there is to do: the opt-in, and once
/// something is listed the first row of the tree.
#[test]
fn the_first_visit_starts_on_what_there_is_to_do() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(r.sidebar().selected(), Some(&Row::Button(Button::UseAzureCli)));
    r.key(NamedKey::Enter, NONE);
    assert!(written(&r).contains("[azure.global]"), "Enter presses it");
    one_subscription(&mut r, vec![app(SUB, "shop-ai", APP)], vec![]);
    assert_eq!(r.sidebar().selected(), node(&r, &AzNode::Subscription(SUB.into())).as_ref());
}

/// Names that start alike are told apart: each row knows how much of its start the one beside
/// it has too, which is what goes when there is no room, and its tooltip has it whole.
#[test]
fn names_that_start_alike_are_told_apart() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let server_name = "sql-contoso-platform-prod-weu-001";
    let names = ["sqldb-contoso-platform-billing-prod", "sqldb-contoso-platform-orders-prod", "telemetry"];
    let mut items = vec![server(SUB, server_name)];
    items.extend(names.iter().map(|n| database(SUB, server_name, n)));
    one_subscription(&mut r, vec![], items);
    let host = format!("{server_name}.database.windows.net");
    for n in [AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::SqlServers), AzNode::Server(SUB.into(), host.clone())] {
        open(&mut r, &n);
    }
    let of = |name: &str| look(&r, &AzNode::Resource(db_id(&r, &format!("{server_name}/{name}"))));
    let start = "sqldb-contoso-platform-".len();
    assert_eq!(names.map(|n| of(n).shared), [start, start, 0]);
    let row = node(&r, &AzNode::Resource(db_id(&r, &format!("{server_name}/{}", names[0])))).unwrap();
    assert_eq!(of(names[0]).kind, None, "its heading says what it is");
    let rr = r.sidebar().row_rect(&row).unwrap();
    let tip = r.rest_on(rr.x + 60, rr.y + rr.h / 2).expect("its tooltip");
    assert!(tip.starts_with(&format!("{}\non {host}\n", names[0])), "{tip}");
}

/// Where the Azure CLI has to sign in again, the rows of the subscription and its tenant say so
/// and their menus copy the command for that tenant.
#[test]
fn a_sign_in_that_ended_is_mended_from_the_menu() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let command = format!("az login --tenant {TENANT}");
    refresh(&mut r);
    let list = listing(&r);
    let mut failed = answered(TENANT, Query::Sql, SUB, vec![]);
    failed.named.clear();
    failed.error = Some(format!("the Azure CLI could not get a token (AADSTS700082, tenant {TENANT}): run `{command}`, then try again"));
    r.event(Event::AzurePartListed { list, part: Box::new(failed) });
    r.event(Event::AzureListDone { list });
    let (tenant, other) = (AzNode::Tenant(TENANT.into()), AzNode::Tenant(T2.into()));
    assert!(!offered(&mut r, &other).contains(&"Copy sign-in command".to_string()), "nothing failed there");
    r.key(NamedKey::Escape, NONE);
    open(&mut r, &tenant);
    for n in [tenant, AzNode::Subscription(SUB.into())] {
        let l = look(&r, &n);
        assert!(l.warn && l.tip.as_deref().is_some_and(|t| t.contains(&command) && t.contains("menu copies the command")), "{:?}", l.tip);
        r.host.clipboard = None;
        row_menu(&mut r, &n);
        r.menu_pick("Copy sign-in command");
        assert_eq!(r.host.clipboard.as_deref(), Some(command.as_str()));
    }
}

/// Nobody signed in: the message has the command under it, to copy.
#[test]
fn not_signed_in_offers_the_command() {
    use kvero::sidebar::Message;
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let list = listing(&r);
    r.event(Event::AzureListed { list, result: Ok(AzAccounts::default()) });
    r.event(Event::AzureListDone { list });
    assert_eq!(upper(&r)[1..], [Row::Message(Message::NotSignedIn), Row::Button(Button::CopySignIn)]);
    assert!(!r.sidebar().header_buttons()[0].is_empty(), "with Refresh over it, for when that is done");
    r.sidebar_select(Row::Button(Button::CopySignIn));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.host.clipboard.as_deref(), Some("az login"));
}

/// A second menu says what "Inherit" comes to and where from, and what each MCP level lets a
/// client do. Esc and Left go back to the menu it came from, on the same item; Right opens it.
#[test]
fn a_second_menu_says_what_is_inherited_and_goes_back() {
    let file = format!("{SET_UP}\n[azure.global.tenant.{TENANT}]\nmcp = \"run\"\n");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    open(&mut r, &AzNode::Tenant(TENANT.into()));
    let sub = AzNode::Subscription(SUB.into());
    let why = |r: &Rig, label: &str| r.menu_entries().into_iter().find(|e| e.label == label).map(|e| e.why).unwrap_or_default();

    row_menu(&mut r, &sub);
    r.menu_pick("MCP ▸");
    assert_eq!(r.menu_lit().as_deref(), Some("Inherit"), "by key it starts on what is set");
    assert_eq!(why(&r, "Inherit"), "run, from Contoso");
    assert_eq!(why(&r, "schema"), "describe, check and propose");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.menu_lit().as_deref(), Some("MCP ▸"), "back on the item it came from");
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(why(&r, "Inherit"), "no environment");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(r.menu_lit().as_deref(), Some("Environment ▸"));
    r.key(NamedKey::Escape, NONE);
    assert!(r.menu_items().is_none(), "Esc closes the first menu");

    header_menu(&mut r);
    r.menu_pick("MCP for the whole account ▸");
    assert_eq!(why(&r, "Not set"), "off, but where it is set closer");
    r.menu_pick("◂ Back");
    assert_eq!(r.menu_lit().as_deref(), Some("MCP for the whole account ▸"));
}

/// SQL databases of the view sign in with Entra ID, so MCP clients never run on them: the MCP menu
/// and the row's tooltip say so where the level is set, and an App Insights resource runs as it is
/// set.
#[test]
fn the_view_says_that_sql_databases_run_nothing_over_mcp() {
    let file = format!("{SET_UP}mcp = \"run\"\nmcp_tenants = [\"{TENANT}\"]\n");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    open(&mut r, &AzNode::Tenant(TENANT.into()));
    let sub = AzNode::Subscription(SUB.into());
    let server = AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into());
    for n in [&sub, &AzNode::Kind(SUB.into(), AzKind::Apps), &AzNode::Kind(SUB.into(), AzKind::SqlServers), &server] {
        open(&mut r, n);
    }
    let (app, db) = (AzNode::Resource(APP_CONN.into()), AzNode::Resource(db_id(&r, "shop-sql/orders")));
    let says = |r: &Rig, n: &AzNode| look(r, n).tip.unwrap().lines().find(|l| l.starts_with("MCP: ")).unwrap().to_string();
    assert_eq!(says(&r, &db), "MCP: run, from the whole account, but as schema: it signs in with Entra ID");
    assert_eq!(says(&r, &app), "MCP: run, from the whole account");

    let mut run_says = |n: Option<&AzNode>| {
        match n {
            Some(n) => row_menu(&mut r, n),
            None => header_menu(&mut r),
        }
        r.menu_pick(if n.is_some() { "MCP ▸" } else { "MCP for the whole account ▸" });
        let why = r.menu_entries().into_iter().find(|e| e.label == "run").unwrap().why;
        r.key(NamedKey::Escape, NONE);
        r.key(NamedKey::Escape, NONE);
        why
    };
    for sql in [&server, &db] {
        assert_eq!(run_says(Some(sql)), "as schema: SQL databases sign in with Entra ID");
    }
    for wide in [Some(&sub), None] {
        assert_eq!(run_says(wide), "also explain and run, each approved here; SQL databases as schema");
    }
    assert_eq!(run_says(Some(&app)), "also explain and run, each approved here");
}

/// While a listing runs the header's Refresh is Stop: the engine gives the listing up, what
/// waited for it goes, and what came so far stays. A double click on Refresh does not stop it.
#[test]
fn a_listing_can_be_stopped() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let [b, _] = r.sidebar().header_buttons();
    let (x, y) = (b.x + b.w / 2, b.y + b.h / 2);
    r.double_click(x, y, NONE);
    let list = listing(&r);
    assert!(commands(&r.rec, "CancelListAzure").is_empty(), "the second press of a double click stops nothing");
    assert!(r.rest_on(x, y).is_some_and(|t| t.starts_with("Stop listing")));
    r.event(Event::AzureListed { list, result: Ok(accounts()) });
    r.event(Event::AzurePartListed {
        list,
        part: Box::new(answered(TENANT, Query::Monitor, SUB, vec![app(SUB, "new-ai", "7f2d0000-0000-4000-8000-000000000000")])),
    });
    // One more waits: it goes with the listing it waits for.
    r.chord("r", NONE);
    let before = listings(&r);
    r.pass(Duration::from_millis(1000));
    r.click(x, y, MouseButton::Left);
    assert_eq!(commands(&r.rec, "CancelListAzure"), [format!("CancelListAzure {{ list: {list} }}")]);
    assert_eq!(listings(&r), before, "nothing starts after it");
    assert!(r.notice().is_some_and(|n| n.starts_with("Stopped listing")), "{:?}", r.notice());
    assert!(r.conns().all().iter().any(|c| c.name == "new-ai"), "what came stays");
    assert!(r.conns().all().iter().any(|c| c.name == "shop-sql/orders"), "and what was there");
    r.event(Event::AzureListDone { list });
    assert_eq!(r.rest_on(x, y).as_deref(), Some("List everything again"));
    refresh(&mut r);
    assert_eq!(listings(&r), before + 1, "and it can be listed again");
}

/// `[azure.china]` alone sets up no view: it offers the set-up, and nothing is listed unseen.
#[test]
fn a_cloud_the_view_does_not_show_is_not_listed() {
    let Some(mut r) = Rig::builder().connections("[azure.china]\nmcp = \"run\"\n").scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert!(r.sidebar().rows.contains(&Row::Button(Button::UseAzureCli)));
    assert!(commands(&r.rec, "ListAzure").is_empty(), "{:?}", commands(&r.rec, "ListAzure"));
}

/// A tab closed on a listed resource that was saved as a profile since comes back on it. What
/// was kept by the listed id alone (the history) finds the profile.
#[test]
fn a_closed_tab_on_a_saved_resource_comes_back_on_it() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{SET_UP}", sqlite("a1", "Orders"))).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    r.chord("t", M::CONTROL);
    r.switch_to("shop-ai");
    r.focus(Focus::Editor);
    r.type_text("requests");
    assert_eq!(r.tab().connection().id, APP_CONN);
    let profile = save_shop_ai(&mut r);
    r.focus(Focus::Editor);
    r.chord("w", M::CONTROL);
    refresh(&mut r);
    two_tenants(&mut r);
    assert_eq!(r.tabs().len(), 1);
    r.chord("t", M::CONTROL | M::SHIFT);
    assert_eq!((r.tab().connection().id.as_str(), r.tab().editor().text().as_str()), (APP_CONN, "requests"));

    // The next start without the tab: nothing uses the listed connection, and its id stands for
    // the profile.
    let Some(mut r) = Rig::builder().connections(&format!("{}{SET_UP}", sqlite("a1", "Orders"))).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let other = save_shop_ai(&mut r);
    assert_ne!(other, profile, "another start, another profile");
    assert!(r.conns().get(APP_CONN).is_none(), "not built: nothing uses it");
    assert_eq!(r.conns().standing_for(APP_CONN).map(|c| c.id), Some(other));
}

/// Opens the menu of the view's header.
fn header_menu(r: &mut Rig) {
    let header = r.sidebar().row_rect(&Row::Section(kvero::sidebar::Section::Azure)).unwrap();
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
}

/// Plays a listing of `SUB` alone with these answers to its two queries, for the listing asked
/// last.
fn one_subscription(r: &mut Rig, monitor: Vec<AzItem>, sql: Vec<AzItem>) {
    let list = listing(r);
    r.event(Event::AzureListed { list, result: Ok(accounts()) });
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Monitor, SUB, monitor)) });
    r.event(Event::AzurePartListed { list, part: Box::new(answered(TENANT, Query::Sql, SUB, sql)) });
    r.event(Event::AzureListDone { list });
}

fn look(r: &Rig, n: &AzNode) -> kvero::sidebar::AzLook {
    r.sidebar().azure_look(n).cloned().unwrap_or_else(|| panic!("{n:?} is shown"))
}

fn written(r: &Rig) -> String {
    std::fs::read_to_string(connections_path(r.dir.path())).unwrap()
}

/// With `refresh_after = 0` nothing is asked when the view shows: it says that nothing is
/// listed yet. Refresh asks, and the view says so before the first answer.
#[test]
fn a_view_that_was_never_listed_says_so() {
    use kvero::sidebar::Message;
    let Some(mut r) = Rig::builder().connections("[azure.global]\nrefresh_after = 0\n").scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(upper(&r)[1..], [Row::Message(Message::NotListed)]);
    refresh(&mut r);
    assert_eq!(upper(&r)[1..], [Row::Message(Message::Listing)]);

    // Listed when it shows for the first time, it says so at once.
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    assert_eq!(upper(&r)[1..], [Row::Message(Message::Listing)]);
}

/// A hidden tenant hides its subscriptions, also one whose own table says `hide = false`, as it
/// closes what they hold.
#[test]
fn a_hidden_tenant_hides_what_is_under_it() {
    let file = format!("{SET_UP}\n[azure.global.tenant.{TENANT}]\nhide = true\n\n[azure.global.subscription.{SUB}]\nhide = false\n");
    let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    assert_eq!(tree(&r), [(AzNode::Subscription(SUB2.into()), 1)], "Fabrikam's alone, so without a tenant level");
    assert!(r.conns().built(APP_CONN).unwrap().hidden);
}

/// Two subscriptions of one tenant, whose ID `az` writes in another case, are one tenant's.
#[test]
fn a_tenant_in_another_case_is_one_tenant() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let tenant = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
    let list = listing(&r);
    let subscriptions = vec![subscription(SUB, "A", tenant), subscription(SUB2, "B", &tenant.to_uppercase())];
    r.event(Event::AzureListed { list, result: Ok(AzAccounts { subscriptions, tenants: Vec::new() }) });
    r.event(Event::AzureListDone { list });
    assert_eq!(tree(&r), [(AzNode::Subscription(SUB.into()), 1), (AzNode::Subscription(SUB2.into()), 1)]);
}

/// A SQL server without a database has no row, however the tree groups: it opens nothing. One
/// with databases is found by its resource group.
#[test]
fn servers_show_with_their_databases() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    let mut crm = server(SUB, "sales-sql");
    crm.resource_group = "crm".into();
    let mut empty = server(SUB, "empty-sql");
    empty.resource_group = "spare".into();
    one_subscription(&mut r, vec![], vec![crm, database(SUB, "sales-sql", "orders"), empty]);
    let sales = AzNode::Server(SUB.into(), "sales-sql.database.windows.net".into());
    for n in [AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::SqlServers)] {
        open(&mut r, &n);
    }
    let servers = |r: &Rig| tree(r).into_iter().map(|(n, _)| n).filter(|n| matches!(n, AzNode::Server(..))).collect::<Vec<_>>();
    assert_eq!(servers(&r), std::slice::from_ref(&sales));
    r.type_text("crm");
    assert_eq!(servers(&r), std::slice::from_ref(&sales));
    assert!(tree(&r).iter().any(|(n, _)| *n == AzNode::Resource(db_id(&r, "sales-sql/orders"))), "with all it holds");
    r.key(NamedKey::Escape, NONE);
    header_menu(&mut r);
    r.menu_pick("Group by resource group");
    let groups: Vec<AzNode> = tree(&r).into_iter().map(|(n, _)| n).filter(|n| matches!(n, AzNode::Group(..))).collect();
    assert_eq!(groups, [AzNode::Group(SUB.into(), "crm".into())]);
    assert!(r.session_due().is_some(), "the session keeps the choice");
}

/// A database saved as a profile keeps what the listing tells of it: paused, reached only from
/// its network unless the profile goes through an SSH host, and no longer listed.
#[test]
fn a_saved_database_keeps_its_marks_and_its_state() {
    use kvero::sidebar::AzMark;
    let file = |ssh: &str| {
        format!(
            "{SET_UP}\n[ssh.jump]\nhost = \"jump.example\"\n\n[[connection]]\nid = \"orders\"\nname = \"Orders\"\nengine = \"mssql\"\n\
             auth = \"entra-cli\"\nhost = \"shop-sql.database.windows.net\"\ndatabase = \"orders\"\n{ssh}"
        )
    };
    let Some(mut r) = Rig::builder().connections(&file("")).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    sql_tree(&mut r);
    let row = AzNode::Resource("orders".into());
    let host = AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into());
    let l = look(&r, &row);
    assert_eq!(l.marks, [AzMark::Paused, AzMark::Private, AzMark::Delegated, AzMark::Saved]);
    let tip = l.tip.unwrap();
    assert!(tip.contains("\nSaved as the connection Orders") && tip.contains("Paused when it was listed") && tip.contains("No public access"), "{tip}");
    assert!(look(&r, &host).marks.contains(&AzMark::Private));

    r.rewrite_config(&file("ssh = \"jump\"\n"));
    assert_eq!(look(&r, &row).marks, [AzMark::Paused, AzMark::Delegated, AzMark::Saved], "the profile's own host reaches it");
    assert!(!look(&r, &host).marks.contains(&AzMark::Private), "all that opens under it goes through a host");

    refresh(&mut r);
    one_subscription(&mut r, vec![], vec![server(SUB, "shop-sql"), database(SUB, "shop-sql", "billing")]);
    let l = look(&r, &row);
    assert!(l.greyed && l.tip.as_deref().is_some_and(|t| t.contains("\nNot listed since")), "{:?}", l.tip);
}

/// "Open its workspace" opens the profile the workspace was saved as, and goes with a hidden
/// one.
#[test]
fn a_saved_workspace_opens_as_its_profile() {
    let ws_id = "8e3f0000-0000-4000-8000-000000000000";
    let saved = format!("{SET_UP}\n[[connection]]\nid = \"logs\"\nname = \"Logs\"\nengine = \"azure-logs\"\nworkspace = \"{ws_id}\"\n");
    let hidden = format!("{SET_UP}\n[azure.global.resource.{ws_id}]\nhide = true\n");
    for (file, opens) in [(saved, Some("logs")), (hidden, None)] {
        let Some(mut r) = Rig::builder().connections(&file).scripted() else { return };
        r.chord("m", M::CONTROL | M::SHIFT);
        let ws = workspace(SUB, "shop-logs", ws_id);
        let mut ai = app(SUB, "shop-ai", APP);
        ai.workspace = Some(ws.arm_id.clone());
        one_subscription(&mut r, vec![ai, ws], vec![]);
        for n in [AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
            open(&mut r, &n);
        }
        let labels = offered(&mut r, &AzNode::Resource(APP_CONN.into()));
        assert_eq!(labels.iter().any(|l| l == "Open its workspace"), opens.is_some(), "{labels:?}");
        if let Some(id) = opens {
            r.menu_pick("Open its workspace");
            assert_eq!(r.tab().connection().id, id);
        }
    }
}

/// The tenants an account's MCP level holds for are written with a level that opens something;
/// off holds for every tenant. Taken away, the note says it is not set: there is nothing to
/// inherit from.
#[test]
fn mcp_closed_for_the_whole_account_names_no_tenants() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    let mut set = |level: &str| {
        header_menu(&mut r);
        r.menu_pick("MCP for the whole account ▸");
        r.menu_pick(level);
        (written(&r), r.notice().unwrap_or_default().to_string())
    };
    assert!(set("schema").0.contains("mcp_tenants = ["));
    let (text, _) = set("off");
    assert!(text.contains("mcp = \"off\"") && !text.contains("mcp_tenants"), "{text}");
    let (text, note) = set("Not set");
    assert!(!text.contains("mcp"), "{text}");
    assert_eq!(note, "MCP for the whole Azure account: not set");
}

/// A resource shown again leaves no table behind that only says its name in Azure; one that
/// the user named keeps the name.
#[test]
fn a_resource_shown_again_leaves_no_empty_table() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    two_tenants(&mut r);
    for n in [AzNode::Tenant(TENANT.into()), AzNode::Subscription(SUB.into()), AzNode::Kind(SUB.into(), AzKind::Apps)] {
        open(&mut r, &n);
    }
    row_menu(&mut r, &AzNode::Resource(APP_CONN.into()));
    r.menu_pick("Hide");
    assert!(written(&r).contains(&format!("[azure.global.resource.{APP}]")), "{}", written(&r));
    header_menu(&mut r);
    r.menu_pick("Show shop-ai");
    assert!(!written(&r).contains(APP), "{}", written(&r));

    r.rewrite_config(&format!("{SET_UP}\n[azure.global.resource.{APP}]\nname = \"Telemetry\"\nhide = true\n"));
    header_menu(&mut r);
    r.menu_pick("Show shop-ai");
    let text = written(&r);
    assert!(text.contains("name = \"Telemetry\"") && !text.contains("hide"), "{text}");
}

/// A server's row copies its address, whole, and its resource ID; a managed instance's, which opens as a connection,
/// is saved as one from its menu too, and then has the profile's form there.
#[test]
fn a_servers_menu_has_what_its_row_can_do() {
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    sql_tree(&mut r);
    let labels = offered(&mut r, &AzNode::Server(SUB.into(), "shop-sql.database.windows.net".into()));
    assert!(labels.ends_with(&["Copy server address".into(), "Copy resource ID".into()]), "{labels:?}");
    r.menu_pick("Copy resource ID");
    assert_eq!(r.host.clipboard.as_deref(), Some(server(SUB, "shop-sql").arm_id.as_str()));
    // A database's row gives the same address as its server's.
    let orders = AzNode::Resource(db_id(&r, "shop-sql/orders"));
    row_menu(&mut r, &orders);
    r.menu_pick("Copy server address");
    assert_eq!(r.host.clipboard.as_deref(), Some("shop-sql.database.windows.net"));
    assert_eq!(r.notice(), Some("Copied the server's address"));
    let mi = AzNode::Server(SUB.into(), "shop-mi.abc123def456.database.windows.net".into());
    let labels = offered(&mut r, &mi);
    assert!(labels.ends_with(&["Copy resource ID".into(), "Save as connection…".into()]), "{labels:?}");
    r.menu_pick("Save as connection…");
    assert_eq!(r.modal::<ConnForm>().draft.host.as_deref(), Some("shop-mi.public.abc123def456.database.windows.net"));
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "saved; notice {:?}", r.notice());
    let labels = offered(&mut r, &mi);
    assert!(labels.ends_with(&["Edit the connection…".into()]), "{labels:?}");
}

/// With the last subscription hidden the view says so, and not that there is nothing to list,
/// also while it lists again; the cursor goes to the header, whose menu shows it again: by the
/// Menu key, and by the button beside Refresh.
#[test]
fn the_last_subscription_hidden_can_be_shown_again() {
    use kvero::sidebar::{Message, Section};
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    r.chord("m", M::CONTROL | M::SHIFT);
    one_subscription(&mut r, vec![app(SUB, "shop-ai", APP)], vec![]);
    let sub = AzNode::Subscription(SUB.into());
    let hidden = [Row::Message(Message::AllHidden)];

    row_menu(&mut r, &sub);
    r.menu_pick("Hide");
    assert_eq!(upper(&r)[1..], hidden);
    assert_eq!(r.sidebar().selected(), Some(&Row::Section(Section::Azure)));
    r.key(NamedKey::ContextMenu, NONE);
    r.menu_pick("Show Contoso Prod");
    assert_eq!(tree(&r), [(sub.clone(), 1)]);

    row_menu(&mut r, &sub);
    r.menu_pick("Hide");
    refresh(&mut r);
    assert_eq!(upper(&r)[1..], hidden, "while it lists");
    one_subscription(&mut r, vec![app(SUB, "shop-ai", APP)], vec![]);
    assert_eq!(upper(&r)[1..], hidden);
    let [_, more] = r.sidebar().header_buttons();
    r.click(more.x + more.w / 2, more.y + more.h / 2, MouseButton::Left);
    r.menu_pick("Show Contoso Prod");
    assert_eq!(tree(&r), [(sub, 1)]);
    assert!(!written(&r).contains("hide"), "{}", written(&r));
}
