use super::*;
use crate::config::{ConnectionsFile, DbAuth, Env, McpAccess, Severity, SshProfile, TlsMode};
use crate::driver::Engine;

const TENANT: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_TENANT: &str = "33333333-3333-4333-8333-333333333333";
const SUB_A: &str = "22222222-2222-4222-8222-222222222222";
const SUB_B: &str = "44444444-4444-4444-8444-444444444444";
const APP: &str = "6d1c0000-0000-4000-8000-000000000000";
const APP2: &str = "6d1c0000-0000-4000-8000-000000000001";

fn user(name: &str) -> AzAccount {
    AzAccount { name: name.into(), kind: AccountKind::User }
}

fn sub(id: &str, tenant: &str) -> AzSubscription {
    AzSubscription {
        id: id.into(),
        name: format!("sub {}", &id[..4]),
        tenant: tenant.into(),
        home_tenant: tenant.into(),
        account: user("ann@contoso.com"),
        default: false,
    }
}

fn app(id: &str, name: &str, sub: &str) -> AzItem {
    let mut i = AzItem::new(ItemKind::App);
    i.arm_id = format!("/subscriptions/{sub}/resourceGroups/rg/providers/microsoft.insights/components/{name}");
    i.name = name.into();
    i.resource_group = "rg".into();
    i.subscription = sub.into();
    i.location = "westeurope".into();
    i.target = Some(id.into());
    i
}

fn server(name: &str, sub: &str) -> AzItem {
    let mut i = AzItem::new(ItemKind::SqlServer);
    i.arm_id = format!("/subscriptions/{sub}/resourceGroups/rg/providers/Microsoft.Sql/servers/{name}");
    i.name = name.into();
    i.resource_group = "rg".into();
    i.subscription = sub.into();
    i.location = "westeurope".into();
    i.server = Some(name.into());
    i.host = Some(format!("{name}.database.windows.net"));
    i.public = Some(true);
    i
}

fn database(server_name: &str, db: &str, sub: &str) -> AzItem {
    let mut i = server(server_name, sub);
    i.kind = ItemKind::SqlDatabase;
    i.arm_id = format!("{}/databases/{db}", i.arm_id);
    i.name = db.into();
    i.status = Some("Online".into());
    i
}

fn instance(name: &str, sub: &str, public: bool) -> AzItem {
    let mut i = server(name, sub);
    i.kind = ItemKind::ManagedInstance;
    i.arm_id = format!("/subscriptions/{sub}/resourceGroups/rg/providers/Microsoft.Sql/managedInstances/{name}");
    i.host = Some(format!("{name}.abc123def456.database.windows.net"));
    i.public = Some(public);
    i
}

fn accounts(subscriptions: Vec<AzSubscription>) -> AzAccounts {
    AzAccounts { subscriptions, tenants: vec![] }
}

fn answer(query: Query, asked: &[&str], named: &[&str], items: Vec<AzItem>) -> PartAnswer {
    PartAnswer {
        tenant: TENANT.into(),
        query,
        asked: asked.iter().map(|s| s.to_string()).collect(),
        named: named.iter().map(|s| s.to_string()).collect(),
        items,
        cut: false,
        error: None,
        problems: vec![],
        tenants: vec![],
        server: None,
    }
}

fn listed(subs: &[&str], items: Vec<AzItem>) -> Listing {
    let mut l = Listing::new(Cloud::Global);
    let tenants = vec![AzTenant { id: TENANT.into(), name: Some("Contoso".into()), domain: None }];
    l.apply_accounts(AzAccounts { subscriptions: subs.iter().map(|s| sub(s, TENANT)).collect(), tenants }, 100);
    let (mon, sql): (Vec<AzItem>, Vec<AzItem>) = items.into_iter().partition(|i| i.kind.query() == Query::Monitor);
    l.apply(answer(Query::Monitor, subs, subs, mon), 100);
    l.apply(answer(Query::Sql, subs, subs, sql), 100);
    l
}

fn built(l: &Listing, file: &str) -> Built {
    let f = ConnectionsFile::parse(file).unwrap();
    build(l, f.azure(l.cloud), f.connections(), &["Local"], &|_| false)
}

fn conn<'b>(b: &'b Built, name: &str) -> &'b AzConn {
    b.conns.iter().find(|c| c.conn.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", b.conns.iter().map(|c| &c.conn.name).collect::<Vec<_>>()))
}

#[test]
fn ids_are_fixed_by_what_the_resource_is() {
    // Fixed vectors, worked out apart from the code: an id is what history, pins, the session
    // and settings key on, so it may never change from one version to the next.
    assert_eq!(built_id(&["global", "app", APP]), built_id(&["GLOBAL", "App", &APP.to_uppercase()]));
    let id = built_id(&["global", "app", APP]);
    assert_eq!(id, "az:14mv0h5mojbla82x");
    assert_eq!(built_id(&["global", "sql", "shop-sql", "orders"]), "az:4s8llaaf8ahd897w");
    assert_eq!(built_id(&["global", "sql", "shop-sql", ""]), "az:4i0lnnpv6mw9u9om");
    assert!(id.len() == 19 && id[3..].bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    assert_ne!(built_id(&["china", "app", APP]), id);
    assert!(is_built(&id) && !is_built("k3f9q2"));
    // A database keeps its id when its server moves to another subscription.
    let a = database("shop-sql", "Orders", SUB_A);
    let b = database("shop-sql", "orders", SUB_B);
    assert_eq!(item_id(Cloud::Global, &a), item_id(Cloud::Global, &b));
    assert_eq!(item_id(Cloud::Global, &a).unwrap(), "az:4s8llaaf8ahd897w");
}

#[test]
fn a_host_is_taken_only_in_its_clouds_form() {
    assert_eq!(sql_host(Cloud::Global, "Shop-SQL.database.windows.net", "shop-sql", false).as_deref(), Some("shop-sql.database.windows.net"));
    assert_eq!(sql_host(Cloud::Global, "shop-sql.database.windows.net.", "shop-sql", false).as_deref(), Some("shop-sql.database.windows.net"));
    assert_eq!(sql_host(Cloud::China, "shop-sql.database.chinacloudapi.cn", "shop-sql", false).as_deref(), Some("shop-sql.database.chinacloudapi.cn"));
    for (fqdn, name) in [
        ("shop-sql.database.windows.net.evil.example", "shop-sql"),
        ("other.database.windows.net", "shop-sql"),
        ("shop-sql.evil.example", "shop-sql"),
        ("shop-sql.x.database.windows.net", "shop-sql"),
        ("shop-sql.database.chinacloudapi.cn", "shop-sql"),
        ("a.b.database.windows.net", "a.b"),
        ("-x.database.windows.net", "-x"),
    ] {
        assert_eq!(sql_host(Cloud::Global, fqdn, name, false), None, "{fqdn}");
    }
    assert_eq!(sql_host(Cloud::Global, "mi1.abc123.database.windows.net", "mi1", true).as_deref(), Some("mi1.abc123.database.windows.net"));
    assert_eq!(sql_host(Cloud::Global, "mi1.database.windows.net", "mi1", true), None);
    assert_eq!(sql_host(Cloud::Global, "mi1.a.b.database.windows.net", "mi1", true), None);
    assert_eq!(public_endpoint("mi1.abc123.database.windows.net").as_deref(), Some("mi1.public.abc123.database.windows.net"));
    let mut bad = server("shop-sql", SUB_A);
    bad.host = Some("shop-sql.evil.example".into());
    assert!(server("shop-sql", SUB_A).valid(Cloud::Global) && !bad.valid(Cloud::Global));
    assert!(!server("shop-sql", SUB_A).valid(Cloud::China));
}

#[test]
fn a_complete_answer_replaces_and_a_partial_one_keeps() {
    let mut l = listed(&[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A), app(APP2, "web-ai", SUB_B)]);
    assert!(l.entries.iter().all(|e| e.live));
    // Cut: what it did not have stays, unconfirmed.
    let mut a = answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]);
    a.cut = true;
    l.apply(a, 200);
    let e = &l.entries[0];
    assert!(!e.live && e.missing_since.is_none() && e.misses == 0);
    assert_eq!(l.part(SUB_A, Query::Monitor).unwrap().outcome, Outcome::Cut);
    // Unnamed: the answer did not name the subscription, so it may be unread.
    l.apply(answer(Query::Monitor, &[SUB_B], &[], vec![]), 200);
    assert!(!l.entries[1].live && l.entries[1].missing_since.is_none());
    assert_eq!(l.part(SUB_B, Query::Monitor).unwrap().outcome, Outcome::Unnamed);
    // Failed: the same, with why.
    let mut f = answer(Query::Monitor, &[SUB_B], &[], vec![]);
    f.error = Some("Resource Graph refused: 403".into());
    l.apply(f, 300);
    assert_eq!(l.part(SUB_B, Query::Monitor).unwrap().outcome, Outcome::Failed("Resource Graph refused: 403".into()));
    assert_eq!(l.entries.len(), 2);
    // Complete without it: kept, gone.
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 400);
    assert_eq!((l.entries[0].missing_since, l.entries[0].misses), (Some(400), 1));
    // Back again: live.
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![app(APP, "shop-ai", SUB_A)]), 500);
    assert!(l.entries[0].live && l.entries[0].missing_since.is_none());
    // The other query's rows are another part's.
    l.apply(answer(Query::Sql, &[SUB_A], &[SUB_A], vec![]), 600);
    assert!(l.entries[0].live);
}

