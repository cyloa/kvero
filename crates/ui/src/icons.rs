//! Icons: every mark the widgets draw that is not text. No font and no image: each icon is
//! data, drawn here at the scale and size it is drawn at, so it stays sharp at any scale.
//!
//! There are two kinds ([`Drawing`]):
//! - **The sheet:** a few shapes each on a 12×12 grid, from the design's icon sheet (fills,
//!   one-pixel rings, lines and small polygons), and the sort triangle. Coordinates are pixels
//!   from the icon's top left at 1×; a ring and a line sit on pixel centres, as the sheet draws
//!   them. They are rasterised once per size and cached, and drawn on whole pixels.
//! - **Marks:** the stroked ×, pluses, check mark and chevrons, as the canvas draws lines,
//!   around a centre that need not be on a pixel. Their lines are [`STROKE`] wide, as is the ×
//!   cut out of the error disc.
//!
//! Icons carry shape, not hue: they take the colour of the text beside them (`fg_muted`, `fg`
//! on a selected row in the focused pane). Red, yellow, green and cyan already mean the
//! environments, and the syntax colours take the rest. The one exception is [`Icon::Error`], a
//! disc in the error colour with the × cut out.

use crate::canvas::{Canvas, Rect};
use crate::metrics::{FOLD_CHEVRON, ICON_SIZE};
use crate::theme::Theme;
use crate::widgets::Ui;

/// Which way a chevron or the sort triangle points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// The icons there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    /// A table: a header bar, one column divider, one row line.
    Table,
    /// A view: a table in front of the sheet it is derived from.
    View,
    /// An index: three bars, longest to shortest, sorted.
    Index,
    /// A stored procedure: a run button in a rounded frame.
    Procedure,
    /// A function: parentheses around a value, a call.
    Function,
    /// A trigger: a bolt that fires on an event.
    Trigger,
    /// A primary key: a ring, a shaft and two teeth.
    Key,
    /// Bound to a tab: a tab on its baseline, on connection rows.
    Tab,
    /// Open in this tab: a return arrow, the Enter key.
    OpenHere,
    /// Open in a new tab, on a connection row: the tab bar's plus, drawn larger.
    NewTab,
    /// An error: a disc in the error colour, a × cut out.
    Error,
    /// A column with its header, in completion.
    Column,
    /// The × of a close button, a failed step and the filter strip's end.
    Close,
    /// The tab bar's new tab: a stroked plus.
    Plus,
    /// A check mark: a ticked checkbox, a menu's checked item, a passed step.
    Check,
    /// A chevron: a fold (right while shut, down while open), a choice box, a pager, the find
    /// bar's steps.
    Chevron(Dir),
    /// A sorted grid column's triangle: up for ascending, down for descending.
    Sort(Dir),
    /// The kinds of chart, as the result strip's kind pill and its menu show them: a line over
    /// time with a dip, a line over numbers, a filled area, columns, bars across, dots, and a
    /// pie cut into two wedges.
    ChartTime,
    ChartLine,
    ChartArea,
    ChartColumn,
    ChartBar,
    ChartScatter,
    ChartPie,
    /// Copy the chart as a picture: a frame with hills and a sun.
    Picture,
    /// Maximize a pane: the four corners of a frame.
    Maximize,
    /// More: three dots in a row, a menu of what does not fit.
    More,
    /// A pinned tab: a push pin, its head on top and its point down.
    Pin,
    /// The Connections view of the activity bar: a database's cylinder with a band.
    Database,
    /// The Azure view of the activity bar: a plain cloud's outline, not any vendor's logo.
    Cloud,
    /// An App Insights resource in the Azure view: a pulse, the telemetry it holds.
    Telemetry,
    /// A Log Analytics workspace: a sheet of log lines.
    Workspace,
    /// A SQL server or managed instance: two stacked units with a light each.
    Server,
    /// A resource group: a folder.
    Folder,
    /// Refresh: an open ring with an arrowhead at its end.
    Refresh,
    /// The Azure view's filter: a funnel.
    Filter,
    /// A paused database: two bars.
    Paused,
    /// A server reached only from its own network: a padlock.
    Lock,
    /// A subscription delegated to the tenant it is listed in (Azure Lighthouse): an arrow
    /// leaving a bar.
    Delegated,
    /// Something needs a look (a listing that failed, a store that stopped recording): a
    /// triangle with an exclamation mark. Not the error's disc, whose × reads as a button that
    /// removes the row.
    Warning,
    /// Stop what runs: a square.
    Stop,
    /// The overview of every key, in the activity bar: a keyboard, its keys and the space bar.
    Keyboard,
    /// The settings, in the activity bar: a gear.
    Gear,
}

