# Trade journaling

## Proposed first release

Let someone optionally attach a written or spoken reflection and/or a chart snapshot to a Paper trade when they place it. Both are optional: the user can submit a trade with neither, with only a description, with only a snapshot, or with both. A trade's journal entry is available later from **Paper Trading → Trades**: hovering a past trade opens a right-side detail panel with any saved chart image and description. Voice is an input method for the description; the saved result is editable text. Capture is local and tied to the trade, with no image upload or external speech service in the first release.

The first release covers Paper Trading orders submitted from the chart ticket and the Paper panel. It stores a snapshot of the chart at the moment of submission, including the indicators and overlays currently visible in that chart. Trades created through another path can have a description and snapshot added or edited from trade details. Live broker trades, automatic capture, audio recording retention, and cloud speech recognition are outside this first release.

## How someone uses it

1. While reviewing or preparing a Paper order, optionally open **Trade journal** in the ticket. The section can be skipped entirely. Type a description or choose **Speak** and dictate one. The transcript appears in the same editable field; the user reviews and edits it before submission.
2. The ticket optionally offers **Capture chart snapshot**, enabled when its originating chart is available. The capture preview shows the exact chart frame to be attached, including visible indicators, drawings and current chart settings. Recapture replaces the draft image; removing it leaves the trade without an image. If no chart context exists, the user can still submit without a snapshot.
3. Submit the order through the existing Paper flow. Any journal material the user chose to add is committed with the order where possible, so a failed submission does not leave an orphaned journal entry. For a working order, the entry is attached to the submitted order and follows it into the resulting trade. Partial fills and later closes retain the same entry.
4. In **Paper Trading → Trades**, hover a closed trade row to open a side panel. It shows the captured image, the description, instrument, side, entry/exit summary and timestamp. The panel remains open while the pointer is over either the row or panel; keyboard focus and click can open it as well. Choose **Edit journal** to update text, capture a replacement, or remove either item.
5. Trades without journal content show a clear empty state and an **Add journal entry** action. Existing trades remain readable if the original chart or its indicators are no longer available because the saved image is self-contained.

## Existing foundations

| Existing path | Implication |
| --- | --- |
| [Paper model](../src/model/paper/mod.rs), [Paper host](../src/host/paper/mod.rs), and [Paper store](../src/store/paper.rs) | Paper orders, fills, closed trades and journal events already have durable identities and a host-owned persistence flow. Add optional journal metadata to a stable order/trade record and persist it with the relevant engine snapshot rather than keying it to a visible table row. |
| [Paper form](../src/ui/paper/form.rs), [Paper tables](../src/ui/paper/tables.rs), and [chart trade flow](../src/ui/paper/chart_trading.rs) | Extend the existing ticket and Trades view. Keep capture and voice state in UI/host state, with the store owning durable text and image bytes. |
| [Chart snapshots](snapshots.md), `ChartCard::paint_snapshot`, and `ui/chart/snapshot_scene.rs` | Reuse the read-only, deterministic chart renderer to capture the originating chart with indicators. Freeze the image on the UI thread, then hand the encoded image to a worker for storage if encoding or persistence is too costly for the frame. Do not use the share/upload pipeline. |
| [Paper note model](../src/model/paper/note.rs) | `PaperNote` describes engine-generated ledger events. User-authored trade reflections are a separate field/entity, so they can be edited without rewriting event history or localizing user text. |

## Data and lifecycle

