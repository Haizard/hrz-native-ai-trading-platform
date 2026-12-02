//! Coarse-to-fine reconciliation for pattern, zone, liquidity, and order-flow
//! specialist analyses.

use serde::{Deserialize, Serialize};

use crate::absorption::{detect_absorption, AbsorptionConfig, AbsorptionEvent};
use crate::footprint::build_footprints;
use crate::hierarchy::Direction;
use crate::imbalance::{detect_imbalances_with, ImbalanceConfig};
use crate::liquidity::{detect_liquidity_levels_with, LiquidityConfig, LiquidityLevel};
use crate::market_structure::{detect_market_structure, StructureConfig};
use crate::patterns::{detect_patterns, PatternConfig, PatternDirection, PatternMatch};
use crate::regions::{detect_zones, Region, ZoneConfig};
use crate::sr_zones::{detect_sr_zones, SrZone, SrZoneConfig};
use crate::types::{Candle, Side, Timeframe, Trade};

/// One completed timeframe's inputs to specialist analysis.
pub struct SpecialistFrameInput<'a> {
    /// Resolution of this frame.
    pub timeframe: Timeframe,
    /// Completed candles, in ascending time order.
    pub candles: &'a [Candle],
    /// Real executed trades, in ascending time order, when available.
    pub trades: Option<&'a [Trade]>,
    /// Why trades are unavailable, when the data source reported an error.
    pub trade_error: Option<&'a str>,
}

/// Tunings shared with the single-timeframe specialist tools.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpecialistAnalysisConfig {
    /// Price bucket width for trade footprints.
    pub bucket_size: f64,
    /// Swing detection settings.
    pub structure: StructureConfig,
    /// Liquidity-level settings.
    pub liquidity: LiquidityConfig,
    /// Absorption settings.
    pub absorption: AbsorptionConfig,
    /// Footprint-imbalance settings.
    pub imbalance: ImbalanceConfig,
}

impl Default for SpecialistAnalysisConfig {
    fn default() -> Self {
        Self {
            bucket_size: 10.0,
            structure: StructureConfig::default(),
            liquidity: LiquidityConfig::default(),
            absorption: AbsorptionConfig::default(),
            imbalance: ImbalanceConfig::default(),
        }
    }
}

/// Whether one specialist produced directional evidence at a timeframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistStatus {
    /// The specialist produced one unopposed directional finding.
    Directional,
    /// Findings oppose one another on this frame or against higher context.
    Mixed,
    /// The frame was analyzed but did not establish a direction.
    Neutral,
    /// There was not enough input to run the specialist.
    InsufficientData,
}

/// Relationship of a specialist frame to its coarse-to-fine context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistFrameRelation {
    /// Highest available timeframe with directional evidence.
    ContextAnchor,
    /// Direction agrees with the higher-timeframe context.
    Aligns,
    /// Direction conflicts with the higher-timeframe context.
    Conflicts,
    /// Analyzed, but no directional evidence was produced.
    Neutral,
    /// Required input was unavailable or insufficient.
    Unavailable,
}

/// One timeframe's directional specialist result and raw evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecialistFrame<E> {
    /// Resolution of this frame.
    pub timeframe: Timeframe,
    /// Frame-local result.
    pub status: SpecialistStatus,
    /// Frame-local direction, when unambiguous.
    pub direction: Option<Direction>,
    /// Relation to the highest available directional context.
    pub relation: SpecialistFrameRelation,
    /// Specialist-specific evidence.
    pub evidence: E,
}

/// Top-down result for one directional specialist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopDownSignal<E> {
    /// Coarse-to-fine result.
    pub status: SpecialistStatus,
    /// Direction only when a coarse anchor exists and no conflict exists.
    pub direction: Option<Direction>,
    /// Highest timeframe with directional evidence.
    pub context_timeframe: Option<Timeframe>,
    /// Lower frames opposing the anchor.
    pub conflicting_timeframes: Vec<Timeframe>,
    /// Per-timeframe findings in coarse-to-fine order.
    pub frames: Vec<SpecialistFrame<E>>,
}

/// Evidence from chart-pattern detection on one timeframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PatternFrameEvidence {
    /// Confirmed patterns and their measured geometry.
    pub matches: Vec<PatternMatch>,
}

