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

    let (status, body) = h
        .get(
            &format!("/platform/algo/analyze?symbol={symbol}&ladder=4h,1h,15m,5m&lookback=120"),
            None,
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
            None,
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
            None,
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
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert!(dry["bot_id"].is_null(), "{dry}");
    assert!(dry["decisions"][0]["execution"]["status"].as_str().is_some(), "{dry}");

    db::platform_algo::delete_bot(h.database.pool(), bot_id)
        .await
        .expect("cleanup bot");
}
