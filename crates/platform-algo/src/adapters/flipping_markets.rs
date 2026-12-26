//! Flipping Markets book-study setup slave.
use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};
use analytics_core::flipping_markets::{self, Direction};
use ensemble_intelligence::{Evidence, EvidenceCategory};

/// Multi-timeframe supply/demand and retest slave.
pub struct FlippingMarketsSlave;
impl Slave for FlippingMarketsSlave {
    fn id(&self) -> &'static str {
        "flipping_markets"
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let a = flipping_markets::analyze(ctx.series, ctx.as_of_ns);
        let dir = |d| match d {
            Direction::Bullish => SlaveDirection::Bullish,
            Direction::Bearish => SlaveDirection::Bearish,
        };
        let cadence = ctx
            .ladder
            .iter()
            .filter_map(|s| s.parse::<analytics_core::types::Timeframe>().ok())
            .map(|t| t.nanos())
            .min()
            .unwrap_or(0);
        let setup = a
            .setups
            .iter()
            .rev()
            .find(|s| ctx.as_of_ns.saturating_sub(s.at_ns) < cadence);
        let bias = setup.map_or(SlaveDirection::Neutral, |s| dir(s.direction));
        let per_frame = a
            .frames
            .iter()
            .map(|f| FrameFinding {
                timeframe: f.timeframe.clone(),
                bias: dir(f.bias),
                strength: 0.0,
                notes: vec![format!(
                    "{} supply/demand zones, {} setups",
                    f.zones.len(),
                    f.setups.len()
                )],
                metrics: serde_json::json!({"zones":f.zones.len(),"setups":f.setups.len()}),
            })
            .collect();
        SlaveReport { slave_id:self.id().into(), symbol:ctx.symbol.into(), as_of_ns:ctx.as_of_ns, ladder:ctx.ladder.clone(), direction:bias,
            strength:if setup.is_some(){0.55}else{0.0}, confidence:if setup.is_some(){0.5}else{0.0}, vote_eligible:false, veto:false, per_frame,
            cross_frame:serde_json::json!({"setups":a.setups.len()}), setup:setup.map(|s| serde_json::json!({"model":s.module,"direction":s.direction,"entry":s.entry,"stop":s.stop,"take_profit":s.target,"timeframe":s.timeframe,"zone_low":s.zone_low,"zone_high":s.zone_high,"at_ns":s.at_ns})),
            data_quality:serde_json::json!({"ok":true}), limitations:vec!["OHLC-based supply/demand and inefficiency are deterministic hypotheses, not measured resting liquidity. Book-specific FX pip sizing and news controls are not inferred here.".into()],
            evidence:setup.map(|s| vec![Evidence{source:self.id().into(),category:EvidenceCategory::MarketStructure,direction:dir(s.direction).to_ensemble(),strength:0.55,reliability:0.5,valid:true,observed_at:ctx.as_of_ns,note:"Completed Flipping Markets zone retest".into()}]).unwrap_or_default() }
    }
}
