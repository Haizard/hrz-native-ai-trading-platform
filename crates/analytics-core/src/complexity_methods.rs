//! Rough volatility, multifractal scaling, recurrence quantification and
//! cross-market network transmission.
//!
//! Every estimator is closed-form and deterministic. They measure structure in
//! supplied series; none is a fitted model or a trading signal.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::research_methods::transfer_entropy;
use crate::types::{Candle, Trade};

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

fn stddev(values: &[f64]) -> f64 {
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

fn log_returns(closes: &[f64]) -> Vec<f64> {
    closes
        .windows(2)
        .filter(|pair| pair[0] > 0.0 && pair[1].is_finite())
        .map(|pair| (pair[1] / pair[0]).ln())
        .collect()
}

/// Rough-volatility evidence from a deterministic fractional kernel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoughVolatilityReport {
    /// Estimated Hurst exponent of absolute returns.
    pub hurst: f64,
    /// Kernel-weighted log volatility at the newest bar.
    pub rough_sigma: f64,
    /// Short-window realized volatility.
    pub realized_sigma: f64,
    /// Ratio of rough to realized volatility.
    pub rough_ratio: f64,
}

/// Estimate rough volatility using a fixed power-law kernel on squared returns.
#[must_use]
pub fn rough_volatility(returns: &[f64], hurst: f64) -> Option<RoughVolatilityReport> {
    if returns.len() < 40 || !hurst.is_finite() || !(0.0..1.0).contains(&hurst) {
        return None;
    }
    let exponent = hurst - 0.5;
    let mut weighted = 0.0;
    let mut weights = 0.0;
    for (lag, value) in returns.iter().rev().enumerate() {
        let weight = (lag as f64 + 1.0).powf(exponent);
        weighted += weight * value * value;
        weights += weight;
    }
    if weights <= 0.0 {
        return None;
    }
    let rough_sigma = (weighted / weights).sqrt();
    let short = &returns[returns.len().saturating_sub(20)..];
    let realized_sigma = stddev(short);
    Some(RoughVolatilityReport {
        hurst,
        rough_sigma,
        realized_sigma,
        rough_ratio: rough_sigma / realized_sigma.max(1e-12),
    })
}

/// Multifractal evidence from generalized Hurst exponents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultifractalReport {
    /// Generalized Hurst exponents keyed by moment q.
    pub exponents: BTreeMap<String, f64>,
    /// Width of the singularity spectrum, `h(q_min) - h(q_max)`.
    pub spectrum_width: f64,
    /// Explicit limitation.
    pub limitation: String,
}

/// Multifractal DFA-style scaling over aggregation windows.
///
/// For each moment q this regresses log fluctuation against log window. The
/// spread across q is the multifractal signature; a constant h(q) means a
/// monofractal series.
#[must_use]
pub fn multifractal_exponents(
    values: &[f64],
    moments: &[f64],
    min_window: usize,
    max_window: usize,
) -> Option<MultifractalReport> {
    if values.len() < max_window.saturating_mul(2)
        || min_window < 2
        || max_window <= min_window
        || moments.is_empty()
    {
        return None;
    }
    let mut exponents = BTreeMap::new();
    for q in moments {
        let mut points = Vec::new();
        let mut window = min_window;
        while window <= max_window {
            let count = values.len() / window;
            let mut fluctuations = Vec::with_capacity(count);
            for chunk in values.chunks_exact(window) {
                let average = mean(chunk);
                let variance = chunk
                    .iter()
                    .map(|value| (value - average).powi(2))
                    .sum::<f64>()
                    / window as f64;
                fluctuations.push(variance.sqrt());
            }
            if fluctuations.len() >= 2 {
                let fluctuation = fluctuations.iter().map(|value| value.powf(*q)).sum::<f64>()
                    / fluctuations.len() as f64;
                if fluctuation > 0.0 && fluctuation.is_finite() {
                    points.push(((window as f64).ln(), fluctuation.ln() / *q));
                }
            }
            window *= 2;
        }
        if points.len() < 2 {
            return None;
        }
        let n = points.len() as f64;
        let sx: f64 = points.iter().map(|point| point.0).sum();
        let sy: f64 = points.iter().map(|point| point.1).sum();
        let sxx: f64 = points.iter().map(|point| point.0 * point.0).sum();
        let sxy: f64 = points.iter().map(|point| point.0 * point.1).sum();
        let denominator = n * sxx - sx * sx;
        if denominator.abs() < f64::EPSILON {
            return None;
        }
        exponents.insert(format!("q={q}"), (n * sxy - sx * sy) / denominator);
    }
    let low = moments.iter().copied().fold(f64::INFINITY, f64::min);
    let high = moments.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let width = (exponents[&format!("q={low}")] - exponents[&format!("q={high}")]).abs();
    Some(MultifractalReport {
        exponents,
        spectrum_width: width,
        limitation: "scaling estimate on a finite window; no significance test".to_string(),
    })
}