#[test]
fn a_gone_entry_is_dropped_after_two_complete_answers_in_a_week_unless_used() {
    let mut l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), app(APP2, "web-ai", SUB_A)]);
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 1_000);
    l.drop_gone(1_000 + DROP_AFTER_SECS, |_| false);
    assert_eq!(l.entries.len(), 2, "one miss is not enough");
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 2_000);
    l.drop_gone(1_000 + DROP_AFTER_SECS - 1, |_| false);
    assert_eq!(l.entries.len(), 2, "two misses within the week are not enough");
    l.drop_gone(1_000 + DROP_AFTER_SECS, |e| e.item.name == "web-ai");
    assert_eq!(l.entries.iter().map(|e| e.item.name.as_str()).collect::<Vec<_>>(), ["web-ai"]);
}

#[test]
fn a_sign_out_removes_nothing() {
    let mut l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A)]);
    l.apply_accounts(AzAccounts::default(), 500);
    assert!(l.signed_out && l.subscriptions[0].listed && l.entries.len() == 1);
    let b = built(&l, "[azure.global]\nmcp = \"run\"\n");
    assert_eq!(b.conns[0].state, EntryState::SignedOut);
    assert!(b.conns[0].built && !b.conns[0].open_to_mcp && b.conns[0].conn.mcp == McpAccess::Off);
    // A subscription the account list no longer has is kept, greyed and closed.
    l.apply_accounts(accounts(vec![sub(SUB_B, TENANT)]), 600);
    assert!(!l.signed_out);
    let e = l.subscription(SUB_A).unwrap();
    assert!(!e.listed && e.missing_since == Some(600));
    let b = built(&l, "[azure.global]\nmcp = \"run\"\n");
    assert_eq!(b.conns[0].state, EntryState::NotInCli(Some(600)));
    assert!(!b.conns[0].open_to_mcp);
}

#[test]
fn an_account_that_changes_says_so() {
    let mut l = listed(&[SUB_A], vec![]);
    let mut moved = sub(SUB_A, TENANT);
    moved.account = user("bob@contoso.com");
    l.apply_accounts(accounts(vec![moved]), 200);
    let e = l.subscription(SUB_A).unwrap();
    assert_eq!(e.moved_from, Some(user("ann@contoso.com")));
    assert_eq!(e.sub.account.name, "bob@contoso.com");
}

#[test]
fn a_moved_resource_is_one_entry_where_it_is_now() {
    let cfg = format!("[azure.global]\n[azure.global.subscription.{SUB_A}]\nenv = \"dev\"\n[azure.global.subscription.{SUB_B}]\nenv = \"prod\"\n");
    // B refreshed first: the live entry in B supersedes A's, which goes at once.
    let mut l = listed(&[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A)]);
    l.apply(answer(Query::Monitor, &[SUB_B], &[SUB_B], vec![app(APP, "shop-ai", SUB_B)]), 200);
    assert_eq!(l.entries.len(), 1);
    assert_eq!(l.entries[0].item.subscription, SUB_B);
    let b = built(&l, &cfg);
    assert_eq!((b.conns.len(), b.conns[0].conn.env), (1, Some(Env::Prod)));
    // Then A refreshed: it has nothing, and nothing changes.
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 300);
    assert_eq!((l.entries.len(), l.entries[0].item.subscription.as_str()), (1, SUB_B));

    // A refreshed first: the entry in A is gone, and B's later answer supersedes it.
    let mut l = listed(&[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A)]);
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 200);
    l.apply(answer(Query::Monitor, &[SUB_B], &[SUB_B], vec![app(APP, "shop-ai", SUB_B)]), 300);
    assert_eq!((l.entries.len(), l.entries[0].item.subscription.as_str(), l.entries[0].live), (1, SUB_B, true));

    // Two live ones: the later answer wins.
    let mut l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A)]);
    l.apply_accounts(accounts(vec![sub(SUB_A, TENANT), sub(SUB_B, TENANT)]), 150);
    let mut partial = answer(Query::Monitor, &[SUB_A, SUB_B], &[SUB_B], vec![app(APP, "shop-ai", SUB_B)]);
    partial.cut = true;
    l.apply(partial, 200);
    assert_eq!(l.entries.len(), 1);
    assert_eq!(l.entries[0].item.subscription, SUB_B);
    let b = built(&l, &cfg);
    assert_eq!(b.conns.len(), 1);
    assert!(b.problems.is_empty());
}

#[test]
fn the_cache_reads_back_and_a_damaged_one_reads_as_none() {
    let mut l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), server("shop-sql", SUB_A), database("shop-sql", "orders", SUB_A)]);
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 300);
    l.problems.push((SUB_A.into(), "a server whose host is not Azure SQL's is left out".into()));
    let text = l.encode();
    let back = Listing::decode(&text, Cloud::Global);
    assert_eq!(back, l);
    assert_eq!(back.part(SUB_A, Query::Monitor).unwrap().at, 300);
    assert!(back.entries.iter().any(|e| e.item.kind == ItemKind::App && !e.live && e.missing_since == Some(300)));
    // Another cloud's cache, another format, or no JSON at all reads as an empty listing.
    assert_eq!(Listing::decode(&text, Cloud::China), Listing::new(Cloud::China));
    assert_eq!(Listing::decode("{\"kvero_azure_listing\": 2}", Cloud::Global), Listing::new(Cloud::Global));
    assert_eq!(Listing::decode("not json", Cloud::Global), Listing::new(Cloud::Global));
    // An entry the file holds with a host outside the cloud's form is left out on reading, as
    // an answer's would be.
    let tampered = text.replace("shop-sql.database.windows.net", "shop-sql.evil.example");
    let back = Listing::decode(&tampered, Cloud::Global);
    assert!(back.entries.iter().all(|e| e.item.kind == ItemKind::App));
}

#[test]
fn an_app_insights_resource_becomes_an_azure_logs_connection() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A)]);
    let b = built(&l, "");
    let c = &b.conns[0];
    assert!(c.built && c.state == EntryState::Live && !c.open_to_mcp);
    let k = &c.conn;
    assert_eq!(k.id, built_id(&["global", "app", APP]));
    assert_eq!((k.name.as_str(), k.engine, k.auth), ("shop-ai", Engine::AzureLogs, DbAuth::EntraCli));
    assert_eq!((k.app_id.as_deref(), k.workspace.as_deref()), (Some(APP), None));
    assert_eq!((k.tenant.as_deref(), k.subscription.as_deref(), k.account.as_deref()), (Some(TENANT), Some(SUB_A), Some("ann@contoso.com")));
    assert_eq!((k.group.as_deref(), k.mcp, k.env), (None, McpAccess::Off, None));
    assert_eq!(k.azure_target(), Some(crate::config::AzureTarget::App(APP.into())));
}

#[test]
fn a_database_becomes_an_mssql_connection_and_an_instance_too() {
    let l =
        listed(&[SUB_A], vec![server("shop-sql", SUB_A), database("shop-sql", "orders", SUB_A), instance("mi1", SUB_A, true), instance("mi2", SUB_A, false)]);
    let b = built(&l, "");
    assert_eq!(b.conns.len(), 3, "a logical server opens nothing");
    let db = &conn(&b, "shop-sql/orders").conn;
    assert_eq!((db.engine, db.auth, db.tls()), (Engine::Mssql, DbAuth::EntraCli, TlsMode::Verify));
    assert_eq!((db.host.as_deref(), db.port, db.database.as_deref()), (Some("shop-sql.database.windows.net"), Some(1433), Some("orders")));
    assert_eq!((db.tenant.as_deref(), db.subscription.as_deref()), (Some(TENANT), Some(SUB_A)));
    let mi1 = &conn(&b, "mi1").conn;
    assert_eq!((mi1.host.as_deref(), mi1.port, mi1.database.as_deref()), (Some("mi1.public.abc123def456.database.windows.net"), Some(3342), None));
    let mi2 = &conn(&b, "mi2").conn;
    assert_eq!((mi2.host.as_deref(), mi2.port), (Some("mi2.abc123def456.database.windows.net"), Some(1433)));
    // Keyed by its own host, whichever it is reached on.
    assert_eq!(mi1.id, built_id(&["global", "mi", "mi1.abc123def456.database.windows.net", ""]));
}

