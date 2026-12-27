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

#### New orders and open trades

1. **Set the order size.** Keep the chart's entry controls available while the Trading panel is
   open. Show the new-order bracket on the chart as soon as the user selects or enters a valid
   size for that ticket. Until then, hide the draft entry pill, TP/SL handles and lines, draft
   price tags, and shaded regions. Clearing the size or making it invalid hides the bracket
   again. Preserve any TP/SL values in the ticket and recalculate the chart's quantity and risk
   estimates when the size is valid again.
2. **Submit and focus the resulting trade.** Once Paper or the broker confirms acceptance, dismiss
   the new-order bracket and close its ticket. When the venue confirms an open position resulting
   from that submission, focus its row in the Trading panel and open its TP/SL editor on the
   chart. If the order is still working without a fill, wait for a confirmed open position. A
   rejection keeps the draft available for correction, and an unconfirmed submission follows the
   existing pending-order flow. If the order finishes without opening a position, end the
   handoff.
3. **Edit an existing open trade.** Double-click the specific open-position row in the Trading
   panel or its visible entry pill on the chart to focus that position and open the same TP/SL
   editor. Initialize it from the position's confirmed open quantity and linked protection.
   The user can drag either supported level or enter its price in the existing trading panel
   controls. The average-entry price stays fixed. Offer missing levels where the venue supports
   adding them, and keep the existing Paper Apply and broker preview/confirmation steps.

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
  line is fixed. Editable handles appear for the focused position while its TP/SL editor is active.
  Applying an edit routes through the paper engine and PaperHost, which persist the bracket as one
  operation. Missing accounts, unsupported markets, replay, and unavailable bracket legs show a
  clear reason and never fall through to a live broker.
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
  when its venue and order class support brackets, but both prices start blank. Gate the entire
  chart draft projection on an explicitly selected or entered size that passes the ticket's
  quantity rules for the current instrument and venue. An unset, zero, or otherwise invalid size
  keeps the projection hidden. Once the size is valid, show the set levels at their prices and
  dock each supported blank `DRAFT TP` or `DRAFT SL` handle around the ticket's entry price.
  For an unpriced entry, use the side-specific quote as the reference. Dropping a handle writes
  the snapped price to that field only.
* The order sheet reruns its normal checks and preview after each chart edit. The chart never
  submits the draft. Closing the sheet or changing venue, account, market, or replay removes the
  draft projection.
* Keep draft entry/TP/SL visually distinct from accepted working orders and filled-position
  brackets. Only offer fields the selected venue and order class support.

#### Position selection and submission handoff

* Route double-click and post-submit focus through the same workspace action. Resolve the specific
  position and its linked protection from the current venue snapshot using the venue, account,
  instrument, and authoritative order or position identity. If the venue reports a net position,
  use the position the confirmed fill updated. A partial fill may open the editor for the
  confirmed open quantity. If the identity is ambiguous, keep the current focus.
* Keep any pending focus request in transient workspace state and bind it to the originating
  ticket and chart context. Clear it when the user selects another trade, starts another ticket,
  closes the Trading panel, or changes the chart, venue, account, connection, or replay state.
  A late response cannot move focus after the user has left that context.
* Start the position editor from the venue snapshot. Discard the ticket's chart projection on
  acceptance, including its handles, price tags and shaded regions. Confirmed position and order
  overlays still follow their visibility preferences. When switching or closing the position
  editor, discard unapplied edits.

#### Planned direct-manipulation design

The following extends the draft and proposal UX; it is not a claim that these details are already
implemented. Use the existing order sheet and trading panel as the inspector, not a second order
model. Preview changes immediately in both directions, but keep the Paper Apply and broker
preview/confirmation requirements above. A preview never changes a confirmed order.

**Canvas and inspector**

* Once the user sets a valid size, show a floating entry pill on its dashed price line with the
  draft's Buy/Sell side, quantity, order type, a drag grip when its price is editable, and a
  dismiss action. Dismissing an
  unsubmitted draft closes its ticket and removes its preview; it does not cancel a working order.
  Editing a working entry remains the existing order-edit flow; a filled entry remains fixed.
* Dock a compact TP or SL handle near the draft entry when that supported exit has no price. For
  Buy, place TP above and SL below; for Sell, SL above and TP below. Each handle has a grip,
  hover feedback and a localized “Drag to add take profit” or “Drag to add stop loss” tooltip.
  Offer keyboard access as well; do not draw an actionable handle for an unsupported leg.
