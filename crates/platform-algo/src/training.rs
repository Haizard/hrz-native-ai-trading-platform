//! Deterministic trainable per-symbol models.
//!
//! This module trains small models from completed OHLCV candles without any
//! external ML runtime:
//!
//! * a logistic-regression baseline over 12 candle features;
//! * a one-hidden-layer neural network (tanh hidden units, sigmoid output);
//! * a 3-centroid k-means regime clustering used for an anomaly distance.
//!
//! Training is deterministic (fixed initial weights, fixed epoch order) so a
//! retrain on the same candles gives the same model. Outputs are research /
//! voting evidence, not win probabilities.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use analytics_core::types::Candle;
use serde::{Deserialize, Serialize};

/// Number of input features used by the trained model.
pub const FEATURE_COUNT: usize = 12;
/// Names of the input features, in weight order.
pub const FEATURE_NAMES: [&str; FEATURE_COUNT] = [
    "return_1",
    "return_3",
    "return_5",
    "return_10",
    "body",
    "range",
    "close_location",
    "volume_z",
    "flow_imbalance",
    "volatility_10",
    "rsi_14",
    "trend_slope",
];

const MIN_TRAIN_SAMPLES: usize = 40;
const HIDDEN_UNITS: usize = 8;
const CLUSTERS: usize = 3;

/// Settings for one per-symbol training run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingConfig {
    /// Forward return horizon in bars used for the label.
    pub horizon: usize,
    /// Training epochs for both the logistic model and the MLP.
    pub epochs: usize,
    /// Learning rate.
    pub learning_rate: f64,
    /// L2 weight penalty.
    pub l2: f64,
    /// Chronological train fraction in `[0.5, 0.9]`.
    pub train_fraction: f64,
}

impl Default for TrainingConfig {
    fn default() -> Self {
        Self {
            horizon: 4,
            epochs: 120,
            learning_rate: 0.08,
            l2: 1e-3,
            train_fraction: 0.7,
        }
    }
}

/// Trained model for one symbol and timeframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainedSymbolModel {
    /// Upper-case symbol.
    pub symbol: String,
    /// Timeframe label the model was trained on (e.g. "15m").
    pub timeframe: String,
    /// Forward return horizon in bars.
    pub horizon: usize,
    /// Feature names matching the weights.
    pub feature_names: Vec<String>,
    /// Training feature means used for standardization.
    pub feature_means: Vec<f64>,
    /// Training feature standard deviations (floored away from zero).
    pub feature_scales: Vec<f64>,
    /// Logistic-regression weights.
    pub weights: Vec<f64>,
    /// Logistic-regression bias.
    pub bias: f64,
    /// MLP hidden-layer weights `[hidden][feature]`.
    pub mlp_hidden_weights: Vec<Vec<f64>>,
    /// MLP hidden-layer biases.
    pub mlp_hidden_bias: Vec<f64>,
    /// MLP output-layer weights.
    pub mlp_out_weights: Vec<f64>,
    /// MLP output bias.
    pub mlp_out_bias: f64,
    /// Standardized k-means centroids (`[cluster][feature]`).
    pub centroids: Vec<Vec<f64>>,
    /// Number of training samples used.
    pub samples: usize,
    /// Chronological holdout samples.
    pub holdout_samples: usize,
    /// Share of up labels in the training split.
    pub train_up_rate: f64,
    /// In-sample accuracy of the blended prediction.
    pub train_accuracy: f64,
    /// Holdout accuracy of the blended prediction.
    pub holdout_accuracy: f64,
    /// Optional fitted hierarchical HMM trained on the training partition.
    #[serde(default)]
    pub hierarchical_hmm: Option<hierarchical_intelligence::FittedHierarchicalHmm>,
    /// Version tag.
    pub version: String,
    /// Training timestamp (unix ns).
    pub trained_at_ns: i64,
    /// Warnings / limitations.
    pub warnings: Vec<String>,
}