#[test]
fn a_delegated_subscriptions_database_asks_by_its_own_tenant() {
    let mut l = Listing::new(Cloud::Global);
    let mut s = sub(SUB_A, TENANT);
    s.home_tenant = OTHER_TENANT.into();
    l.apply_accounts(accounts(vec![s]), 100);
    l.apply(answer(Query::Sql, &[SUB_A], &[SUB_A], vec![database("shop-sql", "orders", SUB_A)]), 100);
    let b = built(&l, "");
    let c = &b.conns[0].conn;
    assert_eq!((c.tenant.as_deref(), c.subscription.as_deref(), c.account.as_deref()), (Some(OTHER_TENANT), None, Some("ann@contoso.com")));
}

#[test]
fn settings_are_inherited_from_the_closest_table() {
    let l = listed(
        &[SUB_A],
        vec![app(APP, "shop-ai", SUB_A), app(APP2, "web-ai", SUB_A), database("shop-sql", "orders", SUB_A), database("shop-sql", "stock", SUB_A)],
    );
    let file = format!(
        r#"[ssh.jump]
host = "jump.example"
[script.fw]
run = ["true"]

[azure.global]
mcp = "schema"
timespan = "PT1H"
env = "staging"

[azure.global.tenant.{TENANT}]
env = "dev"

[azure.global.subscription.{SUB_A}]
mcp = "run"
before = "fw"

[azure.global.resource.{APP}]
name = "Shop telemetry"
mcp = "off"
mcp_schemas = ["requests"]
wait = 30

[azure.global.resource."shop-sql.database.windows.net"]
tenant = "{TENANT}"
ssh = "jump"
env = "prod"
mcp_schemas = ["dbo"]

[azure.global.resource."shop-sql.database.windows.net/orders"]
tenant = "{TENANT}"
mcp = "schema"
mcp_schemas = ["sales"]
"#
    );
    let f = ConnectionsFile::parse(&file).unwrap();
    let said: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    assert!(said.len() == 1 && said[0].contains("field \"mcp_schemas\": not used on a server's table"), "{said:?}");
    let b = built(&l, &file);
    let shop = conn(&b, "Shop telemetry");
    assert_eq!((shop.mcp_set, shop.mcp_from.clone(), shop.open_to_mcp), (McpAccess::Off, Some(Level::Resource), false));
    assert_eq!((shop.conn.env, shop.env_from.clone()), (Some(Env::Dev), Some(Level::Tenant(TENANT.into()))));
    assert_eq!((shop.conn.wait, shop.conn.timespan.map(|t| t.key())), (Some(30), Some("PT1H".into())));
    assert_eq!(shop.conn.mcp_schemas, Some(vec!["requests".to_string()]));
    // A script before connecting never reaches an Azure Monitor Logs connection.
    assert_eq!((shop.conn.before.as_deref(), shop.before_from.clone()), (None, None));
    let web = conn(&b, "web-ai");
    assert_eq!((web.conn.mcp, web.mcp_from.clone(), web.open_to_mcp), (McpAccess::Run, Some(Level::Subscription(SUB_A.into())), true));
    assert_eq!(web.conn.mcp_schemas, None);
    let orders = conn(&b, "shop-sql/orders");
    assert_eq!(
        (orders.conn.mcp, orders.conn.env, orders.conn.ssh.as_deref(), orders.conn.before.as_deref()),
        (McpAccess::Schema, Some(Env::Prod), Some("jump"), Some("fw"))
    );
    assert_eq!(orders.env_from, Some(Level::Server("shop-sql.database.windows.net".into())));
    assert_eq!(orders.conn.mcp_schemas, Some(vec!["sales".to_string()]));
    assert!(orders.conn.is_protected());
    // The script was set on the subscription: it is let run there, for every database under it.
    let scope = ScriptScope {
        key: format!("azure:global:{SUB_A}"),
        label: format!("the SQL databases of the subscription {}", l.subscription(SUB_A).unwrap().sub.name),
    };
    assert_eq!(orders.before_scope.as_ref(), Some(&scope));
    assert_eq!(shop.before_scope, None);
    // A server's mcp_schemas is not its databases', which the warning above says; nor does
    // `timespan` reach them.
    let stock = conn(&b, "shop-sql/stock");
    assert_eq!((stock.conn.mcp, stock.conn.mcp_schemas.clone(), stock.conn.timespan), (McpAccess::Run, None, None));
}

#[test]
fn a_host_table_of_another_tenant_applies_to_nothing() {
    let l = listed(&[SUB_A], vec![database("shop-sql", "orders", SUB_A)]);
    let file =
        format!("[azure.global]\n[azure.global.resource.\"shop-sql.database.windows.net\"]\ntenant = \"{OTHER_TENANT}\"\nmcp = \"run\"\nenv = \"dev\"\n");
    let b = built(&l, &file);
    assert_eq!((b.conns[0].conn.mcp, b.conns[0].conn.env), (McpAccess::Off, None));
    // Without a tenant it is a problem at its key, and applies to nothing either.
    let f = ConnectionsFile::parse("[azure.global.resource.\"shop-sql.database.windows.net\"]\nmcp = \"run\"\n").unwrap();
    assert!(f.problems().iter().any(|p| p.field() == Some("tenant") && p.severity == Severity::Skipped), "{:?}", f.problems());
    assert!(f.azure(Cloud::Global).unwrap().resources.is_empty());
}

#[test]
fn the_views_mcp_holds_for_the_tenants_it_was_set_for() {
    let mut l = Listing::new(Cloud::Global);
    l.apply_accounts(accounts(vec![sub(SUB_A, TENANT), sub(SUB_B, OTHER_TENANT)]), 100);
    l.apply(answer(Query::Monitor, &[SUB_A, SUB_B], &[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A), app(APP2, "guest-ai", SUB_B)]), 100);
    let b = built(&l, &format!("[azure.global]\nmcp = \"schema\"\nmcp_tenants = [\"{TENANT}\"]\n"));
    assert!(conn(&b, "shop-ai").open_to_mcp && !conn(&b, "guest-ai").open_to_mcp);
    // Written by hand without the list, it holds for every tenant.
    let b = built(&l, "[azure.global]\nmcp = \"schema\"\n");
    assert!(conn(&b, "shop-ai").open_to_mcp && conn(&b, "guest-ai").open_to_mcp);
}

#[test]
fn a_broken_table_closes_what_is_under_it() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A)]);
    let file = format!("[azure.global]\nmcp = \"run\"\n[azure.global.subscription.{SUB_A}]\nmcp = \"ru\"\n");
    let f = ConnectionsFile::parse(&file).unwrap();
    assert!(f.problems().iter().any(|p| p.field() == Some("mcp")), "{:?}", f.problems());
    let b = built(&l, &file);
    assert_eq!((b.conns[0].mcp_set, b.conns[0].open_to_mcp), (McpAccess::Off, false));
}

#[test]
fn hidden_and_unvouched_entries_are_built_but_closed() {
    let mut l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), app(APP2, "web-ai", SUB_A)]);
    let mut cut = answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![app(APP2, "web-ai", SUB_A)]);
    cut.cut = true;
    l.apply(cut, 200);
    let file = format!("[azure.global]\nmcp = \"run\"\n[azure.global.resource.{APP2}]\nhide = true\n");
    let b = built(&l, &file);
    let shop = conn(&b, "shop-ai");
    assert!(shop.built && !shop.open_to_mcp && matches!(shop.state, EntryState::Unconfirmed(_)));
    let web = conn(&b, "web-ai");
    assert!(web.built && web.hidden && !web.open_to_mcp && web.state == EntryState::Live);
    // A complete answer without it: gone.
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![app(APP2, "web-ai", SUB_A)]), 300);
    assert_eq!(conn(&built(&l, &file), "shop-ai").state, EntryState::Gone(300));
}

#[test]
fn a_managed_instance_is_one_connection_to_mcp() {
    let mut db = instance("mi1", SUB_A, true);
    db.kind = ItemKind::ManagedDatabase;
    db.arm_id = format!("{}/databases/sales", db.arm_id);
    db.name = "sales".into();
    let l = listed(&[SUB_A], vec![instance("mi1", SUB_A, true), db]);
    let file = format!(
        "[azure.global]\n[azure.global.resource.\"mi1.abc123def456.database.windows.net\"]\ntenant = \"{TENANT}\"\nmcp = \"schema\"\n[azure.global.resource.\"mi1.abc123def456.database.windows.net/sales\"]\ntenant = \"{TENANT}\"\nmcp = \"run\"\n"
    );
    let b = built(&l, &file);
    let mi = conn(&b, "mi1");
    assert_eq!((mi.conn.mcp, mi.open_to_mcp), (McpAccess::Schema, true));
    let sales = conn(&b, "mi1/sales");
    assert_eq!((sales.mcp_set, sales.open_to_mcp), (McpAccess::Schema, false));
}

