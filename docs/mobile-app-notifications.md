# Mobile Companion App and Notifications

## Goal

Plan a mobile companion for DegenView that can securely inspect desktop data and receive alert
notifications on iOS and Android. The desktop remains the source of truth for market data, alert
evaluation, Pine execution, and persisted user configuration.

This is an integration with the existing desktop application, not a port of its entire UI or
runtime. Mobile support must not create a second alert evaluator or allow a phone to submit live
broker orders.

## Recommended product scope

### First useful release

- A mobile app for iOS and Android, with a compact read-only dashboard.
- Pair with a user's running DegenView instance over a trusted LAN or VPN.
- Browse watchlists, latest quotes, active price alerts, and recent alert events.
- Open an event to see its details; fetch current details from the desktop when it is reachable.
- Receive mobile OS push notifications only through a configured push provider. Existing webhooks
  can support an integration prototype; branded, first-party push requires a new relay service.
- Show the event time and data freshness. Cached mobile data must never look live.
- No Pine editor, strategy execution, portfolio writes, paper orders, or live trading in this
  release.

### Decisions to confirm before implementation

1. Are both iOS and Android required for the first public release? Recommended: yes, using one
   cross-platform mobile UI.
2. Is an account-backed DegenView push service acceptable, or must notifications be self-hosted /
   user-configured? There is no DegenView cloud account or push backend today.
3. Should the app work only while the desktop is reachable, or should alert evaluation continue
   when it is off? Recommended: the desktop remains authoritative; no phone-side or cloud-side
   evaluation in the first release.
4. Which data may appear on a locked phone: symbol and event type only, or full alert text and
   price? Recommended: a privacy setting, with a minimal lock-screen payload by default.
5. Is remote alert management in scope? Recommended: start read-only, then add specific actions
   under existing per-client permissions and confirmation rules.
6. Should first-party push be part of the initial release, or should a webhook provider prove the
   notification UX first? Recommended: prototype with a user-configured provider, and make the
   hosted push service a separately approved product milestone.

## Current application assessment

| Existing foundation | Current behavior | Mobile implication |
|---|---|---|
| Desktop runtime | [`Cargo.toml`](../Cargo.toml) defines one `degenview` Rust package with `eframe`/`egui`; [`src/lib.rs`](../src/lib.rs) starts the desktop GUI and a separate alert-agent entry point. There is no mobile target, mobile UI, Cargo workspace of reusable app crates, or `degenview-core` crate. | Do not assume the desktop application can be built unchanged for iOS or Android. Keep a mobile client separate from the desktop UI and dependencies. |
| Alert evaluation | [`AlertHost`](../src/host/alert/mod.rs) and the Pine subscription host evaluate price/Pine alerts. The exclusive runtime can be the GUI or the macOS login-item agent ([`runtime.rs`](../src/host/alert/runtime.rs)). | Keep one authoritative evaluator. The mobile app displays alert state and consumes events; it does not recalculate triggers. |
| Native notifications | [`NotificationContent`](../src/model/alert/notification.rs) is a renderer-neutral title, body, identifier and small user-info payload. [`service/alert/macos_notifications.rs`](../src/service/alert/macos_notifications.rs) implements native notifications on macOS and Windows. | The current notifier targets the desktop OS, not APNs or FCM. A mobile push provider is a new delivery channel. |
| Closed-app behavior | macOS has an embedded login-item alert agent. Closed-app evaluation is not implemented on Windows or Linux. Windows notifications require the installed app identity. | A push service can deliver only events the desktop has produced. On Windows/Linux the app must remain running for evaluation; changing that requires a separate background-runtime design. |
| Webhooks | [`service/webhook/delivery.rs`](../src/service/webhook/delivery.rs) sends user-configured webhook requests. Endpoint templates and secrets are managed separately; a delivery is claimed once, with no redirects or retries. | A webhook can prototype integration with a user-selected push service. It is not a mobile-device registry or a reliable first-party push queue. |
| MCP remote access | The MCP server is a Streamable HTTP server with bearer credentials, granular permissions, rate/size/concurrency limits, and TLS for a selected non-loopback interface ([MCP guidance](agent-guides/mcp.md), [`src/mcp/transport/mod.rs`](../src/mcp/transport/mod.rs)). It defaults to loopback. | Reuse the existing permission and app-thread bridge for on-demand mobile reads where practical. Remote access should be over a trusted LAN/VPN, never a public port-forward. MCP is not a push channel. |
| Existing MCP surface | Tools already include quotes, watchlists, price-alert listing, candles and chart snapshots ([`market/tools.rs`](../src/mcp/market/tools.rs), [`alert/tools.rs`](../src/mcp/alert/tools.rs), [`snapshot.rs`](../src/mcp/snapshot.rs)). | A read-only prototype can reuse much of the data surface. A normalized, paginated alert-event feed is not currently exposed and would need to be designed. |
| iCloud | Sync is CloudKit-based and Mac-focused. Alert definitions may sync between Macs, but an alert on another Mac arrives muted here; runtime state and alert history are not synced ([iCloud Sync](icloud-sync.md), [alert guidance](agent-guides/alerts-webhooks.md)). | iCloud is not the phone's data API and must not be used to synchronize runtime events, push tokens, or credentials. |
| Network policy | HTTP agents and WebSockets must follow the app's proxy configuration ([Network proxy](network-proxy.md)). | New desktop-to-relay requests must use the existing proxy-aware network layer; do not make independent raw HTTP clients. |

