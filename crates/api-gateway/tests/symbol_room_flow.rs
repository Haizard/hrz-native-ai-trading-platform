//! Symbol chat rooms (`docs/26`) against the real router and database.
//!
//! One room per symbol, for paid subscribers: a trader joins, the join creates
//! the room's anchor workspace and seeds one message, broadcasts are stored in
//! the advocate's transcript and streamed to every socket watching the symbol.
//! A Free account is refused at every room route with an upgrade error.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use futures::StreamExt;
use serde_json::{json, Value};

fn symbol() -> String {
    format!("T{}USDT", uuid::Uuid::new_v4().simple().to_string()[..6].to_uppercase())
}

async fn join(h: &common::Harness, token: &str, symbol: &str, first: &str) -> Value {
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{symbol}/join"),
            json!({ "workspace_name": format!("{symbol} room"), "first_message": first }),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "join failed: {body}");
    body
}

#[tokio::test]
async fn joining_creates_one_advocate_and_seeds_one_message() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register_with_plan("core").await;
    let room = symbol();

    let first = join(&h, &user.token, &room, "watching the sweep").await;
    assert_eq!(first["symbol"], room);
    assert!(first["workspace_id"].as_str().is_some_and(|id| !id.is_empty()));

    // A second join is the same membership, not a second advocate and not a
    // second introduction.
    let again = join(&h, &user.token, &room, "watching the sweep").await;
    assert_eq!(again["workspace_id"], first["workspace_id"]);

    let advocates = h
        .ok(&format!("/symbol-rooms/{room}/advocates"), Some(&user.token))
        .await;
    let list = advocates.as_array().expect("an array");
    assert_eq!(list.len(), 1, "one advocate after two joins: {advocates}");
    assert_eq!(list[0]["user_id"], user.id.to_string());

    let messages = h
        .ok(&format!("/symbol-rooms/{room}/messages"), Some(&user.token))
        .await;
    let texts: Vec<&str> = messages
        .as_array()
        .expect("an array")
        .iter()
        .map(|row| row["content"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(texts, vec!["watching the sweep"], "{messages}");

    // The workspace the join created is the user's own.
    let workspaces = h.ok("/indicator-workspaces", Some(&user.token)).await;
    assert!(
        workspaces
            .as_array()
            .expect("an array")
            .iter()
            .any(|w| w["id"] == first["workspace_id"]),
        "the room workspace is listed for its owner: {workspaces}"
    );

    user.cleanup(&h.database).await;
}

#[tokio::test]
async fn broadcast_requires_membership_and_reaches_other_advocates() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let alice = h.register_with_plan("core").await;
    let bob = h.register_with_plan("core").await;
    let room = symbol();
    join(&h, &alice.token, &room, "alice joined").await;

    // Bob has not joined: told exactly that.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "bob talking to himself" }),
            Some(&bob.token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "NOT_IN_SYMBOL_ROOM");

    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "signal long above the reclaim" }),
            Some(&alice.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["symbol"], room);

    // A stranger who joins later reads the whole transcript, history included.
    join(&h, &bob.token, &room, "bob joined").await;
    let messages = h
        .ok(&format!("/symbol-rooms/{room}/messages"), Some(&bob.token))
        .await;
    let texts: Vec<&str> = messages
        .as_array()
        .expect("an array")
        .iter()
        .map(|row| row["content"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        texts,
        vec![
            "alice joined",
            "signal long above the reclaim",
            "bob joined"
        ],
        "{messages}"
    );
    let authors: Vec<&str> = messages
        .as_array()
        .expect("an array")
        .iter()
        .map(|row| row["user_id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(authors[1], alice.id.to_string());

    // Empty content and anonymous broadcasts are refused.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "   " }),
            Some(&alice.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "no token" }),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    alice.cleanup(&h.database).await;
    bob.cleanup(&h.database).await;
}

#[tokio::test]
async fn leaving_removes_the_advocate_and_keeps_the_workspace() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register_with_plan("core").await;
    let room = symbol();
    join(&h, &user.token, &room, "hello").await;

    let (status, body) = h
        .post(&format!("/symbol-rooms/{room}/leave"), json!({}), Some(&user.token))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["symbol"], room);

    let advocates = h
        .ok(&format!("/symbol-rooms/{room}/advocates"), Some(&user.token))
        .await;
    assert_eq!(advocates.as_array().map(Vec::len), Some(0));

    // Leaving a room you are not in is a 404, not a silent success.
    let (status, body) = h
        .post(&format!("/symbol-rooms/{room}/leave"), json!({}), Some(&user.token))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // The workspace and its transcript stay the user's.
    let workspaces = h.ok("/indicator-workspaces", Some(&user.token)).await;
    assert_eq!(
        workspaces.as_array().map(Vec::len),
        Some(1),
        "the workspace survives leaving the room: {workspaces}"
    );

    user.cleanup(&h.database).await;
}