/// One prediction from a trained model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPrediction {
    /// Probability of an up move in `[0, 1]` (blended logistic + MLP).
    pub probability_up: f64,
    /// Logistic-only probability.
    pub logistic_probability_up: f64,
    /// MLP-only probability.
    pub mlp_probability_up: f64,
    /// `1 = bullish`, `-1 = bearish`, `0 = neutral` at the 0.55 / 0.45 band.
    pub direction: i8,
    /// Evidence strength in `[0, 1]`.
    pub strength: f64,
    /// Nearest k-means cluster index.
    pub cluster: usize,
    /// Distance to the nearest centroid (anomaly proxy).
    pub anomaly_score: f64,
}

static MODELS: LazyLock<RwLock<HashMap<String, TrainedSymbolModel>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn registry_key(symbol: &str, timeframe: &str) -> String {
    format!(
        "{}:{}",
        symbol.trim().to_ascii_uppercase(),
        timeframe.trim().to_ascii_lowercase()
    )
}

/// Store (or replace) a trained model in the in-process registry.
pub fn store_model(model: TrainedSymbolModel) {
    let key = registry_key(&model.symbol, &model.timeframe);
    let mut guard = MODELS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard
        .get(&key)
        .is_none_or(|old| old.trained_at_ns <= model.trained_at_ns)
    {
        guard.insert(key, model);
    }
}

/// Get the model for a symbol. When `timeframe` is supplied it must match,
/// otherwise the newest model for the symbol is returned.
#[must_use]
pub fn get_model(symbol: &str, timeframe: Option<&str>) -> Option<TrainedSymbolModel> {
    let guard = MODELS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(tf) = timeframe {
        return guard.get(&registry_key(symbol, tf)).cloned();
    }
    guard
        .values()
        .filter(|model| model.symbol.eq_ignore_ascii_case(symbol.trim()))
        .max_by_key(|model| model.trained_at_ns)
        .cloned()
}

/// List all models in the in-process registry.
#[must_use]
pub fn list_models() -> Vec<TrainedSymbolModel> {
    let guard = MODELS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.values().cloned().collect()
}

/// Remove all models from the in-process registry.
pub fn clear_models() {
    let mut guard = MODELS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.clear();
}

fn sigmoid(value: f64) -> f64 {
    if value >= 0.0 {
        1.0 / (1.0 + (-value).exp())
    } else {
        let exp = value.exp();
        exp / (1.0 + exp)
    }
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn stddev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let m = mean(values);
    (values.iter().map(|v| (v - m).powi(2)).sum::<f64>() / values.len() as f64).sqrt()
}

fn rsi(closes: &[f64], end: usize, period: usize) -> f64 {
    if end == 0 {
        return 50.0;
    }
    let start = end.saturating_sub(period);
    let mut gains = 0.0;
    let mut losses = 0.0;
    for pair in closes[start..=end].windows(2) {
        let change = pair[1] - pair[0];
        if change > 0.0 {
            gains += change;
        } else {
            losses -= change;
        }
    }
    if gains + losses <= 1e-12 {
        50.0
    } else {
        100.0 * gains / (gains + losses)
    }
}

