//! The steps a connection test shows above the connection form's footer, one per stage, as
//! the engine reports them.

use std::time::Duration;

use kvero_core::config::{AzureTarget, Connection, Reach, SshProfile, scripts_before};
use kvero_core::driver::{DbError, Stage};
use kvero_engine::{ScriptReason, SessionInfo};
use kvero_ui::widgets::form_dialog::{Step, StepState};

use super::cap;

/// How far a connection test got.
#[derive(Clone, Debug)]
pub struct TestView {
    pub id: u64,
    pub expected: Vec<Stage>,
    pub passed: Vec<Stage>,
    pub result: Option<Result<SessionInfo, DbError>>,
    /// The connection as it is tested: what to check when it fails depends on it.
    connection: Connection,
    /// What an Azure Monitor Logs connection queries, and the host its requests go to (the
    /// API's, or the profile's `endpoint`): its steps name the host, and the last one the
    /// target. `None` for the database servers.
    azure: Option<(AzureTarget, String)>,
    /// The scripts the test runs before connecting, in the order they run: the hops' from the
    /// outermost in, then the connection's.
    scripts: Vec<String>,
    /// How long the run each waited for took, as far as they ended, and whether the run was
    /// the test's own.
    took: Vec<(String, Duration, bool)>,
}

impl TestView {
    /// The stages a test of `c` through `ssh` goes through, as far as is known before it runs
    /// (TLS shows only once it happened: "prefer" may go without).
    pub fn new(id: u64, c: &Connection, ssh: &[SshProfile]) -> TestView {
        let way = if c.ssh.is_some() { vec![Stage::SshAuth, Stage::Channel] } else { vec![Stage::Tcp] };
        let mut expected = match c.engine.reach() {
            Reach::File => vec![Stage::File],
            Reach::Server { .. } => [way, vec![Stage::Login]].concat(),
            // No login of its own: a `print 1` query proves the token and the target
            // (PLAN-APPINSIGHTS section 8, "Test").
            Reach::Https { .. } => [way, vec![Stage::Query]].concat(),
        };
        // An Entra ID login gets its token first, before anything goes over the network; the
        // scripts before connecting run before that.
        if c.auth().is_entra() {
            expected.insert(0, Stage::Token);
        }
        let scripts: Vec<String> = scripts_before(c, ssh).iter().map(|u| u.name.to_string()).collect();
        if !scripts.is_empty() {
            expected.insert(0, Stage::Script);
        }
        let azure = c.azure_target().map(|t| {
            let host = api_host(&t.base_url(c.cloud, c.endpoint.as_deref()));
            (t, host)
        });
        TestView { id, expected, passed: Vec::new(), result: None, connection: c.clone(), azure, scripts, took: Vec::new() }
    }

    /// A run of `script`, started for `reason`, ended after `took`: the test's Script step says
    /// how long its scripts took, once they passed. The engine does not say which test a run is
    /// for, so each test under way that runs the script counts it. A test waits for a run going
    /// on when it needs the script (a tab's connect started it), whose reason is that tab's: a
    /// test counts the first run of each script that ends while it waits for its scripts, and
    /// its own run (`reason` Test) in place of one that ended before it.
    pub fn script_ended(&mut self, script: &str, reason: ScriptReason, took: Duration) {
        if self.result.is_some() || self.passed.contains(&Stage::Script) || !self.scripts.iter().any(|s| s == script) {
            return;
        }
        let own = reason == ScriptReason::Test;
        match self.took.iter_mut().find(|(s, ..)| s == script) {
            Some(t) if own => *t = (script.to_string(), took, true),
            Some(_) => {}
            None => self.took.push((script.to_string(), took, own)),
        }
    }

    /// How long the runs of the scripts the test waited for took.
    fn scripts_took(&self) -> Duration {
        self.took.iter().map(|(_, took, _)| *took).sum()
    }

    /// The stages in the order they come: those expected, with any that showed besides (TLS)
    /// before the login, or before the query that takes its place.
    fn stages(&self) -> Vec<Stage> {
        let mut stages = self.expected.clone();
        for p in &self.passed {
            if !stages.contains(p) {
                let at = stages.iter().position(|s| matches!(s, Stage::Login | Stage::Query)).unwrap_or(stages.len());
                stages.insert(at, *p);
            }
        }
        stages
    }

