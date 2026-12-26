//! End-to-end (no DB) pipeline check: candles -> slaves -> master -> paper executor.

use std::collections::HashMap;

use analytics_core::types::{Candle, Timeframe, Trade};
use market_data::concepts::{ConceptEvent, ConceptStatus, Direction as ConceptDirection};
use platform_algo::{
    analyze_symbol, analyze_symbol_with_context, execute_paper_decision, BotStatus,
    ExecutionStatus, PaperExecutionConfig, PlatformBotConfig, Portfolio, PriceBar, TradeDecision,
};

fn series(symbol: &str, tf: Timeframe, count: usize, now_ns: i64) -> Vec<Candle> {
    let step = tf.nanos();
    let aligned = (now_ns / step) * step;
    (0..count)
        .map(|i| {
            let f = i as f64;
            let close = 100.0 + f * 0.15 + (i % 6) as f64 * 0.03;
            let open = close - 0.1;
            Candle {
                symbol: symbol.to_string(),
                timeframe: tf,
                open_time: aligned - (count as i64 - 1 - i as i64) * step,
                open,
                high: close + 0.25,
                low: open - 0.25,
                close,
                volume: 15.0,
                buy_volume: 9.0,
                sell_volume: 6.0,
            }
        })
        .collect()
}

#[test]
fn analysis_flows_into_paper_executor() {
    let symbol = "PIPEUSDT";
    let now_ns = 1_800_000_000_000_000_000i64;
    let ladder = [Timeframe::H4, Timeframe::H1, Timeframe::M15, Timeframe::M5];
    let data: Vec<(Timeframe, Vec<Candle>)> = ladder
        .iter()
        .map(|tf| (*tf, series(symbol, *tf, 120, now_ns)))
        .collect();

    let mut cfg = PlatformBotConfig::paper_v1("pipeline-test", "binance", vec![symbol.into()]);
    cfg.status = BotStatus::Active;
    cfg.capital = 10_000.0;
    cfg.risk.symbol_cooldown_sec = 0;

    let decision = analyze_symbol(&cfg, symbol, now_ns, &data, &[]);
    assert!(!decision.slave_reports.is_empty(), "slaves ran");

    let finest = data
        .iter()
        .min_by_key(|(tf, _)| tf.nanos())
        .and_then(|(tf, candles)| candles.last().map(|c| (*tf, c)))
        .expect("finest candle");
    let (tf, candle) = finest;
    let bar = PriceBar {
        open: candle.open,
        high: candle.high,
        low: candle.low,
        close: candle.close,
        bar_close_ns: candle.open_time + tf.nanos(),
    };

    let mut portfolio = Portfolio::new(cfg.capital);
    let outcome = execute_paper_decision(
        &mut portfolio,
        &cfg,
        &PaperExecutionConfig::default(),
        "pipeline-bot",
        &decision,
        &bar,
        now_ns,
    );
    if matches!(decision.decision, TradeDecision::Buy | TradeDecision::Sell) {
        assert_eq!(
            outcome.status,
            ExecutionStatus::Filled,
            "actionable decision should fill in paper: {}",
            outcome.reason
        );
        assert_eq!(portfolio.open_count(), 1);
        assert_eq!(outcome.orders.len(), 1);
    } else {
        assert_eq!(outcome.status, ExecutionStatus::NoAction);
        assert_eq!(portfolio.open_count(), 0);
    }

    // If a position opened, a stop-loss breach on the next bar must close it.
    if let Some(pos) = portfolio.position_for(symbol).cloned() {
        let mut broke = HashMap::new();
        broke.insert(symbol.to_string(), pos.stop_loss * 0.99);
        let _ = portfolio.equity(&broke);
        let stop_bar = PriceBar {
            open: pos.stop_loss * 0.995,
            high: pos.stop_loss,
            low: pos.stop_loss * 0.99,
            close: pos.stop_loss * 0.994,
            bar_close_ns: bar.bar_close_ns + tf.nanos(),
        };
        let closed = execute_paper_decision(
            &mut portfolio,
            &cfg,
            &PaperExecutionConfig::default(),
            "pipeline-bot",
            &decision,
            &stop_bar,
            now_ns + tf.nanos(),
        );
        assert_eq!(closed.status, ExecutionStatus::Filled, "{}", closed.reason);
        let trade = closed.closed.expect("position closed");
        assert_eq!(trade.exit_reason, "stop_loss");
        assert_eq!(portfolio.open_count(), 0);
    }
}

