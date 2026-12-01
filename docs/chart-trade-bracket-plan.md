Here is a comprehensive set of product, UX, and engineering requirements to build a **chart-based trade / bracket order editing widget** similar to TradingView’s on-chart order & bracket pills shown in your screenshot.

---

### 1. Visual & Layout Requirements (Chart & Price Axis)

* **Order & Bracket Badges (Pills):**
* Render horizontal tag/pill badges anchored to a price level on the chart canvas with a matching dotted/dashed horizontal price line extending across the chart.
* Support distinct visual states and colors for:
* **Entry / Active Order** (side-labelled `Buy` or `Sell` badge plus order size/type). Use the
  app's neutral control styling and state/data colours; do not introduce a blue accent.
* **Take Profit (TP)** (e.g., green/teal pill showing quantity and estimated profit, such as `1 | +383.00 USD`).
* **Stop Loss (SL)** (e.g., orange/amber pill showing quantity and estimated loss, such as `1 | -508.50 USD`).


* Include quick-action controls on or adjacent to the pill only for actions supported by the
  selected venue:
* **Cancel / Remove (`-` or `×`)** for a working order or a bracket leg. Clearly state whether
  removing one leg leaves the other protection active; never imply that a leg was removed before
  the authoritative venue confirms it.
* **Drag handle** (e.g., six-dot grip `⋮⋮`) to indicate vertical price dragging.




* **Price Axis Tags:**
* Display corresponding price callout tags along the right price axis aligned with each badge’s price level (e.g., `26,961.00`, `26,753.00`, `26,515.25`), plus a live market price marker (e.g., `26,769.50`).
* Resolve vertical collision/overlap on the price axis and chart canvas when multiple orders, brackets, or indicator labels are close together (e.g., offset horizontally, stack, or prioritize active/hovered elements).


* **Bracket Connectors:**
* Visually connect TP and SL pills to their parent entry order (e.g., subtle vertical/guide alignment or shared bracket grouping) so users immediately see which brackets belong to which trade/order.



---

### 2. Interactive Editing & Drag-and-Drop Behavior

* **Vertical Price Dragging:**
* Dragging a pill vertically along the chart canvas must smoothly move its horizontal line, update the price axis tag in real time, and recalculate risk/reward metrics on the fly.
* Snap price updates to the instrument’s **tick size / minimum price increment** (e.g., `0.25` or `1.00` depending on symbol specs).
* Show a live preview tooltip/readout during drag (exact price, points/ticks distance from entry, estimated USD/currency P&L, and/or % or R:R ratio).


* **Bracket Coupling & Constraints:**
* Enforce side-aware price constraints (for a **Buy/Long** order, TP must remain above entry and SL below entry; for a **Sell/Short** order, TP must remain below entry and SL above entry), either clamping at valid boundaries or warning/preventing invalid placement.
* For a filled position, the average-entry line is fixed and is not draggable. Editing a pending
  entry order remains the existing order-edit flow. A draft ticket may adjust entry and bracket
  prices as separate ticket fields; do not move a live/filled entry and its protection as one edit.


* **Inline Quick Edits & Order Ticket Sync:**
* Clicking quantity, order type (e.g., `Limit` / `Stop`), or price/P&L values should allow quick inline editing or open/focus the corresponding order/position modification controls.
* Keep chart UI edits, the Order Ticket, and the trading panel synchronized through workspace
  actions and authoritative venue snapshots. The chart never writes directly to a host, store, or
  broker.

### Chart-control visibility and venue routing

* **The selected venue controls what appears on the chart.** When the tab's Trading panel is open,
  show chart trading controls for that tab's selected venue: Paper or the specifically selected
  broker. Do not silently hide the controls just because the user has not opened a separate
  ticket. When the panel is closed, hide the chart trading controls; transient proposals are
  discarded.
* **Paper Trading:** the chart controls must be fully usable with the selected paper account, not
  just decorative or a preview of live controls. Chart entry controls open the existing paper
  ticket for that chart's market. A filled position shows its associated working TP/SL group when
  the account's existing position/order chart-visibility settings allow it; the entry/average-fill
  line is fixed. Applying an edit routes through the paper engine and PaperHost, which persist the
  bracket as one operation. Missing accounts, unsupported markets, replay, and unavailable bracket
  legs show a clear reason and never fall through to a live broker.
* **A specific broker:** show controls only for the broker selected in this tab, and only on a
  chart for that broker's own market source. Entry controls open the existing broker ticket; order
  and bracket controls are offered only when the connected account, market rules, and explicit
  broker capabilities support them. If bracket operations are unsupported, keep the chart's
  supported trade controls visible and show the bracket capability as unavailable with its reason;
  never draw editable-looking bracket pills that cannot be safely changed.
