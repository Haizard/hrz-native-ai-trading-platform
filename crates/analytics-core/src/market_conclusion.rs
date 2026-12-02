//! Explainable summary across top-down direction, specialized setups, jump
//! activity, and timeframe-local historical calibration.

use serde::{Deserialize, Serialize};

use crate::hierarchy::{Direction, MultiscaleAnalysisResult};
use crate::probability_calibration::MultiTimeframeCalibrationReport;
use crate::regime_ensemble::RegimeFusionReport;
use crate::research_methods::TimeframeJumpProcessReport;
use crate::specialized_strategies::SpecializedLadderReport;
use crate::top_down_indicators::{TopDownIndicatorAnalysis, TopDownIndicatorStatus};
use crate::top_down_specialists::{SpecialistStatus, TopDownSignal, TopDownSpecialistReport};
use crate::types::Timeframe;

/// Whether specialized setup evidence agrees with the top-down direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecializedAlignment {
    /// No specialized profile was included.
    NotAnalyzed,
    /// No finest-frame setup was found.
    NoCandidate,
    /// The top-down direction is neutral, so agreement cannot be assessed.
    NoDirectionalContext,
    /// The finest specialized candidate agrees with the top-down direction.
    Aligns,
    /// The finest specialized candidate opposes the top-down direction.
    Opposes,
}

/// Whether the scanner's proposed direction agrees with top-down context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScannerAlignment {
    /// The scanner found no setup proposal.
    NoCandidate,
    /// A candidate exists, but top-down direction is unavailable or neutral.
    NoDirectionalContext,
    /// The scanner proposal agrees with the top-down direction.
    Aligns,
    /// The scanner proposal opposes the top-down direction.
    Opposes,
}

/// Relation between the indicator-family reading and the statistical
/// top-down direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConceptAlignment {
    /// No indicator-family report was included.
    NotAnalyzed,
    /// Indicator families are internally mixed or conflict across timeframes.
    Mixed,
    /// No directional concept context is available to compare.
    NoDirectionalContext,
    /// Indicator-family direction agrees with the statistical hierarchy.
    Aligns,
    /// Indicator-family direction opposes the statistical hierarchy.
    Opposes,
}

/// Relation between the market-structure hierarchy and statistical direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureAlignment {
    /// No hierarchical structure report was included.
    NotAnalyzed,
    /// Structure did not establish a directional context.
    NoDirectionalContext,
    /// Structural direction agrees with the statistical hierarchy.
    Aligns,
    /// Structural direction opposes the statistical hierarchy.
    Opposes,
}

/// Markov evidence supplied by an independent timeframe hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkovEvidence {
    /// No Markov analysis was requested.
    NotAnalyzed,
    /// Analysis was requested but could not produce a report.
    Unavailable,
    /// The conditioned Markov direction, including neutral.
    Direction(Direction),
}

/// Relation between the Markov hierarchy and statistical top-down direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkovAlignment {
    /// Markov analysis was not requested.
    NotAnalyzed,
    /// The Markov hierarchy could not be computed from available data.
    Unavailable,
    /// The Markov report has no directional bias.
    NoDirectionalContext,
    /// The Markov direction agrees with the statistical hierarchy.
    Aligns,
    /// The Markov direction opposes the statistical hierarchy.
    Opposes,
}

impl Default for MarkovAlignment {
    fn default() -> Self {
        Self::NotAnalyzed
    }
}

/// Relation between one directional specialist and the statistical hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistEvidenceAlignment {
    /// The specialist report was not included.
    NotAnalyzed,
    /// Its own frames or findings contain conflicting directions.
    Mixed,
    /// The report exists but lacks sufficient input for a directional result.
    Unavailable,
    /// No directional specialist result can be compared.
    NoDirectionalContext,
    /// The specialist agrees with the statistical hierarchy.
    Aligns,
    /// The specialist opposes the statistical hierarchy.
    Opposes,
}

/// Availability of empirical calibration on the requested timeframe ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationAvailability {
    /// No historical calibration observations were supplied.
    NotProvided,
    /// No timeframe had enough observations for an empirical report.
    InsufficientSamples,
    /// Only some requested timeframes had enough observations.
    Partial,
    /// Every timeframe had an empirical report.
    Available,
}

