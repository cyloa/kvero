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
produced the result (just that block, even after Run all), opening the new result as a chart.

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
