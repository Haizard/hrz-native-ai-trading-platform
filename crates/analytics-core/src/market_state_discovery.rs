//! Deterministic market-state, auction, session, and price-zone research.
//!
//! State labels are evidence summaries derived from completed candles. They
//! do not identify institutional intent, establish manipulation, or produce
//! calibrated probabilities. Session windows use UTC and can be overridden by
//! callers; daylight-saving and venue calendars are not inferred here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::market_structure::{find_swings, SwingKind};
use crate::multiscale::{MultiTimeframeObservation, TimeframeObservation};
use crate::sessions::{minute_of_day, session_of, SessionKind, SessionWindow, NS_PER_DAY};
use crate::types::{Candle, Timeframe};

const MAX_FRAME_BARS: usize = 512;
const DEFAULT_LOOKBACK: usize = 32;
const RECENT_WINDOW: usize = 8;
const PRIOR_RANGE_BARS: usize = 20;
const MAX_REPORTED_ZONES: usize = 12;

/// Fixed bounds and UTC session windows for state discovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketStateDiscoveryConfig {
    /// Maximum trailing completed candles per timeframe.
    pub max_bars: usize,
    /// Trailing bars used by the state taxonomy and transition sequence.
    pub lookback: usize,
    /// Confirmed swing lookback used to expose structural price zones.
    pub swing_lookback: usize,
    /// UTC session windows. Supply instrument-specific windows when available.
    pub session_windows: Vec<SessionWindow>,
}

impl Default for MarketStateDiscoveryConfig {
    fn default() -> Self {
        Self {
            max_bars: MAX_FRAME_BARS,
            lookback: DEFAULT_LOOKBACK,
            swing_lookback: 3,
            session_windows: SessionWindow::defaults().to_vec(),
        }
    }
}

/// Research state vocabulary; phase labels ending in `Like` are explicitly
/// candle-derived analogies, not claims about participant intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketStateKind {
    /// A constrained range after a decline with accumulation-like proxies.
    AccumulationLike,
    /// A constrained range after an advance with distribution-like proxies.
    DistributionLike,
    /// Directional range and return expansion to the upside.
    BullishExpansion,
    /// Directional range and return expansion to the downside.
    BearishExpansion,
    /// Contracting recent volatility and range.
    Compression,
    /// Choppy movement with low directional efficiency.
    Rotational,
    /// Relatively balanced movement without a strong directional displacement.
    Balanced,
    /// Mixed evidence that does not meet a more specific fixed rule.
    Transition,
    /// Insufficient or invalid completed-candle history.
    Indeterminate,
}

impl MarketStateKind {
    fn direction(self) -> Option<bool> {
        match self {
            Self::BullishExpansion | Self::AccumulationLike => Some(true),
            Self::BearishExpansion | Self::DistributionLike => Some(false),
            _ => None,
        }
    }
}

/// A state classification and the measurable features that supported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateAssessment {
    /// Current descriptive state.
    pub state: MarketStateKind,
    /// Fixed-rule fit score, not a probability or calibrated confidence.
    pub heuristic_score: f64,
    /// Finite measurements from the trailing completed-candle window.
    pub metrics: StateMetrics,
    /// Human-readable rule evidence and data limitations.
    pub evidence: Vec<String>,
}

/// Price and return features used by the fixed state taxonomy.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateMetrics {
    /// Completed candles in the analyzed trailing window.
    pub candles: usize,
    /// Absolute close-to-close return divided by total absolute return.
    pub directional_efficiency: Option<f64>,
    /// Mean absolute recent return divided by the preceding-window value.
    pub recent_to_prior_volatility: Option<f64>,
    /// Recent high-low range divided by preceding-window range.
    pub recent_to_prior_range: Option<f64>,
    /// Recent log return from the first to last close.
    pub recent_log_return: Option<f64>,
    /// Recent closing price's location within the recent high-low range.
    pub range_position: Option<f64>,
    /// Candle buy/sell-volume imbalance; provider fidelity is not inferred.
    pub candle_volume_imbalance: Option<f64>,
    /// Fraction of recent return pairs that changed sign.
    pub return_sign_change_rate: Option<f64>,
}

/// Relation between the current state and its nearest coarser timeframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HierarchicalStateRelation {
    /// Both frames have the same state label.
    SameState,
    /// A child expansion points against a directional parent state.
    CountertrendMovement,
    /// The child is testing a higher-frame accumulation-like phase.
    DownsideTestInAccumulationContext,
    /// The child is testing a higher-frame distribution-like phase.
    UpsideTestInDistributionContext,
    /// Different state labels without a direct directional contradiction.
    NestedDifferentPhases,
}

/// Higher-timeframe context attached to one lower-frame state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HigherStateContext {
    /// Nearest coarser timeframe.
    pub timeframe: Timeframe,
    /// Coarser frame's current descriptive state.
    pub state: MarketStateKind,
    /// Relationship of the child state to its parent.
    pub relation: HierarchicalStateRelation,
}

/// Source of a detected price zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceZoneSource {
    /// High or low from the previous observed UTC day bucket.
    PreviousObservedDay,
    /// High or low from the previous observed Monday-based UTC week bucket.
    PreviousObservedWeek,
    /// High or low of a configured session window.
    SessionRange,
    /// Latest confirmed swing high or low.
    ConfirmedSwing,
    /// High or low of the recent rolling range.
    RecentRange,
}

/// Position of the latest close relative to a discovered price zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneRelation {
    /// Current close is below the zone.
    Below,
    /// Current close is within the zone's inclusive bounds.
    Inside,
    /// Current close is above the zone.
    Above,
}

/// A bounded price region or a single structural level, with current context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredPriceZone {
    /// Descriptive source of the zone.
    pub source: PriceZoneSource,
    /// Human-readable name, such as `previous_observed_day_high`.
    pub label: String,
    /// Lower edge; equals `high` for a single-price level.
    pub low: f64,
    /// Upper edge; equals `low` for a single-price level.
    pub high: f64,
    /// Current close's position relative to the zone.
    pub relation: ZoneRelation,
    /// Distance from the zone to current close, as a fraction of price.
    pub distance_fraction: f64,
}

