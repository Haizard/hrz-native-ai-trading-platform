# 26 — Symbol Chat Rooms (paid plans, one room per symbol)

## The idea

One chat per symbol, for paid subscribers. Traders on a paid plan join the room for
BTCUSDT, discuss and analyse that symbol, and every signal-like message can be pushed
to a Telegram bot. The room is anchored by a user-owned workspace (the same
`indicator_workspaces` table the studio already owns), so the transcript is real,
persisted, and owned — not a throwaway buffer.

## Sharing chart analysis (images)

A room message may carry one image. `POST /symbol-rooms/{symbol}/broadcast` accepts
an optional `attachment`: a base64 image data URL (`data:image/png|jpeg|webp|gif;base64,...`).
The image is decoded at most 2 MB; anything else is refused with 400 `ATTACHMENT_INVALID`
(or `ATTACHMENT_TOO_LARGE`). The content may be empty when an image is attached.

- The image is stored in the message `payload.attachment` and returned on every
  message read and on the live socket, so it persists with the room transcript.
- The Room tab has **Share chart** (captures the active chart as an image) and
  **Image** (picks a picture from the device; it is downscaled before sending).
  The standalone `/symbol-chat` page renders received images.
- The Telegram bridge forwards the text part only; a caption-less image is not
  sent to Telegram.

## News and events inside the room

The Room tab shows a compact **News & events** block for the active symbol:
- Upcoming economic releases from `GET /econ/next` (which now carries `name` and
  `description` per release), each with a live countdown and a **Remind** button.
