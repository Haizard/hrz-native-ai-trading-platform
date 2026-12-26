//! Order-flow / microstructure top-down slaves.
//!
//! Every slave here consumes **real executed trade ticks** and computes its own
//! analysis from the shared `analytics_core` primitives:
//!
//! * `orderflow_footprint_imbalance` -- volume footprint + stacked imbalances;
//! * `orderflow_absorption` -- absorption at highs/lows across footprints;
//! * `orderflow_delta_cvd` -- trade delta, CVD and CVD/price divergence;
//! * `orderflow_vpin` -- volume-synchronised toxicity; high VPIN is a veto;
//! * `liquidity_sweeps_zones` -- swept swing/equal liquidity levels.
//!
//! If a timeframe has no ticks (or no candles to align them with), that frame
//! is reported `Unknown`/unavailable. With no usable frames the whole slave is
//! unavailable and non-voting: a candle-derived proxy is never substituted for
//! missing order-flow data.

use analytics_core::absorption::{detect_absorption, AbsorptionConfig};
use analytics_core::cvd::{calculate_cvd, detect_cvd_divergence, CvdDivergence};
use analytics_core::delta::calculate_delta_from_trades;
use analytics_core::footprint::build_footprints;
use analytics_core::imbalance::{detect_imbalances_with, ImbalanceConfig};
use analytics_core::liquidity::{
    detect_liquidity_levels_with, nearest_liquidity_above, nearest_liquidity_below,
    LiquidityConfig,
};
use analytics_core::types::{Candle, Timeframe, Trade};
use analytics_core::vpin::{latest_vpin, VpinConfig};
use ensemble_intelligence::{Evidence, EvidenceCategory};

use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// VPIN at/above this level is treated as toxic flow and vetoes entries.
pub const VPIN_TOXIC_THRESHOLD: f64 = 0.8;

/// Number of trailing footprints/levels considered by the footprint and
/// liquidity slaves.
const RECENT_FOOTPRINTS: usize = 10;

struct FrameOutcome {
    bias: SlaveDirection,
    strength: f64,
    notes: Vec<String>,
    metrics: serde_json::Value,
    available: bool,
    /// Some frames (VPIN) may veto risk even when directionally neutral.
    veto: bool,
}

impl FrameOutcome {
    fn unavailable(note: &str) -> Self {
        Self {
            bias: SlaveDirection::Unknown,
            strength: 0.0,
            notes: vec![note.to_string()],
            metrics: serde_json::json!({"available": false}),
            available: false,
            veto: false,
        }
    }
}

fn bucket_size(candles: &[Candle], trades: &[Trade]) -> f64 {
    let recent = &candles[candles.len().saturating_sub(20)..];
    let high = recent
        .iter()
        .map(|c| c.high)
        .fold(f64::NEG_INFINITY, f64::max);
    let low = recent.iter().map(|c| c.low).fold(f64::INFINITY, f64::min);
    let range = if high.is_finite() && low.is_finite() && high > low {
        high - low
    } else {
        0.0
    };
    let last = candles
        .last()
        .map(|c| c.close)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| trades.last().map(|t| t.price).filter(|v| v.is_finite() && *v > 0.0))
        .unwrap_or(1.0);
    (range / 12.0)
        .max(last * 1e-6)
        .max(f64::EPSILON)
}

fn direction_from_score(score: f64, threshold: f64, strength_scale: f64) -> (SlaveDirection, f64) {
    let bias = if score > threshold {
        SlaveDirection::Bullish
    } else if score < -threshold {
        SlaveDirection::Bearish
    } else {
        SlaveDirection::Neutral
    };
    let strength = if bias == SlaveDirection::Neutral {
        0.0
    } else {
        (score.abs() * strength_scale).clamp(0.0, 1.0)
    };
    (bias, strength)
}

// ---------------------------------------------------------------------------
// 1. Footprint imbalance
// ---------------------------------------------------------------------------

