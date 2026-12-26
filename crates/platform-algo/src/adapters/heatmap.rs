//! Indicator heatmap confluence slave.
//!
//! Runs the same multi-timeframe indicator-family heatmap that the chart and
//! the AI agent use (`analytics_core::indicator_heatmap::calculate`) and turns
//! its directional consensus into one bounded vote. Volatility is a risk
//! reading only; the heatmap consensus already excludes it.

use analytics_core::indicator_heatmap::calculate;
use analytics_core::types::{Candle, Timeframe};
use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// Minimum absolute consensus score (out of 100) before the heatmap votes.
const MIN_VOTE_SCORE: f64 = 25.0;

/// Direction from a heatmap score in -100..=100.
fn direction_from_score(score: f64) -> SlaveDirection {
    if score >= MIN_VOTE_SCORE {
        SlaveDirection::Bullish
    } else if score <= -MIN_VOTE_SCORE {
        SlaveDirection::Bearish
    } else {
        SlaveDirection::Neutral
    }
}

/// Multi-timeframe indicator-family confluence slave (`heatmap_confluence`).
pub struct HeatmapSlave;

impl Slave for HeatmapSlave {
    fn id(&self) -> &'static str {
        "heatmap_confluence"
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let mut inputs: Vec<(Timeframe, Vec<Candle>, Option<Vec<f64>>)> = ctx
            .observation
            .frames
            .iter()
            .filter(|frame| !frame.candles.is_empty())
            .map(|frame| (frame.timeframe, frame.candles.clone(), None))
            .collect();
        if inputs.is_empty() {
            inputs = ctx
                .series
                .iter()
                .filter(|(_, candles)| !candles.is_empty())
                .map(|(timeframe, candles)| (*timeframe, candles.clone(), None))
                .collect();
        }
        if inputs.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no completed candles for any frame: heatmap unavailable",
            );
        }

        let base = inputs[0].0;
        let heatmap = calculate(ctx.symbol, base, &inputs);
        let consensus = &heatmap.consensus;
        if consensus.readings == 0 {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "indicator heatmap is warming up: not enough closed candles for any directional family",
            );
        }

        let score = consensus.score.clamp(-100.0, 100.0);
        let confidence_frac = (consensus.confidence / 100.0).clamp(0.0, 1.0);
        let direction = direction_from_score(score);
        let strength = (score.abs() / 100.0).clamp(0.0, 1.0);
        // A mixed/neutral consensus is context, not a vote.
        let vote_eligible = direction != SlaveDirection::Neutral;

        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        let mut frame_scores = Vec::new();
        for frame in &heatmap.frames {
            let directional: Vec<&analytics_core::indicator_heatmap::FamilyReading> = frame
                .families
                .iter()
                .filter(|family| family.id != "volatility")
                .filter(|family| family.score.is_some())
                .collect();
            let weight_sum: f64 = directional.iter().map(|f| f.confidence).sum();
            let frame_score = if weight_sum > 0.0 {
                directional
                    .iter()
                    .map(|f| f.score.unwrap_or(0.0) * f.confidence)
                    .sum::<f64>()
                    / weight_sum
            } else {
                0.0
            }
            .clamp(-100.0, 100.0);
            frame_scores.push(frame_score);

            let families: Vec<serde_json::Value> = frame
                .families
                .iter()
                .map(|family| {
                    serde_json::json!({
                        "id": family.id,
                        "name": family.name,
                        "score": family.score,
                        "state": family.state,
                        "confidence": family.confidence,
                    })
                })
                .collect();
            let notes: Vec<String> = frame
                .families
                .iter()
                .filter(|family| family.id != "volatility")
                .map(|family| {
                    let value = family
                        .score
                        .map(|s| format!("{s:+.0}"))
                        .unwrap_or_else(|| "risk only".to_string());
                    format!("{}: {} ({})", family.name, family.state, value)
                })
                .collect();

            per_frame.push(FrameFinding {
                timeframe: frame.timeframe.clone(),
                bias: direction_from_score(frame_score),
                strength: (frame_score.abs() / 100.0).clamp(0.0, 1.0),
                notes,
                metrics: serde_json::json!({
                    "available": !directional.is_empty(),
                    "source": "indicator_heatmap",
                    "bars": frame.bars,
                    "score": frame_score,
                    "families": families,
                }),
            });

            let frame_direction = direction_from_score(frame_score);
            if frame_direction != SlaveDirection::Neutral {
                let family_note = frame
                    .families
                    .iter()
                    .filter(|family| family.id != "volatility")
                    .filter_map(|family| {
                        let s = family.score?;
                        Some(format!("{} {:+.0} ({})", family.name, s, family.state))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                evidence.push(Evidence {
                    source: format!("{}:{}", self.id(), frame.timeframe),
                    category: EvidenceCategory::MarketStructure,
                    direction: frame_direction.to_ensemble(),
                    strength: ((frame_score.abs() / 100.0) * confidence_frac * 0.5).clamp(0.0, 1.0),
                    reliability: 0.45,
                    valid: true,
                    observed_at: ctx.as_of_ns,
                    note: format!(
                        "heatmap {} score {:+.0} ({}) [{}]",
                        frame.timeframe, frame_score, family_note, consensus.signal
                    ),
                });
            }
        }

        if evidence.is_empty() && vote_eligible {
            evidence.push(Evidence {
                source: format!("{}:{}", self.id(), heatmap.base_timeframe),
                category: EvidenceCategory::MarketStructure,
                direction: direction.to_ensemble(),
                strength: (strength * confidence_frac * 0.5).clamp(0.0, 1.0),
                reliability: 0.45,
                valid: true,
                observed_at: ctx.as_of_ns,
                note: format!(
                    "heatmap consensus score {:+.0} ({}) confidence {:.0}%",
                    score, consensus.signal, consensus.confidence
                ),
            });
        }

        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.3 + strength * 0.5).clamp(0.0, 1.0),
            vote_eligible,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({
                "source": "indicator_heatmap",
                "base_timeframe": heatmap.base_timeframe,
                "consensus_score": score,
                "signal": consensus.signal,
                "confidence": consensus.confidence,
                "alignment_pct": consensus.alignment_pct,
                "readings": consensus.readings,
                "frame_scores": frame_scores,
                "note": consensus.note,
            }),
            setup: None,
            data_quality: serde_json::json!({
                "ok": true,
                "source": "indicator_heatmap",
                "readings": consensus.readings,
                "confidence": consensus.confidence,
            }),
            limitations: vec![
                "The indicator heatmap is a confluence summary, not a trading system; volatility is risk context and never votes".to_string(),
                "The heatmap slave votes only when the consensus reaches at least 25 out of 100 in one direction".to_string(),
            ],
            evidence,
        }
    }
}