/// Recurrence quantification metrics of a delay embedding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecurrenceReport {
    /// Recurrence rate.
    pub recurrence_rate: f64,
    /// Determinism: share of recurrent pairs on diagonal lines.
    pub determinism: f64,
    /// Laminarity: share of recurrent pairs on vertical lines.
    pub laminarity: f64,
    /// Mean diagonal line length.
    pub mean_diagonal_length: f64,
}

/// Full recurrence quantification at one threshold.
#[must_use]
pub fn recurrence_quantification(
    values: &[f64],
    embedding: usize,
    delay: usize,
    threshold: f64,
) -> Option<RecurrenceReport> {
    if embedding == 0 || delay == 0 || threshold <= 0.0 {
        return None;
    }
    let count = values.len().saturating_sub((embedding - 1) * delay);
    if count < 20 {
        return None;
    }
    let states: Vec<Vec<f64>> = (0..count)
        .map(|start| {
            (0..embedding)
                .map(|lag| values[start + lag * delay])
                .collect()
        })
        .collect();
    let mut matrix = vec![vec![false; count]; count];
    let mut recurrent = 0usize;
    let mut pairs = 0usize;
    for i in 0..count {
        for j in i + 1..count {
            let distance = states[i]
                .iter()
                .zip(&states[j])
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                .sqrt();
            pairs += 1;
            if distance <= threshold {
                matrix[i][j] = true;
                matrix[j][i] = true;
                recurrent += 1;
            }
        }
    }
    if pairs == 0 {
        return None;
    }
    let mut diagonal_points = 0usize;
    let mut diagonal_lines = 0usize;
    let mut diagonal_lengths = Vec::new();
    for offset in 1..count {
        let mut length = 0usize;
        for i in 0..count - offset {
            if matrix[i][i + offset] {
                length += 1;
                diagonal_points += 1;
            } else if length > 0 {
                diagonal_lines += 1;
                diagonal_lengths.push(length);
                length = 0;
            }
        }
        if length > 0 {
            diagonal_lines += 1;
            diagonal_lengths.push(length);
        }
    }
    let mut vertical_points = 0usize;
    let mut vertical_lines = 0usize;
    for column in 0..count {
        let mut length = 0usize;
        for row in 0..count {
            if matrix[row][column] {
                length += 1;
                vertical_points += 1;
            } else if length > 0 {
                vertical_lines += 1;
                length = 0;
            }
        }
        if length > 0 {
            vertical_lines += 1;
        }
    }
    let mean_diagonal_length = if diagonal_lines == 0 {
        0.0
    } else {
        diagonal_lengths.iter().sum::<usize>() as f64 / diagonal_lines as f64
    };
    Some(RecurrenceReport {
        recurrence_rate: recurrent as f64 / pairs as f64,
        determinism: diagonal_points as f64 / (recurrent * 2) as f64,
        laminarity: vertical_points as f64 / (recurrent * 2) as f64,
        mean_diagonal_length,
    })
}

/// Directed information-transmission edge between two instruments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransmissionEdge {
    /// Source symbol.
    pub from: String,
    /// Target symbol.
    pub to: String,
    /// Transfer entropy in bits.
    pub transfer_entropy: f64,
    /// Sample count behind the estimate.
    pub samples: usize,
}

/// Build a directed transfer-entropy network from aligned instrument series.
#[must_use]
pub fn market_network(series: &[(&str, &[Candle])], bins: usize) -> Vec<TransmissionEdge> {
    let mut edges = Vec::new();
    for (from_index, (from_symbol, from_candles)) in series.iter().enumerate() {
        for (to_index, (to_symbol, to_candles)) in series.iter().enumerate() {
            if from_index == to_index {
                continue;
            }
            let count = from_candles.len().min(to_candles.len()).saturating_sub(1);
            if count < 30 {
                continue;
            }
            let from_returns = log_returns(
                &from_candles[..=count]
                    .iter()
                    .map(|c| c.close)
                    .collect::<Vec<_>>(),
            );
            let to_returns = log_returns(
                &to_candles[..=count]
                    .iter()
                    .map(|c| c.close)
                    .collect::<Vec<_>>(),
            );
            let n = from_returns.len().min(to_returns.len());
            if let Some(te) = transfer_entropy(&from_returns[..n], &to_returns[..n], bins) {
                edges.push(TransmissionEdge {
                    from: (*from_symbol).to_string(),
                    to: (*to_symbol).to_string(),
                    transfer_entropy: te,
                    samples: n,
                });
            }
        }
    }
    edges
}

