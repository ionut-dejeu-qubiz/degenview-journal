# Pine Scanner: Multi-Instrument Pine Values

## Goal

Add a spreadsheet-style tab where each row is an instrument and each value column is a selected
output from a custom Pine script. Users can add instruments and add, remove, reorder, and rename
columns. A column is configured by choosing a Pine script and one of that script's numeric plotted
values.

The scanner is an overview, not a replacement for a chart: it runs scripts over each instrument's
history and presents the latest value for each selected output.

## Product contract for the first release

- One row per selected instrument, using the instrument's source and ticker identity.
- Each column refers to a Pine script and one numeric `plot()` output. Multiple columns may use
  different outputs from the same script or outputs from different scripts.
- Each distinct script configuration has a shared set of inputs. Columns using that configuration
  share its execution; the script should not run again for every cell.
- Use one timeframe for the whole table initially.
- Users can add and remove instrument rows and value columns. Column order and optional display
  names are configurable.
- Show the latest available output value, its bar time, and explicit loading, missing-value, and
  error states. One instrument or script failure must not hide successful results elsewhere.
- Values come from numeric Pine outputs. A script's internal variable is not directly selectable;
  the script must expose it with `plot()`.
- Support instruments and timeframes for which the market-data service can provide candles.
  Unsupported combinations are reported for the affected row rather than silently substituted.

### Decisions to confirm before implementation

1. Does “latest value” include the still-forming bar, or only the most recently completed bar?
2. Should each script configuration have its own inputs, and should users be able to run the same
   script more than once with different inputs?
3. Should refresh be manual, periodic, or live/intrabar? Live updates require more feed and
   execution coordination than a snapshot-style refresh.
4. Which instrument sources are required for the first release? Provider candle support and rate
   limits differ.
5. Are computed columns limited to Pine `plot()` outputs, or is a broader Pine output mechanism
   required? Exposing arbitrary local variables would be a separate Pine feature.
## Proposed implementation plan

### 1. Add a first-class Pine Scanner tab

Use the existing app tab system rather than embedding the table inside Pine Studio or a chart.
Give it a stable tab kind, title, and icon, and integrate its content with tab creation, rendering,
closing, restoration, and session saving. Follow the shared tab bar and UI conventions.

The tab's configuration should include:

- Selected instrument identities.
- The common timeframe.
- Script configurations: script identity, input overrides, and enough source/revision information
  to detect changes.
- Columns: a reference to a script configuration, a plotted-output identity, an optional display
  name, and ordering.

Keep old saved tab rows readable. The existing `tab` table is classified as per-device state in
[`sync::record::policy`](../src/sync/record/policy.rs), so the initial scanner configuration should
inherit that behavior. Cross-device sync would need a separate data model and sync-policy decision.

### 2. Add a host for data loading and Pine execution

Create a scanner host as the stateful seam between the tab, market services, and Pine runtime.
For each needed instrument and distinct script configuration, it should:

1. Request candle history asynchronously through existing market-data services and work queues.
2. Respect provider caching, rate limits, and supported intervals.
3. Run the script with the instrument's symbol context and configured inputs.
4. Return the numeric output series, per-run diagnostics, and bar timestamps to the UI.
5. Ignore stale results after a symbol, script, timeframe, or input configuration changes.

Deduplicate work so one run supplies every column referencing the same script configuration. Keep
network and Pine execution off the UI frame, and make partial results available as they finish.

### 3. Add configurable table columns

Provide an “Add column” flow that lets the user:

1. Choose a saved Pine script.
2. Choose one of its numeric `plot()` outputs.
3. Configure the script's inputs, if that script configuration does not already exist.
4. Optionally set a shorter column label.

Allow more than one column from a script and columns from different scripts in the same table.
Present plot titles where available; disambiguate missing or duplicate titles, and preserve a
column's configuration if its output temporarily cannot be resolved. If a script edit removes or
changes an output, show that the column needs attention rather than presenting a false value.

### 4. Build the spreadsheet-style view

- Pin the header row and instrument-name column where practical.
- Support horizontal and vertical scrolling, with a plan for large tables such as row
  virtualization.
- Add and remove instruments using existing market and watchlist selection patterns.
- Add, remove, reorder, and rename columns.
- Show value, bar time, and concise per-cell or per-row statuses for loading, `na`, missing output,
  provider failures, and Pine runtime failures.
- Include intentional empty, loading, and all-failed states.
- Follow the app's shared top bar, flat surfaces, neutral controls, and both-theme layout rules.

### 5. Test and verify

- Unit-test output-to-column mapping, duplicate and missing plot titles, `na` values, and output
  changes after script edits.
- Test that columns sharing a script configuration share a run, while distinct configurations do
  not.
- Test persistence and decoding of existing tab sessions.
- Test asynchronous result ordering, cancellation/staleness, partial provider failures, and
  unsupported intervals.
- Visually verify empty, loading, populated, narrow-window, and error states in both themes.

## Existing foundations