/// A configured session's observed range and candle-derived aggregates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Configured session category.
    pub session: SessionKind,
    /// UTC day on which the session window began; midnight-wrapping sessions
    /// after midnight are attributed to the previous day.
    pub session_day: i64,
    /// Candles assigned by their open timestamp.
    pub candles: usize,
    /// First observed open.
    pub open: f64,
    /// Last observed close.
    pub close: f64,
    /// Highest high.
    pub high: f64,
    /// Lowest low.
    pub low: f64,
    /// Sum of candle volume; source fidelity is not inferred.
    pub volume: f64,
    /// Sum of candle buy volume minus sell volume.
    pub candle_delta: f64,
    /// Candle-derived typical-price VWAP, if volume is positive.
    pub candle_vwap: Option<f64>,
}

/// How a session's observed range related to the preceding session's range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRangeBehavior {
    /// Current range is wholly inside the prior session range.
    InsidePriorRange,
    /// Current range extended above the prior high only.
    ExtendedAbove,
    /// Price traded above the prior high and closed back within its range.
    RejectedAbove,
    /// Current range extended below the prior low only.
    ExtendedBelow,
    /// Price traded below the prior low and closed back within its range.
    RejectedBelow,
    /// Current range extended beyond both prior boundaries.
    ExtendedBothSides,
    /// No earlier session range was available for comparison.
    NoComparablePriorSession,
}

/// A measured interaction between consecutive configured sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInteraction {
    /// Current/observed session.
    pub current_session: SessionKind,
    /// Prior session whose range was compared.
    pub prior_session: Option<SessionKind>,
    /// UTC day assigned to the current session.
    pub session_day: i64,
    /// Observed behavior relative to the prior range.
    pub behavior: SessionRangeBehavior,
    /// Compared prior range when available.
    pub prior_high: Option<f64>,
    /// Compared prior range when available.
    pub prior_low: Option<f64>,
    /// Evidence limitation.
    pub limitation: String,
}

/// Candle-derived liquidity/auction behavior; no participant intent is
/// inferred from these patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuctionBehaviorKind {
    /// Candle traded above a recent high and closed back below that boundary.
    SuspectedHighSweep,
    /// Candle traded below a recent low and closed back above that boundary.
    SuspectedLowSweep,
    /// Upside breakout lacked the configured follow-through.
    FailedUpsideBreakout,
    /// Downside breakout lacked the configured follow-through.
    FailedDownsideBreakout,
    /// Closes remained above a recent range boundary.
    UpsideAcceptance,
    /// Closes remained below a recent range boundary.
    DownsideAcceptance,
    /// Candle-derived range/return displacement was unusually large upward.
    UnusuallyLargeUpsideDisplacement,
    /// Candle-derived range/return displacement was unusually large downward.
    UnusuallyLargeDownsideDisplacement,
}

/// One observed interaction with a rolling price boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuctionBehavior {
    /// Type of observed price behavior.
    pub kind: AuctionBehaviorKind,
    /// Candle open timestamp associated with the latest confirming observation.
    pub timestamp: i64,
    /// Boundary or close price relevant to the behavior.
    pub level: f64,
    /// Supporting condition, without intent attribution.
    pub evidence: String,
}

/// A historically observed transition from the current state to another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoricalTransition {
    /// State observed before the transition.
    pub from: MarketStateKind,
    /// State observed after the transition.
    pub to: MarketStateKind,
    /// Number of transitions with these labels in the analyzed history.
    pub observations: usize,
    /// Fraction of observed transitions from `from` to any state that had this
    /// destination; descriptive frequency, not a calibrated probability.
    pub historical_share: f64,
}

/// Chronological holdout comparison of transition grammar against persistence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionValidation {
    /// Transition pairs used to construct the fixed empirical lookup table.
    pub training_transitions: usize,
    /// Later transitions considered for evaluation.
    pub holdout_transitions: usize,
    /// Holdout transitions for which training history had a supported source.
    pub scored_transitions: usize,
    /// Share of supported holdout transitions correctly predicted by the most
    /// frequent training successor; absent when no predictions can be scored.
    pub transition_accuracy: Option<f64>,
    /// Persistence baseline accuracy on the same supported transitions.
    pub persistence_accuracy: Option<f64>,
    /// Explicit validation limitation.
    pub limitation: String,
}

/// State and auction analysis for one timeframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketStateFrameReport {
    /// Resolution analyzed.
    pub timeframe: Timeframe,
    /// Current fixed-rule state assessment.
    pub assessment: StateAssessment,
    /// Nearest coarser frame context, when one exists.
    pub higher_timeframe_context: Option<HigherStateContext>,
    /// Session containing the newest completed candle, if configured.
    pub current_session: Option<SessionKind>,
    /// Recent and active session ranges.
    pub sessions: Vec<SessionSummary>,
    /// Comparisons of observed session ranges.
    pub session_interactions: Vec<SessionInteraction>,
    /// Price levels and regions derived from observed bars.
    pub price_zones: Vec<DiscoveredPriceZone>,
    /// Recent auction/liquidity behaviors.
    pub auction_behaviors: Vec<AuctionBehavior>,
    /// Last observed state labels, newest last.
    pub recent_state_sequence: Vec<MarketStateKind>,
    /// Most recent state change in the fixed-label sequence.
    pub previous_state: Option<MarketStateKind>,
    /// Empirical transitions from the current state in the observed history.
    pub historical_next_state_patterns: Vec<HistoricalTransition>,
    /// Chronological transition-grammar validation.
    pub transition_validation: TransitionValidation,
}

/// Top-down Market State Discovery Engine report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MarketStateDiscoveryReport {
    /// Instrument analyzed.
    pub instrument_id: String,
    /// Decision timestamp in Unix nanoseconds UTC.
    pub decision_timestamp: i64,
    /// Reports ordered coarsest to finest, matching the observation.
    pub frames: Vec<MarketStateFrameReport>,
    /// Data and inference boundaries applying to this report.
    pub limitations: Vec<String>,
}

