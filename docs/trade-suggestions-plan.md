# Pine trade suggestions

## Proposed first release

Let a Pine indicator or strategy publish a trade setup for the market and timeframe it evaluates. A dedicated **Trade Suggestions** panel on the right of the chart shows active setups and the history of accepted, expired, and dismissed setups. Every suggestion has an entry reference, stop loss (SL), take profit (TP), and an entry window defined by the script. The entry window closes as soon as the script invalidates the setup or a configured time or bar limit runs out.

Start with confirmed candles on standard time-based charts and an explicit **Accept** action that records the user's decision and opens a prefilled Paper ticket when the setup remains eligible. An accepted setup can also reopen the ticket from history while its entry window is still valid. Paper Trading owns submission, fills, and protection after submission. Live broker routing, automatic orders, intrabar suggestions, and monitoring while the app is closed are outside the first release.

When a feed update is being evaluated or saved, Accept remains available for a monitored suggestion with a valid or renewing freshness proof. A click waits for that update and then rechecks the committed cursor, entry window and feed before recording acceptance. If the update invalidates or expires the suggestion, the decision is not recorded.

### How someone uses it

1. Apply a compatible Pine script to a chart. Open **Trade Suggestions**, select **Enable suggestions** for the script instance, and review its existing Pine inputs. A newly applied script starts with suggestions disabled.
2. When a confirmed candle triggers a valid setup, the panel shows the strategy and setup name, listing, timeframe, side, entry type and price, SL, TP, and the remaining entry window. Expand the row for the signal timestamp, why the setup appeared, and the effective rules and indicator inputs.
3. Choose **Accept** to save the setup in **History → Accepted** and open its prefilled Paper ticket, or **Dismiss** to remove it from the active list and keep a decision record. Acceptance remains recorded if the ticket cannot be opened. A setup left active moves to **History → Expired** with its reason and time when its entry window closes.
4. Review the prices, enter size, and confirm through the standard Paper flow. A still-valid accepted entry can reopen its Paper ticket. The history links to the resulting order and displays the Paper engine's status when available. It keeps both the suggested terms and the actual submitted terms if the user edited them.

## What the repository supports today

