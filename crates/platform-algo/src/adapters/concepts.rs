//! Concept-family top-down slaves (all families).
//!
//! Nine families are detected deterministically from closed candles through
//! `analytics_core::events::detect_events` + `market_data::concepts`:
//! `smc`, `pa`, `chart`, `candles`, `volume`, `session`, `harmonics`, `fib`,
//! `sd`. Two families need non-candle inputs and are handled explicitly:
//!
//! * `order_flow` runs on real executed trade ticks only; a frame without
//!   ticks (or a symbol with no ticks at all) is unavailable and non-voting.
//! * `econ` runs on economic release concept events injected through
//!   [`SlaveContext::econ_events`]; no releases in the analysis window means
//!   unavailable, never a fabricated neutral vote.

use analytics_core::events::{detect_events, EventConfig};
use analytics_core::types::{Candle, Timeframe, Trade};
use ensemble_intelligence::{Evidence, EvidenceCategory};
use market_data::concepts::{
    as_concept_event, concept_event_line, ConceptEvent, ConceptStatus,
    Direction as ConceptDirection,
};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// Maximum age of an economic release still considered by `concept_econ`
/// (monthly releases stay relevant through their cycle).
const ECON_MAX_AGE_NS: i64 = 45 * 24 * 3_600_000_000_000;
/// Exponential half-life (ns) applied to a release's macro bias weight.
const ECON_HALF_LIFE_NS: f64 = 7.0 * 24.0 * 3_600_000_000_000.0;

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

/// Supply/demand zone events (`sd.proximal_distal`, `sd.zone_strength`,
/// `sd.zone_compression`) arrive directionless because the frozen event
/// detector reports the band without a side. The platform concept layer
/// reads the band against the closed price: a zone below price is demand /
/// support (bullish), a zone above price is supply / resistance (bearish),
/// and price inside the band is neutral. The detector's own side is kept
/// whenever it exists (`sd.zone_tested`).
fn sd_direction(concept_id: &str, direction: ConceptDirection, zone_low: Option<f64>, zone_high: Option<f64>, close: Option<f64>) -> ConceptDirection {
    if !concept_id.starts_with("sd.") || direction != ConceptDirection::Neutral {
        return direction;
    }
    let (Some(low), Some(high), Some(close)) = (zone_low, zone_high, close) else {
        return ConceptDirection::Neutral;
    };
    if low > high {
        return ConceptDirection::Neutral;
    }
    if close > high {
        ConceptDirection::Bullish
    } else if close < low {
        ConceptDirection::Bearish
    } else {
        ConceptDirection::Neutral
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

fn direction_from_weights(bull: f64, bear: f64) -> SlaveDirection {
    if bull > bear * 1.2 {
        SlaveDirection::Bullish
    } else if bear > bull * 1.2 {
        SlaveDirection::Bearish
    } else {
        SlaveDirection::Neutral
    }
}

fn strength_from_weights(bull: f64, bear: f64) -> f64 {
    ((bull - bear).abs() / (bull + bear + 1.0)).clamp(0.0, 1.0)
}

impl Slave for ConceptFamilySlave {
    fn id(&self) -> &'static str {
        self.id
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        let mut bull = 0.0f64;
        let mut bear = 0.0f64;
        let mut total_events = 0usize;
        let mut frames_evaluated = 0usize;

        for frame in &ctx.observation.frames {
            if frame.candles.is_empty() {
                per_frame.push(FrameFinding {
                    timeframe: frame.timeframe.to_string(),
                    bias: SlaveDirection::Unknown,
                    strength: 0.0,
                    notes: vec!["no completed candles for this frame".to_string()],
                    metrics: serde_json::json!({"available": false, "events_detected": 0}),
                });
                continue;
            }
            frames_evaluated += 1;
            let events = detect_events(&frame.candles, ctx.symbol, &EventConfig::default());
            let mut notes = Vec::new();
            let mut fb = 0.0f64;
            let mut fr_bear = 0.0f64;
            let mut frame_events = 0usize;
            let frame_close = frame.candles.last().map(|c| c.close);
            for ev in &events {
                let Some(ce) = as_concept_event(ev) else {
                    continue;
                };
                if !self.matches(&ce.concept_id) {
                    continue;
                }
                frame_events += 1;
                total_events += 1;
                let w = status_weight(ce.status);
                let direction = sd_direction(
                    &ce.concept_id,
                    ce.direction,
                    ce.zone_low,
                    ce.zone_high,
                    frame_close,
                );
                match direction {
                    ConceptDirection::Bullish => fb += w,
                    ConceptDirection::Bearish => fr_bear += w,
                    ConceptDirection::Neutral => {}
                }
                let mut line = concept_event_line(&ce);
                if direction != ce.direction {
                    line = format!("{line} [zone relative to close: {direction:?}]");
                }
                if notes.len() < 6 {
                    notes.push(line.clone());
                }
                if evidence.len() < 40 {
                    evidence.push(Evidence {
                        source: format!("{}:{}", self.id, frame.timeframe),
                        category: EvidenceCategory::MarketStructure,
                        direction: map_dir(direction).to_ensemble(),
                        strength: (w * 0.5).clamp(0.0, 1.0),
                        reliability: 0.45,
                        valid: true,
                        observed_at: ctx.as_of_ns,
                        note: line,
                    });
                }
            }
            bull += fb;
            bear += fr_bear;
            let bias = direction_from_weights(fb, fr_bear);
            let strength = strength_from_weights(fb, fr_bear);
            per_frame.push(FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias,
                strength,
                notes,
                metrics: serde_json::json!({
                    "available": true,
                    "source": "concept_events",
                    "events_detected": frame_events,
                    "bullish_weight": fb,
                    "bearish_weight": fr_bear,
                }),
            });
        }

        if frames_evaluated == 0 {
            return SlaveReport::unavailable(
                self.id,
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no completed candles for any ladder frame",
            );
        }

        let direction = direction_from_weights(bull, bear);
        let strength = strength_from_weights(bull, bear);

        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.3 + strength * 0.5).clamp(0.0, 1.0),
            // A family that detected nothing on the closed bars has no
            // evidence to contribute; it must not count toward voting quorum
            // or appear in fusion's used sources as a zero-strength vote.
            vote_eligible: total_events > 0,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({
                "bullish_weight": bull,
                "bearish_weight": bear,
                "family": self.family,
                "events_detected": total_events,
                "frames_evaluated": frames_evaluated,
            }),
            setup: None,
            data_quality: serde_json::json!({
                "ok": true,
                "source": "concept_events",
                "events_detected": total_events,
                "frames_evaluated": frames_evaluated,
            }),
            limitations: vec![
                "Concept evidence is deterministic detection on the newest closed bar of each frame, not calibrated probability".to_string(),
            ],
            evidence,
        }
    }
}

