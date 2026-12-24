//! Research-lab slave (non-voting context).

use analytics_core::research_lab::{run_lab, LabConfig};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{SlaveDirection, SlaveReport};

/// Top-down research-lab context slave.
pub struct ResearchLabSlave;

impl Slave for ResearchLabSlave {
    fn id(&self) -> &'static str { "research_lab" }
    fn vote_eligible(&self) -> bool { false }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let report = run_lab(ctx.observation, &LabConfig::default());
        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction: SlaveDirection::Neutral,
            strength: 0.0,
            confidence: 0.0,
            vote_eligible: false,
            veto: false,
            per_frame: Vec::new(),
            cross_frame: serde_json::to_value(&report).unwrap_or(serde_json::Value::Null),
            setup: None,
            data_quality: serde_json::json!({"ok": true}),
            limitations: vec!["Research-lab output is hypothesis/context only; never a trade vote".to_string()],
            evidence: Vec::new(),
        }
    }
}
