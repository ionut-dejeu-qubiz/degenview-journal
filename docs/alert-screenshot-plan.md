# Chart screenshots for alerts and trade suggestions

## Goal

Add a Windows alert delivery option that captures the chart when an alert fires and attaches the image to the alert notification. Extend the same behavior to Pine trade suggestions: each enabled indicator instance gets its own **Send alerts** toggle in the Trade Suggestions panel. When that indicator publishes a new actionable suggestion, the app sends one alert with a screenshot of the chart that produced it.

The screenshot is an event-time record. It must reflect the chart and indicator state associated with the trigger, not whichever chart happens to be focused when a background worker later finishes. Existing alert evaluation, suggestion validity, and Paper order behavior remain independent of screenshot delivery.

## Existing foundations

| Existing path | Implication |
| --- | --- |
| [Alert runtime](agent-guides/alerts-webhooks.md) and [alert architecture](architecture/alerts-webhooks.md) | Price and Pine alerts already have persisted trigger history, desktop notification outcomes, shared delivery ownership, and Windows toast support. Extend the trigger delivery pipeline rather than inventing a second alert runtime. |
| [Chart snapshots](snapshots.md), `workspace/chart/snapshot`, `snapshot_scene`, and `ChartCard::paint_snapshot` | Reuse the read-only deterministic renderer. Freeze the source chart scene on the UI thread, then rasterize and encode off the UI thread. The existing capture path includes visible indicators and panes and can honor snapshot privacy settings. |
| `model::trade_suggestion`, `host::trade_suggestion`, `store::trade_suggestion`, and `workspace::trade_suggestions` | Suggestions already have stable run/signal keys, committed history, and persisted per-script enablement. Notification preferences should key to the stable script instance/run identity, not a row or display name. |
| Windows notification setup | Toasts require the app-identified Start-menu shortcut and app identity described in the alert guide. The notification layer should report attachment support/failure explicitly and keep normal text notification delivery available if an image cannot be attached. |

## User experience

### Price and script alerts

- Add an **Include chart screenshot** preference to eligible alert definitions, defaulting off for existing and newly created alerts unless the product chooses another default before implementation. This preference belongs to the alert, so it travels with the definition wherever that definition is already synced; notification results and image bytes remain device-local.
- When an enabled alert fires, capture the chart context that owns the evaluated alert. For an independent Pine alert with no live chart owner, show a text notification and record **Screenshot unavailable**; do not silently capture a different chart. Price alerts may capture the chart that supplied the live quote only when an unambiguous chart context is available.
- On Windows, attach the captured PNG to the toast. In the Alerts window's event/history detail, show the image when available, along with capture time and delivery status. If the Windows notification API or OS does not present an image, the stored history still exposes the screenshot.
- Add **Open chart** where the original chart can still be resolved. The image remains inspectable if that chart, script, or workspace has since been removed.

### Trade Suggestions panel

- Show a compact **Send alerts** toggle for every indicator/script instance that has suggestions enabled. The toggle is independent of **Enable suggestions**: turning off notifications does not stop strategy evaluation or hide suggestions.
- When on, send exactly one alert when a new live, eligible suggestion is committed for that instance. Include strategy/rule name, market, timeframe, side, entry/SL/TP, expiry window, and a screenshot of the chart that generated it.
- Do not alert for history warm-up, historical scans, replay, duplicate observations, restored active rows, expiry updates, acceptance/dismissal, or Paper order status changes. A suggestion's unique `SignalKey` is the idempotency key.
- Add a notification indicator/state to the row or instance settings for enabled, unavailable, and last delivery failure. Keep the toggle available when monitoring is paused so users can change preference without changing the execution state.
- Allow opening a suggestion notification to focus the source chart and the corresponding suggestion row if that chart is still present.

## Trigger and capture flow

1. The existing alert/suggestion owner commits the trigger or suggestion first. It assigns a stable event ID and snapshots all notification text and destination preferences from the committed definition.
2. The owner emits a capture request containing the event ID, source chart identity, script/run identity where applicable, trigger time, privacy configuration, and a generation/revision token. It must never ask a worker to read mutable chart UI state.
3. The workspace resolves the exact source chart and freezes an immutable chart scene on the UI thread. It captures the current rendered candles, visible indicators, drawings and panes using the existing snapshot rules. For a trigger that arrives when its source chart is not open, mark capture unavailable unless a safe frozen chart scene already exists for that event.
4. A bounded worker rasterizes and encodes the frozen scene to PNG, validates dimensions and encoded byte size, and returns a capture result. It must not block alert evaluation, Pine execution, or painting.
5. The notification delivery layer sends the text immediately when appropriate, with screenshot attachment if the PNG is ready before the notification deadline. If capture is delayed or fails, send text without the image and update the event status; do not send a duplicate toast solely because the image finished later. A product decision can instead choose a short bounded wait before sending, but the worker must never delay evaluation.
6. Persist the screenshot and its delivery state through `Store`/host APIs. UI reads the event detail on demand and does not decode or load image blobs in per-frame history queries.

## Data and storage