No mobile source, APNs/FCM integration, device enrollment service, DegenView account service, or
push relay was found in the current repository. Those are new systems, not configuration of an
existing mobile target.

## Recommended architecture

Use a mobile UI plus existing desktop services, with a separately designed push relay only if
first-party background push is approved.

```text
                         on-demand requests over trusted LAN/VPN
Mobile app  ──────────────────────────────────────────────────────────┐
  Flutter UI                                                        │
  Keychain / Android Keystore                                       ▼
                                                   DegenView desktop MCP server
                                                   ├─ existing tools and permissions
                                                   └─ app-thread bridge → Store / hosts

Desktop alert runtime
  Price / Pine / rectangle event
      ├─ existing desktop OS notification
      ├─ existing user-configured webhook (prototype integration)
      └─ [new, if approved] outbound HTTPS → DegenView Push Relay
                                               ├─ durable idempotency / delivery state
                                               └─ APNs / FCM → mobile OS notification
```

The mobile app should not connect directly to SQLite, read desktop files, or embed the desktop
application. The relay is for notification delivery only; it is not the source of alert truth or a
general-purpose data API.

### Mobile framework and repository layout

Recommended starting point: Flutter in a separate `mobile/` application directory, with Dart UI
and platform plugins for push, secure storage, and deep links.

- Keep the root Rust package and its desktop dependency graph unchanged. Do not add Flutter or
  mobile platform dependencies to the desktop `Cargo.toml`.
- Flutter provides one UI codebase while leaving APNs/FCM registration, notification permission,
  background handling and app-store packaging to mature native plugins.
- The mobile client initially consumes JSON/MCP results; it does not need to link the desktop
  Rust crate.
- Do not create a large shared Rust core just to share data structures. The existing Rust package
  includes desktop UI and platform integrations and is not presently a mobile-ready library.
- If genuinely shared pure logic is later identified, extract only that bounded logic into a
  dependency-light crate with Android/iOS builds and focused tests. Do not duplicate alert
  evaluation on mobile.
- Keep mobile release signing, secrets and store submission out of the desktop release workflow.
  Add mobile CI and supply-chain review before distributing a binary.

Native Swift/Kotlin front ends are alternatives if platform-specific polish outweighs the cost of
two UI implementations. Decide the framework before creating the mobile project; the desktop
renderer itself is not a mobile UI framework.

### On-demand access to the desktop