#[test]
fn names_are_suffixed_until_unique() {
    let l =
        listed(&[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A), app(APP2, "shop-ai", SUB_B), app("6d1c0000-0000-4000-8000-000000000002", "web-ai", SUB_A)]);
    let b = built(&l, "");
    let names: Vec<&str> = b.conns.iter().map(|c| c.conn.name.as_str()).collect();
    let id = |t: &str| built_id(&["global", "app", t]);
    assert_eq!(names, [format!("shop-ai ·{}", &id(APP)[3..7]), "web-ai".into(), format!("shop-ai ·{}", &id(APP2)[3..7])]);
    // A profile of the name suffixes the listed one, which keeps the profile's plain name.
    let file = "[[connection]]\nid = \"p1\"\nname = \"WEB-AI\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n";
    let b = built(&l, file);
    let web = id("6d1c0000-0000-4000-8000-000000000002");
    assert_eq!(b.conns[1].conn.name, format!("web-ai ·{}", &web[3..7]));
    // A profile already holding the suffixed name: one more character.
    let file = format!(
        "[[connection]]\nid = \"p1\"\nname = \"web-ai\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n[[connection]]\nid = \"p2\"\nname = \"web-ai ·{}\"\nengine = \"sqlite\"\ndatabase = \"/tmp/y.db\"\n",
        &web[3..7]
    );
    let b = built(&l, &file);
    assert_eq!(b.conns[1].conn.name, format!("web-ai ·{}", &web[3..8]));
    // Taken even with the whole id: closed to MCP, with a problem on its row.
    let file = format!(
        "[azure.global]\nmcp = \"run\"\n[[connection]]\nid = \"p1\"\nname = \"web-ai\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n{}",
        (4..=16)
            .map(|n| format!("[[connection]]\nid = \"q{n}\"\nname = \"web-ai ·{}\"\nengine = \"sqlite\"\ndatabase = \"/tmp/{n}.db\"\n", &web[3..3 + n]))
            .collect::<String>()
    );
    let b = built(&l, &file);
    assert!(b.conns[1].problem.is_some() && !b.conns[1].open_to_mcp);
    assert!(b.conns[0].open_to_mcp);
    // The same listing gives the same names in any order.
    let mut r = l.clone();
    r.entries.reverse();
    let mut a: Vec<String> = built(&l, "").conns.into_iter().map(|c| c.conn.name).collect();
    let mut z: Vec<String> = built(&r, "").conns.into_iter().map(|c| c.conn.name).collect();
    a.sort();
    z.sort();
    assert_eq!(a, z);
}

#[test]
fn a_resource_a_profile_names_is_shown_once_and_closed() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), database("shop-sql", "orders", SUB_A)]);
    let file = format!(
        "[azure.global]\nmcp = \"run\"\n[[connection]]\nid = \"p1\"\nname = \"Shop\"\nengine = \"azure-logs\"\nauth = \"entra-cli\"\napp_id = \"{}\"\n[[connection]]\nid = \"p2\"\nname = \"Orders\"\nengine = \"mssql\"\nauth = \"entra-cli\"\nhost = \"SHOP-SQL.database.windows.net\"\ndatabase = \"Orders\"\n",
        APP.to_uppercase()
    );
    let f = ConnectionsFile::parse(&file).unwrap();
    let b = build(&l, f.azure(Cloud::Global), f.connections(), &[], &|_| false);
    assert!(b.conns.iter().all(|c| c.saved_as.is_some() && !c.built && !c.open_to_mcp));
    assert_eq!(b.conns[0].saved_as.as_deref(), Some("p1"));
    let used = b.conns[1].conn.id.clone();
    let b = build(&l, f.azure(Cloud::Global), f.connections(), &[], &|id| id == used);
    assert!(b.conns[1].built && !b.conns[1].open_to_mcp);
}

/// A change made to a connection, for the fingerprint's test.
type Change = Box<dyn Fn(&mut Connection)>;

#[test]
fn the_fingerprint_follows_target_and_login_only() {
    let l = listed(&[SUB_A], vec![database("shop-sql", "orders", SUB_A)]);
    let c = built(&l, "").conns[0].conn.clone();
    let base = fingerprint(&c, &[]);
    let changes: Vec<(&str, Change)> = vec![
        ("host", Box::new(|c| c.host = Some("other.database.windows.net".into()))),
        ("port", Box::new(|c| c.port = Some(1434))),
        ("database", Box::new(|c| c.database = Some("stock".into()))),
        ("tenant", Box::new(|c| c.tenant = Some(OTHER_TENANT.into()))),
        ("account", Box::new(|c| c.account = Some("bob@contoso.com".into()))),
        ("subscription", Box::new(|c| c.subscription = Some(SUB_B.into()))),
        ("auth", Box::new(|c| c.auth = DbAuth::Sql)),
        ("ssh", Box::new(|c| c.ssh = Some("jump".into()))),
        ("engine", Box::new(|c| c.engine = Engine::Postgres)),
        ("endpoint", Box::new(|c| c.endpoint = Some("https://x.example".into()))),
    ];
    for (what, change) in changes {
        let mut d = c.clone();
        change(&mut d);
        assert_ne!(fingerprint(&d, &[]), base, "{what}");
    }
    let labels: Vec<Change> = vec![
        Box::new(|c| c.name = "renamed".into()),
        Box::new(|c| c.env = Some(Env::Prod)),
        Box::new(|c| c.mcp = McpAccess::Run),
        Box::new(|c| c.group = Some("g".into())),
        Box::new(|c| c.before = Some("fw".into())),
        Box::new(|c| c.mcp_schemas = Some(vec!["dbo".into()])),
        Box::new(|c| c.host = Some("SHOP-SQL.database.windows.net".into())),
    ];
    for change in labels {
        let mut d = c.clone();
        change(&mut d);
        assert_eq!(fingerprint(&d, &[]), base);
    }
    let mut app = Connection::new(Engine::AzureLogs);
    app.app_id = Some(APP.into());
    let a = fingerprint(&app, &[]);
    app.app_id = Some(APP2.into());
    assert_ne!(fingerprint(&app, &[]), a);
    app.cloud = Cloud::China;
    let mut b = app.clone();
    b.cloud = Cloud::Global;
    assert_ne!(fingerprint(&app, &[]), fingerprint(&b, &[]));
}

#[test]
fn the_tables_are_read_with_their_problems() {
    let file = format!(
        r#"[azure.global]
refresh_after = 0
mcp = "schema"
name = "x"
color = "blue"

[azure.global.tenant.{TENANT}]
mcp = "run"
timespan = "P1D"

[azure.global.tenant.contoso]
mcp = "run"

[azure.global.subscription.{SUB_A}]
hide = true
ssh = "nowhere"

[azure.global.resource.{APP}]
name = "Shop"
before = "fw"

[azure.global.resource."not a host"]
mcp = "run"

[azure.mars]
"#
    );
    let f = ConnectionsFile::parse(&file).unwrap();
    let c = f.azure(Cloud::Global).unwrap();
    assert_eq!((c.refresh_after, c.refresh_after()), (Some(0), None));
    assert_eq!(c.view.mcp, Some(McpAccess::Schema));
    assert_eq!(c.tenant(TENANT).unwrap().mcp, Some(McpAccess::Run));
    assert_eq!(c.tenants.len(), 1);
    assert_eq!(c.subscription(SUB_A).unwrap().hide, Some(true));
    assert_eq!(c.resource(&ResourceKey::Target(APP.into())).unwrap().name.as_deref(), Some("Shop"));
    assert_eq!(c.resources.len(), 1);
    let said: Vec<String> = f.problems().iter().map(|p| p.to_string()).collect();
    let has = |s: &str| said.iter().any(|p| p.contains(s));
    assert!(has("[azure.global], field \"name\": not used on the view's table"), "{said:?}");
    assert!(has("[azure.global], field \"color\": unknown field"), "{said:?}");
    assert!(has("[azure.global.tenant.contoso]: expected a tenant's ID"), "{said:?}");
    assert!(has(&format!("[azure.global.subscription.{SUB_A}], field \"ssh\": no SSH profile \"nowhere\"")), "{said:?}");
    assert!(has("field \"before\": not used on an App Insights"), "{said:?}");
    assert!(has("[azure.global.resource.\"not a host\"]: expected an Application ID"), "{said:?}");
    assert!(has("azure.mars"), "{said:?}");
    assert!(ConnectionsFile::parse("").unwrap().azure(Cloud::Global).is_none());
    assert_eq!(ConnectionsFile::parse("[azure.global]\n").unwrap().azure(Cloud::Global).unwrap().refresh_after(), Some(std::time::Duration::from_secs(3600)));
}

