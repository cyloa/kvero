//! The Azure view's rows (PLAN-AZURE-VIEW section 3): tenants, subscriptions, the kinds under
//! them, SQL servers and the resources and databases, each folded until opened, with the
//! filter field over them. The app builds them ([`crate::azure_tree`]) with how each looks;
//! the sidebar lays them out in its one list and paints them here, a resource or database as a
//! connection row.

use std::borrow::Cow;

use kvero_core::config::{Connection, Env};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{GAP, ICON_SIZE, INDENT, MARK_GAP, PANE_PAD, ROW_RADIUS, SMALL_BUTTON};
use kvero_ui::text::Face;
use kvero_ui::widgets::buttons::control_box;
use kvero_ui::widgets::list::RowLit;
use kvero_ui::widgets::{Ui, chip, chip_width};

use super::paint::{ConnLine, Header, Level, Painter, greyed_ink, header};
use crate::colors::env_colors;

/// A kind's heading under a subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AzKind {
    Apps,
    SqlServers,
    ManagedInstances,
    Workspaces,
}

impl AzKind {
    pub fn label(self) -> &'static str {
        match self {
            AzKind::Apps => "App Insights",
            AzKind::SqlServers => "SQL servers",
            AzKind::ManagedInstances => "SQL managed instances",
            AzKind::Workspaces => "Log Analytics workspaces",
        }
    }

    fn key(self) -> &'static str {
        match self {
            AzKind::Apps => "apps",
            AzKind::SqlServers => "sql",
            AzKind::ManagedInstances => "mi",
            AzKind::Workspaces => "workspaces",
        }
    }
}

/// What the listing tells of a SQL row before a connect (PLAN-AZURE-VIEW section 6), drawn by
/// its icon; the row's tooltip says what it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AzMark {
    /// A serverless database paused when it was listed: the first connect wakes it.
    Paused,
    /// No public access and no SSH host set: reached only from its own network.
    Private,
    /// Its subscription is delegated to the tenant it is listed in (Azure Lighthouse).
    Delegated,
    /// A profile names it: the row is the profile's.
    Saved,
}

impl AzMark {
    pub fn icon(self) -> Icon {
        match self {
            AzMark::Paused => Icon::Paused,
            AzMark::Private => Icon::Lock,
            AzMark::Delegated => Icon::Delegated,
            AzMark::Saved => Icon::Check,
        }
    }
}

/// What a row of the tree stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AzNode {
    /// A tenant, by its ID: on top only when the listing spans more than one.
    Tenant(String),
    /// A subscription, by its ID.
    Subscription(String),
    /// A kind's heading in a subscription.
    Kind(String, AzKind),
    /// A resource group of a subscription, by its name in lower case, in the tree by group.
    Group(String, String),
    /// A SQL server or managed instance, by its subscription and host.
    Server(String, String),
    /// A resource or database, by its connection's id.
    Resource(String),
}

impl AzNode {
    /// The key it is kept open under ([`AzRow::fold_key`]); none for a resource.
    pub fn open_key(&self) -> Option<String> {
        match self {
            AzNode::Tenant(t) => Some(format!("{OPEN}tenant {t}")),
            AzNode::Subscription(s) => Some(format!("{OPEN}sub {s}")),
            AzNode::Kind(s, k) => Some(format!("{OPEN}kind {s} {}", k.key())),
            AzNode::Group(s, g) => Some(format!("{OPEN}rg {s} {g}")),
            AzNode::Server(s, h) => Some(format!("{OPEN}server {s} {h}")),
            AzNode::Resource(_) => None,
        }
    }
}

/// What the keys of the Azure view's headers start with: they are kept open, where the other
/// headers are kept shut ([`super::Sidebar::folded`]).
pub const OPEN: &str = "az ";

/// A row of the tree with its place in the outline.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AzRow {
    pub node: AzNode,
    /// One under the view's header, and one more at each level down.
    pub depth: u8,
}