For an initial prototype, use the existing MCP server and its permission model rather than
creating a second unauthenticated desktop API.

- The user enables MCP remote access and binds it to a reachable, specific LAN or VPN interface.
  Non-loopback MCP already requires TLS and a certificate matching the bound address.
- Require a remote-enabled MCP client with only the permissions the app needs, initially
  `markets.read`, `watchlists.read`, `alerts.read`, and optionally `charts.snapshot.read`.
- Pin the desktop TLS certificate fingerprint in the mobile client. The user must see a clear
  warning if the fingerprint changes; never silently accept a replacement certificate.
- The server stores token verifiers, not bearer tokens. Store the mobile copy only in iOS Keychain
  or Android Keystore; redact tokens from logs, crash reports, analytics and QR contents.
- For a developer prototype, manually configure the MCP endpoint, fingerprint and client token.
  Before a public release, design a short-lived, single-use pairing flow that exchanges an
  approval code for a device-scoped credential. Do not put a reusable bearer token in a shareable
  QR code.
- Use a VPN such as a user-managed private network for off-LAN connectivity. Do not recommend
  router port forwarding or exposing the MCP server to the public internet.
- The app should use bounded polling only while foregrounded, show last-updated time, and back
  off on errors. Existing quote tools provide snapshots, not a mobile push or guaranteed streaming
  contract.
- Read-only mode is the default. If alert creation or pause/resume is added later, use the existing
  alert tools, permissions and confirmation gates; never bypass `host::mcp` or write SQLite from
  a transport handler.

MCP is designed for authorized tools, not as a polished end-user mobile API. If mobile-specific
operations outgrow it, add a versioned companion API that calls the same host/app-thread bridge
and reuses the same auth, permissions and limits. Do not add a parallel code path into `Store` or
the alert engine.

### Alert notifications on mobile

There are two distinct delivery approaches:

1. **User-configured webhook provider (prototype).** Use an existing webhook endpoint to reach a
   provider the user controls. This proves content, opt-in and deep-link behavior without a
   DegenView account system. Current webhook delivery is once-claimed and has no retry or redirect;
   state these limits and do not call it reliable push.
2. **First-party push relay (production feature).** Add an authenticated service that accepts
   events from the desktop over outbound HTTPS and delivers them through APNs/FCM. The relay is
   required for native notifications when the mobile app is backgrounded; direct desktop-to-phone
   connections cannot reliably wake an iOS or Android app behind NAT.

APNs signing keys and FCM service credentials belong only on the push service. Never embed them in
the desktop app, mobile app, or user webhook endpoint.

For the first-party path:

- The mobile app registers its APNs/FCM device token with the relay after the user authenticates.
  The relay associates it with the user's account and a revocable device id.
- Pairing links the desktop instance to that account using a short-lived, single-use code approved
  by the user. Revoke a device or desktop instance independently.
- The desktop sends an event only after the existing runtime has claimed/evaluated it. It does not
  send a request asking the relay to evaluate an alert.
- Authenticate desktop-to-relay requests with a revocable instance credential over HTTPS. Use
  per-request signatures or equivalent replay protection if the chosen service protocol requires
  it; do not invent signatures for MCP requests.
- Use an idempotency key formed from a source-qualified event identity and device/account scope,
  for example `price:<event_id>` or `pine:<event_id>`. Do not assume ids from separate alert
  sources share a namespace.
- Define event classes explicitly: price, Pine script, and rectangle live-touch alerts. Exclude
  crash reports, arbitrary logs, webhook templates, secrets, broker credentials, and live-order
  data.
- Pine alert bodies are user-authored script output. Provide a setting to hide their text from
  lock-screen payloads and keep the default payload minimal.
- A push acknowledgement means “accepted by the relay/provider,” not “displayed,” “read,” or
  “acted on.” Model those states separately and do not report a provider acceptance as user
  delivery.
- Include a deep link with a stable alert/event identity. On tap, show the bounded payload
  immediately, then fetch richer details from the paired desktop if it is online and authorized.
