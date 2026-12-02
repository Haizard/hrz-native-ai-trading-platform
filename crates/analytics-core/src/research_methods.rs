//! Additional deterministic research methods from the market reverse-engineering
//! programme.
//!
//! Every function here is synchronous, seeded when randomness would otherwise
//! be needed, and free of learned weights. Results are measurements of the
//! supplied data, not calibrated trading signals.

use std::collections::BTreeMap;

/// Seed a value into one of `bins` equal-width buckets over `[low, high]`.
fn bin(value: f64, low: f64, high: f64, bins: usize) -> usize {
    if bins == 0 || !value.is_finite() || !(high > low) {
        return 0;
    }
    let scaled = (value - low) / (high - low);
    ((scaled * bins as f64) as usize).min(bins - 1)
}

fn entropy(counts: &BTreeMap<(usize, usize), usize>, total: usize) -> f64 {
    if total == 0 {
        return 0.0;
    }
    counts
        .values()
        .filter(|count| **count > 0)
        .map(|count| {
            let p = *count as f64 / total as f64;
            -p * p.log2()
        })
        .sum()
}

/// Categorical transfer entropy from `source` to `target`, in bits.
///
/// Both series are binned over their own observed range. TE measures whether
/// the source's previous state reduces uncertainty about the target's current
/// state beyond the target's own previous state. Finite samples bias TE
/// upward; callers must compare against a shuffled baseline out of sample.
#[must_use]
pub fn transfer_entropy(source: &[f64], target: &[f64], bins: usize) -> Option<f64> {
    if source.len() != target.len() || source.len() < 30 || bins < 2 {
        return None;
    }
    let (s_low, s_high) = bounds(source)?;
    let (t_low, t_high) = bounds(target)?;
    let mut joint: BTreeMap<(usize, usize, usize), usize> = BTreeMap::new();
    let mut target_pair: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut target_now: BTreeMap<usize, usize> = BTreeMap::new();
    for index in 1..source.len() {
        if !source[index - 1].is_finite()
            || !target[index].is_finite()
            || !target[index - 1].is_finite()
        {
            return None;
        }
        let s = bin(source[index - 1], s_low, s_high, bins);
        let now = bin(target[index], t_low, t_high, bins);
        let past = bin(target[index - 1], t_low, t_high, bins);
        *joint.entry((now, past, s)).or_default() += 1;
        *target_pair.entry((now, past)).or_default() += 1;
        *target_now.entry(now).or_default() += 1;
    }
    let total = (source.len() - 1) as f64;
    let x_past_counts: BTreeMap<(usize, usize), usize> = joint
        .iter()
        .map(|((now, past, s), count)| ((*past, *s), *count))
        .collect();
    let mut h_y_given_past = 0.0;
    let mut h_y_given_past_and_source = 0.0;
    let pair_counts = collapse3(&joint, |(_, past, _)| *past);
    for ((now, past), count) in &target_pair {
        let p_y_past = *count as f64 / total;
        let p_y = target_now[now] as f64 / total;
        let p_past = pair_counts[past] as f64 / total;
        h_y_given_past += p_y_past * (p_y / p_past).log2();
    }
    for ((now, past, source_state), count) in &joint {
        let p = *count as f64 / total;
        let p_y_past = target_pair[&(*now, *past)] as f64 / total;
        let p_past_source = x_past_counts[&(*past, *source_state)] as f64 / total;
        h_y_given_past_and_source += p * (p_y_past / p_past_source).log2();
    }
    Some((h_y_given_past - h_y_given_past_and_source).max(0.0))
}

/// Result of a deterministic permutation test for information flow.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InformationSignificance {
    /// Observed transfer entropy or conditional dependence in bits.
    pub observed: f64,
    /// Mean value across deterministic permutations.
    pub permuted_mean: f64,
    /// One-sided permutation p-value.
    pub p_value: f64,
    /// Number of permutations used.
    pub permutations: usize,
}

fn shuffled(values: &[f64], seed: u64) -> Vec<f64> {
    let mut out = values.to_vec();
    let mut state = seed;
    for index in (1..out.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let swap = (state as usize) % (index + 1);
        out.swap(index, swap);
    }
    out
}

