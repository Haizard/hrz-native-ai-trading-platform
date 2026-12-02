//! Deterministic lagged conditional-independence screening.
//!
//! The resulting graph is a candidate dynamic Bayesian network over observed
//! returns. It is not proof of causal influence and does not fit parameters.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::types::Candle;

const MIN_VARIABLES: usize = 2;
const MAX_VARIABLES: usize = 16;
const MIN_SAMPLES: usize = 40;
const MAX_CONDITIONING_ORDER: usize = 3;

/// Settings for the lagged conditional-independence screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CausalDiscoveryConfig {
    /// Two-sided Fisher-z test threshold.
    pub alpha: f64,
    /// Maximum number of lagged variables conditioned on at a time.
    pub max_conditioning_order: usize,
}

impl Default for CausalDiscoveryConfig {
    fn default() -> Self {
        Self {
            alpha: 0.01,
            max_conditioning_order: 2,
        }
    }
}

/// Directed lagged edge retained by the conditional-independence screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CausalCandidateEdge {
    /// Candidate cause at time `t - lag`.
    pub from: String,
    /// Candidate effect at time `t`.
    pub to: String,
    /// Number of bars between source and target observations.
    pub lag: usize,
    /// Partial correlation under the strongest conditioning set tested.
    pub partial_correlation: f64,
    /// Approximate two-sided Fisher-z p-value for that test.
    pub p_value: f64,
    /// Conditioning variables used for the reported partial correlation.
    pub conditioned_on: Vec<String>,
}

/// Result of deterministic lagged conditional-independence screening.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CausalDiscoveryReport {
    /// Variable names in the input order.
    pub variables: Vec<String>,
    /// Number of return observations per variable.
    pub samples: usize,
    /// Lag, measured in bars.
    pub lag: usize,
    /// Test threshold.
    pub alpha: f64,
    /// Largest conditioning set examined.
    pub max_conditioning_order: usize,
    /// Lagged edges not separated by any tested conditioning set.
    pub edges: Vec<CausalCandidateEdge>,
    /// Interpretation limits of this observational-data screen.
    pub limitation: &'static str,
}

/// Errors from invalid inputs or an undersized aligned return window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CausalDiscoveryError {
    /// The graph needs at least two unique input variables.
    TooFewVariables,
    /// The number of input variables exceeds the bounded search size.
    TooManyVariables,
    /// Input variable names must be distinct.
    DuplicateVariables,
    /// All input candles must use the same timeframe.
    MismatchedTimeframes,
    /// Configuration values are outside the supported bounded range.
    InvalidConfig,
    /// The aligned inputs contain too few usable completed returns.
    TooFewSamples,
}

impl std::fmt::Display for CausalDiscoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::TooFewVariables => "at least two distinct variables are required",
            Self::TooManyVariables => "causal discovery supports at most 16 variables",
            Self::DuplicateVariables => "causal discovery variable names must be distinct",
            Self::MismatchedTimeframes => "all causal discovery candles must use one timeframe",
            Self::InvalidConfig => "causal discovery configuration is outside supported bounds",
            Self::TooFewSamples => "at least 40 aligned completed returns are required",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for CausalDiscoveryError {}

