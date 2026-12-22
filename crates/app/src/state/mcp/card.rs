//! The request card (PLAN-MCP section 6, "The card"): a `run` or `explain` that waits for
//! the user, shown with where it runs, what it does and who asks, and answered from there
//! (Reject, Edit into the MCP tab, Run under a grant ticked on it). What it shows is made by
//! [`request_card`] from the request and its connection's profile alone; the widget is
//! `crate::card`'s.

use std::time::{Duration, Instant};

use kvero_core::assist::check;
use kvero_core::assist::{Response, UserText, refusal};
use kvero_core::config::azure::fingerprint;
use kvero_core::config::{Connection, Env};
use kvero_core::driver::{Language, TimeRange};
use kvero_core::query::outline;
use kvero_engine::{Command, Estimate, HistorySource};
use kvero_ui::theme::Theme;
use kvero_ui::widgets::{ButtonKind, Host, Input};

use crate::card::{Card, CardAction, Fact};
use crate::mcp_hub::{Approved, Ask, CallRef, GRANT_MINUTES, GRANT_RATE, GrantFor, Job, Limits, Pending, Terms, grants_allowed};
use crate::state::{AppState, Modal};

/// How long a card's answering buttons wait after it appears or the window comes back.
pub const ARM_DELAY: Duration = Duration::from_secs(1);

/// A request on screen.
pub struct RequestCard {
    pub card: Card<CardCmd>,
    pub call: CallRef,
    /// The connection's profile as the card shows it (its name, environment and grants).
    profile: Connection,
    /// Where it runs and as whom, the SSH hosts on the way included, as the card was made.
    fingerprint: u64,
    session: Option<usize>,
    timed: Option<usize>,
}

impl RequestCard {
    /// What the user agrees to by answering this card: the profile and the place it stands for,
    /// not what they have become since without it showing.
    fn terms(&self) -> Terms {
        Terms { limits: Limits::of(&self.profile), target: self.fingerprint }
    }
}

/// What a button of the request card does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardCmd {
    /// The request is rejected, with the reason typed on the card.
    Reject,
    /// Every request waiting is rejected.
    RejectAll,
    /// The request's SQL goes into its MCP tab, to be edited and run from there.
    Edit,
    /// The request runs (or its plan is fetched), under the grant ticked on the card.
    Run,
}

impl AppState {
    /// Ctrl+Shift+A or a click on the badge: the card of the first request waiting.
    pub(in crate::state) fn open_mcp_card(&mut self, host: &mut dyn Host, now: Instant) {
        self.mcp_follow_profiles(host, now);
        if self.mcp.queued().is_empty() {
            return self.note("No MCP request waits", false, now);
        }
        if let Some(card) = self.build_card(0, now) {
            self.push_modal(host, Modal::Card(Box::new(card)));
        }
        self.ask_estimate();
    }

    /// The user did something on the open card (a key, a click, the wheel): its estimate is asked
    /// for now, if it was not yet. That is the case for a card that came up by itself, because
    /// the client took back the request the card showed.
    pub(in crate::state) fn card_touched(&mut self, input: &Input) {
        let acted = matches!(input, Input::Key(_) | Input::Press { .. } | Input::WheelLines { .. } | Input::WheelPixels { .. });
        if acted && matches!(self.modals.last(), Some(Modal::Card(_))) {
            self.ask_estimate();
        }
    }

    /// Asks the engine what the run on the open card would read, once per request: a full scan
    /// of a large table shows before it runs. Only after something the user did (opened the card,
    /// answered the request before, touched the card): planning touches the server, and a client
    /// that could start it by asking would have a probe without approval. For the user only.
    fn ask_estimate(&mut self) {
        let Some(call) = self.modals.iter().find_map(|m| match m {
            Modal::Card(c) => Some(c.call),
            _ => None,
        }) else {
            return;
        };
        let Some(p) = self.mcp.queued().iter().find(|p| p.call == call).filter(|p| p.ask == Ask::Run) else { return };
        let (connection, sql) = (p.connection.clone(), p.sql.clone());
        if !self.mcp.want_estimate(call) {
            return;
        }
        let job = self.mcp.job(Job::Estimate { call });
        self.send_for(call, Command::Estimate { job, connection, sql });
    }

    /// An estimate came for a waiting request: its open card shows it.
    pub(in crate::state) fn card_estimate(&mut self, call: CallRef) {
        let fact = self.mcp.estimate(call).map(estimate_fact);
        for m in &mut self.modals {
            if let Modal::Card(c) = m
                && c.call == call
                && let Some(f) = &fact
                && !c.card.facts.iter().any(|x| x.label == f.label)
            {
                c.card.facts.push(f.clone());
            }
        }
    }