/// Permutation-test transfer entropy without a random generator.
///
/// This breaks source/target temporal pairing while keeping target order and
/// the observed marginal distributions fixed. It is an empirical significance
/// guard, not a claim of causality.
#[must_use]
pub fn permutation_transfer_entropy(
    source: &[f64],
    target: &[f64],
    bins: usize,
    permutations: usize,
    seed: u64,
) -> Option<InformationSignificance> {
    if permutations == 0 {
        return None;
    }
    let observed = transfer_entropy(source, target, bins)?;
    let mut permuted = Vec::with_capacity(permutations);
    for permutation in 0..permutations {
        let permuted_source = shuffled(source, seed.wrapping_add(permutation as u64 * 0x9E37_79B9));
        if let Some(value) = transfer_entropy(&permuted_source, target, bins) {
            permuted.push(value);
        }
    }
    if permuted.is_empty() {
        return None;
    }
    let permuted_mean = permuted.iter().sum::<f64>() / permuted.len() as f64;
    let extremes = permuted.iter().filter(|value| **value >= observed).count();
    let p_value = ((extremes + 1) as f64 / (permuted.len() + 1) as f64).clamp(0.0, 1.0);
    Some(InformationSignificance {
        observed,
        permuted_mean,
        p_value,
        permutations: permuted.len(),
    })
}

fn bounds(values: &[f64]) -> Option<(f64, f64)> {
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for value in values {
        if !value.is_finite() {
            return None;
        }
        low = low.min(*value);
        high = high.max(*value);
    }
    (high > low).then_some((low, high))
}

fn collapse3(
    source: &BTreeMap<(usize, usize, usize), usize>,
    key: impl Fn(&(usize, usize, usize)) -> usize,
) -> BTreeMap<usize, usize> {
    let mut out = BTreeMap::new();
    for (k, count) in source {
        *out.entry(key(k)).or_default() += *count;
    }
    out
}

/// Categorical conditional mutual information in bits:
/// I(source; target | condition).
#[must_use]
pub fn conditional_mutual_information(
    source: &[f64],
    target: &[f64],
    condition: &[f64],
    bins: usize,
) -> Option<f64> {
    let n = source.len().min(target.len()).min(condition.len());
    if n < 30 || bins < 2 {
        return None;
    }
    let mut bounds_values = Vec::new();
    for values in [source, target, condition] {
        bounds_values.push(bounds(values)?);
    }
    let mut yz = BTreeMap::new();
    let mut xz = BTreeMap::new();
    let mut z = BTreeMap::new();
    let mut xyz = BTreeMap::new();
    for i in 0..n {
        if !source[i].is_finite() || !target[i].is_finite() || !condition[i].is_finite() {
            return None;
        }
        let x = bin(source[i], bounds_values[0].0, bounds_values[0].1, bins);
        let y = bin(target[i], bounds_values[1].0, bounds_values[1].1, bins);
        let z_state = bin(condition[i], bounds_values[2].0, bounds_values[2].1, bins);
        *yz.entry((y, z_state)).or_insert(0usize) += 1;
        *xz.entry((x, z_state)).or_insert(0usize) += 1;
        *z.entry(z_state).or_insert(0usize) += 1;
        *xyz.entry((x, y, z_state)).or_insert(0usize) += 1;
    }
    let mut cmi = 0.0;
    let n = n as f64;
    for (&(x, y, z_state), &count) in &xyz {
        let p_xyz = count as f64 / n;
        let p_yz = yz[&(y, z_state)] as f64 / n;
        let p_xz = xz[&(x, z_state)] as f64 / n;
        let p_z = z[&z_state] as f64 / n;
        cmi += p_xyz * (p_xyz * p_z / (p_xz * p_yz)).ln();
    }
    Some((cmi / 2.0_f64.ln()).max(0.0))
}

/// Fixed, deterministic summary of jump arrivals and magnitudes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct JumpProcessReport {
    /// Number of bars classified as jumps.
    pub jump_count: usize,
    /// Mean bar interval between jumps, in nanoseconds.
    pub mean_inter_arrival_ns: Option<i64>,
    /// Estimated jump intensity per bar.
    pub intensity_per_bar: f64,
    /// Mean positive absolute jump magnitude.
    pub mean_jump_magnitude: f64,
    /// Largest observed jump magnitude.
    pub max_jump_magnitude: f64,
    /// Tail threshold from the caller supplied quantile.
    pub tail_threshold: f64,
}

