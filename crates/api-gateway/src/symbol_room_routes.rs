//! `/symbol-rooms/{symbol}` — one chat per symbol, for paid subscribers.
//!
//! A symbol room is anchored by a user-owned workspace, so the transcript is
//! real and persisted. Advocates join once; a broadcast is written to the
//! advocate's workspace transcript and fanned out on the symbol-room bus.
//! Every room route except `leave` requires a paid plan (`Feature::SymbolRooms`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

use crate::auth::UserContext;
use crate::billing::{enforce_feature, Feature};
use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::ws::WsAuth;
use crate::AppState;

/// How many room messages a slow reader may fall behind before it is lagged.
const ROOM_BUFFER: usize = 256;

/// A message broadcast into a symbol room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRoomMessage {
    /// The author.
    pub user_id: String,
    /// The symbol.
    pub symbol: String,
    /// The message text.
    pub content: String,
    /// An attached image as a data URL, when the sender shared a chart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<String>,
    /// When it was sent, unix nanos.
    pub sent_at: i64,
}

/// One channel per symbol, created on demand.
#[derive(Default)]
pub struct SymbolRoomBus {
    rooms: Mutex<HashMap<String, broadcast::Sender<SymbolRoomMessage>>>,
}

impl SymbolRoomBus {
    /// The process-wide bus. One bus, because a second one would be a second
    /// room nobody else can hear.
    pub fn global() -> &'static Arc<Self> {
        static BUS: OnceLock<Arc<SymbolRoomBus>> = OnceLock::new();
        BUS.get_or_init(|| Arc::new(SymbolRoomBus::default()))
    }

    /// Subscribe to a symbol room. Creates the channel on first use.
    pub fn subscribe(&self, symbol: &str) -> broadcast::Receiver<SymbolRoomMessage> {
        let symbol = symbol.to_uppercase();
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let tx = rooms
            .entry(symbol)
            .or_insert_with(|| broadcast::channel(ROOM_BUFFER).0);
        tx.subscribe()
    }

    /// Send a message to every current subscriber. No subscriber is not an
    /// error: the transcript has already been written.
    pub fn publish(&self, symbol: &str, message: SymbolRoomMessage) {
        let symbol = symbol.to_uppercase();
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let tx = rooms
            .entry(symbol)
            .or_insert_with(|| broadcast::channel(ROOM_BUFFER).0);
        let _ = tx.send(message);
    }
}

/// Join a symbol room.
#[derive(Debug, Deserialize)]
pub struct JoinBody {
    /// A human label for the user's workspace for this symbol.
    pub workspace_name: String,
    /// First message in the room.
    pub first_message: String,
}

/// Response for `POST /symbol-rooms/{symbol}/join`.
#[derive(Debug, Serialize)]
pub struct JoinResponse {
    pub workspace_id: String,
    pub symbol: String,
    pub joined_at: i64,
}

/// Leave a symbol room.
#[derive(Debug, Serialize)]
pub struct LeaveResponse {
    pub symbol: String,
}

/// One advocate in a symbol room.
#[derive(Debug, Serialize)]
pub struct AdvocateView {
    pub user_id: String,
    pub workspace_id: String,
    pub joined_at: i64,
}

/// Broadcast body.
#[derive(Debug, Deserialize)]
pub struct BroadcastBody {
    /// The room message. May be empty when an image is attached.
    #[serde(default)]
    pub content: String,
    /// An optional image attached to the message, as a base64 data URL
    /// (`data:image/png;base64,...`). A chart capture or an uploaded picture.
    #[serde(default)]
    pub attachment: Option<String>,
}

/// Largest image a room message may carry, in decoded bytes.
const MAX_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;