/// Screen aligned candle series for directed lagged conditional dependence.
///
/// Every directed pair `X -> Y` tests `X[t-1]` against `Y[t]`, conditioning on
/// subsets of the other variables at `t-1`. The graph direction comes from
/// temporal ordering; hidden confounders, nonstationarity, selection bias,
/// measurement error, and finite-sample effects can still create misleading
/// edges. The returned graph is therefore a hypothesis screen, not causal
/// proof or a trading signal.
pub fn discover_lagged_causal_candidates(
    series: &[(&str, &[Candle])],
    config: CausalDiscoveryConfig,
) -> Result<CausalDiscoveryReport, CausalDiscoveryError> {
    if series.len() < MIN_VARIABLES {
        return Err(CausalDiscoveryError::TooFewVariables);
    }
    if series.len() > MAX_VARIABLES {
        return Err(CausalDiscoveryError::TooManyVariables);
    }
    if !config.alpha.is_finite()
        || !(0.001..=0.2).contains(&config.alpha)
        || config.max_conditioning_order > MAX_CONDITIONING_ORDER
    {
        return Err(CausalDiscoveryError::InvalidConfig);
    }

    let names = series
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect::<Vec<_>>();
    if names.iter().collect::<HashSet<_>>().len() != names.len() {
        return Err(CausalDiscoveryError::DuplicateVariables);
    }

    let timeframe = series[0]
        .1
        .first()
        .map(|candle| candle.timeframe)
        .ok_or(CausalDiscoveryError::TooFewSamples)?;
    if series
        .iter()
        .flat_map(|(_, candles)| candles.iter())
        .any(|candle| candle.timeframe != timeframe)
    {
        return Err(CausalDiscoveryError::MismatchedTimeframes);
    }
    let returns = series
        .iter()
        .map(|(_, candles)| {
            candles
                .windows(2)
                .filter_map(|pair| {
                    if pair[0].close.is_finite()
                        && pair[1].close.is_finite()
                        && pair[0].close > 0.0
                        && pair[1].close > 0.0
                        && pair[1].open_time == pair[0].open_time.saturating_add(timeframe.nanos())
                    {
                        Some((pair[1].open_time, (pair[1].close / pair[0].close).ln()))
                    } else {
                        None
                    }
                })
                .collect::<BTreeMap<_, _>>()
        })
        .collect::<Vec<_>>();
    let Some(first_returns) = returns.first() else {
        return Err(CausalDiscoveryError::TooFewSamples);
    };
    let common_times = first_returns
        .keys()
        .copied()
        .filter(|timestamp| {
            returns
                .iter()
                .skip(1)
                .all(|variable| variable.contains_key(timestamp))
        })
        .collect::<Vec<_>>();
    let mut lagged = vec![Vec::with_capacity(common_times.len()); series.len()];
    let mut current = vec![Vec::with_capacity(common_times.len()); series.len()];
    for pair in common_times.windows(2) {
        if pair[1] != pair[0].saturating_add(timeframe.nanos()) {
            continue;
        }
        for variable in 0..series.len() {
            lagged[variable].push(returns[variable][&pair[0]]);
            current[variable].push(returns[variable][&pair[1]]);
        }
    }
    let samples = lagged.first().map_or(0, Vec::len);
    if samples < MIN_SAMPLES {
        return Err(CausalDiscoveryError::TooFewSamples);
    }

    let mut edges = Vec::new();
    for (from, source) in lagged.iter().enumerate() {
        for (to, target) in current.iter().enumerate() {
            if from == to {
                continue;
            }
            let candidates = (0..series.len())
                .filter(|index| *index != from)
                .collect::<Vec<_>>();
            let max_order = config
                .max_conditioning_order
                .min(candidates.len())
                .min(samples.saturating_sub(4));
            let mut most_independent = (f64::NEG_INFINITY, 0.0, Vec::new());
            let mut separated = false;
            for order in 0..=max_order {
                let mut subsets = Vec::new();
                combinations(&candidates, order, 0, &mut Vec::new(), &mut subsets);
                for subset in subsets {
                    let conditioners = subset
                        .iter()
                        .map(|index| lagged[*index].as_slice())
                        .collect::<Vec<_>>();
                    let Some(correlation) = partial_correlation(source, target, &conditioners)
                    else {
                        continue;
                    };
                    let p_value = fisher_z_p_value(correlation, samples, subset.len());
                    if p_value > most_independent.0 {
                        most_independent = (p_value, correlation, subset.clone());
                    }
                    if p_value > config.alpha {
                        separated = true;
                        break;
                    }
                }
                if separated {
                    break;
                }
            }
            if !separated && most_independent.0.is_finite() {
                edges.push(CausalCandidateEdge {
                    from: names[from].clone(),
                    to: names[to].clone(),
                    lag: 1,
                    partial_correlation: most_independent.1,
                    p_value: most_independent.0,
                    conditioned_on: most_independent
                        .2
                        .iter()
                        .map(|index| names[*index].clone())
                        .collect(),
                });
            }
        }
    }

    Ok(CausalDiscoveryReport {
        variables: names,
        samples,
        lag: 1,
        alpha: config.alpha,
        max_conditioning_order: config.max_conditioning_order,
        edges,
        limitation: "lagged conditional-dependence candidates from observational returns; the screen does not establish causality, control unobserved confounders, correct for multiple testing, or produce a trading signal",
    })
}

