# Chart picture-in-picture: implementation plan

## Status and scope

This is a plan, not a description of a shipped feature.

Add a **Windows-first**, live, floating picture-in-picture (PiP) window for one market chart.
It shows that chart together with its visible built-in indicators and Pine scripts. All Pine
script visuals are presented over the price plot in PiP, including scripts the source displays in
separate panes; built-in indicators keep their normal pane placement. It stays above ordinary
windows from other applications.

PiP is another view of the existing chart, not a new chart, independent copy, screenshot stream,
or separate market-data consumer. The source remains in its tab and is the authority for the
market, interval, presentation, indicator configuration, drawings, and replay.

### First-release decisions

- One PiP window per application. Opening PiP for another chart replaces its source; opening it
  for the same chart restores and focuses the existing window.
- Open it from the chart's context menu. The command targets the chart that was right-clicked,
  even in a multi-chart layout, not whichever chart happens to be focused later.
- PiP is read-only. Move, resize, minimize, restore, and close use native window controls. Chart
  navigation, drawing, indicator editing, order entry, and chart context menus remain in the
  source window.
- PiP follows changes to the **same chart**. Switching the market in that chart changes what PiP
  shows; focusing a different chart or switching tabs does not retarget it.
- PiP is temporary. Do not restore an open PiP window after an app restart or put its state in
  a saved layout, tab session, or sync record.
- Closing PiP does not close or alter the source. Removing the source chart or closing its tab
  closes PiP; it must not attach to another chart that happens to receive the same numeric id.
- Preserve the existing Windows last-tab/last-window quit behavior. PiP alone does not keep the
  app alive when the last tab window is closed.
- The command is absent on macOS and Linux until those platforms are implemented and verified.
  Do not advertise a normal window as always-on-top PiP if the Windows capability is unavailable.
- Portfolio cards and non-plot gauges, including CoinMarketCap's **Latest** gauge, are out of
  scope. Do not offer the command for them; use the existing chart capability checks where
  possible. A supported chart can be opened while it is loading or has no data.

These are implementation choices for the first release, not requirements for later independent
indicator windows or other platforms.

## Existing architecture and constraints

| Concern | Current implementation | Consequence for PiP |
| --- | --- | --- |
| Window ownership | `DegenViewApp::sync_viewports` in `src/app/window.rs` declares deferred viewports. `SharedTabs` resolves app-owned tab contents; `TabContent::Chart` owns a `ChartWorkspace`. | The PiP callback must resolve the source live, not capture a workspace or chart reference when opened. |
| Chart identity | Each workspace owns its `Chart` objects, each with a chart id and `ChartCard`. | Bind to a tab/workspace and chart identity together; invalidate the binding when either disappears or is replaced. |
| Market data | `ChartWorkspace::update_market_data` receives fetches and updates feeds, for the whole workspace. It is called by the normal workspace UI and for hidden tabs with armed script alerts. | PiP needs an additional visibility demand, not another workspace, connection or fetch loop. Avoid running overlapping update paths twice. |
| Chart and Pine | `ChartCard::body_inner` prepares constructed bars and calls `pine_outputs`; that calls the existing `ChartRuns` host. | Merely keeping candles current does not keep Pine visuals current when the source tab is hidden. Separate update preparation from interactive drawing. |
| Rendering | `frame_layout` and `paint_frame` are shared by the live chart and `paint_snapshot`. The latter reads the last Pine outputs and paints without input. | Reuse the shared frame renderer, but do not assume snapshots are a live update engine or use the PNG/raster/export pipeline per frame. |
| Navigation | `ChartCard::viewport` is the authoritative `ChartViewport`; `keep_view_on_its_bars` maintains a scrolled-back view as bars arrive. | PiP derives framing from the source without writing it. A hidden source still needs its authoritative view reconciled when the series changes. |
| Windows | The app has a hidden root viewport and native secondary-window conventions. The pinned egui exposes `ViewportBuilder::with_always_on_top()`. | Use a separate deferred viewport and native title bar; verify actual Windows behavior with the pinned eframe/winit integration. |
| Replay and trading | Replay is owned by the workspace; normal workspace UI also advances replay and synchronizes paper quotes. Alerts have their own app-loop path. | Do not call the whole workspace UI from PiP or accidentally run replay, alerts, paper fills, or trading actions twice. |

