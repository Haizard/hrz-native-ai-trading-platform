//! Hierarchical Markov slave.

use ensemble_intelligence::{Evidence, EvidenceCategory};
use hierarchical_intelligence::{analyze_hierarchy, HierarchicalMarkovConfig};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// Top-down Markov hierarchy slave.
pub struct MarkovHierarchySlave;

impl Slave for MarkovHierarchySlave {
    fn id(&self) -> &'static str { "markov_hierarchy" }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let result = analyze_hierarchy(ctx.observation, &HierarchicalMarkovConfig::default());
        let Ok(result) = result else {
            return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), "markov hierarchy unavailable");
        };

        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        for frame in &result.frames {
            let bull = frame
                .result
                .regime_probabilities
                .iter()
                .filter(|(k, _)| k.contains("bull"))
                .map(|(_, v)| *v)
                .sum::<f64>();
            let bear = frame
                .result
                .regime_probabilities
                .iter()
                .filter(|(k, _)| k.contains("bear"))
                .map(|(_, v)| *v)
                .sum::<f64>();
            let bias = if bull > bear + 0.05 {
                SlaveDirection::Bullish
            } else if bear > bull + 0.05 {
                SlaveDirection::Bearish
            } else {
                SlaveDirection::Neutral
            };
            let strength = (bull - bear).abs().clamp(0.0, 1.0);
            per_frame.push(FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias,
                strength,
                notes: vec![format!("regime={}", frame.result.current_regime)],
                metrics: serde_json::to_value(&frame.result.regime_probabilities)
                    .unwrap_or(serde_json::Value::Null),
            });
            evidence.push(Evidence {
                source: format!("markov:{}", frame.timeframe),
                category: EvidenceCategory::Regime,
                direction: bias.to_ensemble(),
                strength,
                reliability: 0.5,
                valid: true,
                observed_at: ctx.as_of_ns,
                note: format!("regime {}", frame.result.current_regime),
            });
        }

        let direction = if result.conditioned_bias > 0.1 {
            SlaveDirection::Bullish
        } else if result.conditioned_bias < -0.1 {
            SlaveDirection::Bearish
        } else {
            SlaveDirection::Neutral
        };
        let strength = result.conditioned_bias.abs().clamp(0.0, 1.0);

        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.4 + strength * 0.4).clamp(0.0, 1.0),
            vote_eligible: true,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({"conditioned_bias": result.conditioned_bias, "conditioned_probabilities": result.conditioned_probabilities}),
            setup: None,
            data_quality: serde_json::json!({"ok": true}),
            limitations: vec!["Markov probabilities are evidence scores, not calibrated win probabilities".to_string()],
            evidence,
        }
    }
}