#[tokio::test]
async fn the_room_socket_streams_the_broadcast() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register_with_plan("core").await;
    let room = symbol();
    join(&h, &user.token, &room, "seed").await;
    let base = h.serve().await;

    let mut socket = tokio_tungstenite::connect_async(format!(
        "ws://{base}/ws/symbol-room/{room}?token={}",
        user.token
    ))
    .await
    .expect("the socket upgrades")
    .0;

    let subscribed = read_frame(&mut socket).await;
    assert_eq!(subscribed["type"], "subscribed");
    assert_eq!(subscribed["detail"]["symbol"], room);
    assert_eq!(
        subscribed["detail"]["history"][0]["content"], "seed",
        "a late joiner gets the history first: {subscribed}"
    );

    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "live signal" }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let frame = read_frame(&mut socket).await;
    assert_eq!(frame["type"], "data", "{frame}");
    assert_eq!(frame["payload"]["content"], "live signal", "{frame}");
    assert_eq!(frame["payload"]["symbol"], room);

    let _ = socket.close(None).await;
    user.cleanup(&h.database).await;
}

#[tokio::test]
async fn free_and_anonymous_callers_are_refused() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register().await;
    let room = symbol();

    // Joining, reading the room, and broadcasting all need a paid plan.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/join"),
            json!({ "workspace_name": format!("{room} room"), "first_message": "hi" }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(body["error"]["code"], "PLAN_FEATURE_REQUIRED", "{body}");
    assert_eq!(body["error"]["details"]["feature"], "symbol_rooms", "{body}");
    assert_eq!(body["error"]["details"]["required_plan"], "core", "{body}");

    for path in [
        format!("/symbol-rooms/{room}/advocates"),
        format!("/symbol-rooms/{room}/messages"),
    ] {
        let (status, body) = h.get(&path, Some(&user.token)).await;
        assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "PLAN_FEATURE_REQUIRED", "{path}: {body}");
        let (status, _) = h.get(&path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} anonymous");
    }

    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "signal long" }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");

    // The live socket refuses a Free token before the upgrade.
    let base = h.serve().await;
    let free = tokio_tungstenite::connect_async(format!(
        "ws://{base}/ws/symbol-room/{room}?token={}",
        user.token
    ))
    .await;
    assert!(free.is_err(), "a Free account must not open a room socket");
    let anonymous = tokio_tungstenite::connect_async(format!("ws://{base}/ws/symbol-room/{room}")).await;
    assert!(anonymous.is_err(), "an anonymous caller must not open a room socket");

    user.cleanup(&h.database).await;
}

#[tokio::test]
async fn a_broadcast_can_carry_a_chart_image() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register_with_plan("core").await;
    let room = symbol();
    join(&h, &user.token, &room, "seed").await;
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    // An image alone is a valid message.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "", "attachment": png }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Text and image together keep both.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "BTC sweep reclaim", "attachment": png }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let messages = h
        .ok(&format!("/symbol-rooms/{room}/messages"), Some(&user.token))
        .await;
    let list = messages.as_array().expect("an array");
    assert_eq!(list.len(), 3, "{messages}");
    assert!(list[0].get("attachment").is_none(), "the seed has no image: {}", list[0]);
    assert_eq!(list[1]["content"], "");
    assert_eq!(list[1]["attachment"], png, "{messages}");
    assert_eq!(list[2]["content"], "BTC sweep reclaim");
    assert_eq!(list[2]["attachment"], png, "{messages}");

    // A non-image data URL is refused rather than stored.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "x", "attachment": "data:text/html;base64,PGgxPmhpPC9oMT4=" }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "ATTACHMENT_INVALID", "{body}");

    // Empty text with no image is still refused.
    let (status, body) = h
        .post(
            &format!("/symbol-rooms/{room}/broadcast"),
            json!({ "content": "   " }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    user.cleanup(&h.database).await;
}

/// The next JSON frame from a room socket, within ten seconds.
async fn read_frame(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let next = tokio::time::timeout(remaining, socket.next()).await;
        let Ok(Some(Ok(message))) = next else {
            panic!("no frame arrived within ten seconds");
        };
        let text = match message {
            tokio_tungstenite::tungstenite::Message::Text(text) => text.to_string(),
            tokio_tungstenite::tungstenite::Message::Binary(bytes) => {
                String::from_utf8_lossy(&bytes).to_string()
            }
            _ => continue,
        };
        return serde_json::from_str::<Value>(&text).expect("a JSON frame");
    }
}