fn combinations(
    values: &[usize],
    remaining: usize,
    start: usize,
    current: &mut Vec<usize>,
    output: &mut Vec<Vec<usize>>,
) {
    if remaining == 0 {
        output.push(current.clone());
        return;
    }
    for index in start..=values.len().saturating_sub(remaining) {
        current.push(values[index]);
        combinations(values, remaining - 1, index + 1, current, output);
        current.pop();
    }
}

fn partial_correlation(x: &[f64], y: &[f64], conditions: &[&[f64]]) -> Option<f64> {
    if x.len() != y.len() || x.len() < conditions.len() + 4 {
        return None;
    }
    let x = residualize(x, conditions)?;
    let y = residualize(y, conditions)?;
    let x_mean = mean(&x);
    let y_mean = mean(&y);
    let covariance = x
        .iter()
        .zip(&y)
        .map(|(x, y)| (x - x_mean) * (y - y_mean))
        .sum::<f64>();
    let x_variance = x.iter().map(|value| (value - x_mean).powi(2)).sum::<f64>();
    let y_variance = y.iter().map(|value| (value - y_mean).powi(2)).sum::<f64>();
    let denominator = (x_variance * y_variance).sqrt();
    (denominator > 1e-14).then(|| (covariance / denominator).clamp(-0.999_999, 0.999_999))
}

