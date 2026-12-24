//! Load/perf guard: analyzing a full watchlist must fit comfortably inside the
//! 5-minute cadence budget.

use std::time::Instant;

use analytics_core::types::{Candle, Timeframe};
use platform_algo::{analyze_symbol, PlatformBotConfig};

fn series(symbol: &str, tf: Timeframe, count: usize, now_ns: i64) -> Vec<Candle> {
    let step = tf.nanos();
    let aligned = (now_ns / step) * step;
    (0..count)
        .map(|i| {
            let f = i as f64;
            let close = 100.0 + f * 0.1 + (i % 7) as f64 * 0.02;
            let open = close - 0.08;
            Candle {
                symbol: symbol.to_string(),
                timeframe: tf,
                open_time: aligned - (count as i64 - 1 - i as i64) * step,
                open,
                high: close + 0.25,
                low: open - 0.25,
                close,
                volume: 20.0,
                buy_volume: 12.0,
                sell_volume: 8.0,
            }
        })
        .collect()
}

#[test]
fn watchlist_analysis_fits_cadence_budget() {
    const SYMBOLS: usize = 50;
    const LOOKBACK: usize = 120;
    const CADENCE_SECS: f64 = 300.0;
    let now_ns = 1_800_000_000_000_000_000i64;
    let ladder = [Timeframe::H4, Timeframe::H1, Timeframe::M15, Timeframe::M5];

    let cfg = PlatformBotConfig::paper_v1(
        "perf-test",
        "binance",
        (0..SYMBOLS).map(|i| format!("SYM{i}USDT")).collect(),
    );

    let mut series_by_symbol = Vec::with_capacity(SYMBOLS);
    for i in 0..SYMBOLS {
        let symbol = format!("SYM{i}USDT");
        let data: Vec<(Timeframe, Vec<Candle>)> = ladder
            .iter()
            .map(|tf| (*tf, series(&symbol, *tf, LOOKBACK, now_ns)))
            .collect();
        series_by_symbol.push((symbol, data));
    }

    let started = Instant::now();
    let mut decisions = 0usize;
    for (symbol, data) in &series_by_symbol {
        let decision = analyze_symbol(&cfg, symbol, now_ns, data, &[]);
        assert!(!decision.slave_reports.is_empty());
        decisions += 1;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let per_symbol = elapsed / SYMBOLS as f64;
    eprintln!(
        "platform-algo perf: {SYMBOLS} symbols in {elapsed:.3}s ({per_symbol:.4}s/symbol)"
    );
    assert_eq!(decisions, SYMBOLS);
    assert!(
        elapsed < CADENCE_SECS,
        "watchlist analysis took {elapsed:.1}s, exceeding the {CADENCE_SECS:.0}s cadence budget"
    );
    assert!(
        per_symbol < 1.0,
        "per-symbol analysis took {per_symbol:.3}s; expected well under 1s"
    );
}