#[test]
fn the_menus_write_the_tables() {
    let mut f = ConnectionsFile::parse(
        "# mine\n[[connection]]\nid = \"a1\"\nname = \"x\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n\n[ssh.jump]\nhost = \"j\"\n",
    )
    .unwrap();
    f.enable_azure(Cloud::Global).unwrap();
    assert!(f.to_toml().ends_with("\n[azure.global]\n"), "{}", f.to_toml());
    f.set_azure(Cloud::Global, &AzScope::View, AzField::Mcp, Some(AzValue::Mcp(McpAccess::Schema))).unwrap();
    f.set_azure(Cloud::Global, &AzScope::View, AzField::McpTenants, Some(AzValue::List(vec![TENANT.into()]))).unwrap();
    f.set_azure(Cloud::Global, &AzScope::Subscription(SUB_A.to_uppercase()), AzField::Env, Some(AzValue::Env(Env::Prod))).unwrap();
    f.set_azure(Cloud::Global, &AzScope::Target { id: APP.into(), name: "shop-ai".into() }, AzField::Mcp, Some(AzValue::Mcp(McpAccess::Run))).unwrap();
    let server = AzScope::Server { host: "Shop-SQL.database.windows.net".into(), tenant: TENANT.into() };
    f.set_azure(Cloud::Global, &server, AzField::Ssh, Some(AzValue::Text("jump".into()))).unwrap();
    let db = AzScope::Database { host: "shop-sql.database.windows.net".into(), database: "orders".into(), tenant: TENANT.into() };
    f.set_azure(Cloud::Global, &db, AzField::McpSchemas, Some(AzValue::List(vec!["sales".into()]))).unwrap();
    assert!(f.problems().is_empty(), "{:?}", f.problems());
    let text = f.to_toml();
    let want = format!(
        r#"[azure.global]
mcp = "schema"
mcp_tenants = ["{TENANT}"]

[azure.global.subscription.{SUB_A}]
env = "prod"

[azure.global.resource.{APP}]
name = "shop-ai"
mcp = "run"

[azure.global.resource."shop-sql.database.windows.net"]
tenant = "{TENANT}"
ssh = "jump"

[azure.global.resource."shop-sql.database.windows.net/orders"]
tenant = "{TENANT}"
mcp_schemas = ["sales"]
"#
    );
    assert!(text.ends_with(&want), "{text}");
    assert!(text.starts_with("# mine\n"));
    let back = ConnectionsFile::parse(&text).unwrap();
    assert!(back.problems().is_empty(), "{:?}", back.problems());
    assert_eq!(back.azure(Cloud::Global), f.azure(Cloud::Global));

    // A host's table set for another tenant is set afresh, not taken over; "Inherit" there has
    // nothing to remove, and leaves it.
    let other = AzScope::Server { host: "shop-sql.database.windows.net".into(), tenant: OTHER_TENANT.into() };
    let before = f.to_toml();
    f.set_azure(Cloud::Global, &other, AzField::Ssh, None).unwrap();
    assert_eq!(f.to_toml(), before);
    f.set_azure(Cloud::Global, &other, AzField::Env, Some(AzValue::Env(Env::Dev))).unwrap();
    let s = f.azure(Cloud::Global).unwrap().resource(&ResourceKey::Server("shop-sql.database.windows.net".into())).unwrap();
    assert_eq!((s.tenant.as_deref(), s.ssh.as_deref(), s.env), (Some(OTHER_TENANT), None, Some(Env::Dev)));
    // Removing the last setting removes the table; removing one never set makes none.
    f.set_azure(Cloud::Global, &other, AzField::Env, None).unwrap();
    assert!(f.azure(Cloud::Global).unwrap().resource(&ResourceKey::Server("shop-sql.database.windows.net".into())).is_none());
    f.set_azure(Cloud::Global, &AzScope::Tenant(TENANT.into()), AzField::Mcp, None).unwrap();
    assert!(!f.to_toml().contains("tenant."));
    // What it refuses.
    assert!(f.set_azure(Cloud::Global, &AzScope::View, AzField::Ssh, Some(AzValue::Text("nowhere".into()))).is_err());
    assert!(f.set_azure(Cloud::Global, &AzScope::View, AzField::Before, Some(AzValue::Text("fw".into()))).is_err());
    assert!(f.set_azure(Cloud::Global, &AzScope::Tenant("contoso".into()), AzField::Mcp, Some(AzValue::Mcp(McpAccess::Run))).is_err());
    let mut bad = ConnectionsFile::parse("azure = 3\n").unwrap();
    assert!(bad.enable_azure(Cloud::Global).is_err());
    assert!(bad.set_azure(Cloud::Global, &AzScope::View, AzField::Mcp, None).is_err());
    assert_eq!(bad.to_toml(), "azure = 3\n");
}

#[test]
fn a_listed_id_is_never_a_profiles() {
    // `:` is a character a profile's id may not hold.
    let f = ConnectionsFile::parse("[[connection]]\nid = \"az:14mv0h5mojbla82x\"\nname = \"x\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n").unwrap();
    assert!(f.connections().is_empty());
    assert!(f.problems().iter().any(|p| p.field() == Some("id") && p.severity == Severity::Skipped), "{:?}", f.problems());
}

/// A script set on a server is let run once for its databases, under the server's host; one set
/// on a database is that database's own, as for a profile.
#[test]
fn a_script_is_let_run_where_it_was_set() {
    let l = listed(&[SUB_A], vec![database("shop-sql", "orders", SUB_A), database("shop-sql", "stock", SUB_A)]);
    let file = format!(
        "[script.fw]\nrun = [\"true\"]\n[script.own]\nrun = [\"true\"]\n[azure.global]\n\
[azure.global.resource.\"shop-sql.database.windows.net\"]\ntenant = \"{TENANT}\"\nbefore = \"fw\"\n\
[azure.global.resource.\"shop-sql.database.windows.net/stock\"]\ntenant = \"{TENANT}\"\nbefore = \"own\"\n"
    );
    let b = built(&l, &file);
    let orders = conn(&b, "shop-sql/orders");
    assert_eq!(orders.conn.before.as_deref(), Some("fw"));
    assert_eq!(orders.before_scope, Some(ScriptScope { key: "azure:global:shop-sql.database.windows.net".into(), label: "the databases of shop-sql".into() }));
    let stock = conn(&b, "shop-sql/stock");
    assert_eq!((stock.conn.before.as_deref(), stock.before_scope.as_ref()), (Some("own"), None));
}

/// A refresh of one server: what it had is vouched for, what it no longer has of that server is
/// gone, the subscription's other server and its part's age stay as they were; a server that
/// failed greys its rows, removes nothing, and marks the subscription's part.
#[test]
fn an_answer_for_one_server_vouches_for_that_server_only() {
    let mut l = listed(
        &[SUB_A],
        vec![
            server("shop-sql", SUB_A),
            database("shop-sql", "orders", SUB_A),
            database("shop-sql", "old", SUB_A),
            server("crm-sql", SUB_A),
            database("crm-sql", "crm", SUB_A),
        ],
    );
    let at = l.part(SUB_A, Query::Sql).unwrap().at;
    let shop = server("shop-sql", SUB_A).arm_id;
    assert!(under_server(&format!("{shop}/databases/orders"), &shop) && !under_server(&format!("{shop}2"), &shop));
    let later = at + 600;
    let mut a = answer(Query::Sql, &[SUB_A], &[SUB_A], vec![server("shop-sql", SUB_A), database("shop-sql", "orders", SUB_A)]);
    a.server = Some(shop.to_uppercase());
    l.apply(a, later);
    let entry = |l: &Listing, name: &str| l.entries.iter().find(|e| e.item.name == name).cloned().unwrap();
    assert!(entry(&l, "orders").live && entry(&l, "orders").seen == later);
    assert_eq!((entry(&l, "old").live, entry(&l, "old").missing_since), (false, Some(later)), "gone from its server");
    assert!(entry(&l, "crm").live && entry(&l, "crm").seen == at, "another server is untouched");
    assert_eq!(l.part(SUB_A, Query::Sql).map(|p| (p.at, p.outcome.clone())), Some((at, Outcome::Complete)));

    let mut failed = answer(Query::Sql, &[SUB_A], &[], vec![]);
    (failed.server, failed.error) = (Some(shop), Some("refused".into()));
    l.apply(failed, later + 1);
    assert_eq!((entry(&l, "orders").live, entry(&l, "orders").missing_since), (false, None), "a failure greys, and removes nothing");
    assert!(entry(&l, "crm").live);
    let part = l.part(SUB_A, Query::Sql).unwrap();
    assert_eq!((part.at, &part.outcome, part.failure()), (at, &Outcome::Complete, Some("refused")), "the subscription's own answer stands");
    assert_eq!(Listing::decode(&l.encode(), Cloud::Global), l, "kept in the cache");
    let b = built(&l, "");
    assert_eq!(conn(&b, "shop-sql/orders").state, EntryState::Unconfirmed("the last listing of its server failed: refused".into()));

    // The server answers again: nothing is left of its failure. Another server's would be.
    let part = l.parts.iter_mut().find(|p| p.query == Query::Sql).unwrap();
    part.servers.push((server("crm-sql", SUB_A).arm_id, "crm refused".into()));
    let mut again = answer(Query::Sql, &[SUB_A], &[SUB_A], vec![server("shop-sql", SUB_A), database("shop-sql", "orders", SUB_A)]);
    again.server = Some(server("shop-sql", SUB_A).arm_id);
    l.apply(again, later + 2);
    assert!(entry(&l, "orders").live);
    assert_eq!(l.part(SUB_A, Query::Sql).unwrap().failure(), Some("crm refused"));
    l.apply(answer(Query::Sql, &[SUB_A], &[SUB_A], vec![]), later + 3);
    assert_eq!(l.part(SUB_A, Query::Sql).unwrap().failure(), None, "an answer for the subscription clears them all");
}