The relevant existing guides are [Charts](agent-guides/charts.md),
[Tabs, windows, and state](agent-guides/tabs-state.md), [UI style](agent-guides/ui-style.md),
[Pine and scripts](agent-guides/pine.md), [Market data](agent-guides/market-data.md),
[Indicator legend](indicator-legend.md), [Chart navigation](chart-navigation.md), and
[Chart snapshots](snapshots.md).

## User experience

### Open, identify, and close

1. Add **Picture in Picture** to the eligible chart context menu using the existing context model,
   fitted menu, and workspace action path (`model::chart::context`,
   `workspace::chart::context`, `WorkspaceAction`, and the app coordinator). Revalidate the
   captured context before acting, as other chart commands do.
2. Name the native window with the current market and interval, updating its title when those
   change. Throttle title commands to actual changes, as `set_window_title` already does.
3. Use a standard Windows title bar and window controls, without drawing a second title bar,
   toolbar, tab strip, or in-chart close button. Make the window movable and resizable; use an
   initial size around 480 × 320 logical points and a practical minimum, validated with the UI.
   The operating system chooses the initial position; do not make unsupported promises about
   placing it on a particular monitor.
4. Opening the existing source again restores it if minimized and brings it forward. Opening a
   different eligible chart changes the binding in the existing PiP window. The previous chart
   immediately loses PiP demand, unless another existing consumer still needs it.
5. Closing the window clears the binding and its demand. A close event, source deletion, tab
   closure, app quit, and a failed viewport creation must all be idempotent.

### What appears

- Draw the source's price or line series, compared markets, visible drawings, price and time
  scales, built-in indicators, and visible Pine outputs. Preserve source visual ordering and
  visibility. Built-in indicators and their panes follow the source, including hidden/collapsed
  state.
- **Every Pine script whose own visibility is enabled is drawn within the PiP price plot**,
  regardless of whether that script is declared as an overlay or normally occupies a separate
  pane in the source chart. A collapsed source Pine pane does not hide the PiP overlay; the
  script's own visibility setting controls whether it appears.
  This applies to script plots, shapes, candles/bars, fills, labels, lines and tables, plus
  read-only script title/value legend elements. PiP does not create separate Pine-only panes.
  It does not change the script, its declaration, visibility, style, source pane arrangement or
  saved layout.
- A pane-based script's values are **not prices**. Retain its own vertical scale and map that
  scale to the price plot for drawing; report its values in its own script legend, distinct from
  the market's price axis. Never map those values to the instrument's price scale or silently
  discard them. Keep script names/values distinguishable from price labels and other scripts
  when outputs overlap. If the existing renderer cannot represent those scales legibly in the
  available plot, resolve that in the PiP presentation design rather than misleadingly
  relabeling or converting script values.
- Preserve source chart type, time zone, price scale mode, inversion, theme, market-delay
  indication, and countdown when applicable. Update these when the source changes.
- Show an unambiguous market and interval in the native title or compact chart header. Preserve
  loading, empty, unsupported-interval, provider-error and Pine-busy/error states rather than
  leaving an apparently current blank or stale plot. Clearly distinguish retained data from a
  successful current update, following the source's existing semantics.
- Keep the plot and each visible indicator pane usable at small sizes: allow vertical scrolling
  when the source's built-in indicator panes cannot fit at their practical minimum heights. Do
  not silently drop an indicator because the window is short. Pine outputs remain over the price
  plot rather than becoming scrollable panes. Scrolling changes only the PiP presentation, not
  the source's pane sizes, folding, or saved layout.
- **Confirmed trades are visible but read-only.** When the source's selected venue and existing
  chart visibility preferences allow it, show its open positions, working orders and confirmed
  bracket levels. Show the fixed entry and status/size labels, plus a translucent green area from
  entry to take profit and a translucent red area from entry to stop loss. Paper data comes only
  from the selected Paper account; live data comes only from the selected broker's authoritative
  chart snapshot. Never mix venues or show an unconfirmed proposal as a confirmed level.
- Omit transient interaction layers: crosshair, hover, selection handles, interactive input
  prompts, drawing drafts, menus, tooltips, and pane controls. Never allow a PiP click to edit
  the source. Trade markers, price lines and shaded zones are painter-only: no drag, cancel,
  modify, order-entry or ticket actions. Do not expose account balances or account identifiers.
- Replay shows the source's revealed bars and a visible replay indication. If replay is playing
  when the source tab is hidden, it continues while PiP is visible; pausing, seeking, or leaving
  replay in the source changes PiP. It must not be presented as a live market price.

### Framing contract