- Make push opt-in separate from desktop OS notification permissions. The user may enable either,
  both, or neither.

#### Suggested event envelope

Use a versioned, locale-independent payload. The desktop can supply its localized title/body for
display, but identifiers and event kinds must be stable wire values.

```json
{
  "schema_version": 1,
  "event_key": "price:12345",
  "kind": "price_alert",
  "occurred_at_ms": 1795890000000,
  "alert_id": "678",
  "symbol": "BTCUSDT",
  "title": "BTCUSDT price alert",
  "body": "Reached $70,000",
  "deep_link": "degenview://alerts/678/events/price:12345",
  "expires_at_ms": 1795893600000
}
```

Treat all payload text as untrusted display text. Bound field lengths; reject control characters
where applicable; do not include resolved webhook URLs/headers, API credentials, full candle
history, or a chart image in the default push. Images may be a later opt-in feature with explicit
consent and a size/retention policy.

### Desktop alert delivery integration

Do not fork the three alert evaluation flows. Adapt their already-produced events to a shared
notification envelope and send through one mobile delivery boundary.

- Price triggers are produced and persisted through `AlertHost` and `AlertEngine`.
- Pine alerts are produced by `PineSubscriptionHost`; existing dispatch sends webhooks and a
  desktop notification.
- Rectangle touches are evaluated by the alert runtime and persisted with notification status.
- Add a small typed event adapter in `model::alert::notification` or the alert host boundary. It
  should convert the three event forms into the stable envelope without importing UI or network
  types into the model.
- Add a `MobilePushDispatcher` in the alert host/service boundary. It must not be called from an
  egui frame and must not hold Store or workspace locks while performing network I/O.
- Route requests through `service::net` so system/manual proxy settings and local-address
  protections remain in force. Respect existing work-queue bounds; do not spawn an unbounded
  thread per alert or device.
- For production delivery, persist a durable outbox/attempt record at the same event boundary as
  the notification intent. A crash between event persistence and request dispatch must not silently
  lose the push. Use bounded retry with backoff and expiration, and surface terminal failures in
  Settings.
- Keep mobile push attempts separate from desktop OS notification status and webhook-delivery
  rows. A mobile token/device is not a webhook endpoint, and provider acceptance is not the same
  status as a local OS notification.
- Preserve the existing once-only alert claim semantics so app and macOS agent cannot produce
  duplicate push events for the same trigger.
- Keep push runtime state and device credentials local or on the relay. Do not put them in
  CloudKit alert projections or sync them as alert definitions.

If a durable outbox cannot be made atomic with the trigger persistence in the current design,
record that as a release blocker for reliable first-party push rather than hiding it with
best-effort worker threads.

### Mobile screens

Keep the first version intentionally narrow:

1. **Pairing and connection:** connect/disconnect, desktop name, trusted certificate state,
   permissions granted, and a clear offline state.
2. **Home:** selected watchlist with quote timestamps and a recent alert summary.
3. **Watchlists:** list and market detail using existing market/quote tools; no background quote
   polling when the app is suspended.
4. **Alerts:** active/paused/triggered price alerts and recent events. Show when details are stale
   or the desktop is unavailable.
5. **Event detail:** source, market, occurrence time and alert message, with an explicit “open
   desktop chart” action when the paired desktop can be reached.
6. **Settings:** device notification permission, lock-screen privacy, pairing revoke, relay
   provider status and disconnection.

Do not promise chart parity in the first release. If chart viewing is required, start with a
read-only candle chart backed by the desktop's existing candle/snapshot APIs; do not port
`egui::Painter` or Pine's rendering stack before the mobile use case is validated.

### Data ownership and persistence

- Desktop SQLite remains authoritative for alert definitions, event evaluation, watchlists and
  desktop settings.
- The mobile app may cache read-only responses locally for offline display, with a last-updated
  timestamp and an explicit stale indicator.