/// How a row of the tree looks, as the app worked it out when it built the rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AzLook {
    pub label: String,
    /// What a header holds.
    pub count: Option<usize>,
    /// The environment set on a tenant or subscription, as a chip.
    pub env: Option<Env>,
    pub icon: Option<Icon>,
    /// Not vouched for by the last listing: gone, not answered, not in the Azure CLI, signed
    /// out.
    pub greyed: bool,
    /// Its part failed: a warning mark, and why in the tooltip.
    pub warn: bool,
    /// What the pointer resting on the row says.
    pub tip: Option<String>,
    /// A resource's or database's connection; a managed instance's, whose row also opens it.
    pub conn: Option<Connection>,
    /// The marks of section 6, in the order they are drawn from the right.
    pub marks: Vec<AzMark>,
    /// What a resource's row says at its right: its kind where App Insights resources and
    /// workspaces stand side by side under a resource group, and nothing under a heading that
    /// says it.
    pub kind: Option<&'static str>,
    /// How many bytes of the label's start a row beside it has too, up to and with the last
    /// separator of what they share ([`shared_start`]).
    pub shared: usize,
    /// How well the filter matches the name of a row that opens something; nothing where what is
    /// over it matched, or its resource group.
    pub matched: Option<i32>,
    /// The command that signs in again, where that is what its listing lacks.
    pub sign_in: Option<String>,
}

/// What the parts of a name in Azure stand between.
const SEPARATORS: [char; 5] = ['-', '_', '.', '/', ' '];

/// How many bytes of their starts `a` and `b` share, up to and with the last separator: the
/// parts of `sqldb-contoso-billing-prod` it has in common with `sqldb-contoso-orders-prod`.
pub fn shared_start(a: &str, b: &str) -> usize {
    let same = a.chars().zip(b.chars()).take_while(|(x, y)| x == y);
    let (mut at, mut shared) = (0, 0);
    for (c, _) in same {
        at += c.len_utf8();
        if SEPARATORS.contains(&c) {
            shared = at;
        }
    }
    shared
}

/// `label` for `room` pixels: whole where it fits; else without as many of its first parts as
/// have to go for the rest to fit, of those a row beside it has too (`shared` bytes). Names in
/// Azure start alike by convention, and cut at their end they would all read the same.
pub(super) fn told_apart<'l>(ui: &mut Ui, label: &'l str, face: Face, shared: usize, room: i32) -> Cow<'l, str> {
    let fits = |ui: &mut Ui, s: &str| ui.text.measure(s, face).ceil() as i32 <= room;
    if shared == 0 || fits(ui, label) {
        return label.into();
    }
    let mut cut = Cow::Borrowed(label);
    for (i, c) in label.char_indices().take_while(|(i, _)| *i < shared).filter(|(_, c)| SEPARATORS.contains(c)) {
        let rest = &label[i + c.len_utf8()..];
        if rest.is_empty() {
            break;
        }
        cut = format!("…{rest}").into();
        if fits(ui, &cut) {
            break;
        }
    }
    cut
}

/// The room `marks` take at the right of a row.
fn marks_width(ui: &Ui, marks: &[AzMark]) -> i32 {
    marks.iter().map(|_| ui.px(ICON_SIZE + GAP)).sum()
}

/// Draws `marks` from `x` on, left to right, and gives where they end.
fn draw_marks(c: &mut Canvas, ui: &mut Ui, rr: Rect, mut x: i32, marks: &[AzMark]) -> i32 {
    let ink = ui.theme.fg_faint;
    for m in marks.iter().rev() {
        icons::draw_in(c, ui, m.icon(), rr, x, ink);
        x += ui.px(ICON_SIZE + GAP);
    }
    x
}

/// The room between the button that empties the filter and the field's end.
const BUTTON_INSET: f32 = 2.0;

/// The caret's width in the filter's field, as a text field's.
const CARET_W: f32 = 2.0;