    /// The card for request `i` of the queue ([`request_card`]), as the profile of its
    /// connection is now.
    fn build_card(&self, i: usize, now: Instant) -> Option<RequestCard> {
        let p = self.mcp.queued().get(i)?;
        let conn = self.mcp_profile(&p.connection)?;
        let says = self.conns.get(&p.connection)?.env;
        let fingerprint = fingerprint(&conn, self.conns.file.ssh_profiles());
        let on = On { conn, says, fingerprint };
        Some(request_card(p, on, self.mcp.estimate(p.call), (i, self.mcp.waiting()), &self.theme, now))
    }

    /// The open card's place in the queue, after requests joined it without the window's doing
    /// (parked ones whose tables came): the rest of the card stays as it is, and the next
    /// [`AppState::refresh_card`] sees to the profiles.
    pub(super) fn card_position(&mut self) {
        let queue = self.mcp.queued();
        for m in &mut self.modals {
            if let Modal::Card(rc) = m
                && let Some(i) = queue.position(rc.call)
            {
                rc.card.position = Some((i, queue.len()));
            }
        }
    }

    /// The card shows the queue as it is now: its request's new place, or the next one when
    /// its own went; it closes when nothing waits.
    pub(in crate::state) fn refresh_card(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(at) = self.modals.iter().position(|m| matches!(m, Modal::Card(_))) else { return };
        let Modal::Card(rc) = &self.modals[at] else { return };
        let call = rc.call;
        let (shown, print) = (rc.profile.clone(), rc.fingerprint);
        let ssh = self.conns.file.ssh_profiles();
        let queue = self.mcp.queued();
        match queue.position(call) {
            // Its connection's profile changed (its name, its environment and with it whether
            // grants are offered), or an SSH host it goes through: the card is made again, and
            // waits a moment again.
            Some(i) if queue.get(i).and_then(|p| self.mcp_profile(&p.connection)).is_some_and(|c| c != shown || fingerprint(&c, ssh) != print) => {
                let Some(mut fresh) = self.build_card(i, now) else { return };
                // Its account or target changed under the card (`az` moved the subscription to
                // another account, the profile's host or its SSH host was edited): the card says
                // so, so the user reads again where it runs.
                if fresh.fingerprint != print {
                    let value = "the connection's account or target changed since the card first showed: read again where it runs".to_string();
                    fresh.card.facts.insert(0, Fact { label: "Changed".into(), value, pill: None });
                }
                self.modals.replace(host, at, Modal::Card(Box::new(fresh)));
            }
            Some(i) => {
                // The same request: what the user typed and the arming stay.
                let n = queue.len();
                if let Some(Modal::Card(rc)) = self.modals.get_mut(at) {
                    rc.card.position = Some((i, n));
                }
            }
            None if queue.is_empty() => {
                self.remove_modal(host, at);
            }
            None => {
                let Some(fresh) = self.build_card(0, now) else { return };
                self.modals.replace(host, at, Modal::Card(Box::new(fresh)));
            }
        }
        // No estimate is asked for here: what changed the queue was the client's doing (a new
        // request, a cancel, its bridge gone), and with a card left open it could have one
        // request after another planned by sending it and taking back the one before.
    }

    pub(in crate::state) fn card_action(&mut self, host: &mut dyn Host, a: CardAction<CardCmd>, now: Instant) {
        self.card_acted(host, a, now);
        // Whichever request shows now.
        self.ask_estimate();
    }

