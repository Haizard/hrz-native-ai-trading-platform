//! Fixed, regime-conditioned directional evidence fusion.
//!
//! The weights are policy constants, not learned or calibrated probabilities.

use serde::{Deserialize, Serialize};

use crate::hierarchy::Direction;
use crate::validation::Regime;

/// A directional lane supplied to the fixed-weight fusion diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegimeEvidenceSource {
    /// Statistical top-down hierarchy.
    Statistical,
    /// Market-structure hierarchy.
    Structure,
    /// Markov-family regime analysis.
    Markov,
    /// Indicator-family analysis.
    Indicators,
    /// Confirmed chart-pattern analysis.
    Patterns,
    /// Swept-level liquidity-reclaim analysis.
    Liquidity,
    /// Real-trade order-flow analysis.
    OrderFlow,
    /// Instrument-specific strategy profile.
    Specialized,
    /// Opportunity scanner proposal.
    Scanner,
}

/// One available directional finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegimeDirectionalEvidence {
    /// Originating evidence lane.
    pub source: RegimeEvidenceSource,
    /// Direction reported by the lane.
    pub direction: Direction,
}

/// A directional vote and the fixed weight applied to it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RegimeWeightedVote {
    /// Originating evidence lane.
    pub source: RegimeEvidenceSource,
    /// Direction reported by the lane.
    pub direction: Direction,
    /// Fixed multiplier for the detected regime.
    pub weight: f64,
}

/// Result of applying the fixed regime-conditioned directional weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegimeFusionReport {
    /// Regime used to select the fixed weights.
    pub regime: Regime,
    /// Weighted directional result; neutral when evidence is unavailable or
    /// the signed score does not clear the fixed consensus threshold.
    pub direction: Direction,
    /// Signed normalized score in `[-1, 1]`; not a probability.
    pub signed_score: Option<f64>,
    /// Directional source votes included in the result.
    pub votes: Vec<RegimeWeightedVote>,
    /// Explicit limitation of the fixed policy.
    pub limitation: String,
}

fn weight(regime: Regime, source: RegimeEvidenceSource) -> f64 {
    use Regime::{Ranging, Trending, Volatile};
    use RegimeEvidenceSource::{
        Indicators, Liquidity, Markov, OrderFlow, Patterns, Scanner, Specialized, Statistical,
        Structure,
    };

    match (regime, source) {
        (Trending, Statistical) => 0.9,
        (Trending, Structure) => 1.2,
        (Trending, Markov) => 1.1,
        (Trending, Indicators) => 1.0,
        (Trending, Patterns) => 1.1,
        (Trending, Liquidity) => 0.6,
        (Trending, OrderFlow) => 0.8,
        (Trending, Specialized) => 0.9,
        (Trending, Scanner) => 0.5,
        (Ranging, Statistical) => 0.8,
        (Ranging, Structure) => 0.7,
        (Ranging, Markov) => 0.7,
        (Ranging, Indicators) => 0.7,
        (Ranging, Patterns) => 0.7,
        (Ranging, Liquidity) => 1.2,
        (Ranging, OrderFlow) => 1.0,
        (Ranging, Specialized) => 1.0,
        (Ranging, Scanner) => 0.6,
        (Volatile, Statistical) => 0.7,
        (Volatile, Structure) => 0.6,
        (Volatile, Markov) => 1.2,
        (Volatile, Indicators) => 0.6,
        (Volatile, Patterns) => 0.5,
        (Volatile, Liquidity) => 0.8,
        (Volatile, OrderFlow) => 1.2,
        (Volatile, Specialized) => 0.5,
        (Volatile, Scanner) => 0.4,
    }
}

/// Apply fixed, regime-conditioned weights to available directional lanes.
///
/// Neutral lanes are omitted. Duplicate sources are rejected to prevent a
/// caller from inflating one lane's influence. The output is a diagnostic,
/// not a probability, trade signal, or replacement for the master conclusion.
pub fn fuse_fixed_regime_evidence(
    regime: Regime,
    evidence: &[RegimeDirectionalEvidence],
) -> Result<RegimeFusionReport, String> {
    let mut seen = Vec::new();
    let mut votes = Vec::new();
    let mut signed_total = 0.0;
    let mut weight_total = 0.0;

    for item in evidence {
        if seen.contains(&item.source) {
            return Err(format!(
                "duplicate directional evidence source: {:?}",
                item.source
            ));
        }
        seen.push(item.source);
        if item.direction == Direction::Neutral {
            continue;
        }
        let source_weight = weight(regime, item.source);
        let sign = match item.direction {
            Direction::Bullish => 1.0,
            Direction::Bearish => -1.0,
            Direction::Neutral => unreachable!(),
        };
        signed_total += sign * source_weight;
        weight_total += source_weight;
        votes.push(RegimeWeightedVote {
            source: item.source,
            direction: item.direction,
            weight: source_weight,
        });
    }

    let signed_score = (weight_total > 0.0).then_some(signed_total / weight_total);
    let direction = match signed_score {
        Some(score) if score >= 0.25 => Direction::Bullish,
        Some(score) if score <= -0.25 => Direction::Bearish,
        _ => Direction::Neutral,
    };

    Ok(RegimeFusionReport {
        regime,
        direction,
        signed_score,
        votes,
        limitation: "fixed heuristic weights; not learned, calibrated, or a probability; does not override the master conclusion".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(source: RegimeEvidenceSource, direction: Direction) -> RegimeDirectionalEvidence {
        RegimeDirectionalEvidence { source, direction }
    }

    #[test]
    fn regime_changes_fixed_source_weights_without_training() {
        let inputs = [evidence(
            RegimeEvidenceSource::Structure,
            Direction::Bullish,
        )];
        let trending = fuse_fixed_regime_evidence(Regime::Trending, &inputs).unwrap();
        let volatile = fuse_fixed_regime_evidence(Regime::Volatile, &inputs).unwrap();

        assert_eq!(trending.votes[0].weight, 1.2);
        assert_eq!(volatile.votes[0].weight, 0.6);
        assert_eq!(trending.direction, Direction::Bullish);
        assert_eq!(volatile.direction, Direction::Bullish);
        assert!(trending.limitation.contains("not learned"));
    }

    #[test]
    fn balanced_votes_remain_neutral_and_do_not_create_probabilities() {
        let inputs = [
            evidence(RegimeEvidenceSource::Statistical, Direction::Bullish),
            evidence(RegimeEvidenceSource::Structure, Direction::Bearish),
        ];
        let report = fuse_fixed_regime_evidence(Regime::Trending, &inputs).unwrap();

        assert_eq!(report.direction, Direction::Neutral);
        assert!(report.signed_score.is_some());
        assert!(report.signed_score.unwrap().abs() < 0.25);
    }

    #[test]
    fn duplicate_sources_are_rejected_and_neutral_sources_do_not_vote() {
        let neutral = [evidence(
            RegimeEvidenceSource::Statistical,
            Direction::Neutral,
        )];
        let report = fuse_fixed_regime_evidence(Regime::Ranging, &neutral).unwrap();
        assert!(report.signed_score.is_none());
        assert!(report.votes.is_empty());

        let duplicated = [
            evidence(RegimeEvidenceSource::Markov, Direction::Bullish),
            evidence(RegimeEvidenceSource::Markov, Direction::Bullish),
        ];
        assert!(fuse_fixed_regime_evidence(Regime::Trending, &duplicated).is_err());
    }
}