PiP mirrors the source's logical chart viewport: the same time range/bar window and price-scale
mode, adapted to the PiP plot size. Source navigation changes PiP, but resizing or scrolling PiP
never changes the source. Do not store a second independently editable `ChartViewport`.

The source's resolved visible range is also the range used for Pine
`chart.left_visible_bar_time` / `chart.right_visible_bar_time`. PiP's different dimensions or
pane scrolling must not launch a competing range-dependent script run or change the values in
the source. Script output from a pane-based script is still drawn in the price plot with its own
identified value scale; it is not placed on the market's price axis. Test scrolled-back charts
as new bars arrive, not only follow-latest.

## Implementation design

### 1. Binding and window lifecycle

- Add a small app-owned PiP state: closed, or an active binding containing stable tab/workspace
  and chart identities plus viewport state needed for the current opening. Use a generation or
  equivalent lifetime check if ids can be reused after a layout change. Keep egui widget ids
  scoped to the PiP viewport and the current binding.
- Route an open request through the existing workspace action and app command flow. On each
  deferred callback, resolve the binding through the tab registry, then look up the chart in
  that workspace. Do not capture `Arc<Mutex<TabContent>>` as permanent ownership: an open
  PiP must not keep a removed tab alive. Do not capture a chart index, as grid reorder/removal
  changes indices.
- Register the PiP viewport in the same root-driven lifecycle as the other secondary windows.
  Use the native decorated builder and `with_always_on_top()` on Windows. Verify that the
  pinned eframe/winit path actually applies it, does not take down the hidden coordinator, and
  does not flash before its first painted frame. If creation or topmost status can be detected
  as failed, clear the binding and show a localized error in the source window; investigate
  platform limitations before promising reliable failure detection.
- Re-resolve and validate the source after source deletion, layout replacement, tab close and
  workspace destruction, including events that occur between the request and a callback.
  Teardown the viewport and its demand exactly once. No saved layout or session write is caused
  by merely opening, moving, resizing or closing PiP.
- Preserve normal locking: no permanent guard, no lock held across blocking I/O, no nested
  acquisition of the same tab/workspace mutex. Copy only the small frame inputs that need to
  outlive a short borrow, sharing existing `Arc`-backed outputs where appropriate.

### 2. Source activity and repaint

- Represent PiP as an additional activity reason alongside a visible source tab and armed
  script alerts. A source is active when **any** of those reasons requires it; removing one
  reason must not stop work needed by another.
- Integrate with the existing `update_market_data` ownership and feed reconciliation rather
  than adding a second polling or socket owner. The current method updates a whole workspace:
  measure and document the cost when only one chart is in PiP. If narrowing demand is needed,
  refactor the shared demand calculation with tests rather than introducing a PiP-only feed.
- Ensure a PiP-only source processes fetch completions, live candles, compared-market data,
  any required quote/market-state information, countdowns and existing provider errors. Reuse
  provider pacing, freshness, retry and stale-result rules.
- When a hidden PiP source is a tracked Paper instrument, send that chart's current quote through
  the workspace's existing `PaperHost` synchronization path. This keeps working Paper orders and
  TP/SL brackets evaluated without starting a second engine or syncing unrelated charts. The
  ordinary workspace UI remains the sole quote-sync caller while the source tab is visible.
- Repaint the PiP viewport when data, script results, source presentation, locale or theme
  changes, and when its countdown needs it. Route worker notifications to the correct
  viewport or coordinator; do not rely on repainting only the hidden root. Avoid issuing an
  unchanged viewport command every frame or rendering continuously at display rate.
- On minimize or close, remove **PiP's** activity reason; resume and refresh when restored.
  Source tabs and alerts retain their existing activity behavior. Verify how Windows reports
  minimized/occluded viewports with the pinned window backend; do not assume an occluded
  callback will run to detect its own restoration.
- Make replay advancement a single workspace operation regardless of whether the source,
  PiP, or both are visible. Keep paper quote synchronization and alert evaluation on their
  established authoritative paths: PiP painting must not create additional fills, order
  actions, notifications, or webhooks.

### 3. Shared frame preparation and read-only painting

- Extract or refactor the smallest shared preparation path needed to obtain the source's
  displayed candles, constructed series, indicators, overlay data, drawings, Pine inputs and
  current viewport. Reconcile source navigation against new bars even if its own tab is hidden.
  Follow existing chart and workspace layer boundaries.
