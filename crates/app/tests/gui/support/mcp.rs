//! The control socket's side of the rig: requests as the bridge sends them, the answers
//! recorded through the encoder the socket's server writes with, and the request card driven by
//! keys as the user would.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kvero::control::{BridgeId, ControlEvent, ControlLink};
use kvero::mcp_hub::GrantFor;
use kvero::state::mcp::RequestCard;
use kvero_core::assist::{Request, Response, wire};
use kvero_core::config::Connection;
use kvero_engine::{Command, HistorySource, TabId};
use kvero_ui::window::{ModifiersState as M, NamedKey};
use serde_json::Value;

use super::{NONE, Rig};

/// The bridge of a rig built with `.mcp(project)`.
pub const BRIDGE: BridgeId = 1;

/// Every answer the MCP client got, as the line the control socket would write.
#[derive(Clone, Default)]
pub struct Answers(pub Arc<Mutex<Vec<(BridgeId, u64, String)>>>);

impl ControlLink for Answers {
    fn respond(&self, bridge: BridgeId, call: u64, r: &Response) {
        self.0.lock().unwrap().push((bridge, call, wire::encode_response(call, r)));
    }
}

impl Rig {
    /// Puts the app on a control socket of its own at `path`, as the binary does, in place of the
    /// recorder of [`Answers`]: the answers go to the bridges that connect there. What they send
    /// is the test's to hand on ([`Rig::control`]). For `tests/mcp.rs`, which has bridges.
    #[allow(dead_code)]
    pub fn listen(&mut self, path: &std::path::Path) -> std::sync::mpsc::Receiver<ControlEvent> {
        let (server, events) = kvero::control::ControlServer::start(path, || {}).expect("the control socket opens");
        self.app.set_control(Box::new(server));
        events
    }

    /// Hands the app what came on the control socket, and draws.
    pub fn control(&mut self, ev: ControlEvent) {
        self.control_undrawn(ev);
        self.draw();
    }

    /// As [`Rig::control`], without a frame after it: what comes on the socket at once.
    pub fn control_undrawn(&mut self, ev: ControlEvent) {
        let now = self.now();
        self.app.control_event(&mut self.host, ev, now);
    }

    /// Sends a request as the bridge would; its call number.
    pub fn request(&mut self, request: Request) -> u64 {
        let call = self.next_call;
        self.next_call += 1;
        self.control(ControlEvent::Request { bridge: BRIDGE, call, request });
        call
    }

    /// The last answer to `call`, if there is one.
    pub fn answer_to(&self, call: u64) -> Option<Value> {
        let all = self.answers.0.lock().unwrap();
        all.iter().rev().find(|(_, c, _)| *c == call).map(|(_, _, line)| serde_json::from_str::<Value>(line).unwrap()["result"].clone())
    }

    /// The answer to `call`, handing the real engine's events over until it comes.
    pub fn answer(&mut self, call: u64) -> Value {
        self.pump_until(&format!("an answer to call {call}"), |r| r.answer_to(call).is_some());
        self.answer_to(call).unwrap()
    }

    /// How many answers `call` got.
    pub fn answers_to(&self, call: u64) -> usize {
        self.answers.0.lock().unwrap().iter().filter(|(_, c, _)| *c == call).count()
    }

    /// Every line the client was sent.
    pub fn answer_lines(&self) -> Vec<String> {
        self.answers.0.lock().unwrap().iter().map(|(_, _, l)| l.clone()).collect()
    }

    /// The request card, if it is on top.
    pub fn card(&self) -> Option<&RequestCard> {
        self.top::<RequestCard>()
    }

    /// Opens the request card with Ctrl+Shift+A, as the user would.
    pub fn open_card(&mut self) {
        self.chord("A", M::CONTROL | M::SHIFT);
        assert!(self.card().is_some(), "the card opens; notice {:?}", self.notice());
    }

    /// Tabs to the card's button `label` and presses Enter, armed or not.
    pub fn press(&mut self, label: &str) {
        self.tab_to::<RequestCard>(label);
        self.key(NamedKey::Enter, NONE);
    }

    /// Lets two seconds pass, so the buttons of a card (a request, the safety question) act.
    pub fn wait_armed(&mut self) {
        self.pass(Duration::from_secs(2));
    }

    /// The MCP tab the app opened for `connection` (by id), on a scripted rig.
    pub fn mcp_tab(&self, connection: &str) -> TabId {
        self.rec
            .0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|c| match c {
                Command::OpenMcp { tab, connection: id, .. } if id == connection => Some(*tab),
                _ => None,
            })
            .unwrap_or_else(|| panic!("an MCP tab was opened for {connection}"))
    }

    /// The SQL of every `McpRun` sent to the tab, in order.
    pub fn sent_mcp_runs(&self, tab: TabId) -> Vec<String> {
        let cmds = self.rec.0.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                Command::McpRun { tab: t, sql, .. } if *t == tab => Some(sql.clone()),
                _ => None,
            })
            .collect()
    }

    /// How the user let each MCP run sent to `tab` go, in order.
    pub fn sent_sources(&self, tab: TabId) -> Vec<HistorySource> {
        let sent = self.rec.0.lock().unwrap();
        sent.iter().filter_map(|c| if let Command::McpRun { tab: t, source, .. } = c { (*t == tab).then_some(*source) } else { None }).collect()
    }

    /// Keeps the desktop notifications from here on: the names of the connections, in order.
    pub fn notifications(&mut self) -> Arc<Mutex<Vec<String>>> {
        let told = Arc::new(Mutex::new(Vec::new()));
        let log = told.clone();
        self.app.set_notifier(Box::new(move |name: &str| log.lock().unwrap().push(name.to_string())));
        told
    }

    /// How many requests wait for the user.
    pub fn mcp_waiting(&self) -> usize {
        self.app.mcp().waiting()
    }

    /// The call numbers of the requests waiting for the user, in order.
    pub fn mcp_queued(&self) -> Vec<u64> {
        self.app.mcp().queued().iter().map(|p| p.call.call).collect()
    }

    /// Why MCP runs on connection `id` were refused for its login, while that holds.
    pub fn mcp_refused(&self, id: &str) -> Option<&'static str> {
        self.app.mcp().refusal(id)
    }

    /// Whether no connection has its login refused for MCP runs.
    pub fn mcp_refused_none(&self) -> bool {
        !self.app.mcp().any_refusal()
    }

    /// Gives the rig's bridge a grant on `conn`, as a ticked grant on the card does; also where
    /// the card would offer none. Whether it was given.
    pub fn grant(&mut self, conn: &Connection, how: GrantFor) -> bool {
        let now = self.now();
        self.app.grant(BRIDGE, conn, how, now)
    }
}