- Add an optional screenshot reference and capture metadata to the local alert event record: stable event ID, source chart provenance, capture timestamp, image dimensions, byte count, schema/version, and a status such as pending, captured, unavailable, too large, or failed. Avoid storing large image bytes in every JSON event row.
- Store validated PNG bytes in a dedicated local SQLite BLOB table keyed by event ID. Define strict byte and pixel bounds and reject malformed images before persistence or toast construction. Replace/delete the blob atomically with the event metadata where possible; clean blobs with pruned or deleted events.
- Keep screenshots local-only and out of iCloud sync, webhook payloads, and Pine suggestion JSON. Existing alert definitions may sync their screenshot preference; local device state determines whether the chart is open and whether a screenshot can be produced.
- Retain the screenshot with its event for the same bounded history period. Define a total storage budget and prune oldest screenshot blobs independently if needed while retaining alert metadata and delivery outcome. Missing or corrupt blobs show a localized unavailable state and never hide the event text.
- Do not persist temporary file paths as the image reference. If Windows toast construction requires a file URI, create a managed temporary image file from the already validated stored bytes, use it for toast delivery, and remove it after the OS handoff/expiry window.
- Add serde defaults for new optional fields and preserve existing alert/suggestion rows. Keep image-table classification local-only in `sync::record::policy`.

## Delivery semantics and failure handling

- Use the existing once-claimed event delivery semantics. The claim must cover notification plus attachment attempt, so restart or runtime handoff cannot produce duplicate notifications.
- Persist separate outcomes for notification delivery and screenshot capture/attachment. A delivered text toast with a failed image remains a successful notification with a screenshot warning.
- Preserve the existing Windows app identity and notification settings requirements. When notifications are disabled, record the same outcome policy used by current alerts; do not claim that a screenshot was viewed.
- Bound concurrency and queue size. If the screenshot queue is full, record unavailable/queue-full and continue with the text alert. Prevent a slow rasterizer or toast request from holding the alert runtime lease or store lock.
- Never include secrets or user data beyond chart content. Honor the existing snapshot privacy preference for Paper orders and positions. Provide a clear setting or per-alert detail that indicates the image is saved locally.

## Preference model

- Price/Pine alert preference: optional `include_screenshot` on the alert definition, with serde default. Add it to duplicate/equality and sync definition projection lists where applicable.
- Trade suggestion preference: a boolean keyed by stable indicator/script instance identity and persisted with the suggestion configuration. Include it in execution-context comparisons only if it changes the emitted data; normally it is notification routing metadata and should not restart Pine execution.
- Define how a renamed or revised script inherits the toggle. Prefer stable instance identity across cosmetic edits and require explicit choice when the execution identity is replaced. A removed instance retains its preference only as history metadata; a newly applied instance starts off.
- Add no global notification permission prompt unless Windows requires one. Explain Windows notification/shortcut limitations in the relevant UI help and localized text.

## UI and accessibility

- Use neutral theme-token controls, stable egui IDs, `kit::TextEdit` for any text input, and localized `tr!`/`tr_n!`/`tr_c!` strings. Translate all new/reworded text in every `assets/locales/*.po` catalog.
- In the Alerts manager, make screenshot preference discoverable in the alert editor and show capture/attachment state in event details. Add loading, missing, failed, and size-limit states. Provide keyboard access to image preview and open-chart actions.
- In Trade Suggestions, place the per-indicator toggle in the instance header/settings row rather than repeating it on every signal. Give it a text label/accessible description; an icon alone is insufficient.
- Check long translations, `en-XA`, narrow windows, keyboard navigation, and light/dark themes. Follow the flat UI rules; screenshots themselves retain chart colours.

## Implementation sequence

1. **Trace eligible chart provenance.** Map price-alert and Pine-alert trigger ownership to open chart/workspace identities. Define when an exact source chart is unavailable. Map suggestion `SignalKey` to the script instance and chart generation that produced it.
2. **Model preference and outcomes.** Add alert-level screenshot preference and per-instance suggestion notification preference with defaults, stable identity behavior, equality/duplication rules, and sync projection updates for definitions only. Add event-level capture and delivery status types.
3. **Snapshot vertical slice.** Route one committed live suggestion into the existing chart snapshot freeze path. Verify that chart identity and frozen scene are preserved across asynchronous raster work and that no other focused chart can be captured accidentally.
4. **Persist bounded images.** Add local BLOB storage, dimension/byte validation, event linkage, history pruning, cleanup, on-demand loading, and corruption/missing behavior.
5. **Windows toast attachment.** Extend the existing notifier to attach a validated image, retain current text fallback, and clean managed temporary files. Verify installed and unpackaged app identity behavior on Windows.
6. **Alerts manager and suggestion controls.** Add editor preference, event detail preview/status, per-indicator toggle, and activation from a suggestion notification.
7. **Recovery and regression coverage.** Verify idempotency across restart and runtime handoff, queue saturation, store errors, event deletion/pruning, stale chart generations, duplicate suggestions, historical scans, replay, disabled notifications, missing source charts, and failed/oversized captures. Manually inspect the Windows toast and both panels at narrow and wide sizes.
8. **Documentation.** Update alert architecture and user documentation, and add a changelog entry once implementation changes user-visible behavior.

## Open decisions

- Should all alert kinds support screenshots, or should the first slice be live chart-owned alerts plus trade suggestions? Independent Pine alerts may have no open chart from which to capture.
- Should screenshot preference default off (privacy-preserving and consistent with optional behavior) or on for newly created alerts? Existing alerts should remain off on upgrade.
- Should alert text send immediately with an image only when ready, or wait briefly for capture to improve the chance of an attached toast? The recommended first release is immediate text delivery with an attachment only when already ready and event history updated afterward.
- What PNG dimension, per-image byte, total storage, and retention limits should apply? Choose measured values based on the existing snapshot renderer and Windows toast limits.
- Is the screenshot available only in the Windows toast and local alert history, or also in the app's in-app banner? The suggested first slice is Windows toast plus local history.
- Should a suggestion alert use the normal Windows notification toggle/sound preferences, or have a separate sound choice? Reuse existing notification preferences unless product requirements call for independent sound behavior.