* On a venue, account, chart-market, connection, or replay change, clear the proposal and rebuild
  the chart controls from the newly selected venue's snapshot. Never mix paper positions/orders
  with broker positions/orders. A configured-but-unselected broker must not contribute controls.
* Panel-open visibility is a requirement for both Paper and broker trading. Position/order display
  preferences still govern those data overlays, but must not accidentally suppress the chart's
  venue-specific entry controls while the Trading panel is open.



---

### 3. Real-Time Calculations & Market Data

* **P&L and Risk Metrics:**
* Calculate estimated profit/loss for TP and SL dynamically using:
* Instrument **contract size / point value / pip value** and quote/account currency conversion (e.g., converting to `USD`).
* Position/order **quantity** (and partial fill quantity if partially executed).
* Commission/fees if applicable (clearly documented as gross or net of fees).




* **Live Market & Order State Updates:**
* Subscribe to real-time tick/quote updates to keep live price markers, unrealized P&L, and order status transitions (`Working` → `Partially Filled` → `Filled` / `Canceled` / `Rejected`) current without stale UI states.



---

### 4. Execution, Validation & Error Handling

* **Optimistic UI vs. Broker Confirmation:**
* Dragging updates only a transient proposal; it never changes the confirmed price or sends an
  order. Paper edits require an explicit Apply and one atomic engine/host operation. Live edits use
  the broker's existing preview and confirmation flow. A live confirmed line changes only after
  the broker reports the result; an unknown response remains pending while the order is reconciled.
  A cancel is a request and remains visibly pending until the venue confirms it.
* If a modify/cancel request is **rejected** (e.g., price too close to market, insufficient margin, market closed, invalid stop distance), snap/revert the badge to the last confirmed server state and surface a clear, non-intrusive error message.


* **Confirmation & Safety Guards:**
* Require Apply for a paper bracket proposal and the normal preview/confirmation for live edits;
  chart controls must not create a one-click bypass. Disable edits in view-only/replay mode and
  when the selected venue reports that the operation is unsupported.
* Prevent race conditions (e.g., debouncing rapid drag events into a final modify request on mouse/touch release, and ignoring out-of-order stale responses).



---

### 5. Performance, Accessibility & Edge Cases

* **Chart Performance:**
* This is a native Rust/egui application, not a DOM/SVG application. Render through the existing
  chart `paint_frame` and overlay/input path, using its `PriceScale`, clipping, and frame updates.
  Do not add a second renderer or a separate 60-fps loop. Keep geometry and hit testing bounded to
  visible chart content so trading controls do not block pan, zoom, or timeframe changes.


* **Edge Cases:**
* Handle **partial fills** (e.g., 1 of 2 contracts filled, or adjusting SL/TP quantity when order size changes).
* Handle **chart zooming/panning** while dragging, and **off-screen brackets** (e.g., SL/TP outside current visible price range—show an indicator or keep axis tag/arrow cue if helpful).
* Support **mouse, trackpad, and touch** interactions cleanly (avoiding conflicts between dragging a trade pill and panning/scrolling the chart).
* Verify chart controls are visible and routed to Paper when the Trading panel is open with Paper
  selected, and to the specifically selected broker when its supported market is focused. Verify
  that switching venue/account/market or entering replay clears the old proposal and never leaves
  controls from the previous venue on screen.
* Verify closing the Trading panel hides chart trading controls, while position/order visibility
  preferences affect only their respective data overlays and do not hide venue-specific entry
  controls while the panel is open. Paper tests must prove a chart edit reaches the paper engine
  and is persisted; a visual-only chart preview is not sufficient.

---

## 6. Technical Approach

### 6.1 Use the existing chart and trading boundaries

* Implement this as native egui chart UI. Static levels and labels use the existing chart frame and
  painter path; pointer handling uses the chart overlay/input path. Reuse `PriceScale`, plot
  clipping, chart hit testing, and the existing snapshot renderer. Do not add a DOM/SVG layer, a
  second renderer, or a chart-local order engine.
* Keep three concepts distinct:
  * A **working entry order** is edited through the existing order-line and ticket flow.
  * A **filled position bracket** is derived from the position and its linked working TP/SL legs.
    Its average-entry line is informational and fixed.
  * A **ticket draft** is transient and exists only while the order sheet is open. It is not an
    accepted order or a position.