- [`PlotOutput`](../src/pine/outputs/mod.rs) already stores a plot title, an output identity, and
  per-bar `Option<f64>` values.
- [`run_script_checked_in_range`](../src/host/pine/mod.rs) runs Pine over candle history and returns
  renderer-neutral output and a diagnostic.
- [`ChartRuns` and its worker](../src/host/pine/chart/mod.rs) demonstrate persistent,
  background Pine execution and stale-result handling. The scanner should reuse the runtime and
  patterns, but keep scanner-specific orchestration out of chart rendering.
- [`PreviewState` candle fetching](../src/pine_studio/preview/fetch.rs) demonstrates asynchronous
  candle loading and visible fetch errors.
- [`TabContent`](../src/app/tabs.rs) and [`PersistedTab`](../src/app/session.rs) show how the app
  hosts and persists special tabs.
- The [market-data guidance](agent-guides/market-data.md) documents provider capabilities,
  timeframe planning, caches, rate limits, and candle streams. The [UI style guide](agent-guides/ui-style.md)
  and [tabs and state guide](agent-guides/tabs-state.md) constrain the new tab's presentation and
  lifecycle.

## Architecture plan by layer

The feature should follow the repository's dependency direction: pure configuration in `model/`,
Pine evaluation in `pine/` and its host, external candle access in `service/`, persistence through
`store/`, lifecycle coordination in `app/`, and rendering in `ui/`. Views must not fetch data or
write persistence, and the Pine runtime must not acquire UI or storage dependencies.

### Domain model — `model/`

Add pure, serializable scanner configuration types using the repository's domain-module conventions.
The model describes user intent, not execution state:

- A table configuration with selected `InstrumentId`s, the common `Timeframe`, script-run
  configurations, and ordered columns.
- A script-run configuration with a stable saved-script identity and serializable input overrides.
  Keep it independent of Pine runtime and egui types; convert inputs to Pine runtime values at the
  host boundary.
- A column with its own id, script-run reference, plotted-output reference, optional display name,
  and order.
- Pure validation/reconciliation helpers for duplicate instrument rows, dangling references,
  removed scripts, and missing or ambiguous outputs.

Do not put candles, network handles, `ExecutionController`s, UI state, or cached numeric results in
the persisted model. Results are derived and should be recomputed after restore.

### Pine compiler and runtime — `pine/`

Prefer no Pine language or interpreter changes for the first release. `PlotOutput` already contains
the plot title, output id, and per-bar optional numeric values. The scanner host can select the
latest value and its bar timestamp.

- Treat each distinct script configuration as one Pine execution for each instrument. Several
  columns can read different output series from the same execution result.
- Keep Pine-specific input/output types inside the Pine/host boundary; `model/` must not depend on
  runtime-only types.
- Run with each instrument's `SymbolInfo`, the table timeframe, and that script configuration's
  inputs. Preserve normal compile and runtime diagnostics, including `na` values.
- Match saved output references to current outputs explicitly. If a script edit removes an output
  or makes the match ambiguous, report an unresolved column instead of binding a different plot.
- Account for imports and `request.*` calls through the existing library registry and security-data
  provider. Such calls run as part of background execution and can add provider load.

Only add Pine-layer work if a prototype proves the existing output metadata cannot support reliable
selection or remapping. Exposing arbitrary local variables would be a separate Pine feature, not a
scanner-only shortcut.

### Market data and background work — `service/`

Reuse `service::fetch_klines`, normalization, candle caches, supported-timeframe planning, provider
errors, and work-queue/rate-limit lanes. Do not add a scanner-specific candle cache or duplicate
provider abstraction.

- Fetch enough history to warm up each selected script, subject to provider history limits.
- Bound concurrent requests and use the established provider lanes. Avoid unbounded fan-out per
  cell or bypassing provider-specific throttling.
- Keep provider errors typed through the host so unsupported intervals, missing credentials, rate
  limits, and unavailable markets can be displayed meaningfully.
- Use historical/REST refresh for the initial snapshot design. Live/intrabar values would require a
  separate integration with existing live candle feeds and their visibility lifecycle.
- Keep instrument selection in existing market/watchlist UI patterns; do not add a second symbol
  search implementation.

Only change `service/` if a concrete missing candle-fetch capability is found. Stateful scheduling,
request generations, and partial-result aggregation belong in the host.

### Persistence and script storage — `store/` and `sync/`

Persist configuration through the existing tab-session document path rather than adding a SQLite
table for derived scanner values:

- Extend special-tab persistence with a scanner kind and a serde-defaulted configuration payload.
  Preserve decoding of chart, Portfolio, Pine Studio, and unknown tab rows.
- Continue saving through the existing `Store` document APIs and session save lifecycle. No schema
  migration is expected.
- Persist stable script ids and input overrides, not a second copy of the user's script source.
  Resolve current saved source from the file-backed script library; if it is unavailable, retain
  the config and show an explicit missing-script state.
- Do not persist candle responses or calculated values. They are regenerable and may be stale.