/// Fixed Hawkes-kernel settings; no parameters are fit from market data.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HawkesConfig {
    /// Baseline event intensity per bar.
    pub baseline_per_bar: f64,
    /// Added intensity immediately after an observed event.
    pub excitation: f64,
    /// Exponential decay per bar.
    pub decay_per_bar: f64,
    /// Quantile used to define jump events from absolute returns.
    pub event_quantile: f64,
}

impl Default for HawkesConfig {
    fn default() -> Self {
        Self {
            baseline_per_bar: 0.05,
            excitation: 0.08,
            decay_per_bar: 0.8,
            event_quantile: 0.9,
        }
    }
}

/// Self-exciting event intensity based on a fixed exponential kernel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HawkesReport {
    /// Number of jumps identified by the empirical threshold.
    pub event_count: usize,
    /// Absolute-return threshold used to identify events.
    pub event_threshold: f64,
    /// Baseline intensity per bar.
    pub baseline_per_bar: f64,
    /// Intensity at the newest completed bar.
    pub current_intensity_per_bar: f64,
    /// Share of current intensity contributed by prior events.
    pub excitation_share: f64,
    /// Integrated fixed-kernel branching ratio.
    pub branching_ratio: f64,
    /// This is a fixed-kernel diagnostic, not a fitted point-process model.
    pub limitation: String,
}

/// Fixed settings for a trade-timestamp Hawkes-style diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HawkesEventConfig {
    /// Baseline event intensity, per second.
    pub baseline_per_second: f64,
    /// Added intensity immediately after an event, per second.
    pub excitation_per_second: f64,
    /// Exponential decay rate, per second.
    pub decay_per_second: f64,
    /// Trade-size quantile used to define events.
    pub size_quantile: f64,
    /// Minimum observed trades required for the empirical threshold.
    pub min_trades: usize,
}

impl Default for HawkesEventConfig {
    fn default() -> Self {
        Self {
            baseline_per_second: 0.02,
            excitation_per_second: 0.04,
            decay_per_second: 0.1,
            size_quantile: 0.9,
            min_trades: 30,
        }
    }
}

/// Trade-timestamp self-excitation summary using a fixed exponential kernel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HawkesEventReport {
    /// Number of valid trades examined.
    pub trade_count: usize,
    /// Number of trades larger than the empirical size threshold.
    pub event_count: usize,
    /// Strict event-size threshold in base-asset quantity.
    pub event_threshold_quantity: f64,
    /// Timestamp at which intensity was evaluated, in unix nanoseconds.
    pub as_of_timestamp: i64,
    /// Baseline intensity, per second.
    pub baseline_per_second: f64,
    /// Intensity at the newest trade timestamp, per second.
    pub current_intensity_per_second: f64,
    /// Share of current intensity contributed by prior events.
    pub excitation_share: f64,
    /// Fixed-kernel branching ratio.
    pub branching_ratio: f64,
    /// Explicit limitation of the diagnostic.
    pub limitation: String,
}

