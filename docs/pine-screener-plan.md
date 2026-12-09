# Pine Scanner: Multi-Instrument Pine Values

## Goal

Add a spreadsheet-style tab where each row is an instrument and each data column is a selected
value or signal from a custom Pine script. Users can add instruments and add, remove, reorder, and
rename columns. A column is configured by choosing a Pine script and one of its supported outputs:
a numeric plot, a plotted marker/signal, or an alert source.

The scanner is an overview, not a replacement for a chart: it runs scripts over each instrument's
history and presents the latest value or signal for each selected output. Alert columns display
events; they do not send notifications or webhooks.

## Product contract for the first release

- One row per selected instrument, using the instrument's source and ticker identity.
- Each column refers to a Pine script and one typed source: a numeric `plot()` output, a marker
  output (`plotshape()`, `plotchar()`, or `plotarrow()`), or an alert source (`alertcondition()` or
  `alert()` call site). Multiple columns may use different sources from one script or sources from
  different scripts.
- A saved script may have multiple named input profiles in the same table. Columns using a profile
  share its execution per instrument; the script does not run again for every cell.
- Use one timeframe for the whole table initially.
- Users can add and remove instrument rows and value columns. Column order and optional display
  names are configurable.
- Numeric plots update on the forming bar and identify that value as provisional. Marker columns
  report only the latest closed bar. Alert columns show the last matching recorded event in the
  evaluated history, with its bar time, message, and confirmation status.
- Show explicit loading, `na`/no-signal, missing-output, and error states. One instrument or script
  failure must not hide successful results elsewhere.
- A script's internal variable is not directly selectable. It must be exposed as a supported plot,
  marker, or alert source.
- Alert columns are observational: historical evaluation may populate past events, but must never
  send a notification or webhook. Live notifications, delivery, arming, and alert-history storage
  are outside this first scanner scope.
- Support stock and crypto markets with existing candle data. Use intrabar candle streams where
  available and provider-paced REST refresh otherwise. Label the data mode and freshness per row;
  polling is not tick-by-tick streaming. Report unsupported intervals without substituting one.

### Initial exclusions

- No strategy fill/position columns, arbitrary Pine variables, drawings, exchange-wide scans, or
  background evaluation after the scanner is hidden or closed.
- No alert delivery, persistent event history, or scanner configuration sync.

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
- Columns: a reference to a script configuration, a typed source identity (plot, marker, or alert
  call site), an optional display name, and ordering.

Keep old saved tab rows readable. The existing `tab` table is classified as per-device state in
[`sync::record::policy`](../src/sync/record/policy.rs), so the initial scanner configuration should
inherit that behavior. Cross-device sync would need a separate data model and sync-policy decision.

### 2. Add a host for data loading and Pine execution

Create a scanner host as the stateful seam between the tab, market services, and Pine runtime.
For each needed instrument and distinct script configuration, it should:

1. Request candle history asynchronously through existing market-data services and work queues.
2. Respect provider caching, rate limits, and supported intervals.
3. Run the script with the instrument's symbol context and configured inputs.
4. Project numeric series, marker series, and alert events into typed cells in the host. Publish
   only the cell snapshots, diagnostics, and timestamps needed by the UI.
5. Ignore stale results after a symbol, script, timeframe, or input configuration changes.

Deduplicate work so one run supplies every column referencing the same script configuration. Keep
network and Pine execution off the UI frame, and make partial results available as they finish.
The scanner consumes alert records as data only; it must not route historical scan events into the
existing notification or webhook delivery path.

### 3. Add configurable table columns

Provide an “Add column” flow that lets the user:

1. Choose a saved Pine script.
2. Choose an existing input profile, or create a named profile from defaults or another profile.
3. Choose a source family and an output: live numeric plot (`plot()`), latest closed-bar marker
   (`plotshape()`, `plotchar()`, `plotarrow()`), or last recorded alert (`alertcondition()`, `alert()`).
4. Optionally set a shorter column label.

Allow more than one column from a script and columns from different scripts in the same table.
Present source titles where available; disambiguate missing or duplicate titles with stable
call-site/output identity. Preserve a column's configuration if its source temporarily cannot be
resolved. If a script edit removes or changes a source, show that the column needs attention rather
than presenting a false value.

### 4. Build the spreadsheet-style view

- Pin the header row and instrument-name column where practical.
- Support horizontal and vertical scrolling, with a plan for large tables such as row
  virtualization.