- Add a `PaperTradeJournal` value associated with a stable paper trade identity, with optional bounded description text and optional image reference, capture time, and schema version. Neither description nor image is required; the absence of both means no user journal entry. Keep it separate from `PaperNote` and generated journal event messages.
- Clarify the anchor across order lifecycle: the submitted entry order owns the draft before any fill; once fills create/extend a position, the journal remains associated with the trade lineage. A partial fill or scale-in must not duplicate or silently replace the entry. Closing a position makes that record available in **Trades**. If the engine cannot identify one unambiguous resulting trade, preserve the order association and expose it in history instead of guessing.
- Save journal changes through `PaperHost` commands and the existing candidate/persist/publish sequence. Use serde defaults for old saved snapshots. Deleting a description or image changes only that journal field; deleting a trade follows existing Paper history retention behavior.
- Store a validated, bounded PNG as a SQLite BLOB in a dedicated local `paper_trade_image` table keyed by a stable journal/trade ID (and scoped by account ID). Keep only the optional image reference and metadata in the Paper JSON record. This fits the existing `Store` transaction boundary while avoiding base64 expansion and repeatedly rewriting a large encoded image inside every Paper JSON payload update. Add a corresponding data path through `Store`/`PaperHost`; do not access the table from UI code. Do not store filesystem paths as the only reference.
- Make the image table local-only in sync classification for the first release. Save or remove a blob in the same SQLite transaction as the related Paper journal metadata where possible; ensure deleted/replaced trades cannot leave orphan blobs, and missing/corrupt blobs degrade to an image-unavailable state without hiding the description. Define a per-image byte and pixel limit, validate PNG dimensions before decode, and load/decode the blob only when its trade detail is opened. Do not read image blobs in per-frame table queries.
- A same-database BLOB is suitable for the local feature but does not automatically make images portable. Existing Paper snapshots are stored in JSON rows and may participate in sync tracking; the blob needs an explicit policy before export or iCloud support is added. Do not put image bytes into a synced JSON record by accident.
- Do not sync screenshots or descriptions through iCloud in the first release unless an explicit product decision defines privacy, size limits and conflict behavior. If Paper data is currently synced, preserve compatibility and ensure the new optional fields do not make old clients discard existing trade records.
- Snapshot capture must freeze the chart's current rendered state: visible candles, indicators, drawings and script output at capture time. The saved image must not later change when chart data, script inputs, visibility, or theme changes. Keep the existing snapshot privacy rule for trading overlays in mind; do not expose order/position details without the user's snapshot setting. The preview should make clear what will be saved.

## Voice input

- Treat voice as a way to fill the normal description field, not as a separate audio journal. Retain the transcript only after the user submits/keeps it; discard microphone buffers after transcription.
- Before implementation, select a supported speech-to-text route that works across the app's target platforms. Prefer on-device recognition where available. If a platform requires microphone or speech-recognition permission, request it only after **Speak** is chosen and explain the purpose; denial leaves typed entry available.
- Show listening, transcription, permission-denied, unavailable, and recognition-error states. Provide stop/cancel and let the user edit the transcript before it is saved. Do not start listening automatically on opening the ticket.
- Confirm whether the selected platform API sends audio off device before shipping. If any speech provider requires an account/key or sends audio to a service, that requires a separate product decision and the Setup Assistant flow; it is not assumed by this plan.

## UI and interaction

- Put a compact, optional **Trade journal** section in the ticket after the order details and before the submit action. It contains a multiline description field, a Speak control, and snapshot capture/preview/remove controls. Keep it collapsed or compact when unused; no field, permission, or capture action blocks order submission.
- Capture only from the chart that opened the ticket. If no chart context exists, allow text and explain why capture is unavailable; do not silently capture a different focused chart.
- Add a side panel to the Trades table rather than a tooltip, so the image can be inspected at useful size and the text can wrap. Keep the table usable at narrow widths by sharing the existing right-panel space or opening a detail sheet when the dock cannot fit.
- Hover opens the preview with a short, stable delay; moving between row and panel must not close it. Click/keyboard activation pins it open. Escape closes it. Do not make hover the only way to access the content.
- Render a thumbnail promptly and allow opening a larger in-app view. Include loading, corrupt-image, missing-image, long-description, empty and store-error states. Avoid rendering image blobs or decoding them on every frame; cache decoded/texture state in the view layer.
- Use neutral controls and theme tokens, stable egui IDs, `kit::TextEdit`, and localized `tr!`/`tr_n!`/`tr_c!` strings. Translate all new/reworded text in every locale. Check long translated labels, `en-XA`, keyboard access, light/dark themes and narrow windows.

## Implementation sequence

1. **Resolve model ownership.** Trace how Paper orders become open positions and closed trades. Choose a stable journal key that survives partial fills, protection orders, scale-ins and closes. Decide whether image bytes belong in a separate store table and define size limits and deletion behavior.
2. **Capture vertical slice.** Add a capture request from the chart ticket through the existing Paper/chart workspace boundary. Reuse the current read-only chart snapshot renderer, display a preview, and persist the image with a Paper order/trade record. Confirm indicator panes and chart overlays are included and the captured image is unchanged by later chart edits.
3. **Description editing.** Add the optional text field and host commands for create/edit/delete. Cover new order submission, existing trade editing, persistence reload and compatibility with older stored payloads.
4. **Trade detail panel.** Add hover, click and keyboard access from past trades, with a responsive side panel and a larger image view. Load image data only when requested and cache it outside the frame's repeated model reads.
5. **Voice transcription.** Implement the approved cross-platform speech route behind a narrow service boundary. Keep permission prompts user-initiated, transcript editable, and typed entry available on failures.
6. **Verification and docs.** Add behavior tests for journal/order association, partial fills, closes, serialization, image validation and edit/delete behavior. Manually inspect the ticket and panel in pictures at narrow and wide sizes, and test a chart containing multiple indicator panes. Document the feature for users on the documentation site.

