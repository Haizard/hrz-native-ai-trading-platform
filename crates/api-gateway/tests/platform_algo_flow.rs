//! Platform algo bot analysis + paper execution flow through the real router.
//!
//! Skips when `DATABASE_URL` is not configured (same convention as the other
//! gateway integration tests).

mod common;

use axum::http::StatusCode;
use common::Harness;
use serde_json::json;

fn seed(h: &Harness, symbol: &str, timeframe: &str, count: usize, uptrend: bool) {
    let parsed: analytics_core::types::Timeframe = timeframe.parse().expect("known timeframe");
    let step_ns = parsed.nanos();
    let history = h.supervisor.history();
    let now_ns = market_data::symbols::now_ns();
    let newest_open = (now_ns / step_ns) * step_ns;
    for index in 0..count {
        let i = index as f64;
        let close = if uptrend {
            100.0 + i * 0.25 + (index % 5) as f64 * 0.02
        } else {
            200.0 - i * 0.2 + (index % 7) as f64 * 0.03
        };
        let open = close - 0.2;
        history.record_closed(&analytics_core::Candle {
            symbol: symbol.to_string(),
            timeframe: parsed,
            open_time: newest_open - (count as i64 - 1 - index as i64) * step_ns,
            open,
            high: close + 0.3,
            low: open - 0.3,
            close,
            volume: 20.0,
            buy_volume: 12.0,
            sell_volume: 8.0,
        });
    }
}

