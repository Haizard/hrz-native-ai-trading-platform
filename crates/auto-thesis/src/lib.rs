//! Deterministic thesis generation for watched symbols.
//!
//! No LLM is involved. The Core Analytics scanner proposes a setup from
//! completed candles, optional settled observations qualify its top-down
//! context, the thesis stays **pending** until price reaches the entry, and a
//! pure price check settles it as triggered, invalidated, hit or expired. The
//! gateway owns persistence and scheduling; this crate owns the arithmetic
//! and the lifecycle rules.

use analytics_core::events::{detect_events, EventConfig};
use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::opportunity_scanner::InstrumentRegistry;
use analytics_core::opportunity_scanner::{scan_instrument, InstrumentProfile};
use analytics_core::specialized_strategies::{analyze_specialized_ladder, strategy_for_symbol};
use analytics_core::types::{Candle, Timeframe};
use analytics_core::{
    analyze_hierarchy, analyze_top_down_families, analyze_top_down_specialists, build_market_state,
    consolidate_market_conclusion, empirical_calibration_by_timeframe, jump_process_by_timeframe,
    run_lab, unify_opportunities, ChartIntelligenceConfig, LabConfig, MarketStateConfig,
    MarkovEvidence, SpecialistAnalysisConfig, SpecialistFrameInput, StrategyPolicy,
    TimeframeCalibrationObservation,
};
use hierarchical_intelligence::{
    analyze_hierarchy as analyze_markov_hierarchy, HierarchicalMarkovConfig,
};
use market_data::concepts::concept_evidence_lines;
use serde::{Deserialize, Serialize};

/// Lifecycle of an automatically generated setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoSetupStatus {
    /// Waiting for price to reach the entry zone.
    Pending,
    /// Price reached the entry; the setup is live but not yet resolved.
    Triggered,
    /// Price closed beyond the stop before the entry was reached.
    Invalidated,
    /// Price reached the target zone.
    TargetReached,
    /// The pending window elapsed without a tag.
    Expired,
}

/// A setup generated without AI, with an explicit pending window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoSetup {
    /// Instrument.
    pub symbol: String,
    /// Decision timeframe.
    pub timeframe: Timeframe,
    /// Direction.
    pub direction: String,
    /// Entry zone lower edge.
    pub entry_low: f64,
    /// Entry zone upper edge.
    pub entry_high: f64,
    /// Stop zone lower edge.
    pub stop_low: f64,
    /// Stop zone upper edge.
    pub stop_high: f64,
    /// Target zone lower edge.
    pub target_low: f64,
    /// Target zone upper edge.
    pub target_high: f64,
    /// Confidence from the scanner; a ranking score, not a probability.
    pub confidence: f64,
    /// Stages the deterministic scanner passed.
    pub evidence: Vec<String>,
    /// When the setup was generated, unix nanoseconds.
    pub generated_at_ns: i64,
    /// When the pending window ends, unix nanoseconds.
    pub expires_at_ns: i64,
    /// Current lifecycle state.
    pub status: AutoSetupStatus,
}

impl AutoSetup {
    /// Whether the setup is still usable.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(
            self.status,
            AutoSetupStatus::Pending | AutoSetupStatus::Triggered
        )
    }

    /// Advance the setup from a price observation.
    ///
    /// Resolution order matters: a stop hit wins before an entry tag, because
    /// a price that gaps through the zone is not a filled entry.
    pub fn observe_price(&mut self, price: f64, now_ns: i64) {
        if !self.is_active() {
            return;
        }
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        let is_long = self.direction.eq_ignore_ascii_case("Bullish");
        let stop_hit = if is_long {
            price <= self.stop_high
        } else {
            price >= self.stop_low
        };
        if stop_hit {
            self.status = AutoSetupStatus::Invalidated;
            return;
        }
        let target_hit = if is_long {
            price >= self.target_low
        } else {
            price <= self.target_high
        };
        if target_hit && self.status == AutoSetupStatus::Triggered {
            self.status = AutoSetupStatus::TargetReached;
            return;
        }
        let entry_hit = price >= self.entry_low && price <= self.entry_high;
        if entry_hit && self.status == AutoSetupStatus::Pending {
            self.status = AutoSetupStatus::Triggered;
            return;
        }
        if now_ns > self.expires_at_ns && self.status == AutoSetupStatus::Pending {
            self.status = AutoSetupStatus::Expired;
        }
    }
}

