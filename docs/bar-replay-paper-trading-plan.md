# Paper trading with Bar Replay

## Proposed first release

Let someone place and manage Paper orders while Bar Replay is active, with every order, fill,
position and protection decision driven only by the replayed chart's historical candles. This turns
the existing bar-by-bar chart replay into a manual strategy backtest: the user advances through
history, makes decisions from the information visible at that point, and reviews the resulting
trades afterward.

Replay trading is opt-in for each replay session and uses a separate replay paper account/session
from ordinary Paper Trading. Its history is tagged with the replay source, symbol, timeframe,
start point and execution rules. Stopping or restarting replay must not silently erase trades.
Live broker routing is never available in replay. Existing Paper behavior outside replay remains
unchanged.

A backtested strategy (including a manually followed strategy) can register multiple replay paper
brokers (simulated broker profiles) and route its replay orders to selected profiles. Each profile
has its own starting balance, account currency, fees, execution settings and ledger. The user can
submit one strategy action to several selected profiles at once, comparing the same decisions
under different paper account assumptions without mixing orders, positions or results. These are
replay-only simulations; registering one never connects or sends orders to a live broker.

### How someone uses it

1. Register one or more replay paper broker profiles for the strategy being evaluated. Configure
   each profile's starting balance, account currency, fees and execution assumptions. Start Bar
   Replay on a chart and choose **Enable paper trading**. Select one or more profiles to run; each
   gets an independent replay ledger. A submitted strategy action is applied independently to
   each selected profile, so one profile may accept an order while another rejects it under its
   own balance or rules. The normal Paper account and its orders are not used.
2. The user steps or plays through bars and opens the existing Paper ticket from the chart or
   Paper panel. The ticket shows the replay cursor's last completed price as its reference and
   indicates that quotes and fills use replay data. Market orders use the documented replay
   execution convention; limit and stop orders wait for later replay bars.
3. On each forward replay step, eligible working orders are evaluated against the newly revealed
   candle. Fills, position changes, brackets, fees and realized/unrealized P&L are recorded with
   replay timestamps. Orders never see candles beyond the current cursor.
4. The user can pause, resume, change speed or continue stepping. Seeking backward, restarting,
   changing the replay source/timeframe, or stopping replay cannot silently rewrite already
   recorded history; the app asks the user to start a new run or explicitly reset the current run.
   Running several profiles against one strategy processes each revealed candle independently for
   every selected profile using that profile's account settings. A manual order or strategy
   decision is fanned out only to the profiles the user selected for that run.
5. From the replay trading history, the user reviews the session's orders, trades, outcomes and
   execution assumptions. Each record links back to the replay context so the same range and
   conditions can be inspected again.

## Existing foundations

