//! Deterministic research methods for nonlinear dynamics, distributions and
//! cross-scale market structure.
//!
//! These methods produce descriptive research outputs only. They are not
//! trading signals, and neural-network training is deliberately out of scope.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::complexity_methods::{recurrence_quantification, RecurrenceReport, TransmissionEdge};
use crate::hierarchy::Direction;
use crate::multiscale::{MultiTimeframeObservation, TimeframeObservation};
use crate::types::{Candle, Timeframe};

const MAX_FRAME_SAMPLES: usize = 256;
const MAX_TOPOLOGY_POINTS: usize = 64;

fn finite_returns(candles: &[Candle]) -> Vec<f64> {
    candles
        .windows(2)
        .filter_map(|pair| {
            if !(pair[0].close.is_finite()
                && pair[1].close.is_finite()
                && pair[0].close > 0.0
                && pair[1].close > 0.0)
            {
                return None;
            }
            let value = (pair[1].close / pair[0].close).ln();
            value.is_finite().then_some(value)
        })
        .collect()
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

fn variance(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let average = mean(values);
    values
        .iter()
        .map(|value| (value - average).powi(2))
        .sum::<f64>()
        / (values.len() - 1) as f64
}

fn quantile(values: &[f64], q: f64) -> Option<f64> {
    if values.is_empty() || !(0.0..=1.0).contains(&q) {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = (q * (sorted.len() - 1) as f64).round() as usize;
    sorted.get(index).copied()
}

/// Per-timeframe analysis bundle; every output remains separate from signals.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdvancedFrameReport {
    /// Resolution analyzed.
    pub timeframe: Option<Timeframe>,
    /// Bias supplied by strictly higher timeframes; neutral at the hierarchy root.
    pub higher_timeframe_bias: Option<Direction>,
    /// Koopman/DMD estimate of the next return and local dynamic stability.
    pub koopman: Option<KoopmanReport>,
    /// Truncated path signature over return, range and volume-imbalance paths.
    pub path_signature: Option<PathSignatureReport>,
    /// Persistent connected-component summary from a delay-embedded return path.
    pub topology: Option<TopologyReport>,
    /// One-dimensional Wasserstein shift between two chronological return windows.
    pub optimal_transport: Option<OptimalTransportReport>,
    /// Bounded symbolic-formula search with a chronological validation split.
    pub symbolic_regression: Option<SymbolicRegressionReport>,
    /// Constrained, hypothetical receding-horizon exposure plan; never an order.
    pub model_predictive_control: Option<MpcReport>,
    /// Recurrence quantification over a fixed delay embedding.
    pub recurrence: Option<RecurrenceReport>,
    /// Empirical time-to-large-move hazard from completed returns.
    pub survival: Option<SurvivalReport>,
    /// OHLCV payoff table proxy; it does not identify strategic participants.
    pub game_theory_proxy: Option<GameTheoryProxyReport>,
    /// Fixed-order fractional difference of the trailing return path.
    pub fractional_difference: Option<FractionalDifferenceReport>,
    /// Discrete stochastic-volatility and jump-variation diagnostics.
    pub stochastic_volatility: Option<StochasticVolatilityReport>,
}

/// Koopman-inspired linear dynamics fit to a two-dimensional return state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KoopmanReport {
    /// One-step fitted log-return.
    pub next_return_estimate: f64,
    /// One-step fitted absolute-return state.
    pub next_absolute_return_estimate: f64,
    /// Spectral radius of the fitted two-state operator.
    pub spectral_radius: f64,
    /// Number of transitions used.
    pub transitions: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Level-one and level-two signature coordinates for a three-channel path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathSignatureReport {
    /// First-level coordinates: return, normalized candle range and volume imbalance.
    pub level_one: [f64; 3],
    /// Second-level iterated-integral coordinates in row-major order.
    pub level_two: [f64; 9],
    /// Number of path increments included.
    pub increments: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Bounded persistent-homology summary of the delay-embedded return point cloud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologyReport {
    /// Number of delay-embedded points.
    pub points: usize,
    /// Largest finite H0 component lifetime in standardized distance units.
    pub largest_h0_persistence: f64,
    /// Median finite H0 component lifetime.
    pub median_h0_persistence: f64,
    /// Connected components at the selected persistence scale.
    pub components_at_scale: usize,
    /// Graph cycle rank at the selected scale; not a persistent H1 barcode.
    pub cycle_rank_at_scale: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Exact one-dimensional Wasserstein comparison of chronological distributions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimalTransportReport {
    /// W1 distance between equally sized recent and preceding return samples.
    pub wasserstein_1: f64,
    /// Mean absolute return in the recent window.
    pub recent_mean_absolute_return: f64,
    /// Mean absolute return in the reference window.
    pub reference_mean_absolute_return: f64,
    /// Observations per compared window.
    pub observations_per_window: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Fixed-grammar symbolic-regression search with a chronological holdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolicRegressionReport {
    /// Best bounded expression by training squared error.
    pub expression: String,
    /// Number of expressions evaluated.
    pub candidates_tested: usize,
    /// Training observations before the embargo.
    pub training_samples: usize,
    /// Chronological validation observations.
    pub validation_samples: usize,
    /// Out-of-sample R-squared against the training-mean baseline.
    pub validation_r_squared: f64,
    /// Out-of-sample mean absolute error.
    pub validation_mae: f64,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Hypothetical receding-horizon exposure control under fixed constraints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MpcReport {
    /// Exposure selected for the first step, in `[-1, 1]`.
    pub first_step_exposure: f64,
    /// Exposure sequence selected over the short planning horizon.
    pub planned_exposures: Vec<f64>,
    /// Expected return estimate used by the controller.
    pub per_step_return_estimate: f64,
    /// Risk penalty used in the objective.
    pub risk_aversion: f64,
    /// Higher-timeframe bias constraining the plan.
    pub conditioning_bias: Direction,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Empirical survival and hazard estimates for large absolute-return events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SurvivalReport {
    /// Empirical absolute-return event threshold.
    pub event_threshold: f64,
    /// Consecutive completed bars since the last event.
    pub current_event_free_age: usize,
    /// Kaplan-Meier survival estimate for the configured horizon.
    pub survival_through_horizon: f64,
    /// Conditional probability of an event within the horizon.
    pub event_probability_within_horizon: f64,
    /// Number of completed event spells.
    pub completed_spells: usize,
    /// Horizon in bars.
    pub horizon_bars: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Conditional payoff table built from candle-flow proxies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameTheoryProxyReport {
    /// Expected signed next-return payoff when candle imbalance is positive.
    pub buyer_pressure_payoff: Option<f64>,
    /// Expected signed next-return payoff when candle imbalance is negative.
    pub seller_pressure_payoff: Option<f64>,
    /// Samples in the positive and negative imbalance groups.
    pub group_samples: [usize; 2],
    /// Interpretation boundary.
    pub limitation: String,
}

/// Fixed-order fractional differencing output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FractionalDifferenceReport {
    /// Fixed fractional order.
    pub order: f64,
    /// Truncation length in return observations.
    pub window: usize,
    /// Latest fractionally differenced value.
    pub latest_value: f64,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Discrete stochastic-volatility and jump-variation estimates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StochasticVolatilityReport {
    /// Latest annualization-free realized volatility per bar.
    pub current_volatility: f64,
    /// Estimated long-run volatility proxy.
    pub long_run_volatility: f64,
    /// Estimated AR(1) persistence of squared returns.
    pub variance_persistence: f64,
    /// Bipower-variation estimate of continuous variance.
    pub continuous_variance: f64,
    /// Positive realized variance not explained by bipower variation.
    pub jump_variance: f64,
    /// Interpretation boundary.
    pub limitation: String,
}

/// A dependence report between two aligned return series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CopulaDependenceReport {
    /// First series label.
    pub first: String,
    /// Second series label.
    pub second: String,
    /// Spearman rank dependence.
    pub spearman_rho: f64,
    /// Joint upper-tail probability divided by the marginal tail probability.
    pub upper_tail_dependence: f64,
    /// Joint lower-tail probability divided by the marginal tail probability.
    pub lower_tail_dependence: f64,
    /// Aligned return observations used.
    pub samples: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Cross-timeframe dependence after per-frame return standardization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossScaleCopulaReport {
    /// Higher timeframe.
    pub higher_timeframe: Timeframe,
    /// Lower timeframe.
    pub lower_timeframe: Timeframe,
    /// Empirical upper-tail co-exceedance ratio.
    pub upper_tail_dependence: f64,
    /// Empirical lower-tail co-exceedance ratio.
    pub lower_tail_dependence: f64,
    /// Aligned close-time observations.
    pub samples: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Fisher-Rao distance between standardized adjacent-frame return histograms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InformationGeometryReport {
    /// Higher timeframe.
    pub higher_timeframe: Timeframe,
    /// Lower timeframe.
    pub lower_timeframe: Timeframe,
    /// Fisher-Rao distance in radians, in `[0, pi]`.
    pub fisher_rao_distance: f64,
    /// Histogram bin count.
    pub bins: usize,
    /// Aligned observations used.
    pub samples: usize,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Cross-scale analyses for an existing top-down observation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CrossScaleAdvancedReport {
    /// Empirical copula dependence on aligned adjacent frames.
    pub copula_dependence: Vec<CrossScaleCopulaReport>,
    /// Fisher-Rao distribution distances on adjacent frames.
    pub information_geometry: Vec<InformationGeometryReport>,
}

/// Random-matrix diagnostics of a multi-instrument return-correlation matrix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RandomMatrixReport {
    /// Number of instruments.
    pub instruments: usize,
    /// Aligned return observations.
    pub samples: usize,
    /// Correlation-matrix eigenvalues, ascending.
    pub eigenvalues: Vec<f64>,
    /// Marchenko-Pastur upper noise edge for the sample aspect ratio.
    pub noise_upper_edge: f64,
    /// Eigenvalues above the theoretical noise edge.
    pub candidate_common_factors: usize,
    /// Fraction of correlation-matrix variance in the largest eigenvalue.
    pub leading_factor_share: f64,
    /// Interpretation boundary.
    pub limitation: String,
}

/// Spectral summary of the existing transfer-entropy market graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectralGraphReport {
    /// Number of graph nodes.
    pub nodes: usize,
    /// Number of nonzero undirected edges.
    pub edges: usize,
    /// Connected components.
    pub components: usize,
    /// Second-smallest combinatorial Laplacian eigenvalue.
    pub algebraic_connectivity: f64,
    /// Largest Laplacian eigenvalue.
    pub largest_laplacian_eigenvalue: f64,
    /// Degree centrality, ordered as the requested symbol list.
    pub degree_centrality: Vec<f64>,
    /// Interpretation boundary.
    pub limitation: String,
}

fn fit_koopman(returns: &[f64]) -> Option<KoopmanReport> {
    if returns.len() < 32 {
        return None;
    }
    let states: Vec<[f64; 2]> = returns.iter().map(|value| [*value, value.abs()]).collect();
    let transitions = states.len() - 1;
    let mut xx = 0.0;
    let mut xy = 0.0;
    let mut yy = 0.0;
    let mut yx00 = 0.0;
    let mut yx01 = 0.0;
    let mut yx10 = 0.0;
    let mut yx11 = 0.0;
    for pair in states.windows(2) {
        let [x0, x1] = pair[0];
        let [y0, y1] = pair[1];
        xx += x0 * x0;
        xy += x0 * x1;
        yy += x1 * x1;
        yx00 += y0 * x0;
        yx01 += y0 * x1;
        yx10 += y1 * x0;
        yx11 += y1 * x1;
    }
    let determinant = xx * yy - xy * xy;
    if determinant.abs() < 1e-18 {
        return None;
    }
    let a = (yx00 * yy - yx01 * xy) / determinant;
    let b = (-yx00 * xy + yx01 * xx) / determinant;
    let c = (yx10 * yy - yx11 * xy) / determinant;
    let d = (-yx10 * xy + yx11 * xx) / determinant;
    let [last_return, last_abs] = *states.last()?;
    let next_return = a * last_return + b * last_abs;
    let next_abs = c * last_return + d * last_abs;
    let trace = a + d;
    let det = a * d - b * c;
    let discriminant = trace * trace - 4.0 * det;
    let spectral_radius = if discriminant >= 0.0 {
        let root = discriminant.sqrt();
        ((trace + root) * 0.5)
            .abs()
            .max(((trace - root) * 0.5).abs())
    } else {
        det.max(0.0).sqrt()
    };
    (next_return.is_finite() && next_abs.is_finite() && spectral_radius.is_finite()).then(|| {
        KoopmanReport {
            next_return_estimate: next_return,
            next_absolute_return_estimate: next_abs.max(0.0),
            spectral_radius,
            transitions,
            limitation:
                "two-state finite-window DMD estimate; not a validated forecast or a causal model"
                    .to_string(),
        }
    })
}

fn path_signature(candles: &[Candle]) -> Option<PathSignatureReport> {
    let candles = candles
        .iter()
        .rev()
        .take(MAX_FRAME_SAMPLES)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    if candles.len() < 10 {
        return None;
    }
    for candle in &candles {
        if candle.close <= 0.0 || !candle.close.is_finite() {
            return None;
        }
    }
    let mut increments = Vec::with_capacity(candles.len() - 1);
    for pair in candles.windows(2) {
        let imbalance = (pair[1].buy_volume - pair[1].sell_volume)
            / (pair[1].buy_volume + pair[1].sell_volume).abs().max(1.0);
        increments.push([
            (pair[1].close / pair[0].close).ln(),
            (pair[1].high - pair[1].low) / pair[1].close,
            imbalance,
        ]);
    }
    let scales = [0, 1, 2].map(|column| {
        let values = increments
            .iter()
            .map(|increment| increment[column])
            .collect::<Vec<_>>();
        variance(&values).sqrt().max(1e-12)
    });
    let mut first = [0.0; 3];
    let mut second = [0.0; 9];
    for increment in increments.iter().map(|value| {
        [
            value[0] / scales[0],
            value[1] / scales[1],
            value[2] / scales[2],
        ]
    }) {
        let prior = first;
        for i in 0..3 {
            for j in 0..3 {
                second[i * 3 + j] += prior[i] * increment[j] + 0.5 * increment[i] * increment[j];
            }
            first[i] += increment[i];
        }
    }
    Some(PathSignatureReport {
        level_one: first,
        level_two: second,
        increments: increments.len(),
        limitation: "truncated level-two signature of candle-derived channels; discretization and proxy volume affect interpretation".to_string(),
    })
}

fn topology(returns: &[f64]) -> Option<TopologyReport> {
    if returns.len() < 24 {
        return None;
    }
    let standardized_scale = variance(returns).sqrt().max(1e-12);
    let stride = returns.len().div_ceil(MAX_TOPOLOGY_POINTS);
    let sampled = returns.iter().step_by(stride).copied().collect::<Vec<_>>();
    let points = sampled
        .windows(2)
        .map(|pair| [pair[0] / standardized_scale, pair[1] / standardized_scale])
        .collect::<Vec<_>>();
    if points.len() < 12 {
        return None;
    }
    let count = points.len();
    let mut selected = vec![false; count];
    let mut distance = vec![f64::INFINITY; count];
    selected[0] = true;
    for index in 1..count {
        distance[index] = euclidean(points[0], points[index]);
    }
    let mut mst = Vec::with_capacity(count - 1);
    for _ in 1..count {
        let next = (0..count)
            .filter(|index| !selected[*index])
            .min_by(|left, right| distance[*left].total_cmp(&distance[*right]))?;
        selected[next] = true;
        mst.push(distance[next]);
        for index in 0..count {
            if !selected[index] {
                distance[index] = distance[index].min(euclidean(points[next], points[index]));
            }
        }
    }
    mst.sort_by(f64::total_cmp);
    let threshold = quantile(&mst, 0.5)?;
    let mut parent = (0..count).collect::<Vec<_>>();
    let mut edges = 0usize;
    for left in 0..count {
        for right in left + 1..count {
            if euclidean(points[left], points[right]) <= threshold {
                edges += 1;
                union(&mut parent, left, right);
            }
        }
    }
    let components = (0..count)
        .filter(|index| find_root(&mut parent, *index) == *index)
        .count();
    let cycle_rank = edges.saturating_sub(count).saturating_add(components);
    Some(TopologyReport {
        points: count,
        largest_h0_persistence: mst.last().copied().unwrap_or_default(),
        median_h0_persistence: threshold,
        components_at_scale: components,
        cycle_rank_at_scale: cycle_rank,
        limitation: "H0 persistence from the point-cloud minimum spanning tree plus one-scale graph cycle rank; not full persistent H1 homology".to_string(),
    })
}

fn euclidean(left: [f64; 2], right: [f64; 2]) -> f64 {
    ((left[0] - right[0]).powi(2) + (left[1] - right[1]).powi(2)).sqrt()
}

fn find_root(parent: &mut [usize], item: usize) -> usize {
    if parent[item] != item {
        parent[item] = find_root(parent, parent[item]);
    }
    parent[item]
}

fn union(parent: &mut [usize], left: usize, right: usize) {
    let left_root = find_root(parent, left);
    let right_root = find_root(parent, right);
    if left_root != right_root {
        parent[right_root] = left_root;
    }
}

fn optimal_transport(returns: &[f64]) -> Option<OptimalTransportReport> {
    let sample_count = returns.len().min(128) & !1;
    if sample_count < 40 {
        return None;
    }
    let half = sample_count / 2;
    let tail = &returns[returns.len() - sample_count..];
    let (reference, recent) = tail.split_at(half);
    let mut reference_sorted = reference.to_vec();
    let mut recent_sorted = recent.to_vec();
    reference_sorted.sort_by(f64::total_cmp);
    recent_sorted.sort_by(f64::total_cmp);
    let observations = reference_sorted.len().min(recent_sorted.len());
    let distance = reference_sorted
        .iter()
        .zip(&recent_sorted)
        .take(observations)
        .map(|(left, right)| (left - right).abs())
        .sum::<f64>()
        / observations as f64;
    Some(OptimalTransportReport {
        wasserstein_1: distance,
        recent_mean_absolute_return: mean(&recent.iter().map(|value| value.abs()).collect::<Vec<_>>()),
        reference_mean_absolute_return: mean(
            &reference.iter().map(|value| value.abs()).collect::<Vec<_>>(),
        ),
        observations_per_window: observations,
        limitation: "one-dimensional empirical W1 shift between adjacent chronological windows; no significance test".to_string(),
    })
}

fn symbolic_regression(candles: &[Candle]) -> Option<SymbolicRegressionReport> {
    if candles.len() < 70 {
        return None;
    }
    let mut rows = Vec::<([f64; 6], f64)>::new();
    for index in 1..candles.len() - 1 {
        let previous = &candles[index - 1];
        let current = &candles[index];
        let next = &candles[index + 1];
        if current.close <= 0.0 || next.close <= 0.0 || !current.close.is_finite() {
            continue;
        }
        let imbalance = (current.buy_volume - current.sell_volume)
            / (current.buy_volume + current.sell_volume).abs().max(1.0);
        let current_return = (current.close / previous.close.max(1e-12)).ln();
        let range = (current.high - current.low) / current.close;
        let features = [
            current_return,
            current_return * current_return,
            current_return.abs(),
            range,
            imbalance,
            current_return * imbalance,
        ];
        let target = (next.close / current.close).ln();
        if features.iter().all(|value| value.is_finite()) && target.is_finite() {
            rows.push((features, target));
        }
    }
    if rows.len() < 60 {
        return None;
    }
    let split = rows.len() * 7 / 10;
    let train = &rows[..split.saturating_sub(2)];
    let validation = &rows[split..];
    if train.len() < 30 || validation.len() < 12 {
        return None;
    }
    let expressions = [
        ("return", 0usize),
        ("return^2", 1),
        ("abs(return)", 2),
        ("range", 3),
        ("volume_imbalance", 4),
        ("return*volume_imbalance", 5),
    ];
    let mut best: Option<(String, f64, usize)> = None;
    let mut candidates_tested = 0;
    for (expression, feature_index) in expressions {
        let x = train
            .iter()
            .map(|row| row.0[feature_index])
            .collect::<Vec<_>>();
        let y = train.iter().map(|row| row.1).collect::<Vec<_>>();
        let x_mean = mean(&x);
        let y_mean = mean(&y);
        let denominator = x.iter().map(|value| (value - x_mean).powi(2)).sum::<f64>();
        if denominator <= 1e-18 {
            continue;
        }
        candidates_tested += 1;
        let slope = x
            .iter()
            .zip(&y)
            .map(|(x, y)| (x - x_mean) * (y - y_mean))
            .sum::<f64>()
            / denominator;
        let intercept = y_mean - slope * x_mean;
        let train_mse = x
            .iter()
            .zip(&y)
            .map(|(value, target)| (intercept + slope * value - target).powi(2))
            .sum::<f64>()
            / train.len() as f64;
        if best
            .as_ref()
            .is_none_or(|(_, current, _)| train_mse < *current)
        {
            best = Some((
                format!("{intercept:.6} + {slope:.6} * {expression}"),
                train_mse,
                feature_index,
            ));
        }
    }
    let (expression, _, feature_index) = best?;
    let x = train
        .iter()
        .map(|row| row.0[feature_index])
        .collect::<Vec<_>>();
    let y = train.iter().map(|row| row.1).collect::<Vec<_>>();
    let x_mean = mean(&x);
    let y_mean = mean(&y);
    let denominator = x.iter().map(|value| (value - x_mean).powi(2)).sum::<f64>();
    let slope = x
        .iter()
        .zip(&y)
        .map(|(x, y)| (x - x_mean) * (y - y_mean))
        .sum::<f64>()
        / denominator.max(1e-18);
    let intercept = y_mean - slope * x_mean;
    let baseline_sse = validation
        .iter()
        .map(|row| (row.1 - y_mean).powi(2))
        .sum::<f64>();
    let model_sse = validation
        .iter()
        .map(|row| (row.1 - (intercept + slope * row.0[feature_index])).powi(2))
        .sum::<f64>();
    let validation_mae = validation
        .iter()
        .map(|row| (row.1 - (intercept + slope * row.0[feature_index])).abs())
        .sum::<f64>()
        / validation.len() as f64;
    Some(SymbolicRegressionReport {
        expression,
        candidates_tested,
        training_samples: train.len(),
        validation_samples: validation.len(),
        validation_r_squared: if baseline_sse > 0.0 {
            1.0 - model_sse / baseline_sse
        } else {
            0.0
        },
        validation_mae,
        limitation: "six-expression linear-coefficient search with a one-step chronological split; no multiple-testing correction, costs, or edge claim".to_string(),
    })
}

fn mpc(returns: &[f64], higher_bias: Direction) -> Option<MpcReport> {
    if returns.len() < 30 {
        return None;
    }
    let trailing = &returns[returns.len().saturating_sub(60)..];
    let mu = mean(trailing);
    let sigma2 = variance(trailing);
    if sigma2 <= 1e-18 || !sigma2.is_finite() {
        return None;
    }
    let allowed = (0.01 / sigma2.sqrt()).clamp(0.0, 1.0);
    let actions: Vec<f64> = [-1.0_f64, -0.5, 0.0, 0.5, 1.0]
        .into_iter()
        .filter(|action| {
            (*action).abs() <= allowed
                && match higher_bias {
                    Direction::Bullish => *action >= 0.0,
                    Direction::Bearish => *action <= 0.0,
                    Direction::Neutral => true,
                }
        })
        .collect::<Vec<_>>();
    if actions.is_empty() {
        return None;
    }
    let risk_aversion = 1.0 / sigma2;
    let mut best_plan = Vec::new();
    let mut best_score = f64::NEG_INFINITY;
    for first in &actions {
        for second in &actions {
            for third in &actions {
                let plan = [*first, *second, *third];
                let mut prior = 0.0;
                let mut score = 0.0;
                for action in plan {
                    score += action * mu
                        - 0.5 * risk_aversion * action * action * sigma2
                        - 0.0001 * (action - prior).abs();
                    prior = action;
                }
                if score > best_score {
                    best_score = score;
                    best_plan = plan.to_vec();
                }
            }
        }
    }
    Some(MpcReport {
        first_step_exposure: best_plan[0],
        planned_exposures: best_plan,
        per_step_return_estimate: mu,
        risk_aversion,
        conditioning_bias: higher_bias,
        limitation: "three-step fixed-grid controller using trailing mean/variance; hypothetical only and never sent to execution".to_string(),
    })
}

fn survival(returns: &[f64]) -> Option<SurvivalReport> {
    if returns.len() < 40 {
        return None;
    }
    let absolute = returns.iter().map(|value| value.abs()).collect::<Vec<_>>();
    let threshold = quantile(&absolute, 0.85)?;
    let event_indices = absolute
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (*value >= threshold).then_some(index))
        .collect::<Vec<_>>();
    if event_indices.len() < 4 {
        return None;
    }
    if threshold <= 0.0 || !threshold.is_finite() {
        return None;
    }
    let mut spells = Vec::with_capacity(event_indices.len());
    let mut previous = 0usize;
    for index in &event_indices {
        spells.push(index.saturating_sub(previous).max(1));
        previous = *index;
    }
    let current_age = absolute.len().saturating_sub(1 + *event_indices.last()?);
    let horizon = 5usize;
    let mut survival_probability = 1.0;
    for age in 1..=horizon {
        let at_risk =
            spells.iter().filter(|spell| **spell >= age).count() + usize::from(current_age >= age);
        if at_risk == 0 {
            break;
        }
        let failures = spells.iter().filter(|spell| **spell == age).count();
        survival_probability *= 1.0 - failures as f64 / at_risk as f64;
    }
    Some(SurvivalReport {
        event_threshold: threshold,
        current_event_free_age: current_age,
        survival_through_horizon: survival_probability.clamp(0.0, 1.0),
        event_probability_within_horizon: (1.0 - survival_probability).clamp(0.0, 1.0),
        completed_spells: spells.len(),
        horizon_bars: horizon,
        limitation: "empirical discrete Kaplan-Meier estimate for a trailing-quantile event; thresholds and hazards are sample-dependent, not a calibrated forecast".to_string(),
    })
}

fn game_theory_proxy(candles: &[Candle]) -> Option<GameTheoryProxyReport> {
    let mut buyer = Vec::new();
    let mut seller = Vec::new();
    for pair in candles.windows(2) {
        let current = &pair[0];
        if current.close <= 0.0
            || pair[1].close <= 0.0
            || !current.close.is_finite()
            || !pair[1].close.is_finite()
        {
            continue;
        }
        let total = current.buy_volume + current.sell_volume;
        if !total.is_finite() || total <= 0.0 {
            continue;
        }
        let imbalance = (current.buy_volume - current.sell_volume) / total;
        let next_return = (pair[1].close / current.close).ln();
        if imbalance > 0.05 {
            buyer.push(next_return);
        } else if imbalance < -0.05 {
            seller.push(-next_return);
        }
    }
    if buyer.len() + seller.len() < 20 {
        return None;
    }
    Some(GameTheoryProxyReport {
        buyer_pressure_payoff: (!buyer.is_empty()).then(|| mean(&buyer)),
        seller_pressure_payoff: (!seller.is_empty()).then(|| mean(&seller)),
        group_samples: [buyer.len(), seller.len()],
        limitation: "candle volume-imbalance conditional payoff proxy; OHLCV does not reveal participant identities, strategies, or an actual game".to_string(),
    })
}

fn fractional_difference(returns: &[f64]) -> Option<FractionalDifferenceReport> {
    const ORDER: f64 = 0.4;
    const WINDOW: usize = 32;
    if returns.len() < WINDOW {
        return None;
    }
    let sample = &returns[returns.len() - WINDOW..];
    let mut weight = 1.0;
    let mut result = 0.0;
    for (lag, value) in sample.iter().rev().enumerate() {
        if lag > 0 {
            weight *= -(ORDER - lag as f64 + 1.0) / lag as f64;
        }
        result += weight * value;
    }
    result.is_finite().then_some(FractionalDifferenceReport {
        order: ORDER,
        window: WINDOW,
        latest_value: result,
        limitation: "fixed fractional order and truncation; no order search or long-memory claim"
            .to_string(),
    })
}

fn stochastic_volatility(returns: &[f64]) -> Option<StochasticVolatilityReport> {
    if returns.len() < 40 {
        return None;
    }
    let squared = returns
        .iter()
        .map(|value| value * value)
        .collect::<Vec<_>>();
    let pairs = squared.windows(2).collect::<Vec<_>>();
    let lagged = pairs.iter().map(|pair| pair[0]).collect::<Vec<_>>();
    let current = pairs.iter().map(|pair| pair[1]).collect::<Vec<_>>();
    let lag_mean = mean(&lagged);
    let current_mean = mean(&current);
    let covariance = lagged
        .iter()
        .zip(&current)
        .map(|(left, right)| (left - lag_mean) * (right - current_mean))
        .sum::<f64>()
        / (lagged.len() - 1) as f64;
    let persistence = (covariance / variance(&lagged).max(1e-18)).clamp(-0.99, 0.99);
    let long_run_variance = (current_mean - persistence * lag_mean) / (1.0 - persistence);
    let current_window = returns.iter().rev().take(20).copied().collect::<Vec<_>>();
    let current_variance = variance(&current_window);
    let realized_variance = returns.iter().map(|value| value * value).sum::<f64>();
    let mut bipower = 0.0;
    for pair in returns.windows(2) {
        bipower += pair[0].abs() * pair[1].abs();
    }
    bipower *= std::f64::consts::PI / 2.0;
    if !long_run_variance.is_finite() || !current_variance.is_finite() {
        return None;
    }
    Some(StochasticVolatilityReport {
        current_volatility: current_variance.max(0.0).sqrt(),
        long_run_volatility: long_run_variance.max(0.0).sqrt(),
        variance_persistence: persistence,
        continuous_variance: bipower.max(0.0),
        jump_variance: (realized_variance - bipower).max(0.0),
        limitation: "AR(1) variance proxy and realized/bipower variation on a finite sample; not a calibrated stochastic-volatility or jump-diffusion forecast".to_string(),
    })
}

/// Analyze one frame using only its completed candles and higher-frame context.
#[must_use]
pub fn analyze_frame(
    frame: &TimeframeObservation,
    higher_timeframe_bias: Option<Direction>,
) -> AdvancedFrameReport {
    let mut candles = frame.completed().to_vec();
    if candles.len() > MAX_FRAME_SAMPLES + 1 {
        candles.drain(..candles.len() - MAX_FRAME_SAMPLES - 1);
    }
    let returns = finite_returns(&candles);
    let scale = variance(&returns).sqrt();
    let recurrence = (returns.len() >= 30 && scale > 1e-12)
        .then(|| recurrence_quantification(&returns, 3, 1, scale * 0.5))
        .flatten();
    AdvancedFrameReport {
        timeframe: Some(frame.timeframe),
        higher_timeframe_bias,
        koopman: fit_koopman(&returns),
        path_signature: path_signature(&candles),
        topology: topology(&returns),
        optimal_transport: optimal_transport(&returns),
        symbolic_regression: symbolic_regression(&candles),
        model_predictive_control: mpc(
            &returns,
            higher_timeframe_bias.unwrap_or(Direction::Neutral),
        ),
        recurrence,
        survival: survival(&returns),
        game_theory_proxy: game_theory_proxy(&candles),
        fractional_difference: fractional_difference(&returns),
        stochastic_volatility: stochastic_volatility(&returns),
    }
}

fn aligned_returns(higher: &TimeframeObservation, lower: &TimeframeObservation) -> Vec<(f64, f64)> {
    let higher_width = higher.timeframe.nanos();
    let lower_width = lower.timeframe.nanos();
    if lower_width <= 0 || higher_width <= 0 || higher_width % lower_width != 0 {
        return Vec::new();
    }
    let lower_steps = (higher_width / lower_width) as usize;
    let mut lower_by_close = BTreeMap::new();
    for pair in lower.completed().windows(2) {
        let next_open = pair[0].open_time.checked_add(lower_width);
        if next_open != Some(pair[1].open_time)
            || pair[0].close <= 0.0
            || pair[1].close <= 0.0
            || !pair[0].close.is_finite()
            || !pair[1].close.is_finite()
        {
            continue;
        }
        let close_time = match pair[1].open_time.checked_add(lower_width) {
            Some(time) => time,
            None => continue,
        };
        let value = (pair[1].close / pair[0].close).ln();
        if value.is_finite() {
            lower_by_close.insert(close_time, value);
        }
    }

    let mut aligned = Vec::new();
    for pair in higher.completed().windows(2) {
        if pair[0].close <= 0.0
            || pair[1].close <= 0.0
            || !pair[0].close.is_finite()
            || !pair[1].close.is_finite()
            || pair[0].open_time.checked_add(higher_width) != Some(pair[1].open_time)
        {
            continue;
        }
        let Some(start) = pair[0].open_time.checked_add(higher_width) else {
            continue;
        };
        let Some(end) = pair[1].open_time.checked_add(higher_width) else {
            continue;
        };
        let mut lower_sum = 0.0;
        let mut complete = true;
        for step in 1..=lower_steps {
            let Some(close_time) = start.checked_add(lower_width.saturating_mul(step as i64))
            else {
                complete = false;
                break;
            };
            let Some(value) = lower_by_close.get(&close_time) else {
                complete = false;
                break;
            };
            lower_sum += value;
        }
        let higher_return = (pair[1].close / pair[0].close).ln();
        if complete
            && higher_return.is_finite()
            && lower_sum.is_finite()
            && end == start.saturating_add(higher_width)
        {
            // Both returns now cover the same higher-frame interval.
            aligned.push((higher_return, lower_sum));
        }
    }
    aligned
}

fn tail_ratio(first: &[f64], second: &[f64]) -> Option<(f64, f64)> {
    if first.len() != second.len() || first.len() < 30 {
        return None;
    }
    let first_upper = quantile(first, 0.9)?;
    let second_upper = quantile(second, 0.9)?;
    let first_lower = quantile(first, 0.1)?;
    let second_lower = quantile(second, 0.1)?;
    let upper = first
        .iter()
        .zip(second)
        .filter(|(left, right)| **left >= first_upper && **right >= second_upper)
        .count() as f64
        / first.len() as f64
        / 0.1;
    let lower = first
        .iter()
        .zip(second)
        .filter(|(left, right)| **left <= first_lower && **right <= second_lower)
        .count() as f64
        / first.len() as f64
        / 0.1;
    Some((upper.clamp(0.0, 1.0), lower.clamp(0.0, 1.0)))
}

fn fisher_rao(first: &[f64], second: &[f64]) -> Option<f64> {
    const BINS: usize = 12;
    if first.len() != second.len() || first.len() < 30 {
        return None;
    }
    let first_scale = variance(first).sqrt().max(1e-12);
    let second_scale = variance(second).sqrt().max(1e-12);
    let bounds = (-4.0, 4.0);
    let mut p = [0usize; BINS];
    let mut q = [0usize; BINS];
    for value in first.iter().map(|value| value / first_scale) {
        p[histogram_bin(value, bounds, BINS)] += 1;
    }
    for value in second.iter().map(|value| value / second_scale) {
        q[histogram_bin(value, bounds, BINS)] += 1;
    }
    let n = first.len() as f64;
    let affinity = p
        .iter()
        .zip(q)
        .map(|(left, right)| ((*left as f64 / n) * (right as f64 / n)).sqrt())
        .sum::<f64>();
    Some((2.0 * affinity.clamp(0.0, 1.0).acos()).clamp(0.0, std::f64::consts::PI))
}

fn histogram_bin(value: f64, bounds: (f64, f64), bins: usize) -> usize {
    (((value - bounds.0) / (bounds.1 - bounds.0) * bins as f64) as usize).min(bins - 1)
}

/// Compare each adjacent pair of frames using exact close-time alignment.
#[must_use]
pub fn analyze_cross_scale(observation: &MultiTimeframeObservation) -> CrossScaleAdvancedReport {
    let mut report = CrossScaleAdvancedReport::default();
    for pair in observation.frames.windows(2) {
        let (higher, lower) = (&pair[0], &pair[1]);
        let aligned = aligned_returns(higher, lower);
        if aligned.len() < 30 {
            continue;
        }
        let higher_returns = aligned.iter().map(|pair| pair.0).collect::<Vec<_>>();
        let lower_returns = aligned.iter().map(|pair| pair.1).collect::<Vec<_>>();
        if let Some((upper, lower_tail)) = tail_ratio(&higher_returns, &lower_returns) {
            report.copula_dependence.push(CrossScaleCopulaReport {
                higher_timeframe: higher.timeframe,
                lower_timeframe: lower.timeframe,
                upper_tail_dependence: upper,
                lower_tail_dependence: lower_tail,
                samples: aligned.len(),
                limitation: "empirical tail co-exceedance on exact aligned close times; small-sample and multiple-comparison uncertainty remain".to_string(),
            });
        }
        if let Some(distance) = fisher_rao(&higher_returns, &lower_returns) {
            report.information_geometry.push(InformationGeometryReport {
                higher_timeframe: higher.timeframe,
                lower_timeframe: lower.timeframe,
                fisher_rao_distance: distance,
                bins: 12,
                samples: aligned.len(),
                limitation: "Fisher-Rao distance between standardized empirical histograms; binning and scale normalization affect results".to_string(),
            });
        }
    }
    report
}

fn rank(values: &[f64]) -> Vec<f64> {
    let mut order = (0..values.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| values[*left].total_cmp(&values[*right]));
    let mut ranks = vec![0.0; values.len()];
    let mut start = 0;
    while start < order.len() {
        let mut end = start + 1;
        while end < order.len() && values[order[end]] == values[order[start]] {
            end += 1;
        }
        let average_rank = (start + end - 1) as f64 / 2.0;
        for index in &order[start..end] {
            ranks[*index] = average_rank;
        }
        start = end;
    }
    ranks
}

fn pearson(first: &[f64], second: &[f64]) -> Option<f64> {
    if first.len() != second.len() || first.len() < 3 {
        return None;
    }
    let first_mean = mean(first);
    let second_mean = mean(second);
    let numerator = first
        .iter()
        .zip(second)
        .map(|(left, right)| (left - first_mean) * (right - second_mean))
        .sum::<f64>();
    let denominator = (first
        .iter()
        .map(|value| (value - first_mean).powi(2))
        .sum::<f64>()
        * second
            .iter()
            .map(|value| (value - second_mean).powi(2))
            .sum::<f64>())
    .sqrt();
    (denominator > 0.0).then(|| (numerator / denominator).clamp(-1.0, 1.0))
}

/// Estimate empirical rank and tail dependence for each aligned market pair.
#[must_use]
pub fn copula_dependence(series: &[(&str, &[Candle])]) -> Vec<CopulaDependenceReport> {
    let mut reports = Vec::new();
    for first_index in 0..series.len() {
        for second_index in first_index + 1..series.len() {
            let (first_name, first_candles) = series[first_index];
            let (second_name, second_candles) = series[second_index];
            let n = first_candles
                .len()
                .min(second_candles.len())
                .saturating_sub(1);
            if n < 30 {
                continue;
            }
            let first = first_candles[..=n]
                .windows(2)
                .map(|pair| (pair[1].close / pair[0].close).ln())
                .collect::<Vec<_>>();
            let second = second_candles[..=n]
                .windows(2)
                .map(|pair| (pair[1].close / pair[0].close).ln())
                .collect::<Vec<_>>();
            let Some(rho) = pearson(&rank(&first), &rank(&second)) else {
                continue;
            };
            if let Some((upper, lower)) = tail_ratio(&first, &second) {
                reports.push(CopulaDependenceReport {
                    first: first_name.to_string(),
                    second: second_name.to_string(),
                    spearman_rho: rho,
                    upper_tail_dependence: upper,
                    lower_tail_dependence: lower,
                    samples: first.len(),
                    limitation: "empirical rank and 10% tail co-exceedance estimates; not asymptotic copula parameters or calibrated stress probabilities".to_string(),
                });
            }
        }
    }
    reports
}

/// Estimate random-matrix structure from an aligned multi-instrument panel.
#[must_use]
pub fn random_matrix_report(series: &[(&str, &[Candle])]) -> Option<RandomMatrixReport> {
    let instruments = series.len();
    if instruments < 2 {
        return None;
    }
    let samples = series
        .iter()
        .map(|(_, candles)| candles.len().saturating_sub(1))
        .min()?;
    if samples < 30 {
        return None;
    }
    let returns = series
        .iter()
        .map(|(_, candles)| {
            candles[..=samples]
                .windows(2)
                .map(|pair| (pair[1].close / pair[0].close).ln())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut matrix = vec![vec![0.0; instruments]; instruments];
    for row in 0..instruments {
        for column in row..instruments {
            let correlation = if row == column {
                1.0
            } else {
                pearson(&returns[row], &returns[column])?
            };
            matrix[row][column] = correlation;
            matrix[column][row] = correlation;
        }
    }
    let eigenvalues = symmetric_eigenvalues(matrix)?;
    let aspect = instruments as f64 / samples as f64;
    let upper = (1.0 + aspect.sqrt()).powi(2);
    let candidate_common_factors = eigenvalues.iter().filter(|value| **value > upper).count();
    let leading_factor_share =
        eigenvalues.last().copied().unwrap_or_default().max(0.0) / instruments as f64;
    Some(RandomMatrixReport {
        instruments,
        samples,
        eigenvalues,
        noise_upper_edge: upper,
        candidate_common_factors,
        leading_factor_share: leading_factor_share.clamp(0.0, 1.0),
        limitation: "Marchenko-Pastur edge is an asymptotic iid reference; serial dependence, nonstationarity, and small panels invalidate a literal signal interpretation".to_string(),
    })
}

/// Analyze the undirected Laplacian of the directed transfer-entropy graph.
#[must_use]
pub fn spectral_graph_report(
    symbols: &[String],
    edges: &[TransmissionEdge],
) -> Option<SpectralGraphReport> {
    if symbols.len() < 2 {
        return None;
    }
    let mut adjacency: Vec<Vec<f64>> = vec![vec![0.0; symbols.len()]; symbols.len()];
    for edge in edges {
        let Some(left) = symbols.iter().position(|symbol| symbol == &edge.from) else {
            continue;
        };
        let Some(right) = symbols.iter().position(|symbol| symbol == &edge.to) else {
            continue;
        };
        if left == right || !edge.transfer_entropy.is_finite() || edge.transfer_entropy < 0.0 {
            continue;
        }
        let weight = edge.transfer_entropy;
        adjacency[left][right] = adjacency[left][right].max(weight);
        adjacency[right][left] = adjacency[right][left].max(weight);
    }
    let mut degree = vec![0.0; symbols.len()];
    let mut laplacian = adjacency.clone();
    let mut edge_count = 0usize;
    for row in 0..symbols.len() {
        degree[row] = adjacency[row].iter().sum();
        for column in 0..symbols.len() {
            if adjacency[row][column] > 0.0 && row < column {
                edge_count += 1;
            }
            laplacian[row][column] = if row == column {
                degree[row]
            } else {
                -adjacency[row][column]
            };
        }
    }
    let eigenvalues = symmetric_eigenvalues(laplacian)?;
    let components = eigenvalues
        .iter()
        .filter(|value| value.abs() < 1e-8)
        .count();
    let degree_total = degree.iter().sum::<f64>().max(1e-12);
    Some(SpectralGraphReport {
        nodes: symbols.len(),
        edges: edge_count,
        components,
        algebraic_connectivity: eigenvalues.get(1).copied().unwrap_or_default().max(0.0),
        largest_laplacian_eigenvalue: eigenvalues.last().copied().unwrap_or_default().max(0.0),
        degree_centrality: degree
            .into_iter()
            .map(|value| (value / degree_total).clamp(0.0, 1.0))
            .collect(),
        limitation: "undirected Laplacian symmetrizes transfer entropy; edge estimation bias and threshold choice affect spectral structure".to_string(),
    })
}

fn symmetric_eigenvalues(mut matrix: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let size = matrix.len();
    if size == 0 || matrix.iter().any(|row| row.len() != size) {
        return None;
    }
    for _ in 0..(size * size * 100) {
        let mut largest = 0.0;
        let mut pivot = (0, 0);
        for row in 0..size {
            for column in row + 1..size {
                if matrix[row][column].abs() > largest {
                    largest = matrix[row][column].abs();
                    pivot = (row, column);
                }
            }
        }
        if largest < 1e-12 {
            break;
        }
        let (p, q) = pivot;
        let angle = 0.5 * (2.0 * matrix[p][q]).atan2(matrix[q][q] - matrix[p][p]);
        let cosine = angle.cos();
        let sine = angle.sin();
        let app = matrix[p][p];
        let aqq = matrix[q][q];
        let apq = matrix[p][q];
        matrix[p][p] = cosine * cosine * app - 2.0 * sine * cosine * apq + sine * sine * aqq;
        matrix[q][q] = sine * sine * app + 2.0 * sine * cosine * apq + cosine * cosine * aqq;
        matrix[p][q] = 0.0;
        matrix[q][p] = 0.0;
        for index in 0..size {
            if index != p && index != q {
                let aip = matrix[index][p];
                let aiq = matrix[index][q];
                matrix[index][p] = cosine * aip - sine * aiq;
                matrix[p][index] = matrix[index][p];
                matrix[index][q] = sine * aip + cosine * aiq;
                matrix[q][index] = matrix[index][q];
            }
        }
    }
    let mut eigenvalues = (0..size)
        .map(|index| matrix[index][index])
        .collect::<Vec<_>>();
    eigenvalues.sort_by(f64::total_cmp);
    Some(eigenvalues)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(timeframe: Timeframe, index: usize, close: f64) -> Candle {
        Candle {
            symbol: "TEST".to_string(),
            timeframe,
            open_time: index as i64 * timeframe.nanos(),
            open: close,
            high: close * 1.01,
            low: close * 0.99,
            close,
            volume: 100.0,
            buy_volume: 60.0,
            sell_volume: 40.0,
        }
    }

    fn series(symbol: &str, multiplier: f64) -> Vec<Candle> {
        (0..120)
            .map(|index| {
                let close =
                    100.0 * (0.001 * index as f64 + multiplier * (index as f64 * 0.13).sin()).exp();
                let mut candle = candle(Timeframe::M1, index, close);
                candle.symbol = symbol.to_string();
                candle
            })
            .collect()
    }

    #[test]
    fn frame_methods_are_deterministic_and_never_emit_non_finite_values() {
        let candles = series("TEST", 1.0);
        let frame = TimeframeObservation::from_candles(
            Timeframe::M1,
            "TEST",
            &candles,
            120 * Timeframe::M1.nanos(),
            "test",
            1,
        )
        .unwrap();
        let first = analyze_frame(&frame, Some(Direction::Bullish));
        let second = analyze_frame(&frame, Some(Direction::Bullish));
        assert_eq!(first, second);
        assert!(first.koopman.is_some());
        assert!(first.path_signature.is_some());
        assert!(first.topology.is_some());
        assert!(first.optimal_transport.is_some());
        assert!(first.symbolic_regression.is_some());
        assert!(first.model_predictive_control.is_some());
        assert!(first.survival.is_some());
        assert!(first.stochastic_volatility.is_some());
        let encoded = serde_json::to_string(&first).unwrap();
        assert!(!encoded.contains("NaN"));
    }

    #[test]
    fn market_network_diagnostics_report_rmt_and_spectral_graph_summaries() {
        let first = series("A", 1.0);
        let second = series("B", 0.8);
        let network = [("A", first.as_slice()), ("B", second.as_slice())];
        let rmt = random_matrix_report(&network).unwrap();
        assert_eq!(rmt.instruments, 2);
        assert_eq!(rmt.eigenvalues.len(), 2);
        let edges = vec![
            TransmissionEdge {
                from: "A".to_string(),
                to: "B".to_string(),
                transfer_entropy: 0.2,
                samples: 100,
            },
            TransmissionEdge {
                from: "B".to_string(),
                to: "A".to_string(),
                transfer_entropy: 0.1,
                samples: 100,
            },
        ];
        let graph = spectral_graph_report(&["A".to_string(), "B".to_string()], &edges).unwrap();
        assert_eq!(graph.edges, 1);
        assert_eq!(graph.components, 1);
        assert!(graph.algebraic_connectivity > 0.0);
    }

    #[test]
    fn empirical_copula_reports_bounded_tail_dependence() {
        let first = series("A", 1.0);
        let second = series("B", 1.0);
        let reports = copula_dependence(&[("A", first.as_slice()), ("B", second.as_slice())]);
        assert_eq!(reports.len(), 1);
        assert!((0.0..=1.0).contains(&reports[0].upper_tail_dependence));
        assert!((0.0..=1.0).contains(&reports[0].lower_tail_dependence));
    }

    #[test]
    fn cross_scale_alignment_aggregates_lower_returns_over_the_same_interval() {
        let price = |index: usize| 100.0 + index as f64 * 0.1 + (index as f64 * 0.17).sin();
        let higher_candles = (0..40)
            .map(|index| candle(Timeframe::H1, index, price((index + 1) * 4)))
            .collect::<Vec<_>>();
        let lower_candles = (0..160)
            .map(|index| candle(Timeframe::M15, index, price(index + 1)))
            .collect::<Vec<_>>();
        let decision = 40 * Timeframe::H1.nanos();
        let higher = TimeframeObservation::from_candles(
            Timeframe::H1,
            "TEST",
            &higher_candles,
            decision,
            "test",
            1,
        )
        .unwrap();
        let lower = TimeframeObservation::from_candles(
            Timeframe::M15,
            "TEST",
            &lower_candles,
            decision,
            "test",
            1,
        )
        .unwrap();

        let aligned = aligned_returns(&higher, &lower);
        assert_eq!(aligned.len(), 39);
        let expected = (price(8) / price(4)).ln();
        assert!((aligned[0].0 - expected).abs() < 1e-12);
        assert!((aligned[0].1 - expected).abs() < 1e-12);
    }
}
