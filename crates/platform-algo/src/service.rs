//! High-level analysis entrypoint.

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::types::{Candle, Timeframe, Trade};
use market_data::concepts::ConceptEvent;
use observability::metrics::Registry;

use crate::adapters;
use crate::config::PlatformBotConfig;
use crate::fusion::{fuse_reports, FusionPolicy};
use crate::master::MasterDecision;
use crate::metrics::record_decision;
use crate::runner::{run_slaves_observed, SlaveContext};

/// Analyze one symbol using loaded candles and configured slaves.
#[must_use]
pub fn analyze_symbol(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
) -> MasterDecision {
    analyze_symbol_with_metrics(
        config,
        symbol,
        as_of_ns,
        series,
        trades_by_timeframe,
        None,
    )
}

/// Analyze one symbol and record per-slave latency/availability and the final
/// decision into `metrics` when supplied.
#[must_use]
pub fn analyze_symbol_with_metrics(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
    metrics: Option<&Registry>,
) -> MasterDecision {
    analyze_symbol_with_context(
        config,
        symbol,
        as_of_ns,
        series,
        trades_by_timeframe,
        &[],
        metrics,
    )
}

/// Analyze one symbol with crypto/macro concept events supplied alongside the
/// candles and real trade ticks. Economic releases are not candle-derived, so
/// callers that have the platform econ store must pass them here; the
/// `concept_econ` slave reports `unavailable` (non-voting) when they are absent.
#[must_use]
pub fn analyze_symbol_with_context(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
    econ_events: &[ConceptEvent],
    metrics: Option<&Registry>,
) -> MasterDecision {
    analyze_symbol_with_research(config, symbol, as_of_ns, series, trades_by_timeframe, econ_events, None, metrics)
}
/// Analyze a symbol with optional point-in-time research inputs.
#[must_use]
pub fn analyze_symbol_with_research(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
    econ_events: &[ConceptEvent],
    research: Option<&crate::runner::ResearchInputs>,
    metrics: Option<&Registry>,
) -> MasterDecision {
    analyze_symbol_with_research_and_slaves(
        config,
        symbol,
        as_of_ns,
        series,
        trades_by_timeframe,
        econ_events,
        research,
        Vec::new(),
        metrics,
    )
}

/// The same analysis with runtime-registered slaves added to the built-in
/// roster (see `adapters::dynamic`).
#[must_use]
pub fn analyze_symbol_with_research_and_slaves(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
    econ_events: &[ConceptEvent],
    research: Option<&crate::runner::ResearchInputs>,
    extra_slaves: Vec<Box<dyn crate::runner::Slave>>,
    metrics: Option<&Registry>,
) -> MasterDecision {
    if series.is_empty() {
        let decision = MasterDecision::no_trade(symbol, as_of_ns, "no candle series");
        if let Some(registry) = metrics {
            record_decision(registry, &decision);
        }
        return decision;
    }

    // Auxiliary research frames stay out of the configured top-down observation.
    let observation_series: Vec<_> = series.iter().filter(|(tf, _)| {
        config.ladder.iter().any(|label| label == &tf.to_string())
    }).cloned().collect();
    let observation = match MultiTimeframeObservation::from_series(
        symbol,
        as_of_ns,
        observation_series,
        "platform-algo",
        2,
    ) {
        Ok(obs) => obs,
        Err(e) => {
            let decision =
                MasterDecision::no_trade(symbol, as_of_ns, format!("observation error: {e}"));
            if let Some(registry) = metrics {
                record_decision(registry, &decision);
            }
            return decision;
        }
    };

    let ladder = observation
        .frames
        .iter()
        .map(|f| f.timeframe.to_string())
        .collect::<Vec<_>>();
    let ctx = SlaveContext {
        symbol,
        as_of_ns,
        ladder,
        observation: &observation,
        series,
        trades_by_timeframe,
        econ_events,
        research,
    };

    let mut slaves = adapters::default_slaves();
    slaves.extend(extra_slaves);
    let reports = if let Some(registry) = metrics {
        run_slaves_observed(
            &slaves,
            &config.slaves,
            &ctx,
            &mut |id, secs, report| {
                crate::metrics::record_slave(registry, id, secs, report);
            },
        )
    } else {
        crate::runner::run_slaves(&slaves, &config.slaves, &ctx)
    };
    let decision = fuse_reports(symbol, as_of_ns, &reports, config.fusion, config.kill_switch);
    if let Some(registry) = metrics {
        record_decision(registry, &decision);
    }
    decision
}

/// Analyze one symbol with an explicit fusion policy override.
#[must_use]
pub fn analyze_symbol_with_policy(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
    policy: FusionPolicy,
) -> MasterDecision {
    let mut cfg = config.clone();
    cfg.fusion = policy;
    analyze_symbol(&cfg, symbol, as_of_ns, series, trades_by_timeframe)
}
