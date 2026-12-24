//! Opportunity scanner / setup slave.

use analytics_core::opportunity_scanner::{scan_instrument, InstrumentProfile, InstrumentRegistry};
use analytics_core::types::Timeframe;
use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{SlaveDirection, SlaveReport};

/// Top-down setup scanner slave.
pub struct ScannerSetupSlave;

impl Slave for ScannerSetupSlave {
    fn id(&self) -> &'static str { "scanner_setup" }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let ladder: Vec<Timeframe> = ctx.observation.frames.iter().map(|f| f.timeframe).collect();
        let registry = InstrumentRegistry::new();
        let profile = registry
            .get(ctx.symbol)
            .map(|entry| entry.profile.clone())
            .unwrap_or_else(|| InstrumentProfile::new(ctx.symbol, ladder));

        let verdict = scan_instrument(&profile, ctx.observation, "1.0");
        let (direction, setup_json) = if let Some(setup) = &verdict.setup {
            let dir = match setup.direction {
                analytics_core::hierarchy::Direction::Bullish => SlaveDirection::Bullish,
                analytics_core::hierarchy::Direction::Bearish => SlaveDirection::Bearish,
                analytics_core::hierarchy::Direction::Neutral => SlaveDirection::Neutral,
            };
            (dir, Some(serde_json::to_value(setup).unwrap_or(serde_json::Value::Null)))
        } else {
            (SlaveDirection::Neutral, None)
        };

        let strength = verdict.ranking_score.clamp(0.0, 1.0);
        let evidence = vec![Evidence {
            source: "scanner_setup".to_string(),
            category: EvidenceCategory::MarketStructure,
            direction: direction.to_ensemble(),
            strength,
            reliability: 0.5,
            valid: verdict.setup.is_some(),
            observed_at: ctx.as_of_ns,
            note: verdict.reasons.first().cloned().unwrap_or_default(),
        }];

        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (strength * 0.7).clamp(0.0, 1.0),
            vote_eligible: true,
            veto: false,
            per_frame: Vec::new(),
            cross_frame: serde_json::json!({"ranking_score": verdict.ranking_score, "reasons": verdict.reasons}),
            setup: setup_json,
            data_quality: serde_json::json!({"ok": true}),
            limitations: vec!["Scanner score is a ranking score, not a probability".to_string()],
            evidence,
        }
    }
}
