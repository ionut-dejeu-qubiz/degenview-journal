# Animated Candle Themes and Signal Effects

## Goal

Let users define and apply a custom visual scheme to candles, with optional animated gradients,
signal-highlight borders, and buy/sell graphics. These are presentation effects only: candles,
signals, scales, Pine results, and trading behavior keep their existing meaning.

The feature extends the chart's existing appearance and renderer. It does not add a charting
library, change canonical or constructed OHLC, or create a second chart painter.

## Product contract for the first release

- A chart has a saved candle scheme with separate up/down base colours and optional gradient
  stops. An unset colour follows the existing chart palette.
- Users can opt into a slow moving or rotating gradient inside candle bodies. The animation is
  clipped to the candle body; wicks and borders remain independently styled.
- Users can choose an animated border for candles that match an explicitly selected buy/sell
  signal. The feature does not infer a trade or signal from candle colour or price movement.
- Buy and sell signals can have distinct, configurable marker graphics, size, colour, and a
  restrained pulse or glow animation.
- Animation is optional, bounded to visible candles and disabled when the chart is not being
  rendered. Turning it off leaves a usable static scheme.
- Styling does not modify OHLC, candle construction, Pine inputs/outputs, signal timing, chart
  scale, or order placement.
- Effects apply to chart candles drawn by the main-series renderer. Pine `plotcandle()` outputs
  and indicators keep their own styles unless a later scope explicitly adds them.
- Snapshots capture a single frozen animation phase through the existing chart painter; exporting
  an image never starts an animation or a second rendering path.

### Decisions to confirm before implementation

1. Should the first release include every chart type that uses candle bodies (Candles, Hollow,
   Volume, Heikin Ashi, Renko, Line Break, Range-as-candles), or just Candles and Hollow Candles?
2. Which signals should qualify: strategy fills, selected Pine `plotshape()` outputs, or both?
   A Pine output needs an explicit Buy/Sell mapping; arbitrary Pine conditions are not inferred.
3. Should custom schemes be chart-local only, or named reusable schemes shared by charts and
   templates? The recommended first release is per-chart appearance, which already participates
   in chart templates.
4. Should animated styling be enabled by default? Recommended: off by default, with a clear
   per-chart enable switch and a static fallback.
5. Should a snapshot preserve the instant's animation phase or always use a static midpoint?
   Recommended: freeze the phase resolved for that capture.

## Proposed implementation plan

### 1. Define the saved scheme and effect settings

Extend the chart appearance model with a serde-defaulted, renderer-neutral configuration. Keep
the configuration next to the chart type's existing candle settings and preserve existing
per-type colours.

The model should describe:

- Optional up/down gradient stops and direction/angle.
- Whether gradient motion is enabled, plus a bounded speed and motion style.
- Whether signal-specific borders are enabled and which configured signal classes qualify.
- Buy/sell marker appearance: shape, colour, size and optional pulse.
- A static/off default that preserves the current appearance for old rows and new charts.

Use the existing colour representation and optional-colour semantics: `None` follows the chart's
existing bullish/bearish palette. Store only user choices. Animation phase, frame time, interpolated
colours, and resolved geometry are transient and never serialized.

### 2. Reuse the main-series candle painter

The existing `CandleLook` and chart-series pipeline already resolve body, border, wick and palette
colours. Extend that path with an effect description or resolved per-frame paint input; do not
reimplement candle geometry in the workspace or add chart-type-specific drawing to `ChartCard`.

- Keep width, pixel snapping, hollow bodies, clipping, and dense-chart aggregation unchanged.
- Evaluate animated colour in plot coordinates for visible bars only. Reuse a shared phase for the
  frame rather than giving every candle its own clock or timer.
- Clip gradient fills to the body rect. Use egui mesh/painter primitives already used by the chart
  canvas; do not add a shader, texture cache, dependency, or per-frame allocation proportional to
  the full candle history.
- Draw signal borders as a separate visual pass over the selected candle geometry. Preserve the
  candle's existing body and wick styling when no signal matches.
- Keep static styles pixel-stable when animation and signal effects are disabled.

The candle-look model remains pure and testable without a window. Time-dependent interpolation
belongs at the painter boundary, not in `model::chart::look`.

### 3. Resolve animation once per visible chart frame

The chart/workspace frame owns animation scheduling and passes one phase into `ChartCard` and the
snapshot frame input. Repaint only while animation is enabled and the chart is visible, at a
bounded cadence (initial target: no more than 30 frames per second). When disabled or hidden,
request no animation repaint.

- Use elapsed monotonic time, not wall-clock time or bar timestamps.
- Keep the phase deterministic within one rendered frame so all candles and signals move
  together.
- Pause or reset cleanly when the chart becomes hidden, the window loses its active rendering
  lifecycle, or the user disables effects.
- Limit per-frame work to the visible window and selected signal markers; do not animate
  off-screen candle history.