/// Final top-down assessment, without conflating unlike evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketConclusionStatus {
    /// Directional context exists without any detected directional conflict.
    Directional,
    /// Directional context exists, but one or more evidence lanes conflict.
    Mixed,
    /// The conditioned top-down result is neutral.
    Neutral,
    /// No timeframe produced a usable top-down result.
    InsufficientData,
}

/// Per-frame calibration availability for the conclusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationFrameAvailability {
    /// Resolution being assessed.
    pub timeframe: Timeframe,
    /// Valid settled observations available on this resolution.
    pub samples: usize,
    /// Whether this frame has an empirical calibration report.
    pub calibrated: bool,
}

/// A consolidated, explainable market summary with the component evidence
/// kept separate rather than averaged into an unsupported score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsolidatedMarketConclusion {
    /// Overall assessment, not a trade instruction.
    pub status: MarketConclusionStatus,
    /// Top-down conditioned direction, when available.
    pub direction: Option<Direction>,
    /// Timeframe of the conditioned direction.
    pub direction_timeframe: Option<Timeframe>,
    /// Evidence strength from the hierarchy; this is not a probability.
    pub evidence_strength: Option<f64>,
    /// Relation between the scanner proposal and top-down direction.
    pub scanner_alignment: ScannerAlignment,
    /// Relation between the structural hierarchy and statistical direction.
    pub structure_alignment: StructureAlignment,
    /// Relation between the Markov hierarchy and statistical direction.
    #[serde(default)]
    pub markov_alignment: MarkovAlignment,
    /// Alignment of confirmed chart-pattern evidence.
    pub pattern_alignment: SpecialistEvidenceAlignment,
    /// Alignment of deterministic liquidity-reclaim evidence.
    pub liquidity_alignment: SpecialistEvidenceAlignment,
    /// Alignment of real-trade order-flow evidence.
    pub order_flow_alignment: SpecialistEvidenceAlignment,
    /// Whether a specialist conflicts across timeframes or within its findings.
    pub specialist_timeframe_conflict: bool,
    /// Relation between indicator-family analysis and statistical direction.
    pub concept_alignment: ConceptAlignment,
    /// Relation between the finest specialized candidate and top-down direction.
    pub specialized_alignment: SpecializedAlignment,
    /// Whether specialized candidates conflict within their own ladder.
    pub specialized_timeframe_conflict: bool,
    /// Frames with a measurable jump report; these counts overlap by resolution.
    pub jump_frames_with_events: Vec<Timeframe>,
    /// Frames with enough bars but no qualifying jumps.
    pub jump_frames_without_events: Vec<Timeframe>,
    /// Frames whose jump analysis lacks enough completed bars.
    pub jump_frames_insufficient: Vec<Timeframe>,
    /// Historical calibration coverage, kept separate from market direction.
    pub calibration_availability: CalibrationAvailability,
    /// Per-frame calibration sample availability.
    pub calibration_frames: Vec<CalibrationFrameAvailability>,
    /// Optional fixed-weight regime-conditioned diagnostic. It never replaces
    /// the statistical hierarchy direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regime_fusion: Option<RegimeFusionReport>,
    /// Human-readable final assessment and limitations.
    pub summary: String,
}

impl ConsolidatedMarketConclusion {
    /// Attach a fixed-weight diagnostic without changing the master direction.
    pub fn with_regime_fusion(mut self, report: Option<RegimeFusionReport>) -> Self {
        if let Some(fusion) = &report {
            self.summary.push_str(&format!(
                " Fixed regime-weighted diagnostic: {:?} (signed score {:?}, not a probability); it does not override the master direction.",
                fusion.direction, fusion.signed_score
            ));
        }
        self.regime_fusion = report;
        self
    }
}