    /// What the step of stage `s` is called: the stage's own name, but for Azure Monitor Logs,
    /// which reaches an API host rather than a database, and proves it with a query.
    fn label(&self, s: Stage) -> String {
        if s == Stage::Script && !self.scripts.is_empty() {
            let mut label = match self.scripts.as_slice() {
                [one] => format!("Script {one}"),
                [first @ .., last] => format!("Scripts {} and {last}", first.join(", ")),
                [] => unreachable!(),
            };
            let took = self.scripts_took();
            if self.passed.contains(&Stage::Script) && !took.is_zero() {
                label.push_str(&format!(" ({:.1} s)", took.as_secs_f64()));
            }
            return label;
        }
        if let Some((_, host)) = &self.azure {
            match s {
                Stage::Tcp => return format!("Connection to {host}"),
                Stage::Channel => return format!("SSH channel to {host}"),
                Stage::Query => return "Test query (print 1)".to_string(),
                _ => {}
            }
        }
        cap(s.label())
    }

    /// The test as the form's step list shows it: each stage passed, under way, failed (with
    /// why under it) or not reached, and what it connected to once it did.
    pub fn steps(&self) -> Vec<Step> {
        let failed = match &self.result {
            Some(Err(e)) => Some(e),
            _ => None,
        };
        // A host key failure is one line here; its dialog has the fingerprint and what to do.
        // Any other is what the driver said, and under it what to check.
        let failure = |e: &DbError| {
            let detail = crate::prompts::host_key_note(e).unwrap_or_else(|| match e.advice(&self.connection) {
                Some(a) => format!("{}\n{a}", e.message),
                None => e.message.clone(),
            });
            Step { label: self.label(e.stage), state: StepState::Failed, detail: Some(detail) }
        };
        let step = |s: &Stage, state| Step { label: self.label(*s), state, detail: None };
        let mut out = Vec::new();
        let mut failed_shown = false;
        let mut running_shown = false;
        for s in &self.stages() {
            if self.passed.contains(s) {
                out.push(step(s, StepState::Passed));
            } else if let Some(e) = failed.filter(|_| !failed_shown) {
                // The first stage not passed is where it failed; the error names the stage.
                out.push(failure(e));
                failed_shown = true;
                if e.stage != *s {
                    out.push(step(s, StepState::NotReached));
                }
            } else if self.result.is_none() && !running_shown {
                out.push(step(s, StepState::Running));
                running_shown = true;
            } else {
                out.push(step(s, StepState::NotReached));
            }
        }
        if let Some(e) = failed
            && !failed_shown
        {
            out.push(failure(e));
        }
        if let Some(Ok(info)) = &self.result {
            out.push(self.connected(info));
        }
        out
    }

    /// What a test that got through connected to: the server, and whom an Entra ID login signed
    /// in as. For Azure Monitor Logs the target, which has no server version or database, with
    /// whom `az` signed in as under it: the target's ID and the tenant's are too long for one
    /// line.
    fn connected(&self, info: &SessionInfo) -> Step {
        if let Some((target, _)) = &self.azure {
            let label = format!("Connected to {} {}", target.label(), target.id());
            let detail = info.signed_in.as_ref().map(|who| format!("signed in as {who}"));
            return Step { label, state: StepState::Passed, detail };
        }
        let mut s = format!("Connected to {}", info.engine.label());
        if let Some(v) = &info.server_version {
            s.push_str(&format!(" {v}"));
        }
        if let Some(d) = &info.database {
            s.push_str(&format!(", database {d}"));
        }
        if info.legacy_tls {
            s.push_str(", outdated TLS");
        } else if info.tls {
            s.push_str(", TLS");
        }
        if let Some(who) = &info.signed_in {
            s.push_str(&format!(", signed in as {who}"));
        }
        Step { label: s, state: StepState::Passed, detail: None }
    }
}

