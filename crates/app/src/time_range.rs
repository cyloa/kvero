//! The time range of a query tab on Azure Monitor Logs (PLAN-APPINSIGHTS section 3, "The time
//! range"), as the window offers it: the bar over the editor that shows it, the list the bar
//! opens (the presets, "set in query", "custom"), and the form where two times are typed. What a
//! range is and how it is read and written is `kvero_core::driver::TimeRange`'s; the tab keeps
//! its own ([`crate::tab::QueryTab::time_range`]), and the state sets it.

use std::time::SystemTime;

use kvero_core::driver::{AbsoluteRange, TimeRange, UtcTime};
use kvero_core::kql::InQuery;
use kvero_core::query_store::InText;
use kvero_engine::TabId;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Dir, Icon};
use kvero_ui::metrics::{BAR_FIELD_INSET, GAP, MARK_GAP, PANE_PAD, TEXT_INSET};
use kvero_ui::text::Face;
use kvero_ui::widgets::buttons::control_box;
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Ui, keycap, keycap_width};

use crate::connections::cap;
use crate::panel::{ModalReply, form_overlay};

/// The key that opens the list, as the bar names it.
pub const KEY: &str = "Ctrl+Shift+D";

/// What the bar says before its box.
const BAR_LABEL: &str = "Time range";

/// The bar's sizes, logical: the box's least width (so it does not jump between "Last hour" and
/// "Last 30 minutes"), its chevron and the chevron's room at its right.
const BOX_MIN_WIDTH: f32 = 150.0;
const CHEVRON: f32 = 9.0;
const CHEVRON_ROOM: f32 = 18.0;

/// The ranges the list offers, in its order: the presets, and the tab's own among them by its
/// length when it is another duration (a profile's `PT90M`), so the list always ticks what the
/// tab has. "Set in query" and "custom" follow them.
pub fn listed(current: TimeRange) -> Vec<TimeRange> {
    let mut ranges = TimeRange::PRESETS.to_vec();
    if let TimeRange::Last(d) = current
        && !ranges.contains(&current)
    {
        let at = ranges.iter().position(|r| matches!(r, TimeRange::Last(p) if *p > d)).unwrap_or(ranges.len());
        ranges.insert(at, current);
    }
    ranges
}

/// A range as a line of the list and the bar's box begin: "Last 24 hours", "Set in query", or
/// the two times.
pub fn title(r: &TimeRange) -> String {
    cap(&r.label())
}

/// `t` as it is typed into the form: `2026-12-02 10:00`, with the seconds only when it has
/// them.
pub fn typed(t: UtcTime) -> String {
    let iso = t.iso();
    let Some((date, time)) = iso.strip_suffix('Z').and_then(|s| s.split_once('T')) else { return iso };
    let time = time.strip_suffix(":00").filter(|hm| hm.len() == 5).unwrap_or(time);
    format!("{date} {time}")
}

/// What a button of the custom range form does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeButton {
    Cancel,
    /// Sets the range typed, once both times read and the end comes after the start.
    Set,
}

/// How a time is written, for the fields' placeholders and the messages under them.
const EXAMPLE: &str = "2026-12-02 10:00";

/// The form behind "Custom…": two times, UTC, that become the tab's range.
pub struct RangeForm {
    dialog: FormDialog<RangeButton>,
    /// The tab whose range it sets.
    pub tab: TabId,
    from: usize,
    to: usize,
}

impl RangeForm {
    /// The form for tab `tab` on `connection_name`, filled with `current` where it is two times,
    /// and otherwise with the times the range would be sent with at `now`, to the minute ("set
    /// in query" as the last day), so that it starts from what the tab shows.
    pub fn new(tab: TabId, connection_name: &str, current: TimeRange, now: SystemTime) -> RangeForm {
        let seed = match current {
            TimeRange::Between(r) => r,
            TimeRange::Last(_) | TimeRange::Query => {
                let end = UtcTime::from_system(now);
                let minute = UtcTime(end.0 - end.0.rem_euclid(60));
                let last = if current == TimeRange::Query { TimeRange::default() } else { current };
                let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(minute.0.max(0) as u64);
                last.absolute(at).unwrap_or(AbsoluteRange { start: minute, end: minute })
            }
        };
        let mut f = Form::new();
        f.set_columns(2);
        let from = f.add_text("From (UTC)", &typed(seed.start));
        let to = f.add_text("To (UTC)", &typed(seed.end));
        f.set_placeholder(from, EXAMPLE);
        f.set_placeholder(to, EXAMPLE);
        f.add_button("Cancel", ButtonKind::Normal, RangeButton::Cancel);
        f.add_button("Set", ButtonKind::Primary, RangeButton::Set);
        let message = format!(
            "The tab's queries are sent with these two times until another range is picked. Times are UTC, written as {EXAMPLE} or \
             2026-12-02T10:00:00Z; a date alone is its midnight, a time with an offset (+01:00) is turned into UTC."
        );
        let mut dialog = FormDialog::new("Custom time range", &message, f);
        dialog.subtitle = connection_name.to_string();
        dialog.keys = vec![("Enter".into(), "sets".into()), ("Esc".into(), "cancels".into())];
        RangeForm { dialog, tab, from, to }
    }

