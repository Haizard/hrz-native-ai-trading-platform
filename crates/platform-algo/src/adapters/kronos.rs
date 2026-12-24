//! Kronos forecast slave (non-voting scenario context).

use kronos_intelligence::{ForecastConfig, KronosModel, ModelPaths};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{SlaveDirection, SlaveReport};

/// Optional pretrained Kronos scenario slave.
pub struct KronosSlave;

impl Slave for KronosSlave {
    fn id(&self) -> &'static str { "kronos" }
    fn vote_eligible(&self) -> bool { false }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(finest) = ctx.observation.frames.last() else {
            return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), "no frames");
        };
        let model = match KronosModel::load(&ModelPaths::default()) {
            Ok(m) => m,
            Err(e) => return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), format!("kronos unavailable: {e}")),
        };
        // Context-only scenario: a short lookback/horizon/context keeps the
        // non-voting research forecast cheap enough for a 50-symbol watchlist
        // inside the 5-minute cadence. It never contributes a vote.
        let cfg = ForecastConfig {
            lookback: 32.min(finest.candles.len()),
            horizon: 2,
            context: 64,
            ..ForecastConfig::default()
        };
        match model.forecast(ctx.symbol, &finest.candles, &cfg) {
            Ok(forecast) => SlaveReport {
                slave_id: self.id().to_string(),
                symbol: ctx.symbol.to_string(),
                as_of_ns: ctx.as_of_ns,
                ladder: ctx.ladder.clone(),
                direction: SlaveDirection::Neutral,
                strength: 0.0,
                confidence: 0.0,
                vote_eligible: false,
                veto: false,
                per_frame: vec![crate::slave::FrameFinding {
                    timeframe: finest.timeframe.to_string(),
                    bias: SlaveDirection::Neutral,
                    strength: 0.0,
                    notes: vec!["kronos scenario generated (non-voting)".to_string()],
                    metrics: serde_json::to_value(&forecast).unwrap_or(serde_json::Value::Null),
                }],
                cross_frame: serde_json::json!({"scenario_only": true}),
                setup: None,
                data_quality: serde_json::json!({"ok": true, "model": "kronos-mini"}),
                limitations: vec!["Pretrained Kronos forecast is research-only scenario, not a trading signal".to_string()],
                evidence: Vec::new(),
            },
            Err(e) => SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), format!("kronos forecast error: {e}")),
        }
    }
}