* Build display data from authoritative venue snapshots. Include venue/account binding, instrument,
  position and bracket identity, child-order ids/statuses, protected quantity, price increments,
  quote freshness, supported actions, and any estimates the venue can substantiate. The renderer
  must not infer OCO relationships from proximity or infer execution state from colour.
* Keep paper-specific execution models in `model::paper`. Introduce a renderer-neutral trading
  view/capability type only at the trading boundary needed to serve both Paper and brokers; avoid
  making the paper engine depend on broker types or making the chart depend on either engine.

### 6.2 Complete the Paper Trading path first

1. Derive bracket groups from the selected paper account's position and active child orders using
   parent-order and OCO ids. Omit ambiguous or inconsistent groups. Compute protected quantity from
   the open position and still-working child quantity; calculate paper estimates only from the
   instrument and account settings available to the engine.
2. Keep the edit proposal in transient chart-card state. Dragging, keyboard adjustment, and chart
   review controls emit typed actions; they do not call `PaperHost` or modify orders from the UI.
3. Route actions through the workspace, which rechecks selected venue/account, chart market,
   replay state, and the proposal fingerprint before dispatch.
4. Add a `PaperHost` bracket operation that runs the engine edit on a candidate snapshot and saves
   both changed legs as one persisted result. The engine revalidates the position and child-order
   identities/statuses/prices before changing either leg. A stale proposal or save failure must be
   reported and the chart must return to the authoritative snapshot.
5. On successful persistence, rebuild the chart view from the host snapshot. Do not create a
   drawing, undo entry, layout field, or independent UI copy of the position or orders.

#### Replay and the persistent Paper account

* Replay is not a Paper execution source. While replay is engaged, disable chart entry buttons and
  ticket submission, reject chart edits to working-order prices and bracket levels, and clear any
  transient chart proposal. Show the replay-unavailable reason rather than silently dropping a
  control.
* Existing Paper positions and orders remain in the normal Paper account. They continue to be
  evaluated from eligible current market quotes; replay cursor prices and historical bars must
  never be passed to the Paper engine or persisted as fills. Existing cancel/close actions remain
  risk-reducing actions under their existing rules.
* Trading against historical replay bars would require a separate replay-scoped simulator and
  ledger. It must not place fills into the persistent Paper account and is outside this plan.

### 6.3 Make chart controls venue-aware and visible

* The workspace's selected venue is the sole source of chart trade controls. While the Trading
  panel is open, pass that venue's chart-trading view to every eligible market chart in the tab.
  The chart entry controls remain visible even if the order sheet itself has not been opened.
* With **Paper** selected, show controls that open the existing paper ticket and show/manage
  supported paper position brackets for the selected paper account. Route bracket Apply to the
  paper engine/host path above. If no account or no matching bracket exists, show the appropriate
  entry controls and a clear state; never substitute broker data.
* With a **specific broker** selected, show only that broker's controls and only for its own market
  source. Gate each bracket action on the connected account, fresh broker snapshot, market rules,
  and explicit broker capability. When bracket operations are unsupported, keep supported chart
  entry/order controls visible and explain why bracket editing is unavailable.
* Use existing position/order visibility preferences for those data overlays, not as an accidental
  switch that hides venue-specific entry controls while the Trading panel is open. When the panel
  closes or venue/account/market/replay changes, hide or rebuild controls and discard incompatible
  transient proposals. Never display Paper and broker state together.

### 6.4 Keep ticket preview as a separate draft flow

* The order sheet's `TradeDraft` remains the single source of truth. A fresh ticket enables TP/SL
  when its venue and order class support brackets, but both prices start blank. The chart projects
  that open draft automatically and shows a draggable `DRAFT TP` and `DRAFT SL` handle at the
  ticket's entry price, or at the side-specific current quote/reference when there is no priced
  entry. Dropping a handle fills only that field with a snapped price; the chart never invents an
  offset or submits the ticket.
* The order sheet reruns its normal checks and preview after each chart edit. The chart never
  submits the draft. Closing the sheet or changing venue, account, market, or replay removes the
  draft projection.
* Keep draft entry/TP/SL visually distinct from accepted working orders and filled-position
  brackets. Only offer fields the selected venue and order class support.

**Status:** the Paper ticket preview and the feature-enabled broker bracket-ticket preview both
project only the open sheet's draft. New tickets show blank TP/SL drag handles where brackets are
supported; a drop writes the chosen field to `TradeDraft` and never sends an order. Broker draft
actions carry market, venue, account/connection binding and a draft key. Live draft preview is
absent from the default app build while the broker dependency remains pinned to 0.4.0.

### 6.5 Add live broker support only behind verified capabilities