fn footprint_outcome(candles: &[Candle], trades: &[Trade]) -> FrameOutcome {
    if candles.is_empty() || trades.is_empty() {
        return FrameOutcome::unavailable("no candles or trade ticks");
    }
    let bucket = bucket_size(candles, trades);
    let footprints = build_footprints(candles, trades, bucket);
    let config = ImbalanceConfig {
        ratio_threshold: 3.0,
        diagonal: true,
        min_stack: 1,
    };
    let mut buy_events = 0usize;
    let mut sell_events = 0usize;
    let mut buy_volume = 0.0f64;
    let mut sell_volume = 0.0f64;
    let mut stacked_buy = 0usize;
    let mut stacked_sell = 0usize;
    let mut total_volume = 0.0f64;

    for fp in footprints.iter().rev().take(RECENT_FOOTPRINTS) {
        if fp.cells.is_empty() {
            continue;
        }
        total_volume += fp.total_volume();
        for event in detect_imbalances_with(fp, &config) {
            if event.is_buy() {
                buy_events += 1;
                buy_volume += event.volume;
                if event.is_stacked(2) {
                    stacked_buy += 1;
                }
            } else {
                sell_events += 1;
                sell_volume += event.volume;
                if event.is_stacked(2) {
                    stacked_sell += 1;
                }
            }
        }
    }

    if total_volume <= 0.0 || buy_events + sell_events == 0 {
        return FrameOutcome {
            bias: SlaveDirection::Neutral,
            strength: 0.0,
            notes: vec![format!(
                "no footprint imbalances in last {RECENT_FOOTPRINTS} candles (trades={})",
                trades.len()
            )],
            metrics: serde_json::json!({
                "available": true,
                "trade_count": trades.len(),
                "buy_events": buy_events,
                "sell_events": sell_events,
                "bucket_size": bucket,
            }),
            available: true,
            veto: false,
        };
    }

    let total_imbalance = buy_volume + sell_volume;
    let score = if total_imbalance > 0.0 {
        ((buy_volume - sell_volume) / total_imbalance).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let (bias, strength) = direction_from_score(score, 0.15, 0.9);
    FrameOutcome {
        bias,
        strength,
        notes: vec![format!(
            "imbalance buy_events={buy_events} sell_events={sell_events} buy_vol={buy_volume:.4} sell_vol={sell_volume:.4} stacked_buy={stacked_buy} stacked_sell={stacked_sell}"
        )],
        metrics: serde_json::json!({
            "available": true,
            "trade_count": trades.len(),
            "bucket_size": bucket,
            "buy_events": buy_events,
            "sell_events": sell_events,
            "buy_volume": buy_volume,
            "sell_volume": sell_volume,
            "stacked_buy": stacked_buy,
            "stacked_sell": stacked_sell,
            "score": score,
        }),
        available: true,
        veto: false,
    }
}

// ---------------------------------------------------------------------------
// 2. Absorption
// ---------------------------------------------------------------------------

fn absorption_outcome(candles: &[Candle], trades: &[Trade]) -> FrameOutcome {
    if candles.len() < 2 || trades.is_empty() {
        return FrameOutcome::unavailable("need >= 2 candles and trade ticks");
    }
    let bucket = bucket_size(candles, trades);
    let footprints = build_footprints(candles, trades, bucket);
    let events = detect_absorption(&footprints, AbsorptionConfig::default());
    if events.is_empty() {
        return FrameOutcome {
            bias: SlaveDirection::Neutral,
            strength: 0.0,
            notes: vec!["no absorption events in window".to_string()],
            metrics: serde_json::json!({
                "available": true,
                "trade_count": trades.len(),
                "events": 0,
            }),
            available: true,
            veto: false,
        };
    }

    let mut bull_score = 0.0f64;
    let mut bear_score = 0.0f64;
    let mut bullish_events = 0usize;
    let mut bearish_events = 0usize;
    for event in events.iter().rev().take(5) {
        let weight = event.strength.max(0.1);
        if event.is_bullish() {
            bullish_events += 1;
            bull_score += weight;
        } else {
            bearish_events += 1;
            bear_score += weight;
        }
    }
    let total = bull_score + bear_score;
    let score = if total > 0.0 {
        ((bull_score - bear_score) / total).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let (bias, strength) = direction_from_score(score, 0.1, 0.85);
    let latest_side = events
        .last()
        .map(|e| if e.is_bullish() { "bullish" } else { "bearish" })
        .unwrap_or("none");
    FrameOutcome {
        bias,
        strength,
        notes: vec![format!(
            "absorption events={} bullish={bullish_events} bearish={bearish_events} latest={latest_side}",
            events.len()
        )],
        metrics: serde_json::json!({
            "available": true,
            "trade_count": trades.len(),
            "events": events.len(),
            "bullish_events": bullish_events,
            "bearish_events": bearish_events,
            "bull_score": bull_score,
            "bear_score": bear_score,
            "latest_side": latest_side,
            "score": score,
        }),
        available: true,
        veto: false,
    }
}

// ---------------------------------------------------------------------------
// 3. Delta / CVD
// ---------------------------------------------------------------------------

fn delta_cvd_outcome(candles: &[Candle], trades: &[Trade]) -> FrameOutcome {
    if candles.is_empty() || trades.is_empty() {
        return FrameOutcome::unavailable("no candles or trade ticks");
    }
    let cvd = calculate_cvd(candles, false);
    let divergence = detect_cvd_divergence(candles, &cvd, 20);
    let delta = calculate_delta_from_trades(trades);
    let total_qty: f64 = trades.iter().map(|t| t.quantity).sum();
    let delta_ratio = if total_qty > 0.0 {
        (delta / total_qty).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let divergence_bonus = match divergence {
        CvdDivergence::Bullish => 0.5,
        CvdDivergence::Bearish => -0.5,
        CvdDivergence::None => 0.0,
    };
    let score = (delta_ratio + divergence_bonus).clamp(-1.0, 1.0);
    let (bias, strength) = direction_from_score(score, 0.1, 0.9);
    FrameOutcome {
        bias,
        strength,
        notes: vec![format!(
            "trade delta={delta:.4} ratio={delta_ratio:.3} divergence={divergence:?} cvd_last={:.4}",
            cvd.last().copied().unwrap_or(0.0)
        )],
        metrics: serde_json::json!({
            "available": true,
            "trade_count": trades.len(),
            "delta": delta,
            "delta_ratio": delta_ratio,
            "cvd_last": cvd.last().copied().unwrap_or(0.0),
            "divergence": format!("{divergence:?}"),
            "score": score,
        }),
        available: true,
        veto: false,
    }
}

// ---------------------------------------------------------------------------
// 4. VPIN toxicity
// ---------------------------------------------------------------------------

fn vpin_outcome(candles: &[Candle], trades: &[Trade]) -> FrameOutcome {
    if candles.is_empty() || trades.is_empty() {
        return FrameOutcome::unavailable("no candles or trade ticks");
    }
    let total_qty: f64 = trades.iter().map(|t| t.quantity).sum();
    if total_qty <= 0.0 {
        return FrameOutcome::unavailable("zero traded quantity");
    }
    let buckets = 10usize;
    let bucket_volume = (total_qty / (buckets as f64 + 4.0)).max(f64::EPSILON);
    let config = VpinConfig {
        bucket_volume,
        buckets,
    };
    let Some(point) = latest_vpin(trades, &config) else {
        return FrameOutcome::unavailable("vpin warm-up: not enough volume buckets");
    };
    let toxic = point.vpin >= VPIN_TOXIC_THRESHOLD;
    FrameOutcome {
        bias: SlaveDirection::Neutral,
        strength: 0.0,
        notes: vec![if toxic {
            format!(
                "vpin={:.3} >= {VPIN_TOXIC_THRESHOLD:.2}: toxic flow veto",
                point.vpin
            )
        } else {
            format!("vpin={:.3}: balanced flow", point.vpin)
        }],
        metrics: serde_json::json!({
            "available": true,
            "trade_count": trades.len(),
            "vpin": point.vpin,
            "toxic": toxic,
            "threshold": VPIN_TOXIC_THRESHOLD,
            "bucket_volume": bucket_volume,
            "buckets": buckets,
        }),
        available: true,
        veto: toxic,
    }
}

// ---------------------------------------------------------------------------
// 5. Liquidity sweeps / zones
// ---------------------------------------------------------------------------

fn liquidity_outcome(candles: &[Candle], trades: &[Trade]) -> FrameOutcome {
    if candles.is_empty() || trades.is_empty() {
        return FrameOutcome::unavailable("no candles or trade ticks");
    }
    let levels = detect_liquidity_levels_with(
        candles,
        LiquidityConfig {
            lookback: 3,
            tolerance: 0.0005,
        },
    );
    let last_price = candles.last().map(|c| c.close).unwrap_or(0.0);
    let n = candles.len();
    let recent_from = n.saturating_sub(40);
    let mut below_swept = 0usize;
    let mut above_swept = 0usize;
    let mut below_weight = 0.0f64;
    let mut above_weight = 0.0f64;
    for level in &levels {
        if !level.swept || level.last_index < recent_from {
            continue;
        }
        let weight = (level.touches.max(1)) as f64;
        if level.kind.is_below() {
            below_swept += 1;
            below_weight += weight;
        } else if level.kind.is_above() {
            above_swept += 1;
            above_weight += weight;
        }
    }
    let total_weight = below_weight + above_weight;
    // Sweep of sell-side liquidity (below) is read as a bullish stop-run;
    // sweep of buy-side liquidity (above) as a bearish stop-run.
    let score = if total_weight > 0.0 {
        ((below_weight - above_weight) / total_weight).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let (bias, strength) = direction_from_score(score, 0.2, 0.75);
    let nearest_above = nearest_liquidity_above(&levels, last_price).map(|l| l.price);
    let nearest_below = nearest_liquidity_below(&levels, last_price).map(|l| l.price);
    FrameOutcome {
        bias,
        strength,
        notes: vec![format!(
            "liquidity levels={} swept_below={below_swept} swept_above={above_swept}",
            levels.len()
        )],
        metrics: serde_json::json!({
            "available": true,
            "trade_count": trades.len(),
            "levels": levels.len(),
            "swept_below": below_swept,
            "swept_above": above_swept,
            "below_weight": below_weight,
            "above_weight": above_weight,
            "nearest_above": nearest_above,
            "nearest_below": nearest_below,
            "score": score,
        }),
        available: true,
        veto: false,
    }
}

type OutcomeFn = fn(&[Candle], &[Trade]) -> FrameOutcome;

struct OrderflowSlave {
    id: &'static str,
    category: EvidenceCategory,
    reliability: f64,
    outcome: OutcomeFn,
    /// Whether this slave can issue a hard veto (VPIN toxicity).
    can_veto: bool,
}

impl Slave for OrderflowSlave {
    fn id(&self) -> &'static str {
        self.id
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let mut per_frame = Vec::new();
        let mut evidence = Vec::new();
        let mut veto = false;
        let mut usable = false;
        let mut cross_frames = Vec::new();

        for tf_label in &ctx.ladder {
            let tf = tf_label.parse::<Timeframe>().ok();
            let candles: &[Candle] = tf
                .and_then(|tf| {
                    ctx.series
                        .iter()
                        .find(|(candidate, _)| *candidate == tf)
                        .map(|(_, candles)| candles.as_slice())
                })
                .unwrap_or(&[]);
            let trades: &[Trade] = tf
                .and_then(|tf| {
                    ctx.trades_by_timeframe
                        .iter()
                        .find(|(candidate, _)| *candidate == tf)
                        .map(|(_, trades)| trades.as_slice())
                })
                .unwrap_or(&[]);

            let outcome = if candles.is_empty() || trades.is_empty() {
                FrameOutcome::unavailable("real trade-tick data unavailable for this frame")
            } else {
                (self.outcome)(candles, trades)
            };

            if outcome.available {
                usable = true;
            }
            if self.can_veto && outcome.veto {
                veto = true;
            }
            per_frame.push(FrameFinding {
                timeframe: tf_label.clone(),
                bias: outcome.bias,
                strength: outcome.strength,
                notes: outcome.notes.clone(),
                metrics: outcome.metrics.clone(),
            });
            cross_frames.push(serde_json::json!({
                "timeframe": tf_label,
                "bias": outcome.bias,
                "strength": outcome.strength,
                "available": outcome.available,
                "veto": outcome.veto,
            }));
            if outcome.available && outcome.bias != SlaveDirection::Unknown {
                evidence.push(Evidence {
                    source: format!("{}:{}", self.id, tf_label),
                    category: self.category,
                    direction: outcome.bias.to_ensemble(),
                    strength: outcome.strength,
                    reliability: self.reliability,
                    valid: true,
                    observed_at: ctx.as_of_ns,
                    note: outcome
                        .notes
                        .first()
                        .cloned()
                        .unwrap_or_default(),
                });
            }
        }

        if !usable {
            return no_trade_data(self.id, ctx);
        }

        // Top-down: the finest usable frame is the actionable statement.
        let finest = per_frame
            .iter()
            .rev()
            .find(|f| f.bias != SlaveDirection::Unknown)
            .or_else(|| per_frame.iter().rev().find(|f| f.bias != SlaveDirection::Unknown));
        let (direction, strength) = match finest {
            Some(frame) => (frame.bias, frame.strength),
            None => (SlaveDirection::Neutral, 0.0),
        };
        let alignment = {
            let biases: Vec<SlaveDirection> = per_frame
                .iter()
                .filter(|f| f.bias == SlaveDirection::Bullish || f.bias == SlaveDirection::Bearish)
                .map(|f| f.bias)
                .collect();
            let all_bull = !biases.is_empty() && biases.iter().all(|b| *b == SlaveDirection::Bullish);
            let all_bear = !biases.is_empty() && biases.iter().all(|b| *b == SlaveDirection::Bearish);
            if all_bull {
                "aligned_bullish"
            } else if all_bear {
                "aligned_bearish"
            } else if biases.is_empty() {
                "neutral"
            } else {
                "mixed"
            }
        };
        let confidence = if strength > 0.0 {
            (strength * 0.7 + self.reliability * 0.3).clamp(0.0, 1.0)
        } else if veto {
            (VPIN_TOXIC_THRESHOLD + 0.1).clamp(0.0, 1.0)
        } else {
            (self.reliability * 0.5).clamp(0.0, 1.0)
        };

        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence,
            vote_eligible: true,
            veto,
            per_frame,
            cross_frame: serde_json::json!({
                "source": "trade_ticks",
                "alignment": alignment,
                "frames": cross_frames,
            }),
            setup: None,
            data_quality: serde_json::json!({
                "ok": true,
                "source": "trade_ticks",
                "veto": veto,
            }),
            limitations: vec![
                "Order-flow analysis covers only the window where executed trade ticks are retained; older candles are unavailable to these slaves".to_string(),
            ],
            evidence,
        }
    }
}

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
        per_frame: ctx
            .ladder
            .iter()
            .map(|tf| FrameFinding {
                timeframe: tf.clone(),
                bias: SlaveDirection::Unknown,
                strength: 0.0,
                notes: vec!["real trade-tick data unavailable for this frame".to_string()],
                metrics: serde_json::json!({"available": false}),
            })
            .collect(),
        cross_frame: serde_json::Value::Null,
        setup: None,
        data_quality: serde_json::json!({"ok": false, "reason": "no_trade_ticks"}),
        limitations: vec![
            "Order-flow requires real executed trade ticks; none provided".to_string(),
        ],
        evidence: Vec::new(),
    }
}