/// Calculate event intensity from actual trade timestamps.
///
/// The event-size threshold is empirical, but baseline and kernel parameters
/// are fixed inputs. This is a univariate descriptive diagnostic, not a fitted
/// multivariate Hawkes model or a causal claim.
#[must_use]
pub fn hawkes_from_trades(
    trades: &[Trade],
    config: &HawkesEventConfig,
) -> Option<HawkesEventReport> {
    if trades.len() < config.min_trades
        || config.min_trades < 2
        || !config.baseline_per_second.is_finite()
        || config.baseline_per_second <= 0.0
        || !config.excitation_per_second.is_finite()
        || config.excitation_per_second < 0.0
        || !config.decay_per_second.is_finite()
        || config.decay_per_second <= 0.0
        || !config.size_quantile.is_finite()
        || !(0.5..1.0).contains(&config.size_quantile)
        || trades.iter().any(|trade| {
            trade.timestamp < 0
                || !trade.price.is_finite()
                || trade.price <= 0.0
                || !trade.quantity.is_finite()
                || trade.quantity <= 0.0
        })
    {
        return None;
    }
    let branching_ratio = config.excitation_per_second / config.decay_per_second;
    if !branching_ratio.is_finite() || branching_ratio >= 1.0 {
        return None;
    }

    let mut quantities: Vec<_> = trades.iter().map(|trade| trade.quantity).collect();
    quantities.sort_by(f64::total_cmp);
    let threshold_index = ((quantities.len() - 1) as f64 * config.size_quantile).floor() as usize;
    let event_threshold_quantity = quantities[threshold_index];
    let mut events: Vec<i64> = trades
        .iter()
        .filter(|trade| trade.quantity > event_threshold_quantity)
        .map(|trade| trade.timestamp)
        .collect();
    if events.is_empty() {
        return None;
    }
    events.sort_unstable();
    let as_of_timestamp = trades.iter().map(|trade| trade.timestamp).max()?;
    let excitation = events
        .iter()
        .filter(|timestamp| **timestamp <= as_of_timestamp)
        .map(|timestamp| {
            let elapsed_seconds =
                as_of_timestamp.saturating_sub(*timestamp) as f64 / 1_000_000_000.0;
            config.excitation_per_second * (-config.decay_per_second * elapsed_seconds).exp()
        })
        .sum::<f64>();
    let current_intensity_per_second = config.baseline_per_second + excitation;

    Some(HawkesEventReport {
        trade_count: trades.len(),
        event_count: events.len(),
        event_threshold_quantity,
        as_of_timestamp,
        baseline_per_second: config.baseline_per_second,
        current_intensity_per_second,
        excitation_share: (excitation / current_intensity_per_second).clamp(0.0, 1.0),
        branching_ratio,
        limitation: "fixed univariate exponential kernel over timestamped large trades; threshold is empirical, parameters are not fitted, and this is not causal evidence".to_string(),
    })
}