- Drive the source chart's existing `ChartRuns` once per relevant input change. Poll completed
  runs and use their normal generation/revision checks, especially after symbol, timeframe,
  script, theme, or replay changes. A hidden source must receive the same prepared outputs a
  visible source would; PiP must not display an old run as though it belongs to a new series.
- Add a PiP-only rendering/layout override that routes the visuals of **all** Pine scripts into
  the price plot, including those declared for a separate pane. Keep built-in indicator pane
  layout unchanged. Preserve script draw order, visibility, style, plot semantics and
  value-formatting; do not mutate `PineInstance`, its declaration, the source's pane layout or
  the script's execution inputs to achieve the PiP composition.
- Preserve the semantic separation between market price and pane-script values after combining
  their visuals in one plot rectangle. Retain each pane-based script's own vertical scale for
  positioning its plots over the price plot; show its title and values in a read-only script
  legend, never as price-axis labels. Handle overlapping script scales/labels and narrow-window
  collisions explicitly; never silently normalize script values onto the price scale.
- Paint into the PiP viewport with the existing `frame_layout` / `paint_frame` machinery and a
  read-only presentation adapter. Use the source's price mapping for market price data and
  each script's own mapping for its plots. The snapshot renderer is useful prior art, but its
  last-output-only behavior, snapshot-specific overlays, missing header and frozen countdown
  are not a complete PiP implementation.
- Pass the PiP geometry, built-in-pane scroll position and script overlay layout as ephemeral
  presentation inputs. Prepare and paint a coherent frame from one source revision; do not
  mutate source navigation, chart focus, pane layout, drawing selection, undo history, or layout
  dirty state while painting.
- Reuse already decoded drawing images and existing cache/worker mechanisms. No per-frame
  database access, blocking network call, PNG encoding, GPU readback, or independently
  calculated indicator is allowed.

## Edge cases and invariants

| Situation | Required behavior |
| --- | --- |
| Source tab becomes inactive or main window minimizes | PiP remains live; the existing source is still the only owner of the data and script runs. |
| PiP minimizes while the source remains visible | The source continues normally. Restoring PiP catches up without creating another feed. |
| Both views are visible | Same data, configuration and source visible range; each has its own output geometry. The source remains fully interactive. |
| Source chart changes symbol or timeframe | PiP follows the chart, shows loading or error as appropriate, and never labels old data as the new market. |
| Indicator added, edited, hidden, removed or folded | PiP follows the source configuration and ordering; no duplicate script instance or undo step is created. |
| Layout switch removes/replaces the chart | PiP closes when its bound chart ceases to exist; it cannot bind to a reused id. |
| A source fetch fails or the network disconnects | Preserve the source's error/staleness semantics in PiP; recover through the existing retry path. |
| Replay plays with the source hidden | PiP advances in step with the one replay engine; no live candle beyond the replay cut is shown. |
| A Paper order or TP/SL bracket is active while its source is hidden | The PiP activity path sends the bound chart's eligible quote through `PaperHost`, so existing order and bracket rules continue; no duplicate quote sync runs while the source tab is visible. |
| Script alert is armed and both views are visible | Only the existing alert path evaluates and dispatches; PiP adds no alert subscription. |
| Confirmed Paper or broker trades are visible | Show entry, status, TP/SL markers and the green/red bracket zones only from the selected venue and its existing chart-visibility settings; clicks and drags cannot edit or cancel them. |
| Source has many or tall built-in indicator panes | Every visible built-in pane remains reachable via PiP scrolling; custom script visuals remain in the price plot; source pane sizes and collapse state are unchanged. |
| A pane-based Pine script is shown in PiP | Its plots and read-only script legend appear over the price plot using its own scale; price labels remain price-only and the source still shows its original separate pane. A collapsed source pane does not hide a script whose visibility is enabled. |
| Window is moved between differently scaled displays | Re-layout at the new DPI without blurry screenshot scaling, lost controls, or source viewport mutation. |
| Main app quits or closes its last tab window | Normal quit/save policy applies and PiP closes with it; PiP does not become an orphan app window. |

## Test and verification plan

### Automated

Add focused tests alongside the existing app/window, workspace/chart, rendering and context-menu
tests. Use fake data, a controllable clock/notifications, and existing work-queue test helpers.

1. **Menu and identity:** target the clicked eligible chart; reject stale contexts and unsupported
   cards; platform gate; one-window open, focus, retarget, close, and source-id reuse.
2. **Activity:** visible-source/PiP/alert combinations; hidden source updates; minimize,
   restore, close and retarget release only the PiP demand. Assert no duplicate fetch/stream
   ownership when both views or a script alert need the source.