/// Jump summary associated with one timeframe in a top-down observation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TimeframeJumpProcessReport {
    /// Resolution analyzed.
    pub timeframe: crate::types::Timeframe,
    /// Number of completed candles available to the analysis.
    pub completed_bars: usize,
    /// Summary when the frame has enough candles and qualifying jumps.
    pub report: Option<JumpProcessReport>,
}

/// Analyze candle jumps using a caller-supplied threshold.
///
/// No distribution is fitted. The report is a reproducible point-process
/// summary that can be evaluated against future observations.
#[must_use]
pub fn jump_process(
    candles: &[crate::types::Candle],
    threshold_fraction: f64,
    tail_quantile: f64,
) -> Option<JumpProcessReport> {
    if candles.len() < 10
        || !threshold_fraction.is_finite()
        || threshold_fraction <= 0.0
        || !tail_quantile.is_finite()
        || !(0.0..1.0).contains(&tail_quantile)
    {
        return None;
    }
    let mut magnitudes = Vec::new();
    let mut arrivals = Vec::new();
    let mut previous: Option<i64> = None;
    for candle in candles {
        if candle.open <= 0.0 || !candle.close.is_finite() || !candle.open.is_finite() {
            continue;
        }
        let magnitude = ((candle.close / candle.open).ln()).abs();
        if magnitude >= threshold_fraction {
            magnitudes.push(magnitude);
            if let Some(last) = previous {
                arrivals.push(candle.open_time.saturating_sub(last).max(0));
            }
            previous = Some(candle.open_time);
        }
    }
    if magnitudes.is_empty() {
        return None;
    }
    magnitudes.sort_by(f64::total_cmp);
    let tail_index = (tail_quantile * (magnitudes.len() - 1) as f64).round() as usize;
    let tail_threshold = magnitudes[tail_index.min(magnitudes.len() - 1)];
    let mean_inter_arrival = if arrivals.is_empty() {
        None
    } else {
        Some(arrivals.iter().sum::<i64>() / arrivals.len() as i64)
    };
    Some(JumpProcessReport {
        jump_count: magnitudes.len(),
        mean_inter_arrival_ns: mean_inter_arrival,
        intensity_per_bar: magnitudes.len() as f64 / candles.len() as f64,
        mean_jump_magnitude: magnitudes.iter().sum::<f64>() / magnitudes.len() as f64,
        max_jump_magnitude: magnitudes[magnitudes.len() - 1],
        tail_threshold,
    })
}

/// Analyze jump arrivals independently on every frame, ordered coarsest-first.
///
/// The function deliberately does not pool returns across resolutions. A frame
/// with too few observations or no qualifying jumps remains in the output with
/// `report: None`.
#[must_use]
pub fn jump_process_by_timeframe(
    observation: &crate::multiscale::MultiTimeframeObservation,
    threshold_fraction: f64,
    tail_quantile: f64,
) -> Option<Vec<TimeframeJumpProcessReport>> {
    if !threshold_fraction.is_finite()
        || threshold_fraction <= 0.0
        || !tail_quantile.is_finite()
        || !(0.0..1.0).contains(&tail_quantile)
    {
        return None;
    }

    Some(
        observation
            .frames
            .iter()
            .map(|frame| TimeframeJumpProcessReport {
                timeframe: frame.timeframe,
                completed_bars: frame.completed().len(),
                report: jump_process(frame.completed(), threshold_fraction, tail_quantile),
            })
            .collect(),
    )
}

fn variance(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64
}

