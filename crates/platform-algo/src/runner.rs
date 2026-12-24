//! Slave runner.

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::types::{Candle, Timeframe, Trade};

use crate::config::SlaveSpec;
use crate::slave::SlaveReport;

/// Shared context passed to every slave.
#[derive(Debug, Clone)]
pub struct SlaveContext<'a> {
    /// Symbol.
    pub symbol: &'a str,
    /// Observation timestamp (unix ns).
    pub as_of_ns: i64,
    /// Ladder names (coarsest -> finest).
    pub ladder: Vec<String>,
    /// Shared top-down observation.
    pub observation: &'a MultiTimeframeObservation,
    /// Raw per-timeframe candles (coarsest->finest as provided).
    pub series: &'a [(Timeframe, Vec<Candle>)],
    /// Optional executed trades per timeframe (for real order-flow slaves).
    pub trades_by_timeframe: &'a [(Timeframe, Vec<Trade>)],
}

/// A deterministic slave.
pub trait Slave: Send + Sync {
    /// Stable slave id.
    fn id(&self) -> &'static str;
    /// Whether this slave may vote.
    fn vote_eligible(&self) -> bool {
        true
    }
    /// Run top-down analysis.
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport;
}

/// Run all enabled slaves.
#[must_use]
pub fn run_slaves(slaves: &[Box<dyn Slave>], enabled: &[SlaveSpec], ctx: &SlaveContext<'_>) -> Vec<SlaveReport> {
    let mut out = Vec::new();
    for slave in slaves {
        let spec = enabled.iter().find(|s| s.id == slave.id());
        let Some(spec) = spec else { continue; };
        if !spec.enabled {
            continue;
        }
        let mut report = slave.analyze(ctx);
        if !spec.vote_eligible {
            report.vote_eligible = false;
        }
        out.push(report);
    }
    out
}