* Once placed, draw each exit as a dashed line and a pill showing protected quantity and its
  estimated signed outcome when available, with a grip and a capability-gated remove action.
  Draw the corresponding price tag on the axis. Move the preview, tag and inspector readouts
  together as the level is dragged.
* Fill the region between entry and TP with a faint profit tint and the region between entry and
  SL with a faint loss tint. Clip to the plot and paint behind candles and indicators. The fill
  follows the draft or proposal and must not imply that it has been accepted or will execute.
* In the inspector, synchronize exit switches, numeric price inputs, tick steppers, distance and
  risk/reward with chart edits. Show percentage of balance, cash equivalent and pip value only
  when the account, market and conversion data support them; distinguish estimates from executed
  values. Distance is in pips only when the instrument defines a pip; otherwise use the
  appropriate ticks, points or price difference. A ratio needs valid levels and nonzero risk;
  show an unavailable state rather than a fabricated result.
* A “+ Add level” control for partial exits is a future capability: offer it only after the
  selected venue, ticket model and execution path support multiple legs and their quantities.
  The existing TP/SL pair does not by itself provide that capability.

**Geometry and appearance**

| Element | Shape and contents, left to right | Placement |
| --- | --- | --- |
| Entry pill | One rounded rectangle with a flat fill and hairline border: **Buy/Sell** segment, divider, quantity, order-type badge, six-dot drag grip. Only the side segment and grip are separate controls when editable; quantity and type label the order or focus their existing ticket fields. | Center the pill vertically on the dashed entry line. Start around 180–210 × 30 pt and size to content. |
| Dismiss / remove | A `−` glyph with a circular outline matching the pill's border, a separate hit target, focus ring and accessible name. A staged change uses a checkmark in the same outline. Use an 18 pt visual footprint as a starting point, not as the touch-target size. | Center beside the pill, about 6 pt to its left. Label the actual action: dismiss draft, remove one leg, or cancel the linked group. |
| Docked exit handle | Compact, rounded rectangular button: **TP** or **SL**, then a miniature six-dot grip. The label and grip form one target. Give the button a subtle border change on hover or focus. | Start around 38 × 20 pt, with a 4 pt gap above or below the entry pill. Align it roughly 35–40% of the way across the entry pill so it clears the dismiss target. |
| Placed exit pill | Rounded rectangle: **TP** or **SL**, protected quantity, divider, signed estimated P&L with currency, and a six-dot grip if editable. Put the remove action outside the pill. Keep the label even when colour already indicates profit or loss. | Center on the exit's dashed line; start around 170–190 × 26 pt with a 24 pt rightward offset from entry when space permits. |
| Axis price tag | Compact rounded chip with high-contrast price text. Use the instrument's price format and tick size, not a fixed five decimal places. | Place in the price axis at the level, separate from the current-market tag. If labels collide, offset the labels without moving the price lines. |
| Inspector exit row | Stack a heading with the exit switch at its trailing edge over a row with the price field and tick stepper, then the distance readout. Below both exit rows, show the risk/reward summary and, only if supported, the add-level action. | In the existing ticket or inspector. On narrow widths, stack price and distance instead of truncating either. |

**Stack order.** On a normal price axis, read the group from top to bottom as
`[TP · grip] / [−] [Buy | quantity | Limit | grip] / [SL · grip]` for a buy. For a sell, swap TP
and SL around the entry and show Sell. On an inverted axis, follow the valid price side rather
than hard-coding screen up or down. Each handle leaves the stack independently when placed: its
exit pill replaces it on the exit line while the other blank leg stays docked. Clearing a draft
leg returns only that handle to the stack.

These dimensions are visual starting points, not fixed widths. Measure translated text and keep
hit targets distinct, including at narrow widths. Use existing rounded pill and segmented-control
styling: flat fills, hairline borders and neutral buttons, with no blue accent. Reserve colour
for price, profit/loss and status data. Try the reference's 8% profit/loss fills in both themes
and adjust for legibility behind the plotted data.

**Drag handles and feedback**

* Use a two-column, three-row dot grip at the trailing edge of editable entry and placed exit
  pills. Give it a dedicated hit target larger than the glyph; keep it clear of the side switch,
  ticket fields and remove button. For a docked TP or SL handle, the entire rounded button is
  the target. A fixed entry or read-only leg has no grip and no drag cursor.