/// Hurst exponent from aggregated-variance scaling.
///
/// `H > 0.5` indicates persistence, `H < 0.5` mean reversion. This is an
/// estimate on the supplied window, not a claim about the generating process.
#[must_use]
pub fn hurst_exponent(values: &[f64], min_window: usize, max_window: usize) -> Option<f64> {
    if values.len() < max_window * 2 || min_window < 2 || max_window <= min_window {
        return None;
    }
    let mut points = Vec::new();
    let mut window = min_window;
    while window <= max_window {
        let mut means = Vec::new();
        for chunk in values.chunks(window) {
            if chunk.len() == window {
                means.push(chunk.iter().sum::<f64>() / window as f64);
            }
        }
        if means.len() >= 2 {
            let variance = variance(&means);
            if variance > 0.0 && variance.ln().is_finite() {
                points.push(((window as f64).ln(), variance.ln()));
            }
        }
        window *= 2;
    }
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f64;
    let sx: f64 = points.iter().map(|p| p.0).sum();
    let sy: f64 = points.iter().map(|p| p.1).sum();
    let sxx: f64 = points.iter().map(|p| p.0 * p.0).sum();
    let sxy: f64 = points.iter().map(|p| p.0 * p.1).sum();
    let denominator = n * sxx - sx * sx;
    if denominator.abs() < f64::EPSILON {
        return None;
    }
    let slope = (n * sxy - sx * sy) / denominator;
    slope.is_finite().then_some(slope)
}

/// Haar wavelet detail energy at one resolution level.
#[must_use]
pub fn wavelet_energy(values: &[f64], level: usize) -> Option<f64> {
    if level == 0 || values.len() < (1usize << level) {
        return None;
    }
    let mut detail = Vec::new();
    for chunk in values.chunks(1usize << level) {
        if chunk.len() < (1usize << level) {
            continue;
        }
        let half = chunk.len() / 2;
        let mean_a: f64 = chunk[..half].iter().sum::<f64>() / half as f64;
        let mean_b: f64 = chunk[half..].iter().sum::<f64>() / half as f64;
        detail.push(mean_a - mean_b);
    }
    if detail.is_empty() {
        return None;
    }
    let energy: f64 = detail.iter().map(|value| value * value).sum();
    energy.is_finite().then_some(energy)
}

/// Haar detail energy at each coarser scale, from fine to coarse.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WaveletScaleEnergy {
    /// Resolution level; each increment doubles the bar span.
    pub level: usize,
    /// Sum of squared Haar detail coefficients at this level.
    pub detail_energy: f64,
    /// Number of coefficients included in the estimate.
    pub coefficients: usize,
}

/// Deterministic Haar decomposition summary across multiple resolutions.
///
/// Odd trailing coefficients are omitted at a level rather than padded with
/// synthetic observations. No parameters are fitted.
#[must_use]
pub fn wavelet_multiresolution(
    values: &[f64],
    max_level: usize,
) -> Option<Vec<WaveletScaleEnergy>> {
    if max_level == 0 || values.len() < 2 || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let mut approximation = values.to_vec();
    let mut scales = Vec::with_capacity(max_level);
    for level in 1..=max_level {
        if approximation.len() < 2 {
            break;
        }
        let mut next = Vec::with_capacity(approximation.len() / 2);
        let mut detail_energy = 0.0;
        let mut coefficients = 0usize;
        for pair in approximation.chunks_exact(2) {
            let average = (pair[0] + pair[1]) / std::f64::consts::SQRT_2;
            let detail = (pair[0] - pair[1]) / std::f64::consts::SQRT_2;
            next.push(average);
            detail_energy += detail * detail;
            coefficients += 1;
        }
        if coefficients == 0 || !detail_energy.is_finite() {
            break;
        }
        scales.push(WaveletScaleEnergy {
            level,
            detail_energy,
            coefficients,
        });
        approximation = next;
    }
    (!scales.is_empty()).then_some(scales)
}

/// Empirical extreme-tail summary using the Hill tail-index estimator.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExtremeValueReport {
    /// Empirical threshold defining the exceedance sample.
    pub threshold: f64,
    /// Count of observations strictly above the threshold.
    pub exceedances: usize,
    /// Hill estimate of the Pareto tail index; larger means a lighter tail.
    pub tail_index: f64,
    /// Mean observed value among exceedances.
    pub mean_exceedance: f64,
    /// Largest observed value.
    pub maximum: f64,
    /// Explicit statistical limitation.
    pub limitation: String,
}