/// An ID with letters, which a file can hold in upper case.
const LETTERS: &str = "aaaaaaaa-2222-4222-8222-222222222222";

/// A table someone wrote with its ID in upper case, or a database in another case, is the one a
/// menu writes to: a second one beside it would never be read.
#[test]
fn a_menu_writes_into_the_table_as_it_is_written() {
    let host = "shop-sql.database.windows.net";
    let mut f = ConnectionsFile::parse(&format!(
        "[azure.global.subscription.{}]\nmcp = \"run\"\nhide = true\n[azure.global.tenant.{}]\nmcp = \"run\"\n\
[azure.global.resource.\"Shop-SQL.database.windows.net/Orders\"]\ntenant = \"{TENANT}\"\nmcp = \"run\"\n",
        LETTERS.to_uppercase(),
        LETTERS.to_uppercase(),
    ))
    .unwrap();
    let off = || Some(AzValue::Mcp(McpAccess::Off));
    let sub = AzScope::Subscription(LETTERS.into());
    f.set_azure(Cloud::Global, &sub, AzField::Mcp, off()).unwrap();
    f.set_azure(Cloud::Global, &sub, AzField::Hide, None).unwrap();
    f.set_azure(Cloud::Global, &AzScope::Tenant(LETTERS.into()), AzField::Mcp, off()).unwrap();
    let db = AzScope::Database { host: host.into(), database: "orders".into(), tenant: TENANT.into() };
    f.set_azure(Cloud::Global, &db, AzField::Mcp, off()).unwrap();
    let c = f.azure(Cloud::Global).unwrap();
    assert_eq!((c.subscriptions.len(), c.tenants.len(), c.resources.len()), (1, 1, 1), "{}", f.to_toml());
    let s = c.subscription(LETTERS).unwrap();
    assert_eq!((s.mcp, s.hide, c.tenant(LETTERS).unwrap().mcp), (Some(McpAccess::Off), None, Some(McpAccess::Off)));
    assert_eq!(c.resource(&ResourceKey::Database(host.into(), "orders".into())).unwrap().mcp, Some(McpAccess::Off));
    // Emptied, the table as written goes.
    f.set_azure(Cloud::Global, &sub, AzField::Mcp, None).unwrap();
    assert!(f.azure(Cloud::Global).unwrap().subscriptions.is_empty(), "{}", f.to_toml());
}

/// `mcp_schemas` limits nothing on a logical server's table, which the file is told; a managed
/// instance's table is the instance's own, where it counts.
#[test]
fn a_schema_limit_on_a_server_is_warned_about() {
    let text = |host: &str| format!("[azure.global.resource.\"{host}\"]\ntenant = \"{TENANT}\"\nmcp = \"run\"\nmcp_schemas = [\"sales\"]\n");
    let f = ConnectionsFile::parse(&text("shop-sql.database.windows.net")).unwrap();
    assert!(
        matches!(f.problems(), [p] if p.field() == Some("mcp_schemas") && p.severity == Severity::Warning && p.to_string().contains("each database's own table")),
        "{:?}",
        f.problems()
    );
    let instance_file = text("mi1.abc123def456.database.windows.net");
    assert!(ConnectionsFile::parse(&instance_file).unwrap().problems().is_empty());
    let b = built(&listed(&[SUB_A], vec![instance("mi1", SUB_A, true)]), &instance_file);
    assert_eq!(conn(&b, "mi1").conn.mcp_schemas, Some(vec!["sales".to_string()]));
}

/// A value that cannot be read closes MCP under its table, and takes nothing else from it: the
/// subscription is still production, hidden and behind its SSH host.
#[test]
fn a_broken_table_keeps_the_values_that_could_be_read() {
    let l = listed(&[SUB_A], vec![database("shop-sql", "orders", SUB_A)]);
    let file = format!(
        "[ssh.jump]\nhost = \"j\"\n[azure.global]\nenv = \"dev\"\nmcp = \"run\"\n\
[azure.global.subscription.{SUB_A}]\nenv = \"prod\"\nssh = \"jump\"\nhide = true\nwait = 99999\n"
    );
    let b = built(&l, &file);
    let c = conn(&b, "shop-sql/orders");
    assert_eq!((c.conn.env, c.conn.ssh.as_deref(), c.hidden), (Some(Env::Prod), Some("jump"), true));
    assert_eq!((c.mcp_set, c.conn.mcp, c.open_to_mcp), (McpAccess::Off, McpAccess::Off, false));
}

/// A renamed SSH profile or script is followed by every table of the view that names it, also
/// by those of a cloud the view does not show.
#[test]
fn renames_reach_the_azure_tables() {
    let host = "shop-sql.database.windows.net";
    let uses = "ssh = \"jump\"\nbefore = \"fw\"\n";
    let text = format!(
        "[ssh.jump]\nhost = \"j\"\n[ssh.other]\nhost = \"o\"\n[script.fw]\nrun = [\"true\"]\n[azure.global]\n{uses}[azure.global.tenant.{TENANT}]\n{uses}\
[azure.global.subscription.{SUB_A}]\n{uses}[azure.global.subscription.{SUB_B}]\nssh = \"other\"\n\
[azure.global.resource.\"{host}\"]\ntenant = \"{TENANT}\"\n{uses}[azure.china]\n{uses}"
    );
    let mut f = ConnectionsFile::parse(&text).unwrap();
    let mut p = f.ssh_profile("jump").unwrap().clone();
    p.name = "bastion".into();
    f.update_ssh("jump", p).unwrap();
    let mut s = f.script("fw").unwrap().clone();
    s.name = "firewall".into();
    f.update_script("fw", s).unwrap();
    let c = f.azure(Cloud::Global).unwrap();
    let server = c.resource(&ResourceKey::Server(host.into())).unwrap();
    for s in [&c.view, c.tenant(TENANT).unwrap(), c.subscription(SUB_A).unwrap(), server] {
        assert_eq!((s.ssh.as_deref(), s.before.as_deref()), (Some("bastion"), Some("firewall")));
    }
    assert_eq!(c.subscription(SUB_B).unwrap().ssh.as_deref(), Some("other"));
    assert!(f.to_toml().ends_with("[azure.china]\nssh = \"bastion\"\nbefore = \"firewall\"\n"), "{}", f.to_toml());
    assert!(f.problems().iter().all(|p| p.field() == Some("azure.china")), "{:?}", f.problems());
}

/// A host's table that names no tenant, or something that is none, is not written to: clearing
/// it would lose what the user wrote, and naming the tenant would put it into force.
#[test]
fn a_host_table_without_its_tenant_is_left_to_the_user() {
    for tenant in ["", "tenant = \"contoso\"\n"] {
        let text = format!(
            "[ssh.jump]\nhost = \"j\"\n[azure.global.resource.\"shop-sql.database.windows.net/orders\"]\n{tenant}ssh = \"jump\"\nmcp = \"run\"\nmcp_schemas = [\"sales\"]\n"
        );
        let mut f = ConnectionsFile::parse(&text).unwrap();
        let scope = AzScope::Database { host: "shop-sql.database.windows.net".into(), database: "orders".into(), tenant: TENANT.into() };
        let said = f.set_azure(Cloud::Global, &scope, AzField::Env, Some(AzValue::Env(Env::Prod))).unwrap_err();
        assert!(said[0].field() == Some("tenant") && said[0].to_string().contains(&format!("add tenant = \"{TENANT}\"")), "{said:?}");
        assert_eq!(f.to_toml(), text);
    }
}

/// `[azure.china]` is said to be unused, sets up no view, and nothing writes over it.
#[test]
fn a_cloud_the_view_does_not_show_is_not_set_up() {
    let text = "[azure.china]\nmcp = \"run\"\n";
    let mut f = ConnectionsFile::parse(text).unwrap();
    assert!(f.azure_clouds().is_empty());
    assert!(matches!(f.problems(), [p] if p.severity == Severity::Warning && p.to_string().contains("does not show Azure China yet")), "{:?}", f.problems());
    assert!(f.enable_azure(Cloud::China).is_err());
    assert!(f.set_azure(Cloud::China, &AzScope::View, AzField::Mcp, None).is_err());
    assert_eq!(f.to_toml(), text);
    f.enable_azure(Cloud::Global).unwrap();
    assert!(f.azure(Cloud::Global).is_some() && f.to_toml().contains("[azure.china]\nmcp = \"run\"\n"), "{}", f.to_toml());
}

