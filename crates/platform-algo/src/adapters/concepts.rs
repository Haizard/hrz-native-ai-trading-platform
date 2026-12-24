//! Concept-family top-down slaves (all families).

use analytics_core::events::{detect_events, EventConfig};
use ensemble_intelligence::{Evidence, EvidenceCategory};
use market_data::concepts::{as_concept_event, concept_event_line, ConceptStatus, Direction as ConceptDirection};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

struct ConceptFamilySlave {
    id: &'static str,
    family: &'static str, // concept id prefix, e.g. "smc"
}

impl ConceptFamilySlave {
    fn matches(&self, concept_id: &str) -> bool {
        concept_id == self.family || concept_id.starts_with(&format!("{}.", self.family))
    }
}

fn map_dir(d: ConceptDirection) -> SlaveDirection {
    match d {
        ConceptDirection::Bullish => SlaveDirection::Bullish,
        ConceptDirection::Bearish => SlaveDirection::Bearish,
        ConceptDirection::Neutral => SlaveDirection::Neutral,
    }
}

fn status_weight(s: ConceptStatus) -> f64 {
    match s {
        ConceptStatus::Confirmed => 1.0,
        ConceptStatus::Forming => 0.6,
        ConceptStatus::Invalidated => 0.2,
        ConceptStatus::Expired => 0.1,
    }
}

impl Slave for ConceptFamilySlave {
    fn id(&self) -> &'static str { self.id }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        let mut bull = 0.0f64;
        let mut bear = 0.0f64;

        for frame in &ctx.observation.frames {
            let events = detect_events(&frame.candles, ctx.symbol, &EventConfig::default());
            let mut notes = Vec::new();
            let mut fb = 0.0f64;
            let mut fr_bear = 0.0f64;
            for ev in &events {
                let Some(ce) = as_concept_event(ev) else { continue; };
                if !self.matches(&ce.concept_id) {
                    continue;
                }
                let w = status_weight(ce.status);
                match ce.direction {
                    ConceptDirection::Bullish => fb += w,
                    ConceptDirection::Bearish => fr_bear += w,
                    ConceptDirection::Neutral => {}
                }
                if notes.len() < 6 {
                    notes.push(concept_event_line(&ce));
                }
                if evidence.len() < 40 {
                    evidence.push(Evidence {
                        source: format!("{}:{}", self.id, frame.timeframe),
                        category: EvidenceCategory::MarketStructure,
                        direction: map_dir(ce.direction).to_ensemble(),
                        strength: (w * 0.5).clamp(0.0, 1.0),
                        reliability: 0.45,
                        valid: true,
                        observed_at: ctx.as_of_ns,
                        note: concept_event_line(&ce),
                    });
                }
            }
            bull += fb;
            bear += fr_bear;
            let bias = if fb > fr_bear * 1.2 { SlaveDirection::Bullish } else if fr_bear > fb * 1.2 { SlaveDirection::Bearish } else { SlaveDirection::Neutral };
            let strength = ((fb - fr_bear).abs() / (fb + fr_bear + 1.0)).clamp(0.0, 1.0);
            per_frame.push(FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias,
                strength,
                notes,
                metrics: serde_json::json!({"bullish_weight": fb, "bearish_weight": fr_bear}),
            });
        }

        let direction = if bull > bear * 1.2 { SlaveDirection::Bullish } else if bear > bull * 1.2 { SlaveDirection::Bearish } else { SlaveDirection::Neutral };
        let strength = ((bull - bear).abs() / (bull + bear + 1.0)).clamp(0.0, 1.0);

        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.3 + strength * 0.5).clamp(0.0, 1.0),
            vote_eligible: true,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({"bullish_weight": bull, "bearish_weight": bear, "family": self.family}),
            setup: None,
            data_quality: serde_json::json!({"ok": true, "source": "concept_events"}),
            limitations: vec!["Concept evidence is deterministic detection, not calibrated probability".to_string()],
            evidence,
        }
    }
}

/// All concept-family slaves (one per family).
#[must_use]
pub fn all() -> Vec<Box<dyn Slave>> {
    vec![
        Box::new(ConceptFamilySlave { id: "concept_smc", family: "smc" }),
        Box::new(ConceptFamilySlave { id: "concept_price_action", family: "pa" }),
        Box::new(ConceptFamilySlave { id: "concept_chart_patterns", family: "chart" }),
        Box::new(ConceptFamilySlave { id: "concept_candles", family: "candles" }),
        Box::new(ConceptFamilySlave { id: "concept_volume", family: "volume" }),
        Box::new(ConceptFamilySlave { id: "concept_session", family: "session" }),
        Box::new(ConceptFamilySlave { id: "concept_harmonics", family: "harmonics" }),
        Box::new(ConceptFamilySlave { id: "concept_fib", family: "fib" }),
        Box::new(ConceptFamilySlave { id: "concept_supply_demand", family: "sd" }),
        Box::new(ConceptFamilySlave { id: "concept_order_flow", family: "order_flow" }),
        Box::new(ConceptFamilySlave { id: "concept_econ", family: "econ" }),
    ]
}
