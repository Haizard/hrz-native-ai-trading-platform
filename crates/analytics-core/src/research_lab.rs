//! Experimental market reverse-engineering laboratory.
//!
//! The six engines here compose the deterministic infrastructure already in
//! `analytics-core`. The lab does not invent a participant identity, a trained
//! model or a calibrated probability: each engine reports what its inputs
//! actually support, and the validation engine says plainly that it needs
//! historical outcomes.
//!
//! This is a research surface for generating hypotheses. It cannot place a
//! trade, and none of its findings bypass strategy rules or the risk gate.

use serde::{Deserialize, Serialize};

use crate::advanced_research::{
    analyze_cross_scale as analyze_advanced_cross_scale, analyze_frame as analyze_advanced_frame,
    AdvancedFrameReport, CrossScaleAdvancedReport,
};
use crate::complexity_methods::{
    hawkes_from_returns, multifractal_exponents, HawkesConfig, HawkesReport, MultifractalReport,
};
use crate::cross_scale::{reconstruct, CrossScaleDependency, MultiscaleReconstruction};
use crate::disciplines::{analyze_hidden_state, analyze_structure};
use crate::forecast::{bootstrap_forecast, ForecastSpec};
use crate::hierarchy::Direction;
use crate::market_mechanics::{estimate_dealer_state, estimate_participant_mix};
use crate::market_state_discovery::{
    discover_market_states, MarketStateDiscoveryConfig, MarketStateDiscoveryReport,
};
use crate::multiscale::{MultiTimeframeObservation, TimeframeObservation};
use crate::research_methods::{
    bocpd, extreme_value_tail, hurst_exponent, particle_filter_distribution,
    split_conformal_interval, wavelet_multiresolution, ConformalInterval, ExtremeValueReport,
    ParticleFilterStep, WaveletScaleEnergy,
};
use crate::types::{Candle, Timeframe};

/// The six engines, in the order the research programme defines them.
pub const ENGINE_NAMES: [&str; 6] = [
    "structural_discovery",
    "participant_behaviour",
    "market_state",
    "information_discovery",
    "scenario_simulation",
    "prediction_validation",
];

/// Configuration for one lab run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LabConfig {
    /// Minimum completed bars an engine needs before concluding anything.
    pub min_bars: usize,
    /// Forecast horizon in finest-frame bars.
    pub forecast_steps: usize,
    /// Number of bootstrap paths in the scenario cone.
    pub forecast_paths: usize,
    /// Caller-supplied seed, so a run can be reproduced exactly.
    pub seed: u64,
}

impl Default for LabConfig {
    fn default() -> Self {
        Self {
            min_bars: 30,
            forecast_steps: 12,
            forecast_paths: 200,
            seed: 0x5EED_1234_5678_9ABC,
        }
    }
}

/// One engine's finding. `evidence_strength` is not a probability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabFinding {
    /// Engine that produced the finding.
    pub engine: String,
    /// Frame it describes, when applicable.
    pub timeframe: Option<Timeframe>,
    /// Directional lean. `Neutral` for non-evidence engines.
    pub direction: Direction,
    /// Evidence strength in `[0, 1]`.
    pub evidence_strength: f64,
    /// Human-readable observation for research and chart display.
    pub observation: String,
}

/// A seeded bootstrap scenario cone, summarised for display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioSummary {
    /// Frame the scenarios were simulated from.
    pub timeframe: Timeframe,
    /// Last known close the paths start from.
    pub start: f64,
    /// Median price at the horizon.
    pub median_horizon: f64,
    /// Fifth-percentile price at the horizon.
    pub lower_05: f64,
    /// Ninety-fifth-percentile price at the horizon.
    pub upper_95: f64,
    /// Simulated path count actually used.
    pub paths: usize,
    /// Horizon in bars.
    pub steps: usize,
}