/// The host and port of `url` (`https://host:port/path`), as a step names where it connects.
fn api_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::Engine;

    /// An Entra ID login's test starts with the token, and what it connected to names whom it
    /// signed in as.
    #[test]
    fn an_entra_login_shows_the_token_and_whom() {
        let mut c = Connection::new(Engine::Mssql);
        c.auth = kvero_core::config::DbAuth::EntraCli;
        let mut t = TestView::new(1, &c, &[]);
        assert_eq!(t.expected, [Stage::Token, Stage::Tcp, Stage::Login]);
        t.passed = vec![Stage::Token, Stage::Tcp, Stage::Tls, Stage::Login];
        let signed_in = kvero_engine::SignedIn { account: Some("ann@contoso.com".into()), tenant: Some("t-1".into()) };
        t.result = Some(Ok(SessionInfo {
            engine: Engine::Mssql,
            server_version: Some("12.0.2000.8".into()),
            database: Some("erp".into()),
            schema: None,
            tls: true,
            legacy_tls: false,
            signed_in: Some(signed_in),
        }));
        let labels: Vec<String> = t.steps().into_iter().map(|s| s.label).collect();
        assert_eq!(
            labels,
            [
                "Sign-in token",
                "Connection to the database",
                "TLS",
                "Database login",
                "Connected to SQL Server 12.0.2000.8, database erp, TLS, signed in as ann@contoso.com (tenant t-1)",
            ]
        );
    }

    /// Azure Monitor Logs has no login of its own: after the token and the way there, a query
    /// proves the target; TLS shows before it once it happened.
    #[test]
    fn azure_monitor_logs_tests_with_a_query() {
        let mut c = Connection::new(Engine::AzureLogs);
        assert_eq!(TestView::new(1, &c, &[]).expected, [Stage::Token, Stage::Tcp, Stage::Query]);
        c.ssh = Some("jump".into());
        let mut t = TestView::new(1, &c, &[]);
        assert_eq!(t.expected, [Stage::Token, Stage::SshAuth, Stage::Channel, Stage::Query]);
        t.passed = vec![Stage::Token, Stage::SshAuth, Stage::Channel, Stage::Tls];
        assert_eq!(t.stages(), [Stage::Token, Stage::SshAuth, Stage::Channel, Stage::Tls, Stage::Query]);
    }

    /// The steps of an Azure Monitor Logs test name the API host it goes to (the profile's
    /// endpoint when it has one) and the query that proves the target; one that got through
    /// names the target and whom `az` signed in as, one that failed says where and why.
    #[test]
    fn azure_monitor_logs_steps_name_the_host_and_the_target() {
        let mut c = Connection::new(Engine::AzureLogs);
        c.workspace = Some("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
        let mut t = TestView::new(1, &c, &[]);
        t.passed = vec![Stage::Token, Stage::Tcp, Stage::Tls, Stage::Query];
        let signed_in = kvero_engine::SignedIn { account: Some("ann@contoso.com".into()), tenant: Some("t-1".into()) };
        let info = SessionInfo {
            engine: Engine::AzureLogs,
            server_version: None,
            database: None,
            schema: None,
            tls: true,
            legacy_tls: false,
            signed_in: Some(signed_in),
        };
        t.result = Some(Ok(info));
        let steps = t.steps();
        let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Sign-in token",
                "Connection to api.loganalytics.azure.com",
                "TLS",
                "Test query (print 1)",
                "Connected to Log Analytics bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb",
            ]
        );
        assert_eq!(steps[4].detail.as_deref(), Some("signed in as ann@contoso.com (tenant t-1)"));

        // Through SSH to a test server of the profile's own; the query is refused.
        c.app_id = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
        c.workspace = None;
        c.endpoint = Some("https://127.0.0.1:8443/".into());
        c.ssh = Some("jump".into());
        let mut t = TestView::new(2, &c, &[]);
        t.passed = vec![Stage::Token, Stage::SshAuth, Stage::Channel, Stage::Tls];
        t.result = Some(Err(DbError::new(Stage::Query, "the account has no role on the App Insights resource")));
        let steps = t.steps();
        let shown: Vec<(&str, StepState)> = steps.iter().map(|s| (s.label.as_str(), s.state)).collect();
        assert_eq!(
            shown,
            [
                ("Sign-in token", StepState::Passed),
                ("SSH authentication", StepState::Passed),
                ("SSH channel to 127.0.0.1:8443", StepState::Passed),
                ("TLS", StepState::Passed),
                ("Test query (print 1)", StepState::Failed),
            ]
        );
        assert_eq!(steps[4].detail.as_deref(), Some("the account has no role on the App Insights resource"));

        // `az` not signed in: the first step fails, nothing goes over the network.
        let mut t = TestView::new(3, &c, &[]);
        t.result = Some(Err(DbError::new(Stage::Token, "run az login")));
        let states: Vec<StepState> = t.steps().iter().map(|s| s.state).collect();
        assert_eq!(states, [StepState::Failed, StepState::NotReached, StepState::NotReached, StepState::NotReached]);
    }

    /// The step list: the stage under way, then where it failed with why under it, and what
    /// it never reached.
    #[test]
    fn test_steps() {
        let mut c = Connection::new(Engine::Postgres);
        c.ssh = Some("jump".into());
        let mut t = TestView::new(1, &c, &[]);
        let states = |t: &TestView| t.steps().iter().map(|s| s.state).collect::<Vec<_>>();
        assert_eq!(states(&t), [StepState::Running, StepState::NotReached, StepState::NotReached]);
        t.passed.push(Stage::SshAuth);
        t.result = Some(Err(DbError::new(Stage::Channel, "connection refused")));
        let s = t.steps();
        assert_eq!(states(&t), [StepState::Passed, StepState::Failed, StepState::NotReached]);
        assert_eq!((s[1].label.as_str(), s[1].detail.as_deref()), ("SSH channel to the database", Some("connection refused")));
        assert_eq!(s[2].label, "Database login");
    }

    /// The scripts before connecting come first, the hops' from the outermost in and then the
    /// connection's, each named once; the step says how long they took once they passed (the
    /// first run of each the test waited for, its own where it had one), and a failure of one is
    /// shown at it.
    #[test]
    fn the_scripts_come_first() {
        let mut c = Connection::new(Engine::Postgres);
        (c.ssh, c.before) = (Some("inner".into()), Some("db-fw".into()));
        let ssh = [
            SshProfile { name: "inner".into(), host: "i".into(), jump: Some("outer".into()), before: Some("db-fw".into()), ..SshProfile::default() },
            SshProfile { name: "outer".into(), host: "o".into(), before: Some("vpn".into()), ..SshProfile::default() },
        ];
        let mut t = TestView::new(1, &c, &ssh);
        assert_eq!(t.expected, [Stage::Script, Stage::SshAuth, Stage::Channel, Stage::Login]);
        assert_eq!(t.steps()[0].label, "Scripts vpn and db-fw");
        // A tab's run of vpn the test waited for, then a later one; db-fw's tab run ended
        // before the test's own.
        t.script_ended("vpn", ScriptReason::First, Duration::from_millis(1200));
        t.script_ended("vpn", ScriptReason::Always, Duration::from_secs(9));
        t.script_ended("db-fw", ScriptReason::Always, Duration::from_secs(9));
        t.script_ended("db-fw", ScriptReason::Test, Duration::from_millis(3000));
        t.script_ended("other", ScriptReason::Test, Duration::from_secs(9));
        t.passed.push(Stage::Script);
        t.script_ended("db-fw", ScriptReason::Test, Duration::from_secs(9));
        let steps = t.steps();
        assert_eq!((steps[0].label.as_str(), steps[0].state), ("Scripts vpn and db-fw (4.2 s)", StepState::Passed));

        c.ssh = None;
        let mut t = TestView::new(2, &c, &ssh);
        t.result = Some(Err(DbError::new(Stage::Script, "script db-fw: ~/bin/fw ended with exit code 3 after 0.4 s")));
        let steps = t.steps();
        assert_eq!((steps[0].label.as_str(), steps[0].state), ("Script db-fw", StepState::Failed));
        assert_eq!(steps[0].detail.as_deref(), Some("script db-fw: ~/bin/fw ended with exit code 3 after 0.4 s"));
        assert_eq!(steps.len(), 3);

        // SQLite is opened locally: a script before it is refused at the script step, where
        // the engine refuses it.
        c.engine = Engine::Sqlite;
        assert_eq!(TestView::new(3, &c, &ssh).expected, [Stage::Script, Stage::File]);
        c.before = None;
        assert_eq!(TestView::new(4, &c, &ssh).expected, [Stage::File]);
    }
}