- Mobile credentials live in Keychain/Keystore. The desktop stores only local MCP verifier state
  and, if a relay is approved, a revocable relay credential in the platform secret store.
- Do not sync mobile device tokens, notification permissions, connection addresses, MCP tokens,
  relay credentials, or delivery receipts through iCloud.
- Any new desktop setting or document must be classified in
  [`sync::record::policy`](../src/sync/record/policy.rs). Local network and device preferences
  should remain device-local unless a concrete cross-device requirement says otherwise.
- Define retention and deletion for mobile caches and relay events. A push history is not a
  substitute for the alert event history stored by the desktop.

## Implementation plan

### Phase 0 — Product and threat-model decisions

- Confirm iOS/Android targets, first-release read/write scope, push-provider ownership, and whether
  desktop-off alert evaluation is required.
- Decide between the webhook prototype and a first-party relay. Estimate ongoing operations,
  provider fees, account support, privacy policy and incident response before committing to a
  hosted service.
- Define exactly which event sources and fields the phone may receive.
- Threat-model stolen phones, copied pairing codes, revoked devices, compromised relay credentials,
  malicious LAN peers, changed TLS certificates, push-provider visibility and replayed events.
- Document that phone actions cannot reach live brokerage functionality.

### Phase 1 — Prove secure desktop connectivity

- Build a minimal mobile client that connects to MCP over a LAN/VPN using a remote-enabled,
  read-only client credential and a pinned TLS fingerprint.
- Verify the exact MCP HTTP transport supported by the mobile client; do not implement an
  unbounded custom protocol subset.
- Exercise existing tools for watchlists, quotes, alerts, candles and snapshots.
- Test refusal of loopback/public/untrusted origins as applicable, revoked credentials, a changed
  certificate, malformed replies, timeouts, rate limits and connection loss.
- Add a one-time pairing flow only after the manual secure connection is proven.
- Do not add an internet-reachable desktop listener or create a separate app-thread bypass.

### Phase 2 — Read-only companion MVP

- Scaffold the chosen mobile project in `mobile/` with platform build, lint and widget-test CI.
- Implement pairing, secure credential storage, connection status, watchlists/quotes, alert
  configuration/status, and event-detail screens.
- Add a bounded, cursor-based `degenview_list_alert_events` read tool if the current alert tools
  do not provide the required recent history. It must return normalized, source-qualified events
  and use the existing `alerts.read` permission.
- Keep all alert/quote refreshes foreground-bounded. Cache only display data and mark it stale
  after disconnection.
- Validate all MCP response sizes and field types before rendering.

### Phase 3 — Validate the notification experience with a user-configured provider

- Add setup instructions for a user-selected webhook-based mobile notification service.
- Reuse the existing endpoint and secret-placeholder mechanism; never add a provider password to
  message bodies or logs.
- Make delivery explicitly best-effort until retries, provider-specific validation and a durable
  outbox are implemented.
- Add an alert deep-link contract and verify iOS/Android routing, including unknown, expired and
  duplicate event ids.
- Test that disabling mobile delivery does not change desktop notification or webhook behavior.

### Phase 4 — First-party push relay, only if approved

- Specify and deploy a versioned relay API, user/device identity, device revocation, per-device
  preferences, idempotency, retry/expiry policy, audit/retention rules, and account deletion.
- Implement APNs and FCM in the relay, not in the distributed desktop binary.
- Implement mobile token registration/rotation/revocation and a short-lived desktop pairing
  exchange.
- Add the desktop durable outbox, proxy-aware outbound transport, health state, bounded retries,
  and terminal-error reporting.
- Validate app-attestation/rate-limit/abuse controls where appropriate; do not trust a mobile
  payload as authorization for a desktop command.
- Run provider sandbox and real-device tests before enabling the feature for users.

### Phase 5 — Carefully add mobile actions

- Add alert creation/pause/resume only when the read-only app and pairing flow are stable.
- Map each action to the existing MCP permission and confirmation system, or a companion API that
  invokes the exact same host commands.