/// How an icon is drawn.
enum Drawing {
    /// Shapes of the sheet in the icon's colour, then those cut out of them in the colour for
    /// text on the error colour.
    Sheet(&'static [Shape], &'static [Shape]),
    /// Lines this wide (logical pixels, whatever the icon's size) between points given in parts
    /// of the icon's size from its centre, drawn in order.
    Strokes(f32, &'static [Segment]),
}

/// A line from one point to another.
type Segment = ((f32, f32), (f32, f32));

/// The line icons' stroke: the ×, the pluses, the check mark, the chevrons and the error's ×,
/// 1.3 wide, as the design's tokens give one stroke for them all.
const STROKE: f32 = 1.3;

/// A plus's two strokes, across and down.
const PLUS: [Segment; 2] = [((-0.5, 0.0), (0.5, 0.0)), ((0.0, -0.5), (0.0, 0.5))];

/// A chevron's two strokes from `a` through `b` to `c`.
const fn chevron(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> [Segment; 2] {
    [(a, b), (b, c)]
}

const CHEVRON_LEFT: [Segment; 2] = chevron((0.25, -0.5), (-0.25, 0.0), (0.25, 0.5));
const CHEVRON_RIGHT: [Segment; 2] = chevron((-0.25, -0.5), (0.25, 0.0), (-0.25, 0.5));
const CHEVRON_UP: [Segment; 2] = chevron((-0.5, 0.25), (0.0, -0.25), (0.5, 0.25));
const CHEVRON_DOWN: [Segment; 2] = chevron((-0.5, -0.25), (0.0, 0.25), (0.5, -0.25));
/// The check mark, designed 8 across: its short stroke down to the corner, the long one up.
const CHECK: [Segment; 2] = chevron((-3.5 / 8.0, 0.2 / 8.0), (-1.0 / 8.0, 2.7 / 8.0), (3.7 / 8.0, -2.8 / 8.0));

/// One shape of an icon, in the 12×12 grid.
#[derive(Clone, Copy)]
enum Shape {
    /// A filled rectangle: x, y, width, height.
    Rect(f32, f32, f32, f32),
    /// A one-pixel ring around the box x, y, width, height with corners of the radius, its line
    /// on the pixel centres just inside the box.
    Ring(f32, f32, f32, f32, f32),
    /// A line from one point to another, this wide, with square ends.
    Line(f32, f32, f32, f32, f32),
    /// A filled polygon, convex or not.
    Poly(&'static [(f32, f32)]),
    /// A filled disc: centre and radius.
    Disc(f32, f32, f32),
    /// A one-pixel line along an ellipse: centre, the two radii, and the part drawn, from one
    /// angle to the other in degrees, clockwise from the right as the grid's y grows downward
    /// (0 to 360 is the whole of it, 0 to 180 its lower half). The angle is the ellipse's own
    /// (its point at `t` is `cx + rx cos t, cy + ry sin t`); an end past 360 wraps.
    Arc(f32, f32, f32, f32, f32, f32),
}

use Shape::{Arc, Disc, Line, Poly, Rect as Fill, Ring};

impl Icon {
    /// The size the icon is drawn at unless its caller says otherwise, logical pixels across.
    pub fn size(self) -> f32 {
        match self {
            Icon::Close => 5.0,
            Icon::Plus | Icon::Check | Icon::Sort(_) => 8.0,
            Icon::NewTab => 10.0,
            Icon::Chevron(_) => FOLD_CHEVRON,
            _ => ICON_SIZE,
        }
    }

    fn drawing(self) -> Drawing {
        match self {
            Icon::Close => Drawing::Strokes(STROKE, &[((-0.5, -0.5), (0.5, 0.5)), ((-0.5, 0.5), (0.5, -0.5))]),
            Icon::Plus | Icon::NewTab => Drawing::Strokes(STROKE, &PLUS),
            Icon::Check => Drawing::Strokes(STROKE, &CHECK),
            Icon::Chevron(Dir::Left) => Drawing::Strokes(STROKE, &CHEVRON_LEFT),
            Icon::Chevron(Dir::Right) => Drawing::Strokes(STROKE, &CHEVRON_RIGHT),
            Icon::Chevron(Dir::Up) => Drawing::Strokes(STROKE, &CHEVRON_UP),
            Icon::Chevron(Dir::Down) => Drawing::Strokes(STROKE, &CHEVRON_DOWN),
            sheet => Drawing::Sheet(sheet.shapes(), sheet.cut()),
        }
    }

    /// The shapes of a sheet icon drawn in the icon's colour.
    fn shapes(self) -> &'static [Shape] {
        match self {
            Icon::Table => &[Ring(0.0, 1.0, 12.0, 10.0, 1.0), Fill(0.0, 1.0, 12.0, 3.0), Fill(5.0, 4.0, 1.0, 7.0), Fill(0.0, 7.0, 12.0, 1.0)],
            Icon::View => &[
                Ring(0.0, 3.0, 9.0, 9.0, 1.0),
                Fill(0.0, 3.0, 9.0, 3.0),
                Fill(3.0, 0.0, 9.0, 1.0),
                Fill(11.0, 0.0, 1.0, 9.0),
                Fill(3.0, 0.0, 1.0, 3.0),
                Fill(9.0, 8.0, 3.0, 1.0),
            ],
            Icon::Index => &[Fill(0.0, 1.0, 12.0, 2.0), Fill(0.0, 5.0, 8.0, 2.0), Fill(0.0, 9.0, 4.0, 2.0)],
            Icon::Procedure => &[Ring(0.0, 0.0, 12.0, 12.0, 2.0), Poly(&[(4.0, 3.0), (9.0, 6.0), (4.0, 9.0)])],
            Icon::Function => &[
                Line(5.5, 1.5, 3.5, 3.5, 1.0),
                Line(3.5, 3.5, 3.5, 8.5, 1.0),
                Line(3.5, 8.5, 5.5, 10.5, 1.0),
                Line(6.5, 1.5, 8.5, 3.5, 1.0),
                Line(8.5, 3.5, 8.5, 8.5, 1.0),
                Line(8.5, 8.5, 6.5, 10.5, 1.0),
                Fill(5.0, 5.0, 2.0, 2.0),
            ],
            Icon::Trigger => &[Poly(&[(7.0, 0.0), (2.0, 7.0), (6.0, 7.0), (5.0, 12.0), (10.0, 5.0), (6.0, 5.0), (8.0, 0.0)])],
            Icon::Key => &[Ring(0.0, 3.0, 6.0, 6.0, 3.0), Fill(6.0, 5.0, 6.0, 1.0), Fill(9.0, 6.0, 1.0, 2.0), Fill(11.0, 6.0, 1.0, 3.0)],
            Icon::Tab => &[Fill(2.0, 2.0, 8.0, 2.0), Fill(2.0, 4.0, 1.0, 6.0), Fill(9.0, 4.0, 1.0, 6.0), Fill(0.0, 10.0, 12.0, 1.0)],
            Icon::OpenHere => &[Fill(10.0, 2.0, 1.0, 6.0), Fill(4.0, 7.0, 7.0, 1.0), Poly(&[(0.0, 7.5), (4.0, 4.0), (4.0, 11.0)])],
            Icon::Error => &[Disc(6.0, 6.0, 6.0)],
            Icon::Column => &[Ring(2.0, 0.0, 8.0, 12.0, 1.0), Fill(2.0, 0.0, 8.0, 3.0)],
            // The sort triangles are drawn 8 across (their size), where the grid's 12 is 8
            // pixels at 1×: 8 wide and 5 high. The flat side and the point are a hundredth off
            // 2.25 and 9.75, where samples fall at 1.25×: a sample on an edge counts for the
            // triangle pointing one way and not for the other, which would gain a quarter row.
            // At 2.24, no sample comes within a hundredth of an edge at 1×, 1.25×, 1.5× or 2×.
            Icon::Sort(Dir::Down) => &[Poly(&[(0.0, 2.24), (12.0, 2.24), (6.0, 9.76)])],
            Icon::Sort(_) => &[Poly(&[(0.0, 9.76), (12.0, 9.76), (6.0, 2.24)])],
            Icon::ChartTime => &[
                Line(0.9, 9.6, 3.4, 5.2, 1.2),
                Line(3.4, 5.2, 6.0, 7.0, 1.2),
                Line(6.0, 7.0, 8.6, 2.6, 1.2),
                Line(8.6, 2.6, 11.1, 4.3, 1.2),
                Fill(0.0, 11.0, 12.0, 1.0),
            ],
            Icon::ChartLine => &[Line(0.9, 8.6, 4.3, 4.3, 1.2), Line(4.3, 4.3, 7.7, 6.9, 1.2), Line(7.7, 6.9, 11.1, 2.6, 1.2)],
            Icon::ChartArea => &[Poly(&[(0.0, 12.0), (0.0, 7.5), (4.3, 4.3), (7.7, 6.4), (12.0, 2.2), (12.0, 12.0)])],
            Icon::ChartColumn => &[Fill(1.0, 5.0, 2.0, 7.0), Fill(4.0, 1.0, 2.0, 11.0), Fill(7.0, 6.0, 2.0, 6.0), Fill(10.0, 3.0, 2.0, 9.0)],
            Icon::ChartBar => &[Fill(0.0, 1.0, 7.0, 2.0), Fill(0.0, 4.0, 11.0, 2.0), Fill(0.0, 7.0, 5.0, 2.0), Fill(0.0, 10.0, 9.0, 2.0)],
            Icon::ChartScatter => &[Disc(2.5, 8.5, 1.4), Disc(5.0, 4.5, 1.4), Disc(7.5, 7.0, 1.4), Disc(9.8, 2.5, 1.4), Disc(4.2, 10.6, 1.4)],
            Icon::ChartPie => &[Ring(0.0, 0.0, 12.0, 12.0, 6.0), Poly(&[(6.0, 6.0), (6.0, 0.0), (9.5, 1.2), (11.6, 4.0), (11.6, 8.2)])],
            Icon::Picture => &[
                Ring(0.0, 1.0, 12.0, 10.0, 1.5),
                Line(2.0, 9.0, 4.8, 5.6, 1.0),
                Line(4.8, 5.6, 7.0, 8.0, 1.0),
                Line(7.0, 8.0, 8.6, 6.4, 1.0),
                Line(8.6, 6.4, 10.2, 8.4, 1.0),
                Disc(8.6, 3.9, 1.0),
            ],
            Icon::Maximize => &[
                Fill(0.0, 0.0, 4.0, 1.0),
                Fill(0.0, 0.0, 1.0, 4.0),
                Fill(8.0, 0.0, 4.0, 1.0),
                Fill(11.0, 0.0, 1.0, 4.0),
                Fill(0.0, 11.0, 4.0, 1.0),
                Fill(0.0, 8.0, 1.0, 4.0),
                Fill(8.0, 11.0, 4.0, 1.0),
                Fill(11.0, 8.0, 1.0, 4.0),
            ],
            Icon::More => &[Disc(2.0, 6.0, 1.2), Disc(6.0, 6.0, 1.2), Disc(10.0, 6.0, 1.2)],
            Icon::Pin => &[Fill(3.0, 0.0, 6.0, 2.0), Fill(4.0, 2.0, 4.0, 4.0), Fill(2.0, 6.0, 8.0, 2.0), Fill(5.5, 8.0, 1.0, 4.0)],
            Icon::Database => &[
                Arc(6.0, 2.5, 4.5, 1.8, 0.0, 360.0),
                Line(1.5, 2.5, 1.5, 9.5, 1.0),
                Line(10.5, 2.5, 10.5, 9.5, 1.0),
                Arc(6.0, 6.0, 4.5, 1.8, 0.0, 180.0),
                Arc(6.0, 9.5, 4.5, 1.8, 0.0, 180.0),
            ],
            // Three bumps over a flat bottom, each arc ending where the next one begins.
            Icon::Cloud => &[
                Line(3.2, 10.0, 9.0, 10.0, 1.0),
                Arc(3.2, 7.6, 2.4, 2.4, 90.0, 273.0),
                Arc(6.4, 5.6, 3.1, 3.1, 187.0, 357.0),
                Arc(9.0, 7.7, 2.3, 2.3, 282.0, 450.0),
            ],
            Icon::Telemetry => &[
                Line(0.5, 6.5, 3.0, 6.5, 1.0),
                Line(3.0, 6.5, 4.6, 2.0, 1.0),
                Line(4.6, 2.0, 7.2, 10.5, 1.0),
                Line(7.2, 10.5, 8.8, 5.0, 1.0),
                Line(8.8, 5.0, 9.6, 6.5, 1.0),
                Line(9.6, 6.5, 11.5, 6.5, 1.0),
            ],
            Icon::Workspace => &[Ring(1.0, 0.0, 10.0, 12.0, 1.5), Fill(3.0, 3.0, 6.0, 1.0), Fill(3.0, 5.5, 6.0, 1.0), Fill(3.0, 8.0, 4.0, 1.0)],
            Icon::Server => &[Ring(0.0, 0.5, 12.0, 5.0, 1.5), Ring(0.0, 6.5, 12.0, 5.0, 1.5), Disc(3.0, 3.0, 0.9), Disc(3.0, 9.0, 0.9)],
            Icon::Folder => &[Ring(0.0, 3.0, 12.0, 8.5, 1.5), Fill(0.5, 1.5, 5.0, 1.5), Fill(0.5, 1.5, 1.0, 2.0), Fill(5.0, 2.5, 1.5, 1.0)],
            Icon::Refresh => &[Arc(6.0, 6.0, 4.5, 4.5, 330.0, 630.0), Poly(&[(7.5, 0.0), (11.8, 1.8), (8.2, 4.6)])],
            Icon::Filter => &[Poly(&[(0.0, 1.0), (12.0, 1.0), (7.5, 6.5), (7.5, 11.5), (4.5, 10.0), (4.5, 6.5)])],
            Icon::Paused => &[Fill(2.5, 1.0, 2.5, 10.0), Fill(7.0, 1.0, 2.5, 10.0)],
            Icon::Lock => &[Arc(6.0, 5.0, 3.0, 3.5, 180.0, 360.0), Ring(1.5, 5.5, 9.0, 6.5, 1.5), Disc(6.0, 8.6, 1.1)],
            Icon::Delegated => &[Fill(0.0, 1.0, 1.5, 10.0), Line(3.0, 6.0, 8.0, 6.0, 1.2), Poly(&[(7.0, 2.5), (11.5, 6.0), (7.0, 9.5)])],
            Icon::Warning => &[
                Line(6.0, 1.2, 11.3, 10.9, 1.1),
                Line(11.3, 10.9, 0.7, 10.9, 1.1),
                Line(0.7, 10.9, 6.0, 1.2, 1.1),
                Fill(5.4, 4.5, 1.2, 3.2),
                Fill(5.4, 8.4, 1.2, 1.2),
            ],
            Icon::Stop => &[Fill(2.0, 2.0, 8.0, 8.0)],
            Icon::Keyboard => &[
                Ring(0.0, 2.0, 12.0, 8.0, 1.5),
                Fill(2.0, 4.0, 1.2, 1.2),
                Fill(4.3, 4.0, 1.2, 1.2),
                Fill(6.6, 4.0, 1.2, 1.2),
                Fill(8.8, 4.0, 1.2, 1.2),
                Fill(3.5, 6.8, 5.0, 1.2),
            ],
            // Eight teeth on a ring, and the hole in its middle.
            Icon::Gear => &[
                Arc(6.0, 6.0, 3.4, 3.4, 0.0, 360.0),
                Arc(6.0, 6.0, 1.3, 1.3, 0.0, 360.0),
                Line(10.3, 6.0, 10.9, 6.0, 1.6),
                Line(1.7, 6.0, 1.1, 6.0, 1.6),
                Line(6.0, 10.3, 6.0, 10.9, 1.6),
                Line(6.0, 1.7, 6.0, 1.1, 1.6),
                Line(9.04, 9.04, 9.46, 9.46, 1.6),
                Line(2.96, 2.96, 2.54, 2.54, 1.6),
                Line(9.04, 2.96, 9.46, 2.54, 1.6),
                Line(2.96, 9.04, 2.54, 9.46, 1.6),
            ],
            Icon::Close | Icon::Plus | Icon::NewTab | Icon::Check | Icon::Chevron(_) => &[],
        }
    }

    /// The shapes drawn over those in a second colour: the × cut out of the error disc.
    fn cut(self) -> &'static [Shape] {
        match self {
            Icon::Error => &[Line(4.5, 4.5, 7.5, 7.5, STROKE), Line(7.5, 4.5, 4.5, 7.5, STROKE)],
            _ => &[],
        }
    }
}

impl Shape {
    /// Whether the point (in the 12×12 grid) is inside the shape.
    fn covers(self, x: f32, y: f32) -> bool {
        match self {
            Fill(rx, ry, w, h) => x >= rx && x < rx + w && y >= ry && y < ry + h,
            Ring(rx, ry, w, h, r) => {
                // The line runs half a pixel inside the box: its distance to that outline.
                let (cx, cy) = (rx + w / 2.0, ry + h / 2.0);
                let (hw, hh, r) = (w / 2.0 - 0.5, h / 2.0 - 0.5, (r - 0.5).max(0.0));
                let (qx, qy) = ((x - cx).abs() - (hw - r), (y - cy).abs() - (hh - r));
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let d = outside + qx.max(qy).min(0.0) - r;
                d.abs() <= 0.5
            }
            Line(x1, y1, x2, y2, w) => {
                let (dx, dy) = (x2 - x1, y2 - y1);
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                let (ux, uy) = (dx / len, dy / len);
                let along = (x - x1) * ux + (y - y1) * uy;
                let across = ((x - x1) * uy - (y - y1) * ux).abs();
                across <= w / 2.0 && along >= -w / 2.0 && along <= len + w / 2.0
            }
            Poly(pts) => {
                // Even-odd: a ray to the right crosses the outline an odd number of times.
                let mut inside = false;
                let n = pts.len();
                for i in 0..n {
                    let (a, b) = (pts[i], pts[(i + 1) % n]);
                    if (a.1 > y) != (b.1 > y) && x < a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0) {
                        inside = !inside;
                    }
                }
                inside
            }
            Disc(cx, cy, r) => (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
            Arc(cx, cy, rx, ry, from, to) => {
                // The distance to the ellipse, to first order: how far off its equation is,
                // over how fast that changes there. Exact on a circle, close enough on the
                // flat ones an icon draws to keep the line one pixel wide.
                let (dx, dy) = (x - cx, y - cy);
                let f = (dx / rx).powi(2) + (dy / ry).powi(2) - 1.0;
                let g = ((2.0 * dx / (rx * rx)).powi(2) + (2.0 * dy / (ry * ry)).powi(2)).sqrt().max(1e-6);
                if (f / g).abs() > 0.5 {
                    return false;
                }
                let a = (dy / ry).atan2(dx / rx).to_degrees().rem_euclid(360.0);
                (from..=to).contains(&a) || (from..=to).contains(&(a + 360.0))
            }
        }
    }
}

/// Samples per pixel along each axis: 4×4 gives the edges of a slanted line or a curve 16
/// levels of coverage.
const SAMPLES: usize = 4;

/// The coverage of `shapes` over the icon's `side`×`side` pixels, a byte per pixel.
fn coverage(shapes: &[Shape], side: i32) -> Vec<u8> {
    let k = ICON_SIZE / side as f32;
    let mut cov = vec![0u8; (side * side) as usize];
    for py in 0..side {
        for px in 0..side {
            let mut hits = 0u32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * k;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * k;
                    if shapes.iter().any(|s| s.covers(x, y)) {
                        hits += 1;
                    }
                }
            }
            cov[(py * side + px) as usize] = (hits * 255 / (SAMPLES * SAMPLES) as u32) as u8;
        }
    }
    cov
}