/// The filter's field: its text and a button that empties it, or what it filters while empty.
/// It is lit and shows the caret while it holds text and the list has the keys: the cursor's
/// row has them all along. Where the button is.
pub(super) fn filter_row(c: &mut Canvas, ui: &mut Ui, rr: Rect, text: &str, focused: bool, pointer: (f64, f64)) -> Rect {
    let t = ui.theme;
    let h = ui.line_h(Face::Small) + ui.px(2.0 * GAP);
    let r = Rect::new(rr.x + ui.px(PANE_PAD), rr.y + (rr.h - h) / 2, rr.w - ui.px(2.0 * PANE_PAD), h);
    let typing = focused && !text.is_empty();
    control_box(c, ui, r, if typing { t.accent } else { t.line_strong }, t.field);
    let x = icons::draw_in(c, ui, Icon::Filter, r, r.x + ui.px(GAP), t.fg_faint) + ui.px(MARK_GAP);
    let y = ui.text_y(r, Face::Small);
    if text.is_empty() {
        ui.text.draw(c, (x, y), "Type to filter", Face::Small, t.fg_faint, r.right() - ui.px(GAP) - x);
        return Rect::default();
    }
    let b = ui.px(SMALL_BUTTON).min(r.h);
    let clear = Rect::new(r.right() - b - ui.px(BUTTON_INSET), r.y + (r.h - b) / 2, b, b);
    if clear.contains(pointer.0, pointer.1) {
        c.round_rect(clear, ROW_RADIUS * ui.scale, t.lift_on(t.field));
    }
    icons::draw(c, ui, Icon::Close, clear, t.fg_muted);
    // The end of a long text shows, where the caret is.
    let caret = ui.px(CARET_W).max(1);
    let room = Rect::new(x, r.y, (clear.x - ui.px(MARK_GAP) - x).max(0), r.h);
    let w = ui.text.measure(text, Face::Small).ceil() as i32;
    let x = x - (w + caret - room.w).max(0);
    let was = c.narrow_clip(room);
    ui.text.draw(c, (x, y), text, Face::Small, t.fg, w + 1);
    if typing {
        c.fill(Rect::new(x + w, y, caret, ui.line_h(Face::Small)), t.accent);
    }
    c.set_clip(was);
    clear
}

impl Painter<'_> {
    /// A row of the tree in `rr`: a header with its chevron, label, chip and count, or a
    /// resource as a connection row.
    pub(super) fn az_row(&mut self, c: &mut Canvas, ui: &mut Ui, i: usize, rr: Rect, lit: RowLit, row: &AzRow) {
        let t = ui.theme;
        let Some(look) = self.azure.get(&row.node) else { return };
        // Open while opened, or while the filter shows what matches.
        let folded = self.filter.trim().is_empty() && !row.node.open_key().is_some_and(|k| self.opened.contains(&k));
        let indent = ui.px(f32::from(row.depth.saturating_sub(1)) * INDENT);
        if let (AzNode::Resource(_), Some(conn)) = (&row.node, &look.conn) {
            let live = self.content.live.contains(&conn.id.as_str());
            let indent = PANE_PAD + f32::from(row.depth.saturating_sub(1)) * INDENT + INDENT / 2.0;
            let marks = marks_width(ui, &look.marks);
            // The headers over a row say what it is; only side by side do kinds say it themselves.
            let engine = Some(look.kind.unwrap_or_default());
            let line = ConnLine { conn, name: &look.label, live, indent, greyed: look.greyed, engine, marks, shared: look.shared };
            let end = self.conn_row(c, ui, (i, rr, lit), line);
            draw_marks(c, ui, rr, end + ui.px(GAP), &look.marks);
            return;
        }
        // What has a name of its own is as bright as a connection, so that a greyed one shows as
        // one; a kind's heading is quieter.
        let ink = if look.greyed {
            greyed_ink(ui, lit)
        } else if lit.focused || !matches!(row.node, AzNode::Kind(..)) {
            t.fg
        } else {
            t.fg_muted
        };
        let hr = Rect::new(rr.x + indent, rr.y, rr.w - indent, rr.h);
        // The chip, the warning and the marks take their room at the right, before the count.
        let mut right = marks_width(ui, &look.marks);
        if let Some(e) = look.env {
            right += chip_width(ui, e.key(), Face::Tiny) + ui.px(GAP);
        }
        if look.warn {
            right += ui.px(ICON_SIZE + GAP);
        }
        header(
            c,
            ui,
            Rect::new(hr.x, hr.y, hr.w - right, hr.h),
            Header { label: &look.label, folded, count: look.count, ink, level: Level::Group, icon: look.icon, shared: look.shared },
        );
        let mut x = rr.right() - ui.px(PANE_PAD) - right + ui.px(GAP);
        x = draw_marks(c, ui, rr, x, &look.marks);
        if look.warn {
            icons::draw_in(c, ui, Icon::Warning, rr, x, t.error);
            x += ui.px(ICON_SIZE + GAP);
        }
        if let Some(e) = look.env {
            chip(c, ui, rr, x, e.key(), Face::Tiny, env_colors(t, e).tinted());
        }
    }
}
