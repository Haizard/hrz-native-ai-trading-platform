//! Failure drills: missing candles, partial/panicking slaves, unavailable
//! trade tapes. Everything must degrade fail-closed without panicking.

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::types::{Candle, Timeframe};
use platform_algo::{
    analyze_symbol, fuse_reports, run_slaves_observed, FusionPolicy, PlatformBotConfig,
    Slave, SlaveContext, SlaveKind, SlaveReport, SlaveSpec, TradeDecision,
};

fn candle_series(symbol: &str, tf: Timeframe, count: usize, now_ns: i64) -> Vec<Candle> {
    let step = tf.nanos();
    let aligned = (now_ns / step) * step;
    (0..count)
        .map(|i| {
            let f = i as f64;
            let close = 100.0 + f * 0.1;
            let open = close - 0.05;
            Candle {
                symbol: symbol.to_string(),
                timeframe: tf,
                open_time: aligned - (count as i64 - 1 - i as i64) * step,
                open,
                high: close + 0.2,
                low: open - 0.2,
                close,
                volume: 10.0,
                buy_volume: 6.0,
                sell_volume: 4.0,
            }
        })
        .collect()
}

#[test]
fn missing_candles_fail_closed_as_no_trade() {
    let cfg = PlatformBotConfig::paper_v1("failure-test", "binance", vec!["BTCUSDT".into()]);
    let decision = analyze_symbol(&cfg, "BTCUSDT", 0, &[], &[]);
    assert_eq!(decision.decision, TradeDecision::NoTrade);
    assert!(
        decision.explanation.to_string().contains("no candle series"),
        "{:?}",
        decision.explanation
    );

    // A frame with zero candles makes the shared observation unusable; the
    // decision must be an explicit NO_TRADE, never a fake neutral signal.
    let now_ns = 1_800_000_000_000_000_000i64;
    let partial = vec![
        (Timeframe::H4, candle_series("BTCUSDT", Timeframe::H4, 60, now_ns)),
        (Timeframe::M5, Vec::new()),
    ];
    let decision = analyze_symbol(&cfg, "BTCUSDT", now_ns, &partial, &[]);
    assert!(
        matches!(decision.decision, TradeDecision::Wait | TradeDecision::NoTrade),
        "empty frame must not produce a trade: {:?}",
        decision.decision
    );
}

#[test]
fn single_frame_still_runs_without_panicking() {
    let cfg = PlatformBotConfig::paper_v1("failure-test", "binance", vec!["BTCUSDT".into()]);
    let now_ns = 1_800_000_000_000_000_000i64;
    let series = vec![(
        Timeframe::M5,
        candle_series("BTCUSDT", Timeframe::M5, 60, now_ns),
    )];
    let decision = analyze_symbol(&cfg, "BTCUSDT", now_ns, &series, &[]);
    assert!(!decision.slave_reports.is_empty(), "slaves still ran");
    assert!(decision.score.is_finite());
}

struct PanicSlave;
impl Slave for PanicSlave {
    fn id(&self) -> &'static str {
        "panic_slave"
    }
    fn analyze(&self, _ctx: &SlaveContext<'_>) -> SlaveReport {
        panic!("simulated adapter panic");
    }
}

struct TimeoutSlave;
impl Slave for TimeoutSlave {
    fn id(&self) -> &'static str {
        "timeout_slave"
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        SlaveReport::unavailable(
            "timeout_slave",
            ctx.symbol,
            ctx.as_of_ns,
            ctx.ladder.clone(),
            "simulated exchange timeout",
        )
    }
}

#[test]
fn partial_slave_failure_and_panic_are_contained() {
    let symbol = "BTCUSDT";
    let now_ns = 1_800_000_000_000_000_000i64;
    let series = vec![(
        Timeframe::M5,
        candle_series(symbol, Timeframe::M5, 60, now_ns),
    )];
    let observation = MultiTimeframeObservation::from_series(
        symbol,
        now_ns,
        series.clone(),
        "failure-drill",
        2,
    )
    .expect("observation builds");
    let ladder = observation
        .frames
        .iter()
        .map(|f| f.timeframe.to_string())
        .collect();
    let ctx = SlaveContext {
        symbol,
        as_of_ns: now_ns,
        ladder,
        observation: &observation,
        series: &series,
        trades_by_timeframe: &[],
        econ_events: &[],
        research: None,
    };
    let slaves: Vec<Box<dyn Slave>> = vec![Box::new(PanicSlave), Box::new(TimeoutSlave)];
    let specs = vec![
        SlaveSpec::voting("panic_slave", SlaveKind::Model),
        SlaveSpec::voting("timeout_slave", SlaveKind::Model),
    ];
    let mut observed = Vec::new();
    let reports = run_slaves_observed(&slaves, &specs, &ctx, &mut |id, secs, report| {
        observed.push((id.to_string(), secs, report.direction));
    });
    assert_eq!(reports.len(), 2);
    assert_eq!(observed.len(), 2);
    for report in &reports {
        assert!(
            !report.vote_eligible,
            "unavailable reports are non-voting"
        );
        assert_eq!(report.direction, platform_algo::SlaveDirection::Unknown);
        assert!(!report.veto);
    }
    assert!(
        reports[0].data_quality.to_string().contains("slave panicked"),
        "{:?}",
        reports[0].data_quality
    );
    assert!(
        reports[1]
            .data_quality
            .to_string()
            .contains("simulated exchange timeout"),
        "{:?}",
        reports[1].data_quality
    );

    let decision = fuse_reports(symbol, now_ns, &reports, FusionPolicy::default(), false);
    assert!(matches!(
        decision.decision,
        TradeDecision::Wait | TradeDecision::NoTrade
    ));
    assert!(decision.used_sources.is_empty());
}