/// Consolidate distinct feature outputs without treating them as interchangeable
/// votes.
///
/// The statistical hierarchy determines directional context. Markov,
/// structural, indicator-family, pattern, liquidity, order-flow, scanner, and
/// specialized analyses can align or conflict with it; research hypotheses,
/// jump reports, forecasts, and calibration remain separate from direction.
#[must_use]
pub fn consolidate_market_conclusion(
    hierarchy: &MultiscaleAnalysisResult,
    structure: Option<&MultiscaleAnalysisResult>,
    scanner_direction: Option<Direction>,
    concepts: Option<&TopDownIndicatorAnalysis>,
    specialized: Option<&SpecializedLadderReport>,
    jumps: &[TimeframeJumpProcessReport],
    calibration: Option<&MultiTimeframeCalibrationReport>,
    specialists: Option<&TopDownSpecialistReport>,
    markov: MarkovEvidence,
) -> ConsolidatedMarketConclusion {
    let conditioned = hierarchy.conditioned_lower.as_ref();
    let direction = conditioned.map(|analysis| analysis.direction);
    let direction_timeframe = conditioned.map(|analysis| analysis.timeframe);
    let evidence_strength = conditioned.map(|analysis| analysis.evidence_strength);

    let scanner_alignment = match (direction, scanner_direction) {
        (_, None) => ScannerAlignment::NoCandidate,
        (None | Some(Direction::Neutral), Some(_)) => ScannerAlignment::NoDirectionalContext,
        (Some(direction), Some(candidate)) if direction == candidate => ScannerAlignment::Aligns,
        (Some(_), Some(_)) => ScannerAlignment::Opposes,
    };

    let structure_direction = structure.and_then(|report| {
        report
            .conditioned_lower
            .as_ref()
            .map(|analysis| analysis.direction)
    });
    let structure_alignment = match (direction, structure, structure_direction) {
        (_, None, _) => StructureAlignment::NotAnalyzed,
        (None | Some(Direction::Neutral), Some(_), _) | (_, Some(_), None) => {
            StructureAlignment::NoDirectionalContext
        }
        (Some(direction), Some(_), Some(structure_direction))
            if direction == structure_direction =>
        {
            StructureAlignment::Aligns
        }
        (Some(_), Some(_), Some(_)) => StructureAlignment::Opposes,
    };

    let markov_alignment = match markov {
        MarkovEvidence::NotAnalyzed => MarkovAlignment::NotAnalyzed,
        MarkovEvidence::Unavailable => MarkovAlignment::Unavailable,
        MarkovEvidence::Direction(Direction::Neutral) => MarkovAlignment::NoDirectionalContext,
        MarkovEvidence::Direction(markov_direction) => match direction {
            Some(direction) if direction == markov_direction => MarkovAlignment::Aligns,
            Some(Direction::Neutral) | None => MarkovAlignment::NoDirectionalContext,
            Some(_) => MarkovAlignment::Opposes,
        },
    };

    let pattern_alignment =
        specialist_evidence_alignment(direction, specialists.map(|r| &r.patterns));
    let liquidity_alignment =
        specialist_evidence_alignment(direction, specialists.map(|r| &r.liquidity));
    let order_flow_alignment =
        specialist_evidence_alignment(direction, specialists.map(|r| &r.order_flow));
    let specialist_timeframe_conflict =
        specialists.is_some_and(TopDownSpecialistReport::has_directional_conflict);

    let concept_alignment = match (direction, concepts) {
        (_, None) => ConceptAlignment::NotAnalyzed,
        (_, Some(report)) if report.status == TopDownIndicatorStatus::Mixed => {
            ConceptAlignment::Mixed
        }
        (None | Some(Direction::Neutral), Some(_)) => ConceptAlignment::NoDirectionalContext,
        (Some(direction), Some(report)) => match report.direction {
            Some(concept_direction) if concept_direction == direction => ConceptAlignment::Aligns,
            Some(_) => ConceptAlignment::Opposes,
            None => ConceptAlignment::NoDirectionalContext,
        },
    };

    let specialized_alignment = match (direction, specialized) {
        (_, None) => SpecializedAlignment::NotAnalyzed,
        (None | Some(Direction::Neutral), Some(_)) => SpecializedAlignment::NoDirectionalContext,
        (Some(direction), Some(report)) => match report.finest_setup.as_ref() {
            None => SpecializedAlignment::NoCandidate,
            Some(setup)
                if setup.direction_bias.signum() > 0.0 && direction == Direction::Bullish =>
            {
                SpecializedAlignment::Aligns
            }
            Some(setup)
                if setup.direction_bias.signum() < 0.0 && direction == Direction::Bearish =>
            {
                SpecializedAlignment::Aligns
            }
            Some(setup) if setup.direction_bias.is_finite() && setup.direction_bias != 0.0 => {
                SpecializedAlignment::Opposes
            }
            Some(_) => SpecializedAlignment::NoDirectionalContext,
        },
    };
    let specialized_timeframe_conflict =
        specialized.is_some_and(|report| report.higher_timeframe_conflict);

    let mut jump_frames_with_events = Vec::new();
    let mut jump_frames_without_events = Vec::new();
    let mut jump_frames_insufficient = Vec::new();
    for frame in jumps {
        if frame.completed_bars < 10 {
            jump_frames_insufficient.push(frame.timeframe);
        } else if frame.report.is_some() {
            jump_frames_with_events.push(frame.timeframe);
        } else {
            jump_frames_without_events.push(frame.timeframe);
        }
    }

    let calibration_frames: Vec<_> = calibration.map_or_else(Vec::new, |report| {
        report
            .frames
            .iter()
            .map(|frame| CalibrationFrameAvailability {
                timeframe: frame.timeframe,
                samples: frame.samples,
                calibrated: frame.report.is_some(),
            })
            .collect()
    });
    let calibrated_count = calibration_frames
        .iter()
        .filter(|frame| frame.calibrated)
        .count();
    let calibration_availability = match (calibration, calibrated_count) {
        (None, _) => CalibrationAvailability::NotProvided,
        (Some(_), 0) => CalibrationAvailability::InsufficientSamples,
        (Some(_), count) if count < hierarchy.uncertainty.requested_frames => {
            CalibrationAvailability::Partial
        }
        (Some(_), _) => CalibrationAvailability::Available,
    };

    let has_directional_conflict = specialized_timeframe_conflict
        || specialized_alignment == SpecializedAlignment::Opposes
        || scanner_alignment == ScannerAlignment::Opposes
        || structure_alignment == StructureAlignment::Opposes
        || markov_alignment == MarkovAlignment::Opposes
        || matches!(
            concept_alignment,
            ConceptAlignment::Mixed | ConceptAlignment::Opposes
        )
        || matches!(
            pattern_alignment,
            SpecialistEvidenceAlignment::Mixed | SpecialistEvidenceAlignment::Opposes
        )
        || matches!(
            liquidity_alignment,
            SpecialistEvidenceAlignment::Mixed | SpecialistEvidenceAlignment::Opposes
        )
        || matches!(
            order_flow_alignment,
            SpecialistEvidenceAlignment::Mixed | SpecialistEvidenceAlignment::Opposes
        )
        || specialist_timeframe_conflict;
    let status = if has_directional_conflict {
        MarketConclusionStatus::Mixed
    } else {
        match direction {
            None => MarketConclusionStatus::InsufficientData,
            Some(Direction::Neutral) => MarketConclusionStatus::Neutral,
            Some(_) => MarketConclusionStatus::Directional,
        }
    };

    let mut summary = match (direction, direction_timeframe, evidence_strength) {
        (Some(Direction::Bullish), Some(timeframe), Some(strength)) => format!(
            "Top-down direction is bullish on {timeframe} (evidence strength {strength:.2}, not a probability)."
        ),
        (Some(Direction::Bearish), Some(timeframe), Some(strength)) => format!(
            "Top-down direction is bearish on {timeframe} (evidence strength {strength:.2}, not a probability)."
        ),
        (Some(Direction::Neutral), Some(timeframe), _) => {
            format!("Top-down direction is neutral on {timeframe}.")
        }
        _ => "Top-down direction is unavailable because no timeframe produced a usable result."
            .to_string(),
    };

    match markov_alignment {
        MarkovAlignment::NotAnalyzed => {
            summary.push_str(" Markov regime analysis was not included.");
        }
        MarkovAlignment::Unavailable => {
            summary.push_str(" Markov regime analysis is unavailable for this timeframe ladder.");
        }
        MarkovAlignment::NoDirectionalContext => {
            summary.push_str(" Markov regime analysis provides no directional context to compare.");
        }
        MarkovAlignment::Aligns => {
            summary.push_str(
                " The conditioned Markov direction aligns with the statistical hierarchy.",
            );
        }
        MarkovAlignment::Opposes => {
            summary
                .push_str(" The conditioned Markov direction opposes the statistical hierarchy.");
        }
    }

    match scanner_alignment {
        ScannerAlignment::NoCandidate => {
            summary.push_str(" The scanner produced no setup proposal.");
        }
        ScannerAlignment::NoDirectionalContext => {
            summary.push_str(
                " The scanner proposal has no directional top-down context to compare against.",
            );
        }
        ScannerAlignment::Aligns => {
            summary.push_str(" The scanner proposal aligns with the top-down direction.");
        }
        ScannerAlignment::Opposes => {
            summary.push_str(" The scanner proposal opposes the top-down direction.");
        }
    }

    match concept_alignment {
        ConceptAlignment::NotAnalyzed => {
            summary.push_str(" Indicator-family analysis was not provided.");
        }
        ConceptAlignment::Mixed => {
            summary.push_str(
                " Indicator families have mixed top-down readings or lower-frame conflicts.",
            );
        }
        ConceptAlignment::NoDirectionalContext => {
            summary.push_str(" Indicator families provide no directional context to compare.");
        }
        ConceptAlignment::Aligns => {
            summary.push_str(" Indicator-family direction aligns with the statistical hierarchy.");
        }
        ConceptAlignment::Opposes => {
            summary.push_str(" Indicator-family direction opposes the statistical hierarchy.");
        }
    }

    match structure_alignment {
        StructureAlignment::NotAnalyzed => {
            summary.push_str(" A structural hierarchy was not provided.");
        }
        StructureAlignment::NoDirectionalContext => {
            summary.push_str(" Market structure provides no directional context to compare.");
        }
        StructureAlignment::Aligns => {
            summary
                .push_str(" Hierarchical market structure aligns with the statistical direction.");
        }
        StructureAlignment::Opposes => {
            summary.push_str(" Hierarchical market structure opposes the statistical direction.");
        }
    }

    match specialized_alignment {
        SpecializedAlignment::NotAnalyzed => {
            summary.push_str(" No specialized profile was included.");
        }
        SpecializedAlignment::NoCandidate => {
            summary.push_str(" No finest-timeframe specialized setup was found.");
        }
        SpecializedAlignment::NoDirectionalContext => {
            summary
                .push_str(" Specialized direction could not be compared with the top-down result.");
        }
        SpecializedAlignment::Aligns => {
            summary
                .push_str(" The finest specialized candidate aligns with the top-down direction.");
        }
        SpecializedAlignment::Opposes => {
            summary.push_str(" The finest specialized candidate opposes the top-down direction.");
        }
    }
    if specialized_timeframe_conflict {
        summary.push_str(" Specialized candidates also conflict across their own timeframes.");
    }

    append_specialist_alignment(
        &mut summary,
        DirectionalSpecialist::Pattern,
        pattern_alignment,
    );
    append_specialist_alignment(
        &mut summary,
        DirectionalSpecialist::Liquidity,
        liquidity_alignment,
    );
    append_specialist_alignment(
        &mut summary,
        DirectionalSpecialist::OrderFlow,
        order_flow_alignment,
    );
    if specialist_timeframe_conflict {
        summary.push_str(
            " At least one specialist also conflicts within its own findings or timeframe ladder.",
        );
    }

    if !jumps.is_empty() {
        summary.push_str(&format!(
            " Qualifying jump reports were available on {}/{} analyzed timeframes; {} had no qualifying jumps and {} lacked sufficient history. Per-frame counts overlap and are not additive, and jump activity is not a directional vote.",
            jump_frames_with_events.len(),
            jumps.len(),
            jump_frames_without_events.len(),
            jump_frames_insufficient.len()
        ));
    } else {
        summary.push_str(" Jump analysis was not provided.");
    }

    match calibration_availability {
        CalibrationAvailability::NotProvided => summary.push_str(
            " Historical calibration was not provided and does not affect this conclusion.",
        ),
        CalibrationAvailability::InsufficientSamples => summary.push_str(
            " Historical calibration has insufficient per-timeframe samples and does not qualify this conclusion.",
        ),
        CalibrationAvailability::Partial => summary.push_str(
            " Historical calibration is available on only part of the timeframe ladder; it qualifies reliability, not direction.",
        ),
        CalibrationAvailability::Available => summary.push_str(
            " Historical calibration is available across the timeframe ladder; it qualifies reliability, not direction.",
        ),
    }

    summary.push_str(match status {
        MarketConclusionStatus::Directional => " Overall assessment: directional context.",
        MarketConclusionStatus::Mixed => " Overall assessment: mixed evidence; use caution.",
        MarketConclusionStatus::Neutral => " Overall assessment: neutral.",
        MarketConclusionStatus::InsufficientData => " Overall assessment: insufficient data.",
    });

    ConsolidatedMarketConclusion {
        status,
        direction,
        direction_timeframe,
        evidence_strength,
        scanner_alignment,
        structure_alignment,
        markov_alignment,
        pattern_alignment,
        liquidity_alignment,
        order_flow_alignment,
        specialist_timeframe_conflict,
        concept_alignment,
        specialized_alignment,
        specialized_timeframe_conflict,
        jump_frames_with_events,
        jump_frames_without_events,
        jump_frames_insufficient,
        calibration_availability,
        calibration_frames,
        regime_fusion: None,
        summary,
    }
}