/// The side a sheet icon is drawn at, in physical pixels.
pub fn side(ui: &Ui) -> i32 {
    ui.px(ICON_SIZE)
}

thread_local! {
    /// Coverage made already, by icon, side and whether it is the cut: an icon is rasterised
    /// once per size, not on every frame. Two dozen icons at a scale or two keep it small.
    static MADE: std::cell::RefCell<std::collections::HashMap<(Icon, i32, bool), Vec<u8>>> = Default::default();
}

/// Draws `icon` in `color` at its own size, centred in `r`. A rect of no width (or height)
/// centres it on that line.
pub fn draw(c: &mut Canvas, ui: &Ui, icon: Icon, r: Rect, color: u32) {
    draw_scaled(c, ui.scale, ui.theme, icon, r, icon.size(), color);
}

/// Draws `icon` in `color`, `size` logical pixels across, centred in `r`.
pub fn draw_sized(c: &mut Canvas, ui: &Ui, icon: Icon, r: Rect, size: f32, color: u32) {
    draw_scaled(c, ui.scale, ui.theme, icon, r, size, color);
}

/// Draws a sheet icon with its left at `x`, centred in `r`'s height. Returns the x just past it.
pub fn draw_in(c: &mut Canvas, ui: &Ui, icon: Icon, r: Rect, x: i32, color: u32) -> i32 {
    let s = side(ui);
    draw(c, ui, icon, Rect::new(x, r.y, s, r.h), color);
    x + s
}