/// Evidence from supply/demand and support/resistance detection on one frame.
///
/// Zones retain their own geometry and are not converted into directional
/// votes: price location and mitigation matter to their interpretation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoneFrameEvidence {
    /// Resolution of this frame.
    pub timeframe: Timeframe,
    /// Coarsest frame that produced at least one zone.
    pub context_timeframe: Option<Timeframe>,
    /// Count of this frame's zones that overlap any zone on the context frame.
    pub zones_overlapping_context: usize,
    /// Structure-breaking impulse origins.
    pub order_blocks: Vec<Region>,
    /// Repeated swing clusters.
    pub support_resistance: Vec<SrZone>,
}

/// Evidence from candle-derived liquidity pools and observed sweeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiquidityFrameEvidence {
    /// Detected swing and equal-high/low pools.
    pub levels: Vec<LiquidityLevel>,
    /// Nearest pool above the latest close.
    pub nearest_above: Option<LiquidityLevel>,
    /// Nearest pool below the latest close.
    pub nearest_below: Option<LiquidityLevel>,
    /// Swept sell-side liquidity reclaimed above the level.
    pub long_reclaim_level: Option<f64>,
    /// Swept buy-side liquidity reclaimed below the level.
    pub short_reclaim_level: Option<f64>,
}

/// Evidence from real-trade footprint analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderFlowFrameEvidence {
    /// Number of real trades included; `None` when the trade query failed.
    pub trade_count: Option<usize>,
    /// Net aggressor-signed quantity. Never estimated from candle OHLCV.
    pub net_delta: Option<f64>,
    /// Count of detected buy-side footprint imbalances.
    pub buy_imbalances: usize,
    /// Count of detected sell-side footprint imbalances.
    pub sell_imbalances: usize,
    /// Latest detected absorption events.
    pub recent_absorption: Vec<AbsorptionEvent>,
    /// Explanation when footprint data could not be calculated.
    pub unavailable_reason: Option<String>,
}

/// Reconciled pattern, zone, liquidity, and order-flow evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopDownSpecialistReport {
    /// Confirmed swing-pattern analysis across the timeframe ladder.
    pub patterns: TopDownSignal<PatternFrameEvidence>,
    /// Non-directional zone geometry, one entry per timeframe.
    pub zones: Vec<ZoneFrameEvidence>,
    /// Liquidity pools and deterministic reclaim evidence.
    pub liquidity: TopDownSignal<LiquidityFrameEvidence>,
    /// Real-trade order-flow evidence; unavailable frames remain explicit.
    pub order_flow: TopDownSignal<OrderFlowFrameEvidence>,
    /// Summary of specialist coverage and conflicts.
    pub summary: String,
}

impl TopDownSpecialistReport {
    /// Whether any specialist has conflicting directional evidence.
    #[must_use]
    pub fn has_directional_conflict(&self) -> bool {
        [
            self.patterns.status,
            self.liquidity.status,
            self.order_flow.status,
        ]
        .contains(&SpecialistStatus::Mixed)
    }
}