- Keep snapshot rendering read-only. Supply a frozen phase in snapshot input so preview and export
  use the same frame.

If the platform exposes a reliable reduced-motion preference, respect it; otherwise provide an
explicit animation-off control. Static colours and signal markers remain available either way.

### 4. Connect signal identity to candle styling

Signal rendering must consume existing Pine or strategy results, not run a second signal detector.
Resolve signal-to-bar association in the host/workspace layer, then pass renderer-neutral marker
data to the chart painter.

- Use stable output or trade-event identity, plus the chart bar/time and price; never use localized
  display text as identity.
- For selected Pine shapes, require an explicit Buy or Sell assignment in the style configuration.
  Leave unassigned Pine markers unchanged.
- Strategy markers use their existing entry/exit event and direction. Do not equate every exit
  with a sell or every entry with a buy when the strategy event says otherwise.
- A border effect targets only the candle associated with the selected signal. If the bar is not
  visible or cannot be mapped, omit the decoration rather than attaching it to a nearby bar.
- Signal decoration is presentation-only and cannot create, alter, or submit an order.

If reliable Pine output identities or strategy event coordinates are not already exposed at the
chart boundary, add a narrow adapter there. Keep Pine execution and strategy semantics untouched.

### 5. Add controls to chart Style settings

Add a candle-scheme section alongside the existing chart-type-specific style controls. Reuse the
existing colour wells and shared settings components.

- Provide separate controls for up/down colours and gradient stops.
- Offer a small set of explicit gradient motion options (static, translate, rotate) and bounded
  speed; avoid unconstrained settings that could make animation disruptive or expensive.
- Expose a clear enable switch for animation and a separate switch for signal borders/markers.
- Show signal mappings only when a compatible signal source is present; include an intentional
  empty state when none are available.
- Keep settings per chart at first. Applying a chart template copies the scheme with the rest of
  `ChartAppearance`; no independent preference or global scheme registry is required.
- Preview the selected scheme using the existing style preview path and sample candles.

Follow the chart settings UI, localization, and flat-style rules. Do not add a gradient or animated
decoration to the Settings chrome itself.

### 6. Preserve persistence and sync behavior

The chart appearance is stored in layouts and chart templates, and those records can sync through
iCloud. Add serde defaults and omit default/off effect values where that matches existing style
serialization.

- Keep old rows decoding to the current static appearance.
- Include the new settings in chart-template copy/apply and layout save/restore automatically via
  `ChartAppearance`.
- Review mixed-version iCloud behavior before adding fields. An older build may drop unknown
  layout/template fields when it re-saves a record; choose a compatibility/versioning approach
  before implementation rather than assuming serde defaults preserve unknown data.
- Do not add a SQLite table, setting key, sync entity, or saved animation state for this feature.

### 7. Test and verify

- Model tests: defaults, serde round trips, up/down palette fallback, and unchanged static look.
- Painter tests: gradient clipping to body geometry, hollow/doji candles, border layering, visible
  window bounds, and no effect on candle geometry.
- Signal tests: stable signal-to-bar mapping, explicit Buy/Sell classification, missing/off-screen
  signal handling, and no effect on strategy or order state.
- Animation tests: one phase per frame, bounded repaint cadence, no repaint when disabled/hidden,
  and a frozen snapshot phase shared by preview and export.
- Persistence tests: old chart/layout/template rows decode; template apply copies the full scheme.
- Performance test or benchmark on dense charts, including the maximum visible-candle count and
  multiple animated signal markers.
- Visually verify dark/light themes, dense and narrow candles, Hollow Candles, multiple chart
  types in scope, replay, Pine overlays, and snapshots. Check both animation on and off.

## Existing foundations

- [`ChartAppearance`](../src/model/chart/appearance.rs) is the per-chart appearance persisted by
  layouts and copied by chart templates.
- [`ChartStyle` and `CandleSettings`](../src/model/chart/kind.rs) already hold per-chart-type
  candle colours and visibility; `candle_settings()` identifies styles that draw candle bodies.
- [`CandleLook`](../src/model/chart/look.rs) is the pure decision for body, border, and wick
  appearance, including palette fallback, Hollow Candles, and Pine `barcolor()` recolouring.
- [`ui::chart::series`](../src/ui/chart/series.rs) is the main-series renderer. The chart guidance
  specifies that chart-type drawing stays out of `chart/card/`.
- [`ui::chart::canvas`](../src/ui/chart/canvas.rs) already paints the chart's static background
  gradient with an egui mesh; it is a useful primitive reference, not a reason to animate the
  entire canvas for this feature.
- [`ui::pine::chart_render`](../src/ui/pine/chart_render.rs) paints Pine visuals and strategy
  trade markers as separate layers. The first release should consume their existing results rather
  than changing Pine execution.
- [`ChartCard::paint_snapshot`](../src/ui/chart/card/snapshot.rs) and the shared `paint_frame`
  path keep snapshot and live chart painting aligned. Animation should enter through frozen frame
  input, not a second renderer.