    fn card_acted(&mut self, host: &mut dyn Host, a: CardAction<CardCmd>, now: Instant) {
        let Some(Modal::Card(rc)) = self.modals.last() else { return };
        let call = rc.call;
        let at = self.mcp.queued().position(call);
        match a {
            CardAction::Close => {
                self.pop_modal(host);
            }
            CardAction::Toggled(_) => {}
            CardAction::Previous | CardAction::Next => {
                let n = self.mcp.waiting();
                let Some(i) = at else { return };
                let to = if a == CardAction::Next { (i + 1).min(n.saturating_sub(1)) } else { i.saturating_sub(1) };
                if to != i
                    && let Some(fresh) = self.build_card(to, now)
                {
                    let top = self.modals.len() - 1;
                    self.modals.replace(host, top, Modal::Card(Box::new(fresh)));
                }
            }
            CardAction::Pressed(cmd) => {
                let Some(Modal::Card(rc)) = self.modals.last() else { return };
                let reason = rc.card.field_text();
                let (profile, terms) = (rc.profile.clone(), rc.terms());
                let grant = match (rc.session.map(|i| rc.card.toggle(i)), rc.timed.map(|i| rc.card.toggle(i))) {
                    (Some(true), _) => Some(GrantFor::Session),
                    (_, Some(true)) => Some(GrantFor::Duration(Duration::from_secs(GRANT_MINUTES * 60))),
                    _ => None,
                };
                if cmd == CardCmd::RejectAll {
                    for p in self.mcp.take_all_queued() {
                        self.mcp_reject(&p, None);
                    }
                    self.pop_modal(host);
                    return self.note("Rejected every MCP request", false, now);
                }
                let Some(p) = self.mcp.take_queued(call) else {
                    self.pop_modal(host);
                    return;
                };
                self.pop_modal(host);
                match cmd {
                    CardCmd::Reject => {
                        let reason = reason.trim();
                        self.mcp_reject(&p, (!reason.is_empty()).then(|| UserText::typed_for_client(reason)));
                    }
                    CardCmd::Edit => return self.mcp_edit(host, p, terms, now),
                    CardCmd::Run => {
                        if let Some(how) = grant {
                            self.mcp.grant(p.call.bridge, &profile, self.conns.file.ssh_profiles(), how, now);
                        }
                        let sql = p.sql.clone();
                        self.mcp_approved(host, Approved { pending: p, source: HistorySource::McpApproved, sql, send_back: true, terms }, true);
                    }
                    // Answered above: every request went.
                    CardCmd::RejectAll => {}
                }
                // The next request, if one waits, shows at once (armed again).
                if !self.mcp.queued().is_empty()
                    && let Some(fresh) = self.build_card(0, now)
                {
                    self.push_modal(host, Modal::Card(Box::new(fresh)));
                }
            }
        }
    }

    /// Rejected: the client gets the reason as typed, and the history keeps the SQL that was asked.
    fn mcp_reject(&mut self, p: &Pending, reason: Option<UserText>) {
        self.mcp.answer(p.call, &Response::Rejected { reason });
        self.send(Command::RecordRejected { connection: p.connection.clone(), engine: p.engine, sql: p.sql.clone() });
    }

    /// Edit: the SQL goes into the connection's MCP tab; Ctrl+Enter there answers the request
    /// with the whole text. `terms` are those of the card.
    fn mcp_edit(&mut self, host: &mut dyn Host, p: Pending, terms: Terms, now: Instant) {
        let Some(conn) = self.conns.get(&p.connection) else {
            return self.mcp.answer(p.call, &Response::Refused(refusal::NOT_OPEN_TO_MCP));
        };
        let tab = self.mcp_tab(&conn);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        t.editor.set_text(&p.sql);
        // The request's time range shows in the tab's picker, where the user may change it too.
        if let Some(r) = p.range {
            t.set_time_range(r);
        }
        // One request is edited at a time per tab: the earlier one waits again.
        self.mcp.edit(tab, p, terms);
        self.show_editor(host, tab);
        self.note("Edit the client's SQL; Ctrl+Enter runs the whole text for the client", false, now);
    }
}

/// Where a request runs, as its card takes it.
struct On {
    /// The profile as grants take it: production while its MCP tab works on a session opened
    /// there, when the profile `says` another environment now.
    conn: Connection,
    says: Option<Env>,
    fingerprint: u64,
}