* **Coinbase adapter implementation is present in the external broker checkout**, branch
  `feat/coinbase-bracket-support`: the neutral broker model carries the parent/child IDs, attached
  TP/SL prices and `workable_size`; the Coinbase adapter maps the published
  `trigger_bracket_gtc` request/response fields, previews and edits the linked bracket child, and
  cancels the complete attached OCO group. Both attached prices are required. The startup runtime
  fetches a missing filled parent referenced by an active child, so a reconnect can recover the
  actual average entry. It does not derive positions from balances.
* The loopback fake tests cover attached creation with inherited size, parent/child linkage,
  activation and protected quantity, paired child edit preview/amend, whole-group cancel, and
  parent recovery after reconnect. Coinbase's published schemas and failure codes support the
  request mapping, but no real-account request has been made; acceptance of native edits to a
  bracket child remains unverified against the live service.
* The app integration goes through `TradingBackend`/`BrokerCommands`, keeps the current order
  fingerprint and normal preview/review flow, and derives chart brackets only from matching
  parent/child IDs and broker-reported quantity. A chart drag changes one draft field, never writes
  directly to the host, and cancelling either displayed level requests the whole OCO group.
* **Release is gated.** The app still pins `degenview-brokers` 0.4.0, which lacks this API. The new
  app code requires both the opt-in `broker-brackets` feature and the explicit
  `DEGENVIEW_BROKER_BRACKETS_API=1` local-build gate; it was validated with a temporary local path
  patch. Do not enable it by default, add a path/git dependency, or publish from this task. The
  broker maintainer must release a reviewed version, then the app can update its exact pin and
  remove the gate in a coordinated change.
* Live bracket overlays remain absent from shared snapshots and paper persistence. The feature
  must not be described as real-account verified until the broker release and a separate live
  verification pass.

### 6.6 Implementation order and exit criteria

1. **Restore a buildable baseline — complete in the app checkout.** `PaperHost::modify_bracket`
   persists a candidate engine snapshot, and context-menu actions carry replay state.
   `cargo check --lib` now passes.
2. **Paper chart controls and bracket management — implemented in the app checkout.** Paper
   SELL/BUY controls are visible while the Trading panel is open, independently of the position/
   order-overlay preference. Existing bracket edits are grouped, validated, and persisted
   together; cancelling a single leg leaves its sibling active. Replay disables new chart orders
   and price edits, while existing Paper orders continue to process eligible current-market
   quotes, never replay-cursor prices.
3. **Ticket chart preview — implemented in Paper and the opt-in broker integration.** Each preview
   is derived from the active `TradeDraft`; snapped chart edits return to that draft and cannot
   submit an order. Market/venue/draft fingerprints reject stale broker chart actions.
4. **Visual/accessibility hardening — continue verification.** Review both themes, chart-header
   spacing, collisions, narrow/off-screen levels, keyboard actions, pointer priority, snapshot
   preference behavior, and pseudo-locale output before shipping.
5. **Coinbase/live bracket management — implemented behind a release gate.** Adapter and fake
   exchange work are in the external `degenview-brokers` feature branch; the app's generic chart,
   ticket and edit integration is opt-in because its committed dependency remains pinned to 0.4.0.
   The external crate and app feature build pass their focused suites. A maintainer release and pin
   update, plus live-service verification of attached-child edits, remain required before the
   feature can be enabled by default.

The Paper path remains usable with the app's pinned dependency. The live path, including ticket
draft preview, is implemented and fake-tested only when built with `broker-brackets` against the
local broker checkout; it is not available in the default build and has not been tested against a
real Coinbase account.

Validation at this checkpoint:

* App `cargo test --locked`: **9,165 passed, 3 failed, 148 ignored**. The failures are the existing
  changelog-header, proxy-agent source scan, and CJK font-path tests on this Windows checkout.
* Opt-in app bracket tests (`broker-brackets` plus `DEGENVIEW_BROKER_BRACKETS_API=1` and a temporary
  path patch): **30 passed, 1 ignored**. The bracket and ticket-draft chart galleries were rendered
  in light and dark themes and reviewed.
* External `degenview-brokers`: `cargo test --all-features` **242 passed, 1 ignored**;
  `cargo clippy --all-targets --all-features -- -D warnings` passed; `cargo deny check` passed with
  warnings for unused license allowances.
* App `cargo deny check` passed with warnings for advisory ignores that did not match the current
  dependency graph.
* App strict Clippy remains blocked by pre-existing warnings in update installation code and the
  Paper bracket implementation; no new bracket-specific Clippy warning remains.