- Add and remove instruments using existing market and watchlist selection patterns.
- Add, remove, reorder, and rename columns.
- Show numeric values, marker/signal states, or latest alert event details, with bar time and
  concise per-cell or per-row states for loading, `na`/no signal, missing source, provider
  failures, and Pine runtime failures.
- Distinguish “no alert has fired in the evaluated history” from a run failure. Alert columns are
  read-only scan results, not controls for arming alerts or delivering notifications.
- Include intentional empty, loading, and all-failed states.
- Follow the app's shared top bar, flat surfaces, neutral controls, and both-theme layout rules.

### 5. Test and verify

- Unit-test typed source-to-column mapping, duplicate/missing titles and call-site identities,
  marker true/false states, alert timestamps/messages, `na` values, and source changes after script
  edits.
- Test that columns sharing a script configuration share a run, while distinct configurations do
  not.
- Test that historical alert events are displayed as scan data without triggering notifications or
  webhook delivery, and that no-event and failed-run states remain distinct.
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
- A column with its own id, script-run reference, typed source reference (numeric plot, marker, or
  alert call site), optional display name, and order.
- Pure validation/reconciliation helpers for duplicate instrument rows, dangling references,
  removed scripts, and missing or ambiguous outputs.

Do not put candles, network handles, `ExecutionController`s, UI state, or cached numeric results in
the persisted model. Results are derived and should be recomputed after restore.

### Pine compiler and runtime — `pine/`

Prefer no Pine language or interpreter changes for the first release. `VisualOutput` already
contains numeric `PlotOutput` series, per-bar marker and arrow outputs, and recorded `AlertEvent`s.
The scanner adapter can turn these into a small, typed set of selectable sources:

- Numeric plot: sample the newest evaluated bar. Report `na` at that bar instead of backfilling an
  older value.
- Marker/arrow: sample the latest confirmed bar and expose its text, character, or direction when
  present. Do not promote a marker from the forming bar or search backwards for an older marker.
- Sample the script values on the bars that produced them, not their rendered positions after
  `offset` or `show_last`; see the projection contract below.
- Alert: associate each event with its script call site, then expose the latest event time and
  message. Retain `is_realtime` and `is_confirmed` internally so historical, developing-bar, and
  confirmed events are not conflated.
- Treat each distinct script configuration as one Pine execution for each instrument. Several
  value, marker, and alert columns can read the same execution result.
- Keep Pine-specific input/output types inside the Pine/host boundary; `model/` must not depend on
  runtime-only types.
- Run with each instrument's `SymbolInfo`, the table timeframe, and that script configuration's
  inputs. Preserve normal compile and runtime diagnostics, including `na` values and no-event
  outcomes.
- Match saved source references to current outputs explicitly. If a script edit removes a source
  or makes the match ambiguous, report an unresolved column instead of binding a different plot or
  alert call site.
- Account for imports and `request.*` calls through the existing library registry and security-data
  provider. Such calls run as part of background execution and can add provider load.

Only add Pine-layer work if a prototype proves the existing output metadata cannot support reliable
selection or remapping. Exposing arbitrary local variables or deriving strategy trade/position
signals is separate scope unless explicitly selected for the first release.

### Market data and background work — `service/`

Reuse `service::fetch_klines`, normalization, candle caches, supported-timeframe planning, provider
errors, and work-queue/rate-limit lanes. Do not add a scanner-specific candle cache or duplicate
provider abstraction.

- Fetch enough history to warm up each selected script, subject to provider history limits.
- Bound concurrent requests and use the established provider lanes. Avoid unbounded fan-out per
  cell or bypassing provider-specific throttling.
- Keep provider errors typed through the host so unsupported intervals, missing credentials, rate
  limits, and unavailable markets can be displayed meaningfully.
- Use REST for historical warm-up and reconciliation; integrate the existing live candle feed and
  folding helpers for streamed venues. Use provider-paced REST refresh where a stream is not
  available or is unhealthy. Scope demand to visible scanners.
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
- Deduplicate work for columns referencing the same script configuration. Map plot series,
  marker/arrow series, and alert events to their stable column sources and publish only the selected
  latest values/states needed by the table where practical.
- Tag requests and results with a generation or equivalent identity. Discard stale completions
  after configuration changes, and cancel work when a tab closes.
- Publish independent row/column states so a failed symbol or script does not erase successful
  results. Keep no-signal/no-event distinct from failures; never turn failures into blank or
  success-shaped cells.