/// Accept only a base64 raster image data URL with a known type and a bounded
/// size. The value is stored in the message payload and rendered as an `<img>`,
/// so a non-image data URL (for example `data:text/html`) must never pass.
fn validate_attachment(value: &str) -> Result<String, ApiError> {
    let Some((header, data)) = value.split_once(',') else {
        return Err(ApiError::bad_request(
            "ATTACHMENT_INVALID",
            "the attachment must be a base64 image data URL",
        ));
    };
    let allowed = [
        "data:image/png;base64",
        "data:image/jpeg;base64",
        "data:image/webp;base64",
        "data:image/gif;base64",
    ];
    if !allowed.contains(&header) {
        return Err(ApiError::bad_request(
            "ATTACHMENT_INVALID",
            "the attachment must be a PNG, JPEG, WebP or GIF image",
        ));
    }
    let valid_base64 = !data.is_empty()
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    if !valid_base64 {
        return Err(ApiError::bad_request(
            "ATTACHMENT_INVALID",
            "the attachment is not valid base64 image data",
        ));
    }
    let decoded_bytes = (data.len() * 3) / 4;
    if decoded_bytes > MAX_ATTACHMENT_BYTES {
        return Err(ApiError::bad_request(
            "ATTACHMENT_TOO_LARGE",
            "the image is too large to share (max 2 MB)",
        ));
    }
    Ok(value.to_string())
}

/// Broadcast response.
#[derive(Debug, Serialize)]
pub struct BroadcastResponse {
    pub symbol: String,
    pub sent_at: i64,
}

/// The messages of one room, newest last, so a client that joins late can
/// read what it missed.
#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

fn database(state: &AppState) -> Result<&Arc<db::Database>, ApiError> {
    state.db.as_ref().ok_or_else(|| {
        ApiError::unavailable("no database configured; symbol rooms cannot be managed")
    })
}

/// `POST /symbol-rooms/{symbol}/join`
pub async fn join(
    State(state): State<AppState>,
    user: UserContext,
    Path(symbol): Path<String>,
    ApiJson(body): ApiJson<JoinBody>,
) -> Result<(StatusCode, Json<JoinResponse>), ApiError> {
    let database = database(&state)?;
    enforce_feature(&state, user.user_id, Feature::SymbolRooms).await?;
    let symbol = symbol.trim().to_ascii_uppercase();
    if symbol.is_empty() {
        return Err(ApiError::bad_request(
            "SYMBOL_REQUIRED",
            "a symbol room needs a symbol",
        ));
    }
    if body.workspace_name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "WORKSPACE_NAME_REQUIRED",
            "a workspace name is required",
        ));
    }
    let advocate = db::join_symbol_room(
        database.pool(),
        user.user_id,
        &symbol,
        body.workspace_name.trim(),
        body.first_message.trim(),
    )
    .await?
    .ok_or_else(|| ApiError::internal("symbol room join failed"))?;
    Ok((
        StatusCode::CREATED,
        Json(JoinResponse {
            workspace_id: advocate.workspace_id.to_string(),
            symbol,
            joined_at: advocate.joined_at,
        }),
    ))
}

/// `POST /symbol-rooms/{symbol}/leave`
pub async fn leave(
    State(state): State<AppState>,
    user: UserContext,
    Path(symbol): Path<String>,
) -> Result<Json<LeaveResponse>, ApiError> {
    let database = database(&state)?;
    let symbol = symbol.trim().to_ascii_uppercase();
    if !db::leave_symbol_room(database.pool(), user.user_id, &symbol).await? {
        return Err(ApiError::not_found("you are not in that symbol room"));
    }
    Ok(Json(LeaveResponse { symbol }))
}

/// `GET /symbol-rooms/{symbol}/advocates`
pub async fn advocates(
    State(state): State<AppState>,
    user: UserContext,
    Path(symbol): Path<String>,
) -> Result<Json<Vec<AdvocateView>>, ApiError> {
    let database = database(&state)?;
    enforce_feature(&state, user.user_id, Feature::SymbolRooms).await?;
    let symbol = symbol.trim().to_ascii_uppercase();
    let rows = db::list_symbol_room_advocates(database.pool(), &symbol).await?;
    Ok(Json(
        rows.into_iter()
            .map(|a| AdvocateView {
                user_id: a.user_id.to_string(),
                workspace_id: a.workspace_id.to_string(),
                joined_at: a.joined_at,
            })
            .collect(),
    ))
}