// ---------------------------------------------------------------------------
// order_flow: real trade ticks only
// ---------------------------------------------------------------------------

struct OrderFlowConceptSlave;

impl OrderFlowConceptSlave {
    fn analyze_frame(
        &self,
        ctx: &SlaveContext<'_>,
        timeframe: Timeframe,
        candles: &[Candle],
        trades: &[Trade],
    ) -> (FrameFinding, Option<Evidence>, f64, f64, bool) {
        let tf_label = timeframe.to_string();
        if candles.is_empty() || trades.is_empty() {
            return (
                FrameFinding {
                    timeframe: tf_label,
                    bias: SlaveDirection::Unknown,
                    strength: 0.0,
                    notes: vec!["real trade-tick data unavailable for this frame".to_string()],
                    metrics: serde_json::json!({
                        "available": false,
                        "source": "trade_ticks",
                        "events_detected": 0,
                    }),
                },
                None,
                0.0,
                0.0,
                false,
            );
        }

        // Delta shift: newest closed candle's aggressive delta against the
        // average absolute delta of the preceding closed candles, all computed
        // from executed trades aligned to their candle windows.
        let config = EventConfig::default();
        let bars = config.spike_average_bars.saturating_add(1).max(2);
        let start = candles.len().saturating_sub(bars);
        let width = timeframe.nanos();
        let mut deltas: Vec<(f64, usize)> = Vec::new();
        for candle in &candles[start..] {
            let from = candle.open_time;
            let to = from.saturating_add(width);
            let mut delta = 0.0f64;
            let mut count = 0usize;
            for trade in trades {
                if trade.timestamp >= from && trade.timestamp < to {
                    delta += trade.signed_quantity();
                    count += 1;
                }
            }
            deltas.push((delta, count));
        }

        let Some(&(last_delta, last_count)) = deltas.last() else {
            return (
                FrameFinding {
                    timeframe: tf_label,
                    bias: SlaveDirection::Unknown,
                    strength: 0.0,
                    notes: vec!["no closed candles in trade-tick window".to_string()],
                    metrics: serde_json::json!({
                        "available": false,
                        "source": "trade_ticks",
                        "events_detected": 0,
                    }),
                },
                None,
                0.0,
                0.0,
                false,
            );
        };
        if last_count == 0 {
            return (
                FrameFinding {
                    timeframe: tf_label,
                    bias: SlaveDirection::Unknown,
                    strength: 0.0,
                    notes: vec!["no executed trade ticks in the newest closed candle".to_string()],
                    metrics: serde_json::json!({
                        "available": false,
                        "source": "trade_ticks",
                        "trade_count": trades.len(),
                        "events_detected": 0,
                    }),
                },
                None,
                0.0,
                0.0,
                false,
            );
        }

        let prior: Vec<f64> = deltas[..deltas.len().saturating_sub(1)]
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(delta, _)| delta.abs())
            .collect();
        if prior.is_empty() {
            return (
                FrameFinding {
                    timeframe: tf_label,
                    bias: SlaveDirection::Neutral,
                    strength: 0.0,
                    notes: vec!["delta_shift warm-up: not enough trade-populated candles".to_string()],
                    metrics: serde_json::json!({
                        "available": true,
                        "source": "trade_ticks",
                        "trade_count": trades.len(),
                        "last_delta": last_delta,
                        "events_detected": 0,
                    }),
                },
                None,
                0.0,
                0.0,
                true,
            );
        }
        let avg_abs = prior.iter().sum::<f64>() / prior.len() as f64;
        let threshold = config.delta_multiplier;
        let ratio = if avg_abs > 0.0 {
            last_delta.abs() / avg_abs
        } else if last_delta.abs() > 0.0 {
            f64::INFINITY
        } else {
            0.0
        };
        let shifted = last_delta.abs() > 0.0 && ratio >= threshold;
        let note = if shifted {
            format!(
                "order_flow.delta_shift (real ticks): delta={last_delta:.4} avg_abs_delta={avg_abs:.4} ratio={ratio:.2}"
            )
        } else {
            format!(
                "no order_flow.delta_shift: delta={last_delta:.4} avg_abs_delta={avg_abs:.4} ratio={ratio:.2} < threshold {threshold:.2}"
            )
        };

