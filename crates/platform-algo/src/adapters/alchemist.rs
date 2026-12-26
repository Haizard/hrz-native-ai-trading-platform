//! Alchemist MSNR setup slave. It never places orders directly.

use analytics_core::alchemist;
use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// Multi-timeframe Alchemist setup slave.
pub struct AlchemistSlave;

impl Slave for AlchemistSlave {
    fn id(&self) -> &'static str {
        "alchemist_msnr"
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let analysis = alchemist::analyze(ctx.series, ctx.as_of_ns);
        if analysis.frames.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no completed Alchemist candles",
            );
        }
        let setup = analysis
            .setups
            .iter()
            .filter(|s| {
                let closed = s.retest_ns.saturating_add(s.timeframe.nanos());
                s.status == "confirmed"
                    && closed <= ctx.as_of_ns
                    && ctx.as_of_ns.saturating_sub(closed) < s.timeframe.nanos()
            })
            .max_by_key(|s| s.retest_ns.saturating_add(s.timeframe.nanos()));
        let direction = match setup.map(|s| s.direction) {
            Some("bullish") => SlaveDirection::Bullish,
            Some("bearish") => SlaveDirection::Bearish,
            _ => SlaveDirection::Neutral,
        };
        let strength = if setup.is_some() { 0.55 } else { 0.0 };
        let per_frame = analysis
            .frames
            .iter()
            .map(|f| FrameFinding {
                timeframe: f.timeframe.to_string(),
                bias: match f.bias {
                    "bullish" => SlaveDirection::Bullish,
                    "bearish" => SlaveDirection::Bearish,
                    _ => SlaveDirection::Neutral,
                },
                strength: 0.0,
                notes: vec![format!(
                    "{} body levels, {} confirmed QM vertices",
                    f.levels.len(),
                    f.qm.len()
                )],
                metrics: serde_json::json!({"bias": f.bias, "levels": f.levels.len()}),
            })
            .collect();
        let setup_json = setup.map(|s| {
            serde_json::json!({
                "model": s.model, "direction": s.direction, "entry": s.entry,
                "stop": s.stop, "take_profit": s.target, "timeframe": s.timeframe,
                "zone_low": s.zone_low, "zone_high": s.zone_high, "retest_ns": s.retest_ns,
                "confluence": s.confluence
            })
        });
        SlaveReport {
            slave_id: self.id().into(), symbol: ctx.symbol.into(), as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(), direction, strength, confidence: strength,
            vote_eligible: setup.is_some(), veto: false, per_frame,
            cross_frame: serde_json::json!({"completed_setups": analysis.setups.len(),
                "models_require": ["4h/15m", "4h/30m", "4h/2h", "1h/15m"]}),
            setup: setup_json, data_quality: serde_json::json!({"ok": true}),
            limitations: vec!["Deterministic setup score is not a win probability. Stops use the sweep or reference and targets use 2R.".into()],
            evidence: if setup.is_some() { vec![Evidence {
                source: self.id().into(), category: EvidenceCategory::MarketStructure,
                direction: direction.to_ensemble(), strength, reliability: 0.5, valid: true,
                observed_at: ctx.as_of_ns, note: "Completed Alchemist retest".into(),
            }] } else { Vec::new() },
        }
    }
}