- Treat `AlertEvent`s as read-only results. Historical replay or refresh must never invoke alert
  notifications, create an armed subscription, or enqueue webhook delivery. Live alert delivery
  remains with the existing Pine subscription host and is not part of this table feature.
- Suspend periodic refresh and release live demand while the scanner is not visible, retaining its
  last snapshot for when it is shown again.

### App and tab lifecycle — `app/`

Integrate the scanner as a first-class `TabContent` variant, consistent with the existing special
tabs:

- Add its content, title, and icon to tab dispatch; render it through the normal tab-window path.
- Construct the host with required app services and script-library access, then give the tab a
  narrow handle to it. Keep scanner presentation and configuration per tab.
- Route UI actions through app/host commands: open/close, add/remove instrument, add/remove/reorder
  typed columns, change script/input/timeframe, and refresh.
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
- Use the existing saved-script library for script selection, followed by a source-family/output
  picker populated from that script's Pine outputs. Group numeric plots, markers/arrows, and alert
  call sites; show titles and disambiguate duplicates with output identity or source context.
- Keep instrument labels and output headers readable while scrolling; measure actual content rather
  than guessing menu widths or control sizes.
- Format finite numbers with shared formatting conventions. Render marker state and alert message
  as concise text; show `na`, no signal, no event, missing source, stale/loading, and failures as
  distinct states, with a way to inspect actionable error detail.
- Do not show a historical alert as a newly fired notification. The table may display its timestamp
  and message; live delivery and webhook controls belong to the existing alert flows.
- Design empty, no-script, no-instrument, loading, partial-result, all-failed, and large-table
  states. Use bounded or virtualized rows if measurements show full-table rendering is too costly.
- Provide accessible labels and keyboard operation for column and instrument management.

### Cross-layer data flow

```text
UI action
  -> app/tab command
  -> scanner host updates pure model configuration
  -> service warms candle history and supplies bounded live updates
  -> Pine ExecutionController runs per instrument/script configuration
  -> host maps plot, marker, and alert outputs to typed columns and publishes row states
  -> UI renders the latest snapshot
  -> app session saves configuration through Store
```

The UI receives snapshots and emits actions; it does not reach around the host to call services or
persistence. The host returns typed run/provider outcomes rather than formatting user-facing
strings itself.

## Implementation specification

### Repository integration map

The paths below are the intended first implementation points. Confirm module placement against
`layout_tests.rs` before creating directories, and keep tests beside the code they protect.

| Layer | Planned files / integration points |
| --- | --- |
| Pure configuration and reconciliation | `src/model/pine/scanner.rs`, `src/model/pine/mod.rs` |
| Pine output projection and alert summary | `src/pine/runtime/` session/execution code and tests; no UI or service imports |
| Scanner orchestration and workers | `src/host/pine/scanner/mod.rs`, `worker.rs`, `outputs.rs`, `tests.rs`; register under `src/host/pine/mod.rs` |
| Candle transport | Reuse `src/service/live/mod.rs`, `src/service/mod.rs`, and `service::fetch_klines`; change service code only if the host cannot use an existing provider capability |
| Tab creation, rendering, restore and save | `src/app/tabs.rs`, `src/app/session.rs`, `src/app/mod.rs`, `src/app/commands.rs`, `src/app/window.rs` |
| Scanner controls and table | `src/ui/pine/scanner/` (view, source/profile picker, table and focused UI tests); register in the nearest existing parent module |
| Architecture and release information | `docs/architecture/modules.md`, `docs/architecture/pine.md` if runtime contracts change, all affected `assets/locales/*.po`, one `changes/` fragment, and a documentation-site PR when shipping |

`src/model/pine/instance.rs` already defines serializable `StoredInput`; `LocalScript` has a stable
script id; and `ScriptStore` is file-backed. Reuse these contracts rather than adding another
input format or copying source files. Do not rescan the script directory or read SQLite from a
per-frame UI path.

### 1. Configuration, source discovery, and restoration

- Add a scanner domain module with `ScannerConfig`, `InputProfile`, `Column`, and a tagged
  `ColumnSource` (`NumericPlot`, `Marker`, `Arrow`, `AlertCondition`, `AlertCall`). Profiles have a
  tab-local ID, saved script ID, source revision snapshot, name, and typed overrides using the
  existing `StoredInput` representation. Columns have a tab-local ID, profile ID, source selector,
  and optional label; vector order is display order. Use venue-qualified `InstrumentId`, not
  display text, for row keys and duplicate checks.