        if !shifted {
            return (
                FrameFinding {
                    timeframe: tf_label,
                    bias: SlaveDirection::Neutral,
                    strength: 0.0,
                    notes: vec![note],
                    metrics: serde_json::json!({
                        "available": true,
                        "source": "trade_ticks",
                        "trade_count": trades.len(),
                        "last_delta": last_delta,
                        "avg_abs_delta": avg_abs,
                        "delta_ratio": ratio,
                        "threshold": threshold,
                        "events_detected": 0,
                        "bullish_weight": 0.0,
                        "bearish_weight": 0.0,
                    }),
                },
                None,
                0.0,
                0.0,
                true,
            );
        }

        let bullish = last_delta > 0.0;
        let (bias, bull_w, bear_w) = if bullish {
            (SlaveDirection::Bullish, 1.0, 0.0)
        } else {
            (SlaveDirection::Bearish, 0.0, 1.0)
        };
        let strength = strength_from_weights(bull_w, bear_w);
        let evidence = Evidence {
            source: format!("concept_order_flow:{tf_label}"),
            category: EvidenceCategory::OrderFlow,
            direction: if bullish {
                ensemble_intelligence::Direction::Bullish
            } else {
                ensemble_intelligence::Direction::Bearish
            },
            strength: 0.5,
            reliability: 0.55,
            valid: true,
            observed_at: ctx.as_of_ns,
            note: note.clone(),
        };
        (
            FrameFinding {
                timeframe: tf_label,
                bias,
                strength,
                notes: vec![note],
                metrics: serde_json::json!({
                    "available": true,
                    "source": "trade_ticks",
                    "trade_count": trades.len(),
                    "last_delta": last_delta,
                    "avg_abs_delta": avg_abs,
                    "delta_ratio": ratio,
                    "threshold": threshold,
                    "events_detected": 1,
                    "bullish_weight": bull_w,
                    "bearish_weight": bear_w,
                }),
            },
            Some(evidence),
            bull_w,
            bear_w,
            true,
        )
    }
}

impl Slave for OrderFlowConceptSlave {
    fn id(&self) -> &'static str {
        "concept_order_flow"
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        let mut bull = 0.0f64;
        let mut bear = 0.0f64;
        let mut events_detected = 0usize;
        let mut frames_available = 0usize;

        for frame in &ctx.observation.frames {
            let trades: &[Trade] = ctx
                .trades_by_timeframe
                .iter()
                .find(|(candidate, _)| *candidate == frame.timeframe)
                .map(|(_, trades)| trades.as_slice())
                .unwrap_or(&[]);
            let (finding, frame_evidence, fb, fr, available) =
                self.analyze_frame(ctx, frame.timeframe, &frame.candles, trades);
            if available {
                frames_available += 1;
            }
            if let Some(ev) = frame_evidence {
                events_detected += 1;
                if evidence.len() < 40 {
                    evidence.push(ev);
                }
            }
            bull += fb;
            bear += fr;
            per_frame.push(finding);
        }

