//! Order-flow / microstructure top-down slaves.

use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

fn no_trade_data(id: &str, ctx: &SlaveContext<'_>) -> SlaveReport {
    SlaveReport {
        slave_id: id.to_string(),
        symbol: ctx.symbol.to_string(),
        as_of_ns: ctx.as_of_ns,
        ladder: ctx.ladder.clone(),
        direction: SlaveDirection::Unknown,
        strength: 0.0,
        confidence: 0.0,
        vote_eligible: false,
        veto: false,
        per_frame: ctx.ladder.iter().map(|tf| FrameFinding {
            timeframe: tf.clone(),
            bias: SlaveDirection::Unknown,
            strength: 0.0,
            notes: vec!["real trade-tick data unavailable for this frame".to_string()],
            metrics: serde_json::json!({"available": false}),
        }).collect(),
        cross_frame: serde_json::Value::Null,
        setup: None,
        data_quality: serde_json::json!({"ok": false, "reason": "no_trade_ticks"}),
        limitations: vec!["Order-flow requires real executed trade ticks; none provided".to_string()],
        evidence: Vec::new(),
    }
}

struct TradeDataSlave { id: &'static str, veto_only: bool }

impl Slave for TradeDataSlave {
    fn id(&self) -> &'static str { self.id }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        // Real trade-tick data not wired in Phase 2 context; report unavailable honestly.
        // (Candle-derived proxies are not used here to avoid faking order-flow evidence.)
        let _ = self.veto_only;
        if ctx.trades_by_timeframe.is_empty() {
            return no_trade_data(self.id, ctx);
        }
        // Phase 2 minimal: trades are present but detailed per-slave computation is phase 2b.
        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        for (tf, trades) in ctx.trades_by_timeframe {
            let mut buy = 0.0f64;
            let mut sell = 0.0f64;
            for t in trades {
                if t.is_buyer_maker {
                    sell += t.quantity;
                } else {
                    buy += t.quantity;
                }
            }
            let total = buy + sell;
            let bias = if buy > sell * 1.1 { SlaveDirection::Bullish } else if sell > buy * 1.1 { SlaveDirection::Bearish } else { SlaveDirection::Neutral };
            let strength = if total > 0.0 { ((buy - sell).abs() / total).clamp(0.0, 1.0) } else { 0.0 };
            per_frame.push(FrameFinding {
                timeframe: tf.to_string(),
                bias,
                strength,
                notes: vec![format!("buy_qty={buy:.4} sell_qty={sell:.4} trades={}", trades.len())],
                metrics: serde_json::json!({"buy_qty": buy, "sell_qty": sell, "trade_count": trades.len()}),
            });
            evidence.push(Evidence {
                source: format!("{}:{}", self.id, tf),
                category: EvidenceCategory::OrderFlow,
                direction: bias.to_ensemble(),
                strength,
                reliability: 0.55,
                valid: total > 0.0,
                observed_at: ctx.as_of_ns,
                note: "aggressor volume split".to_string(),
            });
        }
        let (direction, strength) = per_frame.last().map(|f| (f.bias, f.strength)).unwrap_or((SlaveDirection::Unknown, 0.0));
        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (strength * 0.7).clamp(0.0, 1.0),
            vote_eligible: !self.veto_only,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({"source":"trade_ticks"}),
            setup: None,
            data_quality: serde_json::json!({"ok": true, "source": "trade_ticks"}),
            limitations: vec!["Phase 2 minimal order-flow adapter; specialized footprint/absorption/VPIN math can be deepened in phase 2b".to_string()],
            evidence,
        }
    }
}

/// All microstructure/orderflow slaves.
#[must_use]
pub fn all() -> Vec<Box<dyn Slave>> {
    vec![
        Box::new(TradeDataSlave { id: "orderflow_footprint_imbalance", veto_only: false }),
        Box::new(TradeDataSlave { id: "orderflow_absorption", veto_only: false }),
        Box::new(TradeDataSlave { id: "orderflow_delta_cvd", veto_only: false }),
        Box::new(TradeDataSlave { id: "orderflow_vpin", veto_only: true }),
        Box::new(TradeDataSlave { id: "liquidity_sweeps_zones", veto_only: false }),
    ]
}