/// Research findings computed independently for one completed timeframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabFrameReport {
    /// Resolution analyzed.
    pub timeframe: Timeframe,
    /// Findings supported by this frame's completed candles.
    pub findings: Vec<LabFinding>,
    /// Seeded scenario cone for this frame, when enough returns are available.
    pub scenario: Option<ScenarioSummary>,
    /// Multi-resolution Haar detail energies over log returns.
    #[serde(default)]
    pub wavelet_scales: Vec<WaveletScaleEnergy>,
    /// Hurst persistence estimate over frame log returns.
    #[serde(default)]
    pub hurst_exponent: Option<f64>,
    /// Generalized Hurst estimates; unavailable when the frame is too short.
    #[serde(default)]
    pub multifractal: Option<MultifractalReport>,
    /// Fixed-parameter local-level filter posterior for the newest close.
    #[serde(default)]
    pub particle_filter: Option<ParticleFilterStep>,
    /// Empirical absolute-return tail estimate, when enough exceedances exist.
    #[serde(default)]
    pub extreme_value: Option<ExtremeValueReport>,
    /// Fixed-kernel event-clustering diagnostic from candle-derived jumps.
    #[serde(default)]
    pub hawkes: Option<HawkesReport>,
    /// One-step log-return interval from trailing absolute residuals.
    #[serde(default)]
    pub conformal_one_step_return: Option<ConformalInterval>,
    /// BOCPD's newest most-probable run length, in completed bars.
    #[serde(default)]
    pub bocpd_run_length: Option<usize>,
    /// Additional deterministic methods, conditioned on strictly higher frames.
    #[serde(default)]
    pub advanced: AdvancedFrameReport,
}

/// Result of running all six engines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabReport {
    /// Instrument analysed.
    pub instrument_id: String,
    /// Decision instant, in unix nanoseconds.
    pub decision_timestamp: i64,
    /// One finding per engine.
    pub findings: Vec<LabFinding>,
    /// Per-timeframe findings and scenario summaries, ordered coarse-to-fine.
    #[serde(default)]
    pub frame_reports: Vec<LabFrameReport>,
    /// Cross-frame dependence, including directional transfer entropy when
    /// enough aligned samples are available.
    #[serde(default)]
    pub cross_scale_dependencies: Vec<CrossScaleDependency>,
    /// Research methods that compare adjacent timeframes and distribution geometry.
    #[serde(default)]
    pub cross_scale_advanced: CrossScaleAdvancedReport,
    /// Independent fixed-rule state, auction, session, and price-zone research.
    #[serde(default)]
    pub market_state_discovery: MarketStateDiscoveryReport,
    /// Scenario cone, when the bootstrap engine had enough returns.
    pub scenarios: Option<ScenarioSummary>,
    /// Majority direction of finest-frame and cross-scale evidence findings;
    /// neutral on a tie. This is a research summary, not a trade signal.
    pub consensus: Direction,
    /// Statements about what this run does not establish.
    pub limitations: Vec<String>,
}

