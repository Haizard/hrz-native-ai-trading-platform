//! Discipline hierarchy slaves (`analyze_hierarchy`).

use analytics_core::analyze_hierarchy;
use analytics_core::hierarchy::Direction as CoreDirection;
use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

fn map_dir(d: CoreDirection) -> SlaveDirection {
    match d {
        CoreDirection::Bullish => SlaveDirection::Bullish,
        CoreDirection::Bearish => SlaveDirection::Bearish,
        CoreDirection::Neutral => SlaveDirection::Neutral,
    }
}

fn category_for(id: &str) -> EvidenceCategory {
    match id {
        "structure" => EvidenceCategory::MarketStructure,
        "volatility" => EvidenceCategory::Volatility,
        "hidden_state" | "bayesian" | "statistical" | "change_point" | "information" => {
            EvidenceCategory::Regime
        }
        _ => EvidenceCategory::Regime,
    }
}

struct DisciplineSlave {
    id: &'static str,
    discipline: &'static str,
    vote_eligible: bool,
}

impl Slave for DisciplineSlave {
    fn id(&self) -> &'static str { self.id }
    fn vote_eligible(&self) -> bool { self.vote_eligible }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let result = analyze_hierarchy(ctx.observation, self.discipline, "1.0");
        let Some(result) = result else {
            return SlaveReport::unavailable(self.id, ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), "hierarchy unavailable");
        };

        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        for frame in &result.timeframe_results {
            let direction = map_dir(frame.direction);
            let strength = frame.evidence_strength.clamp(0.0, 1.0);
            per_frame.push(FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias: direction,
                strength,
                notes: frame.structural_observations.clone(),
                metrics: serde_json::json!({
                    "estimated_state": format!("{:?}", frame.estimated_state),
                    "volatility_state": format!("{:?}", frame.volatility_state),
                    "data_quality": frame.data_quality
                }),
            });
            evidence.push(Evidence {
                source: format!("{}:{}", self.id, frame.timeframe),
                category: category_for(self.id),
                direction: direction.to_ensemble(),
                strength,
                reliability: 0.5,
                valid: frame.data_quality > 0.0,
                observed_at: ctx.as_of_ns,
                note: frame.structural_observations.first().cloned().unwrap_or_default(),
            });
        }

        let (direction, strength) = result
            .timeframe_results
            .last()
            .map(|f| (map_dir(f.direction), f.evidence_strength.clamp(0.0, 1.0)))
            .unwrap_or((SlaveDirection::Unknown, 0.0));

        let veto = self.id == "volatility"
            && result
                .timeframe_results
                .last()
                .is_some_and(|f| matches!(f.volatility_state, Some(analytics_core::hierarchy::VolatilityState::Expanding)));

        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (strength * 0.8).clamp(0.0, 1.0),
            vote_eligible: self.vote_eligible,
            veto,
            per_frame,
            cross_frame: serde_json::to_value(&result.cross_timeframe_relationships).unwrap_or(serde_json::Value::Null),
            setup: None,
            data_quality: serde_json::json!({"ok": true, "source": "multiscale_observation"}),
            limitations: result.uncertainty.limitations.clone(),
            evidence,
        }
    }
}

/// All discipline slaves.
#[must_use]
pub fn all() -> Vec<Box<dyn Slave>> {
    vec![
        Box::new(DisciplineSlave { id: "structure", discipline: "structure", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "hidden_state", discipline: "hidden_state", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "bayesian", discipline: "bayesian", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "volatility", discipline: "volatility", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "information", discipline: "information", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "change_point", discipline: "change_point", vote_eligible: true }),
        Box::new(DisciplineSlave { id: "statistical", discipline: "statistical", vote_eligible: true }),
    ]
}
