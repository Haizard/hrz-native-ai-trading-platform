//! Empirical probability calibration from chronological settled outcomes.
//!
//! These helpers convert evidence strengths or model scores into probabilities
//! only from observed, settled outcomes. They never claim that an arbitrary
//! score is calibrated.

use serde::{Deserialize, Serialize};

use crate::types::Timeframe;

/// One chronological score/outcome observation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CalibrationObservation {
    /// Raw model score or evidence strength.
    pub score: f64,
    /// Observed binary outcome.
    pub outcome: bool,
}

/// Calibrated probability and quality diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    /// Calibrated probability for a requested score, where available.
    pub probability: f64,
    /// Number of observations used.
    pub samples: usize,
    /// Brier score over the observations.
    pub brier_score: f64,
    /// Mean absolute calibration error across bins.
    pub calibration_error: f64,
}

/// One settled score/outcome observation associated with its decision timeframe.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TimeframeCalibrationObservation {
    /// Resolution the prediction described.
    pub timeframe: Timeframe,
    /// Raw model score or evidence strength.
    pub score: f64,
    /// Observed binary outcome.
    pub outcome: bool,
}

/// Calibration report for one rung of a coarse-to-fine timeframe ladder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeframeCalibrationFrame {
    /// Resolution this report describes.
    pub timeframe: Timeframe,
    /// Number of valid settled observations on this resolution.
    pub samples: usize,
    /// Empirical report, absent when this frame has fewer than 20 samples.
    pub report: Option<CalibrationReport>,
}

/// Frame-local calibration results ordered from coarsest to finest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiTimeframeCalibrationReport {
    /// Score being calibrated independently on each frame.
    pub score: f64,
    /// The reports in top-down, coarse-to-fine order.
    pub frames: Vec<TimeframeCalibrationFrame>,
}

/// Calibrate each timeframe independently without pooling outcomes across
/// resolutions.
///
/// The returned ladder is sorted coarsest-first, matching the market-analysis
/// hierarchy. A frame with too few valid observations remains present with no
/// report so callers can distinguish insufficient history from a missing rung.
#[must_use]
pub fn empirical_calibration_by_timeframe(
    observations: &[TimeframeCalibrationObservation],
    timeframes: &[Timeframe],
    score: f64,
    bins: usize,
) -> Option<MultiTimeframeCalibrationReport> {
    if timeframes.is_empty()
        || bins == 0
        || !score.is_finite()
        || !(0.0..=1.0).contains(&score)
        || observations
            .iter()
            .any(|item| !timeframes.contains(&item.timeframe))
    {
        return None;
    }

    let mut ordered = timeframes.to_vec();
    ordered.sort_unstable_by(|a, b| b.cmp(a));
    ordered.dedup();
    let frames = ordered
        .into_iter()
        .map(|timeframe| {
            let frame_observations: Vec<_> = observations
                .iter()
                .filter(|item| item.timeframe == timeframe)
                .map(|item| CalibrationObservation {
                    score: item.score,
                    outcome: item.outcome,
                })
                .collect();
            let samples = frame_observations
                .iter()
                .filter(|item| item.score.is_finite() && (0.0..=1.0).contains(&item.score))
                .count();
            TimeframeCalibrationFrame {
                timeframe,
                samples,
                report: empirical_calibration(&frame_observations, score, bins),
            }
        })
        .collect();

    Some(MultiTimeframeCalibrationReport { score, frames })
}