/// One entry per resource, as comparing each with every one before it gives: of several, the one
/// listed now, then the one seen last, then the first, at its own place.
#[test]
fn many_entries_of_one_resource_leave_the_best_in_its_place() {
    let mut l = Listing::new(Cloud::Global);
    // A fixed mix of live and seen over a few resources, under subscriptions of their own.
    let mut n = 7u64;
    for i in 0..400u64 {
        n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut item = database("shop-sql", &format!("db{}", (n >> 33) % 40), SUB_A);
        item.arm_id = format!("{}/{i}", item.arm_id);
        l.entries.push(Entry { item, live: (n >> 40).is_multiple_of(2), seen: (n >> 45) % 5, missing_since: None, misses: 0 });
    }
    let rank = |e: &Entry| (e.live, e.seen);
    let wins = |i: usize| {
        let e = &l.entries[i];
        l.entries.iter().enumerate().all(|(j, o)| j == i || o.item.identity() != e.item.identity() || rank(o) < rank(e) || (rank(o) == rank(e) && j > i))
    };
    let want: Vec<Entry> = (0..l.entries.len()).filter(|&i| wins(i)).map(|i| l.entries[i].clone()).collect();
    l.reconcile();
    assert_eq!(l.entries.len(), 40);
    assert_eq!(l.entries, want);
}

/// The database address a connection names is reached through its SSH hosts: the same address
/// behind another host, at any hop, is another database, and a grant for one is none for the
/// other. A script before connecting, and a profile the chain does not go through, change
/// nothing; nor does a chain on an engine that takes no SSH host.
#[test]
fn the_fingerprint_follows_every_ssh_hop() {
    let hop =
        |name: &str, jump: Option<&str>| SshProfile { name: name.into(), host: format!("{name}.example"), jump: jump.map(Into::into), ..SshProfile::default() };
    let mut c = Connection::new(Engine::Postgres);
    (c.host, c.ssh) = (Some("10.0.0.5".into()), Some("inner".into()));
    let ssh = vec![hop("inner", Some("outer")), hop("outer", None), hop("apart", None)];
    let base = fingerprint(&c, &ssh);
    let with = |at: usize, change: &dyn Fn(&mut SshProfile)| {
        let mut ssh = ssh.clone();
        change(&mut ssh[at]);
        fingerprint(&c, &ssh)
    };
    for at in [0, 1] {
        assert_ne!(with(at, &|p| p.host = "elsewhere.example".into()), base, "hop {at}: host");
        assert_ne!(with(at, &|p| p.port = Some(2222)), base, "hop {at}: port");
        assert_ne!(with(at, &|p| p.user = Some("root".into())), base, "hop {at}: user");
        assert_eq!(with(at, &|p| p.before = Some("fw".into())), base, "hop {at}: its script");
    }
    assert_ne!(with(0, &|p| p.jump = None), base, "one hop less");
    assert_ne!(with(0, &|p| p.jump = Some("apart".into())), base, "another jump host");
    assert_eq!(with(2, &|p| p.host = "elsewhere.example".into()), base, "not on the way");
    assert_ne!(with(1, &|p| p.name = "renamed".into()), base, "the chain is broken");
    let mut file = Connection::new(Engine::Sqlite);
    file.ssh = Some("inner".into());
    assert_eq!(fingerprint(&file, &ssh), fingerprint(&file, &[]));
}

/// A logical server and a managed instance may have one name, and so may two instances in two
/// zones: each is a resource of its own, and none takes another's place in the listing.
#[test]
fn an_instance_is_no_logical_server_of_its_name() {
    let mut far = instance("shop", SUB_B, true);
    far.host = Some("shop.fff999.database.windows.net".into());
    let mut sales = instance("shop", SUB_A, true);
    (sales.kind, sales.name) = (ItemKind::ManagedDatabase, "orders".into());
    sales.arm_id = format!("{}/databases/orders", sales.arm_id);
    let l = listed(&[SUB_A, SUB_B], vec![server("shop", SUB_A), database("shop", "orders", SUB_A), instance("shop", SUB_A, true), sales, far]);
    assert_eq!(l.entries.len(), 5);
    let b = built(&l, "");
    let mut ids: Vec<&str> = b.conns.iter().map(|c| c.conn.id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!((b.conns.len(), ids.len(), b.problems.len()), (4, 4, 0));
}

/// What a subscription's table hides stays hidden: the tree leaves the subscription out whole,
/// so a `hide = false` in it could only have offered MCP what no row shows.
#[test]
fn nothing_under_a_hidden_table_is_shown() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A)]);
    for above in [format!("subscription.{SUB_A}"), format!("tenant.{TENANT}")] {
        let file = format!("[azure.global]\nmcp = \"run\"\n[azure.global.{above}]\nhide = true\n[azure.global.resource.{APP}]\nhide = false\n");
        let b = built(&l, &file);
        assert_eq!((b.conns[0].hidden, b.conns[0].open_to_mcp), (true, false), "{above}");
    }
}

/// An SSH host is for the SQL servers under the table that names it: an App Insights resource
/// is asked over HTTPS, and its own table takes none.
#[test]
fn an_ssh_host_reaches_the_sql_servers_only() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), database("shop-sql", "orders", SUB_A)]);
    let b = built(&l, "[ssh.jump]\nhost = \"j\"\n[azure.global]\nssh = \"jump\"\n");
    assert_eq!(conn(&b, "shop-sql/orders").conn.ssh.as_deref(), Some("jump"));
    let app = conn(&b, "shop-ai");
    assert_eq!((app.conn.ssh.as_deref(), app.ssh_from.as_ref()), (None, None));
    let f = ConnectionsFile::parse(&format!("[ssh.jump]\nhost = \"j\"\n[azure.global.resource.{APP}]\nssh = \"jump\"\n")).unwrap();
    assert!(matches!(f.problems(), [p] if p.severity == Severity::Warning && p.field() == Some("ssh")), "{:?}", f.problems());
}

/// A subscription is as old as its own answers: the account list, which a refresh of one
/// subscription does not ask, makes the whole listing old and not the subscription.
#[test]
fn a_subscription_is_as_old_as_its_own_answers() {
    let mut l = listed(&[SUB_A, SUB_B], vec![]);
    for q in Query::ALL {
        l.apply(answer(q, &[SUB_A], &[SUB_A], vec![]), 900);
    }
    assert_eq!((l.accounts_at, l.oldest(Some(SUB_A)), l.oldest(Some(SUB_B)), l.oldest(None)), (Some(100), Some(900), Some(100), Some(100)));
    l.parts.retain(|p| p.query == Query::Sql);
    assert_eq!(l.oldest(Some(SUB_A)), None, "a part that never answered");
}

/// A count of misses a cache holds is not cut down to a small one, and the next miss does not
/// overflow it.
#[test]
fn misses_stay_at_their_most() {
    let mut l = listed(&[SUB_A, SUB_B], vec![app(APP, "shop-ai", SUB_A)]);
    l.entries[0].misses = 7;
    l.subscriptions[0].misses = 7;
    let text = l.encode().replace("\"misses\":7", &format!("\"misses\":{}", u64::from(u32::MAX) + 1));
    let mut l = Listing::decode(&text, Cloud::Global);
    assert_eq!((l.entries[0].misses, l.subscriptions[0].misses), (u32::MAX, u32::MAX));
    l.apply(answer(Query::Monitor, &[SUB_A], &[SUB_A], vec![]), 200);
    l.apply_accounts(accounts(vec![sub(SUB_B, TENANT)]), 200);
    assert_eq!((l.entries[0].misses, l.subscriptions[0].misses), (u32::MAX, u32::MAX));
}

/// `az` writes a sign-in name as it was typed at the sign-in: another case is no other account.
#[test]
fn an_account_in_another_case_is_the_same() {
    let mut l = listed(&[SUB_A], vec![]);
    let mut same = sub(SUB_A, TENANT);
    same.account = user("Ann@Contoso.com");
    l.apply_accounts(accounts(vec![same]), 200);
    assert_eq!(l.subscription(SUB_A).unwrap().moved_from, None);
}

/// Two tables of one key in different case: the second is reported and not read, and what is
/// under them is closed to MCP, whichever of the two would have opened it.
#[test]
fn a_second_table_of_one_key_closes_it() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), database("shop-sql", "orders", SUB_A)]);
    let host = "shop-sql.database.windows.net";
    let upper = |s: &str| s.to_uppercase();
    let tables = [
        (format!("subscription.{LETTERS}"), format!("subscription.{}", upper(LETTERS)), ""),
        (format!("tenant.{LETTERS}"), format!("tenant.{}", upper(LETTERS)), ""),
        (format!("resource.{APP}"), format!("resource.{}", upper(APP)), "shop-ai"),
        (format!("resource.\"{host}/orders\""), format!("resource.\"{host}/ORDERS\""), "shop-sql/orders"),
    ];
    for (first, second, name) in tables {
        let tenant = if first.contains(host) { format!("tenant = \"{TENANT}\"\n") } else { String::new() };
        let file = format!("[azure.global.{first}]\n{tenant}mcp = \"run\"\n[azure.global.{second}]\n{tenant}mcp = \"off\"\nhide = true\n");
        let f = ConnectionsFile::parse(&file).unwrap();
        assert!(
            matches!(f.problems(), [p] if p.severity == Severity::Skipped && p.to_string().starts_with(&format!("[azure.global.{second}]: a table above has the same key"))),
            "{:?}",
            f.problems()
        );
        let c = f.azure(Cloud::Global).unwrap();
        let read: Vec<&AzSettings> = c.tenants.iter().chain(&c.subscriptions).map(|(_, s)| s).chain(c.resources.iter().map(|(_, s)| s)).collect();
        assert!(matches!(read[..], [s] if s.broken && s.mcp == Some(McpAccess::Run) && s.hide.is_none()), "{read:?}");
        if !name.is_empty() {
            let b = built(&l, &file);
            assert_eq!((conn(&b, name).mcp_set, conn(&b, name).open_to_mcp), (McpAccess::Off, false));
        }
    }
}