/// Configuration for automatic thesis generation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoThesisConfig {
    /// How long a pending entry remains valid, in minutes.
    pub wait_minutes: i64,
    /// Minimum scanner ranking score required to publish a setup.
    pub min_score: f64,
}

impl Default for AutoThesisConfig {
    fn default() -> Self {
        Self {
            wait_minutes: 20,
            min_score: 0.5,
        }
    }
}

/// Concept Registry evidence for the same bars the scanner read.
///
/// Kept separate from setup selection so a detector can never quietly change
/// the geometry or turn a pending setup into an immediate entry. The lines are
/// the same `[concept v..] direction level -- status` strings the agent cites.
#[must_use]
fn concept_evidence(symbol: &str, series: &[(Timeframe, Vec<Candle>)]) -> Vec<String> {
    let mut evidence = Vec::new();
    for (timeframe, bars) in series {
        let events = detect_events(bars, symbol, &EventConfig::default());
        for line in concept_evidence_lines(events.iter(), 4) {
            evidence.push(format!("{timeframe}: {line}"));
        }
    }
    evidence
}

/// Generate a pending setup from completed candles across a timeframe ladder.
///
/// `series` is keyed by timeframe and must contain the finest frame. When the
/// deterministic scanner refuses a candidate, this returns `None` rather than
/// inventing a trade — the watchlist must be allowed to find nothing.
#[must_use]
pub fn generate_setup(
    symbol: &str,
    series: &[(Timeframe, Vec<Candle>)],
    observed_at_ns: i64,
    config: &AutoThesisConfig,
) -> Option<AutoSetup> {
    generate_setup_with_calibration(symbol, series, observed_at_ns, config, &[])
}