| Existing path | Implication for the feature |
| --- | --- |
| [Pine strategy broker](../crates/pine/src/strategy/broker.rs) and [Pine Studio trade report](../src/pine_studio/drawer/trades.rs) | Strategy orders and fills represent simulation. Some scripts only compute exits from a simulated position after it opens. The proposal needs entry and both exits as of the signal, so an existing strategy opts in with an explicit output. Share calculation variables with `strategy.entry()` and `strategy.exit()` where appropriate. [TradingView strategy execution](https://www.tradingview.com/pine-script-docs/concepts/strategies/) |
| [Pine input editor](../src/pine_studio/inputs.rs) and [scanner output projection](../crates/pine/src/runtime/scanner.rs) | The editor's source choices currently cover chart price and volume series. The scanner already exposes typed numeric Pine plots and stable output identities. Reuse those foundations for a later step that binds a strategy source to an indicator already on the chart. [TradingView source inputs](https://www.tradingview.com/pine-script-docs/concepts/inputs/#source-input) |
| [Chart runs](../src/host/pine/chart/mod.rs), [execution controller](../crates/pine/src/runtime/execution.rs), and [independent Pine subscriptions](../src/host/pine/subscription/mod.rs) | Chart runs provide script instance and series context. Subscriptions already show how to apply feed-aware candle settlement, contain runtime errors, and suppress warm-up and replay events. Reuse the controller and market demand, with an ordered output dedicated to suggestions. |
| [Workspace right-side docks](../src/workspace/mod.rs), [trade sheet](../src/workspace/trade/sheet.rs), [trade draft](../src/trading/draft.rs), and [Paper backend](../src/trading/paper/backend.rs) | Add a sibling dock for suggestions and route a user-initiated Paper handoff through the workspace. The draft already carries separate protection prices, and the backend validates and previews them. The [chart bracket plan](chart-trade-bracket-plan.md) describes the existing pending-entry and working-bracket paths. |

## Pine contract

Add an opt-in DegenView Pine extension, provisionally `degenview.suggest()`, to both `indicator()` and `strategy()` scripts. Evaluate it at top level once per rule on each bar. The compiler should expose the declared rule IDs and help the editor flag duplicate IDs, unsupported argument types and calls in conditional scopes. The extension records typed bar observations and has no access to accounts, order submission, notifications, or webhooks. Existing Pine semantics stay independent, including Pine Studio backtests of scripts that also publish suggestions.

| Argument | Proposed semantics |
| --- | --- |
| `id`, `side` | Literal rule ID unique within the script and direction (`"long"` or `"short"`). Use separate IDs for separate long and short setups. A strategy may declare multiple rules. |
| `trigger` | Boolean series. A false-to-true edge on eligible confirmed bars creates a setup when `valid` is true. Historical evaluation seeds the edge detector. A persistent true condition creates one suggestion. A new edge while the rule already has an unresolved entry window is consumed without extending or replacing it. The rule rearms after observing false, then a later true. |
| `valid` | Boolean series expressing whether a fired setup is still eligible. A cross can be `trigger` while an ongoing trend, a price range, or a session filter is `valid`. A confirmed false ends the entry window. A missing or failed evaluation is tracked separately as unavailable. |
| `entry_type`, `entry` | Start with `"limit"` and `"market"`. For a limit, `entry` is the proposed order price. For market, it is the signal's reference price. The ticket uses the current Paper quote for a market order. |
| `stop_loss`, `take_profit` | Required absolute prices in the listing's quote unit. A script can derive them from ATR, percentage, ticks, or other Pine inputs. Freeze the values from the triggering bar. Validate finite prices, instrument domain and increments, and strict ordering (`SL < entry < TP` for long and `TP < entry < SL` for short). Show off-increment prices as a strategy or ticket error and preserve the original values for inspection. |
| `ttl_minutes`, `max_bars` | Positive minutes, positive confirmed bars, or both. Zero disables either bound. At least one bound must be enabled. Start with a proposed default of 30 minutes and disabled bar limit when omitted. Enforce bounded values and check overflow. The first configured bound to run out ends the entry window. |
| `reason` | Optional bounded plain text for the setup detail. The app supplies localized status and errors. The script supplies its rationale. |

Prices, expiry inputs, and rationale are captured when a suggestion is published. Later bars update its entry eligibility. The app checks the proposal against the captured strategy identity, listing, and price units, then checks current Paper rules again at ticket review. Quantity remains a user choice in the ticket. An optional price-distance reward/risk ratio is computed from the three proposed levels when the stop distance is positive.

### Example script for the prototype

This example exercises the contract with an EMA cross and an ATR-based bracket. The signature is proposed and should be tested as a fixture once implemented.

```pine
//@version=6
indicator("EMA setup example", overlay = true)
src = input.source(close, "Signal source")
fastLen = input.int(9, "Fast EMA length", minval = 1)
slowLen = input.int(21, "Slow EMA length", minval = 1)
atrLen = input.int(14, "ATR length", minval = 1)
stopAtr = input.float(1.0, "Stop distance in ATR", minval = 0.1)
targetAtr = input.float(2.0, "Target distance in ATR", minval = 0.1)
ttl = input.int(30, "Entry window in minutes", minval = 0)
bars = input.int(3, "Entry window in bars", minval = 0)

fast = ta.ema(src, fastLen)
slow = ta.ema(src, slowLen)
atr = ta.atr(atrLen)
entry = math.round_to_mintick(close)
stop = math.round_to_mintick(entry - atr * stopAtr)
target = math.round_to_mintick(entry + atr * targetAtr)
ready = not na(atr) and not na(fast) and not na(slow)
crossed = ta.crossover(fast, slow)

plot(fast, "Fast EMA")
plot(slow, "Slow EMA")
degenview.suggest("ema-long", side = "long", trigger = ready and crossed,
    valid = ready and fast > slow, entry_type = "limit", entry = entry,
    stop_loss = stop, take_profit = target, ttl_minutes = ttl, max_bars = bars,
    reason = "Fast EMA crossed above slow EMA")
```

On a five-minute chart, a signal closing at 10:00 with these defaults remains eligible through at most three subsequent confirmed candles. If the trend condition is first false at 10:10, the setup expires on that confirmation. If the condition holds and the 10:15 candle settles normally, the bar limit wins. If subsequent candles stop arriving, the 10:30 wall-clock deadline still applies.

### Using the indicators already on the chart

1. **First vertical slice.** Let the same script calculate, display and use its indicators with the chart instance's existing Pine inputs. This supports built-in Pine series and `ta.*` calculations that the user can see in the chart output. Enable suggestions through the panel or the compatible script's chart menu.
2. **Direct binding slice.** Let an author expose an `input.source()` that the user can bind to a numeric output from an indicator already applied to that chart. Start with unshifted numeric Pine plots and supported built-in series such as the workspace EMA. Store the indicator instance and output identity, validate the market, timeframe, session and chart type, and align by candle timestamp. Pass the time series, including historical values and `na`, to Pine so `[1]`, crossover, and warm-up work. Pull confirmed values from the provider or upstream run before evaluating the dependent rule. Display offsets, crosshair values, markers, and legend formatting stay in the renderer.
3. **Dependency rules.** Evaluate upstream producers first, detect cycles, and share their computation when execution context and confirmation match. A deleted output, version mismatch, insufficient warm-up, or evaluation failure blocks the rule with a reason. Require explicit rebinding. A hidden plot can remain a data dependency while an enabled suggestion references it. A drawing, script table, arbitrary internal variable, or marker requires a separate typed interface.

### On-demand historical scans

The suggestions panel offers Current, 100, 1,000, 5,000 and 10,000 bars as a segmented selection. Current retains live monitoring; selecting a range and pressing Scan evaluates the selected chart's enabled suggestion scripts in the background. Historical results remain separate from the live ledger. Accept records a local historical decision even when the signal expired, preserves its expiry, and opens a prefilled Paper ticket for manual review. Orders from that ticket use the regular Paper path and are not linked to the historical decision. The panel reports the requested and available bar counts, rejected signals and errors, and offers cancellation; a window that cannot be established is marked unknown. The scan accumulator reconstructs windows without writing to the live ledger; a separate Pine executor drains observations in 512-bar chunks and checks for incomplete output. A cancellable background job validates a supplied chart snapshot's settled candles and calendar continuity. Workspace orchestration selects the focused chart's enabled, saved script instances and discards results if their context changes. Scans currently use only candles already held by the chart; fetching deeper history and numerical progress remain to be done.

Gate direct bindings on the research spike. A confirmed chart bar can still read provisional higher-timeframe data inside `request.security()`. Start with chart-series and same-timeframe dependencies. Block unproven secondary requests and viewport-dependent rules in the suggestion path until their inputs can be checked for confirmation and stable execution. The script can still run normally for chart display. [TradingView repainting and secondary data](https://www.tradingview.com/pine-script-docs/concepts/repainting/#repainting-requestsecurity-calls)

## Lifecycle and history

Keep the user's decision separate from the entry window and any order state. This lets **Accepted** remain accurate when a setup expires before the user places an order.

| Event | Decision and history | Entry eligibility |
| --- | --- | --- |
| Eligible trigger on a confirmed live candle | Save as **Active** and publish after persistence. | Open. |
| User accepts | Move to **Accepted** with timestamp and the original terms. A repeated click returns the same result. | Remains open until the strategy or a bound ends it. |
| User dismisses | Move to **Dismissed** with timestamp. | End the entry window. |
| Rule invalidates or a bound ends | Active moves to **Expired**. Accepted stays **Accepted** and records when and why its entry window closed. | Close. Clear any pending review associated with the suggestion. |
| Data becomes stale, strategy errors, or replay begins | Show paused/unavailable status with the last eligible observation time. Close the window as **Monitoring interrupted** if continuity cannot be proven before resuming. Decisions and history remain visible. | Block new acceptance and ticket submission while unavailable. Time deadlines still apply. |
| User confirms a Paper order | Remain **Accepted**, with the linked Paper account and parent order ID. Show working, partial, filled, cancelled, expired, or rejected when the Paper ledger reports it. | Prevent a second submission from the same suggestion. Subsequent suggestion expiry never manages an already-submitted order. |

- Measure elapsed time from the signal candle's close timestamp using the app clock in UTC. Also store when the signal was observed, so feed or processing latency is visible. An observation that arrives after its deadline cannot create an actionable row. Count only distinct subsequent confirmed candles on the configured market session. Wall time runs across session closures and downtime. Evaluate validity when a candle is confirmed, and apply wall-clock deadlines independently of market ticks or panel repaint. Authors who want a price move to invalidate a setup can include it in `valid`. A touch of an entry, SL or TP level on the chart carries no order or fill semantics at this stage.
- Advance confirmed bars in candle order and persist a high-water cursor. At the point an action claims eligibility, process available lifecycle updates, check run freshness, and reject at or after the deadline if the entry window is closed. Make expiry reason selection deterministic by effective event time, with wall-clock deadline, bar limit, then invalidation as the tie order. Record the effective time and when it was processed.
- History, backfill, replay, and restart warm-up may rebuild calculation state. They publish no live suggestions and rewrite no final decisions or frozen signal terms. Recheck remaining entry windows before exposing actions on restart. If a scheduled bar was missed or a candle sequence cannot be verified after a gap, close the previous window with the interruption reason. Resume fresh emission once the run has a live baseline and observes a new eligible edge. Distinguish an expected market closure from a missing data interval using the session calendar.
- Apply source, input, dependency, market, timeframe, or session changes as new execution revisions. Retire windows from the old revision with the specific reason, discard stale worker results, and preserve earlier history. Cosmetic changes such as plot color and panel width have no effect on the execution revision. An invalid Pine Studio edit leaves the previous saved source and its running configuration available until the user applies a valid revision.

## Right-side panel

- Add a resizable **Trade Suggestions** right dock with **Active** and **History** views. Use a neutral chart-toolbar toggle and the existing workspace panel conventions. On narrow windows, share the right-dock space with other optional right-hand views through a panel selector. Keep the chart and its price scale usable when the order ticket or watchlist is open.
- Default **Active** to the focused chart with an **All charts in this workspace** option. Include strategy and market filters when needed. Rank active rows by nearest deadline where known, then newest signal, with stable row identity during countdown updates. Show both bars remaining and the elapsed-time deadline if configured. Explain when acceptance is paused, awaiting confirmation, or unsupported.
- Default **History** to newest first, with status, strategy, market, timeframe, and date filters. Query device-wide history so users can also view setups from removed scripts and closed charts. Each expanded row shows the original setup, timestamps, reason for expiry or dismissal, the acceptance decision, and any linked order. Provide an **Open chart** action when the listing is still available.
- Supply distinct empty, warming-up, monitoring-paused, invalid-script, delayed or unsupported-feed, and store-error states. Keep usable history visible when one strategy fails. Use keyboard navigation, state labels in addition to colour, flat styling, and `tr!`/`tr_n!` with all locale catalogs. Format timestamps and quote-currency prices using existing helpers. Verify narrow windows and `en-XA` in light and dark themes. [UI style](agent-guides/ui-style.md) · [Localization](localization.md)

## Engineering design

1. **Pine runtime.** Add a compiler signature, rule metadata, typed diagnostics, and an opt-in per-bar observation buffer. Capture only scalar values. Publish the observation for a successful, eligible confirmed close after the runtime commits the bar, and coalesce repeated evaluation of the same bar. Discard provisional observations, failed-bar outputs, and history/replay publications. Expose a bounded committed batch plus continuity metadata. A latest-value snapshot is insufficient because it can lose intervening validity changes or edges. Keep the normal chart and backtest paths free of suggestion work when disabled.
2. **Host and market data.** Give the app-owned suggestion host a run per distinct enabled configuration, keyed by stable strategy instance/revision plus canonical listing, timeframe and session. Reuse chart market demand and the subscription path's datasource delay and settle semantics, and use the existing script work queue. Prefer a shared controller only if chart and suggestion runs use identical settled inputs and ordered delivery. Otherwise use a suggestion-specific controller that shares the candle feed. Carry configuration generation, completeness, freshness, and the committed bar cursor back from workers. Closing the dock keeps armed runs active while their chart workspace is visible. Hidden or closed chart tabs follow the existing suspension policy, release demand, and surface monitoring gaps. Keep elapsed-time expiry and persisted history available app-wide. Start with standard time-based OHLC, current feeds and Paper-tradable listings. Delay or unsupported chart types show eligibility diagnostics. [Tabs and state](agent-guides/tabs-state.md) · [Market data](agent-guides/market-data.md)
3. **Domain and storage.** Put suggestion transitions in a pure app model. Persist device-local definitions and enabled state, run cursors, and a queryable suggestion ledger through `Store` with idempotent schema creation and explicit sync policy. Keep dock visibility and width in workspace presentation state. Use stable IDs for strategy instances that survive tab restore and detach. A copied chart gets a new identity and starts with monitoring disabled. Store the source and dependency revision identities, effective Pine inputs or their immutable revision record, instrument and session, rule ID, signal candle, prices and units, expiry terms, decision and entry-window timestamps/reasons, and optional order linkage. Index history by status, strategy, listing and recency. A unique identity on instance/revision/listing/timeframe/session/rule/bar and an atomic cursor-and-ledger transaction make retries and duplicate frames harmless. Keep high-water state independent of history pagination. Classify the records as device-local. Use worker writes and change-cached reads. Surface failures without converting unreadable history into empty data. [Storage guidance](agent-guides/storage.md)
4. **Workspace and Paper ticket.** Handle panel actions through the workspace. An accepted setup can stage a `TradeDraft` with the original market, side, price and protective levels. Bind the draft to suggestion ID, validity revision, Paper account and chart context. Closing the ticket or navigating away leaves the acceptance decision. Recheck validity and quote/rules at review and submission, require both protection legs for the linked submission, and prevent fallback to another venue or order class. Paper decides if a fresh executable reference, size, account state, side and protection levels are supported. Surface an explicit review of the final values, including changes to the draft, before submission. A linked submission checks the decision, deadline, current validity, and unused order link at a serialized commit point. Persist the Paper parent, its protective children and the suggestion linkage as one store transaction through the existing Paper host boundary. Prototype that seam before wiring the ticket. On failure roll back the mutation and keep the acceptance. On success use the Paper ledger to display parent and leg outcomes where they are attributable. Avoid inferring fills or exits from chart candles, and keep the linked order reference when the account or order is unavailable. [Paper host](../src/host/paper/mod.rs) · [Paper store](../src/store/paper.rs)

## Delivery order and acceptance checks

### Spike findings

- `ExecutionController::catch_up` can execute several settled closes in one update. It rebuilds
  history separately and suppresses delivery during that rebuild. Capture observations only after
  `Session::execute` succeeds, retaining each confirmed close in order and carrying rebuild and
  continuity information to the consumer. A chart's current output alone cannot provide this.
- `Store::in_transaction` can wrap `save_paper_trading`: the latter uses a nested savepoint. The
  `a_failed_suggestion_link_rolls_back_the_paper_order_and_sync_intent` test exercises a real Paper
  order and sync tracking, then fails a simulated link write and checks that both roll back. This
  established the transaction seam. The Paper host now uses the real link transaction; ticket
  integration remains.
- Paper account takeover and snapshot persistence now share one transaction. This keeps the account
  on its previous device if the snapshot write fails, including when a compensating write would fail.
- The Paper host can now commit a protected Paper snapshot, suggestion link and account takeover
  together, checking the accepted window and monitor cursor under the workspace and chart-publication
  permit. The monitor submits through a worker and revokes queued work on pause.
- A Paper ticket binding can stage the frozen suggestion terms, capture a reviewed draft, and check
  the account, chart, venue, protection and Paper rules again before queueing. The workspace can
  stage it on the focused chart with a current run and enabled Paper account, review it and queue the
  linked worker. At commit the workspace also checks that the staged ticket, draft, focused chart,
  and Paper venue still match; closing or replacing the ticket revokes it. A change seen during a
  workspace frame also revokes the queued review, even if its previous values are restored later.
  An eligible accepted history row opens the ticket; its confirmation goes through the linked
  worker and history indicates when an order is linked.
- A background history reader now supports status, strategy instance, listing, timeframe and date
  filters, stable pages, and strict error reporting. The dock displays active and historical rows,
  allows scripts to be armed, and records acceptance or dismissal. More detailed history filters,
  richer linked-order outcomes, and the documentation-site guide remain.
- The local ledger now stores frozen signal terms and a separate per-run cursor. A conditional batch
  writes signals, entry-window updates and the cursor together, and rejects stale worker results.
  Workspace ownership, history filters and Paper linkage are not yet wired to that store.
- The Pine engine now accepts `degenview.suggest()` and can opt into bounded, ordered committed-bar
  observations. Batches identify rebuilds, overflow and live closes; suggestion-only updates accept
  feed freshness and replay state. The monitoring path refuses secondary requests and visible-range
  inputs for now. This output is not yet attached to a workspace feed.
- A background monitor can apply an ordered observation batch to the local ledger, including a signal
  that opens and closes in the same pass. It checks increments, interrupts windows on a reported gap
  and preserves earlier candle invalidation when a timeout was already recorded. Its caller must
  supply verified continuity and freshness; chart feed ownership is not connected yet. Rejected terms
  currently return to the caller rather than being persisted.
- The monitor can record acceptance or dismissal on a worker. Acceptance checks the persisted cursor,
  feed freshness and deadline at the transaction, and a pause revokes queued work. Repeated decisions
  return the original decision. These commands are not yet exposed in a panel; the workspace must
  process available feed updates and supply its continuity and freshness before calling them.
- A chart-series reader and separate Pine executor now form a tested feed-to-ledger path without
  opening another market feed. The reader offers only settled candles, rejects stale or changed
  in-flight snapshots, and uses the market calendar to detect missing bars. Sources without a known
  settlement bound are unsupported. Workspace ownership, enable/disable persistence and the panel
  still need to drive this path; the reader and executor are not yet attached to a workspace.

| Phase | Deliverable and exit criteria |
| --- | --- |
| 1. Research spikes | Run a deterministic candle fixture through chart and settled execution. Identify where to capture ordered, committed observations across live close, warm-up, coalescing, correction and replay. Prototype a numeric plot bound as a Pine series with `[1]` and a crossover. Prove that a failed write cannot leave a Paper order without the corresponding suggestion link. Use these results to settle the API name, supported sources and the reuse boundary. |
| 2. Pine output and lifecycle | Implement parser/checker/runtime integration and a pure lifecycle with scripted-clock tests. Cover repeated true and rearming, multiple rule IDs, missing data, bad price geometry for each side, zero or overflowing expiry, the exact deadline, closed sessions, multiple closes in one worker pass, and concurrent acceptance versus expiry. Prove plain Pine strategies produce the same reports with suggestions disabled. |
| 3. Persistence and right dock | Show the end-to-end live flow for two simultaneous strategies on a chart. Test restoration, duplicate delivery, history for a deleted script, retry after a write failure, active/expired/accepted filtering, stale input revisions, and multiple windows. Check that collapse keeps monitoring attached to the visible workspace, hiding suspends it, and restart or replay cannot create retroactive suggestions. Verify loading, empty and failed states in both themes and the pseudo-locale. |
| 4. Paper handoff | Test long and short brackets where the venue supports them, fresh market references, off-increment limit prices, edits, missing protection, stale review, account or chart changes, double-clicks, and failure between writes. Verify accepted history survives a cancelled review and links only after a committed Paper submission. Extend Paper bracket coverage for suggestion provenance, activation and the displayed status when a price gap crosses a protection level. Verify that submitted orders stay under Paper Trading lifecycle rules after the setup expires. |
| 5. Direct indicator binding | Verify the suggested levels and conditions use the actual selected output with its input overrides, including `na` and timestamp alignment. Test two indicator instances with identical titles, renamed and deleted outputs, hidden dependencies, incompatible series, cycles, and source changes. Demonstrate a Pine strategy using both its own logic and an existing plot without creating duplicate feed demand. |
| 6. Release readiness | Measure workspace rendering, feed demand, confirmed-bar latency and queue pressure at 1, 10 and 25 enabled configurations. Run focused Pine, workspace, store and Paper suites, then maintainer-required checks. Add the translated changelog entry and documentation-site guide with synthetic screenshots. Ship the implementation through a release candidate because it adds persisted data and a Pine extension. [Release guidance](agent-guides/releases-updates.md) |

The first user-visible milestone is the right-side panel showing one Pine-generated setup with frozen entry, SL and TP, then recording its acceptance or its expiry reason across a restart. Direct indicator binding and Paper execution have their own acceptance gates and can follow that milestone without delaying validation of the core workflow.