/// Estimate an empirical heavy-tail index from non-negative losses.
///
/// This is a closed-form order-statistic estimate, not a trained model.
/// Fewer than five exceedances are refused because the tail estimate would be
/// dominated by a handful of observations.
#[must_use]
pub fn extreme_value_tail(losses: &[f64], threshold_quantile: f64) -> Option<ExtremeValueReport> {
    if losses.len() < 30
        || !threshold_quantile.is_finite()
        || !(0.5..1.0).contains(&threshold_quantile)
        || losses
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
    {
        return None;
    }
    let mut sorted = losses.to_vec();
    sorted.sort_by(f64::total_cmp);
    let threshold_index = ((sorted.len() - 1) as f64 * threshold_quantile).floor() as usize;
    let threshold = sorted[threshold_index];
    if threshold <= 0.0 {
        return None;
    }
    let exceedances: Vec<f64> = sorted
        .iter()
        .copied()
        .filter(|value| *value > threshold)
        .collect();
    if exceedances.len() < 5 {
        return None;
    }
    let log_sum: f64 = exceedances
        .iter()
        .map(|value| (value / threshold).ln())
        .sum();
    if !log_sum.is_finite() || log_sum <= f64::EPSILON {
        return None;
    }
    Some(ExtremeValueReport {
        threshold,
        exceedances: exceedances.len(),
        tail_index: exceedances.len() as f64 / log_sum,
        mean_exceedance: exceedances.iter().sum::<f64>() / exceedances.len() as f64,
        maximum: *exceedances.last()?,
        limitation: "empirical Hill tail estimate; finite-sample and regime-sensitive".to_string(),
    })
}

/// Symmetric split-conformal interval around a caller-supplied point forecast.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ConformalInterval {
    /// Point forecast at the requested horizon.
    pub center: f64,
    /// Absolute residual quantile used as the interval radius.
    pub radius: f64,
    /// Lower interval endpoint.
    pub lower: f64,
    /// Upper interval endpoint.
    pub upper: f64,
    /// Requested marginal coverage.
    pub nominal_coverage: f64,
    /// Calibration residual count.
    pub calibration_samples: usize,
    /// Coverage depends on representative, exchangeable calibration residuals.
    pub limitation: String,
}

/// Compute the finite-sample split-conformal radius from absolute residuals.
///
/// The caller must provide a chronologically separate calibration sample.
/// This function does not fit or update a forecasting model.
#[must_use]
pub fn split_conformal_interval(
    center: f64,
    absolute_residuals: &[f64],
    alpha: f64,
) -> Option<ConformalInterval> {
    if !center.is_finite()
        || absolute_residuals.is_empty()
        || absolute_residuals
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
        || !alpha.is_finite()
        || !(0.0..1.0).contains(&alpha)
    {
        return None;
    }
    let rank = (((absolute_residuals.len() + 1) as f64) * (1.0 - alpha)).ceil() as usize;
    if rank == 0 || rank > absolute_residuals.len() {
        return None;
    }
    let mut sorted = absolute_residuals.to_vec();
    sorted.sort_by(f64::total_cmp);
    let radius = sorted[rank - 1];
    Some(ConformalInterval {
        center,
        radius,
        lower: center - radius,
        upper: center + radius,
        nominal_coverage: 1.0 - alpha,
        calibration_samples: sorted.len(),
        limitation: "time-series dependence and regime change can invalidate nominal coverage"
            .to_string(),
    })
}

/// Recurrence rate of a delay embedding: share of state pairs closer than
/// `threshold`. Deterministic and bounded in `[0, 1]`.
#[must_use]
pub fn recurrence_rate(
    values: &[f64],
    embedding: usize,
    delay: usize,
    threshold: f64,
) -> Option<f64> {
    if embedding == 0 || delay == 0 || threshold <= 0.0 {
        return None;
    }
    let count = values.len().saturating_sub((embedding - 1) * delay);
    if count < 10 {
        return None;
    }
    let states: Vec<Vec<f64>> = (0..count)
        .map(|start| {
            (0..embedding)
                .map(|lag| values[start + lag * delay])
                .collect()
        })
        .collect();
    let mut recurrent = 0usize;
    let mut pairs = 0usize;
    for i in 0..states.len() {
        for j in i + 1..states.len() {
            let distance = states[i]
                .iter()
                .zip(&states[j])
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                .sqrt();
            pairs += 1;
            if distance <= threshold {
                recurrent += 1;
            }
        }
    }
    (pairs > 0).then_some(recurrent as f64 / pairs as f64)
}