| Existing path | Implication |
| --- | --- |
| [Replay engine](../src/model/chart/replay.rs) and [workspace replay](../src/workspace/replay.rs) | Replay has one deterministic clock per tab, a selected source chart, a candle timeline, and play, step, seek, restart and stop commands. Paper execution should consume explicit forward cursor transitions, not wall-clock quote updates. |
| [Paper model](../src/model/paper/mod.rs), [Paper host](../src/host/paper/mod.rs) and [Paper store](../src/store/paper.rs) | The existing engine owns order validation, fills, positions, brackets, journal events and persistence. Add a replay execution path at the host/model boundary where practical, while keeping replay timestamps and quote provenance explicit. |
| [Broker trading](broker-trading.md) | The app has real broker concepts and routing. Replay paper brokers must be clearly separate simulated profiles and must never resolve to a connected live broker or inherit live credentials. |
| [Chart Paper trading](../src/ui/paper/chart_trading.rs) | Replay currently leaves chart controls visible but disabled with “Paper orders are not available during replay.” The bracket and working-order edit paths also refuse replay. These are deliberate guards to replace only for an enabled replay-paper session. |
| [Market data guidance](agent-guides/market-data.md#paper-trading-quotes) | Paper Trading currently receives live quotes in replay, and the chart ticket reference follows the replay slice. The execution quote must instead be sourced from replay candles and must not fall through to the live quote book. |
| [Storage and sync](agent-guides/storage.md) | Paper data is persisted through `Store`/`PaperHost` and may be synced. Replay runs need an explicit persistence and sync classification so they cannot overwrite or mingle with the user's ordinary paper account. |

## Execution contract

- **Replay quote source.** Use only the selected replay source's candles at or before the cursor.
  Every generated `PaperQuote` carries the candle's market timestamp and replay-session identity;
  the time the UI read it is not its quote timestamp. Missing, gapped or not-yet-loaded candles
  provide no quote and cannot fill an order.
- **No lookahead.** A market order submitted after the user observes the current completed candle
  becomes eligible at the next candle's open. It cannot fill against the already-observed close
  or use a candle's high/low before that candle is revealed. If there is no next candle, the order
  remains pending. Apply this convention consistently to manual submission and automated order
  transitions.
- **Forward processing.** Process each newly crossed candle exactly once, in chronological order,
  including all intermediate candles when Play advances multiple bars between UI frames. Use a
  cursor/processed-bar checkpoint so a retry or redraw cannot duplicate fills.
- **Order rules.** Evaluate market, limit, stop and bracket orders from candle open/high/low/close
  using a documented deterministic rule set. Define gap-through behavior and same-bar stop/target
  ambiguity. With OHLC candles, if both stop and target fall within the same bar and order is
  unknown, use a conservative documented outcome (stop first) or report the result as ambiguous;
  do not infer tick order from OHLC. Orders whose conditions cannot be evaluated remain working.
- **Reversal controls.** Backward step, seek, restart, source/timeframe rebase and stop are not
  ordinary forward execution. Pause execution before changing the cursor. Keep existing trades
  intact and require a new replay run or an explicit reset before executing from an earlier point.
  Reset must clearly state that it removes that run's paper ledger.
- **Isolation.** Replay accounts, order IDs, fills and trades are distinct from normal paper
  accounts and live brokers. A replay ticket never silently changes venue. Exiting replay returns
  to the prior ordinary Paper selection without modifying it.
- **Multiple broker profiles.** A strategy can register multiple replay paper broker profiles.
  Each profile owns its configuration, cash and positions, order lifecycle, fees and results.
  Orders identify both the replay run and profile that created them. Profiles may share the same
  strategy decisions and candle stream, but never share balances, orders or fills. A submitted
  action is evaluated separately for each selected profile, including independent validation and
  rejection. Profile names are user-managed labels, not claims of affiliation or connectivity
  with a live broker.
- **Limits.** Start with standard time-based candle charts whose source has complete OHLC data.
  Do not claim tick-accurate or intrabar execution. If a data source does not support trustworthy
  replay candles, trading is unavailable with a localized reason.

## Data and lifecycle

- Represent a replay trading run with a stable ID and immutable execution context: source,
  instrument, chart timeframe, replay start, strategy identity/version, and fill policy version.
  Represent each registered replay paper broker profile with its own stable ID and versioned
  account configuration: starting balance, account currency, fees, leverage/margin rules and any
  profile-specific execution assumptions. Record the run ID, profile ID and source candle
  timestamp on each order, fill and execution event. Snapshot profile settings into each run so
  editing a registered profile later cannot rewrite earlier results.
- Persist the run and its Paper ledger through the existing `Store` and host transaction flow.
  Use serde defaults or a separate replay-run record so older saved Paper data remains readable.
  Never mutate ordinary Paper account state to simulate replay.
- Keep playback state and trade ledger state distinct. Pause/resume can continue the same run;
  changing the replay chart's instrument or timeframe starts a new run rather than reinterpreting
  prior orders against different bars.
- Let the user register, rename, edit and remove replay paper broker profiles for a strategy.
  Editing a profile affects future runs only. Removing a profile prevents new runs from selecting
  it but retains its completed run history until the user separately deletes that history.
  Starting multiple profiles together creates independent ledgers that consume the same ordered
  strategy decisions and candle transitions. A submitted order is fanned out only to the profiles
  selected for the run, and each profile records its own acceptance, rejection and fills.
- Make reset/delete explicit and scoped to one replay run. Define whether a stopped run can be
  resumed and how many runs are retained. Apply bounded history if necessary, with an explanation
  before pruning user-visible trade records.
- Decide sync behavior before implementation. The proposed first release keeps replay runs local
  unless replay-ledger sync is explicitly designed; ordinary Paper sync must not strip or absorb
  replay records. Classify any new store records in `sync::record::policy`.

## UI and interaction

- Replace the existing replay-disabled explanation with a clear **Enable paper trading** action.
  Keep trading disabled until the user opts in and the selected replay bars support the execution
  contract.
- Show a persistent replay-trading indicator in the replay bar, ticket and Paper panel. Include
  the run's source/timeframe, cursor timestamp, selected simulated broker profile, simulated
  account balance and a visible execution model summary. Use `tr!` for every new or changed
  user-facing string and translate all locales.
- Reuse the current ticket, order list, position list and bracket controls where their semantics
  are valid. Orders and lines must visibly belong to the replay account. Normal account balances,
  orders and positions must not appear in the replay session.
- Show concise status for unfilled orders, candle gaps, ambiguous same-bar bracket outcomes,
  unavailable data, and replay-run reset. Keep user actions explicit when moving backward or
  changing replay context.
- In Paper history, identify replay trades and allow filtering/review by run, strategy and broker
  profile. Compare profiles side by side using their independent balances, trade outcomes and
  assumptions. Keep the trade's historical execution context visible even after the replay is
  stopped.

## Implementation sequence

1. **Trace execution and state ownership.** Map how replay cursor changes reach workspace hosts,
   how chart quotes enter `PaperHost`, and how Paper accounts/orders are persisted and synced.
   Define stable run, strategy and broker-profile identities and ensure chart controls cannot
   route a replay order to a live or ordinary Paper account.
2. **Specify deterministic fills.** Write and review the exact market/limit/stop/bracket rules for
   candle open, high, low and close, including gaps, same-bar conflicts, partial fills, fees and
   missing bars. Choose next-bar-open or another market-order convention and describe its limits.
3. **Build the replay execution engine path.** Feed ordered candle transitions into a replay-scoped
   Paper engine; make processing idempotent and replay-timestamped. Ensure play speed and UI frame
   batching do not skip candles or duplicate events.
4. **Add isolated run persistence.** Save run context, profile configuration snapshots, processed
   cursor and each independent ledger safely through `PaperHost`/`Store`; define reset, resume,
   retention and sync behavior. Cover app restart and partially completed writes.
5. **Enable the Paper UI in replay.** Wire ticket submission, order edits, cancellations, bracket
   updates and position close actions to the replay account. Remove only the replay guards replaced
   by the opt-in path and keep clear disabled states for unsupported sources or data gaps.
6. **History and review.** Add replay-run, strategy and profile labels and filters to Paper history,
   with enough context to interpret fills and inspect the source range and execution policy.
7. **Verification and docs.** Add behavior tests for no-lookahead, order fill rules, multi-bar
   playback, idempotency, seek/restart isolation, account separation, persistence and data gaps.
   Manually inspect the ticket, replay controls, order/position lines and history at narrow and
   wide sizes. Document user workflow and the limits of candle-based backtesting on the docs site.

## Open decisions before implementation

- **Market order timing:** execute at the current candle close or next candle open? Proposed:
  next candle open after the bar the user acted on, to reduce same-close lookahead.
- **Same-bar stop and target:** when both are touched in one candle, use conservative stop-first
  execution or mark the outcome ambiguous and require lower-timeframe data? Proposed first release:
  stop-first, clearly disclosed, with no claim of intrabar accuracy.
- **Account setup:** create one replay account per run, or reuse a replay account while keeping
  ledgers per run? Proposed: separate run ledger and execution context, so reset and review are
  deterministic.
- **Profile registration scope:** should profiles belong to one strategy or be reusable across
  strategies? Proposed: register profiles for a strategy, with an explicit copy action if a user
  wants equivalent settings on another strategy. A profile edit applies only to future runs.
- **Parallel profile runs:** should one replay session execute the strategy against several
  profiles at once? Proposed: yes, with each profile getting an independent account and ledger
  while sharing the same strategy decisions and candle sequence.
- **Persistence and sync:** should replay runs persist across app restarts, and should they sync
  across devices? Proposed: persist locally; defer sync until conflict and compatibility behavior
  is defined.
- **History retention:** retain every run indefinitely, or allow the user to delete/prune runs?
  Proposed: explicit user deletion, with no automatic pruning in the first release.
- **First-release scope:** which order types and instruments should be supported? Proposed:
  existing Paper-supported instruments and order types only where candle-based execution can be
  defined; no options, tick-dependent or unsupported market instruments.