/// `POST /symbol-rooms/{symbol}/broadcast`
pub async fn broadcast(
    State(state): State<AppState>,
    user: UserContext,
    Path(symbol): Path<String>,
    ApiJson(body): ApiJson<BroadcastBody>,
) -> Result<(StatusCode, Json<BroadcastResponse>), ApiError> {
    let database = database(&state)?;
    enforce_feature(&state, user.user_id, Feature::SymbolRooms).await?;
    let symbol = symbol.trim().to_ascii_uppercase();
    let content = body.content.trim();
    let attachment = body
        .attachment
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(validate_attachment)
        .transpose()?;
    if content.is_empty() && attachment.is_none() {
        return Err(ApiError::bad_request(
            "BROADCAST_CONTENT_REQUIRED",
            "a broadcast needs content or an image",
        ));
    }
    let payload = match &attachment {
        Some(value) => serde_json::json!({ "attachment": value }),
        None => serde_json::json!({}),
    };
    // Writes to the advocate's workspace transcript. A caller who has not
    // joined that room has no transcript to write to, and is told so.
    let stored = db::broadcast_symbol_room_message(
        database.pool(),
        user.user_id,
        &symbol,
        content,
        &payload,
    )
    .await?
    .ok_or_else(|| {
        ApiError::coded(
            StatusCode::FORBIDDEN,
            "NOT_IN_SYMBOL_ROOM",
            "join the symbol room before you broadcast in it",
        )
    })?;
    let message = SymbolRoomMessage {
        user_id: user.user_id.to_string(),
        symbol: symbol.clone(),
        content: content.to_string(),
        attachment,
        sent_at: stored.created_at,
    };
    SymbolRoomBus::global().publish(&symbol, message.clone());
    // A caption-less image is not a Telegram signal; text messages forward
    // under the same prefix rule as before.
    if !content.is_empty() {
        forward_to_telegram(&message);
    }
    Ok((
        StatusCode::CREATED,
        Json(BroadcastResponse {
            symbol,
            sent_at: stored.created_at,
        }),
    ))
}