The existing `tab` table is local per-device state. Do not register scanner configuration as
synced data unless cross-device sync is explicitly brought into scope and given a separate,
compatible record design.

### Scanner host — `host/`

Create a scanner-specific host as the stateful seam among configuration, the script library,
market services, and Pine execution. It owns live execution state but does not draw the table.

- Accept configuration changes and current saved-script snapshots from the app layer.
- Maintain an execution entry per `(instrument, timeframe, script identity/revision, input
  configuration)`. Include every value the Pine run can observe in its identity.
- Coordinate candle fetch and Pine execution away from the UI frame. Reuse the persistent
  `ExecutionController` and latest-wins worker patterns where they fit, rather than recompiling or
  launching work on every redraw.
- Deduplicate work for columns referencing the same script configuration. Publish only the
  selected outputs and latest timestamps needed by the table where practical.
- Tag requests and results with a generation or equivalent identity. Discard stale completions
  after configuration changes, and cancel work when a tab closes.
- Publish independent row/column states so a failed symbol or script does not erase successful
  results. Keep errors explicit; never turn failures into blank or success-shaped cells.
- Suspend periodic refresh and release live demand while the scanner is not visible, retaining its
  last snapshot for when it is shown again.

### App and tab lifecycle — `app/`

Integrate the scanner as a first-class `TabContent` variant, consistent with the existing special
tabs:

- Add its content, title, and icon to tab dispatch; render it through the normal tab-window path.
- Construct the host with required app services and script-library access, then give the tab a
  narrow handle to it. Keep scanner presentation and configuration per tab.
- Route UI actions through app/host commands: open/close, add/remove instrument, add/remove/reorder
  column, change script/input/timeframe, and refresh.
- Extend session encode/restore and next-id handling without changing existing tab identity or
  ordering behavior.
- Refresh saved-script snapshots when the library changes, then invalidate only affected runs.
- Respect tab visibility: hidden scanner tabs must not continue periodic work.

Do not make Pine Studio own the scanner or couple scanner state to a chart workspace. The scanner
is a separate tab and must work without an open chart.

### User interface — `ui/`

Add a scanner view that renders supplied configuration and host snapshots and emits user actions.
It must not own provider calls, Pine execution, or SQLite access.

- Use the standard tab top bar and shared kit components for menus, fields, buttons, and dialogs.
  Keep controls neutral and follow the flat-surface and both-theme rules.
- Use the existing saved-script library for script selection, followed by an output picker populated
  from that script's Pine outputs. Show plot titles and disambiguate duplicates with output identity
  or source context.
- Keep instrument labels and output headers readable while scrolling; measure actual content rather
  than guessing menu widths or control sizes.
- Format finite numbers with shared formatting conventions. Show `na`, missing output,
  stale/loading, and failures as distinct states, with a way to inspect actionable error detail.
- Design empty, no-script, no-instrument, loading, partial-result, all-failed, and large-table
  states. Use bounded or virtualized rows if measurements show full-table rendering is too costly.
- Provide accessible labels and keyboard operation for column and instrument management.

### Cross-layer data flow

```text
UI action
  -> app/tab command
  -> scanner host updates pure model configuration
  -> service fetches candles on bounded background work
  -> Pine ExecutionController runs per instrument/script configuration
  -> host maps plot outputs to selected columns and publishes row states
  -> UI renders the latest snapshot
  -> app session saves configuration through Store
```

The UI receives snapshots and emits actions; it does not reach around the host to call services or
persistence. The host returns typed run/provider outcomes rather than formatting user-facing
strings itself.

### Tests by boundary

- **Model:** serialization round trips, ordering, reference validation, duplicate handling, and
  missing/ambiguous output reconciliation.
- **Pine adapter:** latest-value extraction, timestamps, `na`, empty series, and output identity
  changes; no new interpreter behavior unless the implementation adds one.
- **Service/host:** fake candle sources for concurrency limits, provider errors, script-run
  deduplication, partial results, cancellation, stale generations, and refresh/visibility behavior.
- **Store/app:** old session rows still decode, the new tab restores with its configuration, missing
  scripts remain recoverable, and tab data stays device-local.
- **UI:** table layout, controls, empty/loading/error states, keyboard behavior, and visual checks at
  narrow/default sizes in both themes.

## Effort estimate

These are rough engineering estimates for one engineer; they are not calendar commitments.

- **Single-script table:** approximately **4–6 engineer-weeks**, with columns selectable from that
  script's plotted outputs.
- **Configurable columns from multiple scripts:** approximately **5–8 engineer-weeks**, including
  per-script execution/configuration deduplication, persistence, the table UI, error states, and
  focused tests.
- **Broader release:** approximately **8–12+ engineer-weeks** if it also requires live/intrabar
  updates, per-column input profiles for repeated scripts, very large instrument lists, advanced
  filtering/sorting, export, or cross-device sync.

The Pine engine and numeric plot representation already exist. The primary effort and risk are
multi-instrument data orchestration, execution workload and provider limits, resilient saved
column references, and a usable table at realistic sizes.