3. **Rendering and PiP composition:** compare source and PiP frame inputs/output geometry for
   built-in indicators/panes, a Pine overlay, and a pane-based Pine script. Assert both scripts'
   visuals render in the PiP price plot, that a pane-based script does not add a PiP-only pane,
   that a collapsed source pane does not hide a visible script in PiP, and that its value scale
   is distinguishable from market price. Cover drawings, compare, price-scale modes and replay.
   Check built-in-pane overflow without modifying source viewport, pane state, selection,
   layout fingerprint or undo history.
4. **Read-only trade overlays:** paint confirmed Paper and broker entries/orders/brackets and
   green take-profit / red stop-loss zones in PiP. Assert the ordinary snapshot path still omits
   broker trades, PiP uses only its selected venue, and no marker action is emitted by clicks or
   drags.
5. **Pine freshness:** update bars and indicator settings while the source tab is hidden; check
   that a new run is scheduled/accepted and displayed. Cover stale completions after market or
   timeframe changes, a visible-range-dependent script, and no competing PiP-specific run.
6. **Replay and side effects:** one replay advance per tick; replay-cut bars in PiP; no extra
   paper fills, broker actions, notifications or webhook dispatch. Source removal and quit
   leave no PiP-owned work.
7. **Errors and recovery:** loading, empty data, unsupported interval, transient provider failure,
   script failure and recovery; use the same source error classifications and messages.

Run the smallest relevant `cargo test --locked -p degenview --lib <filter>` commands while
developing, followed by the applicable contributor checks in [CONTRIBUTING.md](../CONTRIBUTING.md).
Record exact commands and outcomes in the implementation PR. Run Windows validation on Windows;
also build/check the platform-gated code on macOS and Linux in CI.

### Manual Windows acceptance

- Open from a non-focused chart in a multi-chart grid; switch tabs, minimize the source window,
  switch to another application, and confirm the PiP stays on top and candles and indicators
  continue to change.
- Verify a built-in indicator and its pane, a Pine overlay, and a non-overlay Pine script whose
  outputs and title/value UI appear over the price plot in PiP on a distinguishable scale.
  Collapse that script's source pane and confirm its PiP overlay remains visible; hide the script
  and confirm PiP respects that choice. Verify there is no separate Pine pane in PiP and that the
  source keeps its original layout. Also test compared markets, drawings and a script using
  visible-range variables; change each in the source and confirm PiP updates.
- With Paper selected, verify open positions/orders and green TP/red SL zones appear as allowed
  by the chart preferences and remain non-interactive. Repeat with a selected broker's confirmed
  bracket; verify PiP shows broker status without exposing cancel/edit controls.
- Check replay play/pause/seek, provider failure and recovery, removal of the source chart,
  source-tab closure, PiP minimize/restore, retarget, and last-window quit.
- Resize to minimum and a large size, scroll a many-pane chart, move between monitors at
  different DPI, and inspect text and controls in both themes and the `en-XA` pseudo-locale.
  Check keyboard access to the menu and native controls and screen-reader labels.
- Confirm normal source chart navigation, editing, alerts, trading and snapshots still work,
  with no extra notifications or visible layout changes after PiP closes.

## Delivery order

1. **Spike and baseline:** verify the pinned viewport's Windows topmost, minimize, close and
   multi-monitor behavior; identify how activity and notifications reach hidden sources.
   Resolve any backend limitation before exposing the action.
2. **Lifecycle and menu:** add the platform-gated command, binding, single viewport, source
   invalidation and focused lifecycle tests.
3. **Live frame preparation:** refactor source updates and Pine preparation for a hidden source,
   with one activity/replay owner and tests for data, stale runs and side effects.
4. **Read-only presentation:** integrate the shared renderer, framing, built-in-pane overflow,
   all-script price-plot composition with distinguishable script scales, and loading/error/replay
   states; test parity and non-mutation.
5. **Polish and ship:** localize every new message, visually verify Windows, run targeted and
   contributor checks, and review the full diff. Add one translated `changes/` fragment for the
   user-visible feature, update the developer guides, and submit a user-documentation PR to
   `degenview/docs` with screenshots where useful. Mark the feature as available only in newer
   builds until released.

The feature is complete only when the automated cases and Windows manual acceptance above pass,
the documentation and release fragment are in place, and any unverified window-manager behavior
is explicitly documented rather than presented as guaranteed.
