//! Slave runner.

use std::panic::AssertUnwindSafe;
use std::time::Instant;

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::types::{Candle, Timeframe, Trade, OrderBookSnapshot};
use market_data::concepts::ConceptEvent;

use crate::config::SlaveSpec;
use crate::slave::SlaveReport;

/// Optional point-in-time research inputs. Empty collections mean unavailable data.
#[derive(Debug, Clone, Default)]
pub struct ResearchInputs {
    /// Optional point-in-time neural worker findings.
    pub neural: Option<serde_json::Value>,
    /// Sequenced venue snapshots available at the decision time.
    pub books: Vec<OrderBookSnapshot>,
    /// Independently sourced synchronized market candles.
    pub cross_market: Vec<(String, Vec<Candle>)>,
    /// Options chains supplied by a provider, where available.
    pub options: Vec<analytics_core::options_positioning::OptionsChain>,
}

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
    /// Economic release concept events for the analysis window (for concept_econ).
    pub econ_events: &'a [ConceptEvent],
    /// Optional point-in-time research inputs.
    pub research: Option<&'a ResearchInputs>,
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
pub fn run_slaves(
    slaves: &[Box<dyn Slave>],
    enabled: &[SlaveSpec],
    ctx: &SlaveContext<'_>,
) -> Vec<SlaveReport> {
    run_slaves_observed(slaves, enabled, ctx, &mut |_, _, _| {})
}

/// Run all enabled slaves, timing each one and containing panics.
///
/// A panicking slave is converted into an unavailable report (which does not
/// vote) so a single broken analyzer cannot take down the run; the observer
/// callback receives `(slave_id, elapsed_secs, report)` for every enabled
/// slave, including the contained panic.
#[must_use]
pub fn run_slaves_observed(
    slaves: &[Box<dyn Slave>],
    enabled: &[SlaveSpec],
    ctx: &SlaveContext<'_>,
    on_report: &mut dyn FnMut(&str, f64, &SlaveReport),
) -> Vec<SlaveReport> {
    let mut out = Vec::new();
    for slave in slaves {
        let id = slave.id();
        let Some(spec) = enabled.iter().find(|s| s.id == id) else {
            continue;
        };
        if !spec.enabled {
            continue;
        }
        let started = Instant::now();
        let mut report = match std::panic::catch_unwind(AssertUnwindSafe(|| slave.analyze(ctx))) {
            Ok(report) => report,
            Err(_) => {
                let report = SlaveReport::unavailable(
                    id,
                    ctx.symbol,
                    ctx.as_of_ns,
                    ctx.ladder.clone(),
                    "slave panicked",
                );
                on_report(id, started.elapsed().as_secs_f64(), &report);
                out.push(report);
                continue;
            }
        };
        if !spec.vote_eligible || !slave.vote_eligible() {
            report.vote_eligible = false;
        }
        on_report(id, started.elapsed().as_secs_f64(), &report);
        out.push(report);
    }
    out
}