- Recent headlines from `GET /news/latest` filtered by the symbol's tag (`btc`,
  `eth`, `sol`, `xrp`, `gold`, `dollar`), each with a short plain-text summary
  (parsed from the feed's `description`/`summary`, max 240 characters) and the
  source and time.

A reminder is stored in this browser (`localStorage` key `hrz.room.reminders`) and
fires 15 minutes before the release: an in-panel alert plus a browser
notification when the browser allows notifications. Reminders are client-side;
they fire while the chart page is open. The full blog-style view of the same news
and events is the `/news` page (`frontend/app/news.html`).

## Where the chat lives

- In the workstation, the chat is the **Room** tab of the right inspector on the
  Charts page (`frontend/app/index.html`, `#pane-room`). It sits beside the chart and
  follows the active chart's symbol: change the chart symbol and the tab reloads that
  symbol's room. The script is `frontend/app/chat/room_panel.js`; its styles are in
  `frontend/app/styles/inspector.css`.
- The standalone page `/symbol-chat` (`frontend/app/symbol-chat.html`) still serves
  the same rooms full page.

## Paid plan gate

The plan matrix has a `symbol_rooms` feature flag (`crates/api-gateway/src/billing/plans.rs`):
Free is `false`; Core, Pro, Elite and Desk are `true`. Every room route except `leave`
checks `Feature::SymbolRooms` and answers 402 `PLAN_FEATURE_REQUIRED` (with
`details.feature = "symbol_rooms"`, `details.required_plan = "core"`) for a Free or
anonymous caller:

| Route | Free / anonymous |
| --- | --- |
| `POST /symbol-rooms/{symbol}/join` | 401 without a token, 402 on Free |
| `POST /symbol-rooms/{symbol}/leave` | 401 without a token; no plan check |
| `GET /symbol-rooms/{symbol}/advocates` | 401 without a token, 402 on Free |
| `POST /symbol-rooms/{symbol}/broadcast` | 401 without a token, 402 on Free |
| `GET /symbol-rooms/{symbol}/messages` | 401 without a token, 402 on Free |
| `WS /ws/symbol-room/{symbol}` | 401 without `?token=`, 402 on Free |

In the Room tab, the script reads `features.symbol_rooms` from
`GET /billing/subscription` (and treats a 402 from any room route as the same answer).
When the feature is absent it shows an upgrade card with a **See plans** button that
opens the Account panel on the plan section.

When a deployment has no database, billing is absent too (`enforce_feature` returns
`Ok(None)`), and the room routes answer 503 in any case.

## What "one chat per symbol" means

- Each symbol has exactly one room.
- A user joins a room once. Joining creates:
  - a workspace named after the symbol (owned by the user), and
  - an advocacy link in `symbol_room_advocates`.
- The room's history is the joining user's workspace transcript. Other advocates read
  the symbol by replaying the same symbol's advocates' workspaces, broadcast by the
  gateway's symbol-room bus.
- Leaving removes the advocacy link; the workspace and its messages remain the user's.

## Routes

Backed by `crates/db/migrations/0031_symbol_rooms.sql` and the additions in
`crates/db/src/indicator_workspaces.rs`.

### `POST /symbol-rooms/{symbol}/join`

Body:
```json
{
  "workspace_name": "BTCUSDT room",
  "first_message": "looking at the sweep above prev day high"
}
```

Behaviour:
- Normalises the symbol to uppercase.
- Finds the user's existing workspace for that symbol (`indicator_workspaces`) or
  creates one named `workspace_name`.
- On the first join only, seeds one user message into that workspace's transcript
  (`first_message`, when not empty). A re-join is idempotent: same advocate, same
  workspace, no second seed.
- Inserts or refreshes the advocate row in `symbol_room_advocates`.
- Returns the workspace id and joined state.

Errors:
- 401 without a token.
- 402 (`PLAN_FEATURE_REQUIRED`) when the caller is on the Free plan.
- 503 without a database.
- 400 if the body is empty or the symbol is empty.

### `POST /symbol-rooms/{symbol}/leave`

Removes the user's advocacy link for that symbol. The workspace is not deleted.

Errors:
- 404 when the user is not an advocate of that symbol.
- 401 without a token.
- 503 without a database.

### `GET /symbol-rooms/{symbol}/advocates`

Returns the advocates currently in the room: user id, workspace id, joined_at.

Errors:
- 401 without a token.
- 402 (`PLAN_FEATURE_REQUIRED`) on Free.
- 503 without a database.

### `POST /symbol-rooms/{symbol}/broadcast`

Body:
```json
{
  "content": "liquidity sweep holding, delta turning up"
}
```

Behaviour:
- Verifies the caller is an advocate of that symbol.
- Writes the message into the caller's workspace transcript.
- Broadcasts a `SymbolRoomMessage` on the symbol-room bus so every connected
  advocate receives it over WebSocket.

Errors:
- 403 (`NOT_IN_SYMBOL_ROOM`) when the caller is not an advocate of that symbol.
- 400 on empty content.
- 401 without a token.
- 402 (`PLAN_FEATURE_REQUIRED`) on Free.
- 503 without a database.

When `TELEGRAM_BOT_TOKEN` and `TELEGRAM_CHAT_ID` are set, the gateway also forwards
broadcasts to Telegram (see below). The forward is fire-and-forget: a Telegram
outage never fails or delays the broadcast response.

### `GET /symbol-rooms/{symbol}/messages`

Returns the room transcript for the symbol: every advocate's workspace messages
for that symbol, oldest first, each with `user_id`, `symbol`, `content`, `sent_at`.
Requires a token on a paid plan: 401 without a token, 402 on Free. 503 without a
database.

## WebSocket

`/ws/symbol-room/{symbol}?token=...` — one socket per symbol room.

The token is required in the query string (a handshake carries no header). An
anonymous or Free caller is refused before the upgrade. A client that has joined the
room receives:
- a `subscribed` frame on open,
- every `broadcast` the room emits,
- a `notice` if the client has not joined the room yet.

The room bus is `SymbolRoomBus` in `crates/api-gateway/src/symbol_room_routes.rs`
(`SymbolRoomBus::global()`). It is one channel per symbol, created on demand. The
gateway owns the bus and the WebSocket fan-out; `db` owns the persistence and the
advocate lookups.

## Telegram bridge

The symbol room has an optional Telegram outbound sink. When configured, every
`broadcast` (optionally filtered by a signal classifier) is forwarded to a Telegram
bot as a message in a channel or group.

Configuration (environment):
- `TELEGRAM_BOT_TOKEN` — the bot's token.
- `TELEGRAM_CHAT_ID` — the target chat or channel.
- `TELEGRAM_SIGNAL_PREFIX` — optional, case-insensitive; when set, only messages
  whose text starts with this prefix are forwarded. When absent, every broadcast
  is forwarded.
- `TELEGRAM_API_BASE` — optional, default `https://api.telegram.org`; used by tests
  with a local mock endpoint.

The bridge runs inside the gateway (`symbol_room_routes.rs`, `send_to_telegram`):
- The gateway writes the broadcast to the room bus and spawns the forward.
- The forward is a `POST {api_base}/bot{token}/sendMessage` with
  `{ chat_id, text: "[SYMBOL] content" }`.

This keeps Telegram outages from taking down the room. A failed forward is logged
and skipped; it does not drop the room message.

## Signal routing

The forwarded Telegram message contains:
- the symbol, as the `[SYMBOL]` prefix of the text,
- the message content.

The structured signal card (entry, stop, target, R:R) is not built: the room
stores and forwards the human-readable message only.

## Ownership and privacy

- The room is shared by paid subscribers. Any subscriber who joins can read the
  broadcasts; Free and anonymous callers cannot.
- Each advocate's workspace is still owned by that advocate. A user cannot read
  another advocate's workspace directly via `GET /indicator-workspaces/{id}` — the
  room is the sanctioned shared surface.
- The Telegram bot sees what the room broadcasts. It does not get access to the
  database.

## Non-goals for this spec

- Threaded replies inside a message. The room is a broadcast transcript; replies are
  new broadcasts that reference the symbol and, optionally, the prior message by id.
- DMs between traders. That is a separate product.
- Moderation console. Reports are written to an audit table; removal is a database
  action for now.
- Per-user settings for Telegram delivery. One deployment-wide config for the bridge.

## Done criteria

- A user can join a symbol room and see broadcasts from other advocates.
- Leaving the room removes the advocacy link without deleting the workspace.
- Telegram forwarding works when the env vars are set; it is a no-op when they are not.
- A failed Telegram forward does not drop the room message.
- The room bus is one channel per symbol, created on demand.