/// All microstructure/orderflow slaves.
#[must_use]
pub fn all() -> Vec<Box<dyn Slave>> {
    vec![
        Box::new(OrderflowSlave {
            id: "orderflow_footprint_imbalance",
            category: EvidenceCategory::OrderFlow,
            reliability: 0.65,
            outcome: footprint_outcome,
            can_veto: false,
        }),
        Box::new(OrderflowSlave {
            id: "orderflow_absorption",
            category: EvidenceCategory::Microstructure,
            reliability: 0.55,
            outcome: absorption_outcome,
            can_veto: false,
        }),
        Box::new(OrderflowSlave {
            id: "orderflow_delta_cvd",
            category: EvidenceCategory::OrderFlow,
            reliability: 0.65,
            outcome: delta_cvd_outcome,
            can_veto: false,
        }),
        Box::new(OrderflowSlave {
            id: "orderflow_vpin",
            category: EvidenceCategory::Volatility,
            reliability: 0.7,
            outcome: vpin_outcome,
            can_veto: true,
        }),
        Box::new(OrderflowSlave {
            id: "liquidity_sweeps_zones",
            category: EvidenceCategory::MarketStructure,
            reliability: 0.5,
            outcome: liquidity_outcome,
            can_veto: false,
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::multiscale::MultiTimeframeObservation;

    fn candles_with_trades(
        timeframe: Timeframe,
        count: usize,
        start_ns: i64,
        bias: f64,
    ) -> (Vec<Candle>, Vec<Trade>) {
        let step = timeframe.nanos();
        let symbol = "BTCUSDT";
        let mut candles = Vec::with_capacity(count);
        let mut trades = Vec::new();
        let mut next_id = 1u64;
        for i in 0..count {
            let open_time = start_ns + i as i64 * step;
            let base = 100.0 + i as f64 * 0.01;
            let close = base + bias * 0.1;
            let high = close.max(base) + 0.15;
            let low = base.min(close) - 0.15;
            let buy_volume = if bias > 0.0 { 24.0 } else { 1.0 };
            let sell_volume = if bias > 0.0 { 1.0 } else { 24.0 };
            candles.push(Candle {
                symbol: symbol.into(),
                timeframe,
                open_time,
                open: base,
                high,
                low,
                close,
                volume: buy_volume + sell_volume,
                buy_volume,
                sell_volume,
            });
            // Two adjacent price levels: a small passive print and a dominant
            // aggressive side (24 vs 1) so footprint imbalance fires.
            // Bullish: passive sell below, aggressive buys one bucket up.
            // Bearish: passive buy above, aggressive sells one bucket down.
            let (low_price, high_price) = (base + 0.10, base + 0.16);
            let passive_price = if bias > 0.0 { low_price } else { high_price };
            let aggressive_price = if bias > 0.0 { high_price } else { low_price };
            let mut ticks: Vec<(f64, bool, f64)> = Vec::with_capacity(7);
            ticks.push((passive_price, bias > 0.0, 1.0));
            for _ in 0..6 {
                ticks.push((aggressive_price, bias <= 0.0, 4.0));
            }
            for (j, (price, is_sell, qty)) in ticks.into_iter().enumerate() {
                let ts = open_time + (j as i64 * step / 7).min(step - 1);
                trades.push(Trade {
                    symbol: symbol.into(),
                    trade_id: next_id,
                    price,
                    quantity: qty,
                    is_buyer_maker: is_sell,
                    timestamp: ts,
                });
                next_id += 1;
            }
        }
        (candles, trades)
    }

    fn run(slave: &dyn Slave, series: Vec<(Timeframe, Vec<Candle>)>, trades: Vec<(Timeframe, Vec<Trade>)>) -> SlaveReport {
        let as_of = 1_800_000_000_000_000_000i64;
        let observation = MultiTimeframeObservation::from_series(
            "BTCUSDT",
            as_of,
            series.clone(),
            "test",
            2,
        )
        .expect("observation");
        let ladder: Vec<String> = observation
            .frames
            .iter()
            .map(|f| f.timeframe.to_string())
            .collect();
        let ctx = SlaveContext {
            symbol: "BTCUSDT",
            as_of_ns: as_of,
            ladder,
            observation: &observation,
            series: &series,
            trades_by_timeframe: &trades,
            econ_events: &[],
            research: None,
        };
        slave.analyze(&ctx)
    }

    fn slave(id: &str) -> Box<dyn Slave> {
        all()
            .into_iter()
            .find(|s| s.id() == id)
            .expect("slave exists")
    }

    #[test]
    fn missing_ticks_reports_unavailable_not_neutral() {
        let tf = Timeframe::M5;
        let (candles, _) = candles_with_trades(tf, 40, 0, 1.0);
        for id in [
            "orderflow_footprint_imbalance",
            "orderflow_absorption",
            "orderflow_delta_cvd",
            "orderflow_vpin",
            "liquidity_sweeps_zones",
        ] {
            let report = run(
                slave(id).as_ref(),
                vec![(tf, candles.clone())],
                Vec::new(),
            );
            assert_eq!(report.direction, SlaveDirection::Unknown, "{id}");
            assert!(!report.vote_eligible, "{id}");
            assert!(report.evidence.is_empty(), "{id}");
            assert_eq!(report.data_quality["reason"], "no_trade_ticks", "{id}");
        }
    }

    #[test]
    fn footprint_imbalance_reads_aggressive_buying_and_selling() {
        let tf = Timeframe::M5;
        let (bull_candles, bull_trades) = candles_with_trades(tf, 30, 0, 1.0);
        let bull = run(
            slave("orderflow_footprint_imbalance").as_ref(),
            vec![(tf, bull_candles)],
            vec![(tf, bull_trades)],
        );
        assert_eq!(bull.direction, SlaveDirection::Bullish, "{:?}", bull.per_frame);
        assert!(bull.vote_eligible);

        let (bear_candles, bear_trades) = candles_with_trades(tf, 30, 0, -1.0);
        let bear = run(
            slave("orderflow_footprint_imbalance").as_ref(),
            vec![(tf, bear_candles)],
            vec![(tf, bear_trades)],
        );
        assert_eq!(bear.direction, SlaveDirection::Bearish, "{:?}", bear.per_frame);
    }

    #[test]
    fn delta_cvd_tracks_aggressor_flow() {
        let tf = Timeframe::M5;
        let (bull_candles, bull_trades) = candles_with_trades(tf, 30, 0, 1.0);
        let bull = run(
            slave("orderflow_delta_cvd").as_ref(),
            vec![(tf, bull_candles)],
            vec![(tf, bull_trades)],
        );
        assert_eq!(bull.direction, SlaveDirection::Bullish, "{:?}", bull.per_frame);
        assert!(bull.per_frame[0].metrics["delta"].as_f64().unwrap() > 0.0);

        let (bear_candles, bear_trades) = candles_with_trades(tf, 30, 0, -1.0);
        let bear = run(
            slave("orderflow_delta_cvd").as_ref(),
            vec![(tf, bear_candles)],
            vec![(tf, bear_trades)],
        );
        assert_eq!(bear.direction, SlaveDirection::Bearish, "{:?}", bear.per_frame);
    }

    #[test]
    fn one_sided_tape_trips_vpin_veto() {
        let tf = Timeframe::M5;
        let (candles, mut trades) = candles_with_trades(tf, 40, 0, 1.0);
        // Strictly rising prices with one-sided buys drives BVC imbalance to 1.
        for (i, t) in trades.iter_mut().enumerate() {
            t.is_buyer_maker = false;
            t.price = 100.0 + i as f64 * 0.05;
            t.quantity = 10.0;
        }
        // Keep timestamps aligned with the candle window by rebuilding a clean tape.
        let mut rising = Vec::new();
        let step = tf.nanos();
        for i in 0..400i64 {
            let open_time = i / 10 * step;
            rising.push(Trade {
                symbol: "BTCUSDT".into(),
                trade_id: i as u64 + 1,
                price: 100.0 + i as f64 * 0.01,
                quantity: 10.0,
                is_buyer_maker: false,
                timestamp: open_time + (i % 10) * (step / 10),
            });
        }
        let report = run(
            slave("orderflow_vpin").as_ref(),
            vec![(tf, candles)],
            vec![(tf, rising)],
        );
        assert!(report.veto, "toxic vpin must veto: {:?}", report.per_frame);
        assert_eq!(report.data_quality["veto"], true);
        assert_eq!(report.direction, SlaveDirection::Neutral);
    }

    #[test]
    fn absorption_detects_heavy_sell_at_low_reversal() {
        let tf = Timeframe::M5;
        let symbol = "BTCUSDT";
        // Candle 1: heavy distribution, delta -45. Candle 2: heavy selling at
        // the low that holds, delta improves -> bullish absorption.
        let c1 = Candle {
            symbol: symbol.into(),
            timeframe: tf,
            open_time: 0,
            open: 101.0,
            high: 101.5,
            low: 99.0,
            close: 99.5,
            volume: 45.0,
            buy_volume: 0.0,
            sell_volume: 45.0,
        };
        let c2 = Candle {
            symbol: symbol.into(),
            timeframe: tf,
            open_time: tf.nanos(),
            open: 99.5,
            high: 102.0,
            low: 99.5,
            close: 101.5,
            volume: 28.0,
            buy_volume: 0.0,
            sell_volume: 28.0,
        };
        let mut trades = Vec::new();
        let mut id = 1u64;
        let mut push = |price: f64, qty: f64, ts: i64, buys: bool| {
            trades.push(Trade {
                symbol: symbol.into(),
                trade_id: id,
                price,
                quantity: qty,
                is_buyer_maker: !buys,
                timestamp: ts,
            });
            id += 1;
        };
        // Candle 1: sells spread from 99 to 101 (delta -45).
        for price in [99.1, 99.9, 100.5, 101.0] {
            push(price, 45.0 / 4.0, 1000, false);
        }
        // Candle 2: heavy selling parked at the low 99.6, light follow-through
        // higher (delta -28, improved). Mean traded level volume is 28/3, so
        // the 20 lots at the low clear the 2x threshold.
        let ts2 = tf.nanos() + 1000;
        push(99.6, 10.0, ts2, false);
        push(99.6, 10.0, ts2 + 1, false);
        push(100.4, 4.0, ts2 + 2, false);
        push(101.9, 4.0, ts2 + 3, false);
        let report = run(
            slave("orderflow_absorption").as_ref(),
            vec![(tf, vec![c1, c2])],
            vec![(tf, trades)],
        );
        assert_eq!(report.direction, SlaveDirection::Bullish, "{:?}", report.per_frame);
        assert_eq!(report.per_frame[0].metrics["bullish_events"], 1);
    }

    #[test]
    fn liquidity_slave_reports_levels_and_sweeps_with_ticks_present() {
        let tf = Timeframe::M5;
        let symbol = "BTCUSDT";
        let step = tf.nanos();
        // Two equal highs at 12, then a run through them (swept buy-side).
        let closes = [9.0, 11.0, 9.5, 11.5, 10.0, 13.0, 12.5, 12.0, 11.5, 11.0];
        let mut candles = Vec::new();
        for (i, close) in closes.iter().enumerate() {
            let i = i as i64;
            candles.push(Candle {
                symbol: symbol.into(),
                timeframe: tf,
                open_time: i * step,
                open: *close - 0.2,
                high: if i == 1 || i == 3 { 12.0 } else if i == 5 { 14.0 } else { close + 0.5 },
                low: *close - 1.0,
                close: *close,
                volume: 10.0,
                buy_volume: 5.0,
                sell_volume: 5.0,
            });
        }
        let trades: Vec<Trade> = (0..10)
            .map(|i| Trade {
                symbol: symbol.into(),
                trade_id: i as u64 + 1,
                price: 11.0,
                quantity: 1.0,
                is_buyer_maker: i % 2 == 0,
                timestamp: i * step + 1,
            })
            .collect();
        let report = run(
            slave("liquidity_sweeps_zones").as_ref(),
            vec![(tf, candles)],
            vec![(tf, trades)],
        );
        assert!(report.vote_eligible);
        assert_ne!(report.direction, SlaveDirection::Unknown);
        assert_eq!(report.per_frame[0].metrics["available"], true);
        assert!(report.per_frame[0].metrics["levels"].as_u64().unwrap() >= 1);
    }
}