/// The card of request `p`, which runs `on` a connection. `estimate` is the planner's, if one
/// came; `place` is the request's index among those waiting, and how many wait. Its buttons wait
/// a moment from `now` ([`ARM_DELAY`]).
fn request_card(p: &Pending, on: On, estimate: Option<&Estimate>, place: (usize, usize), theme: &Theme, now: Instant) -> RequestCard {
    let On { conn, says, fingerprint } = on;
    let (i, waiting) = place;
    let dialect = conn.engine;
    let title = match p.ask {
        Ask::Run if dialect.language() == Language::Kql => format!("An MCP client asks to run a query on {}", conn.name),
        Ask::Run => format!("An MCP client asks to run SQL on {}", conn.name),
        Ask::Explain => format!("An MCP client asks for the plan of a statement on {}", conn.name),
    };
    let mut card = Card::new(&title, now);
    if p.ask == Ask::Explain {
        card.tag = Some("plan only".into());
    }
    // Where it runs, on the strip over the card; who asks, after the title.
    card.env = Some(crate::safety::env_strip(theme, &conn, conn.env));
    card.subtitle = asked_by(p.client.as_deref(), &p.project);
    // Production while the MCP tab's session was opened there: no grants, and it says so.
    if says != conn.env {
        let env = conn.env.map_or("no environment set", |e| e.key());
        let e = says.map_or("no environment", |e| e.key());
        let value = format!("{} · {env} (its MCP session was opened there; the profile says {e} now)", conn.name);
        card.facts.push(Fact { label: "On".into(), value, pill: None });
    }
    if let Some(e) = estimate {
        card.facts.push(estimate_fact(e));
    }
    // The rows a KQL query reads depend on its time range as much as on its text. The tab's
    // gives way to a query that filters on its own time, which then runs set in query. A
    // client's run holds one block (more are refused before a card), so the text is the block.
    if let Some(r) = p.range {
        let value = match kvero_core::kql::time_filter(&p.sql).filter(|_| !p.range_asked && r != TimeRange::Query) {
            Some(column) => format!("{} (the query filters on {column}; the tab's is {})", TimeRange::Query.label(), r.label()),
            None if p.range_asked => format!("{} (asked by the client)", r.label()),
            None => format!("{} (the tab's)", r.label()),
        };
        card.facts.push(Fact { label: "Time range".into(), value, pill: None });
    }
    // Numbered by its statements, which the verdict counts, not by the batches they are sent
    // in: SQL Server takes all between two `GO` lines as one.
    let outline = outline(dialect, &p.sql);
    card.code = crate::highlight::card_lines(dialect, &p.sql, &outline.ranges);
    // What it does: an MCP run only ever reads, and is rolled back, each batch in a transaction
    // of its own. A KQL query API only reads, so there is nothing to roll back.
    let batches = check::check(dialect, &p.sql, p.ask.purpose()).unwrap_or_default();
    let mut verdict = crate::safety::verdict(dialect, &outline, false, false);
    match (p.ask, batches.len()) {
        (Ask::Explain, _) => verdict.detail = format!("{}: its estimated plan is fetched, it does not run", verdict.detail),
        (_, _) if dialect.language() == Language::Kql => verdict.detail.push_str(", read-only"),
        (_, 1) => verdict.detail.push_str(", read-only, rolled back"),
        _ => verdict.detail.push_str(", each read-only and rolled back"),
    }
    card.verdict = Some(verdict);
    if !p.note.trim().is_empty() {
        card.note = Some(p.note.trim().to_string());
        card.note_label = "The client's note".into();
    }
    card.set_field("Reason if you reject: the client gets it as typed", "optional");
    let (mut session, mut timed) = (None, None);
    if grants_allowed(&conn) {
        session = Some(card.add_toggle(&format!("Also allow read-only runs on {} for this MCP session", conn.name), false));
        timed = Some(card.add_toggle(&format!("Also allow read-only runs on {} for {GRANT_MINUTES} minutes", conn.name), false));
    }
    let run_key = if p.ask == Ask::Explain { "gets the plan" } else { "runs" };
    card.keys = vec![("Esc".into(), "closes".into()), ("Ctrl+Enter".into(), run_key.into())];
    // The safe answer first and plain; the run is the one filled in.
    card.add_button("Reject", ButtonKind::Normal, true, CardCmd::Reject);
    if waiting > 1 {
        card.add_button("Reject all", ButtonKind::Normal, true, CardCmd::RejectAll);
    }
    card.add_button("Edit", ButtonKind::Normal, false, CardCmd::Edit);
    card.add_button(if p.ask == Ask::Explain { "Get plan" } else { "Run" }, ButtonKind::Primary, true, CardCmd::Run);
    card.position = Some((i, waiting));
    card.hint = Some(if grants_allowed(&conn) {
        format!("Grants run later requests of this session without a card, at most {GRANT_RATE} a minute.")
    } else {
        "Every request on this connection gets a card: grants exist on dev and staging only.".to_string()
    });
    card.arm(now + ARM_DELAY);
    RequestCard { card, call: p.call, profile: conn, fingerprint, session, timed }
}

/// Who asks, as the card's subtitle says it: the MCP client's name (already made fit to show)
/// and the asking project, or the project alone where the client gave no name.
pub(super) fn asked_by(client: Option<&str>, project: &str) -> String {
    match client {
        Some(name) => format!("{name} via MCP · {project}"),
        None => format!("{project} via MCP"),
    }
}

/// The planner's estimate as the card shows it.
fn estimate_fact(e: &Estimate) -> Fact {
    let mut parts = Vec::new();
    if let Some(r) = e.rows {
        parts.push(format!("about {} rows", crate::fmt::thousands(r.round().max(0.0) as u64)));
    }
    if let Some(c) = e.cost {
        parts.push(format!("cost {}", crate::fmt::thousands(c.round().max(0.0) as u64)));
    }
    let value = if parts.is_empty() { "the planner gives none".to_string() } else { parts.join(" · ") };
    Fact { label: "Estimate".into(), value, pill: None }
}

