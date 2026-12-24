//! End-to-end (no DB) pipeline check: candles -> slaves -> master -> paper executor.

use std::collections::HashMap;

use analytics_core::types::{Candle, Timeframe};
use platform_algo::{
    analyze_symbol, execute_paper_decision, BotStatus, ExecutionStatus, PaperExecutionConfig,
    PlatformBotConfig, Portfolio, PriceBar, TradeDecision,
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