/// A deterministic particle filter for a local-level model.
///
/// Residual resampling uses a seeded xorshift64*, so repeated calls with the
/// same inputs give the same answer. `observations` are prices in any scale.
#[must_use]
pub fn particle_filter(
    observations: &[f64],
    particles: usize,
    process_noise: f64,
    observation_noise: f64,
    seed: u64,
) -> Option<Vec<f64>> {
    Some(
        particle_filter_distribution(
            observations,
            particles,
            process_noise,
            observation_noise,
            seed,
        )?
        .into_iter()
        .map(|step| step.estimate)
        .collect(),
    )
}

/// Posterior summary from one fixed-parameter particle-filter update.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParticleFilterStep {
    /// Weighted posterior mean.
    pub estimate: f64,
    /// Weighted posterior variance.
    pub variance: f64,
    /// Weighted lower 5th percentile.
    pub lower_05: f64,
    /// Weighted upper 95th percentile.
    pub upper_95: f64,
    /// Effective particle count before resampling.
    pub effective_sample_size: f64,
}

/// Run a deterministic local-level particle filter and retain uncertainty.
///
/// Process and observation noise are fixed inputs. This returns a sequential
/// state estimate, not a market-direction probability or a learned model.
#[must_use]
pub fn particle_filter_distribution(
    observations: &[f64],
    particles: usize,
    process_noise: f64,
    observation_noise: f64,
    seed: u64,
) -> Option<Vec<ParticleFilterStep>> {
    if observations.is_empty() || particles < 2 || process_noise <= 0.0 || observation_noise <= 0.0
    {
        return None;
    }
    if observations.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let mut rng = XorShift(seed);
    let mut states: Vec<f64> = (0..particles).map(|_| observations[0]).collect();
    let mut out = Vec::with_capacity(observations.len());
    for observation in observations {
        for state in &mut states {
            *state += process_noise * (rng.next_f64() - 0.5);
        }
        let mut weights = Vec::with_capacity(particles);
        for state in &states {
            let error = observation - state;
            let likelihood = (-error * error / (2.0 * observation_noise * observation_noise)).exp();
            weights.push(likelihood.max(1e-300));
        }
        let total: f64 = weights.iter().sum();
        if !total.is_finite() || total <= 0.0 {
            return None;
        }
        let normalized: Vec<f64> = weights.iter().map(|weight| weight / total).collect();
        let estimate: f64 = states
            .iter()
            .zip(&normalized)
            .map(|(state, weight)| state * weight)
            .sum();
        let variance: f64 = states
            .iter()
            .zip(&normalized)
            .map(|(state, weight)| weight * (state - estimate).powi(2))
            .sum();
        let effective_sample_size =
            1.0 / normalized.iter().map(|weight| weight * weight).sum::<f64>();
        let mut ranked: Vec<(f64, f64)> = states
            .iter()
            .copied()
            .zip(normalized.iter().copied())
            .collect();
        ranked.sort_by(|a, b| a.0.total_cmp(&b.0));
        let weighted_quantile = |quantile: f64| {
            let mut cumulative = 0.0;
            for (state, weight) in &ranked {
                cumulative += *weight;
                if cumulative >= quantile {
                    return *state;
                }
            }
            ranked.last().map_or(0.0, |(state, _)| *state)
        };
        out.push(ParticleFilterStep {
            estimate,
            variance,
            lower_05: weighted_quantile(0.05),
            upper_95: weighted_quantile(0.95),
            effective_sample_size,
        });
        let mut cumulative = Vec::with_capacity(particles);
        let mut running = 0.0;
        for weight in &normalized {
            running += weight;
            cumulative.push(running);
        }
        let mut resampled = Vec::with_capacity(particles);
        for _ in 0..particles {
            let draw = rng.next_f64();
            let index = cumulative
                .iter()
                .position(|value| draw <= *value)
                .unwrap_or(particles - 1);
            resampled.push(states[index]);
        }
        states = resampled;
    }
    Some(out)
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x << 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Bayesian online change-point detection over a Gaussian mean.
///
/// Returns the most probable run length at each observation. The prior is a
/// constant hazard, the observation variance is supplied by the caller, and
/// the recursion uses only closed-form Gaussian predictive updates.
#[must_use]
pub fn bocpd(observations: &[f64], hazard: f64, obs_var: f64) -> Option<Vec<usize>> {
    if observations.is_empty() || !(0.0..1.0).contains(&hazard) || obs_var <= 0.0 {
        return None;
    }
    let mut growth: Vec<f64> = vec![1.0];
    let mut run_lengths = Vec::with_capacity(observations.len());
    for observation in observations {
        if !observation.is_finite() {
            return None;
        }
        let mut next = Vec::with_capacity(growth.len() + 1);
        next.push(growth[0] * hazard);
        for (run, weight) in growth.iter().enumerate() {
            let mean = 0.0;
            let predictive_var = obs_var * (1.0 + 1.0 / (run as f64 + 1.0));
            let density = (-0.5 * (observation - mean).powi(2) / predictive_var).exp()
                / (2.0 * std::f64::consts::PI * predictive_var).sqrt();
            next[0] += *weight * (1.0 - hazard) * density;
            if run + 1 < growth.len() + 1 {
                if next.len() <= run + 1 {
                    next.push(0.0);
                }
                next[run + 1] += *weight * density;
            }
        }
        let sum: f64 = next.iter().sum();
        if !sum.is_finite() || sum <= 0.0 {
            return None;
        }
        for value in &mut next {
            *value /= sum;
        }
        run_lengths.push(
            next.iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map_or(0, |(index, _)| index),
        );
        growth = next;
    }
    Some(run_lengths)
}

/// EGARCH(1,1) conditional log-variance for volatility asymmetry.
#[must_use]
pub fn egarch(
    returns: &[f64],
    window: usize,
    alpha: f64,
    beta: f64,
    gamma: f64,
) -> Option<Vec<Option<f64>>> {
    if window < 10 || returns.len() <= window || beta <= 0.0 || beta >= 1.0 {
        return None;
    }
    let seed = &returns[..window];
    let mean = seed.iter().sum::<f64>() / seed.len() as f64;
    let variance = seed.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / seed.len() as f64;
    if variance <= 0.0 {
        return None;
    }
    let mut log_variance = variance.ln();
    let mut out = vec![None; returns.len()];
    for index in window..returns.len() {
        let standardized = returns[index - 1] / variance.sqrt();
        log_variance = beta * log_variance + alpha * standardized.abs() + gamma * standardized
            - alpha * (2.0 / std::f64::consts::PI).sqrt();
        out[index] = Some(log_variance.exp().sqrt());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_entropy_is_nonnegative_and_bounded() {
        let source: Vec<f64> = (0..80).map(|i| (i % 7) as f64).collect();
        let target: Vec<f64> = (0..80).map(|i| ((i + 1) % 7) as f64).collect();
        let te = transfer_entropy(&source, &target, 4).unwrap();
        assert!(te >= 0.0 && te <= 8.0, "{te}");
        assert!(transfer_entropy(&source[..10], &target[..10], 4).is_none());
    }

    #[test]
    fn hurst_sepersists_and_mean_reverts() {
        let trend: Vec<f64> = (0..256).map(|i| i as f64 * 0.1).collect();
        let alternating: Vec<f64> = (0..256)
            .map(|i| (if i % 2 == 0 { 1.0 } else { -1.0 }) + (i % 5) as f64 * 0.01)
            .collect();
        let trend_h = hurst_exponent(&trend, 2, 16).unwrap();
        let alternating_h = hurst_exponent(&alternating, 2, 16).unwrap();
        assert!(trend_h > alternating_h, "{trend_h} vs {alternating_h}");
    }

    #[test]
    fn wavelet_energy_and_recurrence_are_finite() {
        let values: Vec<f64> = (0..128).map(|i| (i as f64 * 0.05).sin()).collect();
        assert!(wavelet_energy(&values, 2).unwrap() > 0.0);
        let scales = wavelet_multiresolution(&values, 5).unwrap();
        assert_eq!(scales.len(), 5);
        assert!(scales.iter().all(|scale| scale.detail_energy.is_finite()));
        let rate = recurrence_rate(&values, 2, 1, 0.5).unwrap();
        assert!((0.0..=1.0).contains(&rate));
    }

    #[test]
    fn empirical_extreme_value_tail_estimates_heavy_tail() {
        let losses: Vec<f64> = (0..1000)
            .map(|index| {
                let probability = (index as f64 + 0.5) / 1000.0;
                (1.0 - probability).sqrt().recip()
            })
            .collect();
        let report = extreme_value_tail(&losses, 0.9).unwrap();
        assert_eq!(report.exceedances, 100);
        assert!(
            (1.5..3.0).contains(&report.tail_index),
            "{}",
            report.tail_index
        );
        assert!(extreme_value_tail(&losses[..20], 0.9).is_none());
    }

    #[test]
    fn conformal_interval_uses_finite_sample_rank_and_checks_inputs() {
        let residuals: Vec<f64> = (1..=10).map(f64::from).collect();
        let interval = split_conformal_interval(0.0, &residuals, 0.2).unwrap();
        assert_eq!(interval.radius, 9.0);
        assert_eq!(interval.lower, -9.0);
        assert_eq!(interval.upper, 9.0);
        assert_eq!(interval.calibration_samples, 10);
        assert!(split_conformal_interval(0.0, &residuals, 0.0).is_none());
        assert!(split_conformal_interval(0.0, &[1.0, f64::NAN], 0.2).is_none());
    }

    #[test]
    fn particle_filter_is_reproducible() {
        let observations: Vec<f64> = (0..40).map(|i| 100.0 + i as f64 * 0.1).collect();
        let a = particle_filter(&observations, 32, 0.1, 1.0, 7).unwrap();
        let b = particle_filter(&observations, 32, 0.1, 1.0, 7).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), observations.len());
        let distribution = particle_filter_distribution(&observations, 32, 0.1, 1.0, 7).unwrap();
        let latest = distribution.last().unwrap();
        assert!(latest.lower_05 <= latest.estimate);
        assert!(latest.estimate <= latest.upper_95);
        assert!(latest.variance >= 0.0);
        assert!((1.0..=32.0).contains(&latest.effective_sample_size));
    }

    #[test]
    fn bocpd_resets_on_a_clear_regime_shift() {
        let mut observations = vec![100.0; 40];
        observations.extend(vec![110.0; 40]);
        let runs = bocpd(&observations, 0.05, 1.0).unwrap();
        assert!(runs.last().copied().unwrap_or(0) < 15, "{runs:?}");
    }

    #[test]
    fn permutation_test_is_deterministic_and_reports_significance() {
        let source: Vec<f64> = (0..80).map(|i| (i % 7) as f64).collect();
        let target: Vec<f64> = (0..80).map(|i| ((i + 1) % 7) as f64).collect();
        let first = permutation_transfer_entropy(&source, &target, 4, 20, 42).unwrap();
        let second = permutation_transfer_entropy(&source, &target, 4, 20, 42).unwrap();
        assert_eq!(first, second);
        assert!(first.p_value >= 0.0 && first.p_value <= 1.0);
        assert!(first.permutations > 0);
    }

    #[test]
    fn conditional_mutual_information_is_bounded() {
        let source: Vec<f64> = (0..80).map(|i| (i % 5) as f64).collect();
        let target: Vec<f64> = (0..80).map(|i| ((i + 1) % 5) as f64).collect();
        let condition: Vec<f64> = (0..80).map(|i| (i % 3) as f64).collect();
        let cmi = conditional_mutual_information(&source, &target, &condition, 4).unwrap();
        assert!(cmi >= 0.0);
    }

    #[test]
    fn egarch_returns_positive_conditional_volatility() {
        let returns: Vec<f64> = (0..80)
            .map(|i| if i % 2 == 0 { 0.01 } else { -0.012 })
            .collect();
        let series = egarch(&returns, 30, 0.1, 0.85, -0.05).unwrap();
        assert!(series[30..]
            .iter()
            .all(|v| v.is_some_and(|v| v > 0.0 && v.is_finite())));
    }
}