- Adding a column through an existing profile does not change its inputs. Editing a shared
  profile explicitly affects every referencing column; duplicating it makes independent inputs.
  Deleting a referenced profile requires confirmation and removes those columns in the same
  configuration change. Renaming profiles or columns never invalidates a run. Reconcile input
  overrides against the current schema: surface removed or incompatible overrides for review rather
  than silently running with defaults.
- Offer only stock and crypto instruments supported by candle history in the existing picker.
  Reject prediction markets, synthetic dashboard cards, and instruments whose venue cannot supply
  candle data with a clear, localized reason. Do not create another venue/symbol grammar.
- Build a source catalog from the compiled saved script without requiring an instrument to run
  or an alert to fire. Reuse the existing [alert call discovery](../src/pine/builtins/alert/call.rs)
  and use compiler-resolved call sites for plot/marker outputs, so similarly named user functions
  do not become selectable builtins. Prototype the mapping from compiler site to runtime output
  ID; if necessary, expose that mapping from the compiler rather than inferring from titles or
  array order. Initial selection is limited to call sites in the main script; imported libraries
  can still participate in evaluation.
- Persist the source kind, saved revision and revision-local site, a normalized call fingerprint
  with enclosing context, and a display hint. On unchanged source, use the exact typed site.
  On changed source, rebind only an unambiguous fingerprint match; otherwise keep the column
  and require explicit reselection. Never use title, line number, or ordinal alone as a fallback.
- Add a scanner-specific tagged session payload through [the tab session](../src/app/session.rs),
  retaining unknown rows on downgrade. Restore configuration only; resolve saved scripts and
  compute fresh results when the tab becomes visible. Missing scripts and unavailable columns
  stay editable. No SQLite schema or sync change is expected.

### 2. Candle ingestion and scheduling

- In the scanner host, maintain one candle series per `(InstrumentId, Timeframe)` and put its
  immutable snapshots behind shared references. Bootstrap from the existing fetch service and
  warm up with a proposed 500-bar request; show the actual evaluated coverage when history is
  shorter. Do not claim full-history parity with charts loaded with more data.
- Create one scanner-feed coordinator shared by all visible scanner tabs. Union their active
  instruments by `Listing` and native base interval, and hold at most one scanner feed per group;
  never open a socket per row, column, or input profile. Reuse
  [`LiveFeed`/`LiveInbox`](../src/service/live/mod.rs), the provider's listing plan, and existing
  folding/merge rules. Chart workspaces currently own their own feeds; do not claim cross-sharing
  with charts unless a separate shared-feed refactor is proven necessary.
- Bootstrap history asynchronously. Drain the bounded, coalescing inbox while fetch is in flight,
  normalize and merge by candle open time, and ensure updates received after the fetch began win
  over an older REST snapshot. Detect a stale stream from data age or a candle gap; the existing
  feed reconnects with backoff. Reconcile via REST after a gap or inbox overflow before marking
  affected rows current. Use provider pacing/backoff for venues without candle streams; quote-only
  feeds are not candle sources.
- For REST-polled venues, treat returned forming candles as intrabar updates. If a venue returns
  only closed candles, expose the latest closed value and polling freshness; do not fabricate
  tick/realtime semantics. Show `Streaming`, `Polling`, `Stale`, or `Unavailable` independently
  from each Pine cell's result state.
- Keep one controller per instrument and distinct effective script configuration. Key it by
  script ID, source/import revisions, effective inputs, row identity, timeframe, and other inputs
  visible to Pine (including symbol metadata and theme when applicable). Identical effective
  profiles may share a run even when named differently. A column edit reprojects cached outputs
  where possible; an input or source edit only invalidates affected runs.
- Give fetches and worker results a configuration generation plus candle revision. Bound work:
  at most one in-flight run per key; coalesce repeated ticks on the **same** bar to its newest
  snapshot. Preserve the close and bar-open transition across coalescing; when the backlog
  crosses multiple bars, reconcile/replay history rather than skipping them. Reject obsolete
  results before publishing, but allow an in-order result while a newer tick is pending so a
  busy feed cannot starve the table. Drain neither unbounded tick queues nor CPU work on a frame.