- [Chart types](chart-types.md), [Chart canvas](chart-canvas.md), and the [chart guidance](agent-guides/charts.md)
  define the renderer, appearance, templates, and snapshot constraints.

## Architecture plan by layer

### Domain model — `model/chart/`

Add plain serializable types for the user's scheme and effect choices. These types should describe
appearance only and must not depend on egui, clocks, Pine runtime objects, or strategy hosts.

- Keep colour and animation parameters validated and bounded in the model.
- Reuse `Rgba`, `CandleSettings`, and the selected chart type's existing appearance.
- Keep signal mapping references stable and explicit; use ids, not labels or UI row positions.
- Do not store computed animation frames, painter meshes, candles, Pine values, or transient
  signal geometry.

### Chart rendering — `ui/chart/`

Resolve the scheme for the selected chart type and paint only the visible main-series bars.
Centralize the additional work in the existing series renderer and preserve established candle
geometry helpers.

- Keep up/down classification and `CandleLook` decisions unchanged unless an explicit scheme
  colour overrides them.
- Keep signal borders and marker graphics in a defined layer above the candle series and below
  drawings/crosshair, consistent with the existing chart layer order.
- Ensure price-axis scale, hit testing, crosshair values, and snapshot geometry read the same bars
  as before.
- Avoid time reads from pure model code or per-candle `request_repaint` calls.

### Signal integration — `workspace/` and Pine/strategy adapters

The workspace already coordinates chart frames and passes chart state to the card. It should
resolve one shared animation phase and the selected signal decorations before rendering.

- Adapt existing strategy events and Pine visual outputs into a small renderer-neutral signal
  record.
- Preserve the producer's identity, direction, bar coordinate, and price; do not re-evaluate the
  script or infer a direction from text.
- Discard stale decorations when the source output changes or the bar mapping is no longer valid.
- Keep the strategy/Pine producer responsible for signal truth and the chart painter responsible
  only for appearance.

### Settings and templates — `ui/chart/settings/`, `model/chart/template/`

Use existing style settings and template application rather than introducing a new window or
global setting. Ensure the style preview and template preview represent the same saved scheme as
the chart.

- Settings changes save through the chart's existing appearance update path.
- Template application copies the whole appearance and remains one normal chart style operation.
- Localized labels and tooltips must be included in the standard translation catalogs.

### Persistence and sync — `store/`, `sync/`

There should be no new storage boundary. Extend `ChartAppearance` serialization and check the
existing chart/layout/template record behavior.

- Existing chart appearance defaults remain backward-decodable.
- Test that applying and saving a template retains custom stops and animation choices.
- Treat older-build field loss in synced layout/template JSON as a design gate; do not ship a new
  field until its compatibility behavior is understood and tested.

### Cross-layer data flow

```text
Style settings
  -> ChartAppearance / chart template
  -> workspace resolves visible bars, current signal mappings, and one frame phase
  -> ChartCard receives renderer-neutral frame input
  -> main-series painter draws candles and selected signal effects
  -> snapshot uses the same painter with a frozen phase
```

The renderer receives already-resolved state and never fetches data, executes Pine, reads storage,
or decides whether a trade signal exists.

## Performance and product risks

- **Frame cost:** animated gradients can multiply draw calls or mesh vertices. Keep a strict
  visible-bar budget, use simple mesh fills, cap frame rate, and benchmark dense layouts before
  enabling animation by default.
- **Visual clarity:** a busy gradient, glow, or pulse can obscure small bodies and signal meaning.
  Default to restrained motion, maintain body/border contrast, and make all motion optional.
- **Signal ambiguity:** Buy/Sell is not a universal interpretation of arbitrary Pine shapes or
  strategy events. Require explicit mapping and leave unknown signals untouched.
- **Rendering parity:** snapshots, live charts, replay, and style previews must agree on geometry
  and signal placement; animation phase is the only intentional time-dependent difference.
- **Mixed-version sync:** a previous build can rewrite and strip newly added layout/template
  fields. Resolve this before selecting the saved representation.

## Effort estimate

These are rough engineering estimates for one engineer; they are not calendar commitments.

- **Custom static scheme and gradient fills:** approximately **2–3 engineer-weeks**, including
  model/settings integration, persistence/template checks, painter support, and validation.
- **Animated gradients and signal-specific borders:** approximately **3–5 engineer-weeks**, with
  frame scheduling, signal mapping, snapshot parity, and dense-chart performance testing.
- **Custom animated buy/sell graphics from both Pine and strategy sources:** approximately
  **5–8 engineer-weeks** total, depending on how much stable signal identity is already exposed at
  the chart boundary and on the chosen mixed-version sync strategy.

The visual primitives already exist in the custom egui renderer. The main risks are per-frame
rendering cost, preserving snapshot parity, defining an unambiguous signal source, and keeping
saved appearance safe across synced layouts and templates.