        if frames_available == 0 {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "real trade-tick data unavailable: order-flow concepts need executed trades",
            );
        }

        let direction = direction_from_weights(bull, bear);
        let strength = strength_from_weights(bull, bear);

        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.3 + strength * 0.5).clamp(0.0, 1.0),
            // Available tick data without a delta shift is an observation,
            // not a vote: keep it non-voting so quorum only counts families
            // that actually produced evidence.
            vote_eligible: events_detected > 0,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({
                "family": "order_flow",
                "source": "trade_ticks",
                "events_detected": events_detected,
                "frames_available": frames_available,
                "bullish_weight": bull,
                "bearish_weight": bear,
            }),
            setup: None,
            data_quality: serde_json::json!({
                "ok": true,
                "source": "trade_ticks",
                "events_detected": events_detected,
                "frames_available": frames_available,
            }),
            limitations: vec![
                "Order-flow concepts require real executed trade ticks; frames without tick coverage are unavailable and non-voting".to_string(),
            ],
            evidence,
        }
    }
}

// ---------------------------------------------------------------------------
// econ: economic release concept events from the platform econ store
// ---------------------------------------------------------------------------

struct EconConceptSlave;

fn econ_impact_weight(concept_id: &str) -> f64 {
    match concept_id {
        "econ.fomc" => 1.2,
        "econ.nfp" | "econ.cpi" => 1.0,
        "econ.pce" => 0.9,
        "econ.gdp" => 0.8,
        "econ.claims" => 0.6,
        _ => 0.5,
    }
}

impl Slave for EconConceptSlave {
    fn id(&self) -> &'static str {
        "concept_econ"
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        use std::collections::BTreeMap;

        let mut latest: BTreeMap<String, &ConceptEvent> = BTreeMap::new();
        for ev in ctx.econ_events {
            if !ev.concept_id.starts_with("econ.") {
                continue;
            }
            let age = ctx.as_of_ns.saturating_sub(ev.event_time_ns);
            if age < 0 || age > ECON_MAX_AGE_NS {
                continue;
            }
            latest
                .entry(ev.concept_id.clone())
                .and_modify(|current| {
                    if ev.event_time_ns > current.event_time_ns {
                        *current = ev;
                    }
                })
                .or_insert(ev);
        }

