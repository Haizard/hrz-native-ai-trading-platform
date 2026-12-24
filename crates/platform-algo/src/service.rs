//! High-level analysis entrypoint.

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::types::{Candle, Timeframe, Trade};

use crate::adapters;
use crate::config::PlatformBotConfig;
use crate::fusion::{fuse_reports, FusionPolicy};
use crate::master::MasterDecision;
use crate::runner::{run_slaves, SlaveContext};

/// Analyze one symbol using loaded candles and configured slaves.
#[must_use]
pub fn analyze_symbol(
    config: &PlatformBotConfig,
    symbol: &str,
    as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades_by_timeframe: &[(Timeframe, Vec<Trade>)],
) -> MasterDecision {
    if series.is_empty() {
        return MasterDecision::no_trade(symbol, as_of_ns, "no candle series");
    }

    let observation = match MultiTimeframeObservation::from_series(
        symbol,
        as_of_ns,
        series.to_vec(),
        "platform-algo",
        2,
    ) {
        Ok(obs) => obs,
        Err(e) => return MasterDecision::no_trade(symbol, as_of_ns, format!("observation error: {e}")),
    };

    let ladder = observation.frames.iter().map(|f| f.timeframe.to_string()).collect::<Vec<_>>();
    let ctx = SlaveContext {
        symbol,
        as_of_ns,
        ladder,
        observation: &observation,
        series,
        trades_by_timeframe,
    };

    let slaves = adapters::default_slaves();
    let reports = run_slaves(&slaves, &config.slaves, &ctx);
    fuse_reports(symbol, as_of_ns, &reports, config.fusion, config.kill_switch)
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