/// "Inherit" where nothing is set changes nothing in the file: no table is made for it, and one
/// written inline stays so.
#[test]
fn removing_what_is_not_set_changes_nothing() {
    let sub = AzScope::Subscription(SUB_A.into());
    let host = AzScope::Server { host: "shop-sql.database.windows.net".into(), tenant: TENANT.into() };
    for text in [
        "",
        "# mine\n",
        "[azure.global]\n",
        "azure = { global = { env = \"dev\" } }\n",
        &format!("[azure.global]\nsubscription = {{ {SUB_A} = {{ env = \"dev\" }} }}\n"),
    ] {
        let mut f = ConnectionsFile::parse(text).unwrap();
        for scope in [&AzScope::View, &sub, &host] {
            f.set_azure(Cloud::Global, scope, AzField::Mcp, None).unwrap();
            assert_eq!(f.to_toml(), text, "{scope:?}");
        }
    }
}

/// A resource's table that a menu made goes once nothing is set in it, Azure's name with it. A
/// name the user chose is a setting of its own, and stays.
#[test]
fn a_chosen_name_outlives_the_other_settings() {
    let scope = AzScope::Target { id: APP.into(), name: "shop-ai".into() };
    let mut f = ConnectionsFile::parse("[azure.global]\n").unwrap();
    f.set_azure(Cloud::Global, &scope, AzField::Hide, Some(AzValue::Bool(true))).unwrap();
    assert!(f.to_toml().contains("name = \"shop-ai\"\nhide = true"), "{}", f.to_toml());
    f.set_azure(Cloud::Global, &scope, AzField::Hide, None).unwrap();
    assert_eq!(f.to_toml(), "[azure.global]\n");
    let mut f = ConnectionsFile::parse(&format!("[azure.global.resource.{APP}]\nname = \"Shop telemetry\"\nhide = true\n")).unwrap();
    f.set_azure(Cloud::Global, &scope, AzField::Hide, None).unwrap();
    assert_eq!(f.to_toml(), format!("[azure.global.resource.{APP}]\nname = \"Shop telemetry\"\n"));
}

/// A name that cannot be shown is reported as any other wrong value is.
#[test]
fn a_name_that_cannot_be_shown_is_reported() {
    for bad in ["a\\u0007b".to_string(), "x".repeat(261)] {
        let f = ConnectionsFile::parse(&format!("[azure.global.resource.{APP}]\nname = \"{bad}\"\n")).unwrap();
        assert!(matches!(f.problems(), [p] if p.field() == Some("name") && p.severity == Severity::Skipped), "{:?}", f.problems());
        assert!(f.azure(Cloud::Global).unwrap().resource(&ResourceKey::Target(APP.into())).unwrap().broken);
    }
}

/// What a menu writes keeps the comment beside the old value, a number's too; the view set up in
/// a file with `azure` written inline gets its table as any other does.
#[test]
fn the_writer_keeps_the_files_shape() {
    let mut f = ConnectionsFile::parse("[azure.global]\nrefresh_after = 30 # minutes\n").unwrap();
    f.set_azure(Cloud::Global, &AzScope::View, AzField::RefreshAfter, Some(AzValue::Minutes(90))).unwrap();
    assert_eq!(f.to_toml(), "[azure.global]\nrefresh_after = 90 # minutes\n");
    for text in ["azure = {}\n", "[azure]\n", ""] {
        let mut f = ConnectionsFile::parse(text).unwrap();
        f.enable_azure(Cloud::Global).unwrap();
        assert!(f.azure(Cloud::Global).is_some() && f.problems().is_empty());
        assert!(f.to_toml().ends_with("[azure.global]\n"), "{text:?} gave {:?}", f.to_toml());
    }
}

/// What "Inherit" comes to at each level of the tree, without what the level's own table sets:
/// the closest table over it, a server's only for the tenant it names, and the view's MCP level
/// for the tenants it was set for.
#[test]
fn what_a_level_inherits() {
    let l = listed(&[SUB_A], vec![]);
    let s = l.subscription(SUB_A);
    let host = "shop-sql.database.windows.net";
    let f = ConnectionsFile::parse(&format!(
        "[ssh.jump]\nhost = \"jump.example\"\n\n[azure.global]\nmcp = \"schema\"\nmcp_tenants = [\"{TENANT}\"]\n\n\
         [azure.global.tenant.{TENANT}]\nenv = \"dev\"\n\n[azure.global.subscription.{SUB_A}]\nmcp = \"run\"\n\n\
         [azure.global.resource.\"{host}\"]\ntenant = \"{TENANT}\"\nssh = \"jump\"\nenv = \"prod\"\n"
    ))
    .unwrap();
    let cfg = f.azure(Cloud::Global).unwrap();
    let from = |scope: AzScope, field: AzField| inherited(cfg, &scope, s, field);
    let server = |tenant: &str| AzScope::Server { host: host.into(), tenant: tenant.into() };
    let db = |tenant: &str| AzScope::Database { host: host.into(), database: "orders".into(), tenant: tenant.into() };

    assert_eq!(from(AzScope::View, AzField::Mcp), None, "nothing is over the view");
    assert_eq!(from(AzScope::Tenant(TENANT.into()), AzField::Mcp), Some((AzValue::Mcp(McpAccess::Schema), Level::View)));
    assert_eq!(from(AzScope::Tenant(OTHER_TENANT.into()), AzField::Mcp), None, "not set for this tenant");
    assert_eq!(from(AzScope::Tenant(TENANT.into()), AzField::Env), None, "its own table does not count");
    let sub = AzScope::Subscription(SUB_A.into());
    assert_eq!(from(sub.clone(), AzField::Mcp), Some((AzValue::Mcp(McpAccess::Schema), Level::View)), "not its own run");
    assert_eq!(from(sub, AzField::Env), Some((AzValue::Env(Env::Dev), Level::Tenant(TENANT.into()))));
    assert_eq!(from(server(TENANT), AzField::Mcp), Some((AzValue::Mcp(McpAccess::Run), Level::Subscription(SUB_A.into()))));
    assert_eq!(from(server(TENANT), AzField::Ssh), None);
    assert_eq!(from(db(TENANT), AzField::Ssh), Some((AzValue::Text("jump".into()), Level::Server(host.into()))));
    assert_eq!(from(db(TENANT), AzField::Env), Some((AzValue::Env(Env::Prod), Level::Server(host.into()))));
    assert_eq!(from(db(OTHER_TENANT), AzField::Ssh), None, "the server's table is another tenant's");
    let target = AzScope::Target { id: APP.into(), name: "shop-ai".into() };
    assert_eq!(from(target, AzField::Mcp), Some((AzValue::Mcp(McpAccess::Run), Level::Subscription(SUB_A.into()))));
}

/// What a menu says a row inherits is what the row has once its own setting goes.
#[test]
fn inherited_is_what_the_build_gives_without_the_own_table() {
    let l = listed(&[SUB_A], vec![app(APP, "shop-ai", SUB_A), server("shop-sql", SUB_A), database("shop-sql", "orders", SUB_A)]);
    for file in [
        "[azure.global]\n".to_string(),
        "[azure.global]\nmcp = \"run\"\n".to_string(),
        format!("[azure.global]\nmcp = \"run\"\nmcp_tenants = [\"{OTHER_TENANT}\"]\n\n[azure.global.tenant.{TENANT}]\nenv = \"dev\"\n"),
        format!("[azure.global]\n\n[azure.global.subscription.{SUB_A}]\nmcp = \"schema\"\nenv = \"staging\"\n"),
    ] {
        let f = ConnectionsFile::parse(&file).unwrap();
        let (b, cfg, s) = (built(&l, &file), f.azure(Cloud::Global).unwrap(), l.subscription(SUB_A));
        let host = "shop-sql.database.windows.net".to_string();
        for (name, scope) in [
            ("shop-ai", AzScope::Target { id: APP.into(), name: "shop-ai".into() }),
            ("shop-sql/orders", AzScope::Database { host, database: "orders".into(), tenant: TENANT.into() }),
        ] {
            let c = conn(&b, name);
            let mcp = inherited(cfg, &scope, s, AzField::Mcp);
            assert_eq!(mcp, c.mcp_from.clone().map(|from| (AzValue::Mcp(c.mcp_set), from)), "{name} in {file}");
            let env = inherited(cfg, &scope, s, AzField::Env);
            assert_eq!(env, c.env_from.clone().map(|from| (AzValue::Env(c.conn.env.unwrap()), from)), "{name} in {file}");
        }
    }
}