fn feature_at(candles: &[Candle], index: usize) -> Option<[f64; FEATURE_COUNT]> {
    if index < 20 || index >= candles.len() {
        return None;
    }
    let close = candles[index].close;
    if !close.is_finite() || close <= 0.0 {
        return None;
    }
    let ret = |bars: usize| -> f64 {
        if index >= bars {
            let previous = candles[index - bars].close;
            if previous > 0.0 && previous.is_finite() {
                (close / previous).ln()
            } else {
                0.0
            }
        } else {
            0.0
        }
    };
    let bar = &candles[index];
    let range = bar.high - bar.low;
    let body = (bar.close - bar.open) / close;
    let range_pct = range / close;
    let close_location = if range > 1e-12 {
        ((bar.close - bar.low) / range - 0.5).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let volumes: Vec<f64> = candles[index - 20..=index]
        .iter()
        .map(|c| c.volume.max(0.0).ln_1p())
        .collect();
    let volume_mean = mean(&volumes);
    let volume_sd = stddev(&volumes).max(1e-6);
    let volume_z = ((bar.volume.max(0.0).ln_1p() - volume_mean) / volume_sd).clamp(-5.0, 5.0);
    let total_flow = bar.buy_volume + bar.sell_volume;
    let flow_imbalance = if total_flow > 0.0 {
        ((bar.buy_volume - bar.sell_volume) / total_flow).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let closes: Vec<f64> = candles[index - 10..=index]
        .iter()
        .map(|c| c.close)
        .collect();
    let returns: Vec<f64> = closes
        .windows(2)
        .filter_map(|p| (p[0] > 0.0 && p[1] > 0.0).then(|| (p[1] / p[0]).ln()))
        .collect();
    let volatility_10 = stddev(&returns);
    let rsi_14 = (rsi(
        &candles[index - 20..=index]
            .iter()
            .map(|c| c.close)
            .collect::<Vec<_>>(),
        20,
        14,
    ) - 50.0)
        / 50.0;
    let sma20 = mean(
        &candles[index - 19..=index]
            .iter()
            .map(|c| c.close)
            .collect::<Vec<_>>(),
    );
    let trend_slope = if sma20 > 0.0 {
        (close / sma20 - 1.0).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    Some([
        ret(1),
        ret(3),
        ret(5),
        ret(10),
        body,
        range_pct,
        close_location,
        volume_z,
        flow_imbalance,
        volatility_10,
        rsi_14,
        trend_slope,
    ])
}

/// Build the latest feature vector for completed candles. Returns `None` when
/// there are not enough valid bars.
#[must_use]
pub fn latest_features(candles: &[Candle]) -> Option<[f64; FEATURE_COUNT]> {
    if candles.is_empty() {
        return None;
    }
    feature_at(candles, candles.len() - 1)
}

fn standardize(features: &[f64], means: &[f64], scales: &[f64]) -> Vec<f64> {
    features
        .iter()
        .zip(means.iter().zip(scales.iter()))
        .map(|(value, (m, s))| ((value - m) / s).clamp(-8.0, 8.0))
        .collect()
}

/// Predict from feature values with a trained model.
#[must_use]
pub fn predict(model: &TrainedSymbolModel, features: &[f64; FEATURE_COUNT]) -> ModelPrediction {
    let x = standardize(features, &model.feature_means, &model.feature_scales);
    let logistic_linear = model.bias
        + model
            .weights
            .iter()
            .zip(x.iter())
            .map(|(w, v)| w * v)
            .sum::<f64>();
    let logistic_probability_up = sigmoid(logistic_linear);

    let mut mlp_linear = model.mlp_out_bias;
    for (hidden, bias) in model.mlp_hidden_bias.iter().enumerate() {
        let activation = x
            .iter()
            .zip(model.mlp_hidden_weights.get(hidden).into_iter().flatten())
            .map(|(v, w)| v * w)
            .sum::<f64>()
            + bias;
        mlp_linear += model.mlp_out_weights.get(hidden).copied().unwrap_or(0.0) * activation.tanh();
    }
    let mlp_probability_up = sigmoid(mlp_linear);
    let probability_up = ((logistic_probability_up + mlp_probability_up) / 2.0).clamp(0.0, 1.0);

    let edge = probability_up - 0.5;
    let direction = if edge > 0.05 {
        1
    } else if edge < -0.05 {
        -1
    } else {
        0
    };
    let strength = (edge.abs() * 2.0).clamp(0.0, 1.0);
    let mut cluster = 0usize;
    let mut anomaly_score = f64::INFINITY;
    for (index, centroid) in model.centroids.iter().enumerate() {
        let distance = x
            .iter()
            .zip(centroid.iter())
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>()
            .sqrt();
        if distance < anomaly_score {
            anomaly_score = distance;
            cluster = index;
        }
    }
    if !anomaly_score.is_finite() {
        anomaly_score = 0.0;
    }
    ModelPrediction {
        probability_up,
        logistic_probability_up,
        mlp_probability_up,
        direction,
        strength,
        cluster,
        anomaly_score,
    }
}

/// Pair each completed fine return with the most recently completed four-bar
/// return. Coarse boundaries are aligned to UTC and never use a forming bar.
#[must_use]
pub fn paired_returns(candles: &[Candle]) -> (Vec<f64>, Vec<f64>) {
    use std::collections::BTreeMap;
    let Some(first) = candles.first() else {
        return (Vec::new(), Vec::new());
    };
    let step = first.timeframe.nanos();
    let Some(coarse) = step.checked_mul(4).filter(|v| *v > 0) else {
        return (Vec::new(), Vec::new());
    };
    let closes: BTreeMap<_, _> = candles
        .iter()
        .filter(|c| c.timeframe == first.timeframe)
        .map(|c| (c.open_time.saturating_add(step), c.close))
        .collect();
    let mut high = Vec::new();
    let mut low = Vec::new();
    for (&time, &close) in &closes {
        let boundary = time - time.rem_euclid(coarse);
        let (Some(previous), Some(h), Some(hprev)) = (
            closes.get(&time.saturating_sub(step)),
            closes.get(&boundary),
            closes.get(&boundary.saturating_sub(coarse)),
        ) else {
            continue;
        };
        if [close, *previous, *h, *hprev]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        {
            high.push((h / hprev).ln());
            low.push((close / previous).ln());
        }
    }
    let start = high.len().saturating_sub(1200);
    (high[start..].to_vec(), low[start..].to_vec())
}

/// Train a new per-symbol model from completed candles. The caller stores it in the
/// registry after persisting it if desired.
pub fn train_symbol_model(
    symbol: &str,
    timeframe: &str,
    candles: &[Candle],
    config: &TrainingConfig,
    trained_at_ns: i64,
) -> Result<TrainedSymbolModel, String> {
    let horizon = config.horizon.clamp(1, 50);
    let epochs = config.epochs.clamp(5, 1000);
    let lr = config.learning_rate.clamp(1e-5, 1.0);
    let l2 = config.l2.clamp(0.0, 1.0);
    let train_fraction = config.train_fraction.clamp(0.5, 0.9);
    let mut x_rows: Vec<[f64; FEATURE_COUNT]> = Vec::new();
    let mut y_rows: Vec<f64> = Vec::new();
    let mut indices = Vec::new();
    let mut warnings = Vec::new();
    if candles.len() < MIN_TRAIN_SAMPLES + 21 + horizon {
        return Err(format!(
            "insufficient candles for training: {} < {}",
            candles.len(),
            MIN_TRAIN_SAMPLES + 21 + horizon
        ));
    }
    for index in 20..candles.len().saturating_sub(horizon) {
        let Some(features) = feature_at(candles, index) else {
            continue;
        };
        let now = candles[index].close;
        let future = candles[index + horizon].close;
        if now <= 0.0 || future <= 0.0 || !now.is_finite() || !future.is_finite() {
            continue;
        }
        let forward = (future / now).ln();
        indices.push(index);
        x_rows.push(features);
        y_rows.push(if forward > 0.0 { 1.0 } else { 0.0 });
    }
    if x_rows.len() < MIN_TRAIN_SAMPLES {
        return Err(format!(
            "too few valid training samples: {} < {MIN_TRAIN_SAMPLES}",
            x_rows.len()
        ));
    }
    let split = ((x_rows.len() as f64) * train_fraction).round() as usize;
    let split = split.clamp(MIN_TRAIN_SAMPLES / 2, x_rows.len().saturating_sub(8));
    let train_end = split.saturating_sub(horizon).max(1);
    let train_x = &x_rows[..train_end];
    let train_y = &y_rows[..train_end];
    let holdout_x = &x_rows[split..];
    let holdout_y = &y_rows[split..];

    let mut feature_means = vec![0.0; FEATURE_COUNT];
    let mut feature_scales = vec![1.0; FEATURE_COUNT];
    for (feature, mean_slot) in feature_means.iter_mut().enumerate() {
        let column: Vec<f64> = train_x.iter().map(|row| row[feature]).collect();
        *mean_slot = mean(&column);
        feature_scales[feature] = stddev(&column).max(1e-6);
    }
    let standardize_rows = |rows: &[[f64; FEATURE_COUNT]]| -> Vec<[f64; FEATURE_COUNT]> {
        rows.iter()
            .map(|row| {
                let mut out = [0.0; FEATURE_COUNT];
                for f in 0..FEATURE_COUNT {
                    out[f] = ((row[f] - feature_means[f]) / feature_scales[f]).clamp(-8.0, 8.0);
                }
                out
            })
            .collect()
    };
    let train_std = standardize_rows(train_x);
    let holdout_std = standardize_rows(holdout_x);

    // Logistic regression (batch gradient descent).
    let mut weights = vec![0.0; FEATURE_COUNT];
    let mut bias = 0.0;
    for _ in 0..epochs {
        let mut grad_w = vec![0.0; FEATURE_COUNT];
        let mut grad_b = 0.0;
        for (row, y) in train_std.iter().zip(train_y.iter()) {
            let linear = bias
                + row
                    .iter()
                    .zip(weights.iter())
                    .map(|(v, w)| v * w)
                    .sum::<f64>();
            let error = sigmoid(linear) - y;
            grad_b += error;
            for f in 0..FEATURE_COUNT {
                grad_w[f] += error * row[f];
            }
        }
        let n = train_std.len() as f64;
        bias -= lr * grad_b / n;
        for f in 0..FEATURE_COUNT {
            weights[f] -= lr * (grad_w[f] / n + l2 * weights[f]);
        }
    }

    // One-hidden-layer MLP with deterministic initialization.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_weight = |scale: f64| -> f64 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let unit = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
        (unit * 2.0 - 1.0) * scale
    };
    let mut hidden_weights = vec![vec![0.0; FEATURE_COUNT]; HIDDEN_UNITS];
    let mut hidden_bias = vec![0.0; HIDDEN_UNITS];
    let mut out_weights = vec![0.0; HIDDEN_UNITS];
    let mut out_bias = 0.0;
    for h in 0..HIDDEN_UNITS {
        for f in 0..FEATURE_COUNT {
            hidden_weights[h][f] = next_weight(0.25);
        }
        out_weights[h] = next_weight(0.25);
    }
    for _ in 0..epochs.min(160) {
        let mut g_hw = vec![vec![0.0; FEATURE_COUNT]; HIDDEN_UNITS];
        let mut g_hb = vec![0.0; HIDDEN_UNITS];
        let mut g_ow = vec![0.0; HIDDEN_UNITS];
        let mut g_ob = 0.0;
        for (row, y) in train_std.iter().zip(train_y.iter()) {
            let mut hidden = [0.0; HIDDEN_UNITS];
            for h in 0..HIDDEN_UNITS {
                hidden[h] = (hidden_bias[h]
                    + hidden_weights[h]
                        .iter()
                        .zip(row.iter())
                        .map(|(w, v)| w * v)
                        .sum::<f64>())
                .tanh();
            }
            let out_linear = out_bias
                + out_weights
                    .iter()
                    .zip(hidden.iter())
                    .map(|(w, h)| w * h)
                    .sum::<f64>();
            let error = sigmoid(out_linear) - y;
            g_ob += error;
            for h in 0..HIDDEN_UNITS {
                g_ow[h] += error * hidden[h];
                let hidden_error = error * out_weights[h] * (1.0 - hidden[h] * hidden[h]);
                g_hb[h] += hidden_error;
                for f in 0..FEATURE_COUNT {
                    g_hw[h][f] += hidden_error * row[f];
                }
            }
        }
        let n = train_std.len() as f64;
        out_bias -= lr * g_ob / n;
        for h in 0..HIDDEN_UNITS {
            out_weights[h] -= lr * (g_ow[h] / n + l2 * out_weights[h]);
            hidden_bias[h] -= lr * g_hb[h] / n;
            for f in 0..FEATURE_COUNT {
                hidden_weights[h][f] -= lr * (g_hw[h][f] / n + l2 * hidden_weights[h][f]);
            }
        }
    }

    // K-means centroids over standardized training features.
    let mut centroids: Vec<Vec<f64>> = Vec::new();
    for k in 0..CLUSTERS {
        let index = ((k * train_std.len()) / CLUSTERS).min(train_std.len() - 1);
        centroids.push(train_std[index].to_vec());
    }
    for _ in 0..12 {
        let mut sums = vec![vec![0.0; FEATURE_COUNT]; CLUSTERS];
        let mut counts = vec![0usize; CLUSTERS];
        for row in &train_std {
            let mut best = 0usize;
            let mut best_distance = f64::INFINITY;
            for (k, centroid) in centroids.iter().enumerate() {
                let distance = centroid
                    .iter()
                    .zip(row.iter())
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f64>();
                if distance < best_distance {
                    best_distance = distance;
                    best = k;
                }
            }
            counts[best] += 1;
            for f in 0..FEATURE_COUNT {
                sums[best][f] += row[f];
            }
        }
        for k in 0..CLUSTERS {
            if counts[k] > 0 {
                for f in 0..FEATURE_COUNT {
                    centroids[k][f] = sums[k][f] / counts[k] as f64;
                }
            }
        }
    }

    let evaluate = |rows: &[[f64; FEATURE_COUNT]], ys: &[f64]| -> f64 {
        if rows.is_empty() {
            return 0.0;
        }
        let mut correct = 0usize;
        for (row, y) in rows.iter().zip(ys.iter()) {
            let logistic_linear = bias
                + row
                    .iter()
                    .zip(weights.iter())
                    .map(|(v, w)| v * w)
                    .sum::<f64>();
            let logistic = sigmoid(logistic_linear);
            let mut out_linear = out_bias;
            for h in 0..HIDDEN_UNITS {
                let hidden = (hidden_bias[h]
                    + hidden_weights[h]
                        .iter()
                        .zip(row.iter())
                        .map(|(w, v)| w * v)
                        .sum::<f64>())
                .tanh();
                out_linear += out_weights[h] * hidden;
            }
            let mlp = sigmoid(out_linear);
            let predicted = if (logistic + mlp) / 2.0 >= 0.5 {
                1.0
            } else {
                0.0
            };
            if (predicted - y).abs() < 0.5 {
                correct += 1;
            }
        }
        correct as f64 / rows.len() as f64
    };
    let train_accuracy = evaluate(&train_std, train_y);
    let holdout_accuracy = evaluate(&holdout_std, holdout_y);
    let up_rate = mean(train_y);
    if holdout_accuracy < 0.5 {
        warnings.push(
            "holdout accuracy is at or below coin-flip; treat predictions with caution".to_string(),
        );
    }
    if up_rate < 0.15 || up_rate > 0.85 {
        warnings.push("training labels are strongly imbalanced".to_string());
    }
    warnings
        .push("trained on OHLCV history only; no live outcomes or transaction costs".to_string());

    let hierarchical_hmm = indices.get(train_end.saturating_sub(1)).and_then(|last| {
        let (high, low) = paired_returns(&candles[..=*last]);
        let config = hierarchical_intelligence::HierarchicalHmmConfig {
            iterations: 12,
            ..Default::default()
        };
        hierarchical_intelligence::fit_hierarchical_hmm(&high, &low, &config).map(|r| r.model)
    });
    let model = TrainedSymbolModel {
        symbol: symbol.trim().to_ascii_uppercase(),
        timeframe: timeframe.trim().to_ascii_lowercase(),
        horizon,
        feature_names: FEATURE_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
        feature_means,
        feature_scales,
        weights,
        bias,
        mlp_hidden_weights: hidden_weights,
        mlp_hidden_bias: hidden_bias,
        mlp_out_weights: out_weights,
        mlp_out_bias: out_bias,
        centroids,
        samples: train_std.len(),
        holdout_samples: holdout_std.len(),
        train_up_rate: up_rate,
        train_accuracy,
        holdout_accuracy,
        hierarchical_hmm,
        version: "v1".to_string(),
        trained_at_ns,
        warnings,
    };
    Ok(model)
}

/// Rebuild a model from stored JSON and place it into the registry.
pub fn load_model_json(value: &serde_json::Value) -> Result<TrainedSymbolModel, String> {
    let model: TrainedSymbolModel = serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid trained model JSON: {error}"))?;
    if model.weights.len() != FEATURE_COUNT
        || model.feature_means.len() != FEATURE_COUNT
        || model.feature_scales.len() != FEATURE_COUNT
        || model.mlp_hidden_weights.len() != HIDDEN_UNITS
        || model
            .mlp_hidden_weights
            .iter()
            .any(|w| w.len() != FEATURE_COUNT || w.iter().any(|v| !v.is_finite()))
        || model.mlp_hidden_bias.len() != HIDDEN_UNITS
        || model.mlp_out_weights.len() != HIDDEN_UNITS
        || model
            .feature_scales
            .iter()
            .any(|v| !v.is_finite() || *v <= 0.0)
        || model
            .weights
            .iter()
            .chain(&model.feature_means)
            .chain(&model.mlp_hidden_bias)
            .chain(&model.mlp_out_weights)
            .any(|v| !v.is_finite())
        || !model.bias.is_finite()
        || !model.mlp_out_bias.is_finite()
        || model
            .centroids
            .iter()
            .any(|c| c.len() != FEATURE_COUNT || c.iter().any(|v| !v.is_finite()))
    {
        return Err("trained model has an unsupported feature size".to_string());
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::types::Timeframe;

    fn candles(n: usize) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let base = 100.0 + (i as f64 * 0.05).sin() * 2.0 + i as f64 * 0.02;
                let open = base;
                let close = base + ((i % 5) as f64 - 2.0) * 0.1;
                Candle {
                    symbol: "TESTUSDT".into(),
                    timeframe: Timeframe::M15,
                    open_time: i as i64 * 900_000_000_000,
                    open,
                    high: open.max(close) + 0.4,
                    low: open.min(close) - 0.4,
                    close,
                    volume: 100.0 + (i % 7) as f64 * 10.0,
                    buy_volume: 60.0,
                    sell_volume: 40.0,
                }
            })
            .collect()
    }

    #[test]
    fn trains_predicts_and_registers_model() {
        let data = candles(400);
        let config = TrainingConfig {
            epochs: 20,
            ..TrainingConfig::default()
        };
        let model = train_symbol_model("TESTUSDT", "15m", &data, &config, 123).expect("train");
        assert_eq!(model.symbol, "TESTUSDT");
        assert!(model.samples > 100);
        assert!(model.holdout_samples > 10);
        assert!(model.train_accuracy.is_finite());
        store_model(model.clone());
        assert!(get_model("TESTUSDT", Some("15m")).is_some());
        let features = latest_features(&data).expect("features");
        let prediction = predict(&model, &features);
        assert!(prediction.probability_up.is_finite());
        assert!((0.0..=1.0).contains(&prediction.probability_up));
        assert!(prediction.strength >= 0.0 && prediction.strength <= 1.0);
    }

    #[test]
    fn rejects_too_few_candles() {
        let data = candles(30);
        let error = train_symbol_model("TESTUSDT", "15m", &data, &TrainingConfig::default(), 0)
            .expect_err("must reject");
        assert!(error.contains("insufficient"));
    }
}