        if latest.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no economic releases in the analysis window",
            );
        }

        let mut weighted_bias_sum = 0.0f64;
        let mut weight_sum = 0.0f64;
        let mut notes = Vec::new();
        let mut release_metrics = Vec::new();
        for (concept_id, ev) in &latest {
            let bias = ev
                .evidence
                .get("macro_bias")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0);
            let age_ns = ctx.as_of_ns.saturating_sub(ev.event_time_ns) as f64;
            let recency = 0.5f64.powf(age_ns / ECON_HALF_LIFE_NS);
            let weight = (recency * econ_impact_weight(concept_id)).max(0.01);
            weighted_bias_sum += bias * weight;
            weight_sum += weight;
            let label = ev
                .evidence
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(concept_id.as_str());
            let line = format!(
                "{concept_id} {label}: macro_bias={bias:+.2} (age {:.1}d, weight {:.2})",
                age_ns / (24.0 * 3_600_000_000_000.0),
                weight
            );
            if notes.len() < 6 {
                notes.push(line);
            }
            release_metrics.push(serde_json::json!({
                "concept_id": concept_id,
                "label": label,
                "macro_bias": bias,
                "age_days": age_ns / (24.0 * 3_600_000_000_000.0),
                "recency_weight": weight,
            }));
        }
        let composite_macro_bias = if weight_sum > 0.0 {
            weighted_bias_sum / weight_sum
        } else {
            0.0
        };

        // Macro bias is USD-directional. For USD-quoted assets (crypto USDT
        // pairs, EURUSD, XAUUSD) a bullish USD macro read is a bearish asset
        // bias; for USD-base pairs (USDJPY) it keeps its sign.
        let symbol = ctx.symbol.to_ascii_uppercase();
        let usd_quoted = symbol.ends_with("USDT")
            || symbol.ends_with("USDC")
            || symbol.ends_with("BUSD")
            || symbol.ends_with("USD");
        let usd_base = symbol.starts_with("USD");
        let asset_bias = if usd_quoted {
            -composite_macro_bias
        } else if usd_base {
            composite_macro_bias
        } else {
            0.0
        };

        let has_signal = asset_bias.abs() >= 0.1;
        let bias_strength = (asset_bias.abs() / 2.0).clamp(0.0, 1.0);
        let (direction, bull, bear) = if has_signal {
            let dir = if asset_bias > 0.0 {
                SlaveDirection::Bullish
            } else {
                SlaveDirection::Bearish
            };
            let w = bias_strength;
            if asset_bias > 0.0 {
                (dir, w, 0.0)
            } else {
                (dir, 0.0, w)
            }
        } else {
            (SlaveDirection::Neutral, 0.0, 0.0)
        };
        let strength = if has_signal {
            strength_from_weights(bull, bear)
        } else {
            0.0
        };

        let mut evidence = Vec::new();
        if has_signal {
            evidence.push(Evidence {
                source: format!(
                    "concept_econ:{}",
                    ctx.ladder.first().map(String::as_str).unwrap_or("macro")
                ),
                category: EvidenceCategory::Forecast,
                direction: map_dir(match direction {
                    SlaveDirection::Bullish => ConceptDirection::Bullish,
                    SlaveDirection::Bearish => ConceptDirection::Bearish,
                    _ => ConceptDirection::Neutral,
                })
                .to_ensemble(),
                strength: (bias_strength * 0.5).clamp(0.0, 1.0),
                reliability: 0.5,
                valid: true,
                observed_at: ctx.as_of_ns,
                note: format!(
                    "concept_econ composite macro_bias={composite_macro_bias:+.2} asset_bias={asset_bias:+.2}"
                ),
            });
        }

        let timeframe = ctx
            .ladder
            .first()
            .cloned()
            .unwrap_or_else(|| "macro".to_string());
        let per_frame = vec![FrameFinding {
            timeframe,
            bias: direction,
            strength,
            notes,
            metrics: serde_json::json!({
                "available": true,
                "source": "econ_store",
                "releases_considered": latest.len(),
                "events_detected": usize::from(has_signal),
                "composite_macro_bias": composite_macro_bias,
                "asset_bias": asset_bias,
                "bullish_weight": bull,
                "bearish_weight": bear,
                "releases": release_metrics,
            }),
        }];

        SlaveReport {
            slave_id: self.id().to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: (0.3 + strength * 0.5).clamp(0.0, 1.0),
            // Releases with no directional macro bias are context only; only
            // a release with a directional bias contributes evidence.
            vote_eligible: has_signal,
            veto: false,
            per_frame,
            cross_frame: serde_json::json!({
                "family": "econ",
                "source": "econ_store",
                "releases_considered": latest.len(),
                "events_detected": usize::from(has_signal),
                "composite_macro_bias": composite_macro_bias,
                "asset_bias": asset_bias,
                "bullish_weight": bull,
                "bearish_weight": bear,
            }),
            setup: None,
            data_quality: serde_json::json!({
                "ok": true,
                "source": "econ_store",
                "releases_considered": latest.len(),
            }),
            limitations: vec![
                "Economic releases are information catalysts; macro bias is USD-directional (inverted for USD-quoted assets) and the market reaction remains the confirmation".to_string(),
            ],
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
        Box::new(OrderFlowConceptSlave),
        Box::new(EconConceptSlave),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::multiscale::MultiTimeframeObservation;
    use analytics_core::types::Side;
    use market_data::concepts::concept_registry;

    const AS_OF: i64 = 1_800_000_000_000_000_000;

    fn flat_candles(tf: Timeframe, count: usize) -> Vec<Candle> {
        let step = tf.nanos();
        (0..count)
            .map(|i| Candle {
                symbol: "BTCUSDT".into(),
                timeframe: tf,
                open_time: i as i64 * step,
                open: 100.0,
                high: 101.0,
                low: 99.0,
                close: 100.0,
                volume: 10.0,
                buy_volume: 5.0,
                sell_volume: 5.0,
            })
            .collect()
    }

    fn context<'a>(
        observation: &'a MultiTimeframeObservation,
        series: &'a [(Timeframe, Vec<Candle>)],
        trades: &'a [(Timeframe, Vec<Trade>)],
        econ_events: &'a [ConceptEvent],
    ) -> SlaveContext<'a> {
        SlaveContext {
            symbol: "BTCUSDT",
            as_of_ns: AS_OF,
            ladder: observation
                .frames
                .iter()
                .map(|f| f.timeframe.to_string())
                .collect(),
            observation,
            series,
            trades_by_timeframe: trades,
            econ_events,
        }
    }

    fn run_slave(
        slave: Box<dyn Slave>,
        series: Vec<(Timeframe, Vec<Candle>)>,
        trades: Vec<(Timeframe, Vec<Trade>)>,
        econ_events: Vec<ConceptEvent>,
    ) -> SlaveReport {
        let observation =
            MultiTimeframeObservation::from_series("BTCUSDT", AS_OF, series.clone(), "test", 2)
                .expect("observation");
        let ctx = context(&observation, &series, &trades, &econ_events);
        slave.analyze(&ctx)
    }

    fn all_slave(id: &str) -> Box<dyn Slave> {
        all().into_iter().find(|s| s.id() == id).expect("slave")
    }

    #[test]
    fn every_candle_concept_family_has_registry_detectors() {
        for family in [
            "smc",
            "pa",
            "chart",
            "candles",
            "volume",
            "session",
            "harmonics",
            "fib",
            "sd",
        ] {
            assert!(
                concept_registry().iter().any(|c| c.id.starts_with(&format!("{family}."))
                    && !c.event_kinds.is_empty()),
                "concept family {family} has no detector mapping"
            );
        }
        assert!(concept_registry()
            .iter()
            .any(|c| c.id == "order_flow.delta_shift" && !c.event_kinds.is_empty()));
        assert!(concept_registry()
            .iter()
            .any(|c| c.id.starts_with("econ.")));
    }

    #[test]
    fn candle_concept_family_emits_evidence_from_detected_events() {
        let tf = Timeframe::M5;
        let mut candles = flat_candles(tf, 10);
        let count = candles.len();
        // The last three bars form a bullish FVG: the third bar's low never
        // revisits the first bar's high and the gap clears the middle bar's
        // range fraction.
        for (idx, open, high, low, close) in [
            (count - 3, 100.0, 100.2, 99.8, 100.0),
            (count - 2, 100.5, 101.0, 100.4, 100.8),
            (count - 1, 101.5, 102.0, 101.2, 101.8),
        ] {
            let candle = &mut candles[idx];
            candle.open = open;
            candle.high = high;
            candle.low = low;
            candle.close = close;
            candle.buy_volume = 8.0;
            candle.sell_volume = 2.0;
        }

        let report = run_slave(all_slave("concept_smc"), vec![(tf, candles)], vec![], vec![]);
        assert!(!report.evidence.is_empty(), "smc evidence expected: {report:#?}");
        assert!(
            report.evidence.iter().any(|e| e.note.contains("smc.")),
            "smc evidence notes should cite concepts: {:?}",
            report.evidence
        );
        assert_eq!(report.direction, SlaveDirection::Bullish);
        assert!(report.vote_eligible);
        assert!(report.cross_frame["events_detected"].as_u64().unwrap() > 0);
    }

    #[test]
    fn missing_ticks_make_concept_order_flow_unavailable() {
        let tf = Timeframe::M5;
        let candles = flat_candles(tf, 30);
        let report = run_slave(
            all_slave("concept_order_flow"),
            vec![(tf, candles)],
            vec![],
            vec![],
        );
        assert_eq!(report.direction, SlaveDirection::Unknown);
        assert!(!report.vote_eligible);
        assert!(report.evidence.is_empty());
        assert!(report.data_quality.to_string().contains("trade-tick"));
    }

    #[test]
    fn concept_order_flow_reads_real_tick_delta_shift() {
        let tf = Timeframe::M5;
        let step = tf.nanos();
        let symbol = "BTCUSDT";
        let candles = flat_candles(tf, 30);
        let mut trades = Vec::new();
        let mut next_id = 1u64;
        for (i, candle) in candles.iter().enumerate() {
            let is_last = i == candles.len() - 1;
            let (buy_qty, sell_qty) = if is_last { (50.0, 0.0) } else { (6.0, 4.0) };
            trades.push(Trade {
                symbol: symbol.into(),
                trade_id: next_id,
                price: 100.0,
                quantity: buy_qty,
                is_buyer_maker: false,
                timestamp: candle.open_time + step / 10,
            });
            next_id += 1;
            if sell_qty > 0.0 {
                trades.push(Trade {
                    symbol: symbol.into(),
                    trade_id: next_id,
                    price: 100.0,
                    quantity: sell_qty,
                    is_buyer_maker: true,
                    timestamp: candle.open_time + step / 5,
                });
                next_id += 1;
            }
        }
        let report = run_slave(
            all_slave("concept_order_flow"),
            vec![(tf, candles)],
            vec![(tf, trades)],
            vec![],
        );
        assert_eq!(report.direction, SlaveDirection::Bullish, "{report:#?}");
        assert!(report.vote_eligible);
        assert!(!report.evidence.is_empty());
        assert!(report
            .evidence
            .iter()
            .any(|e| e.note.contains("order_flow.delta_shift")));
        assert_eq!(report.cross_frame["source"], "trade_ticks");
        assert_eq!(report.cross_frame["events_detected"], 1);
    }

    fn macro_event(concept_id: &str, bias: f64, age_ns: i64) -> ConceptEvent {
        ConceptEvent {
            concept_id: concept_id.to_string(),
            concept_version: "1.0.0".to_string(),
            symbol: "MACRO".to_string(),
            timeframe: "5m".to_string(),
            direction: ConceptDirection::Neutral,
            status: ConceptStatus::Confirmed,
            event_time_ns: AS_OF - age_ns,
            price_level: None,
            zone_low: None,
            zone_high: None,
            evidence: serde_json::json!({
                "macro_bias": bias,
                "label": format!("{concept_id} release"),
            }),
            bars: (AS_OF - age_ns, AS_OF - age_ns),
        }
    }

    #[test]
    fn concept_econ_requires_releases_and_votes_on_macro_bias() {
        let tf = Timeframe::M5;
        let candles = flat_candles(tf, 10);
        let bare = run_slave(
            all_slave("concept_econ"),
            vec![(tf, candles.clone())],
            vec![],
            vec![],
        );
        assert_eq!(bare.direction, SlaveDirection::Unknown);
        assert!(!bare.vote_eligible);
        assert!(bare.evidence.is_empty());
        assert!(bare.data_quality.to_string().contains("economic"));

        let hour = 3_600_000_000_000i64;
        let report = run_slave(
            all_slave("concept_econ"),
            vec![(tf, candles)],
            vec![],
            vec![macro_event("econ.nfp", 1.6, hour)],
        );
        // Positive macro bias = bullish USD; BTCUSDT is USD-quoted => bearish.
        assert_eq!(report.direction, SlaveDirection::Bearish, "{report:#?}");
        assert!(report.vote_eligible);
        assert_eq!(report.evidence.len(), 1);
        assert!(report.evidence[0].note.contains("composite macro_bias"));
        assert_eq!(report.cross_frame["source"], "econ_store");
        assert_eq!(report.cross_frame["events_detected"], 1);
    }

    #[test]
    fn concept_order_flow_and_econ_report_direction_maps() {
        // A simple sanity check that the tick helper's signed side matches
        // analytics-core's convention (buyer maker = seller aggressed).
        let t = Trade {
            symbol: "BTCUSDT".into(),
            trade_id: 1,
            price: 100.0,
            quantity: 3.0,
            is_buyer_maker: true,
            timestamp: 0,
        };
        assert_eq!(t.side(), Side::Sell);
        assert_eq!(t.signed_quantity(), -3.0);
    }

    /// Candles from a close-price path, bracketed by a fixed margin and ending
    /// on the last completed bar before [`AS_OF`].
    fn path_candles(tf: Timeframe, closes: &[f64]) -> Vec<Candle> {
        let step = tf.nanos();
        let last_open = ((AS_OF - step) / step) * step;
        let start = last_open - (closes.len() as i64 - 1) * step;
        closes
            .iter()
            .enumerate()
            .map(|(i, close)| Candle {
                symbol: "BTCUSDT".into(),
                timeframe: tf,
                open_time: start + i as i64 * step,
                open: close - 0.05,
                high: close + 0.3,
                low: close - 0.3,
                close: *close,
                volume: 10.0,
                buy_volume: 5.0,
                sell_volume: 5.0,
            })
            .collect()
    }

    #[test]
    fn every_candle_concept_family_emits_evidence_on_matching_input() {
        // family prefix (concept id), slave id, and the candle path that
        // triggers at least one detector in that family.
        let h1 = Timeframe::H1;
        let m5 = Timeframe::M5;
        let double_top = [90.0, 95.0, 100.0, 97.0, 94.0, 97.0, 100.0, 97.0, 94.0, 92.0, 91.0];
        let gartley = [
            100.4, 100.3, 100.2, 100.0, 101.0, 102.0, 103.0, 102.0, 101.2, 101.8, 102.5, 101.8,
            100.6, 101.2, 101.8, 102.2,
        ];
        let mut cases: Vec<(&str, &str, Timeframe, Vec<f64>)> = vec![
            ("smc.", "concept_smc", m5, {
                let mut c: Vec<f64> = vec![100.0; 10];
                // Bearish FVG: third bar's high stays below the first bar's low.
                c[7] = 100.0;
                c[8] = 99.4;
                c[9] = 98.6;
                c
            }),
            ("pa.", "concept_price_action", m5, {
                let mut c = vec![100.0; 30];
                c[29] = 105.0;
                c
            }),
            ("chart.", "concept_chart_patterns", h1, double_top.to_vec()),
            ("candles.", "concept_candles", m5, {
                // Six down bars into a hammer: long lower wick, tiny body at
                // the top of the range.
                (0..10).map(|i| 100.0 - i as f64 * 0.4).collect()
            }),
            ("volume.", "concept_volume", m5, {
                // Steady advance through the value area plus a closing volume
                // spike, so both acceptance and volume-spike concepts fire.
                (0..35).map(|i| 100.0 + i as f64 * 0.25).collect()
            }),
            ("session.", "concept_session", h1, {
                // 48 hourly bars ending at 07:00 UTC. Today's first four bars
                // stay in a tight range and the last bar breaks it:
                // opening-range breakout plus the closing Asian range.
                let mut c: Vec<f64> = (0..40).map(|i| 99.0 + i as f64 * 0.05).collect();
                c.extend([
                    100.0, 100.05, 100.0, 100.05, 100.1, 100.15, 100.2, 103.0,
                ]);
                c
            }),
            ("harmonics.", "concept_harmonics", h1, gartley.to_vec()),
            ("fib.", "concept_fib", h1, gartley.to_vec()),
        ];

        for (prefix, slave_id, tf, closes) in cases.drain(..) {
            let mut candles = path_candles(tf, &closes);
            if slave_id == "concept_volume" {
                candles.last_mut().expect("non-empty").volume = 100.0;
                candles.last_mut().expect("non-empty").buy_volume = 60.0;
                candles.last_mut().expect("non-empty").sell_volume = 40.0;
            }
            if slave_id == "concept_candles" {
                let last = candles.last_mut().expect("non-empty");
                // Hammer after the prior decline: open 96.35, close 96.4,
                // high 96.42, low 96.25 (lower wick 2x body, tiny upper wick).
                last.open = 96.35;
                last.close = 96.4;
                last.high = 96.42;
                last.low = 96.25;
            }
            let report = run_slave(all_slave(slave_id), vec![(tf, candles)], vec![], vec![]);
            assert_family_report(prefix, slave_id, &report);
        }

        // Supply/demand: a zigzag between ~97 and ~103 stacks repeated swings
        // into support/resistance bands; the last bar parks at mid-range so
        // the zones sit clearly below (demand) and above (supply) price.
        let bands = zigzag_candles(h1);
        let report = run_slave(
            all_slave("concept_supply_demand"),
            vec![(h1, bands)],
            vec![],
            vec![],
        );
        assert_family_report("sd.", "concept_supply_demand", &report);
    }

    fn assert_family_report(prefix: &str, slave_id: &str, report: &SlaveReport) {
        assert!(
            report.vote_eligible,
            "{slave_id} should vote on matching input: {report:#?}"
        );
        assert!(
            report.cross_frame["events_detected"].as_u64().unwrap_or(0) > 0,
            "{slave_id} detected no events: {report:#?}"
        );
        assert!(
            !report.evidence.is_empty(),
            "{slave_id} emitted no evidence: {report:#?}"
        );
        assert!(
            report.evidence.iter().all(|e| e.note.contains(prefix)),
            "{slave_id} evidence must cite {prefix}: {:?}",
            report.evidence.iter().map(|e| &e.note).collect::<Vec<_>>()
        );
        assert!(
            report
                .evidence
                .iter()
                .any(|e| e.direction != ensemble_intelligence::Direction::Neutral),
            "{slave_id} evidence should be directional: {report:#?}"
        );
    }

    /// A zigzag of five-bar legs between ~97 and ~103, ending on the last
    /// completed bar before [`AS_OF`].
    fn zigzag_candles(tf: Timeframe) -> Vec<Candle> {
        let mut values = Vec::new();
        let mut price = 100.0_f64;
        for leg in 0..24_i64 {
            price += if leg % 2 == 0 { -0.02 } else { 0.02 };
            let target = if leg % 2 == 0 {
                103.0 + (leg % 3) as f64 * 0.1
            } else {
                97.0 - (leg % 3) as f64 * 0.1
            };
            let step = (target - price) / 5.0;
            for _ in 0..5 {
                let open = price;
                price += step;
                values.push((open, open.max(price) + 0.15, open.min(price) - 0.15, price));
            }
        }
        // Park the final bar mid-range so the zones sit clearly above/below.
        if let Some(last) = values.last_mut() {
            let mid = 100.0;
            *last = (mid - 0.1, mid + 0.1, mid - 0.15, mid);
        }
        let step = tf.nanos();
        let last_open = ((AS_OF - step) / step) * step;
        let start = last_open - (values.len() as i64 - 1) * step;
        values
            .iter()
            .enumerate()
            .map(|(i, (open, high, low, close))| Candle {
                symbol: "BTCUSDT".into(),
                timeframe: tf,
                open_time: start + i as i64 * step,
                open: *open,
                high: *high,
                low: *low,
                close: *close,
                volume: 10.0,
                buy_volume: 5.0,
                sell_volume: 5.0,
            })
            .collect()
    }

    #[test]
    fn concept_family_without_events_is_non_voting_not_fake_neutral() {
        // Flat candles produce no chart pattern (no swings) and no harmonic
        // completion: the family has no evidence and must not vote.
        let tf = Timeframe::M5;
        let candles = flat_candles(tf, 30);
        let report = run_slave(
            all_slave("concept_chart_patterns"),
            vec![(tf, candles)],
            vec![],
            vec![],
        );
        assert_eq!(report.direction, SlaveDirection::Neutral);
        assert_eq!(report.strength, 0.0);
        assert!(!report.vote_eligible);
        assert!(report.evidence.is_empty());
        assert_eq!(report.cross_frame["events_detected"], 0);
    }
}