#[cfg(test)]
mod tests {
    use kvero_core::config::McpAccess;
    use kvero_core::driver::Engine;

    use super::*;

    /// A connection taken as `env`, whose profile says `says`.
    fn shop(env: Env, says: Env) -> On {
        let mut c = Connection::new(Engine::Postgres);
        c.id = "shop".into();
        c.name = "Shop dev".into();
        c.env = Some(env);
        c.mcp = McpAccess::Run;
        On { conn: c, says: Some(says), fingerprint: 0 }
    }

    fn asked(ask: Ask, now: Instant) -> Pending {
        Pending {
            call: CallRef { bridge: 1, call: 7 },
            ask,
            connection: "shop".into(),
            engine: Engine::Postgres,
            sql: "SELECT name FROM customers".into(),
            note: "  Counts the customers  ".into(),
            range: None,
            range_asked: false,
            project: "~/shop".into(),
            client: Some("Claude Code".into()),
            arrived: now,
        }
    }

    /// A run on dev, the second of three waiting, with an estimate: what runs where, who asks,
    /// the grants offered with their limit, every answer, and buttons that wait a moment.
    #[test]
    fn a_card_says_what_runs_where_and_what_a_grant_allows() {
        let now = Instant::now();
        let p = asked(Ask::Run, now);
        let estimate = Estimate { rows: Some(1200.0), cost: None };
        let rc = request_card(&p, shop(Env::Dev, Env::Dev), Some(&estimate), (1, 3), &Theme::default(), now);
        let c = &rc.card;
        assert_eq!(c.title, "An MCP client asks to run SQL on Shop dev");
        assert_eq!(c.subtitle, "Claude Code via MCP · ~/shop");
        assert_eq!(c.tag, None);
        let facts: Vec<(&str, &str)> = c.facts.iter().map(|f| (f.label.as_str(), f.value.as_str())).collect();
        assert_eq!(facts, [("Estimate", "about 1,200 rows")]);
        assert_eq!(c.verdict.as_ref().map(|v| v.detail.as_str()), Some("SELECT, 1 statement, read-only, rolled back"));
        assert_eq!(c.note.as_deref(), Some("Counts the customers"));
        let timed = format!("Also allow read-only runs on Shop dev for {GRANT_MINUTES} minutes");
        assert_eq!(c.toggle_labels(), ["Also allow read-only runs on Shop dev for this MCP session", timed.as_str()]);
        assert_eq!(c.hint, Some(format!("Grants run later requests of this session without a card, at most {GRANT_RATE} a minute.")));
        assert_eq!(c.buttons(), [CardCmd::Reject, CardCmd::RejectAll, CardCmd::Edit, CardCmd::Run]);
        assert_eq!(c.position, Some((1, 3)));
        assert!(!c.armed(now) && c.armed(now + ARM_DELAY), "the buttons wait a moment");
        assert_eq!((rc.call, rc.session, rc.timed), (p.call, Some(0), Some(1)));
    }

    /// A plan asked on a connection taken as prod, its MCP tab's session having been opened
    /// there though the profile says dev now: it says so, offers no grant, and the one request
    /// waiting cannot be rejected along with others.
    #[test]
    fn a_plan_on_a_session_opened_on_prod_offers_no_grant() {
        let now = Instant::now();
        let rc = request_card(&asked(Ask::Explain, now), shop(Env::Prod, Env::Dev), None, (0, 1), &Theme::default(), now);
        let c = &rc.card;
        assert_eq!(c.title, "An MCP client asks for the plan of a statement on Shop dev");
        assert_eq!(c.tag.as_deref(), Some("plan only"));
        let on = c.facts.iter().find(|f| f.label == "On").map(|f| f.value.as_str());
        assert_eq!(on, Some("Shop dev · prod (its MCP session was opened there; the profile says dev now)"));
        assert_eq!(c.verdict.as_ref().map(|v| v.detail.as_str()), Some("SELECT, 1 statement: its estimated plan is fetched, it does not run"));
        assert!(c.toggle_labels().is_empty());
        assert_eq!(c.hint.as_deref(), Some("Every request on this connection gets a card: grants exist on dev and staging only."));
        assert_eq!(c.buttons(), [CardCmd::Reject, CardCmd::Edit, CardCmd::Run]);
        assert_eq!((rc.session, rc.timed), (None, None));
    }
}