/// Analyze each specialist on the same completed timeframe ladder.
///
/// Pattern, liquidity, and zone calculations use candles. Footprint-level
/// order-flow requires real trade ticks and is explicitly unavailable when
/// those ticks are absent.
#[must_use]
pub fn analyze_top_down_specialists(
    inputs: &[SpecialistFrameInput<'_>],
    config: SpecialistAnalysisConfig,
) -> TopDownSpecialistReport {
    let mut inputs: Vec<_> = inputs.iter().collect();
    inputs.sort_by_key(|input| std::cmp::Reverse(input.timeframe.nanos()));

    let mut patterns = Vec::with_capacity(inputs.len());
    let mut zones = Vec::with_capacity(inputs.len());
    let mut liquidity = Vec::with_capacity(inputs.len());
    let mut order_flow = Vec::with_capacity(inputs.len());

    for input in inputs {
        let structure = detect_market_structure(input.candles, config.structure);
        let mut matches =
            detect_patterns(input.candles, &structure, None, &PatternConfig::default());
        matches.retain(|pattern| pattern.confidence >= 0.5);
        let (pattern_status, pattern_direction) = pattern_direction(&matches);
        patterns.push((
            input.timeframe,
            pattern_status,
            pattern_direction,
            PatternFrameEvidence { matches },
        ));

        let order_blocks = detect_zones(input.candles, ZoneConfig::default());
        let last_close = input.candles.last().map_or(0.0, |candle| candle.close);
        let support_resistance = detect_sr_zones(&structure, last_close, SrZoneConfig::default());
        zones.push(ZoneFrameEvidence {
            timeframe: input.timeframe,
            context_timeframe: None,
            zones_overlapping_context: 0,
            order_blocks,
            support_resistance,
        });

        let levels = detect_liquidity_levels_with(input.candles, config.liquidity);
        let (liquidity_status, liquidity_direction, evidence) =
            liquidity_evidence(input.candles, levels);
        liquidity.push((
            input.timeframe,
            liquidity_status,
            liquidity_direction,
            evidence,
        ));

        let (flow_status, flow_direction, flow_evidence) = order_flow_evidence(input, config);
        order_flow.push((input.timeframe, flow_status, flow_direction, flow_evidence));
    }

    let patterns = reconcile(patterns);
    add_zone_context(&mut zones);
    let liquidity = reconcile(liquidity);
    let order_flow = reconcile(order_flow);
    let summary = specialist_summary(&patterns, &liquidity, &order_flow, zones.len());

    TopDownSpecialistReport {
        patterns,
        zones,
        liquidity,
        order_flow,
        summary,
    }
}

fn add_zone_context(zones: &mut [ZoneFrameEvidence]) {
    let bands = |frame: &ZoneFrameEvidence| {
        frame
            .order_blocks
            .iter()
            .map(|zone| (zone.price_low, zone.price_high))
            .chain(
                frame
                    .support_resistance
                    .iter()
                    .map(|zone| (zone.bottom, zone.top)),
            )
            .collect::<Vec<_>>()
    };
    let Some(anchor_index) = zones.iter().position(|frame| !bands(frame).is_empty()) else {
        return;
    };
    let anchor_timeframe = zones[anchor_index].timeframe;
    let anchor_bands = bands(&zones[anchor_index]);

    for (index, frame) in zones.iter_mut().enumerate() {
        if index < anchor_index {
            continue;
        }
        frame.context_timeframe = Some(anchor_timeframe);
        if index == anchor_index {
            continue;
        }
        frame.zones_overlapping_context = bands(frame)
            .iter()
            .filter(|(bottom, top)| {
                anchor_bands
                    .iter()
                    .any(|(higher_bottom, higher_top)| bottom <= higher_top && top >= higher_bottom)
            })
            .count();
    }
}

fn pattern_direction(matches: &[PatternMatch]) -> (SpecialistStatus, Option<Direction>) {
    let bullish = matches
        .iter()
        .any(|pattern| pattern.direction == PatternDirection::Bullish);
    let bearish = matches
        .iter()
        .any(|pattern| pattern.direction == PatternDirection::Bearish);
    match (bullish, bearish) {
        (true, true) => (SpecialistStatus::Mixed, None),
        (true, false) => (SpecialistStatus::Directional, Some(Direction::Bullish)),
        (false, true) => (SpecialistStatus::Directional, Some(Direction::Bearish)),
        (false, false) => (SpecialistStatus::Neutral, None),
    }
}

fn liquidity_evidence(
    candles: &[Candle],
    levels: Vec<LiquidityLevel>,
) -> (SpecialistStatus, Option<Direction>, LiquidityFrameEvidence) {
    let price = candles.last().map_or(0.0, |candle| candle.close);
    let nearest_above = levels
        .iter()
        .filter(|level| level.price > price)
        .min_by(|left, right| left.price.total_cmp(&right.price))
        .copied();
    let nearest_below = levels
        .iter()
        .filter(|level| level.price < price)
        .max_by(|left, right| left.price.total_cmp(&right.price))
        .copied();
    let long_reclaim_level = levels
        .iter()
        .filter(|level| level.kind.is_below() && level.swept && level.price < price)
        .map(|level| level.price)
        .reduce(f64::max);
    let short_reclaim_level = levels
        .iter()
        .filter(|level| level.kind.is_above() && level.swept && level.price > price)
        .map(|level| level.price)
        .reduce(f64::min);
    let direction = match (long_reclaim_level, short_reclaim_level) {
        (Some(_), Some(_)) => None,
        (Some(_), None) => Some(Direction::Bullish),
        (None, Some(_)) => Some(Direction::Bearish),
        (None, None) => None,
    };
    let status = match (long_reclaim_level, short_reclaim_level) {
        (Some(_), Some(_)) => SpecialistStatus::Mixed,
        (Some(_), None) | (None, Some(_)) => SpecialistStatus::Directional,
        (None, None) if candles.is_empty() => SpecialistStatus::InsufficientData,
        (None, None) => SpecialistStatus::Neutral,
    };
    (
        status,
        direction,
        LiquidityFrameEvidence {
            levels,
            nearest_above,
            nearest_below,
            long_reclaim_level,
            short_reclaim_level,
        },
    )
}

fn order_flow_evidence(
    input: &SpecialistFrameInput<'_>,
    config: SpecialistAnalysisConfig,
) -> (SpecialistStatus, Option<Direction>, OrderFlowFrameEvidence) {
    let Some(trades) = input.trades.filter(|trades| !trades.is_empty()) else {
        let unavailable_reason = input
            .trade_error
            .map(str::to_owned)
            .or_else(|| Some("no trade ticks are available for this timeframe".into()));
        return (
            SpecialistStatus::InsufficientData,
            None,
            OrderFlowFrameEvidence {
                trade_count: input.trades.map(<[Trade]>::len),
                net_delta: None,
                buy_imbalances: 0,
                sell_imbalances: 0,
                recent_absorption: Vec::new(),
                unavailable_reason,
            },
        );
    };

    let footprints = build_footprints(input.candles, trades, config.bucket_size);
    let net_delta: f64 = footprints.iter().map(|footprint| footprint.delta()).sum();
    let mut buy_imbalances = 0;
    let mut sell_imbalances = 0;
    for footprint in &footprints {
        for event in detect_imbalances_with(footprint, &config.imbalance) {
            match event.side {
                Side::Buy => buy_imbalances += 1,
                Side::Sell => sell_imbalances += 1,
            }
        }
    }
    let mut recent_absorption = detect_absorption(&footprints, config.absorption);
    if recent_absorption.len() > 8 {
        recent_absorption.drain(..recent_absorption.len() - 8);
    }
    let direction = if net_delta > 0.0 {
        Some(Direction::Bullish)
    } else if net_delta < 0.0 {
        Some(Direction::Bearish)
    } else {
        None
    };
    (
        direction.map_or(SpecialistStatus::Neutral, |_| SpecialistStatus::Directional),
        direction,
        OrderFlowFrameEvidence {
            trade_count: Some(trades.len()),
            net_delta: Some(net_delta),
            buy_imbalances,
            sell_imbalances,
            recent_absorption,
            unavailable_reason: None,
        },
    )
}

fn reconcile<E>(
    readings: Vec<(Timeframe, SpecialistStatus, Option<Direction>, E)>,
) -> TopDownSignal<E> {
    let anchor_index = readings.iter().position(|(_, status, direction, _)| {
        *status == SpecialistStatus::Directional
            && direction.is_some_and(|direction| direction != Direction::Neutral)
    });
    let anchor_direction = anchor_index.and_then(|index| readings[index].2);
    let context_timeframe = anchor_index.map(|index| readings[index].0);
    let mut conflicting_timeframes = Vec::new();
    let frames = readings
        .into_iter()
        .enumerate()
        .map(|(index, (timeframe, status, direction, evidence))| {
            let relation = match (anchor_index, anchor_direction, status, direction) {
                (_, _, SpecialistStatus::InsufficientData, _) => {
                    SpecialistFrameRelation::Unavailable
                }
                (_, _, SpecialistStatus::Mixed, _) => {
                    conflicting_timeframes.push(timeframe);
                    SpecialistFrameRelation::Conflicts
                }
                (_, _, SpecialistStatus::Neutral, _) => SpecialistFrameRelation::Neutral,
                (Some(anchor), Some(_), SpecialistStatus::Directional, Some(_))
                    if anchor == index =>
                {
                    SpecialistFrameRelation::ContextAnchor
                }
                (Some(_), Some(anchor), SpecialistStatus::Directional, Some(current))
                    if anchor == current =>
                {
                    SpecialistFrameRelation::Aligns
                }
                (Some(_), Some(_), SpecialistStatus::Directional, Some(_)) => {
                    conflicting_timeframes.push(timeframe);
                    SpecialistFrameRelation::Conflicts
                }
                _ => SpecialistFrameRelation::Neutral,
            };
            SpecialistFrame {
                timeframe,
                status,
                direction,
                relation,
                evidence,
            }
        })
        .collect::<Vec<_>>();
    let has_mixed_frame = frames
        .iter()
        .any(|frame| frame.status == SpecialistStatus::Mixed);
    let status = if has_mixed_frame || !conflicting_timeframes.is_empty() {
        SpecialistStatus::Mixed
    } else if anchor_direction.is_some() {
        SpecialistStatus::Directional
    } else if frames
        .iter()
        .any(|frame| frame.status == SpecialistStatus::Neutral)
    {
        SpecialistStatus::Neutral
    } else {
        SpecialistStatus::InsufficientData
    };
    let direction = if status == SpecialistStatus::Directional {
        anchor_direction
    } else {
        None
    };
    TopDownSignal {
        status,
        direction,
        context_timeframe,
        conflicting_timeframes,
        frames,
    }
}

fn specialist_summary(
    patterns: &TopDownSignal<PatternFrameEvidence>,
    liquidity: &TopDownSignal<LiquidityFrameEvidence>,
    order_flow: &TopDownSignal<OrderFlowFrameEvidence>,
    zone_frames: usize,
) -> String {
    format!(
        "Patterns: {:?}; liquidity: {:?}; order flow: {:?}; zone geometry analyzed on {zone_frames} frames. Order-flow direction uses real signed trade volume only; unlike specialist findings are not averaged.",
        patterns.status, liquidity.status, order_flow.status
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::NS_PER_SEC;

    fn candle(
        timeframe: Timeframe,
        open_time: i64,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
    ) -> Candle {
        Candle {
            symbol: "TEST".into(),
            timeframe,
            open_time,
            open,
            high,
            low,
            close,
            volume: 10.0,
            buy_volume: 6.0,
            sell_volume: 4.0,
        }
    }

    fn input<'a>(
        timeframe: Timeframe,
        candles: &'a [Candle],
        trades: Option<&'a [Trade]>,
    ) -> SpecialistFrameInput<'a> {
        SpecialistFrameInput {
            timeframe,
            candles,
            trades,
            trade_error: None,
        }
    }

    #[test]
    fn report_orders_frames_coarse_to_fine_and_keeps_candle_specialists_available() {
        let fine = vec![
            candle(Timeframe::M5, 0, 100.0, 102.0, 99.0, 101.0),
            candle(
                Timeframe::M5,
                5 * 60 * NS_PER_SEC,
                101.0,
                104.0,
                100.0,
                103.0,
            ),
        ];
        let coarse = vec![
            candle(Timeframe::H1, 0, 100.0, 102.0, 99.0, 101.0),
            candle(
                Timeframe::H1,
                60 * 60 * NS_PER_SEC,
                101.0,
                104.0,
                100.0,
                103.0,
            ),
        ];
        let report = analyze_top_down_specialists(
            &[
                input(Timeframe::M5, &fine, None),
                input(Timeframe::H1, &coarse, None),
            ],
            SpecialistAnalysisConfig::default(),
        );
        assert_eq!(report.patterns.frames[0].timeframe, Timeframe::H1);
        assert_eq!(report.zones[0].timeframe, Timeframe::H1);
        assert_eq!(
            report.order_flow.frames[0].status,
            SpecialistStatus::InsufficientData
        );
        assert_eq!(
            report.zones[1].context_timeframe, None,
            "no detected coarse zone means lower zones have no zone context"
        );
        assert!(report.order_flow.frames[0]
            .evidence
            .unavailable_reason
            .as_deref()
            .unwrap()
            .contains("no trade ticks"));
    }

    #[test]
    fn order_flow_direction_uses_trade_aggressor_side_not_candle_estimates() {
        let mut candle = candle(Timeframe::M5, 0, 100.0, 102.0, 99.0, 101.0);
        candle.buy_volume = 1.0;
        candle.sell_volume = 9.0;
        let trades = vec![
            Trade {
                symbol: "TEST".into(),
                trade_id: 1,
                price: 100.0,
                quantity: 3.0,
                is_buyer_maker: false,
                timestamp: 1,
            },
            Trade {
                symbol: "TEST".into(),
                trade_id: 2,
                price: 101.0,
                quantity: 1.0,
                is_buyer_maker: true,
                timestamp: 2,
            },
        ];
        let report = analyze_top_down_specialists(
            &[input(Timeframe::M5, &[candle], Some(&trades))],
            SpecialistAnalysisConfig {
                bucket_size: 1.0,
                ..SpecialistAnalysisConfig::default()
            },
        );
        assert_eq!(report.order_flow.direction, Some(Direction::Bullish));
        assert_eq!(report.order_flow.frames[0].evidence.trade_count, Some(2));
        assert_eq!(report.order_flow.frames[0].evidence.net_delta, Some(2.0));
    }

    #[test]
    fn contradictory_reclaims_are_mixed_and_no_reclaim_is_not_a_signal() {
        let levels = vec![
            LiquidityLevel {
                price: 90.0,
                kind: crate::liquidity::LiquidityKind::EqualLows,
                touches: 2,
                swept: true,
                formed_at: 1,
                last_index: 1,
            },
            LiquidityLevel {
                price: 110.0,
                kind: crate::liquidity::LiquidityKind::EqualHighs,
                touches: 2,
                swept: true,
                formed_at: 2,
                last_index: 2,
            },
        ];
        let (status, direction, evidence) = liquidity_evidence(
            &[candle(Timeframe::M5, 0, 99.0, 101.0, 98.0, 100.0)],
            levels,
        );
        assert_eq!(status, SpecialistStatus::Mixed);
        assert_eq!(direction, None);
        assert_eq!(evidence.long_reclaim_level, Some(90.0));
        assert_eq!(evidence.short_reclaim_level, Some(110.0));
    }

    #[test]
    fn unavailable_orderflow_never_fabricates_footprints_from_candles() {
        let candles = [candle(Timeframe::M5, 0, 100.0, 102.0, 99.0, 101.0)];
        let mut frame = input(Timeframe::M5, &candles, None);
        frame.trade_error = Some("trade store offline");
        let report = analyze_top_down_specialists(&[frame], SpecialistAnalysisConfig::default());
        assert_eq!(report.order_flow.direction, None);
        assert_eq!(
            report.order_flow.frames[0]
                .evidence
                .unavailable_reason
                .as_deref(),
            Some("trade store offline")
        );
    }

    #[test]
    fn pattern_status_preserves_opposite_and_neutral_shapes() {
        let pattern = PatternMatch {
            kind: crate::patterns::PatternKind::DoubleBottom,
            direction: PatternDirection::Bullish,
            confidence: 0.8,
            anchors: vec![],
            entry_level: 1.0,
            target: 2.0,
            invalidation: 0.5,
            summary: "test".into(),
        };
        assert_eq!(
            pattern_direction(&[pattern.clone()]),
            (SpecialistStatus::Directional, Some(Direction::Bullish))
        );
        let mut opposite = pattern;
        opposite.direction = PatternDirection::Bearish;
        let mut neutral = opposite.clone();
        neutral.direction = PatternDirection::Neutral;
        assert_eq!(
            pattern_direction(&[opposite, neutral]),
            (SpecialistStatus::Directional, Some(Direction::Bearish))
        );
    }

    #[test]
    fn lower_specialist_direction_conflicting_with_coarse_context_is_reported() {
        let report = reconcile(vec![
            (
                Timeframe::H1,
                SpecialistStatus::Directional,
                Some(Direction::Bullish),
                (),
            ),
            (
                Timeframe::M5,
                SpecialistStatus::Directional,
                Some(Direction::Bearish),
                (),
            ),
        ]);
        assert_eq!(report.status, SpecialistStatus::Mixed);
        assert_eq!(report.direction, None);
        assert_eq!(report.context_timeframe, Some(Timeframe::H1));
        assert_eq!(report.conflicting_timeframes, vec![Timeframe::M5]);
        assert_eq!(
            report.frames[1].relation,
            SpecialistFrameRelation::Conflicts
        );
    }

    #[test]
    fn lower_zone_bands_report_overlap_with_coarse_context_without_voting_direction() {
        let region = Region {
            side: Side::Buy,
            name: "demand".into(),
            price_low: 98.0,
            price_high: 100.0,
            formed_at: 0,
            from: 0,
            to: 1,
            mitigated: 0.0,
            mitigated_at: None,
            origin: crate::regions::RegionOrigin::Pattern,
        };
        let mut zones = vec![
            ZoneFrameEvidence {
                timeframe: Timeframe::H1,
                context_timeframe: None,
                zones_overlapping_context: 0,
                order_blocks: vec![region.clone()],
                support_resistance: Vec::new(),
            },
            ZoneFrameEvidence {
                timeframe: Timeframe::M5,
                context_timeframe: None,
                zones_overlapping_context: 0,
                order_blocks: vec![region],
                support_resistance: Vec::new(),
            },
        ];
        add_zone_context(&mut zones);
        assert_eq!(zones[0].context_timeframe, Some(Timeframe::H1));
        assert_eq!(zones[1].context_timeframe, Some(Timeframe::H1));
        assert_eq!(zones[1].zones_overlapping_context, 1);
    }
}