* Show a neutral hover highlight, a visible keyboard focus ring and a vertical-resize cursor over
  an editable grip. Name each target for its action and level (for example, “Move take profit”).
  Arrow Up/Down on a focused grip moves the proposal one tick visually up/down, respecting axis
  inversion and price constraints; blank legs also have an accessible price input in the ticket.
* Once the pointer crosses the drag threshold, the handle owns the gesture so the chart does not
  pan or start a drawing. Map the pointer through `PriceScale`, snapping to the venue's price
  increment. Highlight the active pill and show a readout next to it with the proposed price,
  distance and estimated P&L. Keep the readout within the plot without covering the grip or axis
  tag. An invalid placement gives visible feedback and cannot replace the last valid draft value.
* On a valid release, update the draft field or stage a working-order proposal; do not send an
  order. Escape, pointer cancellation or loss of the bound chart or venue ends the drag and
  restores the prior state. Only the active handle captures the pointer; dragging elsewhere
  keeps the chart's normal navigation.

**TP and SL area backgrounds**

| Zone | Fill | Extent |
| --- | --- | --- |
| Take profit | Translucent theme green/teal profit tint, starting at 8% opacity. | Between the entry and the valid TP price. |
| Stop loss | Translucent theme warm amber or muted red loss tint, starting at 8% opacity. | Between the entry and the valid SL price. |

Use a flat fill across the visible plot width, clipped to the plot, behind candles, indicator
plots, and order markers. Keep the axis unshaded. Anchor each band to the actual price
coordinates, not the pill's collision-adjusted label position; the colours follow TP and SL on
short trades and inverted axes. During a valid drag, resize the preview band instead of stacking
it over the previous fill. A blank, removed or invalid leg adds no band. Check contrast in light
and dark themes, and keep the TP/SL labels and dashed boundaries legible without colour alone.

**Interaction states**

1. A press on a docked handle becomes placement only after the normal drag threshold (the
   reference suggests 4 pt). While dragging, preview the line, fill, price, distance, estimate
   and inspector state; on release, write the snapped price to the corresponding draft field.
   Escape or a canceled drag restores the previous draft. A click alone places nothing.
2. A draft side toggle swaps the TP and SL field values, including blank values, and reverses the
   docked handles. Revalidate the resulting levels against the new side before submission; never
   silently alter a live bracket.
3. Dragging a draft entry edits its field and recalculates the preview. Whether exits retain their
   absolute prices or fixed offsets, and whether a selectable lock mode is wanted, requires a
   product decision. Until then do not silently move exit prices; validate them against the new
   entry. Never move a filled entry and protection as one edit.
4. Removing a draft leg clears its field, preview line, fill and tag and returns its handle to the
   dock. Removing a working leg follows the venue's supported operation: Paper can remove one
   leg under its existing rules, while a broker may require canceling the entire linked group.
   Explain which protection remains and keep live confirmed levels visible until the venue
   confirms the request.

An unmodified Paper protection level has a minus action; a changed level has a checkmark that
applies that leg alone. A second staged Paper leg is retained against the newly persisted
fingerprint, including when the other leg is removed. For a live bracket the checkmark opens the broker's normal paired preview and
confirmation; only one live leg is staged at a time, and the unchanged minus requests cancellation
of the entire broker-managed group. Draft drops still update only the unsubmitted ticket.

**Acceptance checks:** Exercise both side arrangements, hover and keyboard access, drag threshold,
drop and Escape, inspector-to-chart and chart-to-inspector updates, entry and side changes with
existing exits, and draft versus working-order removal. Verify tick snapping, unavailable
pip/conversion data, zero risk, partial fills, narrow charts, long localized labels, collision
handling and fill layering in both themes. Verify that no preview triggers an execution or
bypasses the normal Paper or broker review flow.