    /// Input; what the window does about it.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<RangeButton> {
        ModalReply::of_form(self.dialog.handle(ui, host, input), RangeButton::Cancel)
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.focused_button()
    }

    /// The label of the field with the keyboard, if a field has it.
    pub fn focused_field(&self) -> Option<&str> {
        self.dialog.form.focused_field().map(|i| self.dialog.form.label(i))
    }

    /// The two times as typed.
    pub fn times(&self) -> (String, String) {
        (self.dialog.form.value(self.from), self.dialog.form.value(self.to))
    }

    /// Puts `from` and `to` into the fields, as typing them would.
    pub fn set_times(&mut self, from: &str, to: &str) {
        self.dialog.form.set_value(self.from, from);
        self.dialog.form.set_value(self.to, to);
    }

    /// What is said under the two fields: why a time will not do.
    pub fn messages(&self) -> (Option<&str>, Option<&str>) {
        (self.dialog.form.message(self.from), self.dialog.form.message(self.to))
    }

    /// Gives the keyboard to the first time Set was refused for, to be typed again at once.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// The range typed; `None` when it will not do, and the fields say why: a time missing or
    /// not read, or an end that does not come after the start.
    pub fn check(&mut self) -> Option<AbsoluteRange> {
        let read = |s: String| match s.trim() {
            "" => Err("a time is needed".to_string()),
            t => UtcTime::parse_iso(t).ok_or(format!("not a time: write it as {EXAMPLE}, in UTC")),
        };
        let (from, to) = self.times();
        let (start, end) = (read(from), read(to));
        let (from_problem, mut to_problem) = (start.as_ref().err().cloned(), end.as_ref().err().cloned());
        let range = match (start, end) {
            (Ok(start), Ok(end)) if end > start => Some(AbsoluteRange { start, end }),
            (Ok(_), Ok(_)) => {
                to_problem = Some("the end must come after the start".to_string());
                None
            }
            _ => None,
        };
        self.dialog.form.set_message(self.from, from_problem.as_deref(), true);
        self.dialog.form.set_message(self.to, to_problem.as_deref(), true);
        range
    }
}

form_overlay!(RangeForm);

/// How the bar's box shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoxLook {
    /// The pointer is over it.
    pub hovered: bool,
    /// Its list hangs from it.
    pub open: bool,
    /// The range just changed by itself (an entry of the history set it): tinted for a moment,
    /// so the eye goes there.
    pub lit: bool,
}

/// Where the box with the range sits in `bar`: after the bar's label, as wide as `label` and
/// the chevron need, and at least [`BOX_MIN_WIDTH`].
pub fn box_rect(ui: &mut Ui, bar: Rect, label: &str) -> Rect {
    if bar.is_empty() {
        return Rect::default();
    }
    let x = bar.x + ui.px(PANE_PAD) + ui.text.measure(BAR_LABEL, Face::Small).ceil() as i32 + ui.px(GAP);
    let text_w = ui.text.measure(label, Face::Sans).ceil() as i32;
    let w = (text_w + ui.px(TEXT_INSET) + ui.px(CHEVRON_ROOM) + ui.px(TEXT_INSET)).max(ui.px(BOX_MIN_WIDTH));
    let w = w.min(bar.right() - ui.px(PANE_PAD) - x).max(0);
    let inset = ui.px(BAR_FIELD_INSET);
    Rect::new(x, bar.y + inset, w, (bar.h - 2 * inset).max(0))
}

/// What the bar over the editor says ([`bar_text`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarText {
    /// The box's label.
    pub label: String,
    /// Why the range is not, or not for every block, the one chosen.
    pub why: Option<String>,
    /// The label is read off the query, not picked: it is drawn muted.
    pub from_query: bool,
}

/// What the bar shows for a tab whose range is `chosen`, while the blocks of the text Run would
/// send filter on their own time as `filtered` says (if any does). A query that filters on its
/// own time runs "set in query" whatever the tab's range ([`kvero_core::driver::RangeAsk`]); the
/// bar says so, and the range chosen, which comes back once the filter is gone. Where only some
/// of the blocks do, the others go with the range chosen, and the bar says how many go without.
pub fn bar_text(chosen: TimeRange, filtered: Option<InQuery>) -> BarText {
    match filtered {
        Some(q) if q.every() => {
            BarText { label: title(&TimeRange::Query), why: Some(format!("the query filters on {} · chosen: {}", q.column, chosen.label())), from_query: true }
        }
        Some(q) => BarText {
            label: title(&chosen),
            why: Some(format!("{} of {} blocks filter on {} and go without this range", q.blocks, q.of, q.column)),
            from_query: false,
        },
        None => BarText { label: title(&chosen), why: None, from_query: false },
    }
}