/// Analyze state evolution, configured sessions, and price-zone behavior.
///
/// The classifier is fixed and candle-based; its empirical transition table
/// is a descriptive historical frequency with a chronological holdout, not a
/// trained machine-learning model or a trade signal.
#[must_use]
pub fn discover_market_states(
    observation: &MultiTimeframeObservation,
    config: &MarketStateDiscoveryConfig,
) -> MarketStateDiscoveryReport {
    let max_bars = config.max_bars.clamp(DEFAULT_LOOKBACK, MAX_FRAME_BARS);
    let lookback = config.lookback.clamp(16, 128).min(max_bars);
    let swing_lookback = config.swing_lookback.clamp(1, 12);
    let mut frames: Vec<MarketStateFrameReport> = Vec::with_capacity(observation.frames.len());

    for (index, frame) in observation.frames.iter().enumerate() {
        let candles = clean_completed(frame, max_bars);
        let sequence = state_sequence(&candles, lookback);
        let assessment = assess_state(&candles, lookback);
        let higher_timeframe_context = if index == 0 {
            None
        } else {
            let parent = &frames[index - 1];
            Some(HigherStateContext {
                timeframe: parent.timeframe,
                state: parent.assessment.state,
                relation: hierarchy_relation(parent.assessment.state, assessment.state),
            })
        };
        let sessions = session_summaries(&candles, &config.session_windows);
        let current_session = candles
            .last()
            .and_then(|candle| session_of(candle.open_time, &config.session_windows));
        let session_interactions = session_interactions(&sessions);
        let price_zones = discover_price_zones(&candles, &sessions, swing_lookback);
        let auction_behaviors = detect_auction_behaviors(&candles);
        let (previous_state, historical_next_state_patterns, transition_validation) =
            transition_analysis(&sequence);

        frames.push(MarketStateFrameReport {
            timeframe: frame.timeframe,
            assessment,
            higher_timeframe_context,
            current_session,
            sessions,
            session_interactions,
            price_zones,
            auction_behaviors,
            recent_state_sequence: sequence
                .iter()
                .rev()
                .take(16)
                .map(|(_, state)| *state)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
            previous_state,
            historical_next_state_patterns,
            transition_validation,
        });
    }

    MarketStateDiscoveryReport {
        instrument_id: observation.instrument_id.clone(),
        decision_timestamp: observation.decision_timestamp,
        frames,
        limitations: vec![
            "accumulation-like and distribution-like are fixed-rule OHLCV analogies, not evidence of institutional intent".to_string(),
            "session windows use configured UTC minutes; daylight-saving, exchange holidays, and instrument-specific calendars are not inferred".to_string(),
            "candle volume imbalance and candle VWAP depend on upstream volume attribution and are not trade-tick proof".to_string(),
            "sweeps, failed breakouts, rejection, and displacement are price-pattern observations, not proof of manipulation or forecasts".to_string(),
            "transition shares and holdout accuracies are descriptive estimates, not calibrated transition probabilities or evidence of trading edge".to_string(),
        ],
    }
}

fn clean_completed(frame: &TimeframeObservation, max_bars: usize) -> Vec<Candle> {
    let mut candles = frame
        .completed()
        .iter()
        .filter(|candle| {
            candle.open_time >= 0
                && candle.close.is_finite()
                && candle.close > 0.0
                && candle.high.is_finite()
                && candle.low.is_finite()
                && candle.high >= candle.low
                && candle.high >= candle.close
                && candle.low <= candle.close
        })
        .cloned()
        .collect::<Vec<_>>();
    candles.sort_by_key(|candle| candle.open_time);
    candles.dedup_by_key(|candle| candle.open_time);
    if candles.len() > max_bars {
        candles.drain(..candles.len() - max_bars);
    }
    candles
}

fn mean_absolute_return(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().map(|value| value.abs()).sum::<f64>() / values.len() as f64
}