**Direct-manipulation progress:** Paper draft exits now follow the trade side and inverted price
scale when their labels overlap; Paper bracket keyboard adjustments follow the screen direction.
The ticket's TP and SL fields are stacked and have price-increment steppers. Paper ticket drags
are bound to the chart, account and draft, cancel on Escape or loss of the pointer, and reject
exit prices on the wrong side of the displayed entry reference. A market draft's fixed entry
follows its quote/reference, not a price left over from a limit draft. Paper draft and working
bracket profit/loss bands are clipped behind chart data and follow valid drags and proposals.
Snapshots include confirmed bands only when trading overlays are enabled, never ticket drafts.
An existing Paper bracket with one working leg offers a drag handle for adding the missing leg,
sized to the remaining protected quantity and persisted through the same reviewed operation.
Paper protection attached to a pending entry is persisted as unarmed child orders and becomes
working protection only after that entry fills. Pending TP/SL levels now appear as chart handles:
dragging or using arrow keys stages one level, a checkmark applies that level, and the minus removes
only that pending child while leaving its sibling attached. Missing levels can be added through the
same reviewed flow. Actions are routed through the workspace and revalidated against the selected
Paper account, chart market, replay state and the parent-plus-children fingerprint before the host
persists them. Partially filled entries cannot be edited this way; market entries require a fresh
executable quote, and their handles show why editing is unavailable without one. Adding a first
bracket now protects the whole remaining position; existing bracket groups remain separately
editable.
The remaining direct-manipulation design and acceptance checks above are not yet complete.

**Status:** the Paper ticket preview and the feature-enabled broker bracket-ticket preview both
project only the open sheet's draft. New tickets show blank TP/SL drag handles where brackets are
supported; a drop writes the chosen field to `TradeDraft` and never sends an order. Broker draft
actions carry market, venue, account/connection binding and a draft key. Live draft preview is
absent from the default app build because the pinned broker dependency lacks the attached-order API.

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
* **Release is gated.** The pinned `degenview-brokers` crate lacks this API. The new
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
   together; cancelling a single leg leaves its sibling active. Pending-entry protection can be
   added, edited or removed one level at a time through the same fingerprint-checked workspace and
   host path. Replay disables new chart orders
   and price edits, while existing Paper orders continue to process eligible current-market
   quotes, never replay-cursor prices.
3. **Ticket chart preview — implemented in Paper and the opt-in broker integration.** Each preview
   is derived from the active `TradeDraft`; snapped chart edits return to that draft and cannot
   submit an order. Market/venue/draft fingerprints reject stale broker chart actions.
4. **Visual/accessibility hardening — continue verification.** Review both themes, chart-header
   spacing, collisions, narrow/off-screen levels, keyboard actions, pointer priority, snapshot
   preference behavior, and pseudo-locale output before shipping.
5. **Whole-position protection — implemented.** An unprotected Paper position offers blank TP/SL
   handles; the first committed leg creates a group for the position's whole remaining quantity.
   The group is fingerprinted, persisted through PaperHost and rebased if its sibling is staged.
6. **Coinbase/live bracket management — implemented behind a release gate.** Adapter and fake
   exchange work are in the external `degenview-brokers` feature branch; the app's generic chart,
   ticket and edit integration is opt-in because its committed dependency lacks the attached-order API.
   The external crate and app feature build pass their focused suites. A maintainer release and pin
   update, plus live-service verification of attached-child edits, remain required before the
   feature can be enabled by default.
7. **Order sizing and position editing workflow.** Paper uses the quantity on the ticket to gate
   the draft bracket. Double-clicking an open position or receiving its confirmed fill opens its
   editor beside the chart. The handoff follows the submitted order through the Paper ledger.
   The broker path uses the accepted order ID and the linked bracket reported by the adapter.
   Test unset or invalid sizes, selection among several open positions, immediate and delayed
   fills, rejection, and context changes. An unconfirmed broker submission stays in the broker's
   existing reconciliation flow. The pinned crate (0.14.0) does not expose the attached-order API
   the opt-in build requires, so live bracket verification still needs a compatible crate.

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

Pending-entry chart edit follow-up: `cargo test --locked -p degenview --lib paper` passed
**279 tests, 10 ignored**; `cargo test --locked -p degenview --lib
i18n::tests::every_catalog_matches_the_messages_in_the_source` and
`cargo test --locked -p degenview --lib i18n::tests::the_template_lists` passed. The
`gallery_of_pending_paper_bracket_editor` gallery rendered the pending levels and staged/missing
leg states in light and dark themes; all four images were reviewed. This does not verify a real
application window or any live broker.

Whole-position first-bracket follow-up: `cargo test --locked -p degenview --lib paper` passed
**283 tests, 11 ignored**; the same catalog and template checks passed, as did
`cargo fmt --all -- --check` and release-fragment JSON parsing. The first-protection chart gallery
rendered and was reviewed in both themes.