/// [`draw_sized`] at `scale` in `theme`, for a caller that holds the text system while it
/// draws (the grid). A sheet icon sits on whole pixels; the error icon cuts its × out in the
/// theme's colour for text on the error colour. A mark is drawn around `r`'s centre.
pub fn draw_scaled(c: &mut Canvas, scale: f32, theme: &Theme, icon: Icon, r: Rect, size: f32, color: u32) {
    match icon.drawing() {
        Drawing::Sheet(shapes, cut) => {
            let s = (size * scale).round() as i32;
            let at = (r.x + (r.w - s) / 2, r.y + (r.h - s) / 2);
            if s <= 0 || Rect::new(at.0, at.1, s, s).intersect(&c.clip()).is_empty() {
                return;
            }
            MADE.with(|m| {
                let mut m = m.borrow_mut();
                let cov = m.entry((icon, s, false)).or_insert_with(|| coverage(shapes, s));
                c.mask(at.0, at.1, s, s, cov, color);
                if !cut.is_empty() {
                    let cut = m.entry((icon, s, true)).or_insert_with(|| coverage(cut, s));
                    c.mask(at.0, at.1, s, s, cut, theme.on_error);
                }
            });
        }
        Drawing::Strokes(width, lines) => {
            let (cx, cy, s) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0, size * scale);
            let at = |(x, y): (f32, f32)| (cx + x * s, cy + y * s);
            for &(a, b) in lines {
                c.line(at(a), at(b), width * scale, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn at_1x(icon: Icon) -> Vec<u8> {
        coverage(icon.shapes(), 12)
    }

    /// At 1×, a fill covers whole pixels: the table's header bar is solid and its inside empty.
    #[test]
    fn fills_land_on_whole_pixels() {
        let t = at_1x(Icon::Table);
        let px = |x: usize, y: usize| t[y * 12 + x];
        assert_eq!(px(6, 2), 255, "the header bar");
        assert_eq!(px(2, 5), 0, "inside the table");
        assert_eq!(px(5, 5), 255, "the column divider");
        assert_eq!(px(2, 10), 255, "the ring's bottom line");
        assert_eq!(px(2, 0), 0, "above the table");
    }

    /// The bolt is not convex, and fills all the same.
    #[test]
    fn polygons_need_not_be_convex() {
        let b = at_1x(Icon::Trigger);
        assert!(b[6 * 12 + 4] > 200, "the bolt's upper stroke");
        assert!(b[8 * 12 + 6] > 100, "its lower stroke");
        assert_eq!(b[11], 0, "the corner");
    }

    /// The sort triangles are on the sheet: solid at the middle, empty in the corners, and one
    /// is the other upside down at the sizes the grid draws them (8 across at 1×, 1.25×, 1.5×
    /// and 2×), where no edge falls on a row of the sampler's to tip it one way.
    #[test]
    fn the_sort_triangles_are_on_the_sheet() {
        let (up, down) = (at_1x(Icon::Sort(Dir::Up)), at_1x(Icon::Sort(Dir::Down)));
        assert_eq!((up[6 * 12 + 6], down[6 * 12 + 6]), (255, 255), "the middle");
        assert_eq!((up[2 * 12], down[9 * 12 + 11]), (0, 0), "the corners off the triangle");
        for side in [8, 10, 12, 16] {
            let (up, down) = (coverage(Icon::Sort(Dir::Up).shapes(), side), coverage(Icon::Sort(Dir::Down).shapes(), side));
            let row = |c: &[u8], y: i32| c[(y * side) as usize..((y + 1) * side) as usize].to_vec();
            for y in 0..side {
                assert_eq!(row(&up, y), row(&down, side - 1 - y), "row {y} at {side}");
            }
        }
    }

    /// The line icons share one stroke, 1.3 wide: the ×, both pluses, the check mark, the
    /// chevrons and the × cut out of the error disc. A connection row's plus is the tab bar's,
    /// drawn larger.
    #[test]
    fn the_line_icons_share_one_stroke() {
        let lines = [
            Icon::Close,
            Icon::Plus,
            Icon::NewTab,
            Icon::Check,
            Icon::Chevron(Dir::Left),
            Icon::Chevron(Dir::Right),
            Icon::Chevron(Dir::Up),
            Icon::Chevron(Dir::Down),
        ];
        for icon in lines {
            assert!(matches!(icon.drawing(), Drawing::Strokes(w, _) if w == STROKE), "{icon:?}");
        }
        for shape in Icon::Error.cut() {
            assert!(matches!(shape, Line(.., w) if *w == STROKE), "the error's ×");
        }
        let theme = Theme::default();
        let Some(mut text) = crate::text::Text::for_test(14.0) else { return };
        for scale in [1.0, 1.25, 2.0] {
            let ui = Ui { text: &mut text, theme: &theme, scale, now: std::time::Instant::now(), glide: false };
            let (mut a, mut b) = (vec![0u32; 64 * 64], vec![0u32; 64 * 64]);
            let r = Rect::new(10, 10, 20, 20);
            draw(&mut Canvas::new(&mut a, 64, 64), &ui, Icon::NewTab, r, 0xffffff);
            draw_sized(&mut Canvas::new(&mut b, 64, 64), &ui, Icon::Plus, r, Icon::NewTab.size(), 0xffffff);
            assert!(a == b, "the pluses at scale {scale}");
        }
    }

    /// Every sheet icon has ink and stays inside its box, at 1× and 2×.
    #[test]
    fn every_icon_draws() {
        for icon in [
            Icon::Table,
            Icon::View,
            Icon::Index,
            Icon::Procedure,
            Icon::Function,
            Icon::Trigger,
            Icon::Key,
            Icon::Tab,
            Icon::OpenHere,
            Icon::Error,
            Icon::Column,
            Icon::Sort(Dir::Up),
            Icon::Sort(Dir::Down),
            Icon::ChartTime,
            Icon::ChartLine,
            Icon::ChartArea,
            Icon::ChartColumn,
            Icon::ChartBar,
            Icon::ChartScatter,
            Icon::ChartPie,
            Icon::Picture,
            Icon::Maximize,
            Icon::More,
            Icon::Pin,
            Icon::Database,
            Icon::Cloud,
            Icon::Telemetry,
            Icon::Workspace,
            Icon::Server,
            Icon::Folder,
            Icon::Refresh,
            Icon::Filter,
            Icon::Paused,
            Icon::Lock,
            Icon::Delegated,
            Icon::Warning,
            Icon::Stop,
        ] {
            for side in [12, 24] {
                let cov = coverage(icon.shapes(), side);
                let ink: u32 = cov.iter().map(|&c| c as u32).sum();
                assert!(ink > 255 * 4, "{icon:?} at {side}");
            }
        }
    }

    /// A mark as the stroke helpers drew it.
    type OldMark<'a> = Box<dyn Fn(&mut Canvas) + 'a>;

    /// The marks are drawn as the stroke helpers drew them before they became icons, pixel for
    /// pixel, at whole and fractional scales and centres off the pixel grid: the ×, the +, the
    /// check (at the common stroke now, where the helper's was 1.6) and the chevrons at the sizes
    /// their callers draw.
    #[test]
    fn the_marks_draw_as_the_strokes_did() {
        use crate::text::Text;
        let theme = Theme::default();
        let Some(mut text) = Text::for_test(14.0) else { return };
        let line = |c: &mut Canvas, a, b, w| c.line(a, b, w, 0xffffff);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let ui = Ui { text: &mut text, theme: &theme, scale, now: std::time::Instant::now(), glide: false };
            for r in [Rect::new(10, 10, 10, 10), Rect::new(11, 9, 19, 20), Rect::new(7, 13, 0, 17)] {
                let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
                let s = scale;
                let chevron = |c: &mut Canvas, size: f32, dir: Dir| {
                    let (h, w) = (size, size / 2.0);
                    let pts = match dir {
                        Dir::Left => [(cx + w / 2.0, cy - h / 2.0), (cx - w / 2.0, cy), (cx + w / 2.0, cy + h / 2.0)],
                        Dir::Right => [(cx - w / 2.0, cy - h / 2.0), (cx + w / 2.0, cy), (cx - w / 2.0, cy + h / 2.0)],
                        Dir::Up => [(cx - h / 2.0, cy + w / 2.0), (cx, cy - w / 2.0), (cx + h / 2.0, cy + w / 2.0)],
                        Dir::Down => [(cx - h / 2.0, cy - w / 2.0), (cx, cy + w / 2.0), (cx + h / 2.0, cy - w / 2.0)],
                    };
                    line(c, pts[0], pts[1], 1.3 * s);
                    line(c, pts[1], pts[2], 1.3 * s);
                };
                let mut cases: Vec<(Icon, f32, OldMark)> = vec![
                    (
                        Icon::Close,
                        5.0,
                        Box::new(|c| {
                            let d = 2.5 * s;
                            line(c, (cx - d, cy - d), (cx + d, cy + d), 1.3 * s);
                            line(c, (cx - d, cy + d), (cx + d, cy - d), 1.3 * s);
                        }),
                    ),
                    (
                        Icon::Plus,
                        8.0,
                        Box::new(|c| {
                            let d = 4.0 * s;
                            line(c, (cx - d, cy), (cx + d, cy), 1.3 * s);
                            line(c, (cx, cy - d), (cx, cy + d), 1.3 * s);
                        }),
                    ),
                    (
                        Icon::Check,
                        8.0,
                        Box::new(|c| {
                            line(c, (cx - 3.5 * s, cy + 0.2 * s), (cx - 1.0 * s, cy + 2.7 * s), 1.3 * s);
                            line(c, (cx - 1.0 * s, cy + 2.7 * s), (cx + 3.7 * s, cy - 2.8 * s), 1.3 * s);
                        }),
                    ),
                ];
                for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                    for size in [6.0, 9.0, 10.0] {
                        cases.push((Icon::Chevron(dir), size, Box::new(move |c| chevron(c, size * s, dir))));
                    }
                }
                for (icon, size, old) in cases {
                    let (mut a, mut b) = (vec![0u32; 64 * 64], vec![0u32; 64 * 64]);
                    draw_sized(&mut Canvas::new(&mut a, 64, 64), &ui, icon, r, size, 0xffffff);
                    old(&mut Canvas::new(&mut b, 64, 64));
                    assert!(a == b, "{icon:?} at {size}, scale {scale}, in {r:?}");
                }
            }
        }
    }
}
