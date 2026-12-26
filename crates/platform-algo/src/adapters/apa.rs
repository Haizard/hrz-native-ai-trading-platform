//! APA setup slave. Orders remain subject to the master risk and execution gates.

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};
use analytics_core::apa::{self, Direction};
use ensemble_intelligence::{Evidence, EvidenceCategory};

/// Multi-timeframe APA Trading Physiology setup adapter.
pub struct ApaSlave;

fn direction(d: Direction) -> SlaveDirection {
    match d {
        Direction::Bullish => SlaveDirection::Bullish,
        Direction::Bearish => SlaveDirection::Bearish,
        Direction::Neutral => SlaveDirection::Neutral,
    }
}

impl Slave for ApaSlave {
    fn id(&self) -> &'static str {
        "apa_trading_physiology"
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let analysis = apa::analyze(ctx.series, ctx.as_of_ns);
        if analysis.frames.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no completed APA candles",
            );
        }
        let cadence = ctx
            .ladder
            .iter()
            .filter_map(|s| s.parse::<analytics_core::types::Timeframe>().ok())
            .map(|tf| tf.nanos())
            .min()
            .unwrap_or(0);
        let setup = analysis.setups.iter().rev().find(|s| {
            let Some(tf) = s.timeframe.parse::<analytics_core::types::Timeframe>().ok() else {
                return false;
            };
            let close = s.retest_ns.saturating_add(tf.nanos());
            s.current && close <= ctx.as_of_ns && ctx.as_of_ns.saturating_sub(close) < cadence
        });
        let bias = setup.map_or(SlaveDirection::Neutral, |s| direction(s.direction));
        let strength = if setup.is_some() { 0.55 } else { 0.0 };
        let per_frame = analysis
            .frames
            .iter()
            .map(|f| FrameFinding {
                timeframe: f.timeframe.clone(),
                bias: direction(f.bias),
                strength: 0.0,
                notes: vec![format!(
                    "{} areas, {} shifts, {} sweeps",
                    f.areas.len(),
                    f.shifts.len(),
                    f.engineering.len()
                )],
                metrics: serde_json::json!({"areas": f.areas.len(), "shifts": f.shifts.len()}),
            })
            .collect();
        SlaveReport {
            slave_id: self.id().into(), symbol: ctx.symbol.into(), as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(), direction: bias, strength, confidence: strength,
            vote_eligible: setup.is_some(), veto: false, per_frame,
            cross_frame: serde_json::json!({"completed_setups": analysis.setups.len()}),
            setup: setup.map(|s| serde_json::json!({
                "model": s.module, "direction": s.direction, "entry": s.entry,
                "stop": s.stop, "take_profit": s.target, "timeframe": s.timeframe,
                "zone_low": s.zone_low, "zone_high": s.zone_high, "retest_ns": s.retest_ns,
                "fta": s.fta
            })),
            data_quality: serde_json::json!({"ok": true}),
            limitations: vec!["OHLC-derived liquidity and deterministic scores are hypotheses, not probabilities.".into()],
            evidence: if setup.is_some() { vec![Evidence {
                source: self.id().into(), category: EvidenceCategory::MarketStructure,
                direction: bias.to_ensemble(), strength, reliability: 0.5, valid: true,
                observed_at: ctx.as_of_ns, note: "Completed APA retest".into(),
            }] } else { Vec::new() },
        }
    }
}