/// Generate a setup and qualify its top-down summary with comparable,
/// timeframe-local settled predictions when they are available.
#[must_use]
pub fn generate_setup_with_calibration(
    symbol: &str,
    series: &[(Timeframe, Vec<Candle>)],
    observed_at_ns: i64,
    config: &AutoThesisConfig,
    calibration_observations: &[TimeframeCalibrationObservation],
) -> Option<AutoSetup> {
    if series.is_empty() {
        return None;
    }
    let observation = MultiTimeframeObservation::from_series(
        symbol,
        observed_at_ns,
        series.to_vec(),
        "auto-thesis",
        2,
    )
    .ok()?;
    let ladder: Vec<Timeframe> = observation
        .frames
        .iter()
        .map(|frame| frame.timeframe)
        .collect();
    let registry = InstrumentRegistry::new();
    let profile = registry
        .get(symbol)
        .map(|entry| entry.profile.clone())
        .unwrap_or_else(|| InstrumentProfile::new(symbol, ladder.clone()));
    let verdict = scan_instrument(&profile, &observation, "statistical");
    if verdict.ranking_score < config.min_score {
        return None;
    }
    let setup = verdict.setup?;
    let indicator_inputs: Vec<_> = observation
        .frames
        .iter()
        .map(|frame| (frame.timeframe, frame.candles.clone(), None))
        .collect();
    let indicator_heatmap = analytics_core::indicator_heatmap::calculate(
        symbol,
        observation.frames[0].timeframe,
        &indicator_inputs,
    );
    let indicator_concepts = analyze_top_down_families(&indicator_heatmap);
    let specialist_inputs: Vec<_> = observation
        .frames
        .iter()
        .map(|frame| SpecialistFrameInput {
            timeframe: frame.timeframe,
            candles: &frame.candles,
            trades: None,
            trade_error: Some("auto-thesis receives candle-only inputs"),
        })
        .collect();
    let specialist_report =
        analyze_top_down_specialists(&specialist_inputs, SpecialistAnalysisConfig::default());

    // Concept Registry detections ride the deterministic setup as evidence as
    // well. They are facts about the same bars, formatted by the same helper
    // the LLM theses cite, so an auto setup and an AI thesis never disagree
    // about what a BOS or an FVG was. They inform the reason list; they do not
    // override the scanner's geometry or turn a pending setup into an entry.
    let mut evidence = verdict.reasons;
    evidence.extend(concept_evidence(symbol, series));
    let opportunity_policy = match analyze_hierarchy(&observation, "bayesian", "auto-thesis") {
        Some(analysis) => {
            let higher_direction = analysis
                .timeframe_results
                .first()
                .map_or(analytics_core::hierarchy::Direction::Neutral, |frame| {
                    frame.direction
                });
            let higher_confirmed = analysis.timeframe_results.iter().all(|frame| {
                frame.direction == higher_direction
                    || frame.direction == analytics_core::hierarchy::Direction::Neutral
            });
            let chart_config = ChartIntelligenceConfig {
                symbol: symbol.to_string(),
                timeframe: setup.timeframe,
                policy: StrategyPolicy::HierarchicalConfirmation,
                enabled_disciplines: vec!["bayesian".to_string()],
                min_evidence_strength: 0.5,
            };
            let opportunities = unify_opportunities(
                &chart_config,
                higher_direction,
                higher_confirmed,
                &[],
                &analysis.lower_timeframe_candidates,
                std::slice::from_ref(&setup),
            );
            format!(
                "top-down opportunity policy HierarchicalConfirmation: higher direction {:?}, confirmed {}; decisions {:?}",
                higher_direction,
                higher_confirmed,
                opportunities
                    .iter()
                    .map(|opportunity| (
                        opportunity.timeframe,
                        opportunity.direction,
                        opportunity.decision
                    ))
                    .collect::<Vec<_>>()
            )
        }
        None => "top-down opportunity policy unavailable because Bayesian hierarchy could not be resolved".to_string(),
    };
    evidence.push(opportunity_policy);
    for frame in &observation.frames {
        match build_market_state(&frame.candles, &[], &MarketStateConfig::default()) {
            Some(state) => evidence.push(format!(
                "{} candle-derived market state: trend {:?}, CVD {:.6}, VWAP {:?}, POC {:.6}, value area {:.6}..{:.6}; tick-based diagnostics unavailable to auto-thesis",
                frame.timeframe,
                state.trend,
                state.cvd,
                state.vwap,
                state.poc,
                state.val,
                state.vah
            )),
            None => evidence.push(format!(
                "{} market state unavailable because the frame has no completed candles",
                frame.timeframe
            )),
        }
    }
    evidence.push(format!(
        "top-down indicator-family analysis: {}",
        indicator_concepts.summary
    ));
    for family in &indicator_concepts.families {
        evidence.push(format!(
            "{} indicator family: context timeframe {:?}, direction {:?}, status {:?}, conflicts {:?}",
            family.name,
            family.context_timeframe,
            family.direction,
            family.status,
            family.conflicting_timeframes
        ));
    }
    evidence.push(format!(
        "top-down specialist analysis: {}",
        specialist_report.summary
    ));
    for frame in &specialist_report.zones {
        evidence.push(format!(
            "{} zone context: higher timeframe {:?}, {} overlapping bands",
            frame.timeframe, frame.context_timeframe, frame.zones_overlapping_context
        ));
    }
    for (name, status, direction, context, conflicts) in [
        (
            "patterns",
            specialist_report.patterns.status,
            specialist_report.patterns.direction,
            specialist_report.patterns.context_timeframe,
            specialist_report.patterns.conflicting_timeframes.as_slice(),
        ),
        (
            "liquidity",
            specialist_report.liquidity.status,
            specialist_report.liquidity.direction,
            specialist_report.liquidity.context_timeframe,
            specialist_report
                .liquidity
                .conflicting_timeframes
                .as_slice(),
        ),
        (
            "order flow",
            specialist_report.order_flow.status,
            specialist_report.order_flow.direction,
            specialist_report.order_flow.context_timeframe,
            specialist_report
                .order_flow
                .conflicting_timeframes
                .as_slice(),
        ),
    ] {
        evidence.push(format!(
            "top-down {name}: context timeframe {context:?}, direction {direction:?}, status {status:?}, conflicts {conflicts:?}"
        ));
    }
    let specialized_strategy = strategy_for_symbol(symbol);
    let specialized_report =
        specialized_strategy.map(|strategy| analyze_specialized_ladder(&observation, strategy));
    if let Some(report) = &specialized_report {
        evidence.push(format!(
            "specialized strategy: {} (top-down status: {:?})",
            report.strategy.id(),
            report.status
        ));
        for frame in &report.frames {
            if let Some(specialized_setup) = &frame.setup {
                evidence.push(format!(
                    "{}: {} candidate, direction bias {:.2}, entry {:.6}..{:.6}, invalidation {:.6}",
                    frame.timeframe,
                    report.strategy.id(),
                    specialized_setup.direction_bias,
                    specialized_setup.entry_low,
                    specialized_setup.entry_high,
                    specialized_setup.invalidation
                ));
                evidence.extend(
                    specialized_setup
                        .reasons
                        .iter()
                        .map(|reason| format!("{}: {reason}", frame.timeframe)),
                );
            }
        }
        if report.higher_timeframe_conflict {
            evidence.push(
                "specialized candidates conflict across timeframes; treat as context, not confirmation"
                    .into(),
            );
        }
    }
    let hierarchy = analyze_hierarchy(&observation, "statistical", "1.0")?;
    let structure_hierarchy = analyze_hierarchy(&observation, "structure", "1.0");
    let (markov_evidence, markov_summary) =
        match analyze_markov_hierarchy(&observation, &HierarchicalMarkovConfig::default()) {
            Ok(report) => {
                let direction = if report.conditioned_bias > 0.0 {
                    analytics_core::hierarchy::Direction::Bullish
                } else if report.conditioned_bias < 0.0 {
                    analytics_core::hierarchy::Direction::Bearish
                } else {
                    analytics_core::hierarchy::Direction::Neutral
                };
                (
                    MarkovEvidence::Direction(direction),
                    format!(
                    "top-down Markov: conditioned bias {:.3}; frame biases {:?}; limitation: {}",
                    report.conditioned_bias,
                    report
                        .frames
                        .iter()
                        .map(|frame| (frame.timeframe, frame.directional_bias))
                        .collect::<Vec<_>>(),
                    report.limitation
                ),
                )
            }
            Err(reason) => (
                MarkovEvidence::Unavailable,
                format!("top-down Markov analysis unavailable: {reason}"),
            ),
        };
    evidence.push(markov_summary);

    let research_lab = run_lab(&observation, &LabConfig::default());
    evidence.push(format!(
        "multi-timeframe research lab: {} frame reports; {} cross-scale findings; consensus {:?} is a research summary, not a trade signal",
        research_lab.frame_reports.len(),
        research_lab.findings.len(),
        research_lab.consensus
    ));
    for frame in &research_lab.frame_reports {
        evidence.push(format!(
            "{} advanced research (exploratory context, not a standalone directional signal): {:?}",
            frame.timeframe, frame.advanced
        ));
        evidence.extend(frame.findings.iter().map(|finding| {
            format!(
                "{} research {}: {:?}, strength {:.2}; {}",
                frame.timeframe,
                finding.engine,
                finding.direction,
                finding.evidence_strength,
                finding.observation
            )
        }));
        if let Some(scenario) = &frame.scenario {
            evidence.push(format!(
                "{} bootstrap scenario (not a forecast): {:.6}..{:.6}, median {:.6} over {} bars",
                frame.timeframe,
                scenario.lower_05,
                scenario.upper_95,
                scenario.median_horizon,
                scenario.steps
            ));
        }
    }
    evidence.push(format!(
        "cross-scale advanced research (exploratory context): {:?}",
        research_lab.cross_scale_advanced
    ));
    evidence.push(format!(
        "market state discovery limitations: {:?}",
        research_lab.market_state_discovery.limitations
    ));
    for frame in &research_lab.market_state_discovery.frames {
        evidence.push(format!(
            "{} market state discovery: state={:?}, rule_score={:.2}, higher_timeframe={:?}, session={:?}, session_interactions={:?}, price_zones={:?}, auction_behaviors={:?}, previous_state={:?}, transitions={:?}, chronological_validation={:?}",
            frame.timeframe,
            frame.assessment.state,
            frame.assessment.heuristic_score,
            frame.higher_timeframe_context,
            frame.current_session,
            frame.session_interactions,
            frame.price_zones.iter().take(6).collect::<Vec<_>>(),
            frame.auction_behaviors.iter().take(6).collect::<Vec<_>>(),
            frame.previous_state,
            frame.historical_next_state_patterns,
            frame.transition_validation
        ));
    }

    let jump_reports = jump_process_by_timeframe(&observation, 0.002, 0.95)?;
    let calibration = if calibration_observations.is_empty() {
        None
    } else {
        hierarchy.conditioned_lower.as_ref().and_then(|lower| {
            let frame_observations: Vec<_> = calibration_observations
                .iter()
                .copied()
                .filter(|item| item.timeframe == lower.timeframe)
                .collect();
            empirical_calibration_by_timeframe(
                &frame_observations,
                &[lower.timeframe],
                lower.evidence_strength,
                10,
            )
        })
    };
    let conclusion = consolidate_market_conclusion(
        &hierarchy,
        structure_hierarchy.as_ref(),
        Some(setup.direction),
        Some(&indicator_concepts),
        specialized_report.as_ref(),
        &jump_reports,
        calibration.as_ref(),
        Some(&specialist_report),
        markov_evidence,
    );
    evidence.push(format!(
        "consolidated market conclusion: {}",
        conclusion.summary
    ));
    if let Some(structure) = &structure_hierarchy {
        evidence.push(format!(
            "top-down structural context: {:?}",
            structure
                .conditioned_lower
                .as_ref()
                .map(|analysis| analysis.direction)
        ));
    }

    let expires = observed_at_ns.saturating_add(
        config
            .wait_minutes
            .clamp(1, 1440)
            .saturating_mul(60_000_000_000),
    );
    Some(AutoSetup {
        symbol: symbol.to_string(),
        timeframe: setup.timeframe,
        direction: format!("{:?}", setup.direction),
        entry_low: setup.entry_low,
        entry_high: setup.entry_high,
        stop_low: setup.stop,
        stop_high: setup.stop,
        target_low: setup.targets.first().copied().unwrap_or(setup.entry_high),
        target_high: setup.targets.last().copied().unwrap_or(setup.entry_high),
        confidence: verdict.ranking_score,
        evidence,
        generated_at_ns: observed_at_ns,
        expires_at_ns: expires,
        status: AutoSetupStatus::Pending,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000_000_000;

    fn candles(timeframe: Timeframe, count: usize) -> Vec<Candle> {
        (0..count)
            .map(|index| {
                let close = 100.0 + index as f64 * 0.4 + (index % 5) as f64 * 0.1;
                let open = close - 0.3;
                Candle {
                    symbol: "BTCUSDT".to_string(),
                    timeframe,
                    open_time: index as i64 * timeframe.nanos(),
                    open,
                    high: close + 0.4,
                    low: open - 0.4,
                    close,
                    volume: 10.0,
                    buy_volume: 7.0,
                    sell_volume: 3.0,
                }
            })
            .collect()
    }

    fn series() -> Vec<(Timeframe, Vec<Candle>)> {
        let decision = 30 * 60 * MIN;
        let count = |tf: Timeframe| ((decision / tf.nanos()) as usize).max(2);
        vec![
            (Timeframe::H1, candles(Timeframe::H1, count(Timeframe::H1))),
            (
                Timeframe::M15,
                candles(Timeframe::M15, count(Timeframe::M15)),
            ),
            (Timeframe::M5, candles(Timeframe::M5, count(Timeframe::M5))),
        ]
    }

    #[test]
    fn a_pending_setup_waits_for_the_entry() {
        let mut setup = generate_setup(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
        )
        .unwrap();
        assert_eq!(setup.status, AutoSetupStatus::Pending);
        assert!(setup.evidence.iter().any(|line| {
            line.contains("consolidated market conclusion")
                && line.contains("Historical calibration was not provided")
        }));
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("advanced research (exploratory context")));
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("cross-scale advanced research")));
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("market state discovery")));
        assert!(setup.entry_low > 0.0 && setup.entry_high >= setup.entry_low);
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("top-down indicator-family analysis")));
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("top-down specialist analysis")));
        assert!(setup
            .evidence
            .iter()
            .any(|line| line.contains("order flow") && line.contains("InsufficientData")));
        assert!(setup.expires_at_ns > setup.generated_at_ns);
        setup.observe_price(
            (setup.stop_high + setup.entry_low) / 2.0,
            setup.generated_at_ns + 1,
        );
        assert_eq!(setup.status, AutoSetupStatus::Pending);
        setup.observe_price(
            (setup.entry_low + setup.entry_high) / 2.0,
            setup.generated_at_ns + 2,
        );
        assert_eq!(setup.status, AutoSetupStatus::Triggered);
    }

    #[test]
    fn a_stop_hit_invalidates_and_expiry_closes_a_pending_setup() {
        let mut setup = generate_setup(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
        )
        .unwrap();
        setup.observe_price(setup.stop_low - 0.01, setup.generated_at_ns + 1);
        assert_eq!(setup.status, AutoSetupStatus::Invalidated);

        let mut other = generate_setup(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
        )
        .unwrap();
        other.observe_price(
            (other.stop_high + other.entry_low) / 2.0,
            other.expires_at_ns + 1,
        );
        assert_eq!(other.status, AutoSetupStatus::Expired);
    }

    #[test]
    fn comparable_settled_history_qualifies_thesis_without_changing_setup_geometry() {
        let baseline = generate_setup(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
        )
        .unwrap();
        let observations = (0..20)
            .map(|index| TimeframeCalibrationObservation {
                timeframe: Timeframe::M5,
                score: 0.7,
                outcome: index < 14,
            })
            .collect::<Vec<_>>();

        let calibrated = generate_setup_with_calibration(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
            &observations,
        )
        .unwrap();

        assert_eq!(calibrated.direction, baseline.direction);
        assert_eq!(calibrated.entry_low, baseline.entry_low);
        assert_eq!(calibrated.entry_high, baseline.entry_high);
        assert_eq!(calibrated.stop_low, baseline.stop_low);
        assert_eq!(calibrated.target_low, baseline.target_low);
        assert!(calibrated.evidence.iter().any(|line| {
            line.contains("consolidated market conclusion")
                && line.contains("Historical calibration is available")
        }));
    }

    #[test]
    fn thesis_never_pools_calibration_from_a_different_timeframe() {
        let observations = (0..20)
            .map(|index| TimeframeCalibrationObservation {
                timeframe: Timeframe::H1,
                score: 0.7,
                outcome: index < 14,
            })
            .collect::<Vec<_>>();

        let setup = generate_setup_with_calibration(
            "BTCUSDT",
            &series(),
            30 * 60 * 60_000_000_000,
            &AutoThesisConfig::default(),
            &observations,
        )
        .unwrap();

        assert!(setup.evidence.iter().any(|line| {
            line.contains("consolidated market conclusion")
                && line.contains("insufficient per-timeframe samples")
        }));
    }

    #[test]
    fn concept_detections_are_evidence_on_a_deterministic_setup() {
        // The auto engine has no LLM, so concept evidence has to be attached
        // here rather than prompted for. A bullish gap on the finest frame
        // must show up in the setup's reason list with the registry's id.
        let mut ladder = series();
        let (_, bars) = ladder.last_mut().expect("finest frame");
        let n = bars.len();
        let nanos = Timeframe::M5.nanos();
        bars[n - 3] = Candle {
            open_time: (n - 3) as i64 * nanos,
            open: 98.0,
            high: 100.0,
            low: 98.0,
            close: 99.0,
            ..bars[n - 3].clone()
        };
        bars[n - 2] = Candle {
            open_time: (n - 2) as i64 * nanos,
            open: 99.0,
            high: 110.0,
            low: 99.0,
            close: 105.0,
            ..bars[n - 2].clone()
        };
        bars[n - 1] = Candle {
            open_time: (n - 1) as i64 * nanos,
            open: 105.0,
            high: 109.0,
            low: 102.0,
            close: 106.0,
            ..bars[n - 1].clone()
        };
        let evidence = concept_evidence("BTCUSDT", &ladder);
        // The registry wraps this detector under its SMC concept; what must
        // survive is the citable level, not the internal event name.
        assert!(
            evidence
                .iter()
                .any(|line| line.contains("[smc.") && line.contains("zone 100..102")),
            "concept evidence missing from {evidence:?}"
        );
    }

    #[test]
    fn missing_or_weak_candidates_are_not_invented() {
        assert!(generate_setup("BTCUSDT", &[], 0, &AutoThesisConfig::default()).is_none());
        let strict = AutoThesisConfig {
            min_score: 2.0,
            ..AutoThesisConfig::default()
        };
        assert!(generate_setup("BTCUSDT", &series(), 80 * 60_000_000_000, &strict).is_none());
    }
}