- Drive the [execution controller](../src/pine/runtime/execution.rs) with an explicit clock,
  the table's target timeframe (not the stream's base interval), and the feed's settlement policy,
  including a timed wakeup
  when the last bar can settle without another tick. Apply its confirmation rule consistently to
  plots and markers. Avoid dropping the head of the history each tick, which would force
  repeated rebuilds; retain an execution window beyond the initial warm-up and amortize rebases
  under a bounded retention policy. Record the oldest retained bar and coverage span so alert
  “no event” means only that none was found in evaluated history. Reconcile corrections that
  require replay and mark results stale while rebuilding.
- When no scanner viewport shows the tab, drop candle demand, stop polling, cancel queued work,
  and keep the visible snapshot marked stale. On resume, reconcile data before reporting current
  values. Test both closing and moving a tab between windows.

### 3. Projection and alert semantics

| Source | Sample | Cell result |
| --- | --- | --- |
| `plot()` | Newest evaluated bar, including the forming bar | Numeric value or `na`, bar time, provisional flag |
| `plotshape()` / `plotchar()` | Latest confirmed bar | Present with optional text/character, or no signal; bar time |
| `plotarrow()` | Latest confirmed bar | Up/down from a nonzero signed sample, or no signal; bar time |
| `alertcondition()` / `alert()` | Last recorded event for that site in evaluated coverage | Rendered message, event bar time, and historical/confirmed/provisional status; otherwise no recorded event |

- Prototype a narrow scanner output adapter over the Pine execution state. Use unshifted values
  indexed to the actual input bars; presentation transforms can hide a signal or shift a forming
  value into a closed bar. Keep existing chart output unchanged. If `VisualOutput` only exposes
  transformed series, add opt-in raw projection, not a second interpreter.
- Do not rely on the shared capped alert tail to claim there was no event for a chosen source.
  Prototype coverage with more than 200 events. If needed, add an opt-in observer in the Pine
  runner that keeps the latest confirmed event per observed site and a separate provisional
  event for the current tick. Feed it during history replay as well as live execution, preserving
  runtime frequency rules. Replace provisional output on rollback and rebuild summaries on
  history correction or run reset. A later tick may retract a provisional cell; it must not
  erase the last confirmed event. A failed run must not present a partial summary as complete.
- Keep scanner runs out of alert mode and out of the delivery/subscription host. With or without
  a live event, scanner code must not arm alerts, publish notifications, or enqueue webhooks.
  Scripts gated on `barstate.isrealtime` may have no event during backfill; the scanner cannot
  reconstruct missed intrabar events after restart.

### 4. Input profiles and source-specific behavior

- Read each script's compiled `InputSchema` once per source revision. Initialize a new profile
  from script defaults; render compatible controls using existing Pine input widgets and persist
  changes as `StoredInput` overrides. Missing overrides mean the script's current default.
- Validate type/range changes on script edits against the fresh schema. Keep invalid saved values
  visible as a profile warning and require correction or reset; do not silently discard them.
  Interactive chart-point inputs requiring user placement are unsupported in the first release:
  disable them with an explanation rather than inventing a value.
- Execution deduplication uses the effective input map after defaults and overrides are resolved,
  plus script id/source/import revisions, instrument, timeframe, symbol context, and every other
  runtime-visible input. Profiles with equal effective inputs may share execution even if their
  names differ; different values must not share a run.
- Populate the source picker from a compile/catalog result, not live cell output. A source may be
  added when there are no instruments or while every row is loading. Do not infer identity from
  display names, labels, or output vector order.

### 5. UI integration, capacity, and release gates

- Add a discoverable tab entry on all supported desktop platforms. Reuse market/watchlist picking
  for eligible stock and crypto instruments and the Pine input controls for compatible inputs.
  Configure a column without waiting for any row to compute. Show the profile on each column
  header so two instances of the same indicator are distinguishable.
- Keep the symbol and header in view while scrolling and virtualize rows. Use the same bar-time
  formatting as other app tables, expose the last successful data time and stream/polling mode
  per row, and keep stale, loading, `na`, no signal, no event, unresolved source, and failed run
  distinguishable. Translate labels and accessibility text through [localization](localization.md).
- Benchmark before locking limits. Proposed first-release gate: 25 rows, three effective profiles,
  12 columns, and 500 bars per row on a recorded reference machine. With a deterministic fake
  feed and ordinary Pine fixtures, target p95 scanner frame work under 8 ms and p95 candle-receipt
  to cell publication under 500 ms after warm-up; measure provider delay and cold start separately.
  Verify sustained updates do not increase retained jobs or candle history without bound. Use
  measured results to set explicit capacity limits and show a clear message when one is reached.