/// What the bar shows over a statement that reads SQL Server's Query Store, whose range stands in
/// its text (PLAN-QUERY-STORE.md section 3): the one it has, or that it sets its times itself,
/// where there is nothing to pick.
pub fn store_bar_text(here: InText) -> BarText {
    match here {
        InText::Last(span) => BarText { label: span.label(), why: None, from_query: false },
        InText::Own => BarText { label: title(&TimeRange::Query), why: Some("its times are in its text".to_string()), from_query: true },
    }
}

/// The bar over the editor of a tab with a time range: "Time range", the box with the range as
/// chosen and a chevron, which opens the list, and at the right the key that opens it too.
/// `text.why`, when the query sets the range rather than the user ([`bar_text`]), follows the
/// box: the box's label is drawn muted where it is read off the query, not picked.
pub fn draw_bar(c: &mut Canvas, ui: &mut Ui, bar: Rect, boxed: Rect, text: &BarText, look: BoxLook) {
    let (label, why) = (text.label.as_str(), text.why.as_deref());
    let t = ui.theme;
    let was = c.narrow_clip(bar);
    c.fill(bar, t.chrome);
    c.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), t.line);
    let pad = ui.px(PANE_PAD);
    ui.text.draw(c, (bar.x + pad, ui.text_y(bar, Face::Small)), BAR_LABEL, Face::Small, t.fg_muted, (boxed.x - bar.x - pad).max(0));
    let (edge, fill) = match look {
        BoxLook { lit: true, .. } => (t.accent, t.accent_tint()),
        BoxLook { open: true, .. } => (t.accent, t.field),
        BoxLook { hovered: true, .. } => (t.line_strong, t.hover),
        _ => (t.line_strong, t.field),
    };
    control_box(c, ui, boxed, edge, fill);
    let inset = ui.px(TEXT_INSET);
    let room = boxed.w - 2 * inset - ui.px(CHEVRON_ROOM);
    let fg = if text.from_query { t.fg_muted } else { t.fg };
    ui.text.draw(c, (boxed.x + inset, ui.text_y(boxed, Face::Sans)), label, Face::Sans, fg, room.max(0));
    let at = Rect::new(boxed.right() - inset - ui.px(CHEVRON_ROOM) / 2, boxed.y, 0, boxed.h);
    icons::draw_sized(c, ui, Icon::Chevron(Dir::Down), at, CHEVRON, t.fg_muted);
    // The key, at the right, where there is room for it beside the box and the reason, which
    // goes first.
    let what = "picks";
    let ww = ui.text.measure(what, Face::Small).ceil() as i32;
    let kx = bar.right() - pad - ww - ui.px(MARK_GAP) - keycap_width(ui, KEY);
    let why_w = why.map_or(0, |w| ui.px(GAP) + ui.text.measure(w, Face::Small).ceil() as i32);
    let mut free = bar.right() - pad;
    if kx > boxed.right() + why_w + ui.px(GAP) {
        keycap(c, ui, bar, kx, KEY);
        ui.text.draw(c, (bar.right() - pad - ww, ui.text_y(bar, Face::Small)), what, Face::Small, t.fg_muted, ww + 1);
        free = kx - ui.px(GAP);
    }
    if let Some(why) = why {
        let x = boxed.right() + ui.px(GAP);
        ui.text.draw(c, (x, ui.text_y(bar, Face::Small)), why, Face::Small, t.fg_muted, (free - x).max(0));
    }
    c.set_clip(was);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn last(secs: u64) -> TimeRange {
        TimeRange::Last(Duration::from_secs(secs))
    }

    /// The list is the presets; a duration of the tab's that is none of them joins them in its
    /// place, and any other range adds nothing (it has its own line).
    #[test]
    fn the_list_holds_the_tabs_own_duration() {
        assert_eq!(listed(TimeRange::default()), TimeRange::PRESETS.to_vec());
        assert_eq!(listed(TimeRange::Query), TimeRange::PRESETS.to_vec());
        let ninety = last(90 * 60);
        let l = listed(ninety);
        assert_eq!(l.len(), TimeRange::PRESETS.len() + 1);
        assert_eq!(&l[..3], &[last(30 * 60), last(3600), ninety]);
        assert_eq!(*listed(last(90 * 86_400)).last().unwrap(), last(90 * 86_400));
        assert_eq!(title(&TimeRange::default()), "Last 24 hours");
        assert_eq!(title(&TimeRange::Query), "Set in query");
    }

    #[test]
    fn times_are_typed_without_needless_seconds() {
        let t = |s: &str| UtcTime::parse_iso(s).unwrap();
        assert_eq!(typed(t("2026-12-02T10:00:00Z")), "2026-12-02 10:00");
        assert_eq!(typed(t("2026-12-02T10:00:30Z")), "2026-12-02 10:00:30");
        for s in ["2026-12-02 10:00", "2026-12-02 10:00:30", "1999-01-31 23:59"] {
            assert_eq!(typed(t(s)), s, "reads back");
        }
    }
}