## Open decisions before implementation

- Should journal data attach to each submitted order, each position/trade lineage, or both with one shared journal entry? The proposed behavior uses one optional entry that follows an order into its resulting trade.
- What are the maximum image dimensions/bytes and retention policy, and should images be included in any future sync/export path? The proposed first-release storage is a local SQLite BLOB in a separate table, outside Paper JSON and iCloud sync.
- Which supported speech recognition API meets the privacy and platform requirements? Voice should not ship until its on-device/network behavior is known.
- Should the capture include visible Paper order/position overlays when the global snapshot preference is off? The safe default is to exclude them, consistent with chart snapshot privacy settings.


## Implementation notes: storage foundation

Paper account snapshots are synced as a single account bundle, so user reflections and image
bytes are stored in the local-only `paper_trade_reflection` and `paper_trade_image` tables, not in
that bundle. Each row is scoped to an account and an explicit order or closed-trade ID. An absent
entry has no row. Descriptions are limited to 32 KiB of UTF-8; PNGs to 8 MiB, 4096 pixels per
side and 16 million pixels. Removing an account, order or closed trade removes its local
reflections and images. A host submission can commit a reflection in the same transaction as the
order; if that write fails, the order is not published.

The engine aggregates fills into one position per account and instrument, emits a closed trade for
each reduction, and can reverse a position in one fill. Positions and closed trades now carry the
IDs of all contributing entry orders; repeated partial fills do not duplicate an ID, and a reversal
starts a new lineage. A position from an older build has unknown lineage and remains unknown when
scaled in, rather than inventing an association. Closed-trade lookup returns all matching local
reflections separately. The order IDs follow Paper's existing ID mapping when the account syncs;
the reflection and image tables are not an export or sync format. Older app versions may omit the
lineage when rewriting an account, so those records must continue to be treated as unknown.

Paper tickets can save a typed reflection or a frozen chart image with the order. The capture is
bound to the chart identity, generation and market that opened the ticket; changing charts discards
the draft image. The snapshot preference controls trading overlays, and rasterization, encoding and
image-bearing submissions run on workers. Trades opens a delayed preview on wide panels and a
detail sheet on narrow panels; selecting a row pins the preview. Order-history rows open the
order's own reflection even when an older trade's lineage is unknown. Reflections and saved images
are read and decoded on a worker. The detail sheet can add, edit or remove text and remove an
image; removing text retains any image. The saved image can also be opened at a larger size. From
trade details, a matching focused chart can supply a replacement snapshot; the preview must be
saved to replace the old image. The voice route is not implemented yet.

Voice recognition remains undecided. Apple's Speech framework can require on-device recognition
only when the recognizer reports it is supported ([Apple](https://developer.apple.com/documentation/speech/sfspeechrecognitionrequest/requiresondevicerecognition)); otherwise that
route must be unavailable rather than sending audio off-device. Microsoft's newer on-device
speech API is currently documented as experimental and not for production
([Microsoft](https://learn.microsoft.com/en-us/windows/ai/apis/speech-recognition)). A supported
route for Windows and Linux has not been selected. Do not present voice as available until this
decision is made. Snapshot capture must retain the existing include-trading preference.

A possible cross-platform route is [whisper.cpp](https://github.com/ggml-org/whisper.cpp), which
supports local inference on macOS, Windows and Linux. It is not yet a selected or verified
dependency: the app has no microphone-capture service, and the engine's model files need a
reviewed distribution, storage and update policy. For example, the upstream base English model is
about 141 MB ([model documentation](https://github.com/ggml-org/whisper.cpp/blob/master/models/README.md));
language coverage, model licensing and performance on supported hardware still need assessment.
Any integration must meet the repository's dependency and release rules, explain microphone access
in Setup Assistant, and keep audio on device. Do not fetch a model or enable voice implicitly.