fn bounded(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Heuristic aggressor dominance from completed candles.
///
/// This does **not** identify a participant class: it only reports the
/// buy/sell volume split and candle bodies visible in the data. Calling it
/// "institutional flow" would be a claim the data cannot support.
fn participant_finding(candles: &[Candle], timeframe: Timeframe) -> LabFinding {
    let mix = estimate_participant_mix(candles);
    let dealer = estimate_dealer_state(candles);
    let (buy, sell) = candles
        .iter()
        .fold((0.0_f64, 0.0_f64), |(buy, sell), candle| {
            (
                buy + candle.buy_volume.max(0.0),
                sell + candle.sell_volume.max(0.0),
            )
        });
    let raw = if buy + sell > 0.0 {
        (buy - sell) / (buy + sell)
    } else {
        0.0
    };
    let proxy = mix
        .as_ref()
        .map_or(0.0, |mix| mix.informed_trader - mix.trend_follower * 0.5);
    let dominance = raw * 0.7 + proxy * 0.3;
    let direction = if dominance > 0.1 {
        Direction::Bullish
    } else if dominance < -0.1 {
        Direction::Bearish
    } else {
        Direction::Neutral
    };
    let observation = match (mix, dealer) {
        (Some(mix), Some(dealer)) => format!(
            "participant proxy: maker {:.2}, trend {:.2}, noise {:.2}, informed {:.2}; dealer exposure {:.2}; {}",
            mix.market_maker,
            mix.trend_follower,
            mix.noise_trader,
            mix.informed_trader,
            dealer.exposure,
            mix.limitation
        ),
        _ => "insufficient data for a participant proxy".to_string(),
    };
    LabFinding {
        engine: "participant_behaviour".to_string(),
        timeframe: Some(timeframe),
        direction,
        evidence_strength: bounded(dominance.abs()),
        observation,
    }
}

fn structural_finding(frame: &TimeframeObservation, min_bars: usize) -> Option<LabFinding> {
    if frame.completed().len() < min_bars {
        return None;
    }
    let analysis = analyze_structure(frame)?;
    Some(LabFinding {
        engine: "structural_discovery".to_string(),
        timeframe: Some(frame.timeframe),
        direction: analysis.direction,
        evidence_strength: analysis.evidence_strength,
        observation: analysis.structural_observations.join("; "),
    })
}

fn market_state_finding(frame: &TimeframeObservation, min_bars: usize) -> Option<LabFinding> {
    if frame.completed().len() < min_bars {
        return None;
    }
    let analysis = analyze_hidden_state(frame)?;
    Some(LabFinding {
        engine: "market_state".to_string(),
        timeframe: Some(frame.timeframe),
        direction: analysis.direction,
        evidence_strength: analysis.evidence_strength,
        observation: analysis.structural_observations.join("; "),
    })
}

fn information_finding(
    observation: &MultiTimeframeObservation,
    reconstruction: &MultiscaleReconstruction,
) -> Option<LabFinding> {
    let Some(strongest) = reconstruction
        .dependencies
        .iter()
        .max_by(|a, b| a.normalized_dependence.total_cmp(&b.normalized_dependence))
    else {
        return Some(LabFinding {
            engine: "information_discovery".to_string(),
            timeframe: observation.lowest().map(|frame| frame.timeframe),
            direction: Direction::Neutral,
            evidence_strength: 0.0,
            observation: "no aligned cross-scale samples: the frames cover different time spans"
                .to_string(),
        });
    };
    Some(LabFinding {
        engine: "information_discovery".to_string(),
        timeframe: Some(strongest.lower_timeframe),
        direction: reconstruction.consensus,
        evidence_strength: bounded(strongest.normalized_dependence),
        observation: format!(
            "{} -> {} mutual information {:.3} bits over {} aligned bars; transfer entropy {}; whole-bar circular-shift p-value {}; shifts {}; {}",
            strongest.higher_timeframe,
            strongest.lower_timeframe,
            strongest.mutual_information_bits,
            strongest.samples,
            strongest
                .transfer_entropy_bits
                .map_or_else(|| "unavailable".to_string(), |value| format!("{value:.3} bits")),
            strongest
                .transfer_entropy_shift_p_value
                .map_or_else(|| "unavailable".to_string(), |value| format!("{value:.3}")),
            strongest.transfer_entropy_shift_count,
            if strongest.statistical_significance.is_none() {
                "mutual-information significance not evaluated"
            } else {
                "mutual-information significance supplied externally"
            }
        ),
    })
}

fn scenario_finding(
    frame: &TimeframeObservation,
    config: &LabConfig,
) -> (Option<LabFinding>, Option<ScenarioSummary>) {
    let closes: Vec<f64> = frame
        .completed()
        .iter()
        .map(|candle| candle.close)
        .collect();
    let spec = ForecastSpec {
        steps: config.forecast_steps,
        paths: config.forecast_paths,
        seed: config.seed,
        vol_scale: 1.0,
    };
    let Some(forecast) = bootstrap_forecast(&closes, &spec) else {
        return (None, None);
    };
    let Some(last) = forecast.steps.last() else {
        return (None, None);
    };
    let summary = ScenarioSummary {
        timeframe: frame.timeframe,
        start: forecast.start,
        median_horizon: last[2],
        lower_05: last[0],
        upper_95: last[4],
        paths: forecast.paths,
        steps: forecast.steps.len(),
    };
    let finding = LabFinding {
        engine: "scenario_simulation".to_string(),
        timeframe: Some(frame.timeframe),
        direction: Direction::Neutral,
        evidence_strength: 0.0,
        observation: format!(
            "bootstrap cone {:.2}..{:.2} around median {:.2} over {} bars (scenario, not evidence)",
            summary.lower_05, summary.upper_95, summary.median_horizon, summary.steps
        ),
    };
    (Some(finding), Some(summary))
}

fn log_returns(candles: &[Candle]) -> Vec<f64> {
    candles
        .windows(2)
        .filter(|pair| pair[0].close > 0.0 && pair[1].close > 0.0)
        .map(|pair| (pair[1].close / pair[0].close).ln())
        .collect()
}

fn particle_filter_finding(
    frame: &TimeframeObservation,
    config: &LabConfig,
) -> Option<ParticleFilterStep> {
    if frame.completed().len() < 30 {
        return None;
    }
    let closes: Vec<f64> = frame
        .completed()
        .iter()
        .map(|candle| candle.close)
        .collect();
    let latest = *closes.last()?;
    if latest <= 0.0 || !latest.is_finite() {
        return None;
    }
    let process_noise = (latest * 0.0005).max(f64::EPSILON);
    let observation_noise = (latest * 0.002).max(f64::EPSILON);
    particle_filter_distribution(
        &closes,
        128,
        process_noise,
        observation_noise,
        config.seed ^ frame.timeframe.nanos() as u64,
    )?
    .pop()
}

fn quantitative_frame_details(
    frame: &TimeframeObservation,
    config: &LabConfig,
) -> (
    Vec<WaveletScaleEnergy>,
    Option<f64>,
    Option<MultifractalReport>,
    Option<ParticleFilterStep>,
    Option<ExtremeValueReport>,
    Option<HawkesReport>,
    Option<ConformalInterval>,
    Option<usize>,
) {
    let returns = log_returns(frame.completed());
    let wavelets = if returns.len() >= 16 {
        wavelet_multiresolution(&returns, 5).unwrap_or_default()
    } else {
        Vec::new()
    };
    let hurst = hurst_exponent(&returns, 2, 8);
    let multifractal = multifractal_exponents(&returns, &[0.5, 1.0, 2.0, 3.0], 2, 16);
    let particle = particle_filter_finding(frame, config);
    let absolute_returns: Vec<f64> = returns.iter().map(|value| value.abs()).collect();
    let extreme_value = extreme_value_tail(&absolute_returns, 0.8);
    let hawkes = hawkes_from_returns(&returns, &HawkesConfig::default());
    let residuals: Vec<f64> = returns
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .collect();
    let conformal = (residuals.len() >= 20)
        .then(|| split_conformal_interval(returns.last().copied()?, &residuals, 0.1))
        .flatten();
    let change_point = (returns.len() >= 30)
        .then(|| bocpd(&returns, 0.05, 0.0001))
        .flatten()
        .and_then(|run_lengths| run_lengths.last().copied());
    (
        wavelets,
        hurst,
        multifractal,
        particle,
        extreme_value,
        hawkes,
        conformal,
        change_point,
    )
}

fn validation_finding() -> LabFinding {
    LabFinding {
        engine: "prediction_validation".to_string(),
        timeframe: None,
        direction: Direction::Neutral,
        evidence_strength: 0.0,
        observation:
            "requires historical outcomes: use validation::compare_hierarchies on a labelled series"
                .to_string(),
    }
}

/// Run all six engines over one multiscale observation.
///
/// Engines that cannot conclude from the supplied data are omitted rather than
/// given a fabricated result. The validation engine always reports its
/// requirement instead of scoring an unlabelled observation.
#[must_use]
pub fn run_lab(observation: &MultiTimeframeObservation, config: &LabConfig) -> LabReport {
    let reconstruction = reconstruct(observation);
    let frame_reports: Vec<_> = observation
        .frames
        .iter()
        .enumerate()
        .map(|(frame_index, frame)| {
            let higher_bias_score = observation.frames[..frame_index]
                .iter()
                .filter_map(analyze_structure)
                .map(|analysis| match analysis.direction {
                    Direction::Bullish => analysis.evidence_strength.clamp(0.0, 1.0),
                    Direction::Bearish => -analysis.evidence_strength.clamp(0.0, 1.0),
                    Direction::Neutral => 0.0,
                })
                .sum::<f64>();
            let higher_timeframe_bias = if higher_bias_score > 0.1 {
                Some(Direction::Bullish)
            } else if higher_bias_score < -0.1 {
                Some(Direction::Bearish)
            } else if frame_index > 0 {
                Some(Direction::Neutral)
            } else {
                None
            };
            let mut findings = Vec::with_capacity(4);
            if let Some(finding) = structural_finding(frame, config.min_bars) {
                findings.push(finding);
            }
            findings.push(participant_finding(frame.completed(), frame.timeframe));
            if let Some(finding) = market_state_finding(frame, config.min_bars) {
                findings.push(finding);
            }
            let (scenario_finding, scenario) = scenario_finding(frame, config);
            if let Some(finding) = scenario_finding {
                findings.push(finding);
            }
            let (
                wavelet_scales,
                hurst_exponent,
                multifractal,
                particle_filter,
                extreme_value,
                hawkes,
                conformal_one_step_return,
                bocpd_run_length,
            ) = quantitative_frame_details(frame, config);
            LabFrameReport {
                timeframe: frame.timeframe,
                findings,
                scenario,
                wavelet_scales,
                hurst_exponent,
                multifractal,
                particle_filter,
                extreme_value,
                hawkes,
                conformal_one_step_return,
                bocpd_run_length,
                advanced: analyze_advanced_frame(frame, higher_timeframe_bias),
            }
        })
        .collect();
    let finest_timeframe = observation.lowest().map(|frame| frame.timeframe);
    let finest_report = frame_reports
        .iter()
        .find(|report| Some(report.timeframe) == finest_timeframe);
    let scenarios = finest_report.and_then(|report| report.scenario.clone());
    let mut findings = finest_report.map_or_else(Vec::new, |report| report.findings.clone());
    if let Some(finding) = information_finding(observation, &reconstruction) {
        findings.push(finding);
    }
    findings.push(validation_finding());

    let bullish = findings
        .iter()
        .filter(|finding| finding.direction == Direction::Bullish)
        .count();
    let bearish = findings
        .iter()
        .filter(|finding| finding.direction == Direction::Bearish)
        .count();
    let consensus = if bullish > bearish {
        Direction::Bullish
    } else if bearish > bullish {
        Direction::Bearish
    } else {
        Direction::Neutral
    };

    LabReport {
        instrument_id: observation.instrument_id.clone(),
        decision_timestamp: observation.decision_timestamp,
        findings,
        frame_reports,
        cross_scale_dependencies: reconstruction.dependencies,
        cross_scale_advanced: analyze_advanced_cross_scale(observation),
        market_state_discovery: discover_market_states(
            observation,
            &MarketStateDiscoveryConfig::default(),
        ),
        scenarios,
        consensus,
        limitations: vec![
            "engine findings are hypotheses, not calibrated probabilities".to_string(),
            "participant behaviour is a volume heuristic, not participant identification"
                .to_string(),
            "scenario cones are resampled history, not forecasts of a fitted model".to_string(),
            "per-frame findings are not merged into a cross-frame directional vote".to_string(),
            "no engine in this report was validated against out-of-sample outcomes".to_string(),
            "advanced-method outputs are exploratory measurements; they do not establish an edge or authorize execution".to_string(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiscale::TimeframeObservation as Frame;
    use crate::types::Candle;

    const MIN: i64 = 60_000_000_000;

    fn observation(bullish: bool) -> MultiTimeframeObservation {
        let decision = 2000 * MIN;
        let frames = [Timeframe::H1, Timeframe::M15, Timeframe::M1]
            .into_iter()
            .map(|timeframe| {
                let count = (decision / timeframe.nanos()).clamp(1, 80) as usize;
                let candles: Vec<Candle> = (0..count)
                    .map(|i| {
                        let open = 100.0 + i as f64 * 0.3 + (i % 5) as f64 * 0.05;
                        let close = if bullish { open + 0.5 } else { open - 0.5 };
                        Candle {
                            symbol: "BTCUSDT".to_string(),
                            timeframe,
                            open_time: i as i64 * timeframe.nanos(),
                            open,
                            high: open.max(close) + 0.2,
                            low: open.min(close) - 0.2,
                            close,
                            volume: 10.0,
                            buy_volume: if bullish { 7.0 } else { 3.0 },
                            sell_volume: if bullish { 3.0 } else { 7.0 },
                        }
                    })
                    .collect();
                Frame::from_candles(timeframe, "BTCUSDT", &candles, decision, "test", 1).unwrap()
            })
            .collect();
        MultiTimeframeObservation::new("BTCUSDT", decision, frames).unwrap()
    }

    #[test]
    fn all_six_engines_report_something_on_a_usable_observation() {
        let report = run_lab(&observation(true), &LabConfig::default());
        let engines: Vec<&str> = report.findings.iter().map(|f| f.engine.as_str()).collect();
        for name in ENGINE_NAMES {
            assert!(engines.contains(&name), "missing engine {name}");
        }
        assert_eq!(report.findings.len(), 6);
        assert!(report.scenarios.is_some());
    }

    #[test]
    fn frame_findings_are_computed_for_each_requested_timeframe() {
        let report = run_lab(&observation(true), &LabConfig::default());
        assert_eq!(
            report
                .frame_reports
                .iter()
                .map(|frame| frame.timeframe)
                .collect::<Vec<_>>(),
            vec![Timeframe::H1, Timeframe::M15, Timeframe::M1]
        );
        for frame in &report.frame_reports {
            assert!(frame
                .findings
                .iter()
                .any(|finding| finding.engine == "participant_behaviour"));
            assert!(frame
                .findings
                .iter()
                .any(|finding| finding.engine == "structural_discovery"));
            assert!(frame
                .findings
                .iter()
                .any(|finding| finding.engine == "market_state"));
            assert!(frame.scenario.is_some());
            assert!(!frame.wavelet_scales.is_empty());
            assert!(frame.particle_filter.is_some());
            assert!(frame.hawkes.is_some());
            assert!(frame.conformal_one_step_return.is_some());
            assert!(frame.bocpd_run_length.is_some());
            assert_eq!(frame.advanced.timeframe, Some(frame.timeframe));
        }
        assert_eq!(report.frame_reports[0].advanced.higher_timeframe_bias, None);
        assert!(report.frame_reports[1]
            .advanced
            .higher_timeframe_bias
            .is_some());
        assert_eq!(report.cross_scale_dependencies.len(), 3);
        assert_eq!(report.market_state_discovery.frames.len(), 3);
        assert!(report.market_state_discovery.frames[0]
            .higher_timeframe_context
            .is_none());
        assert!(report.market_state_discovery.frames[1]
            .higher_timeframe_context
            .is_some());
        let serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(
            serialized
                .pointer("/market_state_discovery/frames")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(3)
        );
    }

    #[test]
    fn non_evidence_engines_do_not_claim_direction_or_strength() {
        let report = run_lab(&observation(true), &LabConfig::default());
        for finding in report
            .findings
            .iter()
            .filter(|f| f.engine == "scenario_simulation" || f.engine == "prediction_validation")
        {
            assert_eq!(finding.direction, Direction::Neutral);
            assert_eq!(finding.evidence_strength, 0.0);
        }
    }

    #[test]
    fn evidence_is_bounded_and_consensus_follows_the_data() {
        let bullish = run_lab(&observation(true), &LabConfig::default());
        let bearish = run_lab(&observation(false), &LabConfig::default());
        assert_eq!(bullish.consensus, Direction::Bullish);
        assert_eq!(bearish.consensus, Direction::Bearish);
        assert!(bullish
            .findings
            .iter()
            .all(|f| { f.evidence_strength >= 0.0 && f.evidence_strength <= 1.0 }));
    }

    #[test]
    fn scenarios_have_ordered_quantiles() {
        let report = run_lab(&observation(true), &LabConfig::default());
        let cone = report.scenarios.unwrap();
        assert!(cone.lower_05 <= cone.median_horizon);
        assert!(cone.median_horizon <= cone.upper_95);
        assert!(cone.start.is_finite() && cone.paths > 0 && cone.steps > 0);
    }

    #[test]
    fn insufficient_data_is_reported_not_fabricated() {
        let tiny = MultiTimeframeObservation::new(
            "BTCUSDT",
            MIN * 40,
            vec![Frame::from_candles(
                Timeframe::M1,
                "BTCUSDT",
                &observation(true).lowest().unwrap().completed()[..2],
                MIN * 40,
                "test",
                1,
            )
            .unwrap()],
        )
        .unwrap();
        let report = run_lab(&tiny, &LabConfig::default());
        assert!(report
            .findings
            .iter()
            .all(|f| f.engine != "structural_discovery"));
        assert!(report.findings.iter().all(|f| f.engine != "market_state"));
        assert!(report.frame_reports[0]
            .findings
            .iter()
            .all(|f| f.engine != "structural_discovery" && f.engine != "market_state"));
        assert!(report
            .findings
            .iter()
            .any(|f| f.engine == "prediction_validation"));
    }

    #[test]
    fn runs_are_reproducible() {
        let config = LabConfig::default();
        assert_eq!(
            run_lab(&observation(true), &config),
            run_lab(&observation(true), &config)
        );
    }
}