fn residualize(values: &[f64], conditions: &[&[f64]]) -> Option<Vec<f64>> {
    let average = mean(values);
    let centered = values
        .iter()
        .map(|value| value - average)
        .collect::<Vec<_>>();
    if conditions.is_empty() {
        return Some(centered);
    }
    if conditions
        .iter()
        .any(|condition| condition.len() != values.len())
    {
        return None;
    }
    let columns = conditions
        .iter()
        .map(|condition| {
            let average = mean(condition);
            condition
                .iter()
                .map(|value| value - average)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut gram = vec![vec![0.0; columns.len()]; columns.len()];
    let mut target = vec![0.0; columns.len()];
    for row in 0..columns.len() {
        target[row] = columns[row].iter().zip(&centered).map(|(x, y)| x * y).sum();
        for column in 0..columns.len() {
            gram[row][column] = columns[row]
                .iter()
                .zip(&columns[column])
                .map(|(x, y)| x * y)
                .sum();
        }
    }
    let coefficients = solve_linear_system(gram, target)?;
    Some(
        centered
            .iter()
            .enumerate()
            .map(|(row, value)| {
                value
                    - columns
                        .iter()
                        .zip(&coefficients)
                        .map(|(column, coefficient)| column[row] * coefficient)
                        .sum::<f64>()
            })
            .collect(),
    )
}

fn solve_linear_system(mut matrix: Vec<Vec<f64>>, mut rhs: Vec<f64>) -> Option<Vec<f64>> {
    let size = rhs.len();
    for pivot in 0..size {
        let best = (pivot..size).max_by(|left, right| {
            matrix[*left][pivot]
                .abs()
                .total_cmp(&matrix[*right][pivot].abs())
        })?;
        if matrix[best][pivot].abs() < 1e-12 {
            return None;
        }
        matrix.swap(pivot, best);
        rhs.swap(pivot, best);
        let divisor = matrix[pivot][pivot];
        for column in pivot..size {
            matrix[pivot][column] /= divisor;
        }
        rhs[pivot] /= divisor;
        for row in 0..size {
            if row == pivot {
                continue;
            }
            let factor = matrix[row][pivot];
            for column in pivot..size {
                matrix[row][column] -= factor * matrix[pivot][column];
            }
            rhs[row] -= factor * rhs[pivot];
        }
    }
    Some(rhs)
}

fn fisher_z_p_value(correlation: f64, samples: usize, conditions: usize) -> f64 {
    let degrees = samples.saturating_sub(conditions + 3);
    if degrees == 0 {
        return 1.0;
    }
    let z = correlation.atanh().abs() * (degrees as f64).sqrt();
    erfc(z / std::f64::consts::SQRT_2).clamp(0.0, 1.0)
}

fn erfc(value: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.5 * value);
    let coefficients = [
        1.000_023_68,
        0.374_091_96,
        0.096_784_18,
        -0.186_288_06,
        0.278_868_07,
        -1.135_203_98,
        1.488_515_87,
        -0.822_152_23,
        0.170_872_77,
    ];
    let polynomial = coefficients
        .iter()
        .rev()
        .fold(0.0, |sum, coefficient| coefficient + t * sum);
    t * (-value * value - 1.265_512_23 + t * polynomial).exp()
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Timeframe;

    fn candles(name: &str, returns: &[f64]) -> Vec<Candle> {
        let mut close = 100.0;
        returns
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let open = close;
                close *= value.exp();
                Candle {
                    symbol: name.to_string(),
                    timeframe: Timeframe::M1,
                    open_time: index as i64 * Timeframe::M1.nanos(),
                    open,
                    high: open.max(close),
                    low: open.min(close),
                    close,
                    volume: 0.0,
                    buy_volume: 0.0,
                    sell_volume: 0.0,
                }
            })
            .collect()
    }

    #[test]
    fn detects_a_lagged_dependency_without_training_a_model() {
        let source_returns = (0..240)
            .map(|index| {
                ((index * 37 % 101) as f64 / 50.0 - 1.0) + ((index * 13 % 17) as f64 / 100.0)
            })
            .collect::<Vec<_>>();
        let mut target_returns = vec![0.0; source_returns.len()];
        for index in 1..target_returns.len() {
            target_returns[index] =
                0.75 * source_returns[index - 1] + ((index * 29 % 31) as f64 / 100.0 - 0.15);
        }
        let source = candles("SOURCE", &source_returns);
        let target = candles("TARGET", &target_returns);
        let report = discover_lagged_causal_candidates(
            &[("SOURCE", &source), ("TARGET", &target)],
            CausalDiscoveryConfig::default(),
        )
        .expect("valid series should be analyzed");

        assert!(report
            .edges
            .iter()
            .any(|edge| edge.from == "SOURCE" && edge.to == "TARGET"));
    }

    #[test]
    fn rejects_too_short_series_instead_of_returning_an_empty_graph() {
        let short = candles("SHORT", &[0.01; 10]);
        let other = candles("OTHER", &[0.02; 10]);
        assert_eq!(
            discover_lagged_causal_candidates(
                &[("SHORT", &short), ("OTHER", &other)],
                CausalDiscoveryConfig::default(),
            ),
            Err(CausalDiscoveryError::TooFewSamples)
        );
    }

    #[test]
    fn conditioning_can_remove_a_shared_lagged_driver() {
        let driver_returns = (0..240)
            .map(|index| ((index * 41 % 97) as f64 / 48.0) - 1.0)
            .collect::<Vec<_>>();
        let left_returns = driver_returns
            .iter()
            .enumerate()
            .map(|(index, value)| value + (index % 7) as f64 * 0.0001)
            .collect::<Vec<_>>();
        let right_returns = driver_returns
            .iter()
            .enumerate()
            .map(|(index, value)| value + (index % 11) as f64 * 0.0001)
            .collect::<Vec<_>>();
        let driver = candles("DRIVER", &driver_returns);
        let left = candles("LEFT", &left_returns);
        let right = candles("RIGHT", &right_returns);
        let report = discover_lagged_causal_candidates(
            &[("DRIVER", &driver), ("LEFT", &left), ("RIGHT", &right)],
            CausalDiscoveryConfig {
                alpha: 0.01,
                max_conditioning_order: 2,
            },
        )
        .expect("valid series should be analyzed");

        assert!(!report
            .edges
            .iter()
            .any(|edge| edge.from == "LEFT" && edge.to == "RIGHT"));
    }
}
