//! Where everything sits in the window (PLAN section 5, "Layout"): the activity bar at the far
//! left (PLAN-AZURE-VIEW section 3), the sidebar beside it, the tab strip over the editor, the
//! results under the editor with their own strip of sub-tabs, and the status bar along the
//! bottom. The two dividers are [`Splitter`]s the user drags; their positions live in the
//! application state and are only read here. A folded sidebar gives the main area its room and
//! keeps its divider's position for when it comes back.

use kvero_ui::canvas::Rect;
use kvero_ui::metrics::{ACTIVITY_WIDTH, BAND, BAR_PAD, CHECKBOX_SIZE, GAP, PANE_PAD, PAUSED_BAND, RESULT_STRIP, SIDEBAR_WIDTH};
use kvero_ui::text::Face;
use kvero_ui::widgets::Ui;
use kvero_ui::widgets::splitter::{Split, Splitter};
use kvero_ui::widgets::statusbar::StatusBar;
use kvero_ui::widgets::tabs::Tabs;

use crate::results::ResultView;

/// The rects of one frame, in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    /// The activity bar at the far left, from the top to the status bar; empty when it does not
    /// show.
    pub activity: Rect,
    /// The sidebar and the divider's area (sidebar plus main, right of the activity bar and
    /// above the status bar).
    pub body: Rect,
    /// The sidebar; empty (at the body's left, as tall) while it is folded away.
    pub sidebar: Rect,
    /// Everything right of the sidebar.
    pub main: Rect,
    pub tabs: Rect,
    /// Under the tab strip: the editor and the results with the divider between them.
    pub content: Rect,
    pub editor: Rect,
    /// The results pane: the sub-tab strip, then the grid or the messages.
    pub results: Rect,
    pub result_tabs: Rect,
    pub result_body: Rect,
    /// Within the result body: the grid, the filter strip over it (empty when it does not
    /// show) and the cell viewer beside it (empty when closed). Without a grid, the grid's rect
    /// is the whole body and the others are empty. A chart shown alone takes the grid's place:
    /// its rect is the grid's then.
    pub grid: Rect,
    /// The chart's pane (its plot, and the selection strip or the empty state under it): the
    /// grid's place when it shows alone, the top of it over the grid in the split view; empty
    /// without a chart.
    pub chart: Rect,
    pub filter: Rect,
    /// The filter strip's button that ends the filter.
    pub filter_close: Rect,
    pub viewer: Rect,
    /// The band over the result body while a query runs (empty otherwise).
    pub band: Rect,
    /// The band along the grid's bottom edge while its result is paused (empty otherwise).
    pub paused: Rect,
    pub status: Rect,
    /// The strip over an MCP tab's editor while it holds a request to answer, and its switch
    /// (send the edited SQL back) with the switch's label; empty when it does not show.
    pub mcp_bar: Rect,
    pub mcp_switch: Rect,
    /// The bar over the editor of a tab with a time range (Azure Monitor Logs), and the box in
    /// it that opens the list of ranges; empty for the other engines. The box is placed as the
    /// frame is drawn, by its label ([`crate::time_range::box_rect`]).
    pub range_bar: Rect,
    pub range_box: Rect,
}

/// The sidebar divider: 256 logical pixels from the left, the sidebar at least 160 wide and the
/// main area at least 360.
pub fn side_splitter() -> Splitter {
    Splitter::new(Split::Columns, SIDEBAR_WIDTH, 160.0, 360.0)
}

/// The editor divider: the editor 236 logical pixels tall to start (20 grid rows show under it
/// in a 1280×800 window), each pane keeping at least 80.
pub fn editor_splitter() -> Splitter {
    Splitter::new(Split::Rows, 236.0, 80.0, 90.0)
}

/// The height of the results' sub-tab strip: 28 at the default font.
pub fn result_tabs_height(ui: &Ui) -> i32 {
    RESULT_STRIP.height(ui)
}

/// The chart split view's divider: the chart 300 logical pixels tall to start, the chart
/// keeping at least 140 and the grid 80.
pub fn chart_splitter() -> Splitter {
    Splitter::new(Split::Rows, 300.0, 140.0, 80.0)
}

