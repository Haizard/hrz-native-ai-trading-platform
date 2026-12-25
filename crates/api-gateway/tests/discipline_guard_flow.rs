//! Paid Discipline Guard: config, breach detection, hard blocking and flatten.

mod common;

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::json;

#[tokio::test]
async fn guard_activates_breaches_and_blocks_bot_actions() {
    let Some(h) = common::Harness::new().await else {
        return;
    };
    let user = h.register_with_plan("core").await;

    let (status, body) = h.get("/discipline-guard/status", Some(&user.token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entitled"], true);
    assert!(body["config"].is_null());

    let (status, body) = h
        .put(
            "/discipline-guard/config",
            json!({
                "enabled": true,
                "daily_max_loss_r": 2.0,
                "max_trades_per_day": 5,
                "max_consecutive_losses": 3,
                "panic_window_sec": 600,
                "panic_max_trades": 3,
                "cooldown_sec": 900,
                "daily_reset_utc_hour": 0
            }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["config"]["enabled"], true);

    // Insert a paper bot and two losing closed trades totalling -2.5R today.
    let strategy = db::strategies::create_strategy(
        h.database.pool(),
        user.id,
        "guard-test",
        "1.0",
        &json!({}),
        "guard-test",
    )
    .await
    .expect("strategy");
    let bot = db::bots::create_bot(h.database.pool(), user.id, strategy, "paper", None)
        .await
        .expect("bot");
    let now = Utc::now();
    for r in [-1.0, -1.5] {
        db::discipline_guard::insert_closed_trade(
            h.database.pool(),
            bot,
            "BTCUSDT",
            "buy",
            100.0,
            r,
            now,
        )
        .await
        .expect("trade");
    }

    let verdict = api_gateway::discipline_guard::evaluate(&h.database, user.id, now)
        .await
        .expect("evaluate");
    assert!(!verdict.is_allowed(), "daily loss must trip the guard");
    let api_gateway::discipline_guard::Verdict::Blocked { code, .. } = verdict else {
        unreachable!()
    };
    assert_eq!(code, "DAILY_LOSS_LIMIT");

    // Bot creation and resume are refused with a hard guard error, and all
    // active bots of this user are flattened/killed.
    let (status, body) = h
        .post(
            "/bots",
            json!({ "strategy_id": strategy.to_string(), "mode": "paper" }),
            Some(&user.token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "DISCIPLINE_GUARD_BREACH");

    let row = db::bots::get_bot(h.database.pool(), user.id, bot)
        .await
        .expect("bot row")
        .expect("bot exists");
    assert_eq!(row.status, "killed");

    let (status, body) = h.get("/discipline-guard/status", Some(&user.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"]["breached"], true);
    assert_eq!(body["state"]["breach_code"], "DAILY_LOSS_LIMIT");
    assert_eq!(body["state"]["flattened"], true);

    user.cleanup(&h.database).await;
}