fn specialist_evidence_alignment<E>(
    direction: Option<Direction>,
    signal: Option<&TopDownSignal<E>>,
) -> SpecialistEvidenceAlignment {
    let Some(signal) = signal else {
        return SpecialistEvidenceAlignment::NotAnalyzed;
    };
    if signal.status == SpecialistStatus::Mixed {
        return SpecialistEvidenceAlignment::Mixed;
    }
    if signal.status == SpecialistStatus::InsufficientData {
        return SpecialistEvidenceAlignment::Unavailable;
    }
    let Some(direction) = direction.filter(|direction| *direction != Direction::Neutral) else {
        return SpecialistEvidenceAlignment::NoDirectionalContext;
    };
    match signal.direction {
        Some(specialist_direction) if specialist_direction == direction => {
            SpecialistEvidenceAlignment::Aligns
        }
        Some(_) => SpecialistEvidenceAlignment::Opposes,
        None => SpecialistEvidenceAlignment::NoDirectionalContext,
    }
}

#[derive(Clone, Copy)]
enum DirectionalSpecialist {
    Pattern,
    Liquidity,
    OrderFlow,
}

fn append_specialist_alignment(
    summary: &mut String,
    specialist: DirectionalSpecialist,
    alignment: SpecialistEvidenceAlignment,
) {
    let sentence = match (specialist, alignment) {
        (_, SpecialistEvidenceAlignment::NotAnalyzed) => return,
        (DirectionalSpecialist::Pattern, SpecialistEvidenceAlignment::Unavailable) => {
            " Chart-pattern analysis is unavailable for insufficient input."
        }
        (DirectionalSpecialist::Liquidity, SpecialistEvidenceAlignment::Unavailable) => {
            " Liquidity analysis is unavailable for insufficient input."
        }
        (DirectionalSpecialist::OrderFlow, SpecialistEvidenceAlignment::Unavailable) => {
            " Trade order-flow is unavailable because trade-tick input is insufficient."
        }
        (DirectionalSpecialist::Pattern, SpecialistEvidenceAlignment::Mixed) => {
            " Chart patterns have mixed evidence."
        }
        (DirectionalSpecialist::Liquidity, SpecialistEvidenceAlignment::Mixed) => {
            " Liquidity-reclaim evidence is mixed."
        }
        (DirectionalSpecialist::OrderFlow, SpecialistEvidenceAlignment::Mixed) => {
            " Trade order-flow evidence is mixed."
        }
        (DirectionalSpecialist::Pattern, SpecialistEvidenceAlignment::NoDirectionalContext) => {
            " Chart patterns provide no directional context to compare."
        }
        (DirectionalSpecialist::Liquidity, SpecialistEvidenceAlignment::NoDirectionalContext) => {
            " Liquidity-reclaim evidence provides no direction to compare."
        }
        (DirectionalSpecialist::OrderFlow, SpecialistEvidenceAlignment::NoDirectionalContext) => {
            " Trade order-flow provides no direction to compare."
        }
        (DirectionalSpecialist::Pattern, SpecialistEvidenceAlignment::Aligns) => {
            " Chart-pattern evidence aligns with the statistical direction."
        }
        (DirectionalSpecialist::Liquidity, SpecialistEvidenceAlignment::Aligns) => {
            " Liquidity-reclaim evidence aligns with the statistical direction."
        }
        (DirectionalSpecialist::OrderFlow, SpecialistEvidenceAlignment::Aligns) => {
            " Trade order-flow aligns with the statistical direction."
        }
        (DirectionalSpecialist::Pattern, SpecialistEvidenceAlignment::Opposes) => {
            " Chart-pattern evidence opposes the statistical direction."
        }
        (DirectionalSpecialist::Liquidity, SpecialistEvidenceAlignment::Opposes) => {
            " Liquidity-reclaim evidence opposes the statistical direction."
        }
        (DirectionalSpecialist::OrderFlow, SpecialistEvidenceAlignment::Opposes) => {
            " Trade order-flow opposes the statistical direction."
        }
    };
    summary.push_str(sentence);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::{DisciplineId, TimeframeAnalysis, UncertaintyReport};
    use crate::specialized_strategies::{
        SpecializedLadderStatus, SpecializedSetup, SpecializedStrategy,
    };

    fn hierarchy(direction: Direction) -> MultiscaleAnalysisResult {
        let analysis = TimeframeAnalysis {
            timeframe: Timeframe::M5,
            estimated_state: None,
            volatility_state: None,
            direction,
            evidence_strength: 0.72,
            structural_observations: Vec::new(),
            data_quality: 1.0,
        };
        MultiscaleAnalysisResult {
            instrument_id: "TEST".into(),
            analysis_timestamp: 1,
            discipline_id: DisciplineId::new("statistical"),
            model_version: "test".into(),
            timeframe_results: vec![analysis.clone()],
            conditioned_lower: Some(analysis),
            cross_timeframe_relationships: Vec::new(),
            lower_timeframe_candidates: Vec::new(),
            uncertainty: UncertaintyReport {
                usable_frames: 1,
                requested_frames: 1,
                worst_data_quality: 1.0,
                discipline_disagreement: 0.0,
                probability_calibrated: false,
                limitations: Vec::new(),
            },
            evidence: Vec::new(),
        }
    }

    fn specialized(
        direction_bias: f64,
        higher_timeframe_conflict: bool,
    ) -> SpecializedLadderReport {
        let setup = SpecializedSetup {
            strategy: SpecializedStrategy::Msnr,
            direction_bias,
            entry_low: 99.0,
            entry_high: 101.0,
            invalidation: 98.0,
            reasons: Vec::new(),
        };
        SpecializedLadderReport {
            strategy: SpecializedStrategy::Msnr,
            frames: Vec::new(),
            finest_setup: Some(setup),
            higher_timeframe_conflict,
            status: if higher_timeframe_conflict {
                SpecializedLadderStatus::HigherTimeframeConflict
            } else {
                SpecializedLadderStatus::NoHigherTimeframeSignal
            },
        }
    }

    #[test]
    fn conclusion_keeps_jump_and_calibration_as_qualifiers_not_directional_votes() {
        let jump = TimeframeJumpProcessReport {
            timeframe: Timeframe::M5,
            completed_bars: 30,
            report: None,
        };
        let calibration = MultiTimeframeCalibrationReport {
            score: 0.72,
            frames: vec![crate::probability_calibration::TimeframeCalibrationFrame {
                timeframe: Timeframe::M5,
                samples: 19,
                report: None,
            }],
        };

        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            Some(Direction::Bullish),
            None,
            Some(&specialized(1.0, false)),
            &[jump],
            Some(&calibration),
            None,
            MarkovEvidence::NotAnalyzed,
        );

        assert_eq!(result.status, MarketConclusionStatus::Directional);
        assert_eq!(result.specialized_alignment, SpecializedAlignment::Aligns);
        assert_eq!(
            result.calibration_availability,
            CalibrationAvailability::InsufficientSamples
        );
        assert_eq!(result.jump_frames_without_events, vec![Timeframe::M5]);
        assert!(result.summary.contains("not a probability"));
        assert!(result.summary.contains("does not qualify this conclusion"));
    }

    #[test]
    fn opposing_specialized_candidate_makes_the_summary_mixed() {
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            Some(Direction::Bearish),
            None,
            Some(&specialized(-1.0, true)),
            &[],
            None,
            None,
            MarkovEvidence::NotAnalyzed,
        );

        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(result.specialized_alignment, SpecializedAlignment::Opposes);
        assert_eq!(result.scanner_alignment, ScannerAlignment::Opposes);
        assert!(result.specialized_timeframe_conflict);
        assert!(result.summary.contains("mixed evidence"));
    }

    #[test]
    fn conflicting_indicator_families_make_the_master_conclusion_mixed() {
        let concepts = TopDownIndicatorAnalysis {
            status: TopDownIndicatorStatus::Mixed,
            direction: Some(Direction::Bullish),
            families: Vec::new(),
            summary: "trend and momentum conflict".into(),
        };
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            Some(Direction::Bullish),
            Some(&concepts),
            Some(&specialized(1.0, false)),
            &[],
            None,
            None,
            MarkovEvidence::NotAnalyzed,
        );

        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(result.concept_alignment, ConceptAlignment::Mixed);
        assert!(result.summary.contains("Indicator families have mixed"));
    }

    #[test]
    fn a_conflicting_family_report_is_mixed_even_without_market_direction() {
        let concepts = TopDownIndicatorAnalysis {
            status: TopDownIndicatorStatus::Mixed,
            direction: None,
            families: Vec::new(),
            summary: "trend and momentum conflict".into(),
        };
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Neutral),
            None,
            None,
            Some(&concepts),
            None,
            &[],
            None,
            None,
            MarkovEvidence::NotAnalyzed,
        );
        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(result.concept_alignment, ConceptAlignment::Mixed);
    }

    #[test]
    fn opposing_hierarchical_structure_makes_the_master_conclusion_mixed() {
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            Some(&hierarchy(Direction::Bearish)),
            Some(Direction::Bullish),
            None,
            Some(&specialized(1.0, false)),
            &[],
            None,
            None,
            MarkovEvidence::NotAnalyzed,
        );
        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(result.structure_alignment, StructureAlignment::Opposes);
        assert!(result
            .summary
            .contains("Hierarchical market structure opposes"));
    }

    #[test]
    fn opposing_trade_order_flow_makes_the_master_conclusion_mixed() {
        use crate::top_down_specialists::{
            SpecialistStatus, TopDownSignal, TopDownSpecialistReport,
        };

        let specialists = TopDownSpecialistReport {
            patterns: TopDownSignal {
                status: SpecialistStatus::InsufficientData,
                direction: None,
                context_timeframe: None,
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            zones: Vec::new(),
            liquidity: TopDownSignal {
                status: SpecialistStatus::Neutral,
                direction: None,
                context_timeframe: None,
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            order_flow: TopDownSignal {
                status: SpecialistStatus::Directional,
                direction: Some(Direction::Bearish),
                context_timeframe: Some(Timeframe::H1),
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            summary: "trade aggressors are net sellers".into(),
        };
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            Some(Direction::Bullish),
            None,
            None,
            &[],
            None,
            Some(&specialists),
            MarkovEvidence::NotAnalyzed,
        );

        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(
            result.order_flow_alignment,
            SpecialistEvidenceAlignment::Opposes
        );
        assert!(result.summary.contains("Trade order-flow opposes"));
    }

    #[test]
    fn unavailable_specialist_inputs_are_reported_without_creating_a_conflict() {
        use crate::top_down_specialists::{
            SpecialistStatus, TopDownSignal, TopDownSpecialistReport,
        };

        let specialists = TopDownSpecialistReport {
            patterns: TopDownSignal {
                status: SpecialistStatus::InsufficientData,
                direction: None,
                context_timeframe: None,
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            zones: Vec::new(),
            liquidity: TopDownSignal {
                status: SpecialistStatus::Neutral,
                direction: None,
                context_timeframe: None,
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            order_flow: TopDownSignal {
                status: SpecialistStatus::InsufficientData,
                direction: None,
                context_timeframe: None,
                conflicting_timeframes: Vec::new(),
                frames: Vec::new(),
            },
            summary: "ticks are unavailable".into(),
        };
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            None,
            None,
            None,
            &[],
            None,
            Some(&specialists),
            MarkovEvidence::NotAnalyzed,
        );

        assert_eq!(result.status, MarketConclusionStatus::Directional);
        assert_eq!(
            result.pattern_alignment,
            SpecialistEvidenceAlignment::Unavailable
        );
        assert_eq!(
            result.order_flow_alignment,
            SpecialistEvidenceAlignment::Unavailable
        );
        assert!(result.summary.contains("trade-tick input is insufficient"));
    }

    #[test]
    fn opposing_markov_hierarchy_makes_the_master_conclusion_mixed() {
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            MarkovEvidence::Direction(Direction::Bearish),
        );

        assert_eq!(result.status, MarketConclusionStatus::Mixed);
        assert_eq!(result.markov_alignment, MarkovAlignment::Opposes);
        assert!(result
            .summary
            .contains("conditioned Markov direction opposes"));
    }

    #[test]
    fn unavailable_markov_hierarchy_is_reported_without_creating_a_conflict() {
        let result = consolidate_market_conclusion(
            &hierarchy(Direction::Bullish),
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            MarkovEvidence::Unavailable,
        );

        assert_eq!(result.status, MarketConclusionStatus::Directional);
        assert_eq!(result.markov_alignment, MarkovAlignment::Unavailable);
        assert!(result
            .summary
            .contains("Markov regime analysis is unavailable"));
    }
}