/// Estimate current self-exciting intensity from candle-return event times.
///
/// The threshold is an empirical quantile, while baseline and kernel
/// parameters are fixed caller inputs. This avoids fitting a Hawkes model;
/// the result remains a descriptive event-clustering diagnostic.
#[must_use]
pub fn hawkes_from_returns(returns: &[f64], config: &HawkesConfig) -> Option<HawkesReport> {
    if returns.len() < 30
        || returns.iter().any(|value| !value.is_finite())
        || !config.baseline_per_bar.is_finite()
        || config.baseline_per_bar <= 0.0
        || !config.excitation.is_finite()
        || config.excitation < 0.0
        || !config.decay_per_bar.is_finite()
        || config.decay_per_bar <= 0.0
        || !config.event_quantile.is_finite()
        || !(0.5..1.0).contains(&config.event_quantile)
    {
        return None;
    }
    let kernel_mass = 1.0 - (-config.decay_per_bar).exp();
    let branching_ratio = config.excitation / kernel_mass;
    if !branching_ratio.is_finite() || branching_ratio >= 1.0 {
        return None;
    }
    let mut magnitudes: Vec<f64> = returns.iter().map(|value| value.abs()).collect();
    magnitudes.sort_by(f64::total_cmp);
    let threshold_index = ((magnitudes.len() - 1) as f64 * config.event_quantile).floor() as usize;
    let event_threshold = magnitudes[threshold_index];
    if event_threshold <= 0.0 {
        return None;
    }
    let event_indices: Vec<usize> = returns
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (value.abs() > event_threshold).then_some(index))
        .collect();
    if event_indices.is_empty() {
        return None;
    }
    let current_bar = returns.len() - 1;
    let excitation = event_indices
        .iter()
        .map(|event| {
            config.excitation * (-config.decay_per_bar * (current_bar - event) as f64).exp()
        })
        .sum::<f64>();
    let current_intensity_per_bar = config.baseline_per_bar + excitation;
    Some(HawkesReport {
        event_count: event_indices.len(),
        event_threshold,
        baseline_per_bar: config.baseline_per_bar,
        current_intensity_per_bar,
        excitation_share: (excitation / current_intensity_per_bar).clamp(0.0, 1.0),
        branching_ratio,
        limitation: "fixed exponential kernel over OHLC-derived jumps; no fitted parameters"
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Timeframe;

    fn series(up: bool, count: usize) -> Vec<f64> {
        (0..count)
            .map(|i| {
                (if up {
                    100.0 + i as f64 * 0.5
                } else {
                    200.0 - i as f64 * 0.5
                }) + (i % 7) as f64 * 0.1
            })
            .collect()
    }

    fn candles(up: bool, count: usize) -> Vec<Candle> {
        series(up, count)
            .into_iter()
            .enumerate()
            .map(|(i, close)| Candle {
                symbol: "TEST".to_string(),
                timeframe: Timeframe::M1,
                open_time: i as i64 * 60_000_000_000,
                open: close - 0.1,
                high: close + 0.3,
                low: close - 0.3,
                close,
                volume: 10.0,
                buy_volume: if up { 7.0 } else { 3.0 },
                sell_volume: if up { 3.0 } else { 7.0 },
            })
            .collect()
    }

    #[test]
    fn rough_volatility_is_finite_and_bounded_ratio() {
        let returns = log_returns(&series(true, 100));
        let report = rough_volatility(&returns, 0.4).unwrap();
        assert!(report.rough_sigma >= 0.0 && report.rough_sigma.is_finite());
        assert!(report.rough_ratio >= 0.0 && report.rough_ratio.is_finite());
        assert!(rough_volatility(&returns, 1.2).is_none());
    }

    #[test]
    fn multifractal_exponents_are_finite() {
        let report = multifractal_exponents(&series(true, 256), &[1.0, 2.0, 3.0], 2, 16).unwrap();
        assert_eq!(report.exponents.len(), 3);
        assert!(report.exponents.values().all(|value| value.is_finite()));
        assert!(report.spectrum_width >= 0.0);
    }

    #[test]
    fn recurrence_metrics_are_bounded() {
        let report = recurrence_quantification(&series(true, 80), 2, 1, 1.0).unwrap();
        assert!((0.0..=1.0).contains(&report.recurrence_rate));
        assert!((0.0..=1.0).contains(&report.determinism));
        assert!((0.0..=1.0).contains(&report.laminarity));
        assert!(report.mean_diagonal_length >= 0.0);
    }

    #[test]
    fn market_network_has_one_edge_per_directed_pair() {
        let up = candles(true, 80);
        let down = candles(false, 80);
        let edges = market_network(&[("UP", &up), ("DOWN", &down)], 4);
        assert_eq!(edges.len(), 2);
        assert!(edges
            .iter()
            .all(|edge| edge.transfer_entropy >= 0.0 && edge.samples > 0));
    }

    #[test]
    fn hawkes_diagnostic_uses_fixed_stable_parameters_and_reports_events() {
        let mut returns = vec![0.001; 80];
        for index in [70, 72, 74, 76, 78] {
            returns[index] = 0.03;
        }
        let report = hawkes_from_returns(&returns, &HawkesConfig::default()).unwrap();
        assert!(report.event_count >= 5);
        assert!(report.current_intensity_per_bar > report.baseline_per_bar);
        assert!((0.0..1.0).contains(&report.branching_ratio));
        assert!(report.limitation.contains("no fitted parameters"));
    }

    #[test]
    fn hawkes_rejects_an_unstable_kernel() {
        let returns: Vec<f64> = (0..80).map(|index| (index % 7) as f64 * 0.001).collect();
        let config = HawkesConfig {
            excitation: 2.0,
            ..HawkesConfig::default()
        };
        assert!(hawkes_from_returns(&returns, &config).is_none());
    }

    fn trade(timestamp: i64, quantity: f64) -> crate::types::Trade {
        crate::types::Trade {
            symbol: "TEST".to_string(),
            trade_id: timestamp as u64,
            price: 100.0,
            quantity,
            is_buyer_maker: false,
            timestamp,
        }
    }

    #[test]
    fn trade_hawkes_uses_exact_time_decay_for_large_trade_events() {
        let mut trades: Vec<_> = (0..40)
            .map(|index| trade(index * 1_000_000_000, 1.0))
            .collect();
        trades[34].quantity = 10.0;
        trades[36].quantity = 10.0;
        trades[38].quantity = 10.0;
        let clustered = hawkes_from_trades(&trades, &HawkesEventConfig::default()).unwrap();

        trades[34].timestamp = 1_000_000_000;
        trades[36].timestamp = 2_000_000_000;
        trades[38].timestamp = 3_000_000_000;
        let older_events = hawkes_from_trades(&trades, &HawkesEventConfig::default()).unwrap();

        assert_eq!(clustered.event_count, 3);
        assert!(clustered.current_intensity_per_second > older_events.current_intensity_per_second);
        assert!(clustered.current_intensity_per_second > clustered.baseline_per_second);
        assert!(clustered.limitation.contains("parameters are not fitted"));
    }

    #[test]
    fn trade_hawkes_rejects_invalid_or_unstable_inputs() {
        let trades: Vec<_> = (0..40)
            .map(|index| trade(index * 1_000_000_000, 1.0))
            .collect();
        assert!(hawkes_from_trades(&trades, &HawkesEventConfig::default()).is_none());

        let config = HawkesEventConfig {
            excitation_per_second: 0.2,
            ..HawkesEventConfig::default()
        };
        let mut events = trades;
        events[35].quantity = 10.0;
        events[38].quantity = 12.0;
        assert!(hawkes_from_trades(&events, &config).is_none());
    }
}
