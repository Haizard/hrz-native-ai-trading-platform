//! Pretrained Kronos forecast slave. Voting is disabled in the default roster.

use kronos_intelligence::{ForecastConfig, KronosModel, ModelPaths};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{SlaveDirection, SlaveReport};

/// Optional pretrained Kronos scenario slave.
pub struct KronosSlave;

impl Slave for KronosSlave {
    fn id(&self) -> &'static str { "kronos" }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(finest) = ctx.observation.frames.last() else {
            return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), "no frames");
        };
        let model = match KronosModel::load_cached(&ModelPaths::default()) {
            Ok(m) => m,
            Err(e) => return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), format!("kronos unavailable: {e}")),
        };
        // Short context bounds the cost of the pretrained scenario.
        let cfg = ForecastConfig {
            lookback: 32.min(finest.candles.len()),
            horizon: 2,
            context: 64,
            ..ForecastConfig::default()
        };
        match model.forecast(ctx.symbol, &finest.candles, &cfg) {
            Ok(forecast) => {
                let last = finest.candles.last().map_or(0.0, |c| c.close);
                let predicted = forecast.bars.last().map_or(last, |b| b.close);
                let range = finest.candles.iter().rev().take(32)
                    .map(|c| (c.high - c.low).abs()).sum::<f64>()
                    / finest.candles.len().min(32).max(1) as f64;
                let valid = last > 0.0 && predicted.is_finite() && predicted > 0.0;
                let change = if valid { predicted - last } else { 0.0 };
                let strength = (change.abs() / range.max(last.abs() * 1e-6).max(1e-9)).min(1.0);
                let direction = if change > 0.0 { SlaveDirection::Bullish }
                    else if change < 0.0 { SlaveDirection::Bearish } else { SlaveDirection::Neutral };
                SlaveReport {
                slave_id: self.id().to_string(),
                symbol: ctx.symbol.to_string(),
                as_of_ns: ctx.as_of_ns,
                ladder: ctx.ladder.clone(),
                direction,
                strength,
                confidence: strength,
                vote_eligible: valid && strength > 0.0,
                veto: false,
                per_frame: vec![crate::slave::FrameFinding {
                    timeframe: finest.timeframe.to_string(),
                    bias: direction,
                    strength,
                    notes: vec!["Pretrained Kronos forecast; strength scaled by recent candle range".to_string()],
                    metrics: serde_json::to_value(&forecast).unwrap_or(serde_json::Value::Null),
                }],
                cross_frame: serde_json::json!({"model": "kronos-mini", "pretrained": true}),
                setup: None,
                data_quality: serde_json::json!({"ok": true, "model": "kronos-mini"}),
                limitations: vec!["Voting requires explicit paper-bot opt-in; forecast strength is not a calibrated probability".to_string()],
                evidence: Vec::new(),
            }},
            Err(e) => SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns, ctx.ladder.clone(), format!("kronos forecast error: {e}")),
        }
    }
}