/// `GET /symbol-rooms/{symbol}/messages` — the room's recent transcript.
///
/// Requires a signed-in user on a paid plan, the same as every other room
/// read: the room is shared by subscribers, not by the open internet.
pub async fn history(
    State(state): State<AppState>,
    user: UserContext,
    Path(symbol): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Vec<SymbolRoomMessage>>, ApiError> {
    let database = database(&state)?;
    enforce_feature(&state, user.user_id, Feature::SymbolRooms).await?;
    let symbol = symbol.trim().to_ascii_uppercase();
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let rows = db::list_symbol_room_messages(database.pool(), &symbol, limit).await?;
    Ok(Json(
        rows.into_iter()
            .map(|row| SymbolRoomMessage {
                user_id: row.user_id.to_string(),
                symbol: symbol.clone(),
                content: row.content,
                attachment: row.attachment,
                sent_at: row.sent_at,
            })
            .collect(),
    ))
}

/// `/ws/symbol-room/{symbol}` — live messages of one symbol room.
///
/// A handshake cannot carry a header, so the session token comes in the query
/// string (`?token=`), the same as the agent socket. The caller must be on a
/// paid plan: an anonymous or Free caller is refused before the upgrade.
pub async fn stream(
    State(state): State<AppState>,
    Path(symbol): Path<String>,
    Query(auth): Query<WsAuth>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Ok(user) = crate::auth::authenticate_token(&state, auth.token.as_deref()) else {
        return ApiError::unauthorized("a `?token=` query parameter is required").into_response();
    };
    if let Err(error) = enforce_feature(&state, user.user_id, Feature::SymbolRooms).await {
        return error.into_response();
    }
    let symbol = symbol.trim().to_ascii_uppercase();
    if symbol.is_empty() {
        return ApiError::bad_request("SYMBOL_REQUIRED", "a symbol is required").into_response();
    }
    let recent = match state.db.as_ref() {
        Some(db) => db::list_symbol_room_messages(db.pool(), &symbol, 100)
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let rx = SymbolRoomBus::global().subscribe(&symbol);
    upgrade.on_upgrade(move |socket| room_loop(socket, symbol, recent, rx))
}

async fn room_loop(
    socket: WebSocket,
    symbol: String,
    recent: Vec<db::SymbolRoomMessageRow>,
    mut rx: broadcast::Receiver<SymbolRoomMessage>,
) {
    let (mut sink, mut stream) = socket.split();
    let hello = serde_json::json!({
        "type": "subscribed",
        "channel": format!("/ws/symbol-room/{symbol}"),
        "detail": {
            "symbol": symbol,
            "history": recent
                .into_iter()
                .map(|row| SymbolRoomMessage {
                    user_id: row.user_id.to_string(),
                    symbol: symbol.clone(),
                    content: row.content,
                    attachment: row.attachment,
                    sent_at: row.sent_at,
                })
                .collect::<Vec<_>>(),
        }
    });
    if sink
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            received = rx.recv() => match received {
                Ok(message) => {
                    let frame = serde_json::json!({ "type": "data", "payload": message });
                    if sink
                        .send(Message::Text(frame.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(dropped)) => {
                    let frame = serde_json::json!({ "type": "lagged", "dropped": dropped });
                    if sink
                        .send(Message::Text(frame.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    debug!(%e, "symbol room socket error");
                    break;
                }
            },
        }
    }
}

/// The text a room message becomes on Telegram, or `None` when the message is
/// not a signal.
///
/// Pure so the prefix rule is testable without a bot: an empty or absent
/// prefix forwards every message; a prefix only forwards messages that start
/// with it.
fn telegram_text(prefix: Option<&str>, symbol: &str, content: &str) -> Option<String> {
    if let Some(prefix) = prefix.map(str::trim).filter(|p| !p.is_empty()) {
        if !content.starts_with(prefix) {
            return None;
        }
    }
    Some(format!("[{symbol}] {content}"))
}

/// Where the Telegram forwarder sends, read once from the environment.
#[derive(Debug, Clone)]
pub(crate) struct TelegramConfig {
    pub token: String,
    pub chat_id: String,
    pub prefix: Option<String>,
    pub api_base: String,
}

impl TelegramConfig {
    /// The deployment's config, or `None` when Telegram is not configured.
    pub(crate) fn from_env() -> Option<Self> {
        let token = std::env::var("TELEGRAM_BOT_TOKEN").ok()?;
        let chat_id = std::env::var("TELEGRAM_CHAT_ID").ok()?;
        if token.trim().is_empty() || chat_id.trim().is_empty() {
            return None;
        }
        let api_base = std::env::var("TELEGRAM_API_BASE")
            .ok()
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "https://api.telegram.org".to_string());
        Some(Self {
            token: token.trim().to_string(),
            chat_id: chat_id.trim().to_string(),
            prefix: std::env::var("TELEGRAM_SIGNAL_PREFIX").ok(),
            api_base,
        })
    }

    /// The sendMessage URL. `TELEGRAM_API_BASE` exists so a test or a local
    /// mock can stand in for api.telegram.org.
    pub(crate) fn url(&self) -> String {
        format!(
            "{}/bot{}/sendMessage",
            self.api_base.trim().trim_end_matches('/'),
            self.token
        )
    }
}

/// Forward one room broadcast to the deployment's Telegram bot, when one is
/// configured (`TELEGRAM_BOT_TOKEN` and `TELEGRAM_CHAT_ID`). Fire-and-forget: a
/// Telegram outage must not drop a room message or hold the sender's request
/// open.
fn forward_to_telegram(message: &SymbolRoomMessage) {
    let Some(config) = TelegramConfig::from_env() else {
        return;
    };
    let _ = send_to_telegram(&config, message);
}

/// Start the forward, or return `None` when the message is not a signal.
fn send_to_telegram(
    config: &TelegramConfig,
    message: &SymbolRoomMessage,
) -> Option<tokio::task::JoinHandle<()>> {
    let text = telegram_text(config.prefix.as_deref(), &message.symbol, &message.content)?;
    let url = config.url();
    let chat_id = config.chat_id.clone();
    Some(tokio::spawn(async move {
        let client = reqwest::Client::new();
        let result = client
            .post(&url)
            .json(&serde_json::json!({ "chat_id": chat_id, "text": text }))
            .send()
            .await;
        match result {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => warn!(status = %response.status(), "telegram refused a room message"),
            Err(error) => warn!(%error, "telegram forward failed"),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_prefix_forwards_every_message() {
        assert_eq!(
            telegram_text(None, "BTCUSDT", "sweep reclaim").as_deref(),
            Some("[BTCUSDT] sweep reclaim")
        );
        assert_eq!(
            telegram_text(Some("   "), "ETHUSDT", "hello").as_deref(),
            Some("[ETHUSDT] hello")
        );
    }

    #[test]
    fn a_prefix_only_forwards_messages_that_start_with_it() {
        assert_eq!(
            telegram_text(Some("signal"), "BTCUSDT", "signal long 103250").as_deref(),
            Some("[BTCUSDT] signal long 103250")
        );
        assert_eq!(
            telegram_text(Some("signal"), "BTCUSDT", "just chatting"),
            None
        );
    }

    #[test]
    fn an_attachment_must_be_a_bounded_base64_image() {
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        assert!(validate_attachment(png).is_ok());
        let jpeg = format!("data:image/jpeg;base64,{}", "A".repeat(64));
        assert!(validate_attachment(&jpeg).is_ok());
        assert!(validate_attachment("data:text/html;base64,PGgxPmhpPC9oMT4=").is_err());
        assert!(validate_attachment("https://example.com/chart.png").is_err());
        assert!(validate_attachment("data:image/png;base64,not base64!").is_err());
        let huge = format!("data:image/png;base64,{}", "A".repeat(3_000_000));
        assert!(validate_attachment(&huge).is_err());
    }

    #[test]
    fn the_url_is_built_from_the_base_and_token() {
        let config = TelegramConfig {
            token: "123:abc".into(),
            chat_id: "-1001".into(),
            prefix: None,
            api_base: "http://127.0.0.1:9999/".into(),
        };
        assert_eq!(
            config.url(),
            "http://127.0.0.1:9999/bot123:abc/sendMessage"
        );
    }

    /// The forwarder really sends: a local HTTP listener stands in for
    /// api.telegram.org, receives one POST, and the body is the chat id and
    /// the `[SYMBOL] signal` text the spec promises.
    #[tokio::test]
    async fn the_forwarder_posts_the_signal_to_the_configured_endpoint() {
        use axum::routing::post;
        use std::time::Duration;

        let (tx, mut rx) = tokio::sync::mpsc::channel::<serde_json::Value>(1);
        let tx = std::sync::Arc::new(tx);
        let app = axum::Router::new().route(
            "/bot123:abc/sendMessage",
            post(move |Json(body): Json<serde_json::Value>| {
                let tx = std::sync::Arc::clone(&tx);
                async move {
                    let _ = tx.send(body).await;
                    Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a free port");
        let addr = listener.local_addr().expect("bind");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let config = TelegramConfig {
            token: "123:abc".into(),
            chat_id: "-1001".into(),
            prefix: Some("signal".into()),
            api_base: format!("http://{addr}"),
        };
        let message = SymbolRoomMessage {
            user_id: "u1".into(),
            symbol: "BTCUSDT".into(),
            content: "signal long 103250".into(),
            attachment: None,
            sent_at: 1,
        };
        let handle = send_to_telegram(&config, &message).expect("a signal is forwarded");
        let body = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the mock answers within five seconds")
            .expect("one request");
        let _ = handle.await;
        assert_eq!(body["chat_id"], "-1001");
        assert_eq!(body["text"], "[BTCUSDT] signal long 103250");

        // A chat message that does not start with the prefix is not sent.
        let chatter = SymbolRoomMessage {
            content: "just chatting".into(),
            ..message
        };
        assert!(send_to_telegram(&config, &chatter).is_none());
    }
}