- Deliver in order: prove source binding and raw/alert projection with fixtures; build a one-row
  vertical slice with two profiles; integrate live merge, settlement, and visibility; add the full
  picker/table and session restore; then run targeted integration, layout, and live smoke tests.
  Include a changelog fragment and user documentation when shipping the feature.

### Delivery phases and exit criteria

1. **Runtime/source feasibility spike.** With fixture scripts, prove call-site identity maps
   deterministically to `VisualOutput` ids, raw marker samples can be read at the confirmed bar
   despite display offsets, and alert summaries can report the latest event per site past the
   runtime's 200-event retained tail. Confirm realtime tick rollback can replace provisional
   events without losing the last confirmed event. Stop and revise the projection contract if any
   proof requires a second interpreter.
2. **Model/session vertical slice.** Implement config/profile/typed-source serialization and
   reconciliation; add scanner tab restore/save while preserving old and unknown tabs. Exit when
   old session fixtures still decode and a new scanner restores editable with no computed results.
3. **One-row execution and live data.** Implement one instrument, two input profiles, async warm-up,
   one feed coordinator, live/polling fallback, and plot/marker/alert cell publication. Exit when
   deterministic tests cover bootstrap/live races, bar close, stale-result rejection, and no alert
   dispatch.
4. **Multi-instrument host and capacity.** Add bounded concurrent runs, partial row failures,
   source invalidation, visibility-driven feed demand, profile/column changes, and capacity
   benchmarks. Exit only when the proposed 25-row/3-profile/12-column fixture meets recorded
   performance and memory bounds or the advertised limits are reduced.
5. **Finished UI and release.** Add instrument/source/profile controls, table scrolling, accessible
   keyboard interaction, all cell states, both themes, persistence lifecycle, localization, and
   visual captures. Finish with targeted checks, app smoke test, changelog fragment, and user-doc
   pull request.

### Tests by boundary

- **Model:** serialization round trips, typed-column ordering, reference validation, duplicate
  handling, profile clone/delete, input pruning/type mismatch, and missing/ambiguous source
  reconciliation.
- **Pine adapter:** latest plot/marker/arrow extraction, timestamps and offsets, `na`, empty series,
  alert call-site identity, historical versus realtime event metadata, and source changes; no new
  interpreter behavior unless the implementation adds one.
- **Service/host:** fake candle sources for concurrency limits, provider errors, script-run
  deduplication, partial results, cancellation, stale generations, refresh/visibility behavior,
  and proof that scan results never trigger alert delivery. Cover REST/stream races, folded candles,
  reconnect/replay, timed close without a new tick, and sustained latest-wins scheduling.
- **Live projections:** one fixture where an intrabar plot changes while its marker stays on the
  prior closed bar; one where a provisional alert retracts and the last confirmed event remains;
  and one where a busy alert site cannot evict a different site's last event from the summary.
- **Store/app:** old session rows still decode, the new tab restores with its configuration, missing
  scripts remain recoverable, unknown future tab rows survive a save, and tab data stays
  device-local.
- **UI:** table layout, controls, empty/loading/error states, keyboard behavior, and visual checks at
  narrow/default sizes in both themes.

## Effort estimate

These are rough engineering estimates for one engineer; they are not calendar commitments.

- **Single-script table:** approximately **4–6 engineer-weeks**, with columns selectable from that
  script's plotted outputs.
- **Snapshot-only reference scope:** approximately **6–9 engineer-weeks** for numeric, marker,
  and alert columns across multiple scripts.
- **Specified first release:** approximately **9–14 engineer-weeks** with intrabar streaming and
  REST fallback, multiple profiles per script, reliable alert summaries, and the performance and
  verification work above. Reassess after the projection and live-feed prototypes.
- **Beyond this scope:** alert delivery, strategy trade/position signals, much larger instrument
  lists, advanced filtering/sorting, export, and cross-device sync require separate estimates.

The Pine engine already exposes numeric plots, markers/arrows, and alert events. The primary effort
and risk are multi-instrument data orchestration, execution workload and provider limits, mapping
different output semantics into understandable cells, resilient saved column references, and a
usable table at realistic sizes. See the [Pine guidance](agent-guides/pine.md) and
[alerts and webhooks guidance](agent-guides/alerts-webhooks.md) for runtime and delivery boundaries.