- Require a user-visible confirmation for destructive or broad actions; use stable ids and
  preconditions so stale mobile state cannot silently overwrite a changed alert.
- Keep paper trading and live trading out of scope until separately designed, permissioned,
  threat-modeled and reviewed.

## Testing and release criteria

### Rust / desktop

- Unit-test conversion of price, Pine and rectangle events into the versioned push envelope.
- Test event identity collisions across sources and idempotent retry after a desktop restart.
- Test durable outbox recovery, terminal errors, expiry, retry bounds, proxy changes and relay
  timeouts with an in-process fake service.
- Verify no notification is dispatched twice when GUI and alert-agent ownership changes.
- Test that remote reads and writes continue through the existing MCP bridge, authorization,
  confirmation and audit layers.
- Test that secrets, resolved webhook values, API keys and full unrequested payloads never enter
  logs or audit records.
- Keep desktop alert behavior unchanged when the mobile feature is disabled or unavailable.

### Mobile

- Unit-test payload parsing, version negotiation, expiry, stale cache labels and deep-link routing.
- Widget-test empty/loading/offline/permission-denied/revoked-device states.
- Integration-test credential storage, token rotation, app background/resume, duplicate pushes,
  notification taps, lock-screen privacy, logout and device revocation on real iOS and Android
  devices.
- Verify no alert evaluation or background market polling runs on the phone.
- Test current and one previous mobile API/payload version during rollout.

### End-to-end

- Desktop online on same LAN: pair, read watchlist/alerts, receive provider-backed notification,
  open event detail.
- Desktop online through VPN: same flow with TLS fingerprint pinning; no public port-forward.
- Desktop offline: mobile shows cached data as stale and reports desktop unavailable; no fabricated
  quote or alert status.
- macOS app closed: verify only the existing login-item agent's supported alert sources can
  produce events.
- Windows/Linux app closed: verify no claim of alert evaluation or mobile push while no desktop
  runtime is active.
- Relay unavailable, invalid token, revoked device, duplicate event, expired push, and APNs/FCM
  rejection: each must have an explicit, diagnosable outcome and must not block desktop alert
  evaluation.

## Main risks and non-goals

- **A mobile app is not a push service.** Background delivery requires APNs/FCM and a service
  authorized to use them; none exists today.
- **Desktop availability limits alert coverage.** The push relay cannot generate alerts when the
  authoritative desktop evaluator is stopped. Extending evaluation beyond macOS needs a separate
  runtime/hosting decision.
- **MCP is not public cloud access.** Its remote mode is protected for a named interface and is
  intended for a trusted network. Do not expose it directly to the internet.
- **Webhook delivery is not reliable push.** Existing webhooks do not retry and are not tied to
  mobile-device lifecycles.
- **iCloud is not phone sync.** It does not currently deliver alert events or credentials to a
  mobile app.
- **Rust core extraction is not a prerequisite.** Shared alert math would create duplicate
  authorities and a large refactor without helping a client that can consume a typed API.
- **No charting parity in v1.** The custom desktop chart renderer, Pine runtime and strategy
  report are separate product work; start with read-only summary data and snapshots.
- **No live trading.** The current MCP surface excludes broker access; the mobile plan must preserve
  that boundary.

## Effort estimate

Rough estimates for one engineer, excluding app-store review delays and ongoing cloud operations:

- Secure MCP connectivity prototype and threat model: **2–4 engineer-weeks**.
- Read-only Flutter companion with pairing, watchlists, alert details and focused tests:
  **5–8 engineer-weeks**.
- Webhook-provider notification prototype and device deep links: **2–4 additional
  engineer-weeks**.
- First-party account-backed APNs/FCM relay, durable desktop outbox, operations and end-to-end
  hardening: **8–14+ additional engineer-weeks**.

The principal work is not sharing Pine or trading code with a phone. It is defining a secure
pairing and data contract, delivering events reliably without duplicating alert evaluation, and
operating a push service if first-party background notifications are required.