fn returns(candles: &[Candle]) -> Vec<f64> {
    candles
        .windows(2)
        .filter_map(|pair| {
            if pair[0].close <= 0.0
                || pair[1].close <= 0.0
                || !pair[0].close.is_finite()
                || !pair[1].close.is_finite()
            {
                return None;
            }
            let value = (pair[1].close / pair[0].close).ln();
            value.is_finite().then_some(value)
        })
        .collect()
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

fn standard_deviation(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let average = mean(values);
    (values
        .iter()
        .map(|value| (value - average).powi(2))
        .sum::<f64>()
        / (values.len() - 1) as f64)
        .sqrt()
}

fn assess_state(candles: &[Candle], lookback: usize) -> StateAssessment {
    let empty_metrics = StateMetrics {
        candles: candles.len(),
        ..StateMetrics::default()
    };
    if candles.len() < lookback || lookback < RECENT_WINDOW * 2 {
        return StateAssessment {
            state: MarketStateKind::Indeterminate,
            heuristic_score: 0.0,
            metrics: empty_metrics,
            evidence: vec![format!(
                "requires at least {lookback} valid completed candles; observed {}",
                candles.len()
            )],
        };
    }
    let window = &candles[candles.len() - lookback..];
    let recent = &window[window.len() - RECENT_WINDOW..];
    let prior = &window[..window.len() - RECENT_WINDOW];
    let recent_returns = returns(recent);
    let prior_returns = returns(prior);
    let recent_drift = recent_returns.iter().sum::<f64>();
    let recent_efficiency = {
        let total = recent_returns.iter().map(|value| value.abs()).sum::<f64>();
        (total > 0.0).then(|| (recent_drift.abs() / total).clamp(0.0, 1.0))
    };
    let recent_vol = mean_absolute_return(&recent_returns);
    let prior_vol = mean_absolute_return(&prior_returns);
    let recent_to_prior_volatility = (prior_vol > 0.0).then(|| recent_vol / prior_vol);
    let range = |bars: &[Candle]| {
        let high = bars
            .iter()
            .map(|candle| candle.high)
            .fold(f64::MIN, f64::max);
        let low = bars
            .iter()
            .map(|candle| candle.low)
            .fold(f64::MAX, f64::min);
        (high - low).max(0.0)
    };
    let recent_range = range(recent);
    let prior_range = range(prior);
    let recent_to_prior_range = (prior_range > 0.0).then(|| recent_range / prior_range);
    let last = window.last().expect("non-empty after lookback check");
    let range_position = (recent_range > 0.0).then(|| {
        ((last.close
            - recent
                .iter()
                .map(|candle| candle.low)
                .fold(f64::MAX, f64::min))
            / recent_range)
            .clamp(0.0, 1.0)
    });
    let imbalance_volume = recent
        .iter()
        .filter(|candle| {
            candle.buy_volume.is_finite()
                && candle.sell_volume.is_finite()
                && candle.buy_volume >= 0.0
                && candle.sell_volume >= 0.0
        })
        .map(|candle| (candle.buy_volume, candle.sell_volume))
        .fold((0.0, 0.0), |(buy, sell), (next_buy, next_sell)| {
            (buy + next_buy, sell + next_sell)
        });
    let candle_volume_imbalance = (imbalance_volume.0 + imbalance_volume.1 > 0.0).then(|| {
        ((imbalance_volume.0 - imbalance_volume.1) / (imbalance_volume.0 + imbalance_volume.1))
            .clamp(-1.0, 1.0)
    });
    let sign_changes = recent_returns
        .windows(2)
        .filter(|pair| pair[0] * pair[1] < 0.0)
        .count();
    let return_sign_change_rate =
        (recent_returns.len() > 1).then(|| sign_changes as f64 / (recent_returns.len() - 1) as f64);
    let prior_drift = prior_returns.iter().sum::<f64>();
    let volatility_ratio = recent_to_prior_volatility.unwrap_or(1.0);
    let range_ratio = recent_to_prior_range.unwrap_or(1.0);
    let efficiency = recent_efficiency.unwrap_or(0.0);
    let position = range_position.unwrap_or(0.5);
    let imbalance = candle_volume_imbalance.unwrap_or(0.0);

    let drift_threshold = prior_vol * (RECENT_WINDOW as f64).sqrt() * 1.4;
    let (state, score, rationale) = if recent_drift > drift_threshold
        && efficiency >= 0.58
        && volatility_ratio >= 1.05
    {
        (
            MarketStateKind::BullishExpansion,
            efficiency,
            "recent positive displacement is directional and volatility is expanding",
        )
    } else if recent_drift < -drift_threshold && efficiency >= 0.58 && volatility_ratio >= 1.05 {
        (
            MarketStateKind::BearishExpansion,
            efficiency,
            "recent negative displacement is directional and volatility is expanding",
        )
    } else if volatility_ratio <= 0.7 && range_ratio <= 0.75 && prior_drift < -prior_vol {
        if imbalance > 0.05 || position >= 0.65 {
            (
                MarketStateKind::AccumulationLike,
                (1.0 - volatility_ratio).clamp(0.0, 1.0),
                "range/volatility contracted after a decline with buyer-imbalance or upper-range-position proxy",
            )
        } else {
            (
                MarketStateKind::Compression,
                (1.0 - volatility_ratio).clamp(0.0, 1.0),
                "range and volatility contracted after a decline; no accumulation-like proxy threshold passed",
            )
        }
    } else if volatility_ratio <= 0.7 && range_ratio <= 0.75 && prior_drift > prior_vol {
        if imbalance < -0.05 || position <= 0.35 {
            (
                MarketStateKind::DistributionLike,
                (1.0 - volatility_ratio).clamp(0.0, 1.0),
                "range/volatility contracted after an advance with seller-imbalance or lower-range-position proxy",
            )
        } else {
            (
                MarketStateKind::Compression,
                (1.0 - volatility_ratio).clamp(0.0, 1.0),
                "range and volatility contracted after an advance; no distribution-like proxy threshold passed",
            )
        }
    } else if efficiency <= 0.2
        && return_sign_change_rate.unwrap_or(0.0) >= 0.55
        && volatility_ratio >= 1.15
    {
        (
            MarketStateKind::Rotational,
            (1.0 - efficiency).clamp(0.0, 1.0),
            "frequent return sign changes coincide with low directional efficiency and elevated volatility",
        )
    } else if efficiency <= 0.35 && volatility_ratio <= 1.5 {
        (
            MarketStateKind::Balanced,
            (1.0 - efficiency).clamp(0.0, 1.0),
            "directional efficiency is low without the volatility conditions for a disorderly rotation",
        )
    } else {
        (
            MarketStateKind::Transition,
            0.0,
            "mixed measurements did not satisfy a more specific fixed state rule",
        )
    };

    let mut evidence = vec![
        rationale.to_string(),
        format!("recent log return {recent_drift:.6}; directional efficiency {efficiency:.3}"),
        format!(
            "recent/prior volatility ratio {volatility_ratio:.3}; range ratio {range_ratio:.3}"
        ),
    ];
    if candle_volume_imbalance.is_some() {
        evidence.push(format!(
            "candle buy/sell volume imbalance {imbalance:.3}; source attribution is not independently verified"
        ));
    } else {
        evidence.push("candle buy/sell volume imbalance unavailable or zero".to_string());
    }

    StateAssessment {
        state,
        heuristic_score: score.clamp(0.0, 1.0),
        metrics: StateMetrics {
            candles: candles.len(),
            directional_efficiency: recent_efficiency,
            recent_to_prior_volatility,
            recent_to_prior_range,
            recent_log_return: Some(recent_drift),
            range_position,
            candle_volume_imbalance,
            return_sign_change_rate,
        },
        evidence,
    }
}

fn state_sequence(candles: &[Candle], lookback: usize) -> Vec<(i64, MarketStateKind)> {
    if candles.len() < lookback {
        return Vec::new();
    }
    let first = lookback - 1;
    (first..candles.len())
        .map(|end| {
            let start = end + 1 - lookback;
            (
                candles[end].open_time,
                assess_state(&candles[start..=end], lookback).state,
            )
        })
        .collect()
}

fn hierarchy_relation(
    parent: MarketStateKind,
    child: MarketStateKind,
) -> HierarchicalStateRelation {
    if parent == child {
        return HierarchicalStateRelation::SameState;
    }
    if parent == MarketStateKind::AccumulationLike && child == MarketStateKind::BearishExpansion {
        return HierarchicalStateRelation::DownsideTestInAccumulationContext;
    }
    if parent == MarketStateKind::DistributionLike && child == MarketStateKind::BullishExpansion {
        return HierarchicalStateRelation::UpsideTestInDistributionContext;
    }
    if parent
        .direction()
        .zip(child.direction())
        .is_some_and(|(higher, lower)| higher != lower)
    {
        return HierarchicalStateRelation::CountertrendMovement;
    }
    HierarchicalStateRelation::NestedDifferentPhases
}

fn transition_analysis(
    sequence: &[(i64, MarketStateKind)],
) -> (
    Option<MarketStateKind>,
    Vec<HistoricalTransition>,
    TransitionValidation,
) {
    let state_labels = sequence.iter().map(|(_, state)| *state).collect::<Vec<_>>();
    if state_labels.len() < 3 {
        return (
            state_labels.last().copied(),
            Vec::new(),
            TransitionValidation {
                training_transitions: 0,
                holdout_transitions: 0,
                scored_transitions: 0,
                transition_accuracy: None,
                persistence_accuracy: None,
                limitation:
                    "fewer than three state observations; transition validation is unavailable"
                        .to_string(),
            },
        );
    }
    let current = state_labels.last().copied();
    let previous = state_labels
        .iter()
        .rev()
        .skip(1)
        .find(|state| Some(**state) != current)
        .copied();
    let split = (state_labels.len() * 2 / 3).clamp(2, state_labels.len().saturating_sub(1));
    let mut training_counts = BTreeMap::<(MarketStateKind, MarketStateKind), usize>::new();
    for pair in state_labels[..split].windows(2) {
        *training_counts.entry((pair[0], pair[1])).or_default() += 1;
    }
    let training_transitions = split.saturating_sub(1);
    let holdout_transitions = state_labels.len().saturating_sub(split);
    let mut correct = 0usize;
    let mut persistence_correct = 0usize;
    let mut scored = 0usize;
    for index in split.saturating_sub(1)..state_labels.len().saturating_sub(1) {
        let current_state = state_labels[index];
        let actual_next = state_labels[index + 1];
        let prediction = MarketStateKind::ALL
            .iter()
            .filter_map(|next| {
                training_counts
                    .get(&(current_state, *next))
                    .copied()
                    .map(|count| (*next, count))
            })
            .max_by_key(|(_, count)| *count)
            .map(|(next, _)| next);
        if let Some(prediction) = prediction {
            scored += 1;
            correct += usize::from(prediction == actual_next);
            persistence_correct += usize::from(current_state == actual_next);
        }
    }
    let validation = TransitionValidation {
        training_transitions,
        holdout_transitions,
        scored_transitions: scored,
        transition_accuracy: (scored > 0).then(|| correct as f64 / scored as f64),
        persistence_accuracy: (scored > 0).then(|| persistence_correct as f64 / scored as f64),
        limitation: if scored < 10 {
            "chronological fixed-rule holdout has fewer than 10 supported transition predictions; no reliability conclusion is warranted".to_string()
        } else {
            "chronological holdout compares empirical transition lookup with state persistence; labels and thresholds remain heuristic, dependent, and uncalibrated".to_string()
        },
    };

    let Some(current) = current else {
        return (previous, Vec::new(), validation);
    };
    let mut destination_counts = BTreeMap::<MarketStateKind, usize>::new();
    for pair in state_labels.windows(2).filter(|pair| pair[0] == current) {
        *destination_counts.entry(pair[1]).or_default() += 1;
    }
    let total = destination_counts.values().sum::<usize>();
    let mut patterns = destination_counts
        .into_iter()
        .map(|(to, observations)| HistoricalTransition {
            from: current,
            to,
            observations,
            historical_share: if total > 0 {
                observations as f64 / total as f64
            } else {
                0.0
            },
        })
        .collect::<Vec<_>>();
    patterns.sort_by(|left, right| {
        right
            .observations
            .cmp(&left.observations)
            .then_with(|| left.to.cmp(&right.to))
    });
    patterns.truncate(3);
    (previous, patterns, validation)
}

impl MarketStateKind {
    const ALL: [Self; 9] = [
        Self::AccumulationLike,
        Self::DistributionLike,
        Self::BullishExpansion,
        Self::BearishExpansion,
        Self::Compression,
        Self::Rotational,
        Self::Balanced,
        Self::Transition,
        Self::Indeterminate,
    ];
}

#[derive(Debug, Clone)]
struct SessionAccumulator {
    session: SessionKind,
    session_day: i64,
    candles: usize,
    open: f64,
    close: f64,
    high: f64,
    low: f64,
    volume: f64,
    candle_delta: f64,
    price_volume: f64,
    positive_volume: bool,
}

fn session_summaries(candles: &[Candle], windows: &[SessionWindow]) -> Vec<SessionSummary> {
    let mut accumulators = Vec::<SessionAccumulator>::new();
    for candle in candles {
        let Some(session) = session_of(candle.open_time, windows) else {
            continue;
        };
        let day = candle.open_time.div_euclid(NS_PER_DAY);
        let minute = minute_of_day(candle.open_time);
        let wraps_midnight = windows
            .iter()
            .find(|window| window.is_valid() && window.kind == session && window.contains(minute))
            .is_some_and(|window| window.start > window.end);
        let session_day = if wraps_midnight
            && minute
                < windows
                    .iter()
                    .find(|window| {
                        window.is_valid() && window.kind == session && window.contains(minute)
                    })
                    .map_or(0, |window| window.end)
        {
            day.saturating_sub(1)
        } else {
            day
        };
        if let Some(current) = accumulators
            .iter_mut()
            .find(|item| item.session == session && item.session_day == session_day)
        {
            current.candles += 1;
            current.close = candle.close;
            current.high = current.high.max(candle.high);
            current.low = current.low.min(candle.low);
            if candle.volume.is_finite() && candle.volume >= 0.0 {
                current.volume += candle.volume;
                current.price_volume +=
                    ((candle.high + candle.low + candle.close) / 3.0) * candle.volume;
                current.positive_volume |= candle.volume > 0.0;
            }
            if candle.buy_volume.is_finite() && candle.sell_volume.is_finite() {
                current.candle_delta += candle.buy_volume - candle.sell_volume;
            }
        } else {
            let volume = if candle.volume.is_finite() && candle.volume >= 0.0 {
                candle.volume
            } else {
                0.0
            };
            accumulators.push(SessionAccumulator {
                session,
                session_day,
                candles: 1,
                open: candle.open,
                close: candle.close,
                high: candle.high,
                low: candle.low,
                volume,
                candle_delta: if candle.buy_volume.is_finite() && candle.sell_volume.is_finite() {
                    candle.buy_volume - candle.sell_volume
                } else {
                    0.0
                },
                price_volume: ((candle.high + candle.low + candle.close) / 3.0) * volume,
                positive_volume: volume > 0.0,
            });
        }
    }
    let mut summaries = accumulators
        .into_iter()
        .map(|session| SessionSummary {
            session: session.session,
            session_day: session.session_day,
            candles: session.candles,
            open: session.open,
            close: session.close,
            high: session.high,
            low: session.low,
            volume: session.volume,
            candle_delta: session.candle_delta,
            candle_vwap: (session.volume > 0.0 && session.positive_volume)
                .then(|| session.price_volume / session.volume),
        })
        .collect::<Vec<_>>();
    summaries.sort_by_key(|session| (session.session_day, session.session.name()));
    summaries
        .into_iter()
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn prior_session_kind(session: SessionKind) -> Option<SessionKind> {
    match session {
        SessionKind::Asia => Some(SessionKind::NewYork),
        SessionKind::London => Some(SessionKind::Asia),
        SessionKind::NewYork => Some(SessionKind::London),
        SessionKind::Custom => None,
    }
}

fn session_interactions(sessions: &[SessionSummary]) -> Vec<SessionInteraction> {
    let mut interactions = Vec::new();
    for current in sessions.iter().rev().take(6) {
        let prior_kind = prior_session_kind(current.session);
        let prior_day = match current.session {
            SessionKind::London => current.session_day.saturating_sub(1),
            _ => current.session_day,
        };
        let prior = prior_kind.and_then(|kind| {
            sessions
                .iter()
                .find(|item| item.session == kind && item.session_day == prior_day)
        });
        let behavior = if let Some(prior) = prior {
            let above = current.high > prior.high;
            let below = current.low < prior.low;
            match (above, below) {
                (true, true) => SessionRangeBehavior::ExtendedBothSides,
                (true, false) if current.close <= prior.high => SessionRangeBehavior::RejectedAbove,
                (true, false) => SessionRangeBehavior::ExtendedAbove,
                (false, true) if current.close >= prior.low => SessionRangeBehavior::RejectedBelow,
                (false, true) => SessionRangeBehavior::ExtendedBelow,
                (false, false) => SessionRangeBehavior::InsidePriorRange,
            }
        } else {
            SessionRangeBehavior::NoComparablePriorSession
        };
        interactions.push(SessionInteraction {
            current_session: current.session,
            prior_session: prior_kind.filter(|_| prior.is_some()),
            session_day: current.session_day,
            behavior,
            prior_high: prior.map(|item| item.high),
            prior_low: prior.map(|item| item.low),
            limitation: "session relationships use candle-open UTC assignment and observed ranges; they do not prove a session-caused effect".to_string(),
        });
    }
    interactions.reverse();
    interactions
}

fn previous_period_range(candles: &[Candle], period: impl Fn(i64) -> i64) -> Option<(f64, f64)> {
    let current_period = period(candles.last()?.open_time);
    let mut ranges = BTreeMap::<i64, (f64, f64)>::new();
    for candle in candles {
        let period_id = period(candle.open_time);
        let entry = ranges.entry(period_id).or_insert((candle.low, candle.high));
        entry.0 = entry.0.min(candle.low);
        entry.1 = entry.1.max(candle.high);
    }
    ranges
        .range(..current_period)
        .next_back()
        .map(|(_, range)| *range)
}

fn zone(
    source: PriceZoneSource,
    label: &str,
    low: f64,
    high: f64,
    price: f64,
) -> DiscoveredPriceZone {
    let relation = if price < low {
        ZoneRelation::Below
    } else if price > high {
        ZoneRelation::Above
    } else {
        ZoneRelation::Inside
    };
    let distance = if price < low {
        low - price
    } else if price > high {
        price - high
    } else {
        0.0
    };
    DiscoveredPriceZone {
        source,
        label: label.to_string(),
        low,
        high,
        relation,
        distance_fraction: (distance / price.max(f64::MIN_POSITIVE)).max(0.0),
    }
}

fn discover_price_zones(
    candles: &[Candle],
    sessions: &[SessionSummary],
    swing_lookback: usize,
) -> Vec<DiscoveredPriceZone> {
    let Some(last) = candles.last() else {
        return Vec::new();
    };
    let price = last.close;
    let mut zones = Vec::new();
    let day_of = |timestamp: i64| timestamp.div_euclid(NS_PER_DAY);
    let week_of = |timestamp: i64| {
        let day = timestamp.div_euclid(NS_PER_DAY);
        day - (day + 3).rem_euclid(7)
    };
    if let Some((low, high)) = previous_period_range(candles, day_of) {
        zones.push(zone(
            PriceZoneSource::PreviousObservedDay,
            "previous_observed_day_low",
            low,
            low,
            price,
        ));
        zones.push(zone(
            PriceZoneSource::PreviousObservedDay,
            "previous_observed_day_high",
            high,
            high,
            price,
        ));
    }
    if let Some((low, high)) = previous_period_range(candles, week_of) {
        zones.push(zone(
            PriceZoneSource::PreviousObservedWeek,
            "previous_observed_week_low",
            low,
            low,
            price,
        ));
        zones.push(zone(
            PriceZoneSource::PreviousObservedWeek,
            "previous_observed_week_high",
            high,
            high,
            price,
        ));
    }
    for session in sessions.iter().rev().take(3) {
        zones.push(zone(
            PriceZoneSource::SessionRange,
            &format!("{}_session_low", session.session.name()),
            session.low,
            session.low,
            price,
        ));
        zones.push(zone(
            PriceZoneSource::SessionRange,
            &format!("{}_session_high", session.session.name()),
            session.high,
            session.high,
            price,
        ));
    }
    for swing in find_swings(candles, swing_lookback)
        .into_iter()
        .rev()
        .take(4)
    {
        let (label, level) = match swing.kind {
            SwingKind::High => ("confirmed_swing_high", swing.price),
            SwingKind::Low => ("confirmed_swing_low", swing.price),
        };
        zones.push(zone(
            PriceZoneSource::ConfirmedSwing,
            label,
            level,
            level,
            price,
        ));
    }
    let previous = &candles[candles.len().saturating_sub(PRIOR_RANGE_BARS + 1)..candles.len() - 1];
    if !previous.is_empty() {
        let high = previous
            .iter()
            .map(|candle| candle.high)
            .fold(f64::MIN, f64::max);
        let low = previous
            .iter()
            .map(|candle| candle.low)
            .fold(f64::MAX, f64::min);
        zones.push(zone(
            PriceZoneSource::RecentRange,
            "recent_range_low",
            low,
            low,
            price,
        ));
        zones.push(zone(
            PriceZoneSource::RecentRange,
            "recent_range_high",
            high,
            high,
            price,
        ));
    }
    zones.sort_by(|left, right| {
        left.distance_fraction
            .total_cmp(&right.distance_fraction)
            .then_with(|| left.label.cmp(&right.label))
    });
    zones.truncate(MAX_REPORTED_ZONES);
    zones
}

fn detect_auction_behaviors(candles: &[Candle]) -> Vec<AuctionBehavior> {
    if candles.len() < 12 {
        return Vec::new();
    }
    let last = candles.last().expect("checked above");
    let prior =
        &candles[candles.len() - PRIOR_RANGE_BARS.min(candles.len() - 1) - 1..candles.len() - 1];
    if prior.len() < 10 {
        return Vec::new();
    }
    let prior_high = prior
        .iter()
        .map(|candle| candle.high)
        .fold(f64::MIN, f64::max);
    let prior_low = prior
        .iter()
        .map(|candle| candle.low)
        .fold(f64::MAX, f64::min);
    let mut behaviors = Vec::new();
    if last.high > prior_high && last.close <= prior_high {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::SuspectedHighSweep,
            timestamp: last.open_time,
            level: prior_high,
            evidence:
                "latest candle traded above the prior rolling high and closed back at or below it"
                    .to_string(),
        });
    }
    if last.low < prior_low && last.close >= prior_low {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::SuspectedLowSweep,
            timestamp: last.open_time,
            level: prior_low,
            evidence:
                "latest candle traded below the prior rolling low and closed back at or above it"
                    .to_string(),
        });
    }
    let recent = &candles[candles.len().saturating_sub(3)..];
    let previous_close_broke_up = recent
        .iter()
        .take(recent.len().saturating_sub(1))
        .any(|candle| candle.close > prior_high);
    let previous_close_broke_down = recent
        .iter()
        .take(recent.len().saturating_sub(1))
        .any(|candle| candle.close < prior_low);
    if previous_close_broke_up && last.close <= prior_high {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::FailedUpsideBreakout,
            timestamp: last.open_time,
            level: prior_high,
            evidence: "a recent close was above the prior rolling high and the latest close returned inside the range".to_string(),
        });
    }
    if previous_close_broke_down && last.close >= prior_low {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::FailedDownsideBreakout,
            timestamp: last.open_time,
            level: prior_low,
            evidence: "a recent close was below the prior rolling low and the latest close returned inside the range".to_string(),
        });
    }
    if recent.len() >= 2
        && recent
            .iter()
            .rev()
            .take(2)
            .all(|candle| candle.close > prior_high)
    {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::UpsideAcceptance,
            timestamp: last.open_time,
            level: prior_high,
            evidence: "two latest closes remained above the prior rolling high".to_string(),
        });
    }
    if recent.len() >= 2
        && recent
            .iter()
            .rev()
            .take(2)
            .all(|candle| candle.close < prior_low)
    {
        behaviors.push(AuctionBehavior {
            kind: AuctionBehaviorKind::DownsideAcceptance,
            timestamp: last.open_time,
            level: prior_low,
            evidence: "two latest closes remained below the prior rolling low".to_string(),
        });
    }
    let prior_returns = returns(&candles[candles.len() - 9..candles.len() - 1]);
    let return_mean = mean(&prior_returns);
    let return_sd = standard_deviation(&prior_returns);
    let latest_return = (last.close / candles[candles.len() - 2].close).ln();
    if latest_return.is_finite() && return_sd > 0.0 {
        if latest_return > return_mean + 2.5 * return_sd {
            behaviors.push(AuctionBehavior {
                kind: AuctionBehaviorKind::UnusuallyLargeUpsideDisplacement,
                timestamp: last.open_time,
                level: last.close,
                evidence: "latest log return exceeded the preceding short-window mean by 2.5 standard deviations".to_string(),
            });
        } else if latest_return < return_mean - 2.5 * return_sd {
            behaviors.push(AuctionBehavior {
                kind: AuctionBehaviorKind::UnusuallyLargeDownsideDisplacement,
                timestamp: last.open_time,
                level: last.close,
                evidence: "latest log return fell below the preceding short-window mean by 2.5 standard deviations".to_string(),
            });
        }
    }
    behaviors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiscale::TimeframeObservation;
    use crate::types::NS_PER_SEC;

    fn candle(timeframe: Timeframe, close: f64, high: f64, low: f64, minute: i64) -> Candle {
        Candle {
            symbol: "TEST".into(),
            timeframe,
            open_time: minute * 60 * NS_PER_SEC,
            open: close,
            high,
            low,
            close,
            volume: 100.0,
            buy_volume: 60.0,
            sell_volume: 40.0,
        }
    }

    fn make_frame(timeframe: Timeframe, bars: &[Candle], decision: i64) -> TimeframeObservation {
        TimeframeObservation::from_candles(timeframe, "TEST", bars, decision, "test", 1).unwrap()
    }

    #[test]
    fn classifies_compression_after_a_decline_without_claiming_intent() {
        let timeframe = Timeframe::M15;
        let mut bars = Vec::new();
        for index in 0..32 {
            let close = if index < 24 {
                120.0 - index as f64 * 0.6
            } else {
                106.0 + (index % 2) as f64 * 0.02
            };
            let minute = 9 * 24 * 60 + index as i64 * 15;
            bars.push(candle(
                timeframe,
                close,
                close + if index >= 24 { 0.05 } else { 0.3 },
                close - if index >= 24 { 0.05 } else { 0.3 },
                minute,
            ));
        }
        let report = discover_market_states(
            &MultiTimeframeObservation::new(
                "TEST",
                bars.last().unwrap().open_time + timeframe.nanos(),
                vec![make_frame(
                    timeframe,
                    &bars,
                    bars.last().unwrap().open_time + timeframe.nanos(),
                )],
            )
            .unwrap(),
            &MarketStateDiscoveryConfig::default(),
        );
        assert_eq!(
            report.frames[0].assessment.state,
            MarketStateKind::AccumulationLike,
            "{:?}",
            report.frames[0].assessment
        );
        assert!(report.frames[0].assessment.heuristic_score <= 1.0);
        assert!(report.limitations[0].contains("not evidence of institutional intent"));
    }

    #[test]
    fn classifies_suspected_sweep_without_calling_it_manipulation() {
        let timeframe = Timeframe::M5;
        let mut bars = (0..20)
            .map(|index| {
                let close = 100.0 + (index % 2) as f64 * 0.2;
                candle(
                    timeframe,
                    close,
                    close + 0.3,
                    close - 0.3,
                    10 * 24 * 60 + index as i64 * 5,
                )
            })
            .collect::<Vec<_>>();
        let last = bars.last_mut().unwrap();
        last.high = 101.0;
        last.close = 100.1;
        let decision = bars.last().unwrap().open_time + timeframe.nanos();
        let observation = MultiTimeframeObservation::new(
            "TEST",
            decision,
            vec![make_frame(timeframe, &bars, decision)],
        )
        .unwrap();
        let report = discover_market_states(&observation, &MarketStateDiscoveryConfig::default());
        assert!(report.frames[0]
            .auction_behaviors
            .iter()
            .any(|event| event.kind == AuctionBehaviorKind::SuspectedHighSweep));
    }

    #[test]
    fn attaches_higher_state_and_chronological_transition_validation() {
        let decision = 12 * NS_PER_DAY;
        let mut higher = Vec::new();
        let mut lower = Vec::new();
        for index in 0..96 {
            let higher_close = 100.0 + index as f64 * 0.2 + (index % 7) as f64 * 0.1;
            higher.push(candle(
                Timeframe::H1,
                higher_close,
                higher_close + 0.4,
                higher_close - 0.4,
                8 * 24 * 60 + index as i64 * 60,
            ));
        }
        for index in 0..384 {
            let lower_close = 100.0 + index as f64 * 0.1 + ((index * 13) % 11) as f64 * 0.08;
            lower.push(candle(
                Timeframe::M15,
                lower_close,
                lower_close + 0.2,
                lower_close - 0.2,
                8 * 24 * 60 + index as i64 * 15,
            ));
        }
        let higher_frame = make_frame(
            Timeframe::H1,
            &higher,
            higher.last().unwrap().open_time + Timeframe::H1.nanos(),
        );
        let lower_frame = make_frame(
            Timeframe::M15,
            &lower,
            lower.last().unwrap().open_time + Timeframe::M15.nanos(),
        );
        let observation =
            MultiTimeframeObservation::new("TEST", decision, vec![higher_frame, lower_frame])
                .unwrap();
        let report = discover_market_states(&observation, &MarketStateDiscoveryConfig::default());
        assert_eq!(report.frames.len(), 2);
        assert!(report.frames[0].higher_timeframe_context.is_none());
        assert!(report.frames[1].higher_timeframe_context.is_some());
        assert!(report.frames[0].transition_validation.training_transitions > 0);
        assert_eq!(report.frames[0].recent_state_sequence.len(), 16);
    }

    #[test]
    fn session_windows_are_configurable_and_price_zones_are_bounded() {
        let timeframe = Timeframe::M15;
        let bars = (0..100)
            .map(|index| {
                let close = 100.0 + (index as f64 * 0.11).sin();
                candle(
                    timeframe,
                    close,
                    close + 0.2,
                    close - 0.2,
                    7 * 24 * 60 + index as i64 * 15,
                )
            })
            .collect::<Vec<_>>();
        let decision = bars.last().unwrap().open_time + timeframe.nanos();
        let observation = MultiTimeframeObservation::new(
            "TEST",
            decision,
            vec![make_frame(timeframe, &bars, decision)],
        )
        .unwrap();
        let mut config = MarketStateDiscoveryConfig::default();
        config.session_windows = vec![SessionWindow {
            kind: SessionKind::Custom,
            start: 7 * 60,
            end: 9 * 60,
        }];
        let report = discover_market_states(&observation, &config);
        assert!(report.frames[0]
            .sessions
            .iter()
            .all(|session| session.session == SessionKind::Custom));
        assert!(report.frames[0].price_zones.len() <= MAX_REPORTED_ZONES);
    }
}