fn completed_series(symbol: &str, tf: Timeframe, count: usize, now_ns: i64) -> Vec<Candle> {
    let step = tf.nanos();
    let last_open = ((now_ns - step) / step) * step;
    (0..count)
        .map(|i| {
            let f = i as f64;
            let close = 100.0 + f * 0.15;
            let open = close - 0.1;
            Candle {
                symbol: symbol.to_string(),
                timeframe: tf,
                open_time: last_open - (count as i64 - 1 - i as i64) * step,
                open,
                high: close + 0.25,
                low: open - 0.25,
                close,
                volume: 15.0,
                buy_volume: 9.0,
                sell_volume: 6.0,
            }
        })
        .collect()
}

#[test]
fn all_concept_families_participate_with_real_inputs() {
    let symbol = "PIPEUSDT";
    let now_ns = 1_800_000_000_000_000_000i64;
    let ladder = [Timeframe::H4, Timeframe::H1, Timeframe::M15, Timeframe::M5];
    let data: Vec<(Timeframe, Vec<Candle>)> = ladder
        .iter()
        .map(|tf| (*tf, completed_series(symbol, *tf, 120, now_ns)))
        .collect();
    let mut cfg = PlatformBotConfig::paper_v1("concept-participation", "binance", vec![symbol.into()]);
    cfg.status = BotStatus::Active;
    cfg.capital = 10_000.0;

    // Every concept family is configured as an enabled voting slave.
    let concept_specs: Vec<_> = cfg
        .slaves
        .iter()
        .filter(|s| s.id.starts_with("concept_"))
        .collect();
    assert_eq!(concept_specs.len(), 11);
    assert!(concept_specs
        .iter()
        .all(|s| s.enabled && s.vote_eligible));

    // Missing non-candle inputs must stay explicitly unavailable, not neutral.
    let bare = analyze_symbol(&cfg, symbol, now_ns, &data, &[]);
    let enabled_slaves = cfg.slaves.iter().filter(|s| s.enabled).count();
    assert_eq!(bare.slave_reports.len(), enabled_slaves);
    let bare_concepts: Vec<_> = bare
        .slave_reports
        .iter()
        .filter(|r| r.slave_id.starts_with("concept_"))
        .collect();
    assert_eq!(bare_concepts.len(), 11);
    let order_flow = bare_concepts
        .iter()
        .find(|r| r.slave_id == "concept_order_flow")
        .expect("concept_order_flow report");
    assert_eq!(order_flow.direction, platform_algo::SlaveDirection::Unknown);
    assert!(!order_flow.vote_eligible);
    let econ = bare_concepts
        .iter()
        .find(|r| r.slave_id == "concept_econ")
        .expect("concept_econ report");
    assert_eq!(econ.direction, platform_algo::SlaveDirection::Unknown);
    assert!(!econ.vote_eligible);

    // Real tick deltas make concept_order_flow available and directional.
    let m5 = data
        .iter()
        .find(|(tf, _)| *tf == Timeframe::M5)
        .map(|(_, candles)| candles.clone())
        .expect("m5 candles");
    let step = Timeframe::M5.nanos();
    let mut trades = Vec::new();
    let mut next_id = 1u64;
    for (i, candle) in m5.iter().enumerate() {
        let is_last = i == m5.len() - 1;
        let (buy_qty, sell_qty) = if is_last { (50.0, 0.0) } else { (6.0, 4.0) };
        trades.push(Trade {
            symbol: symbol.into(),
            trade_id: next_id,
            price: candle.close,
            quantity: buy_qty,
            is_buyer_maker: false,
            timestamp: candle.open_time + step / 10,
        });
        next_id += 1;
        if sell_qty > 0.0 {
            trades.push(Trade {
                symbol: symbol.into(),
                trade_id: next_id,
                price: candle.close,
                quantity: sell_qty,
                is_buyer_maker: true,
                timestamp: candle.open_time + step / 5,
            });
            next_id += 1;
        }
    }
    let trades_by_tf = vec![(Timeframe::M5, trades)];

    // A fresh macro release makes concept_econ available and directional.
    let econ_events = vec![ConceptEvent {
        concept_id: "econ.nfp".to_string(),
        concept_version: "1.0.0".to_string(),
        symbol: "MACRO".to_string(),
        timeframe: "5m".to_string(),
        direction: ConceptDirection::Neutral,
        status: ConceptStatus::Confirmed,
        event_time_ns: now_ns - 3_600_000_000_000,
        price_level: None,
        zone_low: None,
        zone_high: None,
        evidence: serde_json::json!({
            "macro_bias": 1.5,
            "label": "NFP release",
        }),
        bars: (now_ns - 3_600_000_000_000, now_ns - 3_600_000_000_000),
    }];

    let decision = analyze_symbol_with_context(
        &cfg,
        symbol,
        now_ns,
        &data,
        &trades_by_tf,
        &econ_events,
        None,
    );
    let report = |id: &str| {
        decision
            .slave_reports
            .iter()
            .find(|r| r.slave_id == id)
            .unwrap_or_else(|| panic!("missing slave report {id}"))
    };
    let order_flow = report("concept_order_flow");
    assert_eq!(
        order_flow.direction,
        platform_algo::SlaveDirection::Bullish,
        "{order_flow:#?}"
    );
    assert!(order_flow.vote_eligible);
    assert!(!order_flow.evidence.is_empty());
    assert!(order_flow
        .evidence
        .iter()
        .any(|e| e.note.contains("order_flow.delta_shift")));

    let econ = report("concept_econ");
    assert_eq!(
        econ.direction,
        platform_algo::SlaveDirection::Bearish,
        "{econ:#?}"
    );
    assert!(econ.vote_eligible);
    assert_eq!(econ.evidence.len(), 1);
    assert!(econ.evidence[0].note.contains("composite macro_bias"));

    assert!(
        decision.used_sources.iter().any(|s| s == "concept_order_flow"),
        "order-flow concept must reach fusion: {:?}",
        decision.used_sources
    );
    assert!(
        decision.used_sources.iter().any(|s| s == "concept_econ"),
        "econ concept must reach fusion: {:?}",
        decision.used_sources
    );
    assert!(
        !bare.used_sources
            .iter()
            .any(|s| s == "concept_order_flow" || s == "concept_econ"),
        "unavailable concept slaves must not be used sources: {:?}",
        bare.used_sources
    );

    // The two non-candle families must change the fused score, not just
    // appear in a report: drop each input in turn and compare.
    let without_econ = analyze_symbol_with_context(
        &cfg,
        symbol,
        now_ns,
        &data,
        &trades_by_tf,
        &[],
        None,
    );
    assert!(
        !without_econ.used_sources.iter().any(|s| s == "concept_econ"),
        "no release => econ must not be a used source: {:?}",
        without_econ.used_sources
    );
    assert_ne!(
        decision.score, without_econ.score,
        "econ release must shift the fused score"
    );
    let without_ticks = analyze_symbol_with_context(
        &cfg,
        symbol,
        now_ns,
        &data,
        &[],
        &econ_events,
        None,
    );
    assert!(
        !without_ticks
            .used_sources
            .iter()
            .any(|s| s == "concept_order_flow"),
        "no ticks => order-flow must not be a used source: {:?}",
        without_ticks.used_sources
    );
    assert_ne!(
        decision.score, without_ticks.score,
        "real trade ticks must shift the fused score"
    );
}