#[tokio::test]
async fn platform_algo_analyze_and_paper_run_once_are_wired() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let symbol = format!("ZZPLT{}", uuid::Uuid::new_v4().simple())
        .to_uppercase()
        .chars()
        .take(14)
        .collect::<String>();
    for tf in ["4h", "1h", "15m", "5m"] {
        seed(&h, &symbol, tf, 120, true);
    }

    let admin = Some(common::PLATFORM_ADMIN_TOKEN);
    let (status, body) = h
        .get(
            &format!("/platform/algo/analyze?symbol={symbol}&ladder=4h,1h,15m,5m&lookback=120"),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["symbol"], symbol);
    assert!(body["decision"]["decision"].as_str().is_some(), "{body}");
    assert!(
        body["decision"]["slave_reports"].as_array().is_some(),
        "{body}"
    );

    let venue = format!("binance-test-{}", uuid::Uuid::new_v4().simple());
    let (status, body) = h
        .post(
            "/platform/algo/run-once",
            json!({
                "symbols": [symbol],
                "ladder": "4h,1h,15m,5m",
                "lookback": 120,
                "venue": venue,
                "persist": true,
                "capital": 10000.0
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(body["bot_id"].as_str().is_some(), "{body}");
    assert!(body["run_id"].as_str().is_some(), "{body}");
    let decisions = body["decisions"].as_array().expect("decisions array");
    assert_eq!(decisions.len(), 1, "{body}");
    assert!(decisions[0]["execution"]["status"].as_str().is_some(), "{body}");

    let bot_id: uuid::Uuid = body["bot_id"].as_str().unwrap().parse().unwrap();
    let run_id: uuid::Uuid = body["run_id"].as_str().unwrap().parse().unwrap();
    assert!(
        db::platform_algo::list_runs(h.database.pool(), bot_id, 10)
            .await
            .expect("runs readable")
            .iter()
            .any(|r| r.id == run_id),
        "run row persisted"
    );
    // Persisted ledger endpoints are queryable even when the decision was WAIT.
    let _orders = db::platform_algo::list_orders(h.database.pool(), bot_id, 50)
        .await
        .expect("orders readable");
    let _positions = db::platform_algo::list_positions(h.database.pool(), bot_id, 50)
        .await
        .expect("positions readable");

    // A second run reuses the same bot row (no duplicate bot config per tick)
    // and does not duplicate orders for the same bar.
    let (status, body2) = h
        .post(
            "/platform/algo/run-once",
            json!({
                "symbols": [symbol],
                "ladder": "4h,1h,15m,5m",
                "lookback": 120,
                "venue": venue,
                "persist": true
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body2}");
    assert_eq!(body2["bot_id"], body["bot_id"], "{body2}");
    assert_eq!(body2["ok"], true, "{body2}");

    // Dry run does not require persistence.
    let (status, dry) = h
        .post(
            "/platform/algo/run-once",
            json!({
                "symbols": [symbol],
                "ladder": "4h,1h,15m,5m",
                "lookback": 120,
                "venue": "dry-run-venue",
                "persist": false
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert!(dry["bot_id"].is_null(), "{dry}");
    assert!(dry["decisions"][0]["execution"]["status"].as_str().is_some(), "{dry}");

    db::platform_algo::delete_bot(h.database.pool(), bot_id)
        .await
        .expect("cleanup bot");
}

#[tokio::test]
async fn platform_algo_routes_require_platform_admin() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let admin = Some(common::PLATFORM_ADMIN_TOKEN);

    // No credentials at all => 401.
    let (status, _) = h.get("/platform/algo/status", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = h.get("/platform/algo/performance", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A bogus bearer token => 401.
    let (status, _) = h.get("/platform/algo/status", Some("not-a-real-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = h.get("/platform/algo/whoami", Some("not-a-real-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A normal authenticated user is not a platform operator => 403.
    let user = h.register().await;
    let (status, body) = h.get("/platform/algo/status", Some(&user.token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = h
        .get("/platform/algo/performance", Some(&user.token))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = h.get("/platform/algo/whoami", Some(&user.token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    user.cleanup(&h.database).await;

    // The configured operator token is allowed.
    let (status, body) = h.get("/platform/algo/status", admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(body["bots"].is_array(), "{body}");
    let (status, body) = h.get("/platform/algo/whoami", admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["operator"], true, "{body}");

    // The static admin page loads; its data is only served to operators.
    let (status, html) = h.get_text("/platform-admin", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Platform bot performance"), "{html}");
    assert!(html.contains("/assets/admin/performance.js"), "{html}");

    // The same gate covers the execution/analysis endpoints.
    let (status, _) = h
        .post(
            "/platform/algo/run-once",
            json!({"symbols": ["BTCUSDT"], "persist": false}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = h
        .get("/platform/algo/analyze?symbol=BTCUSDT", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn platform_algo_ops_routes_controls_and_scheduler_cycle() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let admin = Some(common::PLATFORM_ADMIN_TOKEN);
    let symbol = format!("ZZOPS{}", uuid::Uuid::new_v4().simple())
        .to_uppercase()
        .chars()
        .take(14)
        .collect::<String>();
    for tf in ["4h", "1h", "15m", "5m"] {
        seed(&h, &symbol, tf, 120, true);
    }
    let venue = format!("binance-ops-{}", uuid::Uuid::new_v4().simple());
    let (status, body) = h
        .post(
            "/platform/algo/run-once",
            json!({
                "symbols": [symbol],
                "ladder": "4h,1h,15m,5m",
                "lookback": 120,
                "venue": venue,
                "persist": true,
                "capital": 10000.0
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bot_id = body["bot_id"].as_str().expect("bot id").to_string();

    // Status lists bots with latest run / ledger summary.
    let status_body = h.ok("/platform/algo/status", admin).await;
    assert!(
        status_body["bots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["bot"]["id"] == bot_id),
        "{status_body}"
    );

    // Config read + update with validation.
    let cfg = h
        .ok(&format!("/platform/algo/config?bot_id={bot_id}"), admin)
        .await;
    assert_eq!(cfg["bot"]["id"], bot_id, "{cfg}");
    let (status, updated) = h
        .put(
            "/platform/algo/config",
            json!({
                "bot_id": bot_id,
                "symbols": ["btcusdt", symbol, symbol],
                "ladder": "4h,1h,15m,5m",
                "cadence_sec": 300,
                "capital": 12000.0,
                "max_daily_loss_pct": 3.0,
                "max_position_pct": 4.0,
                "max_open_positions": 2,
                "symbol_cooldown_sec": 120
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["bot"]["capital"], 12000.0, "{updated}");
    assert_eq!(updated["bot"]["symbol_universe"], json!(["BTCUSDT", symbol]), "{updated}");
    assert_eq!(updated["bot"]["max_open_positions"], 2, "{updated}");

    let (status, rejected) = h
        .put(
            "/platform/algo/config",
            json!({"bot_id": bot_id, "max_position_pct": 500.0}),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    // Audit views are queryable and shaped.
    let runs_body = h
        .ok(&format!("/platform/algo/runs?bot_id={bot_id}&limit=10"), admin)
        .await;
    assert!(
        !runs_body["runs"].as_array().unwrap().is_empty(),
        "{runs_body}"
    );
    let decisions_body = h
        .ok(
            &format!("/platform/algo/decisions?bot_id={bot_id}&symbol={symbol}&limit=10"),
            admin,
        )
        .await;
    assert!(
        !decisions_body["decisions"].as_array().unwrap().is_empty(),
        "{decisions_body}"
    );
    let orders_body = h
        .ok(&format!("/platform/algo/orders?bot_id={bot_id}"), admin)
        .await;
    assert!(orders_body["orders"].is_array(), "{orders_body}");
    let positions_body = h
        .ok(&format!("/platform/algo/positions?bot_id={bot_id}"), admin)
        .await;
    assert!(positions_body["positions"].is_array(), "{positions_body}");
    let health_body = h
        .ok(&format!("/platform/algo/slaves/health?bot_id={bot_id}"), admin)
        .await;
    let slaves = health_body["slaves"].as_array().expect("slave health array");
    assert!(!slaves.is_empty(), "{health_body}");
    assert!(slaves.iter().any(|s| s["slave_id"] == "orderflow_footprint" || s["reports"].as_i64().unwrap_or(0) > 0), "{health_body}");

    // Pause / kill-switch / resume transition the bot row.
    let (status, paused) = h
        .post(
            "/platform/algo/pause",
            json!({"bot_id": bot_id, "reason": "test pause"}),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["bot"]["status"], "paused", "{paused}");

    let (status, killed) = h
        .post(
            "/platform/algo/kill-switch",
            json!({"bot_id": bot_id, "enabled": true, "reason": "test kill"}),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{killed}");
    assert_eq!(killed["kill_switch"], true, "{killed}");
    assert_eq!(killed["bot"]["status"], "killed", "{killed}");

    let (status, resumed) = h
        .post(
            "/platform/algo/resume",
            json!({"bot_id": bot_id, "reason": "test resume"}),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["bot"]["status"], "active", "{resumed}");
    assert_eq!(resumed["bot"]["kill_switch"], false, "{resumed}");

    // Overlap guard: while a run holds the single-flight lock, run-once is 409.
    {
        let _guard = h.platform_algo.try_begin_run().expect("lock free");
        let (status, busy) = h
            .post(
                "/platform/algo/run-once",
                json!({
                    "symbols": [symbol],
                    "ladder": "4h,1h,15m,5m",
                    "lookback": 120,
                    "venue": venue,
                    "persist": true
                }),
                admin,
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{busy}");
        assert_eq!(busy["error"]["code"], "RUN_IN_PROGRESS", "{busy}");
    }

    // Scheduler tick reads the persisted bot config (ignoring bogus defaults)
    // and completes one persisted run over fixture data.
    let cycle = api_gateway::platform_algo_routes::run_scheduled_once(
        h.state.clone(),
        &venue,
        vec!["BOGUSSYMBOL".to_string()],
        "4h",
        120,
    )
    .await
    .expect("scheduled cycle");
    assert_eq!(cycle["ok"], true, "{cycle}");
    assert_eq!(cycle["bot_id"], bot_id, "{cycle}");
    assert_eq!(cycle["symbols_scanned"], 2, "{cycle}");
    assert_eq!(cycle["errors"], json!([]), "{cycle}");

    // Summary exposes latest run, decision/reason breakdown and slave health.
    let (status, summary) = h
        .get(
            &format!("/platform/algo/summary?bot_id={bot_id}&limit=50"),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["ok"], true, "{summary}");
    assert!(summary["latest_run"]["id"].is_string(), "{summary}");
    assert!(summary["open_position_count"].is_number(), "{summary}");
    assert!(summary["slaves"].is_array(), "{summary}");
    assert!(summary["decision_breakdown"].is_object(), "{summary}");
    assert!(summary["reason_breakdown"].is_object(), "{summary}");

    // Operator performance dashboard payload is complete and shaped.
    let perf = h
        .ok(&format!("/platform/algo/performance?bot_id={bot_id}"), admin)
        .await;
    assert_eq!(perf["ok"], true, "{perf}");
    assert_eq!(perf["bot"]["id"], bot_id, "{perf}");
    assert_eq!(perf["kpis"]["capital"], 12000.0, "{perf}");
    assert!(perf["kpis"]["realized_pnl"].is_number(), "{perf}");
    assert!(perf["kpis"]["win_rate_pct"].is_number(), "{perf}");
    assert!(perf["kpis"]["max_drawdown_pct"].is_number(), "{perf}");
    assert!(perf["equity_curve"].is_array(), "{perf}");
    assert!(perf["daily_pnl"].is_array(), "{perf}");
    assert!(perf["symbol_performance"].is_array(), "{perf}");
    assert!(perf["open_positions"].is_array(), "{perf}");
    assert!(perf["closed_positions"].is_array(), "{perf}");
    assert!(perf["decisions"]["recent"].is_array(), "{perf}");
    assert!(perf["slaves"].is_array(), "{perf}");
    assert!(perf["orders"]["recent"].is_array(), "{perf}");
    assert!(perf["runs"]["sampled"].as_u64().unwrap_or(0) >= 1, "{perf}");

    // Replay re-fuses stored slave reports and must match the stored decision.
    let replay_run_id = cycle["run_id"].as_str().expect("run id");
    let replay_symbol = cycle["decisions"][0]["symbol"]
        .as_str()
        .expect("decision symbol");
    let (status, replay) = h
        .post(
            "/platform/algo/replay",
            json!({ "run_id": replay_run_id, "symbol": replay_symbol }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["ok"], true, "{replay}");
    assert_eq!(replay["comparison"]["matched"], true, "{replay}");
    assert!(
        replay["comparison"]["differences"]
            .as_array()
            .is_some_and(|d| d.is_empty()),
        "{replay}"
    );

    // Validation limits: a run larger than the configured cap is rejected.
    let (status, too_many) = h
        .post(
            "/platform/algo/run-once",
            json!({
                "symbols": (0..60).map(|i| format!("SYM{i}USDT")).collect::<Vec<_>>(),
                "persist": false
            }),
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{too_many}");
    assert_eq!(too_many["error"]["code"], "TOO_MANY_SYMBOLS", "{too_many}");

    let bot_uuid: uuid::Uuid = bot_id.parse().unwrap();
    db::platform_algo::delete_bot(h.database.pool(), bot_uuid)
        .await
        .expect("cleanup bot");
}
