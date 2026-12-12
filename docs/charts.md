# Charts

Press `F4` in any query tab to display the current result set as a chart instead of the grid. Charts
work with every database engine.

## Chart types and defaults

Automatic x-axis and series selection follows Azure Monitor rules:
- A result with a timestamp column opens as a **time** chart.
- A result whose first column is numeric opens as a **line** chart.
- Anything else opens as a **column** chart.

In Azure Monitor Logs (KQL) tabs, a `render` operator opens the requested chart type directly
(`render table` stays in the grid).

Press `Shift+F4` (or right-click the chart) to open the chart menu:
- **Chart type:** time, line, area, column, bar, scatter, or pie
- **Stacking:** unstacked, stacked, or 100% stacked (for area, column, and bar charts)
- **Scale:** toggle log scale on the y-axis
- **Zoom:** zoom out, reset zoom, or re-run over the zoomed range (Azure Monitor Logs)
- **Series:** isolate a single series or show all series
- **Copy:** copy chart data as TSV or copy the chart as a PNG image
- **Grid:** switch back to the results grid
- **Times in UTC / Times in local time** (time charts): one choice for the chart and its result's
  grid, which the grid's menu offers too ([`keys.md`](keys.md#context-menu))
- **Compare with the run before** (when the same statement ran before in the tab)
- **Compare with the day before / the week before** (Azure Monitor Logs, time charts whose run sent
  a time range; see below)

The selected chart type persists for subsequent runs in that tab and across restarts. Press `F4` or
`Esc` to return to the grid. Charts respect the active grid filter (type-to-filter works in chart
view too), plot in x-axis order regardless of grid sort, and prompt to load remaining rows if the
result is paused.

## Keyboard and mouse interaction

| Input | Action |
| --- | --- |
| `←` / `→`, `Home` / `End` | Move crosshair between data points |
| `↑` / `↓` | Switch crosshair between series |
| `Enter` / double-click point | Switch to grid with cursor on that point's row |
| `F3` | Inspect the point's value in the cell viewer |
| Click legend entry | Toggle series visibility |
| `Alt+click` legend / `Alt+S` | Isolate a single series (repeat to show all series) |
| Drag along x-axis or time axis | Zoom into range |
| `Alt+Left` | Zoom out one step |
| `Alt+Enter` | Azure Monitor Logs: set tab time range to zoomed span and re-run |
| `Ctrl+C` / `Ctrl+Shift+C` | Copy chart data as TSV / TSV with headers |
| `Ctrl+Alt+C` | Copy chart as a PNG image |

## Zooming and Azure Monitor Logs

Zooming persists while you edit the grid filter, even if the filter temporarily matches zero rows.

On Azure Monitor Logs tabs, pressing `Alt+Enter` (or selecting the option in the chart menu) sets
the tab's time range to the zoomed span (rounded to whole seconds) and re-runs the query block that
produced the result (just that block, even after Run all), opening the new result as a chart. The
zoomed span is sent even when the block filters on its own time, which otherwise runs as "Set in
query".

## Comparing with the day or the week before

On Azure Monitor Logs, the chart menu of a time chart offers **Compare with the day before** and
**Compare with the week before**. The query block that produced the result runs once more over
that result's time range moved back by a day or a week (2026-12-03 08:00–2026-12-04 08:00 becomes
2026-12-02 08:00–2026-12-03 08:00), and its series are drawn under the chart's, shifted forward
onto the same times, dashed and faint. They are named after the comparison: the tooltip says
`web-6 (a day before) 180 · +12 %`, and the line above the chart says what the dashed lines are.
When the times are shown in UTC, a day is exactly 24 hours. When they are shown in local time, it
is a day on the local clock: across a change to or from summer time, the range moves back an hour
more or less, so the same hours of the day line up.

- The tab's time range does not change, and the result stays the one that shows.
- While the comparison runs, the status bar says so and `Esc` (in the editor) cancels it. Its
  messages and errors go to the Messages tab; its rows count against the memory budget.
- Choosing the item again removes the comparison. Running the query again or closing the tab
  removes it too. Only one comparison (run before, day before, or week before) shows at a time.
- It is drawn for line and area charts shown unstacked in one plot, like the run before.
- It is not offered for results whose query sets its own times (**Set in query**): their range is
  not sent, so the run would return the same rows.
- It is not offered for a result from before its connection was changed to point at another
  target (another workspace or resource): the run would read the new one. Run the query again.
- The comparison runs on the tab's session like any query, but it is not kept in the history.

## Log scale

Enable log scale from the chart menu ("Log scale for y") or via KQL `render ... with (yAxis=log)`
(`xAxis=log` is also supported for numeric x-axes). Values `<= 0` cannot be plotted on a log axis;
they are omitted and counted in a notice above the chart.

## Copying data and images

- **Data (`Ctrl+C` / `Ctrl+Shift+C`):** Copies the x column followed by one column per series as
  TSV. Capped at 10 million cells (a chart with one series per row reaches this around 3,200 rows).
- **Image (`Ctrl+Alt+C`):** Copies the visible chart (without the crosshair) to the clipboard. On
  Linux this writes PNG via `wl-copy` (Wayland) or `xclip` (X11); on Windows it writes both
  `CF_DIB` and `PNG` via the native Win32 clipboard. The status bar confirms success or reports an
  error (missing clipboard tool or a 1-second timeout). If you copy something else (`Ctrl+C`)
  before the image finishes rendering, the newer clipboard entry is kept. Holding the shortcut only
  triggers a single copy.