/// Binned empirical calibration using a fixed chronological sample.
///
/// This is isotonic-like partitioning: equal-width bins are replaced by the
/// mean outcome in the bin. It is deterministic and requires no fitting library.
#[must_use]
pub fn empirical_calibration(
    observations: &[CalibrationObservation],
    score: f64,
    bins: usize,
) -> Option<CalibrationReport> {
    if observations.is_empty() || bins == 0 || !score.is_finite() || !(0.0..=1.0).contains(&score) {
        return None;
    }
    let mut valid = observations
        .iter()
        .copied()
        .filter(|item| item.score.is_finite() && (0.0..=1.0).contains(&item.score))
        .collect::<Vec<_>>();
    if valid.len() < 20 {
        return None;
    }
    valid.sort_by(|a, b| a.score.total_cmp(&b.score));
    let mut totals = vec![0.0_f64; bins];
    let mut counts = vec![0usize; bins];
    let mut brier = 0.0;
    for item in &valid {
        let bucket = ((item.score * bins as f64) as usize).min(bins - 1);
        totals[bucket] += if item.outcome { 1.0 } else { 0.0 };
        counts[bucket] += 1;
    }
    let probability_bucket = ((score * bins as f64) as usize).min(bins - 1);
    let probability = if counts[probability_bucket] > 0 {
        totals[probability_bucket] / counts[probability_bucket] as f64
    } else {
        valid
            .iter()
            .filter(|item| item.score <= score)
            .map(|item| if item.outcome { 1.0 } else { 0.0 })
            .sum::<f64>()
            / valid
                .iter()
                .filter(|item| item.score <= score)
                .count()
                .max(1) as f64
    };
    for item in &valid {
        let bucket = ((item.score * bins as f64) as usize).min(bins - 1);
        let predicted = if counts[bucket] > 0 {
            totals[bucket] / counts[bucket] as f64
        } else {
            0.5
        };
        brier += (predicted - if item.outcome { 1.0 } else { 0.0 }).powi(2);
    }
    let mut error = 0.0;
    let mut populated = 0usize;
    for bucket in 0..bins {
        if counts[bucket] == 0 {
            continue;
        }
        let mean_score = valid
            .iter()
            .filter(|item| ((item.score * bins as f64) as usize).min(bins - 1) == bucket)
            .map(|item| item.score)
            .sum::<f64>()
            / counts[bucket] as f64;
        let mean_outcome = totals[bucket] / counts[bucket] as f64;
        error += (mean_score - mean_outcome).abs();
        populated += 1;
    }
    Some(CalibrationReport {
        probability: probability.clamp(0.0, 1.0),
        samples: valid.len(),
        brier_score: brier / valid.len() as f64,
        calibration_error: if populated == 0 {
            0.0
        } else {
            error / populated as f64
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_requires_enough_settled_observations() {
        let short = vec![
            CalibrationObservation {
                score: 0.7,
                outcome: true
            };
            10
        ];
        assert!(empirical_calibration(&short, 0.7, 10).is_none());
    }

    #[test]
    fn calibration_returns_bounded_metrics() {
        let observations: Vec<_> = (0..100)
            .map(|i| CalibrationObservation {
                score: i as f64 / 99.0,
                outcome: i >= 50,
            })
            .collect();
        let report = empirical_calibration(&observations, 0.8, 10).unwrap();
        assert!(report.samples == 100);
        assert!((0.0..=1.0).contains(&report.probability));
        assert!(report.brier_score >= 0.0);
        assert!(report.calibration_error >= 0.0);
    }

    #[test]
    fn multi_timeframe_calibration_orders_frames_and_never_pools_samples() {
        let observations = [Timeframe::D1, Timeframe::M5]
            .into_iter()
            .flat_map(|timeframe| {
                (0..20).map(move |index| TimeframeCalibrationObservation {
                    timeframe,
                    score: 0.8,
                    outcome: timeframe == Timeframe::D1 || index < 5,
                })
            })
            .collect::<Vec<_>>();

        let report = empirical_calibration_by_timeframe(
            &observations,
            &[Timeframe::M5, Timeframe::D1],
            0.8,
            10,
        )
        .unwrap();

        assert_eq!(
            report
                .frames
                .iter()
                .map(|frame| frame.timeframe)
                .collect::<Vec<_>>(),
            vec![Timeframe::D1, Timeframe::M5]
        );
        assert_eq!(report.frames[0].samples, 20);
        assert_eq!(report.frames[1].samples, 20);
        assert_eq!(report.frames[0].report.as_ref().unwrap().probability, 1.0);
        assert_eq!(report.frames[1].report.as_ref().unwrap().probability, 0.25);
    }
}