/// What shares the result body with the grid, when a grid shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridPane {
    /// The cell viewer is open: it takes the right of the body.
    pub viewer: bool,
    /// The filter strip shows over the grid.
    pub filter: bool,
    /// The result is paused: a band along the grid's bottom says so.
    pub paused: bool,
    /// Whether the result shows as a chart, alone or over its grid.
    pub chart: ChartPane,
}

/// How a result's chart shows (Grid, Chart and Split in the result strip).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChartPane {
    /// The grid alone.
    #[default]
    None,
    /// The chart in the grid's place.
    Alone,
    /// The chart above, the grid below, a divider between them.
    Split,
}

/// What the column right of the sidebar holds under the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Body {
    /// Something ran in the tab: the results show. Before that the editor has the whole column.
    pub results: bool,
    /// A query runs: a band over the result body says so.
    pub running: bool,
    /// The grid that shows, if one does.
    pub grid: Option<GridPane>,
    /// An MCP tab's editor holds a request to answer: a strip over it says so.
    pub mcp_bar: bool,
    /// The tab's queries are sent with a time range: a bar over the editor shows it.
    pub range_bar: bool,
    /// The results pane is maximized: it takes the editor's room too, and the bars over the
    /// editor go with it.
    pub maximized: bool,
}

impl Default for Body {
    fn default() -> Body {
        Body { results: true, running: false, grid: None, mcp_bar: false, range_bar: false, maximized: false }
    }
}

/// The left of the window: whether the activity bar shows and whether the sidebar is folded
/// away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Side {
    pub bar: bool,
    pub folded: bool,
}

/// The label of the switch on the MCP strip.
pub const SEND_BACK: &str = "Send the edited SQL back";

/// Lays the window out, its left as `left` says and the column under the tabs as `body` says.
/// The splitters learn their rects here, as they do when drawn; with the sidebar folded the
/// sidebar's divider has none, with no results (or maximized results) the editor's has none,
/// and the chart's has one only in the split view.
#[allow(clippy::too_many_arguments)]
pub fn compute(w: i32, h: i32, ui: &mut Ui, left: Side, side: &mut Splitter, editor: &mut Splitter, chart: &mut Splitter, body: Body) -> Layout {
    let window = Rect::new(0, 0, w.max(0), h.max(0));
    let sh = StatusBar::height(ui).min(window.h);
    let status = Rect::new(0, window.h - sh, window.w, sh);
    let bw = if left.bar { ui.px(ACTIVITY_WIDTH).min(window.w) } else { 0 };
    let activity = if left.bar { Rect::new(0, 0, bw, window.h - sh) } else { Rect::default() };
    let whole = Rect::new(bw, 0, window.w - bw, window.h - sh);
    let (sidebar, main) = if left.folded {
        side.layout(Rect::default(), ui.scale);
        (Rect::new(whole.x, whole.y, 0, whole.h), whole)
    } else {
        side.layout(whole, ui.scale)
    };
    let th = Tabs::height(ui).min(main.h);
    let tabs = Rect::new(main.x, main.y, main.w, th);
    let content = Rect::new(main.x, main.y + th, main.w, (main.h - th).max(0));
    let maximized = body.results && body.maximized;
    let (mut editor_r, results) = match (body.results, maximized) {
        (true, false) => editor.layout(content, ui.scale),
        (true, true) => {
            editor.layout(Rect::default(), ui.scale);
            (Rect::default(), content)
        }
        (false, _) => (content, Rect::default()),
    };
    let (mut mcp_bar, mut mcp_switch) = (Rect::default(), Rect::default());
    if body.mcp_bar && !maximized {
        (mcp_bar, mcp_switch) = mcp_strip(ui, editor_r);
        editor_r = Rect::new(editor_r.x, editor_r.y + mcp_bar.h, editor_r.w, editor_r.h - mcp_bar.h);
    }
    let mut range_bar = Rect::default();
    if body.range_bar && !maximized {
        // As tall as the MCP strip: a bar of one line with a box in it.
        let h = (ui.line_h(Face::Sans) + ui.px(BAR_PAD)).min(editor_r.h);
        range_bar = Rect::new(editor_r.x, editor_r.y, editor_r.w, h);
        editor_r = Rect::new(editor_r.x, editor_r.y + h, editor_r.w, editor_r.h - h);
    }
    if !body.results {
        editor.layout(Rect::default(), ui.scale);
        chart.layout(Rect::default(), ui.scale);
        return Layout {
            window,
            activity,
            body: whole,
            sidebar,
            main,
            tabs,
            content,
            editor: editor_r,
            status,
            mcp_bar,
            mcp_switch,
            range_bar,
            ..Layout::default()
        };
    }
    let rth = result_tabs_height(ui).min(results.h);
    let result_tabs = Rect::new(results.x, results.y, results.w, rth);
    let mut result_body = Rect::new(results.x, results.y + rth, results.w, (results.h - rth).max(0));
    let mut band = Rect::default();
    if body.running {
        let h = BAND.height(ui).min(result_body.h);
        band = Rect::new(result_body.x, result_body.y, result_body.w, h);
        result_body = Rect::new(result_body.x, result_body.y + h, result_body.w, result_body.h - h);
    }
    let (mut grid_r, mut filter, mut viewer, mut paused) = (result_body, Rect::default(), Rect::default(), Rect::default());
    let mut filter_close = Rect::default();
    if let Some(g) = body.grid {
        if g.viewer {
            (grid_r, viewer) = split_viewer(grid_r, ui.scale);
        }
        if g.filter {
            let h = ResultView::filter_bar_height(ui).min(grid_r.h);
            filter = Rect::new(grid_r.x, grid_r.y, grid_r.w, h);
            filter_close = ResultView::filter_close(ui, filter);
            grid_r = Rect::new(grid_r.x, grid_r.y + h, grid_r.w, grid_r.h - h);
        }
        if g.paused {
            let h = PAUSED_BAND.height(ui).min(grid_r.h);
            paused = Rect::new(grid_r.x, grid_r.bottom() - h, grid_r.w, h);
            grid_r = Rect::new(grid_r.x, grid_r.y, grid_r.w, grid_r.h - h);
        }
    }
    let mut chart_r = Rect::default();
    match body.grid.map(|g| g.chart).unwrap_or_default() {
        ChartPane::None => {
            chart.layout(Rect::default(), ui.scale);
        }
        ChartPane::Alone => {
            chart.layout(Rect::default(), ui.scale);
            chart_r = grid_r;
        }
        ChartPane::Split => (chart_r, grid_r) = chart.layout(grid_r, ui.scale),
    }
    Layout {
        window,
        activity,
        body: whole,
        sidebar,
        main,
        tabs,
        content,
        editor: editor_r,
        results,
        result_tabs,
        result_body,
        grid: grid_r,
        chart: chart_r,
        filter,
        filter_close,
        viewer,
        band,
        paused,
        status,
        mcp_bar,
        mcp_switch,
        range_bar,
        range_box: Rect::default(),
    }
}

/// The MCP strip at the top of the editor's rect `r`, and its switch with the switch's label at
/// its right end: a click there toggles it.
fn mcp_strip(ui: &mut Ui, r: Rect) -> (Rect, Rect) {
    let h = (ui.line_h(Face::Sans) + ui.px(BAR_PAD)).min(r.h);
    let bar = Rect::new(r.x, r.y, r.w, h);
    let lw = ui.text.measure(SEND_BACK, Face::Sans).ceil() as i32;
    let x = bar.right() - ui.px(PANE_PAD) - lw - ui.px(GAP) - ui.px(CHECKBOX_SIZE);
    (bar, Rect::new(x, bar.y, bar.right() - x, h))
}

/// Splits the result body for the cell viewer: the grid at the left, the viewer at the right
/// (two fifths of the width, at least 260 and at most 640 logical pixels, the grid keeping 200).
pub fn split_viewer(body: Rect, scale: f32) -> (Rect, Rect) {
    let px = |v: f32| (v * scale).round() as i32;
    let w = ((body.w as f32 * 0.4) as i32).clamp(px(260.0), px(640.0)).min((body.w - px(200.0)).max(0));
    (Rect::new(body.x, body.y, body.w - w, body.h), Rect::new(body.right() - w, body.y, w, body.h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    use std::time::Instant;

    /// The left as the app starts: the activity bar, the sidebar beside it.
    const BAR: Side = Side { bar: true, folded: false };

    /// The panes tile the window without gaps or overlap, at scale 1 and 2, and the minimums
    /// hold in a small window.
    #[test]
    fn panes_tile_the_window() {
        for scale in [1.0f32, 2.0] {
            let Some(mut text) = Text::for_test(14.0 * scale) else { return };
            let theme = Theme::default();
            let mut ui = Ui { text: &mut text, theme: &theme, scale, now: Instant::now(), glide: true };
            let (w, h) = ((1280.0 * scale) as i32, (800.0 * scale) as i32);
            let (mut a, mut b, mut c) = (side_splitter(), editor_splitter(), chart_splitter());
            let l = compute(w, h, &mut ui, BAR, &mut a, &mut b, &mut c, Body::default());
            assert_eq!(l.status.bottom(), h);
            assert_eq!(l.body.bottom(), l.status.y);
            assert_eq!((l.activity.x, l.activity.y, l.activity.w), (0, 0, (40.0 * scale) as i32));
            assert_eq!((l.activity.bottom(), l.activity.right()), (l.status.y, l.sidebar.x));
            assert_eq!(l.body.x, l.sidebar.x);
            assert_eq!(l.sidebar.right() + 1, l.main.x, "one pixel for the divider");
            assert_eq!(l.main.right(), w);
            assert_eq!(l.tabs.bottom(), l.editor.y);
            assert_eq!(l.editor.bottom() + 1, l.results.y);
            assert_eq!(l.results.bottom(), l.status.y);
            assert_eq!(l.result_tabs.bottom(), l.result_body.y);
            assert_eq!(l.sidebar.w, (256.0 * scale) as i32);
            // Small: the main area keeps its minimum, the sidebar gives way.
            let l = compute((600.0 * scale) as i32, (400.0 * scale) as i32, &mut ui, BAR, &mut a, &mut b, &mut c, Body::default());
            assert!(l.main.w >= (360.0 * scale) as i32 - 1, "{l:?}");
            assert!(l.results.h >= (90.0 * scale) as i32 - 1, "{l:?}");
        }
    }

    /// Folded away, the sidebar gives the main area all of its room and its divider has no
    /// line to grab; its position stays, and unfolded it comes back as wide as it was. Without
    /// the activity bar the sidebar starts at the window's left.
    #[test]
    fn the_sidebar_folds_away_and_comes_back() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let (mut a, mut b, mut c) = (side_splitter(), editor_splitter(), chart_splitter());
        a.pos = 300.0;
        let folded = Side { bar: true, folded: true };
        let l = compute(1280, 800, &mut ui, folded, &mut a, &mut b, &mut c, Body::default());
        assert_eq!((l.sidebar.w, l.sidebar.x, l.main.x, l.main.right()), (0, 40, 40, 1280));
        assert_eq!(l.tabs.x, 40);
        assert_eq!(a.line().h, 0, "no divider to grab");
        assert_eq!(a.pos, 300.0);
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body::default());
        assert_eq!((l.sidebar.x, l.sidebar.w, l.main.x), (40, 300, 341));
        let l = compute(1280, 800, &mut ui, Side::default(), &mut a, &mut b, &mut c, Body::default());
        assert!(l.activity.is_empty());
        assert_eq!((l.sidebar.x, l.sidebar.w, l.main.x), (0, 300, 301));
        let l = compute(1280, 800, &mut ui, Side { bar: false, folded: true }, &mut a, &mut b, &mut c, Body::default());
        assert_eq!((l.main.x, l.main.w), (0, 1280));
    }

    /// With a grid, the result body holds the grid, the filter strip over it and the viewer
    /// beside both; without one, the grid's rect is the whole body.
    #[test]
    fn the_result_body_splits() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let (mut a, mut b, mut c) = (side_splitter(), editor_splitter(), chart_splitter());
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body::default());
        assert_eq!(l.grid, l.result_body);
        assert!(l.filter.is_empty() && l.viewer.is_empty());
        let l = compute(
            1280,
            800,
            &mut ui,
            BAR,
            &mut a,
            &mut b,
            &mut c,
            Body { grid: Some(GridPane { viewer: true, filter: true, ..GridPane::default() }), ..Body::default() },
        );
        let body = l.result_body;
        assert_eq!((l.viewer.right(), l.viewer.y, l.viewer.h), (body.right(), body.y, body.h));
        assert_eq!((l.filter.x, l.filter.y, l.filter.right()), (body.x, body.y, l.viewer.x));
        assert_eq!((l.grid.y, l.grid.bottom(), l.grid.right()), (l.filter.bottom(), body.bottom(), l.viewer.x));
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { grid: Some(GridPane::default()), ..Body::default() });
        assert_eq!(l.grid, l.result_body);
        // A running query's band over the body, a paused result's along the grid's bottom.
        let l = compute(
            1280,
            800,
            &mut ui,
            BAR,
            &mut a,
            &mut b,
            &mut c,
            Body { running: true, grid: Some(GridPane { paused: true, ..GridPane::default() }), ..Body::default() },
        );
        assert_eq!((l.band.y, l.band.bottom()), (l.result_tabs.bottom(), l.result_body.y));
        assert_eq!((l.paused.y, l.paused.bottom()), (l.grid.bottom(), l.result_body.bottom()));
        // Before anything ran the editor has the whole column.
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { results: false, ..Body::default() });
        assert_eq!(l.editor, l.content);
        assert!(l.results.is_empty() && l.result_tabs.is_empty());
        assert_eq!(l.grid, l.result_body);
        // An MCP tab answering a request: its strip over the editor, the switch at its right end.
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { mcp_bar: true, ..Body::default() });
        assert_eq!((l.mcp_bar.y, l.mcp_bar.bottom(), l.mcp_bar.x), (l.tabs.bottom(), l.editor.y, l.editor.x));
        assert_eq!((l.mcp_switch.right(), l.mcp_switch.y, l.mcp_switch.h), (l.mcp_bar.right(), l.mcp_bar.y, l.mcp_bar.h));
        // A tab with a time range: its bar over the editor, under the MCP strip when both show.
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { range_bar: true, ..Body::default() });
        assert_eq!((l.range_bar.y, l.range_bar.bottom(), l.range_bar.x, l.range_bar.w), (l.tabs.bottom(), l.editor.y, l.editor.x, l.editor.w));
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { mcp_bar: true, range_bar: true, ..Body::default() });
        assert_eq!((l.mcp_bar.bottom(), l.range_bar.bottom()), (l.range_bar.y, l.editor.y));
        assert!(compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body::default()).range_bar.is_empty());
    }

    /// A chart alone takes the grid's place; split, it is over the grid with the divider
    /// between them, the filter strip over both and the viewer beside both. Maximized, the
    /// results take the editor's room and its bars.
    #[test]
    fn the_chart_splits_the_grid_and_the_results_maximize() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let (mut a, mut b, mut c) = (side_splitter(), editor_splitter(), chart_splitter());
        let pane = |chart| Body { grid: Some(GridPane { chart, ..GridPane::default() }), ..Body::default() };
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, pane(ChartPane::None));
        assert!(l.chart.is_empty());
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, pane(ChartPane::Alone));
        assert_eq!((l.chart, l.grid), (l.result_body, l.result_body));
        let split = Body { grid: Some(GridPane { chart: ChartPane::Split, filter: true, viewer: true, ..GridPane::default() }), ..Body::default() };
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, split);
        assert_eq!((l.chart.y, l.chart.x, l.chart.right()), (l.filter.bottom(), l.result_body.x, l.viewer.x));
        assert_eq!((l.chart.h, l.chart.bottom() + 1), (300, l.grid.y), "the chart's height, then the divider's pixel");
        assert_eq!((l.grid.bottom(), l.grid.right()), (l.result_body.bottom(), l.viewer.x));
        assert_eq!(c.line(), Rect::new(l.chart.x, l.chart.bottom(), l.chart.w, 1));
        // Back to the grid alone: the divider has no rect to be grabbed in.
        compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, pane(ChartPane::None));
        assert_eq!(c.line().w, 0);

        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { maximized: true, range_bar: true, mcp_bar: true, ..Body::default() });
        assert!(l.editor.is_empty() && l.range_bar.is_empty() && l.mcp_bar.is_empty());
        assert_eq!(l.results, l.content);
        assert_eq!(b.line().w, 0, "no editor divider to grab");
        // Maximized means nothing before anything ran: the editor has the column.
        let l = compute(1280, 800, &mut ui, BAR, &mut a, &mut b, &mut c, Body { maximized: true, results: false, ..Body::default() });
        assert_eq!(l.editor, l.content);
    }
}
